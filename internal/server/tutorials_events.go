package server

import (
	json "encoding/json/v2"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

// Live tutorial worker presence states exposed over SSE.
const (
	WorkerStatusOnline   = "online"
	WorkerStatusReplying = "replying"
	WorkerStatusOffline  = "offline"
)

// TutorialEvent represents one tutorial lifecycle, progress, step completion, or Q&A event over SSE.
type TutorialEvent struct {
	Event             string                 `json:"event"`
	TutorialID        string                 `json:"tutorial_id"`
	ReviewID          *string                `json:"review_id,omitzero"`
	Project           string                 `json:"project,omitempty"`
	Status            string                 `json:"status,omitempty"`
	StatusMessage     string                 `json:"status_message,omitempty"`
	ErrorMessage      string                 `json:"error_message,omitempty"`
	StepIndex         *int                   `json:"step_index,omitzero"`
	Completed         *bool                  `json:"completed,omitzero"`
	Comment           *store.TutorialComment `json:"comment,omitzero"`
	WorkerStatus      string                 `json:"worker_status,omitempty"`
	Workers           int                    `json:"workers,omitzero"`
	ReplyingCommentID int64                  `json:"replying_comment_id,omitzero"`
	AfterComment      int64                  `json:"next_after_comment,omitzero"`
}

type tutorialSubscriber struct {
	tutorialID string
	isGlobal   bool
	isWatcher  bool
	ch         chan TutorialEvent
}

type tutorialRoom struct {
	subs              map[*tutorialSubscriber]struct{}
	watchers          int
	replyingUntil     time.Time
	replyingCommentID int64
	timer             *time.Timer
	timerGen          uint64
}

func (r *tutorialRoom) presenceStatus(globalWorkers int, now time.Time) string {
	if globalWorkers == 0 && r.watchers == 0 {
		return WorkerStatusOffline
	}
	if !r.replyingUntil.IsZero() && now.Before(r.replyingUntil) {
		return WorkerStatusReplying
	}
	return WorkerStatusOnline
}

func (r *tutorialRoom) activeReplyingCommentID(now time.Time) int64 {
	if r.replyingUntil.IsZero() || !now.Before(r.replyingUntil) {
		return 0
	}
	return r.replyingCommentID
}

type tutorialEventHub struct {
	mu            sync.Mutex
	globalWorkers map[*tutorialSubscriber]struct{}
	rooms         map[string]*tutorialRoom
	humanGrace    time.Duration
	activityTTL   time.Duration
	keepaliveDur  time.Duration
	nextTimerGen  uint64
	done          chan struct{}
	closeOnce     sync.Once
	closed        bool
}

func newTutorialEventHub(keepalive time.Duration) *tutorialEventHub {
	if keepalive <= 0 {
		keepalive = sseKeepaliveInterval
	}
	return &tutorialEventHub{
		globalWorkers: map[*tutorialSubscriber]struct{}{},
		rooms:         map[string]*tutorialRoom{},
		humanGrace:    humanCommentReplyGrace,
		activityTTL:   agentActivityGrace,
		keepaliveDur:  keepalive,
		done:          make(chan struct{}),
	}
}

func (h *tutorialEventHub) close() {
	if h == nil {
		return
	}
	h.closeOnce.Do(func() {
		h.mu.Lock()
		h.closed = true
		for _, room := range h.rooms {
			if room.timer != nil {
				room.timer.Stop()
				room.timer = nil
			}
		}
		clear(h.globalWorkers)
		clear(h.rooms)
		h.mu.Unlock()
		close(h.done)
	})
}

func (h *tutorialEventHub) getOrCreateRoomLocked(tutorialID string) *tutorialRoom {
	room := h.rooms[tutorialID]
	if room == nil {
		room = &tutorialRoom{subs: map[*tutorialSubscriber]struct{}{}}
		h.rooms[tutorialID] = room
	}
	return room
}

func (h *tutorialEventHub) isWorkerOnline(tutorialID string) bool {
	if h == nil {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return false
	}
	if len(h.globalWorkers) > 0 {
		return true
	}
	room := h.rooms[tutorialID]
	if room == nil {
		return false
	}
	return room.presenceStatus(0, time.Now()) != WorkerStatusOffline
}

func (h *tutorialEventHub) buildPresenceLocked(tutorialID string, room *tutorialRoom, now time.Time) TutorialEvent {
	workers := len(h.globalWorkers) + room.watchers
	status := room.presenceStatus(len(h.globalWorkers), now)
	var replyingID int64
	if status == WorkerStatusReplying {
		replyingID = room.activeReplyingCommentID(now)
	}
	return TutorialEvent{
		Event:             "presence",
		TutorialID:        tutorialID,
		WorkerStatus:      status,
		Workers:           workers,
		ReplyingCommentID: replyingID,
	}
}

func (h *tutorialEventHub) setGraceLocked(tutorialID string, room *tutorialRoom, now time.Time, dur time.Duration) {
	if h.closed || dur <= 0 {
		return
	}
	deadline := now.Add(dur)
	if !deadline.After(room.replyingUntil) {
		return
	}
	room.replyingUntil = deadline
	if room.timer != nil {
		room.timer.Stop()
	}
	h.nextTimerGen++
	room.timerGen = h.nextTimerGen
	gen := room.timerGen
	room.timer = time.AfterFunc(dur, func() {
		h.onGraceExpired(tutorialID, gen)
	})
}

func (h *tutorialEventHub) onGraceExpired(tutorialID string, gen uint64) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[tutorialID]
	if room == nil || room.timerGen != gen {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	room.replyingUntil = time.Time{}
	room.replyingCommentID = 0
	room.timer = nil
	if len(room.subs) == 0 && room.watchers == 0 {
		delete(h.rooms, tutorialID)
		h.mu.Unlock()
		return
	}
	presence := h.buildPresenceLocked(tutorialID, room, now)
	subs := slices.Collect(maps.Keys(room.subs))
	h.mu.Unlock()
	fanOutTutorialEvent(subs, &presence)
}

func fanOutTutorialEvent(subs []*tutorialSubscriber, ev *TutorialEvent) {
	for _, sub := range subs {
		select {
		case sub.ch <- *ev:
		default:
		}
	}
}

func (h *tutorialEventHub) subscribeGlobalWorker() *tutorialSubscriber {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil
	}
	sub := &tutorialSubscriber{
		isGlobal: true,
		ch:       make(chan TutorialEvent, 64),
	}
	prevCount := len(h.globalWorkers)
	h.globalWorkers[sub] = struct{}{}
	var notifications []struct {
		subs []*tutorialSubscriber
		ev   TutorialEvent
	}
	if prevCount == 0 {
		now := time.Now()
		for tutID, room := range h.rooms {
			if len(room.subs) == 0 {
				continue
			}
			notifications = append(notifications, struct {
				subs []*tutorialSubscriber
				ev   TutorialEvent
			}{
				subs: slices.Collect(maps.Keys(room.subs)),
				ev:   h.buildPresenceLocked(tutID, room, now),
			})
		}
	}
	h.mu.Unlock()

	for i := range notifications {
		fanOutTutorialEvent(notifications[i].subs, &notifications[i].ev)
	}
	return sub
}

func (h *tutorialEventHub) unsubscribeGlobalWorker(sub *tutorialSubscriber) {
	if h == nil || sub == nil {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	delete(h.globalWorkers, sub)
	var notifications []struct {
		subs []*tutorialSubscriber
		ev   TutorialEvent
	}
	if len(h.globalWorkers) == 0 {
		now := time.Now()
		for tutID, room := range h.rooms {
			if len(room.subs) == 0 {
				continue
			}
			notifications = append(notifications, struct {
				subs []*tutorialSubscriber
				ev   TutorialEvent
			}{
				subs: slices.Collect(maps.Keys(room.subs)),
				ev:   h.buildPresenceLocked(tutID, room, now),
			})
		}
	}
	h.mu.Unlock()

	for i := range notifications {
		fanOutTutorialEvent(notifications[i].subs, &notifications[i].ev)
	}
}

func (h *tutorialEventHub) subscribeTutorial(tutorialID string, isWatcher bool) (*tutorialSubscriber, TutorialEvent) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil, TutorialEvent{Event: "presence", TutorialID: tutorialID, WorkerStatus: WorkerStatusOffline}
	}
	now := time.Now()
	room := h.getOrCreateRoomLocked(tutorialID)
	prevStatus := room.presenceStatus(len(h.globalWorkers), now)

	sub := &tutorialSubscriber{
		tutorialID: tutorialID,
		isWatcher:  isWatcher,
		ch:         make(chan TutorialEvent, 32),
	}
	existing := slices.Collect(maps.Keys(room.subs))
	if isWatcher {
		room.watchers++
	}
	room.subs[sub] = struct{}{}
	presence := h.buildPresenceLocked(tutorialID, room, now)
	h.mu.Unlock()

	if presence.WorkerStatus != prevStatus && len(existing) > 0 {
		fanOutTutorialEvent(existing, &presence)
	}
	return sub, presence
}

func (h *tutorialEventHub) unsubscribeTutorial(sub *tutorialSubscriber) {
	if h == nil || sub == nil || sub.isGlobal {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[sub.tutorialID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	prevStatus := room.presenceStatus(len(h.globalWorkers), now)
	delete(room.subs, sub)
	if sub.isWatcher && room.watchers > 0 {
		room.watchers--
	}

	var subs []*tutorialSubscriber
	var presence TutorialEvent
	if len(room.subs) == 0 && room.watchers == 0 && (room.replyingUntil.IsZero() || !now.Before(room.replyingUntil)) {
		if room.timer != nil {
			room.timer.Stop()
			room.timer = nil
		}
		delete(h.rooms, sub.tutorialID)
	} else {
		presence = h.buildPresenceLocked(sub.tutorialID, room, now)
		if presence.WorkerStatus != prevStatus && len(room.subs) > 0 {
			subs = slices.Collect(maps.Keys(room.subs))
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutTutorialEvent(subs, &presence)
	}
}

func (h *tutorialEventHub) clearReplying(tutorialID string) {
	if h == nil || tutorialID == "" {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[tutorialID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	prevStatus := room.presenceStatus(len(h.globalWorkers), now)
	if room.timer != nil {
		room.timer.Stop()
		room.timer = nil
	}
	room.replyingUntil = time.Time{}
	room.replyingCommentID = 0

	var subs []*tutorialSubscriber
	var presence TutorialEvent
	if len(room.subs) > 0 {
		presence = h.buildPresenceLocked(tutorialID, room, now)
		if presence.WorkerStatus != prevStatus {
			subs = slices.Collect(maps.Keys(room.subs))
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutTutorialEvent(subs, &presence)
	}
}

func (h *tutorialEventHub) noteWorkerActivity(tutorialID string) {
	if h == nil || tutorialID == "" {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[tutorialID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	prevStatus := room.presenceStatus(len(h.globalWorkers), now)
	if room.timer != nil {
		room.timer.Stop()
		room.timer = nil
	}
	room.replyingCommentID = 0
	if len(h.globalWorkers) > 0 || room.watchers > 0 {
		room.replyingUntil = time.Time{}
	} else {
		h.setGraceLocked(tutorialID, room, now, h.activityTTL)
	}
	presence := h.buildPresenceLocked(tutorialID, room, now)
	var subs []*tutorialSubscriber
	if presence.WorkerStatus != prevStatus && len(room.subs) > 0 {
		subs = slices.Collect(maps.Keys(room.subs))
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutTutorialEvent(subs, &presence)
	}
}

func (h *tutorialEventHub) publish(ev *TutorialEvent) {
	if h == nil || ev == nil {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	var workers []*tutorialSubscriber
	switch ev.Event {
	case "tutorial.requested", "tutorial.comment.created", "tutorial.cancelled", "tutorial.deleted":
		workers = slices.Collect(maps.Keys(h.globalWorkers))
	case "comment.replied":
		if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
			workers = slices.Collect(maps.Keys(h.globalWorkers))
		}
	}

	room := h.rooms[ev.TutorialID]
	var extraPresence *TutorialEvent
	var roomSubs []*tutorialSubscriber
	if room != nil {
		prevStatus := room.presenceStatus(len(h.globalWorkers), now)
		prevReplying := room.activeReplyingCommentID(now)

		if (ev.Event == "tutorial.comment.created" || ev.Event == "comment.replied") && ev.Comment != nil {
			if ev.Comment.Author == store.CommentAuthorHuman && (len(h.globalWorkers) > 0 || room.watchers > 0) {
				targetID := ev.Comment.ID
				if ev.Comment.ParentID != nil {
					targetID = *ev.Comment.ParentID
				}
				room.replyingCommentID = targetID
				h.setGraceLocked(ev.TutorialID, room, now, h.humanGrace)
			} else if ev.Comment.Author == store.CommentAuthorAgent {
				if room.timer != nil {
					room.timer.Stop()
					room.timer = nil
				}
				room.replyingUntil = time.Time{}
				room.replyingCommentID = 0
			}
		}

		if ev.Event == "tutorial.cancelled" || ev.Event == "tutorial.deleted" {
			if room.timer != nil {
				room.timer.Stop()
				room.timer = nil
			}
			room.replyingUntil = time.Time{}
			room.replyingCommentID = 0
		}

		nextStatus := room.presenceStatus(len(h.globalWorkers), now)
		nextReplying := room.activeReplyingCommentID(now)
		if nextStatus != prevStatus || nextReplying != prevReplying {
			p := h.buildPresenceLocked(ev.TutorialID, room, now)
			extraPresence = &p
		}

		roomSubs = slices.Collect(maps.Keys(room.subs))
		if ev.Event == "tutorial.deleted" {
			delete(h.rooms, ev.TutorialID)
		}
	}
	h.mu.Unlock()

	if len(workers) > 0 {
		fanOutTutorialEvent(workers, ev)
	}
	if len(roomSubs) > 0 {
		fanOutTutorialEvent(roomSubs, ev)
		if extraPresence != nil {
			fanOutTutorialEvent(roomSubs, extraPresence)
		}
	}
}

func (s *Server) handleWatchGlobalTutorialEvents(w http.ResponseWriter, r *http.Request) {
	afterComment, ok := parseNonNegativeInt64Query(w, r, "after_comment")
	if !ok {
		return
	}
	staleSec := defaultClaimStaleSeconds
	if raw := strings.TrimSpace(r.URL.Query().Get("stale_after_seconds")); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil || parsed < 1 || parsed > maxClaimStaleSeconds {
			writeError(w, badRequestError{msg: fmt.Sprintf("stale_after_seconds must be between 1 and %d", maxClaimStaleSeconds)})
			return
		}
		staleSec = parsed
	}
	staleAfter := time.Duration(staleSec) * time.Second
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}

	sub := s.tutorialHub.subscribeGlobalWorker()
	if sub == nil {
		return
	}
	defer s.tutorialHub.unsubscribeGlobalWorker(sub)

	pending, err := s.store.ListPendingTutorials(r.Context(), staleAfter)
	if err != nil {
		writeError(w, err)
		return
	}
	missedComments, err := s.store.ListOpenHumanTutorialCommentsAfter(r.Context(), afterComment)
	if err != nil {
		writeError(w, err)
		return
	}

	rc := beginReviewSSE(w)
	if err := writeAndFlushSSE(rc, func() error {
		_, err := fmt.Fprint(w, ": connected\n\n")
		return err
	}); err != nil {
		return
	}

	if err := writePendingTutorialsSSE(w, rc, pending); err != nil {
		return
	}

	replayMaxID := afterComment
	lastCursor := afterComment
	for i := range missedComments {
		c := &missedComments[i]
		evType := "tutorial.comment.created"
		if c.ParentID != nil {
			evType = "comment.replied"
		}
		if err := writeTutorialSSEEvent(w, rc, &TutorialEvent{
			Event:        evType,
			TutorialID:   c.TutorialID,
			StepIndex:    new(c.StepIndex),
			Comment:      c,
			AfterComment: c.ID,
		}); err != nil {
			return
		}
		if c.ID > replayMaxID {
			replayMaxID = c.ID
		}
		lastCursor = replayMaxID
	}

	keepalive := time.NewTicker(s.tutorialHub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.tutorialHub.done:
			return
		case ev := <-sub.ch:
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				if ev.Comment.ID > lastCursor {
					lastCursor = ev.Comment.ID
				}
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if err := writeTutorialSSEEvent(w, rc, &ev); err != nil {
				return
			}
		case <-keepalive.C:
			if err := writeAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			}); err != nil {
				return
			}
			// Re-check for stale generating leases so already-connected workers reclaim expired jobs without reconnecting.
			stalePending, err := s.store.ListPendingTutorials(r.Context(), staleAfter)
			if err != nil {
				continue
			}
			if err := writePendingTutorialsSSE(w, rc, stalePending); err != nil {
				return
			}
		}
	}
}

func writePendingTutorialsSSE(w http.ResponseWriter, rc *http.ResponseController, pending []store.Tutorial) error {
	for i := range pending {
		t := &pending[i]
		if err := writeTutorialSSEEvent(w, rc, &TutorialEvent{
			Event:         "tutorial.requested",
			TutorialID:    t.ID,
			ReviewID:      t.ReviewID,
			Project:       t.Project,
			Status:        t.Status,
			StatusMessage: t.StatusMessage,
		}); err != nil {
			return err
		}
	}
	return nil
}

func (s *Server) handleWatchSingleTutorialEvents(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	if tutorialID == "" {
		writeError(w, badRequestError{msg: "tutorial_id is required"})
		return
	}
	afterComment, ok := parseNonNegativeInt64Query(w, r, "after_comment")
	if !ok {
		return
	}
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}

	// Subscribe before reading Postgres so concurrent browser comments cannot slip between query and stream attach.
	sub, _ := s.tutorialHub.subscribeTutorial(tutorialID, true)
	if sub == nil {
		return
	}
	defer s.tutorialHub.unsubscribeTutorial(sub)

	detail, err := s.store.GetTutorial(r.Context(), tutorialID)
	if err != nil {
		writeError(w, err)
		return
	}
	missed, err := s.store.ListHumanTutorialCommentsAfter(r.Context(), tutorialID, afterComment)
	if err != nil {
		writeError(w, err)
		return
	}

	w.Header().Set("X-Tutorial-Status", detail.Tutorial.Status)
	rc := beginReviewSSE(w)
	if err := writeAndFlushSSE(rc, func() error {
		_, err := fmt.Fprint(w, ": connected\n\n")
		return err
	}); err != nil {
		return
	}

	replayMaxID := afterComment
	lastCursor := afterComment
	for i := range missed {
		c := &missed[i]
		evType := "tutorial.comment.created"
		if c.ParentID != nil {
			evType = "comment.replied"
		}
		if err := writeTutorialSSEEvent(w, rc, &TutorialEvent{
			Event:        evType,
			TutorialID:   tutorialID,
			StepIndex:    new(c.StepIndex),
			Comment:      c,
			AfterComment: c.ID,
		}); err != nil {
			return
		}
		if c.ID > replayMaxID {
			replayMaxID = c.ID
		}
		lastCursor = replayMaxID
	}

	keepalive := time.NewTicker(s.tutorialHub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.tutorialHub.done:
			return
		case ev := <-sub.ch:
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				if ev.Comment.ID > lastCursor {
					lastCursor = ev.Comment.ID
				}
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if err := writeTutorialSSEEvent(w, rc, &ev); err != nil {
				return
			}
			if ev.Event == "tutorial.deleted" {
				return
			}
		case <-keepalive.C:
			if err := writeAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			}); err != nil {
				return
			}
		}
	}
}

func (s *Server) handleBrowserTutorialEvents(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	if tutorialID == "" {
		writeError(w, badRequestError{msg: "tutorial_id is required"})
		return
	}
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}
	exists, err := s.store.TutorialExists(r.Context(), tutorialID)
	if err != nil {
		writeError(w, err)
		return
	}
	if !exists {
		writeError(w, store.ErrNotFound)
		return
	}

	sub, initialPresence := s.tutorialHub.subscribeTutorial(tutorialID, false)
	if sub == nil {
		return
	}
	defer s.tutorialHub.unsubscribeTutorial(sub)

	rc := beginReviewSSE(w)
	if err := writeTutorialSSEEvent(w, rc, &initialPresence); err != nil {
		return
	}

	keepalive := time.NewTicker(s.tutorialHub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.tutorialHub.done:
			return
		case ev := <-sub.ch:
			if err := writeTutorialSSEEvent(w, rc, &ev); err != nil {
				return
			}
			if ev.Event == "tutorial.deleted" {
				return
			}
		case <-keepalive.C:
			if err := writeAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			}); err != nil {
				return
			}
		}
	}
}

func parseNonNegativeInt64Query(w http.ResponseWriter, r *http.Request, key string) (int64, bool) {
	raw := strings.TrimSpace(r.URL.Query().Get(key))
	if raw == "" {
		return 0, true
	}
	parsed, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || parsed < 0 {
		writeError(w, badRequestError{msg: key + " must be a non-negative integer"})
		return 0, false
	}
	return parsed, true
}

func writeTutorialSSEEvent(w http.ResponseWriter, rc *http.ResponseController, ev *TutorialEvent) error {
	payload, err := json.Marshal(ev)
	if err != nil {
		return err
	}
	return writeAndFlushSSE(rc, func() error {
		_, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", ev.Event, payload) //nolint:gosec // JSON-marshaled SSE payload served as text/event-stream with nosniff.
		return err
	})
}
