package cli

import (
	"bytes"
	"cmp"
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"maps"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultWorkerAgentCmd   = "agy"
	defaultWorkerHeartbeat  = 45 * time.Second
	defaultWorkerStaleAfter = 300 * time.Second
	defaultWorkerJobTimeout = 30 * time.Minute
	defaultWorkerOnceQuiet  = 750 * time.Millisecond
	maxWorkerErrorExcerpt   = 400
	maxMaterializedFileSize = 2 << 20
)

type repoMapFlag map[string]string

func (m *repoMapFlag) String() string {
	if m == nil || len(*m) == 0 {
		return ""
	}
	parts := make([]string, 0, len(*m))
	for _, k := range slices.Sorted(maps.Keys(*m)) {
		parts = append(parts, k+"="+(*m)[k])
	}
	return strings.Join(parts, ",")
}

func (m *repoMapFlag) Set(raw string) error {
	projectPart, pathPart, ok := strings.Cut(raw, "=")
	if !ok {
		return fmt.Errorf("invalid --repo-map %q: expected project=/abs/path", raw)
	}
	project, err := store.ValidateProjectName(projectPart)
	if err != nil {
		return fmt.Errorf("invalid --repo-map project %q: %w", projectPart, err)
	}
	cleanPath := filepath.Clean(strings.TrimSpace(pathPart))
	if cleanPath == "" || !filepath.IsAbs(cleanPath) {
		return fmt.Errorf("invalid --repo-map path %q: must be an absolute path", pathPart)
	}
	if *m == nil {
		*m = map[string]string{}
	}
	(*m)[project] = cleanPath
	return nil
}

func (m *repoMapFlag) Type() string {
	return "project=/abs/path"
}

type workerConfig struct {
	WorkerID        string
	AgentCmd        string
	WorkRoot        string
	RepoMap         map[string]string
	Heartbeat       time.Duration
	StaleAfter      time.Duration
	JobTimeout      time.Duration
	AfterComment    int64
	Once            bool
	OnceQuietWindow time.Duration
	Stdout          io.Writer
}

type workerJobKind string

const (
	workerJobGenerate workerJobKind = "generate"
	workerJobQA       workerJobKind = "qa"
)

type workerJob struct {
	kind       workerJobKind
	tutorialID string
	commentID  int64
}

func newTutorialWorkerCmd(env *cliEnv) *cobra.Command {
	var (
		workerID     string
		agentCmd     string
		workRoot     string
		heartbeat    time.Duration
		staleAfter   time.Duration
		jobTimeout   time.Duration
		afterComment int64
		once         bool
		repoMaps     repoMapFlag
	)
	cmd := &cobra.Command{
		Use:   "worker",
		Short: "Run the local tutorial generation and learner Q&A worker",
		Long: `Connect to Krakozhia over SSE, claim requested tutorials, materialize read-only PR context in a temporary workspace, run the local coding agent to generate commit steps and notes, and answer learner Q&A comment threads.
Pass --repo-map repeatedly to map project slugs to read-only local checkouts for extra source context.
Pass --once to drain pending tutorials and open learner comments and exit.`,
		Example: `  krakozhia tutorial worker --agent-cmd agy --repo-map krakozhia=/abs/path/to/krakozhia
  krakozhia tutorial worker --once --work-root /tmp/tutorial-work`,
		Args: noArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			client, _, err := env.loadClient()
			if err != nil {
				return err
			}
			resolvedWorkerID := workerID
			if !c.Flags().Changed("worker-id") {
				resolvedWorkerID = defaultWorkerID()
			}
			cfg := workerConfig{
				WorkerID:     strings.TrimSpace(resolvedWorkerID),
				AgentCmd:     strings.TrimSpace(agentCmd),
				WorkRoot:     strings.TrimSpace(workRoot),
				RepoMap:      repoMaps,
				Heartbeat:    heartbeat,
				StaleAfter:   staleAfter,
				JobTimeout:   jobTimeout,
				AfterComment: afterComment,
				Once:         once,
				Stdout:       env.stdout,
			}
			ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
			defer stop()

			return runWorkerLoop(ctx, client, &cfg)
		},
	}
	cmd.Flags().StringVar(&workerID, "worker-id", "", "Unique worker identifier (defaults to <hostname>-<pid>)")
	cmd.Flags().StringVar(&agentCmd, "agent-cmd", defaultWorkerAgentCmd, "Local coding agent executable name or path")
	cmd.Flags().StringVar(&workRoot, "work-root", "", "Base directory for temporary tutorial workspaces")
	cmd.Flags().DurationVar(&heartbeat, "heartbeat", defaultWorkerHeartbeat, "Lease heartbeat interval while a tutorial is generating")
	cmd.Flags().DurationVar(&staleAfter, "stale-after", defaultWorkerStaleAfter, "Threshold before reclaiming a stale worker claim")
	cmd.Flags().DurationVar(&jobTimeout, "job-timeout", defaultWorkerJobTimeout, "Maximum runtime per coding agent invocation")
	cmd.Flags().Int64Var(&afterComment, "after-comment", 0, "Replay learner comments created after this comment ID")
	cmd.Flags().BoolVar(&once, "once", false, "Process pending tutorials and open comments, then exit")
	cmd.Flags().Var(&repoMaps, "repo-map", "Repeatable read-only local checkout mapping in project=/abs/path format")
	return cmd
}

func validateWorkerConfig(cfg *workerConfig) error {
	if cfg.WorkerID == "" {
		return errors.New("worker-id must not be empty")
	}
	if cfg.AgentCmd == "" || strings.ContainsAny(cfg.AgentCmd, "\t\n\r") {
		return errors.New("agent-cmd must be a single executable name or path")
	}
	resolved, err := exec.LookPath(cfg.AgentCmd)
	if err != nil {
		if strings.ContainsRune(cfg.AgentCmd, ' ') {
			return errors.New("agent-cmd must be a single executable name or path")
		}
		return fmt.Errorf("agent executable %q not found: %w", cfg.AgentCmd, err)
	}
	cfg.AgentCmd = resolved
	if cfg.WorkRoot != "" {
		absRoot, err := filepath.Abs(cfg.WorkRoot)
		if err != nil {
			return fmt.Errorf("resolve work-root: %w", err)
		}
		if err := os.MkdirAll(absRoot, 0o700); err != nil {
			return fmt.Errorf("create work-root: %w", err)
		}
		cfg.WorkRoot = absRoot
	}
	if cfg.Heartbeat <= 0 {
		return errors.New("heartbeat must be positive")
	}
	if cfg.StaleAfter <= 0 {
		return errors.New("stale-after must be positive")
	}
	if cfg.JobTimeout <= 0 {
		return errors.New("job-timeout must be positive")
	}
	if cfg.AfterComment < 0 {
		return errors.New("after-comment must be non-negative")
	}
	if cfg.Stdout == nil {
		cfg.Stdout = io.Discard
	}
	return nil
}

func defaultWorkerID() string {
	host, err := os.Hostname()
	if err != nil || strings.TrimSpace(host) == "" {
		host = "workstation"
	}
	return fmt.Sprintf("%s-%d", strings.TrimSpace(host), os.Getpid())
}

type tutorialWorker struct {
	client *Client
	cfg    *workerConfig

	mu               sync.Mutex
	queue            []workerJob
	queuedGen        map[string]struct{}
	queuedQA         map[int64]struct{}
	activeTutorialID string
	activeCancel     context.CancelFunc
	closed           bool
	notifyCh         chan struct{}
	onceReset        chan struct{}
}

func newTutorialWorker(client *Client, cfg *workerConfig) *tutorialWorker {
	return &tutorialWorker{
		client:    client,
		cfg:       cfg,
		queuedGen: map[string]struct{}{},
		queuedQA:  map[int64]struct{}{},
		notifyCh:  make(chan struct{}, 1),
		onceReset: make(chan struct{}, 1),
	}
}

func runWorkerLoop(ctx context.Context, client *Client, cfg *workerConfig) error {
	if err := validateWorkerConfig(cfg); err != nil {
		return err
	}
	w := newTutorialWorker(client, cfg)

	streamCtx, streamCancel := context.WithCancel(ctx)
	defer streamCancel()

	var (
		wg        sync.WaitGroup
		streamErr error
	)

	if cfg.Once {
		quiet := cmp.Or(cfg.OnceQuietWindow, defaultWorkerOnceQuiet)
		wg.Go(func() {
			timer := time.NewTimer(quiet)
			defer timer.Stop()
			for {
				select {
				case <-streamCtx.Done():
					return
				case <-w.onceReset:
					timer.Reset(quiet)
				case <-timer.C:
					streamCancel()
					return
				}
			}
		})
	}

	wg.Go(func() {
		defer w.closeQueue()
		err := client.StreamTutorialEvents(streamCtx, cfg.AfterComment, cfg.StaleAfter, w.handleEvent)
		if err != nil && !errors.Is(err, context.Canceled) {
			streamErr = err
			streamCancel()
		}
	})

	w.processLoop(ctx)
	streamCancel()
	wg.Wait()
	return streamErr
}

func (w *tutorialWorker) closeQueue() {
	w.mu.Lock()
	w.closed = true
	w.mu.Unlock()
	select {
	case w.notifyCh <- struct{}{}:
	default:
	}
}

func (w *tutorialWorker) handleEvent(ev *server.TutorialEvent) error {
	if ev == nil {
		return nil
	}
	if w.cfg.Once {
		select {
		case w.onceReset <- struct{}{}:
		default:
		}
	}

	switch ev.Event {
	case "tutorial.requested":
		if ev.TutorialID != "" {
			w.enqueue(workerJob{kind: workerJobGenerate, tutorialID: ev.TutorialID})
		}
	case "tutorial.comment.created", "comment.replied":
		if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman && ev.TutorialID != "" {
			w.enqueue(workerJob{
				kind:       workerJobQA,
				tutorialID: ev.TutorialID,
				commentID:  ev.Comment.ID,
			})
		}
	case "tutorial.cancelled", "tutorial.deleted":
		if ev.TutorialID != "" {
			w.cancelActiveJob(ev.TutorialID)
		}
	}
	return nil
}

func (w *tutorialWorker) setActiveJob(tutorialID string, cancel context.CancelFunc) {
	w.mu.Lock()
	w.activeTutorialID = tutorialID
	w.activeCancel = cancel
	w.mu.Unlock()
}

func (w *tutorialWorker) clearActiveJob(tutorialID string) {
	w.mu.Lock()
	if w.activeTutorialID == tutorialID {
		w.activeTutorialID = ""
		w.activeCancel = nil
	}
	w.mu.Unlock()
}

func (w *tutorialWorker) cancelActiveJob(tutorialID string) {
	w.mu.Lock()
	var cancel context.CancelFunc
	if w.activeTutorialID == tutorialID {
		cancel = w.activeCancel
	}
	w.mu.Unlock()
	if cancel != nil {
		cancel()
	}
}

func (w *tutorialWorker) enqueue(job workerJob) {
	w.mu.Lock()
	if w.closed {
		w.mu.Unlock()
		return
	}
	switch job.kind {
	case workerJobGenerate:
		if _, dup := w.queuedGen[job.tutorialID]; dup {
			w.mu.Unlock()
			return
		}
		w.queuedGen[job.tutorialID] = struct{}{}
	case workerJobQA:
		if _, dup := w.queuedQA[job.commentID]; dup {
			w.mu.Unlock()
			return
		}
		w.queuedQA[job.commentID] = struct{}{}
	}
	w.queue = append(w.queue, job)
	w.mu.Unlock()

	select {
	case w.notifyCh <- struct{}{}:
	default:
	}
}

func (w *tutorialWorker) nextJob(ctx context.Context) (workerJob, bool) {
	for {
		w.mu.Lock()
		if len(w.queue) > 0 {
			job := w.queue[0]
			w.queue = w.queue[1:]
			switch job.kind {
			case workerJobGenerate:
				delete(w.queuedGen, job.tutorialID)
			case workerJobQA:
				delete(w.queuedQA, job.commentID)
			}
			w.mu.Unlock()
			return job, true
		}
		closed := w.closed
		w.mu.Unlock()
		if closed {
			return workerJob{}, false
		}

		select {
		case <-ctx.Done():
			return workerJob{}, false
		case <-w.notifyCh:
		}
	}
}

func (w *tutorialWorker) processLoop(ctx context.Context) {
	for {
		job, ok := w.nextJob(ctx)
		if !ok {
			return
		}
		switch job.kind {
		case workerJobGenerate:
			w.processGenerateJob(ctx, job.tutorialID)
		case workerJobQA:
			w.processQAJob(ctx, job.tutorialID, job.commentID)
		}
	}
}

func (w *tutorialWorker) logf(format string, args ...any) {
	_, _ = fmt.Fprintf(w.cfg.Stdout, format+"\n", args...)
}

func (w *tutorialWorker) processGenerateJob(ctx context.Context, tutorialID string) {
	claimResp, err := w.client.ClaimTutorial(ctx, tutorialID, &server.ClaimTutorialRequest{
		WorkerID:          w.cfg.WorkerID,
		StaleAfterSeconds: int(w.cfg.StaleAfter.Seconds()),
	})
	if err != nil {
		w.logf("worker: claim %s failed: %v", tutorialID, err)
		return
	}
	if !claimResp.Claimed {
		return
	}
	claimToken := strings.TrimSpace(claimResp.Tutorial.ClaimToken)

	detail, err := w.client.GetTutorial(ctx, tutorialID)
	if err != nil {
		w.reportFailure(ctx, tutorialID, claimToken, "", fmt.Sprintf("load tutorial: %v", err))
		return
	}
	if detail.Tutorial.Status == store.TutorialStatusCancelled {
		return
	}

	ws, err := w.materializeGenerationWorkspace(ctx, &detail.Tutorial)
	if err != nil {
		w.reportFailure(ctx, tutorialID, claimToken, "", fmt.Sprintf("materialize context: %v", err))
		return
	}
	defer func() { _ = ws.Close() }()

	jobCtx, jobCancel := context.WithCancel(ctx)
	w.setActiveJob(tutorialID, jobCancel)
	defer func() {
		w.clearActiveJob(tutorialID)
		jobCancel()
	}()

	var leaseLost atomic.Bool
	hbCtx, hbCancel := context.WithCancel(jobCtx)
	var hbWG sync.WaitGroup
	hbWG.Go(func() {
		ticker := time.NewTicker(w.cfg.Heartbeat)
		defer ticker.Stop()
		for {
			select {
			case <-hbCtx.Done():
				return
			case <-ticker.C:
				if hbErr := w.client.HeartbeatTutorial(hbCtx, tutorialID, &server.HeartbeatTutorialRequest{
					WorkerID:   w.cfg.WorkerID,
					ClaimToken: claimToken,
				}); hbErr != nil {
					if apiErr, ok := errors.AsType[*apiHTTPError](hbErr); ok && (apiErr.StatusCode == http.StatusConflict || apiErr.StatusCode == http.StatusNotFound) {
						leaseLost.Store(true)
						w.logf("worker: lost lease for tutorial %s (%v); cancelling run", tutorialID, hbErr)
						jobCancel()
						return
					}
				}
			}
		}
	})

	prompt := buildTutorialGenerationPrompt(&detail.Tutorial, ws.refDir, ws.repoMapDir, claimToken)
	runCtx, runCancel := context.WithTimeout(jobCtx, w.cfg.JobTimeout)
	result, runErr := runExternalAgent(runCtx, w.cfg.AgentCmd, prompt, ws.repoDir, ws.refDir, ws.repoMapDir, "", claimToken)
	runCancel()
	hbCancel()
	hbWG.Wait()

	if leaseLost.Load() {
		return
	}

	after, getErr := w.client.GetTutorial(ctx, tutorialID)
	if getErr != nil {
		if runErr != nil {
			w.reportFailure(ctx, tutorialID, claimToken, result.conversationID, formatAgentError(runErr, result.output))
			return
		}
		w.logf("worker: reload tutorial %s after agent run: %v", tutorialID, getErr)
		return
	}
	if after.Tutorial.Status == store.TutorialStatusCancelled {
		return
	}
	if claimToken != "" && after.Tutorial.ClaimToken != "" && after.Tutorial.ClaimToken != claimToken {
		w.logf("worker: tutorial %s lease changed during run; skipping final status write", tutorialID)
		return
	}

	if runErr != nil {
		w.reportFailure(ctx, tutorialID, claimToken, result.conversationID, formatAgentError(runErr, result.output))
		return
	}
	if after.Tutorial.Status != store.TutorialStatusReady {
		w.reportFailure(ctx, tutorialID, claimToken, result.conversationID, "agent completed without calling save_tutorial_notes to mark tutorial ready")
		return
	}
	if result.conversationID != "" && after.Tutorial.SourceConversationID != result.conversationID {
		_, err := w.client.UpdateTutorialStatus(ctx, &server.UpdateTutorialStatusRequest{
			TutorialID:           tutorialID,
			Status:               store.TutorialStatusReady,
			SourceConversationID: result.conversationID,
			ClaimToken:           claimToken,
		})
		if err != nil {
			w.logf("worker: record conversation id for %s: %v", tutorialID, err)
		}
	}
	w.logf("worker: generated tutorial %s (%s)", tutorialID, detail.Tutorial.Title)
}

func (w *tutorialWorker) processQAJob(ctx context.Context, tutorialID string, commentID int64) {
	detail, err := w.client.GetTutorial(ctx, tutorialID)
	if err != nil {
		w.logf("worker: load tutorial %s for Q&A: %v", tutorialID, err)
		return
	}
	thread, ok := findTutorialCommentThread(detail.Comments, commentID)
	if !ok || thread.Root.Status != store.CommentStatusOpen {
		return
	}

	ws, err := w.materializeQAWorkspace(ctx, &detail.TutorialDetail)
	if err != nil {
		w.logf("worker: materialize Q&A workspace for %s: %v", tutorialID, err)
		return
	}
	defer func() { _ = ws.Close() }()

	jobCtx, jobCancel := context.WithCancel(ctx)
	w.setActiveJob(tutorialID, jobCancel)
	defer func() {
		w.clearActiveJob(tutorialID)
		jobCancel()
	}()

	prompt := buildTutorialQAPrompt(&detail.TutorialDetail, &thread, ws.refDir, ws.repoMapDir)
	runCtx, runCancel := context.WithTimeout(jobCtx, w.cfg.JobTimeout)
	defer runCancel()

	convID := strings.TrimSpace(detail.Tutorial.SourceConversationID)
	var (
		result agentRunResult
		runErr error
	)
	if convID != "" {
		result, runErr = runExternalAgent(runCtx, w.cfg.AgentCmd, prompt, ws.repoDir, ws.refDir, ws.repoMapDir, convID, "")
		if runErr == nil || jobCtx.Err() != nil {
			goto afterQA
		}
		w.logf("worker: resume conversation %s failed for %s, starting fresh session", convID, tutorialID)
	}
	result, runErr = runExternalAgent(runCtx, w.cfg.AgentCmd, prompt, ws.repoDir, ws.refDir, ws.repoMapDir, "", "")

afterQA:
	if runErr != nil {
		w.logf("worker: Q&A failed for %s comment %d: %s", tutorialID, thread.Root.ID, formatAgentError(runErr, result.output))
		return
	}
	if result.conversationID != "" &&
		detail.Tutorial.Status == store.TutorialStatusReady &&
		detail.Tutorial.SourceConversationID != result.conversationID {
		_, _ = w.client.UpdateTutorialStatus(ctx, &server.UpdateTutorialStatusRequest{
			TutorialID:           tutorialID,
			Status:               store.TutorialStatusReady,
			SourceConversationID: result.conversationID,
		})
	}
	w.logf("worker: answered question %d on tutorial %s", thread.Root.ID, tutorialID)
}

func (w *tutorialWorker) reportFailure(ctx context.Context, tutorialID, claimToken, convID, errMsg string) {
	if ctx.Err() != nil {
		return
	}
	_, err := w.client.UpdateTutorialStatus(ctx, &server.UpdateTutorialStatusRequest{
		TutorialID:           tutorialID,
		Status:               store.TutorialStatusFailed,
		StatusMessage:        "Tutorial generation failed",
		ErrorMessage:         errMsg,
		SourceConversationID: convID,
		ClaimToken:           claimToken,
	})
	if err != nil {
		w.logf("worker: update failed status for %s: %v", tutorialID, err)
	}
}

type tutorialWorkspace struct {
	jobDir        string
	repoDir       string
	refDir        string
	repoMapDir    string
	removeOnClose bool
}

func (ws *tutorialWorkspace) Close() error {
	if ws != nil && ws.removeOnClose && ws.jobDir != "" {
		return os.RemoveAll(ws.jobDir)
	}
	return nil
}

func (w *tutorialWorker) openWorkspace(name, project string) (*tutorialWorkspace, error) {
	var (
		jobDir        string
		removeOnClose bool
	)
	if w.cfg.WorkRoot == "" {
		dir, err := os.MkdirTemp("", "krakozhia-tutorial-*")
		if err != nil {
			return nil, err
		}
		jobDir = dir
		removeOnClose = true
	} else {
		safeName := strings.Map(func(r rune) rune {
			if (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') || r == '-' || r == '_' {
				return r
			}
			return '_'
		}, name)
		if safeName == "" {
			safeName = "tutorial"
		}
		dir := filepath.Join(w.cfg.WorkRoot, safeName)
		if err := ensureContainedDir(w.cfg.WorkRoot, dir); err != nil {
			return nil, err
		}
		if err := os.RemoveAll(dir); err != nil {
			return nil, err
		}
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return nil, err
		}
		jobDir = dir
	}

	ws := &tutorialWorkspace{
		jobDir:        jobDir,
		repoDir:       filepath.Join(jobDir, "repo"),
		refDir:        filepath.Join(jobDir, "reference"),
		repoMapDir:    w.lookupRepoMap(project),
		removeOnClose: removeOnClose,
	}
	if err := os.MkdirAll(ws.repoDir, 0o700); err != nil {
		_ = ws.Close()
		return nil, err
	}
	if err := os.MkdirAll(ws.refDir, 0o700); err != nil {
		_ = ws.Close()
		return nil, err
	}
	return ws, nil
}

func (w *tutorialWorker) materializeGenerationWorkspace(
	ctx context.Context,
	tut *store.Tutorial,
) (*tutorialWorkspace, error) {
	ws, err := w.openWorkspace(tut.ID, tut.Project)
	if err != nil {
		return nil, err
	}

	reqPayload, err := json.Marshal(struct {
		TutorialID  string  `json:"tutorial_id"`
		ReviewID    *string `json:"review_id,omitzero"`
		Project     string  `json:"project"`
		Title       string  `json:"title"`
		FocusPrompt string  `json:"focus_prompt,omitempty"`
	}{
		TutorialID:  tut.ID,
		ReviewID:    tut.ReviewID,
		Project:     tut.Project,
		Title:       tut.Title,
		FocusPrompt: tut.FocusPrompt,
	}, jsontext.WithIndent("  "))
	if err != nil {
		_ = ws.Close()
		return nil, err
	}
	if err := safeWriteUnderRoot(ws.refDir, "tutorial_request.json", reqPayload, 0o600); err != nil {
		_ = ws.Close()
		return nil, err
	}

	if tut.ReviewID != nil && strings.TrimSpace(*tut.ReviewID) != "" {
		if err := w.materializeReviewReference(ctx, ws.refDir, *tut.ReviewID); err != nil {
			_ = ws.Close()
			return nil, err
		}
	}
	return ws, nil
}

func (w *tutorialWorker) materializeQAWorkspace(
	ctx context.Context,
	detail *store.TutorialDetail,
) (*tutorialWorkspace, error) {
	ws, err := w.openWorkspace(detail.Tutorial.ID+"-qa", detail.Tutorial.Project)
	if err != nil {
		return nil, err
	}

	files := slices.Clone(detail.Files)
	slices.SortFunc(files, func(a, b store.TutorialFile) int {
		if a.StepIndex != b.StepIndex {
			return cmp.Compare(a.StepIndex, b.StepIndex)
		}
		return strings.Compare(a.Path, b.Path)
	})
	for i := range files {
		f := &files[i]
		if f.ChangeType == store.FileChangeDeleted {
			target, pathErr := containedTarget(ws.repoDir, f.Path)
			if pathErr != nil {
				_ = ws.Close()
				return nil, pathErr
			}
			if rmErr := os.Remove(target); rmErr != nil && !errors.Is(rmErr, os.ErrNotExist) {
				_ = ws.Close()
				return nil, rmErr
			}
			continue
		}
		if len(f.AfterContent) > maxMaterializedFileSize {
			continue
		}
		if writeErr := safeWriteUnderRoot(ws.repoDir, f.Path, []byte(f.AfterContent), 0o600); writeErr != nil {
			_ = ws.Close()
			return nil, writeErr
		}
	}

	detailPayload, err := json.Marshal(struct {
		Tutorial store.Tutorial                `json:"tutorial"`
		Steps    []store.TutorialStep          `json:"steps"`
		Notes    []store.TutorialNote          `json:"notes"`
		Comments []store.TutorialCommentThread `json:"comments"`
	}{
		Tutorial: detail.Tutorial,
		Steps:    detail.Steps,
		Notes:    detail.Notes,
		Comments: detail.Comments,
	}, jsontext.WithIndent("  "))
	if err != nil {
		_ = ws.Close()
		return nil, err
	}
	if err := safeWriteUnderRoot(ws.refDir, "tutorial_detail.json", detailPayload, 0o600); err != nil {
		_ = ws.Close()
		return nil, err
	}

	if detail.Tutorial.ReviewID != nil && strings.TrimSpace(*detail.Tutorial.ReviewID) != "" {
		if err := w.materializeReviewReference(ctx, ws.refDir, *detail.Tutorial.ReviewID); err != nil {
			w.logf("worker: optional review context %s unavailable: %v", *detail.Tutorial.ReviewID, err)
		}
	}
	return ws, nil
}

func (w *tutorialWorker) materializeReviewReference(ctx context.Context, refDir, reviewID string) error {
	rev, err := w.client.GetReviewDetail(ctx, reviewID, 0)
	if err != nil {
		return err
	}
	reviewRoot := filepath.Join(refDir, "review")
	if err := os.MkdirAll(reviewRoot, 0o700); err != nil {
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
	fmt.Fprintf(&manifest, "# Source PR: %s (%s)\n\n", rev.Review.Title, rev.Review.ID)
	fmt.Fprintf(&manifest, "- Project: `%s`\n- Branch: `%s`\n- Status: `%s`\n\n## Files\n\n", rev.Review.Project, rev.Review.Branch, rev.Review.Status)

	for i := range rev.Files {
		f := &rev.Files[i]
		cleanPath, pathErr := store.ValidateRelativePath(f.Path)
		if pathErr != nil {
			return pathErr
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
			if err := safeWriteUnderRoot(reviewRoot, "files/"+cleanPath, []byte(f.AfterContent), 0o600); err != nil {
				return err
			}
		}
		if f.BeforeContent != "" && len(f.BeforeContent) <= maxMaterializedFileSize {
			if err := safeWriteUnderRoot(reviewRoot, "before/"+cleanPath, []byte(f.BeforeContent), 0o600); err != nil {
				return err
			}
		}
		if f.UnifiedDiff != "" && len(f.UnifiedDiff) <= maxMaterializedFileSize {
			if err := safeWriteUnderRoot(reviewRoot, "diffs/"+cleanPath+".patch", []byte(f.UnifiedDiff), 0o600); err != nil {
				return err
			}
		}
	}

	metaBytes, err := json.Marshal(struct {
		Review   store.Review                `json:"review"`
		Revision store.ReviewRevision        `json:"revision"`
		Files    []reviewFileSummary         `json:"files"`
		WhyNotes []store.ReviewWhyNote       `json:"why_notes"`
		Comments []store.ReviewCommentThread `json:"comments"`
	}{
		Review:   rev.Review,
		Revision: rev.Revision,
		Files:    fileSummaries,
		WhyNotes: rev.WhyNotes,
		Comments: rev.Comments,
	}, jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	if err := safeWriteUnderRoot(reviewRoot, "review.json", metaBytes, 0o600); err != nil {
		return err
	}
	return safeWriteUnderRoot(reviewRoot, "manifest.md", []byte(manifest.String()), 0o600)
}

func (w *tutorialWorker) lookupRepoMap(project string) string {
	dir, ok := w.cfg.RepoMap[project]
	if !ok {
		return ""
	}
	info, err := os.Stat(dir)
	if err != nil || !info.IsDir() {
		return ""
	}
	return dir
}

func containedTarget(rootDir, relPath string) (string, error) {
	cleanRel, err := store.ValidateRelativePath(relPath)
	if err != nil {
		return "", err
	}
	absRoot, err := filepath.Abs(rootDir)
	if err != nil {
		return "", err
	}
	target := filepath.Join(absRoot, filepath.FromSlash(cleanRel))
	if err := ensureContainedDir(absRoot, target); err != nil {
		return "", fmt.Errorf("path %q escapes workspace root: %w", relPath, err)
	}
	return target, nil
}

func ensureContainedDir(rootDir, dir string) error {
	absRoot, err := filepath.Abs(rootDir)
	if err != nil {
		return err
	}
	absDir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	rel, err := filepath.Rel(absRoot, absDir)
	if err != nil || rel == "." || strings.HasPrefix(rel, "..") || filepath.IsAbs(rel) {
		return fmt.Errorf("directory %q escapes root", dir)
	}
	return nil
}

func safeWriteUnderRoot(rootDir, relPath string, data []byte, mode os.FileMode) error {
	target, err := containedTarget(rootDir, relPath)
	if err != nil {
		return err
	}
	if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
		return err
	}
	return os.WriteFile(target, data, mode)
}

type agentRunResult struct {
	conversationID string
	output         string
}

func buildAgentArgs(agentBin, prompt, workDir, refDir, repoMapDir, resumeConvID string) []string {
	// Normalize backslashes so Windows paths resolve consistently on Unix.
	base := strings.ToLower(path.Base(strings.ReplaceAll(agentBin, "\\", "/")))
	switch ext := path.Ext(base); ext {
	case ".exe", ".cmd", ".bat":
		// exec.LookPath resolves "claude" to "claude.exe" on Windows.
		base = strings.TrimSuffix(base, ext)
	}
	switch base {
	case "claude":
		// acceptEdits denies Bash and MCP calls in print mode, and the agent needs both.
		args := []string{"-p", prompt, "--output-format", "json", "--permission-mode", "auto", "--add-dir", refDir}
		if repoMapDir != "" {
			args = append(args, "--add-dir", repoMapDir)
		}
		if resumeConvID != "" {
			args = append(args, "--resume", resumeConvID)
		}
		return args
	case "codex":
		if resumeConvID != "" {
			return []string{"exec", "resume", "--json", resumeConvID, prompt}
		}
		args := []string{"exec", "--sandbox", "workspace-write", "--json", "-C", workDir, "--add-dir", refDir}
		if repoMapDir != "" {
			args = append(args, "--add-dir", repoMapDir)
		}
		return append(args, prompt)
	default:
		args := []string{"-p", prompt, "--output-format", "json", "--mode", "auto", "--add-dir", refDir}
		if repoMapDir != "" {
			args = append(args, "--add-dir", repoMapDir)
		}
		if resumeConvID != "" {
			args = append(args, "-r", resumeConvID)
		}
		return args
	}
}

func runExternalAgent(
	ctx context.Context,
	agentBin string,
	prompt string,
	workDir string,
	refDir string,
	repoMapDir string,
	resumeConvID string,
	claimToken string,
) (agentRunResult, error) {
	args := buildAgentArgs(agentBin, prompt, workDir, refDir, repoMapDir, resumeConvID)
	cmd := exec.CommandContext(ctx, agentBin, args...)
	cmd.Dir = workDir
	if claimToken != "" {
		cmd.Env = append(os.Environ(), "KRAKOZHIA_TUTORIAL_CLAIM_TOKEN="+claimToken)
	}

	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr

	err := cmd.Run()
	convID := extractConversationID(stdout.Bytes())

	combined := strings.TrimSpace(stderr.String())
	if combined == "" {
		combined = strings.TrimSpace(stdout.String())
	}
	return agentRunResult{
		conversationID: convID,
		output:         combined,
	}, err
}

type agentConvIDPayload struct {
	ConversationID string `json:"conversation_id"`
	CamelConvID    string `json:"conversationId"`
	SessionID      string `json:"session_id"`
}

func extractConversationID(raw []byte) string {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 {
		return ""
	}
	if id := decodeConvIDObject(trimmed); id != "" {
		return id
	}
	var lastID string
	// Claude Code prints a JSON array of messages instead of one object when verbose is on.
	var msgs []jsontext.Value
	if err := json.Unmarshal(trimmed, &msgs); err == nil {
		for _, m := range msgs {
			if id := decodeConvIDObject(m); id != "" {
				lastID = id
			}
		}
		return lastID
	}
	for line := range strings.SplitSeq(string(trimmed), "\n") {
		line = strings.TrimSpace(line)
		if line == "" || line[0] != '{' {
			continue
		}
		if id := decodeConvIDObject([]byte(line)); id != "" {
			lastID = id
		}
	}
	return lastID
}

func decodeConvIDObject(data []byte) string {
	var p agentConvIDPayload
	if err := json.Unmarshal(data, &p); err != nil {
		return ""
	}
	return cmp.Or(strings.TrimSpace(p.ConversationID), strings.TrimSpace(p.CamelConvID), strings.TrimSpace(p.SessionID))
}

func formatAgentError(runErr error, output string) string {
	msg := runErr.Error()
	cleanOut := strings.TrimSpace(output)
	if cleanOut != "" {
		if len(secrets.Scan(cleanOut)) > 0 {
			cleanOut = "[output redacted: matched secret rule]"
		}
		msg = msg + ": " + cleanOut
	}
	return truncateRunes(msg, maxWorkerErrorExcerpt)
}

func findTutorialCommentThread(threads []store.TutorialCommentThread, commentID int64) (store.TutorialCommentThread, bool) {
	for i := range threads {
		t := threads[i]
		if t.Root.ID == commentID {
			return t, true
		}
		for _, r := range t.Replies {
			if r.ID == commentID {
				return t, true
			}
		}
	}
	return store.TutorialCommentThread{}, false
}

func buildTutorialGenerationPrompt(tut *store.Tutorial, refDir, repoMapDir, claimToken string) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Generate an interactive Learn the PR tutorial in the current working directory for tutorial %q.\n\n", tut.ID)
	fmt.Fprintf(&b, "Metadata:\n- Tutorial ID: %s\n- Project: %s\n- Title: %s\n", tut.ID, tut.Project, tut.Title)
	if claimToken != "" {
		fmt.Fprintf(&b, "- Claim Token: %s\n", claimToken)
	}
	if tut.ReviewID != nil {
		fmt.Fprintf(&b, "- Source Review ID: %s\n", *tut.ReviewID)
	}
	if tut.FocusPrompt != "" {
		fmt.Fprintf(&b, "- Focus Prompt: %s\n", tut.FocusPrompt)
	}
	fmt.Fprintf(&b, "\nContext directories:\n- Materialized reference context (read-only): %s\n", refDir)
	if repoMapDir != "" {
		fmt.Fprintf(&b, "- Read-only project checkout (never modify files here): %s\n", repoMapDir)
	}
	b.WriteString("\nInstructions:\n")
	if tut.ReviewID != nil {
		fmt.Fprintf(&b, "1. Read %s, %s, and %s to understand the source PR design, invariants, and edge cases. Also query krakozhia MCP tools for project brief, specs, or learnings.\n",
			filepath.Join(refDir, "review", "manifest.md"),
			filepath.Join(refDir, "review", "review.json"),
			filepath.Join(refDir, "review", "files"))
	} else {
		fmt.Fprintf(&b, "1. Read %s and query krakozhia MCP tools for project brief, specs, or learnings.\n",
			filepath.Join(refDir, "tutorial_request.json"))
	}
	b.WriteString("2. Build a standalone 20-30% scope implementation inside the current directory (do not copy reference files here; do not re-implement the full PR).\n")
	b.WriteString("3. Initialize a git repository with `git init` and author 5 to 8 clean, compiling, tested commits. Run build and test commands at every step and save exact commands with short output excerpts.\n")
	fmt.Fprintf(&b, "4. Run `krakozhia tutorial push --tutorial %s --repo .` inside this directory to upload the git commit steps.\n", tut.ID)
	if claimToken != "" {
		fmt.Fprintf(&b, "5. Call MCP `save_tutorial_notes` with `tutorial_id=%q`, `claim_token=%q`, `overview_md`, explicit `scope` (`included` and `omitted` citing PR file paths, lines, and snippets), verified https `sources`, per-step `visuals` (`diagram`, `comparison`, `explorer`), line-anchored `sections`, verified `checks`, and `notes` to publish and mark the tutorial ready.\n", tut.ID, claimToken)
	} else {
		fmt.Fprintf(&b, "5. Call MCP `save_tutorial_notes` with `tutorial_id=%q`, `overview_md`, explicit `scope` (`included` and `omitted` citing PR file paths, lines, and snippets), verified https `sources`, per-step `visuals` (`diagram`, `comparison`, `explorer`), line-anchored `sections`, verified `checks`, and `notes` to publish and mark the tutorial ready.\n", tut.ID)
	}
	b.WriteString("6. Write all English prose in ASD-STE100 Simplified Technical English without em-dashes or en-dashes.\n")
	return b.String()
}

func buildTutorialQAPrompt(detail *store.TutorialDetail, thread *store.TutorialCommentThread, refDir, repoMapDir string) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Answer a learner question on krakozhia tutorial %q (%s).\n\n", detail.Tutorial.ID, detail.Tutorial.Title)
	fmt.Fprintf(&b, "Comment ID: %d\nStep Index: %d\nSide: %s\n", thread.Root.ID, thread.Root.StepIndex, thread.Root.Side)
	if thread.Root.FilePath != "" {
		fmt.Fprintf(&b, "File: %s:%d-%d\n", thread.Root.FilePath, thread.Root.StartLine, thread.Root.EndLine)
	}
	if thread.Root.CodeSnippet != "" {
		fmt.Fprintf(&b, "\nAnchored Snippet:\n```\n%s\n```\n", thread.Root.CodeSnippet)
	}
	fmt.Fprintf(&b, "\nQuestion:\n%s\n", thread.Root.Body)
	if len(thread.Replies) > 0 {
		b.WriteString("\nExisting Replies:\n")
		for _, r := range thread.Replies {
			fmt.Fprintf(&b, "- [%s] %s\n", r.Author, r.Body)
		}
	}
	fmt.Fprintf(&b, "\nWorkspace:\n- Standalone code snapshot: current directory\n- Reference metadata: %s\n", refDir)
	if repoMapDir != "" {
		fmt.Fprintf(&b, "- Read-only source checkout: %s\n", repoMapDir)
	}
	fmt.Fprintf(&b, "\nReply via MCP `reply_tutorial_comment` with `tutorial_id=%q`, `comment_id=%d`, a clear answer in ASD-STE100 English, optional `references`, and `status=\"addressed\"`.\n", detail.Tutorial.ID, thread.Root.ID)
	return b.String()
}
