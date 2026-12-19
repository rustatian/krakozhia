package tutorialsvc

import (
	"archive/tar"
	"bytes"
	"cmp"
	"compress/gzip"
	"context"
	"fmt"
	"io"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultClaimStaleSeconds = 300
	maxClaimStaleSeconds     = 24 * 60 * 60
)

// TutorialPagePayload bundles lightweight tutorial metadata and live worker presence.
type TutorialPagePayload struct {
	URL          string
	WorkerOnline bool
	Page         store.TutorialPageData
}

// GetStepFiles returns file snapshots for one tutorial step along with current tutorial status.
func (s *Service) GetStepFiles(ctx context.Context, tutorialID string, stepIndex int) (api.TutorialStepFilesResponse, string, error) {
	if stepIndex < 0 {
		return api.TutorialStepFilesResponse{}, "", httpx.BadRequestError{Msg: "stepIndex must be a non-negative integer"}
	}
	files, status, err := s.store.GetTutorialStepFiles(ctx, tutorialID, stepIndex)
	if err != nil {
		return api.TutorialStepFilesResponse{}, "", err
	}
	return api.TutorialStepFilesResponse{
		TutorialID: tutorialID,
		StepIndex:  stepIndex,
		Files:      files,
	}, status, nil
}

func (s *Service) handleGetTutorialStepFiles(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	stepIndex, err := strconv.Atoi(strings.TrimSpace(r.PathValue("stepIndex")))
	if err != nil || stepIndex < 0 {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "stepIndex must be a non-negative integer"})
		return
	}
	resp, status, err := s.GetStepFiles(r.Context(), id, stepIndex)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	if status == store.TutorialStatusReady {
		w.Header().Set("Cache-Control", "private, max-age=300")
	} else {
		w.Header().Set("Cache-Control", "no-store")
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

type tutorialBusOpts struct {
	skipHub         bool
	affectsProjects bool
	activityAction  string
	activityTitle   string
	activityDetail  string
}

func (s *Service) publishTutorialLifecycleEvent(ctx context.Context, ev *api.TutorialEvent, opts tutorialBusOpts) {
	needHubSummary := ev != nil && ev.Event != "tutorial.deleted" && !opts.skipHub && s.hub.hasSubscribers(ev.TutorialID)
	needBusSummary := s.bus != nil && ev != nil && ev.Event != "tutorial.deleted" && (ev.Project == "" || (opts.activityAction != "" && opts.activityTitle == ""))
	if needHubSummary || needBusSummary {
		summary := s.bestEffortTutorialSummary(ctx, ev.TutorialID)
		ev.TutorialSummary = summary
		if summary != nil {
			if ev.Project == "" {
				ev.Project = summary.Project
			}
			if opts.activityTitle == "" {
				opts.activityTitle = summary.Title
			}
		}
	}
	if ev != nil && !opts.skipHub {
		s.hub.publish(ev)
	}
	if s.bus == nil || ev == nil {
		return
	}
	var act *eventbus.Activity
	if opts.activityAction != "" {
		act = &eventbus.Activity{
			Topic:  eventbus.TopicTutorial,
			Action: opts.activityAction,
			Title:  opts.activityTitle,
			Detail: opts.activityDetail,
		}
	}
	s.bus.Publish(eventbus.Event{
		Topic:           eventbus.TopicTutorial,
		Action:          ev.Event,
		Project:         ev.Project,
		TargetID:        ev.TutorialID,
		Deleted:         ev.Event == "tutorial.deleted",
		AffectsProjects: opts.affectsProjects,
		Activity:        act,
	})
}

// Create creates a new tutorial request or manual upload and notifies global workers when requested.
func (s *Service) Create(ctx context.Context, req *store.CreateTutorialInput) (api.TutorialSummaryResponse, error) {
	if req == nil {
		return api.TutorialSummaryResponse{}, httpx.BadRequestError{Msg: "request is required"}
	}
	created, err := s.store.CreateTutorial(ctx, req)
	if err != nil {
		return api.TutorialSummaryResponse{}, err
	}
	eventName := "tutorial.created"
	if created.Status == store.TutorialStatusRequested {
		eventName = "tutorial.requested"
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         eventName,
		TutorialID:    created.ID,
		ReviewID:      created.ReviewID,
		Project:       created.Project,
		Status:        created.Status,
		StatusMessage: created.StatusMessage,
	}, tutorialBusOpts{
		skipHub:         created.Status != store.TutorialStatusRequested,
		affectsProjects: true,
		activityAction:  created.Status,
		activityTitle:   created.Title,
		activityDetail:  created.Status,
	})
	return api.TutorialSummaryResponse{
		URL:      s.TutorialURL(ctx, created.ID),
		Tutorial: created,
	}, nil
}

func (s *Service) handleCreateTutorial(w http.ResponseWriter, r *http.Request) {
	var req store.CreateTutorialInput
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.Create(r.Context(), &req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp.URL = s.tutorialURL(r.Context(), r, resp.ID)
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// PushSteps replaces deterministic git-commit file steps for a tutorial under its active claim lease.
func (s *Service) PushSteps(ctx context.Context, tutorialID, claimToken string, steps []store.TutorialStepUploadInput) (api.PushTutorialStepsResponse, error) {
	manifests, err := s.store.ReplaceTutorialSteps(ctx, tutorialID, claimToken, steps)
	if err != nil {
		return api.PushTutorialStepsResponse{}, err
	}
	s.hub.noteWorkerActivity(tutorialID)
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:      "tutorial.steps",
		TutorialID: tutorialID,
	}, tutorialBusOpts{
		affectsProjects: true,
	})
	return api.PushTutorialStepsResponse{
		TutorialID: tutorialID,
		URL:        s.TutorialURL(ctx, tutorialID),
		Steps:      manifests,
	}, nil
}

func (s *Service) handlePushTutorialSteps(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req api.PushTutorialStepsRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.PushSteps(r.Context(), tutorialID, req.ClaimToken, req.Steps)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp.URL = s.tutorialURL(r.Context(), r, tutorialID)
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// Claim acquires or reclaims a queued or stale-generating tutorial lease for a worker.
func (s *Service) Claim(ctx context.Context, tutorialID, workerID string, staleAfterSeconds int) (api.ClaimTutorialResponse, error) {
	staleSec := cmp.Or(staleAfterSeconds, defaultClaimStaleSeconds)
	if staleSec < 1 || staleSec > maxClaimStaleSeconds {
		return api.ClaimTutorialResponse{}, httpx.BadRequestError{Msg: fmt.Sprintf("stale_after_seconds must be between 1 and %d", maxClaimStaleSeconds)}
	}
	tut, claimed, err := s.store.ClaimTutorial(ctx, tutorialID, workerID, time.Duration(staleSec)*time.Second)
	if err != nil {
		return api.ClaimTutorialResponse{}, err
	}
	if claimed {
		s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
			Event:         "tutorial.status",
			TutorialID:    tut.ID,
			ReviewID:      tut.ReviewID,
			Project:       tut.Project,
			Status:        tut.Status,
			StatusMessage: tut.StatusMessage,
		}, tutorialBusOpts{
			affectsProjects: true,
			activityAction:  tut.Status,
			activityTitle:   tut.Title,
			activityDetail:  tut.Status,
		})
	}
	return api.ClaimTutorialResponse{
		Claimed:  claimed,
		Tutorial: tut,
	}, nil
}

func (s *Service) handleClaimTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req api.ClaimTutorialRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	resp, err := s.Claim(r.Context(), tutorialID, req.WorkerID, req.StaleAfterSeconds)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, resp)
}

// Heartbeat refreshes a worker lease on a generating tutorial and publishes optional stage updates.
func (s *Service) Heartbeat(ctx context.Context, tutorialID string, req *api.HeartbeatTutorialRequest) error {
	if req == nil {
		return httpx.BadRequestError{Msg: "request is required"}
	}
	if err := s.store.HeartbeatTutorial(ctx, tutorialID, req.WorkerID, req.ClaimToken, req.StatusMessage, req.SourceConversationID); err != nil {
		return err
	}
	if msg := strings.TrimSpace(req.StatusMessage); msg != "" {
		s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
			Event:         "tutorial.status",
			TutorialID:    tutorialID,
			Status:        store.TutorialStatusGenerating,
			StatusMessage: msg,
		}, tutorialBusOpts{})
	}
	return nil
}

func (s *Service) handleHeartbeatTutorial(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req api.HeartbeatTutorialRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	if err := s.Heartbeat(r.Context(), tutorialID, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

func (s *Service) handleUpdateTutorialStatus(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var req api.UpdateTutorialStatusRequest
	if err := httpx.DecodeGzipJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	req.TutorialID = tutorialID
	updated, err := s.UpdateStatus(r.Context(), &req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, updated)
}

// List returns tutorial summaries filtered by project, review, and status.
func (s *Service) List(ctx context.Context, filter *store.TutorialFilter) ([]api.TutorialSummaryResponse, error) {
	rows, err := s.store.ListTutorials(ctx, filter)
	if err != nil {
		return nil, err
	}
	out := make([]api.TutorialSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, api.TutorialSummaryResponse{
			URL:             s.TutorialURL(ctx, row.ID),
			TutorialSummary: *row,
		})
	}
	return out, nil
}

func (s *Service) handleListTutorials(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rows, err := s.store.ListTutorials(r.Context(), &store.TutorialFilter{
		Project:  strings.TrimSpace(q.Get("project")),
		ReviewID: strings.TrimSpace(q.Get("review_id")),
		Status:   strings.TrimSpace(q.Get("status")),
		Limit:    httpx.ParseIntQuery(q.Get("limit"), 50),
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	out := make([]api.TutorialSummaryResponse, 0, len(rows))
	for i := range rows {
		row := &rows[i]
		out = append(out, api.TutorialSummaryResponse{
			URL:             s.tutorialURL(r.Context(), r, row.ID),
			TutorialSummary: *row,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Tutorials []api.TutorialSummaryResponse `json:"tutorials"`
	}{Tutorials: out})
}

// GetDetail loads a full tutorial including all step files.
func (s *Service) GetDetail(ctx context.Context, id string) (api.TutorialDetailResponse, error) {
	detail, err := s.store.GetTutorial(ctx, id)
	if err != nil {
		return api.TutorialDetailResponse{}, err
	}
	return api.TutorialDetailResponse{
		URL:            s.TutorialURL(ctx, id),
		TutorialDetail: detail,
	}, nil
}

// GetPageData loads lightweight tutorial metadata without step file bodies, plus live worker presence.
func (s *Service) GetPageData(ctx context.Context, id string) (TutorialPagePayload, error) {
	page, err := s.store.GetTutorialPageData(ctx, id)
	if err != nil {
		return TutorialPagePayload{}, err
	}
	return TutorialPagePayload{
		URL:          s.TutorialURL(ctx, page.Tutorial.ID),
		WorkerOnline: s.IsWorkerOnline(page.Tutorial.ID),
		Page:         page,
	}, nil
}

func (s *Service) handleGetTutorial(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	detail, err := s.store.GetTutorial(r.Context(), id)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, api.TutorialDetailResponse{
		URL:            s.tutorialURL(r.Context(), r, id),
		TutorialDetail: detail,
	})
}

// Delete removes a tutorial and notifies global workers and live subscribers.
func (s *Service) Delete(ctx context.Context, id string) error {
	cleanID := strings.TrimSpace(id)
	if cleanID == "" {
		return httpx.BadRequestError{Msg: "tutorial id is required"}
	}
	prev := s.bestEffortTutorialSummary(ctx, cleanID)
	if err := s.store.DeleteTutorial(ctx, cleanID); err != nil {
		return err
	}
	var project, title string
	if prev != nil {
		project = prev.Project
		title = prev.Title
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:      "tutorial.deleted",
		TutorialID: cleanID,
		Project:    project,
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  "deleted",
		activityTitle:   cmp.Or(title, cleanID),
		activityDetail:  "deleted",
	})
	return nil
}

func (s *Service) handleDeleteTutorial(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.PathValue("id"))
	if err := s.Delete(r.Context(), id); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

// RequestFromReview creates a Learn the PR tutorial request from an existing review and broadcasts a worker event.
func (s *Service) RequestFromReview(ctx context.Context, reviewID, focusPrompt string) (store.Tutorial, error) {
	created, err := s.store.RequestTutorialFromReview(ctx, reviewID, focusPrompt)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         "tutorial.requested",
		TutorialID:    created.ID,
		ReviewID:      created.ReviewID,
		Project:       created.Project,
		Status:        created.Status,
		StatusMessage: created.StatusMessage,
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  created.Status,
		activityTitle:   created.Title,
		activityDetail:  created.Status,
	})
	return created, nil
}

// Retry requeues a failed or cancelled tutorial and notifies connected workers.
func (s *Service) Retry(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.RetryTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         "tutorial.requested",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  "retried",
		activityTitle:   updated.Title,
		activityDetail:  updated.Status,
	})
	return updated, nil
}

// Cancel cancels an in-progress or queued tutorial and notifies connected workers and browsers.
func (s *Service) Cancel(ctx context.Context, tutorialID string) (store.Tutorial, error) {
	updated, err := s.store.CancelTutorial(ctx, tutorialID)
	if err != nil {
		return store.Tutorial{}, err
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         "tutorial.cancelled",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  updated.Status,
		activityTitle:   updated.Title,
		activityDetail:  updated.Status,
	})
	return updated, nil
}

// SetStepCompleted toggles persistent step completion state and publishes an SSE update.
func (s *Service) SetStepCompleted(ctx context.Context, tutorialID string, stepIndex int, completed bool) (store.TutorialStep, error) {
	step, err := s.store.SetTutorialStepCompleted(ctx, tutorialID, stepIndex, completed)
	if err != nil {
		return store.TutorialStep{}, err
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:      "step.completed",
		TutorialID: tutorialID,
		StepIndex:  new(step.StepIndex),
		Completed:  new(step.Completed),
	}, tutorialBusOpts{})
	return step, nil
}

func newTutorialCommentLifecycleEvent(evType, parentStatus string, c store.TutorialComment) *api.TutorialEvent {
	ev := &api.TutorialEvent{
		Event:        evType,
		TutorialID:   c.TutorialID,
		StepIndex:    new(c.StepIndex),
		Comment:      &c,
		AfterComment: c.ID,
	}
	if evType == "comment.replied" {
		ev.Status = parentStatus
	}
	return ev
}

// CreateComment persists a human learner question or reply and publishes an SSE notification.
func (s *Service) CreateComment(ctx context.Context, in *store.AddTutorialCommentInput) (store.TutorialComment, error) {
	if in == nil {
		return store.TutorialComment{}, fmt.Errorf("%w: comment input is required", store.ErrInvalidInput)
	}
	if in.ParentID != nil && *in.ParentID <= 0 {
		return store.TutorialComment{}, fmt.Errorf("%w: parent_id must be positive", store.ErrInvalidInput)
	}
	if in.ParentID != nil {
		in.SetParentStatus = store.CommentStatusOpen
	}
	if strings.TrimSpace(in.Side) == "" {
		if strings.TrimSpace(in.FilePath) == "" {
			in.Side = store.TutorialCommentSideGeneral
		} else {
			in.Side = store.TutorialCommentSideFile
		}
	}
	in.Author = store.CommentAuthorHuman
	created, err := s.store.AddTutorialComment(ctx, in)
	if err != nil {
		return store.TutorialComment{}, err
	}
	evType := "tutorial.comment.created"
	actAction := "commented"
	if in.ParentID != nil {
		evType = "comment.replied"
		actAction = "replied"
	}
	s.publishTutorialLifecycleEvent(ctx, newTutorialCommentLifecycleEvent(evType, in.SetParentStatus, created), tutorialBusOpts{
		affectsProjects: true,
		activityAction:  actAction,
		activityDetail:  cmp.Or(created.FilePath, fmt.Sprintf("step %d", created.StepIndex)),
	})
	return created, nil
}

// UpdateCommentStatus updates a tutorial Q&A comment thread status and notifies SSE watchers.
func (s *Service) UpdateCommentStatus(ctx context.Context, tutorialID string, commentID int64, status string) (store.TutorialComment, error) {
	cleanStatus := strings.TrimSpace(status)
	if cleanStatus != store.CommentStatusResolved && cleanStatus != store.CommentStatusOpen {
		return store.TutorialComment{}, fmt.Errorf("%w: status must be resolved or open", store.ErrInvalidInput)
	}
	updated, err := s.store.UpdateTutorialCommentStatus(ctx, tutorialID, commentID, cleanStatus)
	if err != nil {
		return store.TutorialComment{}, err
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:      "comment.status",
		TutorialID: tutorialID,
		StepIndex:  new(updated.StepIndex),
		Status:     updated.Status,
		Comment:    &updated,
	}, tutorialBusOpts{affectsProjects: true})
	return updated, nil
}

// BuildArchive builds a deterministic .tar.gz archive of the tutorial repository snapshot up to stepIndex (or final step when nil).
func (s *Service) BuildArchive(ctx context.Context, tutorialID string, stepIndex *int) (string, []byte, error) {
	detail, err := s.store.GetTutorial(ctx, strings.TrimSpace(tutorialID))
	if err != nil {
		return "", nil, err
	}
	if len(detail.Steps) == 0 {
		return "", nil, httpx.BadRequestError{Msg: "tutorial has no uploaded steps"}
	}
	lastStep := detail.Steps[len(detail.Steps)-1].StepIndex
	targetStep := lastStep
	if stepIndex != nil {
		if *stepIndex < 0 || *stepIndex > lastStep {
			return "", nil, httpx.BadRequestError{Msg: "invalid step query parameter"}
		}
		targetStep = *stepIndex
	}
	archiveBytes, slug, err := buildTutorialArchiveTarGz(&detail, targetStep)
	if err != nil {
		return "", nil, err
	}
	return slug + ".tar.gz", archiveBytes, nil
}

func (s *Service) handleDownloadTutorialArchive(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	var stepIdx *int
	if rawStep := strings.TrimSpace(r.URL.Query().Get("step")); rawStep != "" {
		parsed, err := strconv.Atoi(rawStep)
		if err != nil || parsed < 0 {
			httpx.WriteError(w, httpx.BadRequestError{Msg: "invalid step query parameter"})
			return
		}
		stepIdx = &parsed
	}
	filename, archiveBytes, err := s.BuildArchive(r.Context(), tutorialID, stepIdx)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	w.Header().Set("Content-Type", "application/gzip")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Content-Disposition", fmt.Sprintf("attachment; filename=%q", filename))
	w.Header().Set("Content-Length", strconv.Itoa(len(archiveBytes)))
	_, _ = w.Write(archiveBytes) //nolint:gosec // binary application/gzip attachment served with nosniff.
}

func buildTutorialArchiveTarGz(detail *store.TutorialDetail, targetStep int) ([]byte, string, error) {
	tree := make(map[string]string)
	for i := range detail.Files {
		f := &detail.Files[i]
		if f.StepIndex > targetStep {
			continue
		}
		cleanPath, err := store.ValidateRelativePath(f.Path)
		if err != nil {
			return nil, "", err
		}
		if f.ChangeType == store.FileChangeDeleted {
			delete(tree, cleanPath)
			continue
		}
		tree[cleanPath] = f.AfterContent
	}

	slug := sanitizeArchiveSlug(detail.Tutorial.Title, detail.Tutorial.ID)
	modTime := detail.Tutorial.UpdatedAt.UTC()
	if modTime.IsZero() {
		modTime = time.Unix(0, 0).UTC()
	}

	var buf bytes.Buffer
	gw := gzip.NewWriter(&buf)
	tw := tar.NewWriter(gw)

	for _, relPath := range slices.Sorted(maps.Keys(tree)) {
		content := tree[relPath]
		mode := int64(0o644)
		if strings.HasSuffix(relPath, ".sh") {
			mode = 0o755
		}
		hdr := &tar.Header{
			Name:     slug + "/" + relPath,
			Mode:     mode,
			Size:     int64(len(content)),
			ModTime:  modTime,
			Typeflag: tar.TypeReg,
		}
		if err := tw.WriteHeader(hdr); err != nil {
			return nil, "", err
		}
		if _, err := io.WriteString(tw, content); err != nil {
			return nil, "", err
		}
	}
	if err := tw.Close(); err != nil {
		return nil, "", err
	}
	if err := gw.Close(); err != nil {
		return nil, "", err
	}
	return buf.Bytes(), slug, nil
}

func sanitizeArchiveSlug(title, fallback string) string {
	var b strings.Builder
	lastDash := false
	for _, r := range strings.ToLower(strings.TrimSpace(title)) {
		switch {
		case (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9'):
			b.WriteRune(r)
			lastDash = false
		case r == '-' || r == '_' || unicode.IsSpace(r):
			if b.Len() > 0 && !lastDash {
				b.WriteByte('-')
				lastDash = true
			}
		}
		if b.Len() >= 48 {
			break
		}
	}
	slug := strings.Trim(b.String(), "-")
	if slug == "" {
		return fallback
	}
	return slug
}

func (s *Service) saveTutorialNotes(ctx context.Context, req *store.SaveTutorialNotesInput) (api.SaveTutorialNotesResponse, error) {
	if req == nil {
		return api.SaveTutorialNotesResponse{}, httpx.BadRequestError{Msg: "request is required"}
	}
	res, err := s.store.SaveTutorialNotes(ctx, req)
	if err != nil {
		return api.SaveTutorialNotesResponse{}, err
	}
	s.hub.noteWorkerActivity(res.ID)
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         "tutorial.status",
		TutorialID:    res.ID,
		Status:        res.Status,
		StatusMessage: "ready",
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  res.Status,
		activityDetail:  fmt.Sprintf("%d steps · %s", res.StepCount, res.Status),
	})
	return api.SaveTutorialNotesResponse{
		TutorialID:   res.ID,
		Status:       res.Status,
		URL:          s.tutorialURL(ctx, nil, res.ID),
		StepCount:    res.StepCount,
		SectionCount: res.SectionCount,
		NoteCount:    res.NoteCount,
	}, nil
}

// UpdateStatus updates a tutorial's lifecycle status and broadcasts the change.
func (s *Service) UpdateStatus(ctx context.Context, req *api.UpdateTutorialStatusRequest) (store.Tutorial, error) {
	if req == nil {
		return store.Tutorial{}, httpx.BadRequestError{Msg: "request is required"}
	}
	updated, err := s.store.UpdateTutorialStatus(ctx, &store.UpdateTutorialStatusInput{
		TutorialID:           req.TutorialID,
		Status:               req.Status,
		StatusMessage:        req.StatusMessage,
		ErrorMessage:         req.ErrorMessage,
		SourceConversationID: req.SourceConversationID,
		ClaimToken:           req.ClaimToken,
	})
	if err != nil {
		return store.Tutorial{}, err
	}
	if updated.Status != store.TutorialStatusGenerating {
		s.hub.clearReplying(updated.ID)
	}
	s.publishTutorialLifecycleEvent(ctx, &api.TutorialEvent{
		Event:         "tutorial.status",
		TutorialID:    updated.ID,
		ReviewID:      updated.ReviewID,
		Project:       updated.Project,
		Status:        updated.Status,
		StatusMessage: updated.StatusMessage,
		ErrorMessage:  updated.ErrorMessage,
	}, tutorialBusOpts{
		affectsProjects: true,
		activityAction:  updated.Status,
		activityTitle:   updated.Title,
		activityDetail:  cmp.Or(updated.ErrorMessage, updated.StatusMessage, updated.Status),
	})
	return updated, nil
}

func (s *Service) replyTutorialComment(ctx context.Context, in *mcpReplyTutorialCommentInput) (store.TutorialComment, error) {
	if in == nil {
		return store.TutorialComment{}, httpx.BadRequestError{Msg: "reply input is required"}
	}
	if in.CommentID <= 0 {
		return store.TutorialComment{}, httpx.BadRequestError{Msg: "positive comment_id is required"}
	}
	cleanID := strings.TrimSpace(in.TutorialID)
	cleanStatus := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusAddressed)
	reply, err := s.store.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID:      cleanID,
		ParentID:        new(in.CommentID),
		Author:          store.CommentAuthorAgent,
		Body:            in.Body,
		References:      in.References,
		SetParentStatus: cleanStatus,
	})
	if err != nil {
		return store.TutorialComment{}, err
	}
	s.hub.noteWorkerActivity(cleanID)
	s.publishTutorialLifecycleEvent(ctx, newTutorialCommentLifecycleEvent("comment.replied", cleanStatus, reply), tutorialBusOpts{
		affectsProjects: true,
		activityAction:  "replied",
		activityDetail:  cmp.Or(reply.FilePath, fmt.Sprintf("step %d", reply.StepIndex)),
	})
	return reply, nil
}

func toMCPGetTutorialResponse(tutorialURL string, detail *store.TutorialDetail) api.MCPGetTutorialResponse {
	filesByStep := make(map[int][]store.TutorialFileManifest)
	for i := range detail.Files {
		f := &detail.Files[i]
		lineCount := store.CountLines(f.AfterContent)
		if f.ChangeType == store.FileChangeDeleted {
			lineCount = store.CountLines(f.BeforeContent)
		}
		filesByStep[f.StepIndex] = append(filesByStep[f.StepIndex], store.TutorialFileManifest{
			Path:         f.Path,
			ChangeType:   f.ChangeType,
			Language:     f.Language,
			LineCount:    lineCount,
			AddedLines:   f.AddedLines,
			DeletedLines: f.DeletedLines,
		})
	}
	steps := make([]api.MCPTutorialStepStats, 0, len(detail.Steps))
	for i := range detail.Steps {
		st := &detail.Steps[i]
		steps = append(steps, api.MCPTutorialStepStats{
			StepIndex: st.StepIndex,
			Title:     st.Title,
			SummaryMD: st.SummaryMD,
			CommitSHA: st.CommitSHA,
			Completed: st.Completed,
			Sections:  st.Sections,
			Checks:    st.Checks,
			Files:     filesByStep[st.StepIndex],
		})
	}
	return api.MCPGetTutorialResponse{
		URL:      tutorialURL,
		Tutorial: detail.Tutorial,
		Steps:    steps,
		Notes:    detail.Notes,
		Comments: detail.Comments,
	}
}
