// Command krakozhia provides the self-hosted knowledge base server and CLI.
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

	var srv *server.Server
	ghSyncer, err := buildGitHubSyncer(st, bus, func(result string) {
		if srv != nil {
			srv.IncGitHubReconcile(result)
		}
	})
	if err != nil {
		return err
	}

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
	setOptionalReviewDeps(&srvCfg, auditWF)
	if inf != nil {
		srvCfg.Inference = inf
	}
	srv = server.New(srvCfg)
	defer srv.Close()

	var webhookSrv *http.Server
	var hydration *githubsync.HydrationQueue
	if webhookListen := strings.TrimSpace(os.Getenv("KRAKOZHIA_WEBHOOK_LISTEN")); webhookListen != "" {
		webhookSrv, hydration, err = buildWebhookServer(webhookListen, st, ghSyncer, srv, bus)
		if err != nil {
			return err
		}
		srv.SetGitHubWebhookEnabled(true)
	}

	workers := 1
	if raw := os.Getenv("KRAKOZHIA_ENRICH_WORKERS"); raw != "" {
		n, err := strconv.Atoi(raw)
		if err != nil || n < 0 {
			return fmt.Errorf("invalid KRAKOZHIA_ENRICH_WORKERS %q", raw)
		}
		workers = n
	}

	grpcPair, err := newGRPCListenerPair(ctx, srv, token, grpcListen, grpcInternalListen, grpcTLSCreds)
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
	if hydration != nil {
		wg.Go(func() {
			hydration.Run(ctx)
		})
	}

	httpSrv := &http.Server{
		Addr:              listen,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
	}
	httpSrv.RegisterOnShutdown(srv.CloseStreams)

	errCh := make(chan error, 4)
	wg.Go(func() {
		_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve http listening on %s\n", listen)
		if err := httpSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			errCh <- fmt.Errorf("http serve: %w", err)
		}
	})
	if webhookSrv != nil {
		wg.Go(func() {
			_, _ = fmt.Fprintf(os.Stderr, "krakozhia serve webhook listening on %s\n", webhookSrv.Addr)
			if err := webhookSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
				errCh <- fmt.Errorf("webhook serve: %w", err)
			}
		})
	}
	grpcPair.serve(&wg, errCh, os.Stderr)

	shutdownAll := func() error {
		stop()
		shutCtx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		srv.CloseStreams()
		var shutWG sync.WaitGroup
		var httpErr, webhookErr error
		shutWG.Go(func() {
			httpErr = httpSrv.Shutdown(shutCtx)
		})
		if webhookSrv != nil {
			shutWG.Go(func() {
				webhookErr = webhookSrv.Shutdown(shutCtx)
			})
		}
		shutWG.Go(func() {
			grpcPair.shutdown(shutCtx)
		})
		shutWG.Wait()
		wg.Wait()
		srv.Close()
		return errors.Join(httpErr, webhookErr)
	}

	select {
	case err := <-errCh:
		stop()
		return errors.Join(err, shutdownAll())
	case <-ctx.Done():
		return shutdownAll()
	}
}

type grpcListenerPair struct {
	externalSrv    *grpcserver.Server
	externalLis    net.Listener
	externalListen string
	externalTLS    bool
	internalSrv    *grpcserver.Server
	internalLis    net.Listener
	internalListen string
}

func newGRPCListenerPair(
	ctx context.Context,
	srv *server.Server,
	token string,
	grpcListen string,
	grpcInternalListen string,
	tlsCreds credentials.TransportCredentials,
) (*grpcListenerPair, error) {
	extLis, err := (&net.ListenConfig{}).Listen(ctx, "tcp", grpcListen)
	if err != nil {
		return nil, fmt.Errorf("listen grpc %s: %w", grpcListen, err)
	}
	pair := &grpcListenerPair{
		externalSrv: grpcserver.New(grpcserver.Config{
			Server:         srv,
			Token:          token,
			TLSCredentials: tlsCreds,
		}),
		externalLis:    extLis,
		externalListen: grpcListen,
		externalTLS:    tlsCreds != nil,
	}
	if grpcInternalListen != "" {
		intLis, err := (&net.ListenConfig{}).Listen(ctx, "tcp", grpcInternalListen)
		if err != nil {
			_ = extLis.Close()
			return nil, fmt.Errorf("listen internal grpc %s: %w", grpcInternalListen, err)
		}
		pair.internalLis = intLis
		pair.internalListen = grpcInternalListen
		pair.internalSrv = grpcserver.New(grpcserver.Config{
			Server: srv,
			Token:  token,
		})
	}
	return pair, nil
}

func (p *grpcListenerPair) serve(wg *sync.WaitGroup, errCh chan<- error, logOut io.Writer) {
	wg.Go(func() {
		if p.externalTLS {
			_, _ = fmt.Fprintf(logOut, "krakozhia serve grpc (tls) listening on %s\n", p.externalListen)
		} else {
			_, _ = fmt.Fprintf(logOut, "krakozhia serve grpc listening on %s\n", p.externalListen)
		}
		if err := p.externalSrv.Serve(p.externalLis); err != nil && !errors.Is(err, grpc.ErrServerStopped) {
			errCh <- fmt.Errorf("grpc serve: %w", err)
		}
	})
	if p.internalSrv != nil {
		wg.Go(func() {
			_, _ = fmt.Fprintf(logOut, "krakozhia serve internal grpc (plaintext) listening on %s\n", p.internalListen)
			if err := p.internalSrv.Serve(p.internalLis); err != nil && !errors.Is(err, grpc.ErrServerStopped) {
				errCh <- fmt.Errorf("internal grpc serve: %w", err)
			}
		})
	}
}

func (p *grpcListenerPair) shutdown(ctx context.Context) {
	var shutWG sync.WaitGroup
	shutWG.Go(func() {
		p.externalSrv.Shutdown(ctx)
	})
	if p.internalSrv != nil {
		shutWG.Go(func() {
			p.internalSrv.Shutdown(ctx)
		})
	}
	shutWG.Wait()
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

func validateServeOptions(grpcListen, grpcInternalListen, temporalAddr string, workflowWorker bool) error {
	if grpcInternalListen != "" && grpcInternalListen == grpcListen {
		return errors.New("KRAKOZHIA_GRPC_INTERNAL_LISTEN must differ from KRAKOZHIA_GRPC_LISTEN")
	}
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

func newWebhookHTTPServer(addr string, handler http.Handler) *http.Server {
	return &http.Server{
		Addr:              addr,
		Handler:           handler,
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       10 * time.Second,
		WriteTimeout:      10 * time.Second,
		MaxHeaderBytes:    1 << 16,
	}
}

func hydrationSyncFunc(syncRepo func(context.Context, string) (githubsync.SyncSummary, error)) func(context.Context, string) error {
	return func(ctx context.Context, repo string) error {
		if syncRepo == nil {
			return nil
		}
		sum, syncErr := syncRepo(ctx, repo)
		if syncErr != nil {
			return syncErr
		}
		if len(sum.Errors) > 0 {
			return errors.New(strings.Join(sum.Errors, "; "))
		}
		return nil
	}
}

func hydrationReconcileFunc(syncAll func(context.Context) (githubsync.SyncSummary, error)) func(context.Context) error {
	return func(ctx context.Context) error {
		if syncAll == nil {
			return nil
		}
		sum, syncErr := syncAll(ctx)
		if syncErr != nil {
			return syncErr
		}
		if len(sum.Errors) > 0 {
			return errors.New(strings.Join(sum.Errors, "; "))
		}
		return nil
	}
}

func buildWebhookServer(
	listenAddr string,
	st *store.Store,
	ghSyncer *githubsync.Syncer,
	srv *server.Server,
	bus *eventbus.Bus,
) (*http.Server, *githubsync.HydrationQueue, error) {
	secret := strings.TrimSpace(os.Getenv("KRAKOZHIA_GITHUB_WEBHOOK_SECRET"))
	if secret == "" {
		return nil, nil, errors.New("KRAKOZHIA_WEBHOOK_LISTEN requires KRAKOZHIA_GITHUB_WEBHOOK_SECRET")
	}
	allowlist, err := githubsync.ParseAllowlist(
		os.Getenv("KRAKOZHIA_GITHUB_ALLOWED_OWNERS"),
		os.Getenv("KRAKOZHIA_GITHUB_ALLOWED_REPOS"),
		true,
	)
	if err != nil {
		return nil, nil, fmt.Errorf("invalid GitHub webhook allowlist: %w", err)
	}
	trustedProxies, err := githubsync.ParseTrustedProxyCIDRs(os.Getenv("KRAKOZHIA_WEBHOOK_TRUSTED_PROXY_CIDRS"))
	if err != nil {
		return nil, nil, err
	}
	var syncRepo func(context.Context, string) (githubsync.SyncSummary, error)
	if ghSyncer != nil {
		syncRepo = ghSyncer.SyncRepo
	}
	hydration := githubsync.NewHydrationQueue(hydrationSyncFunc(syncRepo), slog.Default())
	if ghSyncer != nil {
		hydration.SetReconcileFunc(hydrationReconcileFunc(ghSyncer.SyncAll))
	}
	processor := githubsync.NewEventProcessor(githubsync.EventProcessorConfig{
		Store:          st,
		Allowlist:      allowlist,
		HydrationQueue: hydration,
		EventBus:       bus,
		Logger:         slog.Default(),
	})
	handler, err := githubsync.NewWebhookHandler(githubsync.WebhookConfig{
		Secret:            secret,
		Allowlist:         allowlist,
		TrustedProxyCIDRs: trustedProxies,
		DeliveryStore:     st,
		Processor:         processor,
		OnMetric:          srv.IncGitHubWebhook,
		Logger:            slog.Default(),
	})
	if err != nil {
		return nil, nil, err
	}
	return newWebhookHTTPServer(listenAddr, handler), hydration, nil
}

func buildGitHubSyncer(st *store.Store, bus *eventbus.Bus, onReconcile func(string)) (*githubsync.Syncer, error) {
	closedLookback := 90 * 24 * time.Hour
	if raw := os.Getenv("KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS"); raw != "" {
		days, err := strconv.Atoi(raw)
		if err != nil || days <= 0 {
			return nil, fmt.Errorf("invalid KRAKOZHIA_GITHUB_CLOSED_LOOKBACK_DAYS %q", raw)
		}
		closedLookback = time.Duration(days) * 24 * time.Hour
	}

	appIDRaw := strings.TrimSpace(os.Getenv("KRAKOZHIA_GITHUB_APP_ID"))
	appKeyPEM := strings.TrimSpace(os.Getenv("KRAKOZHIA_GITHUB_APP_PRIVATE_KEY"))
	if appIDRaw != "" || appKeyPEM != "" {
		if appIDRaw == "" || appKeyPEM == "" {
			return nil, errors.New("KRAKOZHIA_GITHUB_APP_ID and KRAKOZHIA_GITHUB_APP_PRIVATE_KEY must both be set")
		}
		appID, err := strconv.ParseInt(appIDRaw, 10, 64)
		if err != nil || appID <= 0 {
			return nil, fmt.Errorf("invalid KRAKOZHIA_GITHUB_APP_ID %q", appIDRaw)
		}
		allowlist, err := githubsync.ParseAllowlist(
			os.Getenv("KRAKOZHIA_GITHUB_ALLOWED_OWNERS"),
			os.Getenv("KRAKOZHIA_GITHUB_ALLOWED_REPOS"),
			true,
		)
		if err != nil {
			return nil, fmt.Errorf("github app allowlist: %w", err)
		}
		reconcileInterval := 30 * time.Minute
		if raw := strings.TrimSpace(os.Getenv("KRAKOZHIA_GITHUB_RECONCILE_INTERVAL")); raw != "" {
			d, err := time.ParseDuration(raw)
			if err != nil || d <= 0 {
				return nil, fmt.Errorf("invalid KRAKOZHIA_GITHUB_RECONCILE_INTERVAL %q", raw)
			}
			reconcileInterval = d
		}
		appAuth, err := githubsync.NewAppTokenProvider(githubsync.AppAuthConfig{
			AppID:         appID,
			PrivateKeyPEM: appKeyPEM,
		})
		if err != nil {
			return nil, err
		}
		return githubsync.New(githubsync.Config{
			Store:             st,
			AppAuth:           appAuth,
			Allowlist:         allowlist,
			ReconcileInterval: reconcileInterval,
			ClosedLookback:    closedLookback,
			Logger:            slog.Default(),
			EventBus:          bus,
			OnReconcile:       onReconcile,
		}), nil
	}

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
		OnReconcile:    onReconcile,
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
