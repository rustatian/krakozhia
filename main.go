// Command krakozhia provides the self-hosted knowledge base server and CLI.
package main

import (
	"cmp"
	"context"
	"errors"
	"fmt"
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

	"google.golang.org/grpc/credentials"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/enrich"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/grpcserver"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/inference"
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
	// Recover panics with exit code 1 so Claude Code hooks never exit with code 2.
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
	token := os.Getenv("KRAKOZHIA_API_TOKEN")
	if dsn == "" || token == "" {
		return errors.New("KRAKOZHIA_DB_DSN and KRAKOZHIA_API_TOKEN are required")
	}

	listen := cmp.Or(os.Getenv("KRAKOZHIA_LISTEN"), ":8080")
	grpcListen := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_GRPC_LISTEN")), ":9090")
	grpcInternalListen := strings.TrimSpace(os.Getenv("KRAKOZHIA_GRPC_INTERNAL_LISTEN"))
	workflowWorkerEnabled, err := parseOptionalBoolEnv("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER", os.Getenv("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER"))
	if err != nil {
		return err
	}
	if err := validateServeOptions(grpcListen, grpcInternalListen, os.Getenv("KRAKOZHIA_TEMPORAL_ADDRESS"), workflowWorkerEnabled); err != nil {
		return err
	}
	grpcTLSCreds, err := loadGRPCTLSCredentials(
		os.Getenv("KRAKOZHIA_GRPC_TLS_CERT"),
		os.Getenv("KRAKOZHIA_GRPC_TLS_KEY"),
		slog.Default(),
	)
	if err != nil {
		return err
	}
	publicURL, err := normalizePublicURL(os.Getenv("KRAKOZHIA_PUBLIC_URL"))
	if err != nil {
		return err
	}
	vertexProject := strings.TrimSpace(os.Getenv("KRAKOZHIA_VERTEX_PROJECT"))
	vertexLocation := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_VERTEX_LOCATION")), inference.DefaultLocation)
	embedModel := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_EMBED_MODEL")), inference.DefaultEmbedModel)
	chatModel := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_CHAT_MODEL")), inference.DefaultChatModel)
	rerankModel := cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_RERANK_MODEL")), inference.DefaultRerankModel)
	infTimeout := 60 * time.Second
	if raw := os.Getenv("KRAKOZHIA_INFERENCE_TIMEOUT"); raw != "" {
		d, err := time.ParseDuration(raw)
		if err != nil || d <= 0 {
			return fmt.Errorf("invalid KRAKOZHIA_INFERENCE_TIMEOUT %q", raw)
		}
		infTimeout = d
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
	if err := st.ReclaimRunningJobs(ctx); err != nil {
		return fmt.Errorf("reclaim running jobs: %w", err)
	}

	bus := eventbus.New()
	defer bus.Close()
	seedWorkspaceActivity(ctx, st, bus)

	var inf *inference.Client
	if vertexProject != "" {
		inf, err = inference.New(ctx, inference.Config{
			Project:     vertexProject,
			Location:    vertexLocation,
			EmbedModel:  embedModel,
			ChatModel:   chatModel,
			RerankModel: rerankModel,
			Timeout:     infTimeout,
		})
		if err != nil {
			return fmt.Errorf("init vertex AI inference: %w", err)
		}
	}

	ghSyncer, err := buildGitHubSyncer(st, bus)
	if err != nil {
		return err
	}
	ghBranchClient := githubsync.NewBranchClient(githubsync.BranchClientConfig{
		DefaultToken: os.Getenv("KRAKOZHIA_GITHUB_TOKEN"),
		OwnerTokens:  githubsync.ParseOwnerTokens(os.Getenv("KRAKOZHIA_GITHUB_TOKENS")),
	})

	globalRules := store.NewGlobalRuleCache()

	auditWF, err := buildReviewAuditClient()
	if err != nil {
		return err
	}
	if auditWF != nil {
		defer func() { _ = auditWF.Close() }()
	}

	srvCfg := server.Config{
		Store:        st,
		GitHubSyncer: ghSyncer,
		GlobalRules:  globalRules,
		Token:        token,
		Version:      "0.1.0",
		PublicURL:    publicURL,
		EventBus:     bus,
	}
	setOptionalReviewDeps(&srvCfg, ghBranchClient, auditWF)
	if inf != nil {
		srvCfg.Inference = inf
	}
	srv := server.New(srvCfg)
	defer srv.Close()

	workers := 1
	if raw := os.Getenv("KRAKOZHIA_ENRICH_WORKERS"); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 0 {
			return fmt.Errorf("invalid KRAKOZHIA_ENRICH_WORKERS %q", raw)
		}
		workers = n
	}

	grpcSrv := grpcserver.New(grpcserver.Config{
		Server:         srv,
		Token:          token,
		TLSCredentials: grpcTLSCreds,
	})
	grpcLis, err := (&net.ListenConfig{}).Listen(ctx, "tcp", grpcListen)
	if err != nil {
		return fmt.Errorf("listen grpc %s: %w", grpcListen, err)
	}

	var (
		grpcInternalSrv *grpcserver.Server
		grpcInternalLis net.Listener
	)
	if grpcInternalListen != "" {
		grpcInternalLis, err = (&net.ListenConfig{}).Listen(ctx, "tcp", grpcInternalListen)
		if err != nil {
			_ = grpcLis.Close()
			return fmt.Errorf("listen internal grpc %s: %w", grpcInternalListen, err)
		}
		grpcInternalSrv = grpcserver.New(grpcserver.Config{
			Server: srv,
			Token:  token,
		})
	}

	var (
		wfWG sync.WaitGroup
		wg   sync.WaitGroup
	)
	defer func() {
		stop()
		wfWG.Wait()
		wg.Wait()
	}()
	if workflowWorkerEnabled {
		wfWG.Go(func() {
			if runErr := reviewworker.RunWorkflowWorker(ctx, auditWF, serverWorkflowCallbacks{reviews: srv.Reviews()}, slog.Default()); runErr != nil {
				slog.Error("temporal review workflow worker exited with error", "error", runErr)
			}
		})
	}
	if inf != nil {
		for range workers {
			w := enrich.New(enrich.Config{
				Store:       st,
				Inference:   inf,
				GlobalRules: globalRules,
				Logger:      slog.Default(),
				EventBus:    bus,
			})
			wg.Go(func() {
				w.Run(ctx)
			})
		}
	}
	if ghSyncer != nil {
		wg.Go(func() {
			ghSyncer.Run(ctx)
		})
	}

	httpSrv := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}
	httpSrv.RegisterOnShutdown(srv.CloseStreams)

	errCh := make(chan error, 3)
	wg.Go(func() {
		_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve http listening on %s\n", listen)
		if err := httpSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("http serve: %w", err)
		}
	})
	wg.Go(func() {
		if grpcTLSCreds != nil {
			_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve grpc (tls) listening on %s\n", grpcListen)
		} else {
			_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve grpc listening on %s\n", grpcListen)
		}
		if err := grpcSrv.Serve(grpcLis); err != nil {
			errCh <- fmt.Errorf("grpc serve: %w", err)
		}
	})
	if grpcInternalSrv != nil {
		wg.Go(func() {
			_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve internal grpc (plaintext) listening on %s\n", grpcInternalListen)
			if err := grpcInternalSrv.Serve(grpcInternalLis); err != nil {
				errCh <- fmt.Errorf("internal grpc serve: %w", err)
			}
		})
	}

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
		if grpcInternalSrv != nil {
			shutWG.Go(func() {
				grpcInternalSrv.Shutdown(shutCtx)
			})
		}
		shutWG.Go(wfWG.Wait)
		shutWG.Wait()
		srv.Close()
		wg.Wait()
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

type serverWorkflowCallbacks struct {
	reviews *reviewsvc.Service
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

func validateServeOptions(grpcListen, grpcInternalListen, temporalAddr string, workflowWorker bool) error {
	if grpcInternalListen != "" && grpcInternalListen == grpcListen {
		return errors.New("KRAKOZHIA_GRPC_INTERNAL_LISTEN must differ from KRAKOZHIA_GRPC_LISTEN")
	}
	if workflowWorker && strings.TrimSpace(temporalAddr) == "" {
		return errors.New("KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER requires KRAKOZHIA_TEMPORAL_ADDRESS")
	}
	return nil
}

func setOptionalReviewDeps(cfg *server.Config, branchClient *githubsync.BranchClient, auditWF *reviewwf.Client) {
	if branchClient != nil {
		cfg.ReviewBranchSyncer = branchClient
	}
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

func buildGitHubSyncer(st *store.Store, bus *eventbus.Bus) (*githubsync.Syncer, error) {
	owners := githubsync.ParseOwners(os.Getenv("KRAKOZHIA_GITHUB_OWNERS"))
	repos := githubsync.ParseRepos(os.Getenv("KRAKOZHIA_GITHUB_REPOS"))
	if len(owners) == 0 && len(repos) == 0 {
		return nil, nil
	}
	ghToken := os.Getenv("KRAKOZHIA_GITHUB_TOKEN")
	ghTokens := githubsync.ParseOwnerTokens(os.Getenv("KRAKOZHIA_GITHUB_TOKENS"))
	if ghToken == "" && len(ghTokens) == 0 {
		return nil, nil
	}
	syncInterval := 2 * time.Hour
	if raw := os.Getenv("KRAKOZHIA_GITHUB_SYNC_INTERVAL"); raw != "" {
		d, err := time.ParseDuration(raw)
		if err != nil || d <= 0 {
			return nil, fmt.Errorf("invalid KRAKOZHIA_GITHUB_SYNC_INTERVAL %q", raw)
		}
		syncInterval = d
	}
	closedLookback := 90 * 24 * time.Hour
	if raw := os.Getenv("KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS"); raw != "" {
		days, err := strconv.Atoi(raw)
		if err != nil || days <= 0 {
			return nil, fmt.Errorf("invalid KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS %q", raw)
		}
		closedLookback = time.Duration(days) * 24 * time.Hour
	}
	return githubsync.New(githubsync.Config{
		Store:          st,
		Owners:         owners,
		Repos:          repos,
		DefaultToken:   ghToken,
		OwnerTokens:    ghTokens,
		SyncInterval:   syncInterval,
		ClosedLookback: closedLookback,
		Logger:         slog.Default(),
		EventBus:       bus,
	}), nil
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

func loadGRPCTLSCredentials(certFile, keyFile string, logger *slog.Logger) (credentials.TransportCredentials, error) {
	cleanCert := strings.TrimSpace(certFile)
	cleanKey := strings.TrimSpace(keyFile)
	if cleanCert == "" && cleanKey == "" {
		return nil, nil
	}
	if cleanCert == "" || cleanKey == "" {
		return nil, errors.New("KRAKOZHIA_GRPC_TLS_CERT and KRAKOZHIA_GRPC_TLS_KEY must both be set")
	}
	return grpcserver.NewTLSCredentials(cleanCert, cleanKey, logger)
}

func normalizePublicURL(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", nil
	}
	if strings.EqualFold(trimmed, httpx.DefaultPublicURL) {
		return httpx.DefaultPublicURL, nil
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
