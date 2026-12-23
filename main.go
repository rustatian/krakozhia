// Command krakozhia provides the pre-push code review server, Temporal workers, and CLI.
package main

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"google.golang.org/grpc"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/grpcserver"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/reviewworker"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func main() {
	os.Exit(mainExitCode())
}

func mainExitCode() (code int) {
	defer func() {
		if r := recover(); r != nil {
			fmt.Fprintln(os.Stderr, "krakozhia: panic:", r)
			code = 1
		}
	}()
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, "krakozhia:", err)
		return 1
	}
	return 0
}

func run(args []string) error {
	return cli.RunWithServe(args, os.Stdin, os.Stdout, os.Stderr, runServe)
}

func runServe() error {
	dsn := os.Getenv("KRAKOZHIA_DB_DSN")
	if dsn == "" {
		return errors.New("KRAKOZHIA_DB_DSN is required")
	}

	listen := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_LISTEN")), "127.0.0.1:8080")
	grpcListen := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_GRPC_LISTEN")), "127.0.0.1:9090")
	workflowWorkerEnabled, err := parseOptionalBoolEnv("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER", os.Getenv("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER"))
	if err != nil {
		return err
	}
	if err := validateServeOptions(os.Getenv("KRAKOZHIA_TEMPORAL_ADDRESS"), workflowWorkerEnabled); err != nil {
		return err
	}
	publicURL, err := normalizePublicURL(os.Getenv("KRAKOZHIA_PUBLIC_URL"))
	if err != nil {
		return err
	}

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	st, err := store.Open(ctx, dsn)
	if err != nil {
		return err
	}
	defer st.Close()

	if err := st.Migrate(ctx); err != nil {
		return fmt.Errorf("migrate: %w", err)
	}

	bus := eventbus.New()
	defer bus.Close()
	seedWorkspaceActivity(ctx, st, bus)

	auditWF, err := buildReviewAuditClient()
	if err != nil {
		return err
	}
	if auditWF != nil {
		defer func() { _ = auditWF.Close() }()
	}

	srvCfg := server.Config{
		Store:     st,
		Version:   "0.1.0",
		PublicURL: publicURL,
		EventBus:  bus,
	}
	setOptionalReviewDeps(&srvCfg, auditWF)
	srv := server.New(srvCfg)
	defer srv.Close()

	grpcLis, grpcSrv, err := newGRPCListener(ctx, srv, grpcListen)
	if err != nil {
		return err
	}

	var wg sync.WaitGroup
	defer func() {
		stop()
		wg.Wait()
	}()
	if workflowWorkerEnabled {
		wg.Go(func() {
			if runErr := reviewworker.RunWorkflowWorker(ctx, auditWF, serverWorkflowCallbacks{reviews: srv.Reviews()}, slog.Default()); runErr != nil {
				slog.Error("temporal review workflow worker exited with error", "error", runErr)
			}
		})
	}

	httpSrv := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}
	httpSrv.RegisterOnShutdown(srv.CloseStreams)

	errCh := make(chan error, 2)
	wg.Go(func() {
		_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve http listening on %s\n", listen)
		if err := httpSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("http serve: %w", err)
		}
	})
	serveGRPC(&wg, errCh, os.Stderr, grpcSrv, grpcLis, grpcListen)

	shutdownAll := func() error {
		stop()
		shutCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		srv.CloseStreams()
		var shutWG sync.WaitGroup
		var httpErr error
		shutWG.Go(func() {
			httpErr = httpSrv.Shutdown(shutCtx)
		})
		shutWG.Go(func() {
			grpcSrv.Shutdown(shutCtx)
		})
		shutWG.Wait()
		wg.Wait()
		srv.Close()
		return httpErr
	}

	select {
	case err := <-errCh:
		stop()
		return errors.Join(err, shutdownAll())
	case <-ctx.Done():
		return shutdownAll()
	}
}

func newGRPCListener(ctx context.Context, srv *server.Server, grpcListen string) (net.Listener, *grpcserver.Server, error) {
	lis, err := (&net.ListenConfig{}).Listen(ctx, "tcp", grpcListen)
	if err != nil {
		return nil, nil, fmt.Errorf("listen grpc %s: %w", grpcListen, err)
	}
	return lis, grpcserver.New(grpcserver.Config{Server: srv}), nil
}

func serveGRPC(wg *sync.WaitGroup, errCh chan<- error, logOut io.Writer, grpcSrv *grpcserver.Server, lis net.Listener, addr string) {
	wg.Go(func() {
		_, _ = fmt.Fprintf(logOut, "krakozhia serve grpc listening on %s\n", addr)
		if err := grpcSrv.Serve(lis); err != nil && !errors.Is(err, grpc.ErrServerStopped) {
			errCh <- fmt.Errorf("grpc serve: %w", err)
		}
	})
}

type serverWorkflowCallbacks struct {
	reviews *reviewsvc.Service
}

func (c serverWorkflowCallbacks) PlanAuditGate(ctx context.Context, in reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error) {
	return c.reviews.PlanAuditGate(ctx, in)
}

func (c serverWorkflowCallbacks) ApplyAuditPlan(ctx context.Context, in reviewwf.ApplyAuditPlanInput) error {
	return c.reviews.ApplyAuditPlan(ctx, in)
}

func (c serverWorkflowCallbacks) ValidateAuditAnchors(ctx context.Context, in reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error) {
	return c.reviews.ValidateAuditAnchors(ctx, in)
}

func (c serverWorkflowCallbacks) ApplyAuditSynthesis(ctx context.Context, in reviewwf.ApplyAuditSynthesisInput) error {
	return c.reviews.ApplyAuditSynthesis(ctx, in)
}

func (c serverWorkflowCallbacks) SkipAuditSynthesizer(ctx context.Context, in reviewwf.SkipSynthesizerInput) error {
	return c.reviews.SkipAuditSynthesizer(ctx, in)
}

func (c serverWorkflowCallbacks) FinalizeAudit(ctx context.Context, in *store.FinalizeReviewAuditInput) ([]store.ReviewAuditRun, error) {
	res, err := c.reviews.FinalizeAudit(ctx, in)
	if err != nil {
		return nil, err
	}
	return res.Runs, nil
}

func (c serverWorkflowCallbacks) CancelAudit(ctx context.Context, reviewID, auditID, reason string) error {
	_, err := c.reviews.CancelAudit(ctx, reviewID, auditID, reason)
	return err
}

func (c serverWorkflowCallbacks) RecordFailedFollowup(ctx context.Context, in *store.RecordReviewFindingReplyInput) error {
	_, err := c.reviews.ReplyFinding(ctx, in)
	return err
}

func parseOptionalBoolEnv(envName, raw string) (bool, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return false, nil
	}
	val, err := strconv.ParseBool(trimmed)
	if err != nil {
		return false, fmt.Errorf("invalid %s %q: expected boolean", envName, raw)
	}
	return val, nil
}

func validateServeOptions(temporalAddr string, workflowWorker bool) error {
	if workflowWorker && strings.TrimSpace(temporalAddr) == "" {
		return errors.New("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER requires KRAKOZHIA_TEMPORAL_ADDRESS")
	}
	return nil
}

func setOptionalReviewDeps(cfg *server.Config, auditWF *reviewwf.Client) {
	if auditWF != nil {
		cfg.AuditWorkflow = auditWF
	}
}

func seedWorkspaceActivity(ctx context.Context, st *store.Store, bus *eventbus.Bus) {
	records, err := st.ListRecentActivity(ctx, eventbus.MaxRecentActivity)
	if err != nil {
		slog.Warn("seed workspace recent activity failed", "err", err)
		return
	}
	if len(records) == 0 {
		return
	}
	items := make([]eventbus.Activity, 0, len(records))
	for i := range records {
		rec := &records[i]
		items = append(items, eventbus.Activity{
			Topic:      eventbus.Topic(rec.Kind),
			Action:     rec.Action,
			Project:    rec.Project,
			TargetID:   rec.TargetID,
			Title:      rec.Title,
			Detail:     rec.Detail,
			OccurredAt: rec.OccurredAt,
		})
	}
	bus.SeedActivity(items)
}

func buildReviewAuditClient() (*reviewwf.Client, error) {
	addr := strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_ADDRESS"))
	if addr == "" {
		return nil, nil
	}
	uiURL, err := normalizeHTTPURL("KRAKOZHIA_TEMPORAL_UI_URL", os.Getenv("KRAKOZHIA_TEMPORAL_UI_URL"))
	if err != nil {
		return nil, err
	}
	return reviewwf.Dial(reviewwf.ClientConfig{
		Address:           addr,
		Namespace:         os.Getenv("KRAKOZHIA_TEMPORAL_NAMESPACE"),
		WorkflowTaskQueue: os.Getenv("KRAKOZHIA_TEMPORAL_TASK_QUEUE"),
		UIURL:             uiURL,
		Lazy:              true,
	})
}

func normalizePublicURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return httpx.DefaultPublicURL, nil
	}
	if strings.EqualFold(trimmed, "krakozhia://") {
		return "krakozhia://", nil
	}
	return normalizeHTTPURL("KRAKOZHIA_PUBLIC_URL", trimmed)
}

func normalizeHTTPURL(envName, raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil
	}
	u, err := url.Parse(trimmed)
	if err != nil {
		return "", fmt.Errorf("invalid %s %q: %w", envName, raw, err)
	}
	scheme := strings.ToLower(u.Scheme)
	if (scheme != "http" && scheme != "https") || u.Hostname() == "" {
		return "", fmt.Errorf("invalid %s %q: http or https URL with host is required", envName, raw)
	}
	u.Scheme = scheme
	return strings.TrimRight(u.String(), "/"), nil
}
