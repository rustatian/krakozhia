// Package reviewworker implements the local Temporal worker for multi-agent code reviews.
package reviewworker

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/worker"
	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/gitdiff"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// Default workstation review worker settings.
const (
	DefaultTemporalAddr = "127.0.0.1:7233"
	DefaultAgyMode      = "plan"
)

const (
	reviewHeartbeatInterval    = 15 * time.Second
	reviewStatusPushMinGap     = 5 * time.Second
	reviewStatusPushTimeout    = 3 * time.Second
	reviewWorkerStopTimeout    = 15 * time.Second
	defaultReviewerMaxAttempts = int32(3)
)

// Config configures the local Temporal multi-agent review worker.
type Config struct {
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
	SkillsDirs          []string
	Stdout              io.Writer
}

func validateConfig(cfg *Config) (map[string]string, error) {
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

// Run connects to Temporal and polls the review workflow and per-reviewer activity queues until ctx is canceled.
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
	}

	wfWorker := worker.New(wfClient.Raw(), cfg.WorkflowTaskQueue, worker.Options{
		WorkerStopTimeout:           reviewWorkerStopTimeout,
		DisableRegistrationAliasing: true,
	})
	wfWorker.RegisterWorkflow(reviewwf.ReviewAuditWorkflow)
	wfWorker.RegisterActivityWithOptions(acts.FinalizeAudit, activity.RegisterOptions{Name: reviewwf.ActivityFinalizeAudit})
	wfWorker.RegisterActivityWithOptions(acts.CancelAudit, activity.RegisterOptions{Name: reviewwf.ActivityCancelAudit})
	wfWorker.RegisterActivityWithOptions(acts.FailFollowup, activity.RegisterOptions{Name: reviewwf.ActivityFailFollowup})

	workers := []worker.Worker{wfWorker}
	for _, reviewer := range cfg.Reviewers {
		conc := cfg.AgyConcurrency
		if reviewer == store.ReviewerCodex {
			conc = cfg.CodexConcurrency
		}
		q := reviewwf.ReviewerTaskQueue(cfg.ReviewerQueuePrefix, reviewwf.Reviewer(reviewer))
		rw := worker.New(wfClient.Raw(), q, worker.Options{
			MaxConcurrentActivityExecutionSize: conc,
			DisableWorkflowWorker:              true,
			WorkerStopTimeout:                  reviewWorkerStopTimeout,
			DisableRegistrationAliasing:        true,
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
	client       *apiclient.Client
	cfg          *Config
	resolvedBins map[string]string
}

func (a *reviewWorkerActivities) RunReviewer(ctx context.Context, in reviewwf.ReviewerTaskInput) (reviewwf.ReviewerTaskResult, error) {
	reviewer := string(in.Reviewer)
	bin, ok := a.resolvedBins[reviewer]
	if !ok {
		return reviewwf.ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	resumeSession := loadHeartbeatSession(ctx, in.PriorSessionID)
	hb := startActivityHeartbeater(ctx, a.client, in.ReviewID, in.AuditID, reviewer, resumeSession, "Fetching review snapshot")
	defer hb.Close()
	hb.PushStatus(ctx, resumeSession, "Fetching review snapshot")

	ws, detail, err := materializeReviewAuditWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, in.ReviewID, in.Revision, string(in.Mode), in.BaseRevision)
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, resumeSession, err, reviewerErrorHints{})
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "audit_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewAuditOutputSchemaJSON), 0o600); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, resumeSession, err, reviewerErrorHints{})
	}
	outFile := filepath.Join(ws.jobDir, "audit_output.json")

	prompt := buildReviewerAuditPrompt(&detail, string(in.Mode), in.BaseRevision, ws)
	hb.Update(ctx, resumeSession, "Running "+reviewer)
	{
		snapCtx, snapCancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
		_, _ = a.client.UpdateReviewAuditRunStatus(snapCtx, in.ReviewID, in.AuditID, reviewer, &api.UpdateReviewAuditRunRequest{
			Status:          store.AuditRunStatusRunning,
			StageMessage:    "Running " + reviewer,
			SessionID:       resumeSession,
			PromptMD:        prompt,
			InjectedContext: ws.injectedContext,
		})
		snapCancel()
	}
	cliRes, stopRequested, runErr := executeCLIWithWorkerStop(ctx, hb, &reviewerRunOptions{
		Reviewer:        reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	})
	if stopRequested {
		return reviewwf.ReviewerTaskResult{}, worker.ErrWorkerShutdown
	}
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)

	// If a delta/retry resume failed because the local session no longer exists, retry once fresh inside this attempt.
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && canFallbackToFreshSession(runErr, cliRes.Stderr, cliRes.FinalText) {
		_ = os.Remove(outFile)
		hb.ResetSession(ctx, "Previous session unavailable; starting fresh review session")
		cliRes, stopRequested, runErr = executeCLIWithWorkerStop(ctx, hb, &reviewerRunOptions{
			Reviewer:   reviewer,
			Binary:     bin,
			AgyMode:    a.cfg.AgyMode,
			Prompt:     prompt,
			WorkDir:    ws.workDir,
			RefDir:     ws.refDir,
			RepoMapDir: ws.repoMapDir,
			SkillDirs:  ws.skillDirs,
			SchemaPath: schemaPath,
			OutFile:    outFile,
		})
		if stopRequested {
			return reviewwf.ReviewerTaskResult{}, worker.ErrWorkerShutdown
		}
		sessionID = cmp.Or(cliRes.SessionID, sessionID)
	}

	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.ReviewerTaskResult{}, ctx.Err()
		}
		hints := classifyCLIFailureHints(runErr, cliRes.Stderr, cliRes.FinalText)
		errText := secrets.FormatRedactedError(runErr, cmp.Or(cliRes.Stderr, cliRes.FinalText), secrets.DefaultErrorExcerptRunes)
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, sessionID, errors.New(errText), hints)
	}

	redactedOutputErr := func(err error) error {
		return errors.New(secrets.FormatRedactedError(err, cmp.Or(cliRes.FinalText, cliRes.Stderr), secrets.DefaultErrorExcerptRunes))
	}
	payload, err := decodeStructuredJSON[reviewerAuditPayload](cliRes.FinalText)
	if err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, sessionID, redactedOutputErr(err), reviewerErrorHints{})
	}
	if strings.TrimSpace(payload.SummaryMD) == "" && payload.Findings == nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, sessionID, redactedOutputErr(errors.New("reviewer returned incomplete audit payload")), reviewerErrorHints{})
	}

	hb.Update(ctx, sessionID, "Uploading findings")
	if _, err := a.client.CompleteReviewAuditRun(ctx, in.ReviewID, in.AuditID, reviewer, &api.CompleteReviewAuditRunRequest{
		SessionID: sessionID,
		SummaryMD: cmp.Or(strings.TrimSpace(payload.SummaryMD), "Review completed."),
		Findings:  payload.Findings,
	}); err != nil {
		return a.handleReviewerError(ctx, in.ReviewID, in.AuditID, reviewer, sessionID, err, reviewerErrorHints{})
	}

	return reviewwf.ReviewerTaskResult{
		Reviewer:  in.Reviewer,
		SessionID: sessionID,
	}, nil
}

func (a *reviewWorkerActivities) RunReviewerFollowup(ctx context.Context, in reviewwf.FollowupTaskInput) (reviewwf.FollowupTaskResult, error) {
	reviewer := string(in.Reviewer)
	bin, ok := a.resolvedBins[reviewer]
	if !ok {
		return reviewwf.FollowupTaskResult{}, temporal.NewNonRetryableApplicationError(
			fmt.Sprintf("reviewer %q is not configured on this worker", reviewer),
			reviewwf.ErrTypeInvalidInput,
			nil,
		)
	}

	resumeSession := loadHeartbeatSession(ctx, in.SessionID)
	hb := startActivityHeartbeater(ctx, nil, in.ReviewID, in.AuditID, reviewer, resumeSession, "Loading follow-up context")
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
				if auditDetail.Runs[j].Reviewer == reviewer {
					persistedSession = strings.TrimSpace(auditDetail.Runs[j].SessionID)
					break
				}
			}
			return reviewwf.FollowupTaskResult{
				Reviewer:  in.Reviewer,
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

	ws, detail, err := materializeReviewAuditWorkspace(ctx, a.client, a.cfg.WorkRoot, a.cfg.RepoMap, a.cfg.SkillsDirs, in.ReviewID, in.Revision, auditDetail.Audit.Mode, auditDetail.Audit.BaseRevision)
	if err != nil {
		return reviewwf.FollowupTaskResult{}, classifyAPIError(ctx, err)
	}
	defer func() { _ = ws.Close() }()

	schemaPath := filepath.Join(ws.jobDir, "followup_schema.json")
	if err := os.WriteFile(schemaPath, []byte(reviewFollowupOutputSchemaJSON), 0o600); err != nil {
		return reviewwf.FollowupTaskResult{}, err
	}
	outFile := filepath.Join(ws.jobDir, "followup_output.json")

	prompt := buildReviewerFollowupPrompt(&detail, targetFinding, string(in.Author), in.MessageID, promptText, ws)
	hb.Update(ctx, resumeSession, "Running follow-up on "+reviewer)
	cliRes, stopRequested, runErr := executeCLIWithWorkerStop(ctx, hb, &reviewerRunOptions{
		Reviewer:        reviewer,
		Binary:          bin,
		AgyMode:         a.cfg.AgyMode,
		Prompt:          prompt,
		WorkDir:         ws.workDir,
		RefDir:          ws.refDir,
		RepoMapDir:      ws.repoMapDir,
		SkillDirs:       ws.skillDirs,
		SchemaPath:      schemaPath,
		OutFile:         outFile,
		ResumeSessionID: resumeSession,
	})
	if stopRequested {
		return reviewwf.FollowupTaskResult{}, worker.ErrWorkerShutdown
	}
	if runErr != nil && resumeSession != "" && ctx.Err() == nil && canFallbackToFreshSession(runErr, cliRes.Stderr, cliRes.FinalText) {
		_ = os.Remove(outFile)
		hb.ResetSession(ctx, "Starting fresh follow-up session")
		cliRes, stopRequested, runErr = executeCLIWithWorkerStop(ctx, hb, &reviewerRunOptions{
			Reviewer:   reviewer,
			Binary:     bin,
			AgyMode:    a.cfg.AgyMode,
			Prompt:     prompt,
			WorkDir:    ws.workDir,
			RefDir:     ws.refDir,
			RepoMapDir: ws.repoMapDir,
			SkillDirs:  ws.skillDirs,
			SchemaPath: schemaPath,
			OutFile:    outFile,
		})
		if stopRequested {
			return reviewwf.FollowupTaskResult{}, worker.ErrWorkerShutdown
		}
	}
	sessionID := cmp.Or(cliRes.SessionID, resumeSession)
	if runErr != nil {
		if ctx.Err() != nil {
			return reviewwf.FollowupTaskResult{}, ctx.Err()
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

func (a *reviewWorkerActivities) FinalizeAudit(ctx context.Context, in reviewwf.FinalizeAuditInput) (reviewwf.FinalizeAuditResult, error) {
	failed := make([]store.FailedReviewerRun, 0, len(in.FailedReviewers))
	for _, fr := range in.FailedReviewers {
		failed = append(failed, store.FailedReviewerRun{
			Reviewer: string(fr.Reviewer),
			Error:    fr.Error,
		})
	}
	res, err := a.client.FinalizeReviewAudit(ctx, in.ReviewID, in.AuditID, &api.FinalizeReviewAuditRequest{
		FailedReviewers: failed,
		RebuttalFailure: in.RebuttalFailure,
	})
	if err != nil {
		return reviewwf.FinalizeAuditResult{}, classifyAPIError(ctx, err)
	}
	var completedSessions map[reviewwf.Reviewer]string
	for i := range res.Runs {
		run := &res.Runs[i]
		if run.Status != store.AuditRunStatusCompleted {
			continue
		}
		if completedSessions == nil {
			completedSessions = make(map[reviewwf.Reviewer]string, len(res.Runs))
		}
		completedSessions[reviewwf.Reviewer(run.Reviewer)] = strings.TrimSpace(run.SessionID)
	}
	return reviewwf.FinalizeAuditResult{
		CompletedSessions: completedSessions,
	}, nil
}

func (a *reviewWorkerActivities) FailFollowup(ctx context.Context, in reviewwf.FailFollowupInput) error {
	errText := cmp.Or(strings.TrimSpace(in.Error), "reviewer follow-up activity failed")
	_, err := a.client.ReplyReviewFinding(ctx, in.ReviewID, in.AuditID, in.FindingID, &api.ReplyReviewFindingRequest{
		ReplyToMessageID: in.MessageID,
		Reviewer:         string(in.Reviewer),
		Stance:           store.FindingStanceFailed,
		BodyMD:           "Follow-up failed: " + errText,
	})
	return classifyAPIError(ctx, err)
}

func (a *reviewWorkerActivities) CancelAudit(ctx context.Context, in reviewwf.CancelAuditInput) error {
	_, err := a.client.CancelReviewAudit(ctx, in.ReviewID, in.AuditID, in.Reason)
	return classifyAPIError(ctx, err)
}

type activityHeartbeater struct {
	client       *apiclient.Client
	reviewID     string
	auditID      string
	reviewer     string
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
	reviewID, auditID, reviewer, sessionID, stage string,
) *activityHeartbeater {
	hbCtx, cancel := context.WithCancel(ctx)
	hb := &activityHeartbeater{
		client:      apiClient,
		reviewID:    reviewID,
		auditID:     auditID,
		reviewer:    reviewer,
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

	recordActivityHeartbeat(ctx, snap)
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

func executeCLIWithWorkerStop(
	ctx context.Context,
	hb *activityHeartbeater,
	opts *reviewerRunOptions,
) (reviewerCLIResult, bool, error) {
	cliCtx, cancelCLI := context.WithCancel(ctx)
	defer cancelCLI()

	var (
		stopRequested atomic.Bool
		stopWG        sync.WaitGroup
	)
	if workerStopCh := getActivityWorkerStopChannel(ctx); workerStopCh != nil {
		stopWG.Go(func() {
			select {
			case <-workerStopCh:
				stopRequested.Store(true)
				cancelCLI()
			case <-cliCtx.Done():
			}
		})
	}

	res, err := runReviewerCLI(cliCtx, opts, func(sessionID, stage string) {
		hb.Update(ctx, sessionID, stage)
	})
	cancelCLI()
	stopWG.Wait()
	return res, stopRequested.Load(), err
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
		return ctx.Err()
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
	reviewID, auditID, reviewer, sessionID string,
	err error,
	hints reviewerErrorHints,
) (reviewwf.ReviewerTaskResult, error) {
	if ctx.Err() != nil {
		return reviewwf.ReviewerTaskResult{}, ctx.Err()
	}
	apiHints := classifyAPIFailureHints(err)
	hints.authExpired = hints.authExpired || apiHints.authExpired
	hints.invalidInput = hints.invalidInput || apiHints.invalidInput

	attempt, maxAttempts := activityAttemptInfo(ctx)
	isFinal := hints.authExpired || hints.invalidInput || (maxAttempts > 0 && attempt >= maxAttempts)
	if isFinal {
		failCtx, cancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
		_, _ = a.client.FailReviewAuditRun(failCtx, reviewID, auditID, reviewer, &api.FailReviewAuditRunRequest{
			SessionID:    sessionID,
			ErrorMessage: err.Error(),
		})
		cancel()
	} else {
		statusCtx, cancel := context.WithTimeout(ctx, reviewStatusPushTimeout)
		_, _ = a.client.UpdateReviewAuditRunStatus(statusCtx, reviewID, auditID, reviewer, &api.UpdateReviewAuditRunRequest{
			Status:       store.AuditRunStatusRunning,
			StageMessage: fmt.Sprintf("Attempt %d failed; retrying", attempt),
			SessionID:    sessionID,
		})
		cancel()
	}

	return reviewwf.ReviewerTaskResult{}, wrapCLIFailureError(err.Error(), err, hints)
}

type auditWorkspace struct {
	jobDir             string
	workDir            string
	refDir             string
	repoMapDir         string
	skillDirs          []string
	hostSkillCount     int
	globalInstructions string
	designDocID        string
	bundleCount        int
	learningCount      int
	hasPriorTriage     bool
	injectedContext    []store.InjectedContextItem
}

func (ws *auditWorkspace) Close() error {
	if ws != nil && ws.jobDir != "" {
		return os.RemoveAll(ws.jobDir)
	}
	return nil
}

// reviewWorkspaceMu serializes snapshot and skill materialization across concurrent Pass 1 reviewers
// sharing the same stable per-review workspace directory.
var reviewWorkspaceMu sync.Mutex

func materializeReviewAuditWorkspace(
	ctx context.Context,
	client *apiclient.Client,
	workRoot string,
	repoMap map[string]string,
	extraSkillDirs []string,
	reviewID string,
	revision int,
	mode string,
	baseRevision int,
) (*auditWorkspace, api.ReviewDetailResponse, error) {
	reqBaseRev := 0
	if mode == store.AuditModeDelta && baseRevision > 0 {
		reqBaseRev = baseRevision
	}
	bundle, err := client.GetReviewAuditContext(ctx, reviewID, revision, reqBaseRev)
	if err != nil {
		return nil, api.ReviewDetailResponse{}, err
	}
	detail := bundle.ReviewDetail

	// Keep a stable per-review root so resumed Codex threads keep a valid working directory across turns.
	baseRoot := cmp.Or(strings.TrimSpace(workRoot), filepath.Join(os.TempDir(), "krakozhia-review-work"))
	stableReviewDir := filepath.Join(baseRoot, sanitizePathToken(reviewID))
	if err := os.MkdirAll(stableReviewDir, 0o700); err != nil {
		return nil, api.ReviewDetailResponse{}, err
	}

	jobDir, err := os.MkdirTemp(stableReviewDir, "job-*")
	if err != nil {
		return nil, api.ReviewDetailResponse{}, err
	}

	repoMapDir := ""
	if mapped, ok := repoMap[detail.Review.Project]; ok {
		if info, statErr := os.Stat(mapped); statErr == nil && info.IsDir() {
			repoMapDir = mapped
		}
	}

	refDir := filepath.Join(stableReviewDir, fmt.Sprintf("rev-%d", detail.Revision.Revision))
	reviewSnapshotDir := filepath.Join(refDir, "review")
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
	skillDirs, hostSkills := discoverHostSkills(defaultHostSkillRoots(extraSkillDirs))
	bundles, skippedFiles := buildReviewFileBundles(detail.Files)
	bundlesMD := strings.TrimSpace(renderReviewBundlesMD(bundles, skippedFiles))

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
	if learningsMD := strings.TrimSpace(renderActiveLearningsMD(detail.Review.Project, bundle.Learnings)); learningsMD != "" {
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
		jobDir:             jobDir,
		workDir:            stableReviewDir,
		refDir:             refDir,
		repoMapDir:         repoMapDir,
		skillDirs:          skillDirs,
		hostSkillCount:     len(hostSkills) + 1,
		globalInstructions: globalInstructions,
		designDocID:        designDocID,
		bundleCount:        len(bundles),
		learningCount:      len(bundle.Learnings),
		hasPriorTriage:     bundle.PriorAudit != nil,
		injectedContext:    injected,
	}

	reviewWorkspaceMu.Lock()
	writeErr := gitdiff.WriteReviewSnapshotDir(reviewSnapshotDir, &detail.ReviewDetail, 0o400, false)
	if writeErr == nil {
		writeErr = materializeInstructionsAndSkills(stableReviewDir, reviewSnapshotDir, globalInstructions, skillDirs, hostSkills)
	}
	if writeErr == nil {
		writeErr = materializeAuditKBContext(reviewSnapshotDir, detail.Review.Project, designDocMD, bundlesMD, bundle.Learnings, bundle.PriorAudit)
	}
	if writeErr == nil && bundle.BaseDetail != nil {
		_ = gitdiff.WriteReviewSnapshotDir(filepath.Join(refDir, "base_revision"), &bundle.BaseDetail.ReviewDetail, 0o400, false)
	}
	reviewWorkspaceMu.Unlock()
	if writeErr != nil {
		_ = ws.Close()
		return nil, api.ReviewDetailResponse{}, writeErr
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
