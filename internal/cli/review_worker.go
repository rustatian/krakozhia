package cli

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/spf13/cobra"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/worker"

	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultReviewTemporalAddr = "127.0.0.1:7233"
	defaultAgyReviewMode      = "plan"
	reviewHeartbeatInterval   = 15 * time.Second
	reviewStatusPushMinGap    = 5 * time.Second
)

type reviewWorkerConfig struct {
	TemporalAddress     string
	TemporalNamespace   string
	WorkflowTaskQueue   string
	ReviewerQueuePrefix string
	Reviewers           []string
	AgyCmd              string
	AgyMode             string
	CodexCmd            string
	AgyConcurrency      int
	CodexConcurrency    int
	WorkRoot            string
	RepoMap             map[string]string
	Stdout              io.Writer
}

func newReviewWorkerCmd(env *cliEnv) *cobra.Command {
	var (
		temporalAddr        string
		temporalNamespace   string
		workflowQueue       string
		reviewerQueuePrefix string
		reviewersRaw        string
		agyCmd              string
		agyMode             string
		codexCmd            string
		agyConcurrency      int
		codexConcurrency    int
		workRoot            string
		repoMaps            repoMapFlag
	)

	cmd := &cobra.Command{
		Use:   "worker",
		Short: "Run the local Temporal worker for multi-agent code reviews",
		Long: `Connect to the Temporal cluster from this workstation and poll workflow and per-reviewer activity task queues.
Runs subscription-backed CLI reviewers (agy and codex) in read-only mode against materialized review snapshots and optional --repo-map checkouts, streaming heartbeats and stage updates back to Krakozhia.
Codex activities default to concurrency 1 to protect ~/.codex/auth.json refresh-token rotation.`,
		Example: `  krakozhia review worker --temporal-address 10.5.0.30:7233 --repo-map krakozhia=/abs/path/to/krakozhia
  KRAKOZHIA_TEMPORAL_ADDRESS=10.5.0.30:7233 krakozhia review worker`,
		Args: noArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			addr := strings.TrimSpace(temporalAddr)
			if !c.Flags().Changed("temporal-address") {
				addr = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_ADDRESS")), defaultReviewTemporalAddr)
			}
			ns := strings.TrimSpace(temporalNamespace)
			if !c.Flags().Changed("temporal-namespace") {
				ns = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_NAMESPACE")), "default")
			}
			wfQueue := strings.TrimSpace(workflowQueue)
			if !c.Flags().Changed("workflow-task-queue") {
				wfQueue = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_TEMPORAL_TASK_QUEUE")), reviewwf.DefaultWorkflowTaskQueue)
			}
			var reviewers []string
			for item := range strings.SplitSeq(reviewersRaw, ",") {
				if trimmed := strings.TrimSpace(item); trimmed != "" {
					reviewers = append(reviewers, trimmed)
				}
			}

			cfg := &reviewWorkerConfig{
				TemporalAddress:     addr,
				TemporalNamespace:   ns,
				WorkflowTaskQueue:   wfQueue,
				ReviewerQueuePrefix: strings.TrimSpace(reviewerQueuePrefix),
				Reviewers:           reviewers,
				AgyCmd:              strings.TrimSpace(agyCmd),
				AgyMode:             strings.TrimSpace(agyMode),
				CodexCmd:            strings.TrimSpace(codexCmd),
				AgyConcurrency:      agyConcurrency,
				CodexConcurrency:    codexConcurrency,
				WorkRoot:            strings.TrimSpace(workRoot),
				RepoMap:             repoMaps,
				Stdout:              env.stdout,
			}

			ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()
			return runReviewTemporalWorker(ctx, client, cfg)
		},
	}

	cmd.Flags().StringVar(&temporalAddr, "temporal-address", defaultReviewTemporalAddr, "Temporal frontend host:port (or KRAKOZHIA_TEMPORAL_ADDRESS)")
	cmd.Flags().StringVar(&temporalNamespace, "temporal-namespace", "default", "Temporal namespace (or KRAKOZHIA_TEMPORAL_NAMESPACE)")
	cmd.Flags().StringVar(&workflowQueue, "workflow-task-queue", reviewwf.DefaultWorkflowTaskQueue, "Temporal workflow task queue")
	cmd.Flags().StringVar(&reviewerQueuePrefix, "reviewer-queue-prefix", reviewwf.ReviewerTaskQueuePrefix, "Prefix for per-reviewer activity task queues")
	cmd.Flags().StringVar(&reviewersRaw, "reviewers", "agy,codex", "Comma-separated reviewers to poll on this workstation")
	cmd.Flags().StringVar(&agyCmd, "agy-cmd", "agy", "Path or executable name for the Antigravity CLI")
	cmd.Flags().StringVar(&agyMode, "agy-mode", defaultAgyReviewMode, "Permission mode passed to agy --mode (plan or auto)")
	cmd.Flags().StringVar(&codexCmd, "codex-cmd", "codex", "Path or executable name for the Codex CLI")
	cmd.Flags().IntVar(&agyConcurrency, "agy-concurrency", 1, "Maximum concurrent agy review activities on this host")
	cmd.Flags().IntVar(&codexConcurrency, "codex-concurrency", 1, "Maximum concurrent codex review activities on this host (keep 1 to protect OAuth token rotation)")
	cmd.Flags().StringVar(&workRoot, "work-root", "", "Optional base directory for temporary read-only audit workspaces")
	cmd.Flags().Var(&repoMaps, "repo-map", "Repeatable read-only local checkout mapping in project=/abs/path format")
	return cmd
}

func newReviewAuditCmd(env *cliEnv) *cobra.Command {
	var (
		mode         string
		revision     int
		baseRevision int
		reviewersRaw string
		jsonOut      bool
	)
	cmd := &cobra.Command{
		Use:   "audit <review-id>",
		Short: "Trigger a multi-agent review audit (full or delta)",
		Long: `Start a Temporal multi-agent review audit for a ready review revision.
Use --mode delta on Revision 2+ to resume prior reviewer sessions and verify only Rev N -> Rev N+1.`,
		Example: `  krakozhia review audit rev_123
  krakozhia review audit rev_123 --mode delta`,
		Args: exactArgsUsage(1),
		RunE: func(_ *cobra.Command, args []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			var reviewers []string
			for item := range strings.SplitSeq(reviewersRaw, ",") {
				if trimmed := strings.TrimSpace(item); trimmed != "" {
					reviewers = append(reviewers, trimmed)
				}
			}
			res, err := client.StartReviewAudit(context.Background(), strings.TrimSpace(args[0]), &server.StartReviewAuditRequest{
				Revision:     revision,
				Mode:         strings.TrimSpace(mode),
				BaseRevision: baseRevision,
				Reviewers:    reviewers,
			})
			if err != nil {
				return err
			}
			if jsonOut {
				raw, err := json.Marshal(res)
				if err != nil {
					return err
				}
				_, err = fmt.Fprintln(env.stdout, string(raw))
				return err
			}
			_, err = fmt.Fprintf(env.stdout, "Audit ID: %s\nReview ID: %s\nRevision: %d (%s)\nStatus: %s\nWorkflow ID: %s\n",
				res.Audit.ID, res.Audit.ReviewID, res.Audit.Revision, res.Audit.Mode, res.Audit.Status, res.Audit.WorkflowID)
			if err == nil && res.WorkflowURL != "" {
				_, err = fmt.Fprintf(env.stdout, "Temporal UI: %s\n", res.WorkflowURL)
			}
			return err
		},
	}
	cmd.Flags().StringVar(&mode, "mode", store.AuditModeFull, "Audit mode: full or delta")
	cmd.Flags().IntVar(&revision, "revision", 0, "Target revision (0 uses latest ready revision)")
	cmd.Flags().IntVar(&baseRevision, "base-revision", 0, "Base revision for delta mode (0 uses revision-1)")
	cmd.Flags().StringVar(&reviewersRaw, "reviewers", "", "Optional comma-separated reviewer list override")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print JSON response")
	return cmd
}

func validateReviewWorkerConfig(cfg *reviewWorkerConfig) (map[string]string, error) {
	if cfg == nil {
		return nil, errors.New("worker config is required")
	}
	if cfg.TemporalAddress == "" {
		return nil, errors.New("temporal-address is required")
	}
	if cfg.AgyConcurrency <= 0 || cfg.CodexConcurrency <= 0 {
		return nil, errors.New("reviewer concurrency must be positive")
	}
	if cfg.WorkRoot != "" {
		absRoot, err := filepath.Abs(cfg.WorkRoot)
		if err != nil {
			return nil, fmt.Errorf("resolve work-root: %w", err)
		}
		if err := os.MkdirAll(absRoot, 0o700); err != nil {
			return nil, fmt.Errorf("create work-root: %w", err)
		}
		cfg.WorkRoot = absRoot
	}
	if cfg.Stdout == nil {
		cfg.Stdout = io.Discard
	}
	if len(cfg.Reviewers) == 0 {
		cfg.Reviewers = []string{store.ReviewerAgy, store.ReviewerCodex}
	}

	resolvedBins := make(map[string]string, len(cfg.Reviewers))
	cleanReviewers := make([]string, 0, len(cfg.Reviewers))
	for _, r := range cfg.Reviewers {
		norm, err := store.NormalizeReviewerName(r)
		if err != nil {
			return nil, err
		}
		if _, exists := resolvedBins[norm]; exists {
			continue
		}
		var rawBin string
		switch norm {
		case store.ReviewerAgy:
			rawBin = cmp.Or(cfg.AgyCmd, "agy")
		case store.ReviewerCodex:
			rawBin = cmp.Or(cfg.CodexCmd, "codex")
		default:
			rawBin = norm
		}
		resolved, err := exec.LookPath(rawBin)
		if err != nil {
			return nil, fmt.Errorf("reviewer %q executable %q not found: %w", norm, rawBin, err)
		}
		resolvedBins[norm] = resolved
		cleanReviewers = append(cleanReviewers, norm)
	}
	cfg.Reviewers = cleanReviewers
	return resolvedBins, nil
}

func runReviewTemporalWorker(ctx context.Context, apiClient *Client, cfg *reviewWorkerConfig) error {
	resolvedBins, err := validateReviewWorkerConfig(cfg)
	if err != nil {
		return err
	}

	wfClient, err := reviewwf.Dial(reviewwf.ClientConfig{
		Address:             cfg.TemporalAddress,
		Namespace:           cfg.TemporalNamespace,
		WorkflowTaskQueue:   cfg.WorkflowTaskQueue,
		ReviewerQueuePrefix: cfg.ReviewerQueuePrefix,
	})
	if err != nil {
		return err
	}
	defer func() { _ = wfClient.Close() }()

	acts := &reviewWorkerActivities{
		client:       apiClient,
		cfg:          cfg,
		resolvedBins: resolvedBins,
	}

	wfWorker := worker.New(wfClient.Raw(), cfg.WorkflowTaskQueue, worker.Options{})
	wfWorker.RegisterWorkflow(reviewwf.ReviewAuditWorkflow)
	wfWorker.RegisterActivityWithOptions(acts.FinalizeAudit, activity.RegisterOptions{Name: reviewwf.ActivityFinalizeAudit})
	wfWorker.RegisterActivityWithOptions(acts.CancelAudit, activity.RegisterOptions{Name: reviewwf.ActivityCancelAudit})

	workers := []worker.Worker{wfWorker}
	for _, reviewer := range cfg.Reviewers {
		conc := cfg.AgyConcurrency
		if reviewer == store.ReviewerCodex {
			conc = cfg.CodexConcurrency
		}
		q := reviewwf.ReviewerTaskQueue(cfg.ReviewerQueuePrefix, reviewer)
		rw := worker.New(wfClient.Raw(), q, worker.Options{
			MaxConcurrentActivityExecutionSize: conc,
		})
		rw.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		rw.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})
		workers = append(workers, rw)
	}

	_, _ = fmt.Fprintf(cfg.Stdout, "review worker connected to %s (namespace=%s workflow_queue=%s reviewers=%s)\n",
		cfg.TemporalAddress, cfg.TemporalNamespace, cfg.WorkflowTaskQueue, strings.Join(cfg.Reviewers, ","))

	runCtx, cancel := context.WithCancel(ctx)
	defer cancel()

	var (
		wg       sync.WaitGroup
		errMu    sync.Mutex
		firstErr error
	)
	for _, w := range workers {
		wg.Go(func() {
			stopCh := make(chan any)
			stopAfter := context.AfterFunc(runCtx, func() {
				close(stopCh)
			})
			defer stopAfter()
			if runErr := w.Run(stopCh); runErr != nil {
				errMu.Lock()
				if firstErr == nil {
					firstErr = runErr
				}
				errMu.Unlock()
				cancel()
			}
		})
	}
	wg.Wait()
	return firstErr
}

type reviewWorkerActivities struct {
	client       *Client
	cfg          *reviewWorkerConfig
	resolvedBins map[string]string
}

func (a *reviewWorkerActivities) RunReviewer(ctx context.Context, in reviewwf.ReviewerTaskInput) (reviewwf.ReviewerTaskResult, error) {
	bin, ok := a.resolvedBins[in.Reviewer]
	if !ok {
		return reviewwf.ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", in.Reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	resumeSession := strings.TrimSpace(in.PriorSessionID)
	if activity.HasHeartbeatDetails(ctx) {
		var prev reviewwf.ReviewerHeartbeat
		if err := activity.GetHeartbeatDetails(ctx, &prev); err == nil && prev.SessionID != "" {
			resumeSession = prev.SessionID
		}
	}

	_, _ = a.client.UpdateReviewAuditRunStatus(ctx, in.ReviewID, in.AuditID, in.Reviewer, &server.UpdateReviewAuditRunRequest{
		Status:       store.AuditRunStatusRunning,
		StageMessage: "Fetching review snapshot",
		SessionID:    resumeSession,
	})

	ws, detail, err := materializeReviewAuditWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, in.ReviewID, in.Revision, in.Mode, in.BaseRevision)
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, in.Reviewer, resumeSession, err, false)
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "audit_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewAuditOutputSchemaJSON), 0o600); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, in.Reviewer, resumeSession, err, false)
	}
	outFile := filepath.Join(ws.jobDir, "audit_output.json")

	prompt := buildReviewerAuditPrompt(&detail, in.Mode, in.BaseRevision, ws.refDir, ws.repoMapDir)
	cliRes, runErr := a.executeCLIWithHeartbeats(ctx, in.ReviewID, in.AuditID, in.Reviewer, &reviewerRunOptions{
		Reviewer:        in.Reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	})
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)

	// If a delta/retry resume failed because the local session no longer exists, retry once fresh inside this attempt.
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && !isAuthExpiredOutput(runErr, cliRes.Stderr, cliRes.FinalText) {
		_ = os.Remove(outFile)
		_, _ = a.client.UpdateReviewAuditRunStatus(ctx, in.ReviewID, in.AuditID, in.Reviewer, &server.UpdateReviewAuditRunRequest{
			Status:       store.AuditRunStatusRunning,
			StageMessage: "Previous session unavailable; starting fresh review session",
		})
		cliRes, runErr = a.executeCLIWithHeartbeats(ctx, in.ReviewID, in.AuditID, in.Reviewer, &reviewerRunOptions{
			Reviewer:   in.Reviewer,
			Binary:     bin,
			AgyMode:    a.cfg.AgyMode,
			Prompt:     prompt,
			WorkDir:    ws.workDir,
			RefDir:     ws.refDir,
			RepoMapDir: ws.repoMapDir,
			SchemaPath: schemaPath,
			OutFile:    outFile,
		})
		sessionID = cmp.Or(cliRes.SessionID, sessionID)
	}

	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.ReviewerTaskResult{}, ctx.Err()
		}
		authExpired := isAuthExpiredOutput(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := formatAgentError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText))
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, in.Reviewer, sessionID, errors.New(errText), authExpired)
	}

	payload, err := decodeStructuredJSON[reviewerAuditPayload](cliRes.FinalText)
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, in.Reviewer, sessionID, errors.New(formatAgentError(err, cliRes.FinalText)), false)
	}

	if _, err := a.client.CompleteReviewAuditRun(ctx, in.ReviewID, in.AuditID, in.Reviewer, &server.CompleteReviewAuditRunRequest{
		SessionID: sessionID,
		SummaryMD: cmp.Or(strings.TrimSpace(payload.SummaryMD), "Review completed."),
		Findings:  payload.Findings,
	}); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, in.Reviewer, sessionID, err, false)
	}

	return reviewwf.ReviewerTaskResult{
		Reviewer:     in.Reviewer,
		SessionID:    sessionID,
		SummaryMD:    strings.TrimSpace(payload.SummaryMD),
		FindingCount: len(payload.Findings),
	}, nil
}

func (a *reviewWorkerActivities) RunReviewerFollowup(ctx context.Context, in reviewwf.FollowupTaskInput) (reviewwf.FollowupTaskResult, error) {
	bin, ok := a.resolvedBins[in.Reviewer]
	if !ok {
		return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", in.Reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	auditDetail, err := a.client.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, err
	}
	var targetFinding *store.ReviewFinding
	for i := range auditDetail.Findings {
		if auditDetail.Findings[i].ID == in.FindingID {
			targetFinding = &auditDetail.Findings[i]
			break
		}
	}
	if targetFinding == nil {
		return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("finding %d not found in audit %s", in.FindingID, in.AuditID),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	ws, detail, err := materializeReviewAuditWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, in.ReviewID, in.Revision, store.AuditModeFull, 0)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, err
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "followup_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewFollowupOutputSchemaJSON), 0o600); err != nil {
		return reviewwf.FollowupTaskResult{}, err
	}
	outFile := filepath.Join(ws.jobDir, "followup_output.json")

	prompt := buildReviewerFollowupPrompt(&detail, targetFinding, in.Author, in.Prompt, ws.refDir, ws.repoMapDir)
	resumeSession := strings.TrimSpace(in.SessionID)
	cliRes, runErr := a.executeCLIWithHeartbeats(ctx, in.ReviewID, in.AuditID, in.Reviewer, &reviewerRunOptions{
		Reviewer:        in.Reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	})
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && !isAuthExpiredOutput(runErr, cliRes.Stderr, cliRes.FinalText) {
		_ = os.Remove(outFile)
		cliRes, runErr = a.executeCLIWithHeartbeats(ctx, in.ReviewID, in.AuditID, in.Reviewer, &reviewerRunOptions{
			Reviewer:   in.Reviewer,
			Binary:     bin,
			AgyMode:    a.cfg.AgyMode,
			Prompt:     prompt,
			WorkDir:    ws.workDir,
			RefDir:     ws.refDir,
			RepoMapDir: ws.repoMapDir,
			SchemaPath: schemaPath,
			OutFile:    outFile,
		})
	}
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)
	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.FollowupTaskResult{}, ctx.Err()
		}
		errText := formatAgentError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText))
		if isAuthExpiredOutput(runErr, cliRes.Stderr, cliRes.FinalText) {
			return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(errText, reviewwf.ErrTypeAuthExpired, runErr)
		}
		return reviewwf.FollowupTaskResult{}, errors.New(errText)
	}

	payload, err := decodeStructuredJSON[reviewerFollowupPayload](cliRes.FinalText)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, errors.New(formatAgentError(err, cliRes.FinalText))
	}
	stance := cmp.Or(strings.ToLower(strings.TrimSpace(payload.Stance)), store.FindingStanceMaintained)
	if _, err := a.client.ReplyReviewFinding(ctx, in.ReviewID, in.AuditID, in.FindingID, &server.ReplyReviewFindingRequest{
		Reviewer:          in.Reviewer,
		SessionID:         sessionID,
		Stance:            stance,
		BodyMD:            strings.TrimSpace(payload.BodyMD),
		UpdatedSeverity:   strings.TrimSpace(payload.UpdatedSeverity),
		UpdatedLikelihood: strings.TrimSpace(payload.UpdatedLikelihood),
		References:        payload.References,
	}); err != nil {
		if isNonRetryableAPIError(err) {
			return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(err.Error(), reviewwf.ErrTypeInvalidInput, err)
		}
		return reviewwf.FollowupTaskResult{}, err
	}

	return reviewwf.FollowupTaskResult{
		Reviewer:  in.Reviewer,
		SessionID: sessionID,
		Stance:    stance,
		BodyMD:    strings.TrimSpace(payload.BodyMD),
	}, nil
}

func (a *reviewWorkerActivities) FinalizeAudit(ctx context.Context, in reviewwf.FinalizeAuditInput) error {
	failed := make([]store.FailedReviewerRun, 0, len(in.FailedReviewers))
	for _, fr := range in.FailedReviewers {
		failed = append(failed, store.FailedReviewerRun{
			Reviewer: fr.Reviewer,
			Error:    fr.Error,
		})
	}
	_, err := a.client.FinalizeReviewAudit(ctx, in.ReviewID, in.AuditID, &server.FinalizeReviewAuditRequest{
		FailedReviewers: failed,
		RebuttalFailure: in.RebuttalFailure,
	})
	return err
}

func (a *reviewWorkerActivities) CancelAudit(ctx context.Context, in reviewwf.CancelAuditInput) error {
	_, err := a.client.CancelReviewAudit(ctx, in.ReviewID, in.AuditID, in.Reason)
	return err
}

func (a *reviewWorkerActivities) executeCLIWithHeartbeats(
	ctx context.Context,
	reviewID, auditID, reviewer string,
	opts *reviewerRunOptions,
) (reviewerCLIResult, error) {
	var (
		mu           sync.Mutex
		latestHB     = reviewwf.ReviewerHeartbeat{SessionID: opts.ResumeSessionID, Stage: "Running " + reviewer}
		lastPushTime time.Time
		lastSentSid  = opts.ResumeSessionID
	)

	recordHB := func(hb reviewwf.ReviewerHeartbeat) {
		// Safe outside Temporal activity context during direct unit tests.
		defer func() { _ = recover() }()
		activity.RecordHeartbeat(ctx, hb)
	}

	hbCtx, stopHB := context.WithCancel(ctx)
	var hbWG sync.WaitGroup
	hbWG.Go(func() {
		ticker := time.NewTicker(reviewHeartbeatInterval)
		defer ticker.Stop()
		for {
			select {
			case <-hbCtx.Done():
				return
			case <-ticker.C:
				mu.Lock()
				hb := latestHB
				mu.Unlock()
				recordHB(hb)
			}
		}
	})

	onProgress := func(sessionID, stage string) {
		mu.Lock()
		if sessionID != "" {
			latestHB.SessionID = sessionID
		}
		if stage != "" {
			latestHB.Stage = stage
		}
		hb := latestHB
		now := time.Now()
		shouldPush := (hb.SessionID != "" && hb.SessionID != lastSentSid) || now.Sub(lastPushTime) >= reviewStatusPushMinGap
		if shouldPush {
			lastPushTime = now
			lastSentSid = hb.SessionID
		}
		mu.Unlock()

		recordHB(hb)
		if shouldPush {
			_, _ = a.client.UpdateReviewAuditRunStatus(ctx, reviewID, auditID, reviewer, &server.UpdateReviewAuditRunRequest{
				Status:       store.AuditRunStatusRunning,
				StageMessage: hb.Stage,
				SessionID:    hb.SessionID,
			})
		}
	}

	res, err := runReviewerCLI(ctx, opts, onProgress)
	stopHB()
	hbWG.Wait()
	return res, err
}

func isNonRetryableAPIError(err error) bool {
	httpErr, ok := errors.AsType[*apiHTTPError](err)
	if !ok {
		return false
	}
	return httpErr.StatusCode == http.StatusBadRequest ||
		httpErr.StatusCode == http.StatusNotFound ||
		httpErr.StatusCode == http.StatusConflict ||
		httpErr.StatusCode == http.StatusUnprocessableEntity
}

func (a *reviewWorkerActivities) handleReviewerError(
	ctx context.Context,
	reviewID, auditID, reviewer, sessionID string,
	err error,
	authExpired bool,
) (reviewwf.ReviewerTaskResult, error) {
	if isNonRetryableAPIError(err) {
		return reviewwf.ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError(err.Error(), reviewwf.ErrTypeInvalidInput, err)
	}
	attempt := int32(1)
	func() {
		defer func() { _ = recover() }()
		attempt = activity.GetInfo(ctx).Attempt
	}()

	isFinal := authExpired || attempt >= 3
	if isFinal {
		_, _ = a.client.FailReviewAuditRun(ctx, reviewID, auditID, reviewer, &server.FailReviewAuditRunRequest{
			SessionID:    sessionID,
			ErrorMessage: err.Error(),
		})
	} else {
		_, _ = a.client.UpdateReviewAuditRunStatus(ctx, reviewID, auditID, reviewer, &server.UpdateReviewAuditRunRequest{
			Status:       store.AuditRunStatusRunning,
			StageMessage: fmt.Sprintf("Attempt %d failed; retrying", attempt),
			SessionID:    sessionID,
		})
	}
	if authExpired {
		return reviewwf.ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError(err.Error(), reviewwf.ErrTypeAuthExpired, err)
	}
	return reviewwf.ReviewerTaskResult{}, err
}

type auditWorkspace struct {
	jobDir     string
	workDir    string
	refDir     string
	repoMapDir string
}

func (ws *auditWorkspace) Close() error {
	if ws != nil && ws.jobDir != "" {
		return os.RemoveAll(ws.jobDir)
	}
	return nil
}

func materializeReviewAuditWorkspace(
	ctx context.Context,
	client *Client,
	workRoot string,
	repoMap map[string]string,
	reviewID string,
	revision int,
	mode string,
	baseRevision int,
) (*auditWorkspace, server.ReviewDetailResponse, error) {
	detail, err := client.GetReviewDetail(ctx, reviewID, revision)
	if err != nil {
		return nil, server.ReviewDetailResponse{}, err
	}

	// Keep a stable per-review root so resumed Codex threads keep a valid working directory across turns.
	baseRoot := cmp.Or(strings.TrimSpace(workRoot), filepath.Join(os.TempDir(), "krakozhia-review-work"))
	stableReviewDir := filepath.Join(baseRoot, sanitizePathToken(reviewID))
	if err := os.MkdirAll(stableReviewDir, 0o700); err != nil {
		return nil, server.ReviewDetailResponse{}, err
	}

	jobDir, err := os.MkdirTemp(stableReviewDir, "job-*")
	if err != nil {
		return nil, server.ReviewDetailResponse{}, err
	}

	repoMapDir := ""
	if mapped, ok := repoMap[detail.Review.Project]; ok {
		if info, statErr := os.Stat(mapped); statErr == nil && info.IsDir() {
			repoMapDir = mapped
		}
	}

	refDir := filepath.Join(stableReviewDir, fmt.Sprintf("rev-%d", detail.Revision.Revision))
	ws := &auditWorkspace{
		jobDir:     jobDir,
		workDir:    stableReviewDir,
		refDir:     refDir,
		repoMapDir: repoMapDir,
	}
	if err := writeReviewSnapshotDir(filepath.Join(refDir, "review"), &detail, 0o400, false); err != nil {
		_ = ws.Close()
		return nil, server.ReviewDetailResponse{}, err
	}

	if mode == store.AuditModeDelta && baseRevision > 0 && baseRevision != detail.Revision.Revision {
		if baseDetail, baseErr := client.GetReviewDetail(ctx, reviewID, baseRevision); baseErr == nil {
			_ = writeReviewSnapshotDir(filepath.Join(refDir, "base_revision"), &baseDetail, 0o400, false)
		}
	}

	return ws, detail, nil
}

func sanitizePathToken(raw string) string {
	var b strings.Builder
	for _, r := range raw {
		if (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') || r == '-' || r == '_' {
			b.WriteRune(r)
		}
	}
	return cmp.Or(b.String(), "review")
}

func writeReviewSnapshotDir(root string, rev *server.ReviewDetailResponse, mode os.FileMode, includeWhyNotes bool) error {
	if err := os.MkdirAll(root, 0o700); err != nil {
		return err
	}
	type reviewFileSummary struct {
		Path          string `json:"path"`
		OldPath       string `json:"old_path,omitempty"`
		ChangeType    string `json:"change_type"`
		Language      string `json:"language,omitempty"`
		AddedLines    int    `json:"added_lines"`
		DeletedLines  int    `json:"deleted_lines"`
		OmittedReason string `json:"omitted_reason,omitempty"`
	}
	fileSummaries := make([]reviewFileSummary, 0, len(rev.Files))
	var manifest strings.Builder
	fmt.Fprintf(&manifest, "# Review: %s (%s)\n\n", rev.Review.Title, rev.Review.ID)
	fmt.Fprintf(&manifest, "- Project: `%s`\n- Branch: `%s` -> `%s`\n- Revision: %d\n- Status: `%s`\n\n## Files\n\n",
		rev.Review.Project, rev.Review.Branch, rev.Review.BaseRef, rev.Revision.Revision, rev.Review.Status)

	for i := range rev.Files {
		f := &rev.Files[i]
		cleanPath, err := store.ValidateRelativePath(f.Path)
		if err != nil {
			return err
		}
		fileSummaries = append(fileSummaries, reviewFileSummary{
			Path:          cleanPath,
			OldPath:       f.OldPath,
			ChangeType:    f.ChangeType,
			Language:      f.Language,
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			OmittedReason: f.OmittedReason,
		})
		fmt.Fprintf(&manifest, "- `%s` (%s, +%d -%d)\n", cleanPath, f.ChangeType, f.AddedLines, f.DeletedLines)

		if f.ChangeType != store.FileChangeDeleted && f.AfterContent != "" && len(f.AfterContent) <= maxMaterializedFileSize {
			if err := safeWriteUnderRoot(root, "files/"+cleanPath, []byte(f.AfterContent), mode); err != nil {
				return err
			}
		}
		if f.BeforeContent != "" && len(f.BeforeContent) <= maxMaterializedFileSize {
			if err := safeWriteUnderRoot(root, "before/"+cleanPath, []byte(f.BeforeContent), mode); err != nil {
				return err
			}
		}
		if f.UnifiedDiff != "" && len(f.UnifiedDiff) <= maxMaterializedFileSize {
			if err := safeWriteUnderRoot(root, "diffs/"+cleanPath+".patch", []byte(f.UnifiedDiff), mode); err != nil {
				return err
			}
		}
	}

	var whyNotes []store.ReviewWhyNote
	if includeWhyNotes {
		whyNotes = rev.WhyNotes
	}
	metaBytes, err := json.Marshal(struct {
		Review   store.Review                `json:"review"`
		Revision store.ReviewRevision        `json:"revision"`
		Files    []reviewFileSummary         `json:"files"`
		WhyNotes []store.ReviewWhyNote       `json:"why_notes,omitempty"`
		Comments []store.ReviewCommentThread `json:"comments"`
	}{
		Review:   rev.Review,
		Revision: rev.Revision,
		Files:    fileSummaries,
		WhyNotes: whyNotes,
		Comments: rev.Comments,
	})
	if err != nil {
		return err
	}
	if err := safeWriteUnderRoot(root, "review.json", metaBytes, mode); err != nil {
		return err
	}
	return safeWriteUnderRoot(root, "manifest.md", []byte(manifest.String()), mode)
}
