// Package reviewworker implements the local Temporal worker for multi-agent code reviews.
package reviewworker

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/client"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/worker"
	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/gitdiff"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerskills"
	"github.com/rustatian/krakozhia/skills"
)

// Default workstation review worker settings.
const (
	DefaultTemporalAddr = "127.0.0.1:7233"
	DefaultAgyMode      = "plan"
)

const (
	reviewHeartbeatInterval         = 15 * time.Second
	reviewStatusPushMinGap          = 5 * time.Second
	reviewStatusPushTimeout         = 3 * time.Second
	reviewPromptPushTimeout         = 15 * time.Second
	reviewWorkflowWorkerStopTimeout = 15 * time.Second
	reviewActivityWorkerStopTimeout = reviewwf.DefaultReviewerRunTimeout
	workflowWorkerInitialBackoff    = 2 * time.Second
	workflowWorkerMaxBackoff        = 30 * time.Second
	workflowWorkerHealthyReset      = 30 * time.Second
	defaultReviewerMaxAttempts      = int32(3)
)

// WorkflowCallbacks persists workflow-level audit lifecycle transitions for ReviewAuditWorkflow.
type WorkflowCallbacks interface {
	PlanAuditGate(ctx context.Context, in reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error)
	ApplyAuditPlan(ctx context.Context, in reviewwf.ApplyAuditPlanInput) error
	ValidateAuditAnchors(ctx context.Context, in reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error)
	ApplyAuditSynthesis(ctx context.Context, in reviewwf.ApplyAuditSynthesisInput) error
	SkipAuditSynthesizer(ctx context.Context, in reviewwf.SkipSynthesizerInput) error
	FinalizeAudit(ctx context.Context, in *store.FinalizeReviewAuditInput) ([]store.ReviewAuditRun, error)
	CancelAudit(ctx context.Context, reviewID, auditID, reason string) error
	RecordFailedFollowup(ctx context.Context, in *store.RecordReviewFindingReplyInput) error
}

var errServerWorkflowWorkerRequired = fmt.Errorf("%w: review graph workflow activities must run inside krakozhia server (KRAKOZHIA_TEMPORAL_WORKFLOW_WORKER=true); run standalone workers with --disable-workflow-worker", store.ErrInvalidInput)

type apiWorkflowCallbacks struct {
	client *apiclient.Client
}

func (apiWorkflowCallbacks) PlanAuditGate(context.Context, reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error) {
	return reviewwf.AuditGateResult{}, errServerWorkflowWorkerRequired
}

func (apiWorkflowCallbacks) ApplyAuditPlan(context.Context, reviewwf.ApplyAuditPlanInput) error {
	return errServerWorkflowWorkerRequired
}

func (apiWorkflowCallbacks) ValidateAuditAnchors(context.Context, reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error) {
	return reviewwf.AnchorValidationResult{}, errServerWorkflowWorkerRequired
}

func (apiWorkflowCallbacks) ApplyAuditSynthesis(context.Context, reviewwf.ApplyAuditSynthesisInput) error {
	return errServerWorkflowWorkerRequired
}

func (apiWorkflowCallbacks) SkipAuditSynthesizer(context.Context, reviewwf.SkipSynthesizerInput) error {
	return errServerWorkflowWorkerRequired
}

func (c apiWorkflowCallbacks) FinalizeAudit(ctx context.Context, in *store.FinalizeReviewAuditInput) ([]store.ReviewAuditRun, error) {
	res, err := c.client.FinalizeReviewAudit(ctx, in.ReviewID, in.AuditID, &api.FinalizeReviewAuditRequest{
		FailedReviewers: in.FailedReviewers,
		RebuttalFailure: in.RebuttalFailure,
	})
	if err != nil {
		return nil, err
	}
	return res.Runs, nil
}

func (c apiWorkflowCallbacks) CancelAudit(ctx context.Context, reviewID, auditID, reason string) error {
	_, err := c.client.CancelReviewAudit(ctx, reviewID, auditID, reason)
	return err
}

func (c apiWorkflowCallbacks) RecordFailedFollowup(ctx context.Context, in *store.RecordReviewFindingReplyInput) error {
	_, err := c.client.ReplyReviewFinding(ctx, in.ReviewID, in.AuditID, in.FindingID, &api.ReplyReviewFindingRequest{
		ReplyToMessageID: in.ReplyToMessageID,
		Reviewer:         in.Reviewer,
		Stance:           in.Stance,
		BodyMD:           in.BodyMD,
	})
	return err
}

// Config configures the local Temporal multi-agent review worker.
type Config struct {
	TemporalAddress       string
	TemporalNamespace     string
	WorkflowTaskQueue     string
	ReviewerQueuePrefix   string
	DisableWorkflowWorker bool
	Reviewers             []string
	AgyCmd                string
	AgyMode               string
	CodexCmd              string
	AgyConcurrency        int
	CodexConcurrency      int
	WorkRoot              string
	RepoMap               map[string]string
	SkillsDirs            []string
	GitHubToken           string
	GitHubOwnerTokens     map[string]string
	GitBin                string
	Stdout                io.Writer
}

func reviewerConcurrency(cfg *Config, reviewer string) int {
	if reviewer == store.ReviewerCodex {
		return cfg.CodexConcurrency
	}
	return cfg.AgyConcurrency
}

func validateConfig(cfg *Config) (map[string]string, error) {
	if cfg == nil {
		return nil, errors.New("worker config is required")
	}
	if cfg.TemporalAddress == "" {
		return nil, errors.New("temporal-address is required")
	}
	if !cfg.DisableWorkflowWorker {
		cfg.WorkflowTaskQueue = cmp.Or(strings.TrimSpace(cfg.WorkflowTaskQueue), reviewwf.DefaultWorkflowTaskQueue)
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
		if reviewerConcurrency(cfg, norm) <= 0 {
			return nil, fmt.Errorf("%s concurrency must be positive", norm)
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
	if cfg.GitBin == "" {
		if resolvedGit, gitErr := exec.LookPath("git"); gitErr == nil {
			cfg.GitBin = resolvedGit
		} else {
			slog.Warn("git executable not found; GitHub base_sha repository overlays disabled", "error", gitErr)
		}
	}
	return resolvedBins, nil
}

type workflowWorkerHandle interface {
	Stop()
}

func newWorkflowWorker(
	tc client.Client,
	taskQueue string,
	callbacks WorkflowCallbacks,
	onFatalError func(error),
) worker.Worker {
	acts := &workflowActivities{callbacks: callbacks}
	wfWorker := worker.New(tc, taskQueue, worker.Options{
		WorkerStopTimeout:           reviewWorkflowWorkerStopTimeout,
		DisableRegistrationAliasing: true,
		OnFatalError:                onFatalError,
	})
	wfWorker.RegisterWorkflow(reviewwf.ReviewAuditWorkflow)
	wfWorker.RegisterActivityWithOptions(acts.PlanAuditGate, activity.RegisterOptions{Name: reviewwf.ActivityPlanAuditGate})
	wfWorker.RegisterActivityWithOptions(acts.ApplyAuditPlan, activity.RegisterOptions{Name: reviewwf.ActivityApplyAuditPlan})
	wfWorker.RegisterActivityWithOptions(acts.ValidateAuditAnchors, activity.RegisterOptions{Name: reviewwf.ActivityValidateAnchors})
	wfWorker.RegisterActivityWithOptions(acts.ApplyAuditSynthesis, activity.RegisterOptions{Name: reviewwf.ActivityApplyAuditSynthesis})
	wfWorker.RegisterActivityWithOptions(acts.SkipAuditSynthesizer, activity.RegisterOptions{Name: reviewwf.ActivitySkipSynthesizer})
	wfWorker.RegisterActivityWithOptions(acts.FinalizeAudit, activity.RegisterOptions{Name: reviewwf.ActivityFinalizeAudit})
	wfWorker.RegisterActivityWithOptions(acts.CancelAudit, activity.RegisterOptions{Name: reviewwf.ActivityCancelAudit})
	wfWorker.RegisterActivityWithOptions(acts.FailFollowup, activity.RegisterOptions{Name: reviewwf.ActivityFailFollowup})
	return wfWorker
}

// RunWorkflowWorker runs the pure-Go ReviewAuditWorkflow worker and retries transient start or fatal failures until ctx is canceled.
func RunWorkflowWorker(
	ctx context.Context,
	wfClient *reviewwf.Client,
	callbacks WorkflowCallbacks,
	logger *slog.Logger,
) error {
	if wfClient == nil || wfClient.Raw() == nil {
		return errors.New("temporal client is required")
	}
	if callbacks == nil {
		return errors.New("workflow callbacks are required")
	}
	taskQueue := cmp.Or(strings.TrimSpace(wfClient.WorkflowTaskQueue()), reviewwf.DefaultWorkflowTaskQueue)
	logger = cmp.Or(logger, slog.Default())
	startFn := func() (workflowWorkerHandle, <-chan error, error) {
		fatalCh := make(chan error, 1)
		// Construct a fresh worker on each attempt because SDK Start() memoizes errors via sync.OnceValue.
		w := newWorkflowWorker(wfClient.Raw(), taskQueue, callbacks, func(err error) {
			select {
			case fatalCh <- err:
			default:
			}
		})
		if err := w.Start(); err != nil {
			return nil, nil, err
		}
		logger.Info("temporal review workflow worker started", "task_queue", taskQueue, "namespace", wfClient.Namespace())
		return w, fatalCh, nil
	}
	runWorkflowWorkerLoop(ctx, startFn, logger, taskQueue, workflowWorkerInitialBackoff, workflowWorkerMaxBackoff)
	return nil
}

func runWorkflowWorkerLoop(
	ctx context.Context,
	startFn func() (workflowWorkerHandle, <-chan error, error),
	logger *slog.Logger,
	taskQueue string,
	initialBackoff time.Duration,
	maxBackoff time.Duration,
) {
	backoff := initialBackoff
	for {
		if ctx.Err() != nil {
			return
		}
		w, fatalCh, err := startFn()
		msg := "temporal review workflow worker start failed; retrying"
		if err == nil {
			startedAt := time.Now()
			select {
			case <-ctx.Done():
				w.Stop()
				return
			case err = <-fatalCh:
				w.Stop()
				if time.Since(startedAt) >= workflowWorkerHealthyReset {
					backoff = initialBackoff
				}
				msg = "temporal review workflow worker stopped with fatal error; retrying"
			}
		}
		if ctx.Err() != nil {
			return
		}
		logger.Warn(msg, "task_queue", taskQueue, "backoff", backoff, "error", err)
		if !waitForRetry(ctx, backoff) {
			return
		}
		backoff = min(backoff*2, maxBackoff)
	}
}

func waitForRetry(ctx context.Context, delay time.Duration) bool {
	timer := time.NewTimer(delay)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return false
	case <-timer.C:
		return true
	}
}

// Run connects to Temporal and polls the review workflow (unless disabled) and per-reviewer activity queues until ctx is canceled.
func Run(ctx context.Context, apiClient *apiclient.Client, cfg *Config) error {
	resolvedBins, err := validateConfig(cfg)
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
		repoFetchCfg: repoFetchConfig{
			gitBin:      cfg.GitBin,
			token:       cfg.GitHubToken,
			ownerTokens: cfg.GitHubOwnerTokens,
		},
	}

	workers := make([]worker.Worker, 0, len(cfg.Reviewers)+1)
	if !cfg.DisableWorkflowWorker {
		workers = append(workers, newWorkflowWorker(wfClient.Raw(), cfg.WorkflowTaskQueue, apiWorkflowCallbacks{client: apiClient}, nil))
	}
	for _, reviewer := range cfg.Reviewers {
		conc := reviewerConcurrency(cfg, reviewer)
		q := reviewwf.ReviewerTaskQueue(cfg.ReviewerQueuePrefix, reviewwf.Reviewer(reviewer))
		rw := worker.New(wfClient.Raw(), q, worker.Options{
			MaxConcurrentActivityExecutionSize: conc,
			DisableWorkflowWorker:              true,
			WorkerStopTimeout:                  reviewActivityWorkerStopTimeout,
			DisableRegistrationAliasing:        true,
		})
		rw.RegisterActivityWithOptions(acts.RunReviewer, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewer})
		rw.RegisterActivityWithOptions(acts.RunReviewerFollowup, activity.RegisterOptions{Name: reviewwf.ActivityRunReviewerFollowup})
		if reviewer == store.ReviewerAgy {
			rw.RegisterActivityWithOptions(acts.PlanAudit, activity.RegisterOptions{Name: reviewwf.ActivityPlanAudit})
			rw.RegisterActivityWithOptions(acts.SynthesizeAudit, activity.RegisterOptions{Name: reviewwf.ActivitySynthesizeAudit})
		}
		workers = append(workers, rw)
	}

	if cfg.DisableWorkflowWorker {
		_, _ = fmt.Fprintf(cfg.Stdout, "review worker connected to %s (namespace=%s workflow_worker=disabled reviewers=%s)\n",
			cfg.TemporalAddress, cfg.TemporalNamespace, strings.Join(cfg.Reviewers, ","))
	} else {
		_, _ = fmt.Fprintf(cfg.Stdout, "review worker connected to %s (namespace=%s workflow_queue=%s reviewers=%s)\n",
			cfg.TemporalAddress, cfg.TemporalNamespace, cfg.WorkflowTaskQueue, strings.Join(cfg.Reviewers, ","))
	}

	stopLogDone := make(chan struct{})
	stopLog := context.AfterFunc(ctx, func() {
		defer close(stopLogDone)
		_, _ = fmt.Fprintf(cfg.Stdout, "review worker shutting down; draining in-flight activities (stop_timeout=%s)\n", reviewActivityWorkerStopTimeout)
	})
	defer func() {
		if !stopLog() {
			<-stopLogDone
		}
	}()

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
	client       *apiclient.Client
	cfg          *Config
	resolvedBins map[string]string
	repoFetchCfg repoFetchConfig
}

func (a *reviewWorkerActivities) RunReviewer(ctx context.Context, in reviewwf.ReviewerTaskInput) (reviewwf.ReviewerTaskResult, error) {
	reviewer := string(in.Reviewer)
	nodeKey := cmp.Or(strings.TrimSpace(in.NodeKey), reviewer)
	bin, ok := a.resolvedBins[reviewer]
	if !ok {
		return reviewwf.ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	resumeSession := loadHeartbeatSession(ctx, in.PriorSessionID)
	hb := startActivityHeartbeater(ctx, a.client, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, "Fetching review snapshot")
	defer hb.Close()
	hb.PushStatus(ctx, resumeSession, "Fetching review snapshot")

	ws, detail, err := materializeReviewAuditNodeWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, a.repoFetchCfg, workspaceRequest{
		auditID:      in.AuditID,
		reviewer:     reviewer,
		nodeKey:      nodeKey,
		lens:         cmp.Or(strings.TrimSpace(in.Lens), reviewwf.LensSlugForNodeKey(nodeKey)),
		skillNames:   in.AssignedSkills,
		reviewID:     in.ReviewID,
		revision:     in.Revision,
		mode:         string(in.Mode),
		baseRevision: in.BaseRevision,
	})
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, err, reviewerErrorHints{})
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "audit_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewAuditOutputSchemaJSON), 0o600); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, err, reviewerErrorHints{})
	}
	outFile := filepath.Join(ws.jobDir, "audit_output.json")

	codexProfile := strings.TrimSpace(in.CodexProfile)
	if normalizeAgentKind(reviewer, bin) == store.ReviewerCodex && resumeSession == "" {
		effort := strings.TrimSpace(in.ReasoningEffort)
		if effort != "" {
			prof, profErr := ensureCodexEffortProfile(effort)
			if profErr != nil {
				return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, profErr, reviewerErrorHints{})
			}
			codexProfile = prof
		}
	}

	var prompt string
	if strings.TrimSpace(in.Lens) != "" && normalizeAgentKind(reviewer, bin) != store.ReviewerCodex {
		prompt = buildSpecialistAuditPrompt(in, &detail, ws)
	} else {
		prompt = buildReviewerAuditPrompt(reviewer, &detail, string(in.Mode), in.BaseRevision, ws)
	}
	hb.Update(ctx, resumeSession, "Running "+nodeKey)
	{
		snapCtx, snapCancel := context.WithTimeout(ctx, reviewPromptPushTimeout)
		_, snapErr := a.client.UpdateReviewAuditRunStatus(snapCtx, in.ReviewID, in.AuditID, reviewer, &api.UpdateReviewAuditRunRequest{
			NodeKey:         nodeKey,
			Status:          store.AuditRunStatusRunning,
			StageMessage:    "Running " + nodeKey,
			SessionID:       resumeSession,
			PromptMD:        prompt,
			InjectedContext: ws.injectedContext,
		})
		snapCancel()
		if snapErr != nil {
			slog.Warn("failed to record Pass 1 audit prompt snapshot",
				"review_id", in.ReviewID,
				"audit_id", in.AuditID,
				"node_key", nodeKey,
				"error", snapErr,
			)
			return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, snapErr, reviewerErrorHints{})
		}
	}
	cliRes, runErr := runReviewerCLI(ctx, &reviewerRunOptions{
		Reviewer:        reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Model:           in.Model,
		ReasoningEffort: in.ReasoningEffort,
		EnableSubagents: in.EnableSubagents,
		CodexProfile:    codexProfile,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	}, func(sessionID, stage string) {
		hb.Update(ctx, sessionID, stage)
	})
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)

	// If a delta/retry resume failed because the local session no longer exists, retry once fresh inside this attempt unless the worker is draining.
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && canFallbackToFreshSession(runErr, cliRes.Stderr, cliRes.FinalText) {
		if isWorkerStopping(ctx) {
			return reviewwf.ReviewerTaskResult{}, worker.ErrWorkerShutdown
		}
		_ = os.Remove(outFile)
		hb.ResetSession(ctx, "Previous session unavailable; starting fresh review session")
		if isWorkerStopping(ctx) {
			return reviewwf.ReviewerTaskResult{}, worker.ErrWorkerShutdown
		}
		freshProfile := codexProfile
		if normalizeAgentKind(reviewer, bin) == store.ReviewerCodex && freshProfile == "" && strings.TrimSpace(in.ReasoningEffort) != "" {
			if prof, profErr := ensureCodexEffortProfile(in.ReasoningEffort); profErr == nil {
				freshProfile = prof
			}
		}
		cliRes, runErr = runReviewerCLI(ctx, &reviewerRunOptions{
			Reviewer:        reviewer,
			Binary:          bin,
			AgyMode:         a.cfg.AgyMode,
			Model:           in.Model,
			ReasoningEffort: in.ReasoningEffort,
			EnableSubagents: in.EnableSubagents,
			CodexProfile:    freshProfile,
			Prompt:          prompt,
			WorkDir:         ws.workDir,
			RefDir:          ws.refDir,
			RepoMapDir:      ws.repoMapDir,
			SkillDirs:       ws.skillDirs,
			SchemaPath:      schemaPath,
			OutFile:         outFile,
		}, func(sessionID, stage string) {
			hb.Update(ctx, sessionID, stage)
		})
		sessionID = cmp.Or(cliRes.SessionID, sessionID)
	}

	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.ReviewerTaskResult{}, context.Cause(ctx)
		}
		hints := classifyCLIFailureHints(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := secrets.FormatRedactedError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText), secrets.DefaultErrorExcerptRunes)
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, sessionID, errors.New(errText), hints)
	}

	redactedOutputErr := func(err error) error {
		return errors.New(secrets.FormatRedactedError(err, cmp.Or(cliRes.FinalText, cliRes.Stderr), secrets.DefaultErrorExcerptRunes))
	}
	payload, err := decodeStructuredJSON[reviewerAuditPayload](cliRes.FinalText)
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, sessionID, redactedOutputErr(err), reviewerErrorHints{})
	}
	if strings.TrimSpace(payload.SummaryMD) == "" && payload.Findings == nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, sessionID, redactedOutputErr(errors.New("reviewer returned incomplete audit payload")), reviewerErrorHints{})
	}

	hb.Update(ctx, sessionID, "Uploading findings")
	if _, err := a.client.CompleteReviewAuditRun(ctx, in.ReviewID, in.AuditID, reviewer, &api.CompleteReviewAuditRunRequest{
		NodeKey:   nodeKey,
		SessionID: sessionID,
		SummaryMD: cmp.Or(strings.TrimSpace(payload.SummaryMD), "Review completed."),
		Findings:  payload.Findings,
	}); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, nodeKey, sessionID, err, reviewerErrorHints{})
	}

	return reviewwf.ReviewerTaskResult{
		Reviewer:  in.Reviewer,
		NodeKey:   nodeKey,
		SessionID: sessionID,
	}, nil
}

func (a *reviewWorkerActivities) PlanAudit(ctx context.Context, in reviewwf.PlanAuditTaskInput) (reviewwf.PlanAuditTaskResult, error) {
	bin, ok := a.resolvedBins[store.ReviewerAgy]
	if !ok {
		return reviewwf.PlanAuditTaskResult{}, temporal.NewNonRetryableApplicationError(
			"agy reviewer is not configured on this worker",
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}
	model := cmp.Or(strings.TrimSpace(in.Model), reviewwf.ModelGeminiNeonHigh)
	hb := startActivityHeartbeater(ctx, a.client, in.ReviewID, in.AuditID, store.ReviewerAgy, reviewwf.NodeKeyPlanner, "", "Planning specialist graph")
	defer hb.Close()
	hb.PushStatus(ctx, "", "Planning specialist graph")

	ws, detail, err := materializeReviewAuditNodeWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, a.repoFetchCfg, workspaceRequest{
		auditID:      in.AuditID,
		reviewer:     store.ReviewerAgy,
		nodeKey:      reviewwf.NodeKeyPlanner,
		reviewID:     in.ReviewID,
		revision:     in.Revision,
		mode:         string(in.Mode),
		baseRevision: in.BaseRevision,
	})
	if err != nil {
		return reviewwf.PlanAuditTaskResult{}, classifyAPIError(ctx, err)
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "planner_schema.json")
	if err := os.WriteFile(schemaPath, []byte(plannerOutputSchemaJSON), 0o600); err != nil {
		return reviewwf.PlanAuditTaskResult{}, err
	}
	outFile := filepath.Join(ws.jobDir, "planner_output.json")
	prompt := buildPlannerPrompt(in, &detail, ws)

	promptCtx, promptCancel := context.WithTimeout(ctx, reviewPromptPushTimeout)
	_, promptErr := a.client.RecordReviewAuditPrompt(promptCtx, &store.RecordReviewAuditPromptInput{
		ReviewID:        in.ReviewID,
		AuditID:         in.AuditID,
		NodeKey:         reviewwf.NodeKeyPlanner,
		Phase:           store.ReviewAuditPromptPhasePlanner,
		PromptMD:        prompt,
		InjectedContext: ws.injectedContext,
	})
	promptCancel()
	if promptErr != nil {
		return reviewwf.PlanAuditTaskResult{}, classifyAPIError(ctx, promptErr)
	}

	cliRes, runErr := runReviewerCLI(ctx, &reviewerRunOptions{
		Reviewer:        store.ReviewerAgy,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Model:           model,
		ReasoningEffort: in.ReasoningEffort,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
	}, func(sessionID, stage string) {
		hb.Update(ctx, sessionID, stage)
	})
	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.PlanAuditTaskResult{}, context.Cause(ctx)
		}
		hints := classifyCLIFailureHints(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := secrets.FormatRedactedError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText), secrets.DefaultErrorExcerptRunes)
		return reviewwf.PlanAuditTaskResult{}, wrapCLIFailureError(errText, nil, hints)
	}
	plan, err := decodeStructuredJSON[reviewwf.AuditPlan](cliRes.FinalText)
	if err != nil {
		return reviewwf.PlanAuditTaskResult{}, errors.New(secrets.FormatRedactedError(err, cmp.Or(cliRes.FinalText, cliRes.Stderr), secrets.DefaultErrorExcerptRunes))
	}
	return reviewwf.PlanAuditTaskResult{
		SessionID: cliRes.SessionID,
		Plan:      plan,
	}, nil
}

type rawFindingForSynthesis struct {
	ID             int64  `json:"id"`
	NodeKey        string `json:"node_key"`
	Reviewer       string `json:"reviewer"`
	Severity       string `json:"severity"`
	Likelihood     string `json:"likelihood"`
	Category       string `json:"category"`
	FilePath       string `json:"file_path,omitempty"`
	Side           string `json:"side,omitempty"`
	StartLine      int    `json:"start_line,omitzero"`
	EndLine        int    `json:"end_line,omitzero"`
	CodeSnippet    string `json:"code_snippet,omitempty"`
	Title          string `json:"title"`
	BodyMD         string `json:"body_md"`
	TriggerMD      string `json:"trigger_md,omitempty"`
	AnchorVerified *bool  `json:"anchor_verified,omitempty"`
}

func (a *reviewWorkerActivities) SynthesizeAudit(ctx context.Context, in reviewwf.SynthesizeAuditTaskInput) (reviewwf.SynthesizeAuditResult, error) {
	bin, ok := a.resolvedBins[store.ReviewerAgy]
	if !ok {
		return reviewwf.SynthesizeAuditResult{}, temporal.NewNonRetryableApplicationError(
			"agy reviewer is not configured on this worker",
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}
	model := cmp.Or(strings.TrimSpace(in.Model), reviewwf.ModelGeminiHeliumMedium)
	hb := startActivityHeartbeater(ctx, a.client, in.ReviewID, in.AuditID, store.ReviewerAgy, reviewwf.NodeKeySynthesizer, "", "Synthesizing raw findings")
	defer hb.Close()
	hb.PushStatus(ctx, "", "Synthesizing raw findings")

	auditDetail, err := a.client.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return reviewwf.SynthesizeAuditResult{}, classifyAPIError(ctx, err)
	}
	ws, detail, err := materializeReviewAuditNodeWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, a.repoFetchCfg, workspaceRequest{
		auditID:      in.AuditID,
		reviewer:     store.ReviewerAgy,
		nodeKey:      reviewwf.NodeKeySynthesizer,
		reviewID:     in.ReviewID,
		revision:     in.Revision,
		mode:         string(in.Mode),
		baseRevision: in.BaseRevision,
	})
	if err != nil {
		return reviewwf.SynthesizeAuditResult{}, classifyAPIError(ctx, err)
	}
	defer func() { _ = ws.Close() }()

	rawFindings := make([]rawFindingForSynthesis, 0, len(auditDetail.Findings))
	for i := range auditDetail.Findings {
		f := &auditDetail.Findings[i]
		rawFindings = append(rawFindings, rawFindingForSynthesis{
			ID:             f.ID,
			NodeKey:        cmp.Or(f.NodeKey, f.Reviewer),
			Reviewer:       f.Reviewer,
			Severity:       f.Severity,
			Likelihood:     f.Likelihood,
			Category:       f.Category,
			FilePath:       f.FilePath,
			Side:           f.Side,
			StartLine:      f.StartLine,
			EndLine:        f.EndLine,
			CodeSnippet:    f.CodeSnippet,
			Title:          f.Title,
			BodyMD:         f.BodyMD,
			TriggerMD:      f.TriggerMD,
			AnchorVerified: f.AnchorVerified,
		})
	}
	rawJSON, err := json.MarshalIndent(rawFindings, "", "  ")
	if err != nil {
		return reviewwf.SynthesizeAuditResult{}, err
	}
	rawPath := filepath.Join(ws.jobDir, "RAW_FINDINGS.json")
	if err := os.WriteFile(rawPath, rawJSON, 0o600); err != nil {
		return reviewwf.SynthesizeAuditResult{}, err
	}

	schemaPath := filepath.Join(ws.jobDir, "synthesizer_schema.json")
	if err := os.WriteFile(schemaPath, []byte(synthesizerOutputSchemaJSON), 0o600); err != nil {
		return reviewwf.SynthesizeAuditResult{}, err
	}
	outFile := filepath.Join(ws.jobDir, "synthesizer_output.json")
	prompt := buildSynthesizerPrompt(&detail, string(in.Mode), in.BaseRevision, ws, rawPath, len(rawFindings))

	promptCtx, promptCancel := context.WithTimeout(ctx, reviewPromptPushTimeout)
	_, promptErr := a.client.RecordReviewAuditPrompt(promptCtx, &store.RecordReviewAuditPromptInput{
		ReviewID:        in.ReviewID,
		AuditID:         in.AuditID,
		NodeKey:         reviewwf.NodeKeySynthesizer,
		Phase:           store.ReviewAuditPromptPhaseSynthesizer,
		PromptMD:        prompt,
		InjectedContext: ws.injectedContext,
	})
	promptCancel()
	if promptErr != nil {
		return reviewwf.SynthesizeAuditResult{}, classifyAPIError(ctx, promptErr)
	}

	cliRes, runErr := runReviewerCLI(ctx, &reviewerRunOptions{
		Reviewer:        store.ReviewerAgy,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Model:           model,
		ReasoningEffort: in.ReasoningEffort,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
	}, func(sessionID, stage string) {
		hb.Update(ctx, sessionID, stage)
	})
	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.SynthesizeAuditResult{}, context.Cause(ctx)
		}
		hints := classifyCLIFailureHints(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := secrets.FormatRedactedError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText), secrets.DefaultErrorExcerptRunes)
		return reviewwf.SynthesizeAuditResult{}, wrapCLIFailureError(errText, nil, hints)
	}
	synth, err := decodeStructuredJSON[reviewwf.SynthesizeAuditResult](cliRes.FinalText)
	if err != nil {
		return reviewwf.SynthesizeAuditResult{}, errors.New(secrets.FormatRedactedError(err, cmp.Or(cliRes.FinalText, cliRes.Stderr), secrets.DefaultErrorExcerptRunes))
	}
	synth.FailedMessage = ""
	synth.SessionID = cliRes.SessionID
	return synth, nil
}

func (a *reviewWorkerActivities) RunReviewerFollowup(ctx context.Context, in reviewwf.FollowupTaskInput) (reviewwf.FollowupTaskResult, error) {
	reviewer := string(in.Reviewer)
	nodeKey := cmp.Or(strings.TrimSpace(in.NodeKey), reviewer)
	bin, ok := a.resolvedBins[reviewer]
	if !ok {
		return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	resumeSession := loadHeartbeatSession(ctx, in.SessionID)
	hb := startActivityHeartbeater(ctx, nil, in.ReviewID, in.AuditID, reviewer, nodeKey, resumeSession, "Loading follow-up context")
	defer hb.Close()

	auditDetail, err := a.client.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, err)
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

	// Idempotency fast-path: if a previous attempt already persisted a reply for this prompt message, return immediately.
	for i := range targetFinding.Messages {
		m := &targetFinding.Messages[i]
		if m.Author == store.FindingMessageAuthorReviewer && in.MessageID > 0 && m.ReplyToMessageID == in.MessageID {
			persistedSession := ""
			for j := range auditDetail.Runs {
				if cmp.Or(auditDetail.Runs[j].NodeKey, auditDetail.Runs[j].Reviewer) == nodeKey {
					persistedSession = strings.TrimSpace(auditDetail.Runs[j].SessionID)
					break
				}
			}
			return reviewwf.FollowupTaskResult{
				Reviewer:  in.Reviewer,
				NodeKey:   nodeKey,
				SessionID: cmp.Or(persistedSession, resumeSession),
			}, nil
		}
	}

	promptText := ""
	for i := range targetFinding.Messages {
		if targetFinding.Messages[i].ID == in.MessageID {
			promptText = strings.TrimSpace(targetFinding.Messages[i].BodyMD)
			break
		}
	}
	if promptText == "" {
		return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("follow-up message %d not found on finding %d", in.MessageID, in.FindingID),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	ws, detail, err := materializeReviewAuditNodeWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, a.repoFetchCfg, workspaceRequest{
		auditID:      in.AuditID,
		reviewer:     reviewer,
		nodeKey:      nodeKey,
		lens:         cmp.Or(strings.TrimSpace(in.Lens), reviewwf.LensSlugForNodeKey(nodeKey)),
		reviewID:     in.ReviewID,
		revision:     in.Revision,
		mode:         auditDetail.Audit.Mode,
		baseRevision: auditDetail.Audit.BaseRevision,
	})
	if err != nil {
		return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, err)
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "followup_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewFollowupOutputSchemaJSON), 0o600); err != nil {
		return reviewwf.FollowupTaskResult{}, err
	}
	outFile := filepath.Join(ws.jobDir, "followup_output.json")

	nonCodex := normalizeAgentKind(reviewer, "") != store.ReviewerCodex
	recordFollowup := func(promptMD string) error {
		promptCtx, promptCancel := context.WithTimeout(ctx, reviewPromptPushTimeout)
		_, promptErr := a.client.RecordReviewAuditPrompt(promptCtx, &store.RecordReviewAuditPromptInput{
			ReviewID:        in.ReviewID,
			AuditID:         in.AuditID,
			NodeKey:         nodeKey,
			Phase:           store.ReviewAuditPromptPhaseFollowup,
			FindingID:       new(in.FindingID),
			MessageID:       new(in.MessageID),
			PromptMD:        promptMD,
			InjectedContext: ws.injectedContext,
		})
		promptCancel()
		if promptErr != nil {
			slog.Warn("failed to record follow-up prompt history",
				"review_id", in.ReviewID,
				"audit_id", in.AuditID,
				"node_key", nodeKey,
				"finding_id", in.FindingID,
				"message_id", in.MessageID,
				"error", promptErr,
			)
		}
		return promptErr
	}

	prompt := buildReviewerFollowupPrompt(&detail, targetFinding, string(in.Author), in.MessageID, promptText, ws, resumeSession == "" && nonCodex)
	if promptErr := recordFollowup(prompt); promptErr != nil {
		return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, promptErr)
	}
	hb.Update(ctx, resumeSession, "Running follow-up on "+nodeKey)
	cliRes, runErr := runReviewerCLI(ctx, &reviewerRunOptions{
		Reviewer:        reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Model:           in.Model,
		ReasoningEffort: in.ReasoningEffort,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	}, func(sessionID, stage string) {
		hb.Update(ctx, sessionID, stage)
	})
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && canFallbackToFreshSession(runErr, cliRes.Stderr, cliRes.FinalText) {
		if isWorkerStopping(ctx) {
			return reviewwf.FollowupTaskResult{}, worker.ErrWorkerShutdown
		}
		_ = os.Remove(outFile)
		hb.ResetSession(ctx, "Starting fresh follow-up session")
		if isWorkerStopping(ctx) {
			return reviewwf.FollowupTaskResult{}, worker.ErrWorkerShutdown
		}
		freshPrompt := buildReviewerFollowupPrompt(&detail, targetFinding, string(in.Author), in.MessageID, promptText, ws, nonCodex)
		if promptErr := recordFollowup(freshPrompt); promptErr != nil {
			return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, promptErr)
		}
		cliRes, runErr = runReviewerCLI(ctx, &reviewerRunOptions{
			Reviewer:        reviewer,
			Binary:          bin,
			AgyMode:         a.cfg.AgyMode,
			Model:           in.Model,
			ReasoningEffort: in.ReasoningEffort,
			Prompt:          freshPrompt,
			WorkDir:         ws.workDir,
			RefDir:          ws.refDir,
			RepoMapDir:      ws.repoMapDir,
			SkillDirs:       ws.skillDirs,
			SchemaPath:      schemaPath,
			OutFile:         outFile,
		}, func(sessionID, stage string) {
			hb.Update(ctx, sessionID, stage)
		})
	}
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)
	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.FollowupTaskResult{}, context.Cause(ctx)
		}
		hints := classifyCLIFailureHints(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := secrets.FormatRedactedError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText), secrets.DefaultErrorExcerptRunes)
		return reviewwf.FollowupTaskResult{}, wrapCLIFailureError(errText, nil, hints)
	}

	redactedOutputErr := func(err error) error {
		return errors.New(secrets.FormatRedactedError(err, cmp.Or(cliRes.FinalText, cliRes.Stderr), secrets.DefaultErrorExcerptRunes))
	}
	payload, err := decodeStructuredJSON[reviewerFollowupPayload](cliRes.FinalText)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, redactedOutputErr(err)
	}
	stance := strings.ToLower(strings.TrimSpace(payload.Stance))
	switch stance {
	case store.FindingStanceMaintained, store.FindingStanceRevised, store.FindingStanceWithdrawn:
	default:
		return reviewwf.FollowupTaskResult{}, redactedOutputErr(fmt.Errorf("reviewer returned unsupported follow-up stance %q", payload.Stance))
	}
	bodyMD := strings.TrimSpace(payload.BodyMD)
	if bodyMD == "" {
		return reviewwf.FollowupTaskResult{}, redactedOutputErr(errors.New("reviewer returned empty follow-up body_md"))
	}
	hb.Update(ctx, sessionID, "Uploading follow-up reply")
	if _, err := a.client.ReplyReviewFinding(ctx, in.ReviewID, in.AuditID, in.FindingID, &api.ReplyReviewFindingRequest{
		ReplyToMessageID:  in.MessageID,
		Reviewer:          reviewer,
		SessionID:         sessionID,
		Stance:            stance,
		BodyMD:            bodyMD,
		UpdatedSeverity:   normalizeFollowupOverride(payload.UpdatedSeverity),
		UpdatedLikelihood: normalizeFollowupOverride(payload.UpdatedLikelihood),
		References:        payload.References,
	}); err != nil {
		return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, err)
	}

	return reviewwf.FollowupTaskResult{
		Reviewer:  in.Reviewer,
		NodeKey:   nodeKey,
		SessionID: sessionID,
	}, nil
}

func normalizeFollowupOverride(raw string) string {
	clean := strings.ToLower(strings.TrimSpace(raw))
	if clean == "" || clean == followupFieldUnchanged {
		return ""
	}
	return clean
}

type workflowActivities struct {
	callbacks WorkflowCallbacks
}

func (a *workflowActivities) PlanAuditGate(ctx context.Context, in reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error) {
	res, err := a.callbacks.PlanAuditGate(ctx, in)
	if err != nil {
		return reviewwf.AuditGateResult{}, classifyAPIError(ctx, err)
	}
	return res, nil
}

func (a *workflowActivities) ApplyAuditPlan(ctx context.Context, in reviewwf.ApplyAuditPlanInput) error {
	return classifyAPIError(ctx, a.callbacks.ApplyAuditPlan(ctx, in))
}

func (a *workflowActivities) ValidateAuditAnchors(ctx context.Context, in reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error) {
	res, err := a.callbacks.ValidateAuditAnchors(ctx, in)
	if err != nil {
		return reviewwf.AnchorValidationResult{}, classifyAPIError(ctx, err)
	}
	return res, nil
}

func (a *workflowActivities) ApplyAuditSynthesis(ctx context.Context, in reviewwf.ApplyAuditSynthesisInput) error {
	return classifyAPIError(ctx, a.callbacks.ApplyAuditSynthesis(ctx, in))
}

func (a *workflowActivities) SkipAuditSynthesizer(ctx context.Context, in reviewwf.SkipSynthesizerInput) error {
	return classifyAPIError(ctx, a.callbacks.SkipAuditSynthesizer(ctx, in))
}

func (a *workflowActivities) FinalizeAudit(ctx context.Context, in reviewwf.FinalizeAuditInput) (reviewwf.FinalizeAuditResult, error) {
	failed := make([]store.FailedReviewerRun, 0, len(in.FailedReviewers))
	for _, fr := range in.FailedReviewers {
		failed = append(failed, store.FailedReviewerRun{
			Reviewer: string(fr.Reviewer),
			NodeKey:  fr.NodeKey,
			Error:    fr.Error,
		})
	}
	runs, err := a.callbacks.FinalizeAudit(ctx, &store.FinalizeReviewAuditInput{
		ReviewID:        in.ReviewID,
		AuditID:         in.AuditID,
		FailedReviewers: failed,
		RebuttalFailure: in.RebuttalFailure,
	})
	if err != nil {
		return reviewwf.FinalizeAuditResult{}, classifyAPIError(ctx, err)
	}
	var (
		completedSessions     map[reviewwf.Reviewer]string
		completedNodeSessions map[string]string
	)
	for i := range runs {
		run := &runs[i]
		if run.Status != store.AuditRunStatusCompleted {
			continue
		}
		if completedSessions == nil {
			completedSessions = make(map[reviewwf.Reviewer]string, len(runs))
			completedNodeSessions = make(map[string]string, len(runs))
		}
		sid := strings.TrimSpace(run.SessionID)
		completedSessions[reviewwf.Reviewer(run.Reviewer)] = sid
		if nk := cmp.Or(strings.TrimSpace(run.NodeKey), run.Reviewer); nk != "" {
			completedNodeSessions[nk] = sid
		}
	}
	return reviewwf.FinalizeAuditResult{
		CompletedSessions:     completedSessions,
		CompletedNodeSessions: completedNodeSessions,
	}, nil
}

func (a *workflowActivities) FailFollowup(ctx context.Context, in reviewwf.FailFollowupInput) error {
	errText := cmp.Or(strings.TrimSpace(in.Error), "reviewer follow-up activity failed")
	err := a.callbacks.RecordFailedFollowup(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         in.ReviewID,
		AuditID:          in.AuditID,
		FindingID:        in.FindingID,
		ReplyToMessageID: in.MessageID,
		Reviewer:         string(in.Reviewer),
		Stance:           store.FindingStanceFailed,
		BodyMD:           "Follow-up failed: " + errText,
	})
	return classifyAPIError(ctx, err)
}

func (a *workflowActivities) CancelAudit(ctx context.Context, in reviewwf.CancelAuditInput) error {
	err := a.callbacks.CancelAudit(ctx, in.ReviewID, in.AuditID, in.Reason)
	return classifyAPIError(ctx, err)
}

type activityHeartbeater struct {
	client       *apiclient.Client
	reviewID     string
	auditID      string
	reviewer     string
	nodeKey      string
	mu           sync.Mutex
	latestHB     reviewwf.ReviewerHeartbeat
	lastPushTime time.Time
	lastSentSid  string
	cancel       context.CancelFunc
	wg           sync.WaitGroup
}

func startActivityHeartbeater(
	ctx context.Context,
	apiClient *apiclient.Client,
	reviewID, auditID, reviewer, nodeKey, sessionID, stage string,
) *activityHeartbeater {
	hbCtx, cancel := context.WithCancel(ctx)
	hb := &activityHeartbeater{
		client:      apiClient,
		reviewID:    reviewID,
		auditID:     auditID,
		reviewer:    reviewer,
		nodeKey:     cmp.Or(strings.TrimSpace(nodeKey), reviewer),
		latestHB:    reviewwf.ReviewerHeartbeat{SessionID: sessionID, Stage: stage},
		lastSentSid: sessionID,
		cancel:      cancel,
	}
	recordActivityHeartbeat(ctx, hb.latestHB)
	hb.wg.Go(func() {
		ticker := time.NewTicker(reviewHeartbeatInterval)
		defer ticker.Stop()
		for {
			select {
			case <-hbCtx.Done():
				return
			case <-ticker.C:
				hb.mu.Lock()
				snap := hb.latestHB
				hb.mu.Unlock()
				recordActivityHeartbeat(ctx, snap)
			}
		}
	})
	return hb
}

func (hb *activityHeartbeater) Update(ctx context.Context, sessionID, stage string) {
	hb.mu.Lock()
	sessionChanged := sessionID != "" && sessionID != hb.latestHB.SessionID
	if sessionID != "" {
		hb.latestHB.SessionID = sessionID
	}
	if stage != "" {
		hb.latestHB.Stage = stage
	}
	snap := hb.latestHB
	now := time.Now()
	shouldPush := hb.client != nil && ((snap.SessionID != "" && snap.SessionID != hb.lastSentSid) || now.Sub(hb.lastPushTime) >= reviewStatusPushMinGap)
	if shouldPush {
		hb.lastPushTime = now
		hb.lastSentSid = snap.SessionID
	}
	hb.mu.Unlock()

	if sessionChanged || !isWorkerStopping(ctx) {
		recordActivityHeartbeat(ctx, snap)
	}
	if shouldPush {
		hb.pushStatusBounded(ctx, snap)
	}
}

func (hb *activityHeartbeater) ResetSession(ctx context.Context, stage string) {
	hb.mu.Lock()
	hb.latestHB.SessionID = ""
	if stage != "" {
		hb.latestHB.Stage = stage
	}
	snap := hb.latestHB
	hb.lastPushTime = time.Now()
	hb.lastSentSid = ""
	hb.mu.Unlock()

	recordActivityHeartbeat(ctx, snap)
	if hb.client != nil {
		hb.pushStatusBounded(ctx, snap)
	}
}

func (hb *activityHeartbeater) PushStatus(ctx context.Context, sessionID, stage string) {
	hb.mu.Lock()
	hb.latestHB.SessionID = cmp.Or(sessionID, hb.latestHB.SessionID)
	if stage != "" {
		hb.latestHB.Stage = stage
	}
	snap := hb.latestHB
	hb.lastPushTime = time.Now()
	hb.lastSentSid = snap.SessionID
	hb.mu.Unlock()

	recordActivityHeartbeat(ctx, snap)
	if hb.client != nil {
		hb.pushStatusBounded(ctx, snap)
	}
}

func (hb *activityHeartbeater) pushStatusBounded(ctx context.Context, snap reviewwf.ReviewerHeartbeat) {
	statusCtx, cancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
	defer cancel()
	_, _ = hb.client.UpdateReviewAuditRunStatus(statusCtx, hb.reviewID, hb.auditID, hb.reviewer, &api.UpdateReviewAuditRunRequest{
		NodeKey:      hb.nodeKey,
		Status:       store.AuditRunStatusRunning,
		StageMessage: snap.Stage,
		SessionID:    snap.SessionID,
	})
}

func (hb *activityHeartbeater) Close() {
	if hb == nil {
		return
	}
	hb.cancel()
	hb.wg.Wait()
}

func recordActivityHeartbeat(ctx context.Context, hb reviewwf.ReviewerHeartbeat) {
	// Safe outside Temporal activity context during direct unit tests.
	defer func() { _ = recover() }()
	activity.RecordHeartbeat(ctx, hb)
}

func loadHeartbeatSession(ctx context.Context, fallback string) string {
	session := strings.TrimSpace(fallback)
	func() {
		defer func() { _ = recover() }()
		if activity.HasHeartbeatDetails(ctx) {
			var prev reviewwf.ReviewerHeartbeat
			if err := activity.GetHeartbeatDetails(ctx, &prev); err == nil {
				session = strings.TrimSpace(prev.SessionID)
			}
		}
	}()
	return session
}

func getActivityWorkerStopChannel(ctx context.Context) <-chan struct{} {
	var ch <-chan struct{}
	func() {
		defer func() { _ = recover() }()
		ch = activity.GetWorkerStopChannel(ctx)
	}()
	return ch
}

func isWorkerStopping(ctx context.Context) bool {
	ch := getActivityWorkerStopChannel(ctx)
	if ch == nil {
		return false
	}
	select {
	case <-ch:
		return true
	default:
		return false
	}
}

type reviewerErrorHints struct {
	authExpired    bool
	invalidInput   bool
	rateLimitDelay time.Duration
}

func classifyCLIFailureHints(err error, stderr, output string) reviewerErrorHints {
	if isAuthExpiredOutput(err, stderr, output) {
		return reviewerErrorHints{authExpired: true}
	}
	if isDeterministicCLIError(err, stderr, output) {
		return reviewerErrorHints{invalidInput: true}
	}
	if delay, ok := parseRateLimitRetryDelay(err, stderr, output); ok {
		return reviewerErrorHints{rateLimitDelay: delay}
	}
	return reviewerErrorHints{}
}

func canFallbackToFreshSession(err error, stderr, output string) bool {
	hints := classifyCLIFailureHints(err, stderr, output)
	return !hints.authExpired && !hints.invalidInput && hints.rateLimitDelay == 0
}

func wrapCLIFailureError(errText string, cause error, hints reviewerErrorHints) error {
	switch {
	case hints.authExpired:
		return temporal.NewNonRetryableApplicationError(errText, reviewwf.ErrTypeAuthExpired, cause)
	case hints.invalidInput:
		return temporal.NewNonRetryableApplicationError(errText, reviewwf.ErrTypeInvalidInput, cause)
	case hints.rateLimitDelay > 0:
		return temporal.NewApplicationErrorWithOptions(errText, reviewwf.ErrTypeRateLimited, temporal.ApplicationErrorOptions{
			Cause:          cause,
			NextRetryDelay: hints.rateLimitDelay,
		})
	default:
		return errors.New(errText)
	}
}

func classifyAPIFailureHints(err error) reviewerErrorHints {
	if errors.Is(err, store.ErrInvalidInput) || errors.Is(err, store.ErrNotFound) || errors.Is(err, store.ErrConflict) {
		return reviewerErrorHints{invalidInput: true}
	}
	apiErr, ok := errors.AsType[*apiclient.APIError](err)
	if !ok {
		return reviewerErrorHints{}
	}
	switch apiErr.Code {
	case codes.Unauthenticated, codes.PermissionDenied:
		return reviewerErrorHints{authExpired: true}
	case codes.InvalidArgument, codes.NotFound, codes.AlreadyExists, codes.FailedPrecondition, codes.Unimplemented:
		return reviewerErrorHints{invalidInput: true}
	default:
		return reviewerErrorHints{}
	}
}

func classifyAPIError(ctx context.Context, err error) error {
	if err == nil {
		return nil
	}
	if ctx.Err() != nil {
		return context.Cause(ctx)
	}
	hints := classifyAPIFailureHints(err)
	switch {
	case hints.authExpired:
		return temporal.NewNonRetryableApplicationError(err.Error(), reviewwf.ErrTypeAuthExpired, err)
	case hints.invalidInput:
		return temporal.NewNonRetryableApplicationError(err.Error(), reviewwf.ErrTypeInvalidInput, err)
	default:
		return err
	}
}

func activityAttemptInfo(ctx context.Context) (attempt, maxAttempts int32) {
	attempt = 1
	maxAttempts = defaultReviewerMaxAttempts
	func() {
		defer func() { _ = recover() }()
		info := activity.GetInfo(ctx)
		if info.Attempt > 0 {
			attempt = info.Attempt
		}
		if info.RetryPolicy != nil {
			maxAttempts = info.RetryPolicy.MaximumAttempts
		}
	}()
	return attempt, maxAttempts
}

func (a *reviewWorkerActivities) handleReviewerError(
	ctx context.Context,
	reviewID, auditID, reviewer, nodeKey, sessionID string,
	err error,
	hints reviewerErrorHints,
) (reviewwf.ReviewerTaskResult, error) {
	if ctx.Err() != nil {
		return reviewwf.ReviewerTaskResult{}, context.Cause(ctx)
	}
	apiHints := classifyAPIFailureHints(err)
	hints.authExpired = hints.authExpired || apiHints.authExpired
	hints.invalidInput = hints.invalidInput || apiHints.invalidInput

	attempt, maxAttempts := activityAttemptInfo(ctx)
	isFinal := hints.authExpired || hints.invalidInput || (maxAttempts > 0 && attempt >= maxAttempts)
	if isFinal {
		failCtx, cancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
		_, _ = a.client.FailReviewAuditRun(failCtx, reviewID, auditID, reviewer, &api.FailReviewAuditRunRequest{
			NodeKey:      nodeKey,
			SessionID:    sessionID,
			ErrorMessage: err.Error(),
		})
		cancel()
	} else {
		statusCtx, cancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
		_, _ = a.client.UpdateReviewAuditRunStatus(statusCtx, reviewID, auditID, reviewer, &api.UpdateReviewAuditRunRequest{
			NodeKey:      nodeKey,
			Status:       store.AuditRunStatusRunning,
			StageMessage: fmt.Sprintf("Attempt %d failed; retrying", attempt),
			SessionID:    sessionID,
		})
		cancel()
	}

	return reviewwf.ReviewerTaskResult{}, wrapCLIFailureError(err.Error(), err, hints)
}

type auditWorkspace struct {
	jobDir                  string
	workRoot                string
	workDir                 string
	refDir                  string
	repoMapDir              string
	repoOverlayDir          string
	repoOverlayPin          pinnedRepoOverlay
	maxRetainedRepoOverlays int
	dbSkillPins             []workerskills.PinnedSkillDir
	skillDirs               []string
	hostSkillsPath          string
	hostSkillCount          int
	globalInstructions      string
	designDocID             string
	bundleCount             int
	learningCount           int
	hasPriorTriage          bool
	injectedContext         []store.InjectedContextItem
}

func (ws *auditWorkspace) Close() error {
	if ws == nil {
		return nil
	}
	releaseRepoOverlayPin(ws.workRoot, ws.repoOverlayPin, ws.maxRetainedRepoOverlays)
	ws.repoOverlayPin = pinnedRepoOverlay{}
	workerskills.ReleaseDBSkillPins(ws.dbSkillPins, skillCacheLeaseMaxAge)
	ws.dbSkillPins = nil
	if ws.jobDir != "" {
		return os.RemoveAll(ws.jobDir)
	}
	return nil
}

// reviewWorkspaceMu serializes snapshot and skill materialization across concurrent Pass 1 reviewers
// sharing the same stable per-review workspace directory.
var reviewWorkspaceMu sync.Mutex

func reviewerSkillLens(reviewer string) string {
	if normalizeAgentKind(reviewer, "") == store.ReviewerCodex {
		return "codex"
	}
	return ""
}

type workspaceRequest struct {
	auditID      string
	reviewer     string
	nodeKey      string
	lens         string
	skillNames   []string
	reviewID     string
	revision     int
	mode         string
	baseRevision int
}

func materializeNodeCatalogOnly(
	nodeWorkDir string,
	reviewSnapshotDir string,
	globalInstructions string,
	skillDirs []string,
	entries []workerskills.HostSkillEntry,
) (string, error) {
	if globalInstructions != "" {
		content := []byte(globalInstructions + "\n")
		if err := safefs.WriteUnderRoot(nodeWorkDir, "AGENTS.md", content, 0o400); err != nil {
			return "", err
		}
	} else {
		workerskills.RemoveReadOnlyFile(filepath.Join(nodeWorkDir, "AGENTS.md"))
	}
	krakozhiaSkill := []byte(strings.TrimSpace(skills.KrakozhiaSkillMD) + "\n")
	if err := safefs.WriteUnderRoot(nodeWorkDir, ".agents/skills/krakozhia/SKILL.md", krakozhiaSkill, 0o400); err != nil {
		return "", err
	}
	catalog := workerskills.RenderHostSkillsCatalog(filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"), skillDirs, entries, "Use these skills when reviewing code.")
	if err := safefs.WriteUnderRoot(nodeWorkDir, "HOST_SKILLS.md", []byte(catalog), 0o400); err != nil {
		return "", err
	}
	return strings.TrimSpace(catalog), nil
}

func writeSnapshotMarker(markerPath string) error {
	dir := filepath.Dir(markerPath)
	tmp, err := os.CreateTemp(dir, ".snapshot-marker-*.tmp")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	if err := tmp.Chmod(0o600); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Rename(tmpPath, markerPath); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	return nil
}

func materializeReviewAuditWorkspace(
	ctx context.Context,
	apiClient *apiclient.Client,
	workRoot string,
	repoMap map[string]string,
	extraSkillDirs []string,
	repoFetchCfg repoFetchConfig,
	reviewer string,
	reviewID string,
	revision int,
	mode string,
	baseRevision int,
) (*auditWorkspace, api.ReviewDetailResponse, error) {
	return materializeReviewAuditNodeWorkspace(ctx, apiClient, workRoot, repoMap, extraSkillDirs, repoFetchCfg, workspaceRequest{
		reviewer:     reviewer,
		nodeKey:      reviewer,
		lens:         reviewerSkillLens(reviewer),
		reviewID:     reviewID,
		revision:     revision,
		mode:         mode,
		baseRevision: baseRevision,
	})
}

func materializeReviewAuditNodeWorkspace(
	ctx context.Context,
	apiClient *apiclient.Client,
	workRoot string,
	repoMap map[string]string,
	extraSkillDirs []string,
	repoFetchCfg repoFetchConfig,
	req workspaceRequest,
) (*auditWorkspace, api.ReviewDetailResponse, error) {
	reqBaseRev := 0
	if req.mode == store.AuditModeDelta && req.baseRevision > 0 {
		reqBaseRev = req.baseRevision
	}
	nodeKey := cmp.Or(strings.TrimSpace(req.nodeKey), req.reviewer)
	lens := strings.TrimSpace(req.lens)
	if lens == "" {
		lens = reviewerSkillLens(req.reviewer)
	}
	// Keep a stable per-review root for shared snapshots/overlays and a per-node subdir so concurrent specialists keep isolated skill catalogs.
	baseRoot := cmp.Or(strings.TrimSpace(workRoot), filepath.Join(os.TempDir(), "krakozhia-review-work"))
	var (
		bundle      api.ReviewAuditContextResponse
		dbSkillPins []workerskills.PinnedSkillDir
		dbSkills    []workerskills.HostSkillEntry
		err         error
	)
	for attempt := range 2 {
		bundle, err = apiClient.GetReviewAuditContext(ctx, req.reviewID, req.revision, reqBaseRev, lens, req.skillNames...)
		if err != nil {
			return nil, api.ReviewDetailResponse{}, err
		}
		dbSkillPins, dbSkills, err = workerskills.MaterializeDBSkills(ctx, apiClient, apiclient.IsNotFound, baseRoot, bundle.ReviewSkills, skillCacheLeaseMaxAge)
		if err == nil {
			break
		}
		if attempt == 0 && errors.Is(err, workerskills.ErrSkillChanged) {
			continue
		}
		return nil, api.ReviewDetailResponse{}, err
	}
	detail := bundle.ReviewDetail

	sharedReviewDir := filepath.Join(baseRoot, sanitizePathToken(req.reviewID))
	reviewerDirName := "agent-" + cmp.Or(sanitizePathToken(nodeKey), "default")
	reviewerWorkDir := filepath.Join(sharedReviewDir, reviewerDirName)
	if err := os.MkdirAll(reviewerWorkDir, 0o700); err != nil {
		workerskills.ReleaseDBSkillPins(dbSkillPins, skillCacheLeaseMaxAge)
		return nil, api.ReviewDetailResponse{}, err
	}

	jobDir, err := os.MkdirTemp(reviewerWorkDir, "job-*")
	if err != nil {
		workerskills.ReleaseDBSkillPins(dbSkillPins, skillCacheLeaseMaxAge)
		return nil, api.ReviewDetailResponse{}, err
	}

	repoMapDir := ""
	if mapped, ok := repoMap[detail.Review.Project]; ok {
		if info, statErr := os.Stat(mapped); statErr == nil && info.IsDir() {
			repoMapDir = mapped
		}
	}

	refDir := filepath.Join(sharedReviewDir, fmt.Sprintf("rev-%d", detail.Revision.Revision))
	reviewSnapshotDir := filepath.Join(refDir, "review")
	var repoOverlayPin pinnedRepoOverlay
	if repoMapDir == "" {
		repoOverlayPin = materializeGitHubRepoOverlay(ctx, repoFetchCfg, baseRoot, sharedReviewDir, refDir, &detail.ReviewDetail)
	}
	globalInstructions := ""
	if bundle.GlobalInstructions != nil {
		globalInstructions = strings.TrimSpace(bundle.GlobalInstructions.ContentMD)
	}
	designDocID := ""
	designDocMD := ""
	if bundle.DesignDoc != nil {
		designDocMD = strings.TrimSpace(bundle.DesignDoc.ContentMD)
		if designDocMD != "" {
			designDocID = strings.TrimSpace(bundle.DesignDoc.ID)
		}
	}
	dbSkillDirs := make([]string, len(dbSkillPins))
	for i := range dbSkillPins {
		dbSkillDirs[i] = dbSkillPins[i].Dir
	}
	hostDirs, hostOnlySkills := workerskills.DiscoverHostSkills(workerskills.DefaultHostSkillRoots(extraSkillDirs))
	skillDirs, hostSkills := workerskills.MergeSkillEntries(dbSkillDirs, dbSkills, hostDirs, hostOnlySkills)
	bundles, skippedFiles := reviewwf.BuildReviewFileBundles(detail.Files)
	bundlesMD := strings.TrimSpace(reviewwf.RenderReviewBundlesMD(bundles, skippedFiles))

	injected := make([]store.InjectedContextItem, 0, 7)
	if bundlesMD != "" {
		reviewableFiles := 0
		for i := range bundles {
			reviewableFiles += len(bundles[i].Files)
		}
		injected = append(injected, store.InjectedContextItem{
			Name:        "BUNDLES.md",
			Kind:        "bundles",
			Description: fmt.Sprintf("%d logical file bundle(s) covering %d file(s)", len(bundles), reviewableFiles),
			ContentMD:   bundlesMD,
		})
	}
	if globalInstructions != "" {
		desc := "Global AGENTS.md instructions"
		if bundle.GlobalInstructions != nil && bundle.GlobalInstructions.Revision > 0 {
			desc = fmt.Sprintf("Global AGENTS.md (revision r%d)", bundle.GlobalInstructions.Revision)
		}
		injected = append(injected, store.InjectedContextItem{
			Name:        "AGENTS.md",
			Kind:        "instructions",
			Description: desc,
			ContentMD:   globalInstructions,
		})
	}
	if designDocMD != "" {
		desc := fmt.Sprintf("Linked design document %s", designDocID)
		if bundle.DesignDoc.Revision > 0 {
			desc = fmt.Sprintf("Linked design document %s (revision r%d)", designDocID, bundle.DesignDoc.Revision)
		}
		injected = append(injected, store.InjectedContextItem{
			Name:        "DESIGN_DOC.md",
			Kind:        "design_doc",
			Description: desc,
			ContentMD:   designDocMD,
		})
	}
	if learningsMD := strings.TrimSpace(workerskills.RenderActiveLearningsMD(detail.Review.Project, bundle.Learnings, workerskills.DefaultReviewLearningsIntro)); learningsMD != "" {
		injected = append(injected, store.InjectedContextItem{
			Name:        "LEARNINGS.md",
			Kind:        "learnings",
			Description: fmt.Sprintf("%d active krakozhia learning rule(s)", len(bundle.Learnings)),
			ContentMD:   learningsMD,
		})
	}
	if priorMD := strings.TrimSpace(renderPriorTriageMD(bundle.PriorAudit)); priorMD != "" {
		injected = append(injected, store.InjectedContextItem{
			Name:        "PRIOR_TRIAGE.md",
			Kind:        "prior_triage",
			Description: fmt.Sprintf("Prior revision r%d audit triage verdicts", bundle.PriorAudit.Audit.Revision),
			ContentMD:   priorMD,
		})
	}
	for _, sk := range reviewwf.BuiltinInjectedSkills() {
		injected = append(injected, store.InjectedContextItem{
			Name:        sk.Name,
			Kind:        "skill",
			Description: sk.Description,
			ContentMD:   strings.TrimSpace(sk.ContentMD),
		})
	}

	ws := &auditWorkspace{
		jobDir:                  jobDir,
		workRoot:                baseRoot,
		workDir:                 reviewerWorkDir,
		refDir:                  refDir,
		repoMapDir:              repoMapDir,
		repoOverlayDir:          repoOverlayPin.dir,
		repoOverlayPin:          repoOverlayPin,
		maxRetainedRepoOverlays: repoFetchCfg.retentionLimit(),
		dbSkillPins:             dbSkillPins,
		skillDirs:               skillDirs,
		hostSkillsPath:          filepath.Join(reviewerWorkDir, "HOST_SKILLS.md"),
		hostSkillCount:          len(hostSkills) + 1,
		globalInstructions:      globalInstructions,
		designDocID:             designDocID,
		bundleCount:             len(bundles),
		learningCount:           len(bundle.Learnings),
		hasPriorTriage:          bundle.PriorAudit != nil,
		injectedContext:         injected,
	}

	reviewWorkspaceMu.Lock()
	var (
		catalogMD string
		writeErr  error
	)
	needSnapshot := req.auditID == ""
	var markerPath string
	if req.auditID != "" {
		markerPath = filepath.Join(refDir, ".snapshot-complete-"+sanitizePathToken(req.auditID))
		if _, statErr := os.Stat(markerPath); statErr != nil {
			needSnapshot = true
		}
	}
	if needSnapshot {
		writeErr = gitdiff.WriteReviewSnapshotDir(reviewSnapshotDir, &detail.ReviewDetail, 0o400, false)
		if writeErr == nil {
			catalogMD, writeErr = workerskills.MaterializeInstructionsAndSkills(reviewerWorkDir, reviewSnapshotDir, globalInstructions, skillDirs, hostSkills)
		}
		if writeErr == nil {
			writeErr = materializeAuditKBContext(reviewSnapshotDir, detail.Review.Project, designDocMD, bundlesMD, bundle.Learnings, bundle.PriorAudit)
		}
		if writeErr == nil && bundle.BaseDetail != nil {
			_ = gitdiff.WriteReviewSnapshotDir(filepath.Join(refDir, "base_revision"), &bundle.BaseDetail.ReviewDetail, 0o400, false)
		}
		if writeErr == nil && markerPath != "" {
			writeErr = writeSnapshotMarker(markerPath)
		}
	} else {
		catalogMD, writeErr = materializeNodeCatalogOnly(reviewerWorkDir, reviewSnapshotDir, globalInstructions, skillDirs, hostSkills)
	}
	reviewWorkspaceMu.Unlock()
	if writeErr != nil {
		_ = ws.Close()
		return nil, api.ReviewDetailResponse{}, writeErr
	}
	ws.injectedContext = append(ws.injectedContext, deliveredSkillContextItems(catalogMD, hostSkills)...)

	return ws, detail, nil
}

func deliveredSkillContextItems(catalogMD string, entries []workerskills.HostSkillEntry) []store.InjectedContextItem {
	out := make([]store.InjectedContextItem, 0, len(entries)+1)
	if catalogMD != "" {
		out = append(out, store.InjectedContextItem{
			Name:        "HOST_SKILLS.md",
			Kind:        "skills_catalog",
			Description: fmt.Sprintf("%d skill(s) available", len(entries)+1),
			ContentMD:   catalogMD,
		})
	}
	for i := range entries {
		e := &entries[i]
		src := cmp.Or(e.Source, "host")
		hasOverlay := strings.TrimSpace(e.OverlayMD) != ""
		var b strings.Builder
		b.WriteString(strings.TrimSpace(e.Description))
		if len(e.PathPatterns) > 0 {
			fmt.Fprintf(&b, "\n\npath_patterns: %s", strings.Join(e.PathPatterns, ", "))
		}
		if len(e.Lenses) > 0 {
			fmt.Fprintf(&b, "\n\nlenses: %s", strings.Join(e.Lenses, ", "))
		}
		if hasOverlay {
			fmt.Fprintf(&b, "\n\n## Overlay\n%s", strings.TrimSpace(e.OverlayMD))
		}
		desc := fmt.Sprintf("source=%s overlay=%t", src, hasOverlay)
		if h := strings.TrimSpace(e.ContentHash); h != "" {
			desc = fmt.Sprintf("source=%s hash=%s overlay=%t", src, h[:min(12, len(h))], hasOverlay)
		}
		out = append(out, store.InjectedContextItem{
			Name:        e.Name,
			Kind:        "skill",
			Description: desc,
			ContentMD:   strings.TrimSpace(b.String()),
		})
	}
	return out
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
