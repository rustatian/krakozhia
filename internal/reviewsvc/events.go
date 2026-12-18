package reviewsvc

import (
	"cmp"
	"context"
	"fmt"
	"maps"
	"net/http"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// WatchOptions configures transport-neutral review event streaming.
type WatchOptions struct {
	ReviewID               string
	IsAgent                bool
	AfterComment           int64
	IgnoreApproved         bool
	IgnoreApprovedRevision int
}

// WatchInitialState describes the initial review and presence state emitted when a watch stream starts.
type WatchInitialState struct {
	ReviewID          string
	ReviewStatus      string
	CurrentRevision   int
	AgentStatus       string
	Watchers          int
	ReplyingCommentID int64
}

// Watch streams review lifecycle, presence, and comment events for an agent or passive viewer.
func (s *Service) Watch(
	ctx context.Context,
	opts WatchOptions,
	emitInitial func(WatchInitialState) error,
	emitEvent func(api.ReviewEvent) error,
) error {
	reviewID := strings.TrimSpace(opts.ReviewID)
	if reviewID == "" {
		return httpx.BadRequestError{Msg: "review_id is required"}
	}
	if opts.AfterComment < 0 {
		return httpx.BadRequestError{Msg: "after_comment must be non-negative"}
	}
	if opts.IgnoreApprovedRevision < 0 {
		return httpx.BadRequestError{Msg: "ignore_approved_revision must be non-negative"}
	}
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	if !opts.IsAgent {
		return s.watchViewer(ctx, reviewID, emitInitial, emitEvent)
	}
	return s.watchAgent(ctx, WatchOptions{
		ReviewID:               reviewID,
		IsAgent:                true,
		AfterComment:           opts.AfterComment,
		IgnoreApproved:         opts.IgnoreApproved,
		IgnoreApprovedRevision: opts.IgnoreApprovedRevision,
	}, emitInitial, emitEvent)
}

func (s *Service) watchAgent(
	ctx context.Context,
	opts WatchOptions,
	emitInitial func(WatchInitialState) error,
	emitEvent func(api.ReviewEvent) error,
) error {
	// Subscribe before reading Postgres so concurrent comments cannot slip between query and stream attach.
	sub, initialPresence := s.hub.subscribe(opts.ReviewID, true)
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribe(sub)

	watchState, err := s.store.ListHumanReviewCommentsAfter(ctx, opts.ReviewID, opts.AfterComment)
	if err != nil {
		return err
	}
	missed := watchState.Comments
	reviewStatus := watchState.Status
	currentRevision := watchState.CurrentRevision

	ignoreApproved := opts.IgnoreApproved
	var suppressedRev int
	if !ignoreApproved || reviewStatus != store.ReviewStatusApproved || (opts.IgnoreApprovedRevision > 0 && currentRevision > opts.IgnoreApprovedRevision) {
		ignoreApproved = false
	} else {
		suppressedRev = cmp.Or(opts.IgnoreApprovedRevision, currentRevision)
	}

	var pendingAudit *store.ReviewAuditWakeup
	if len(missed) == 0 && reviewStatus != store.ReviewStatusArchived && (reviewStatus != store.ReviewStatusApproved || ignoreApproved) {
		pendingAudit, err = s.store.GetPendingReviewAuditWakeup(ctx, opts.ReviewID)
		if err != nil {
			return err
		}
	}

	if emitInitial != nil {
		if err := emitInitial(WatchInitialState{
			ReviewID:          opts.ReviewID,
			ReviewStatus:      reviewStatus,
			CurrentRevision:   currentRevision,
			AgentStatus:       initialPresence.AgentStatus,
			Watchers:          initialPresence.Watchers,
			ReplyingCommentID: initialPresence.ReplyingCommentID,
		}); err != nil {
			return err
		}
	}

	replayMaxID := opts.AfterComment
	lastCursor := opts.AfterComment
	if len(missed) > 0 {
		for i := range missed {
			c := missed[i]
			evType := "comment.created"
			if c.ParentID != nil {
				evType = "comment.replied"
			}
			if err := emitEvent(api.ReviewEvent{
				Event:        evType,
				ReviewID:     opts.ReviewID,
				Revision:     c.Revision,
				Comment:      &c,
				AfterComment: c.ID,
			}); err != nil {
				return err
			}
			replayMaxID = max(replayMaxID, c.ID)
		}
		lastCursor = replayMaxID
	} else {
		if reviewStatus == store.ReviewStatusArchived || (reviewStatus == store.ReviewStatusApproved && !ignoreApproved) {
			return emitEvent(api.ReviewEvent{
				Event:        "review.status",
				ReviewID:     opts.ReviewID,
				Revision:     currentRevision,
				Status:       reviewStatus,
				AfterComment: opts.AfterComment,
			})
		}
		if pendingAudit != nil {
			if err := emitEvent(api.ReviewEvent{
				Event:        pendingAudit.Event,
				ReviewID:     opts.ReviewID,
				Revision:     pendingAudit.Revision,
				AuditID:      pendingAudit.AuditID,
				AuditStatus:  pendingAudit.AuditStatus,
				AfterComment: opts.AfterComment,
			}); err != nil {
				return err
			}
		}
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.hub.done:
			return nil
		case ev := <-sub.ch:
			if ev.Event == "revision.created" ||
				ev.Event == "revision.ready" ||
				(ev.Event == "review.status" && ev.Status != store.ReviewStatusApproved) ||
				(ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && suppressedRev > 0 && ev.Revision > suppressedRev) {
				ignoreApproved = false
				suppressedRev = 0
			}
			if ignoreApproved && ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved {
				continue
			}
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				lastCursor = max(lastCursor, ev.Comment.ID)
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if err := emitEvent(ev); err != nil {
				return err
			}
			if ev.Event == "review.deleted" {
				return nil
			}
		}
	}
}

func (s *Service) watchViewer(
	ctx context.Context,
	reviewID string,
	emitInitial func(WatchInitialState) error,
	emitEvent func(api.ReviewEvent) error,
) error {
	// Subscribe before reading Postgres so concurrent updates cannot slip between state read and stream attach.
	sub, initialPresence := s.hub.subscribe(reviewID, false)
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribe(sub)

	state, err := s.store.ListHumanReviewCommentsAfter(ctx, reviewID, 0)
	if err != nil {
		return err
	}

	if emitInitial != nil {
		if err := emitInitial(WatchInitialState{
			ReviewID:          reviewID,
			ReviewStatus:      state.Status,
			CurrentRevision:   state.CurrentRevision,
			AgentStatus:       initialPresence.AgentStatus,
			Watchers:          initialPresence.Watchers,
			ReplyingCommentID: initialPresence.ReplyingCommentID,
		}); err != nil {
			return err
		}
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.hub.done:
			return nil
		case ev := <-sub.ch:
			if err := emitEvent(ev); err != nil {
				return err
			}
			if ev.Event == "review.deleted" {
				return nil
			}
		}
	}
}

const (
	humanCommentReplyGrace = 90 * time.Second
	agentActivityGrace     = 15 * time.Second
)

type reviewSubscriber struct {
	reviewID string
	isAgent  bool
	ch       chan api.ReviewEvent
}

type reviewRoom struct {
	subs              map[*reviewSubscriber]struct{}
	agentWatchers     int
	replyingUntil     time.Time
	replyingCommentID int64
	timer             *time.Timer
	timerGen          uint64
}

func (r *reviewRoom) presenceStatus(now time.Time) string {
	if r.agentWatchers > 0 {
		return api.AgentStatusListening
	}
	if !r.replyingUntil.IsZero() && now.Before(r.replyingUntil) {
		return api.AgentStatusReplying
	}
	return api.AgentStatusOffline
}

func (r *reviewRoom) activeReplyingCommentID(now time.Time) int64 {
	if r.presenceStatus(now) != api.AgentStatusReplying {
		return 0
	}
	return r.replyingCommentID
}

type reviewEventHub struct {
	mu           sync.Mutex
	rooms        map[string]*reviewRoom
	humanGrace   time.Duration
	activityTTL  time.Duration
	keepaliveDur time.Duration
	nextTimerGen uint64
	done         chan struct{}
	closeOnce    sync.Once
	closed       bool
}

func newReviewEventHub() *reviewEventHub {
	return &reviewEventHub{
		rooms:        map[string]*reviewRoom{},
		humanGrace:   humanCommentReplyGrace,
		activityTTL:  agentActivityGrace,
		keepaliveDur: httpx.SSEKeepaliveInterval,
		done:         make(chan struct{}),
	}
}

func (h *reviewEventHub) close() {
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
		clear(h.rooms)
		h.mu.Unlock()
		close(h.done)
	})
}

func (h *reviewEventHub) getOrCreateRoomLocked(reviewID string) *reviewRoom {
	room := h.rooms[reviewID]
	if room == nil {
		room = &reviewRoom{subs: map[*reviewSubscriber]struct{}{}}
		h.rooms[reviewID] = room
	}
	return room
}

func (h *reviewEventHub) setGraceLocked(reviewID string, room *reviewRoom, now time.Time, dur time.Duration) {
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
		h.onGraceExpired(reviewID, gen)
	})
}

func (h *reviewEventHub) onGraceExpired(reviewID string, gen uint64) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[reviewID]
	if room == nil || room.timerGen != gen {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	room.replyingUntil = time.Time{}
	room.replyingCommentID = 0
	room.timer = nil
	if len(room.subs) == 0 && room.agentWatchers == 0 {
		delete(h.rooms, reviewID)
		h.mu.Unlock()
		return
	}
	presence := api.ReviewEvent{
		Event:             "presence",
		ReviewID:          reviewID,
		AgentStatus:       room.presenceStatus(now),
		Watchers:          room.agentWatchers,
		ReplyingCommentID: room.activeReplyingCommentID(now),
	}
	subs := slices.Collect(maps.Keys(room.subs))
	h.mu.Unlock()
	fanOutReviewEvent(subs, &presence)
}

func fanOutReviewEvent(subs []*reviewSubscriber, ev *api.ReviewEvent) {
	for _, sub := range subs {
		select {
		case sub.ch <- *ev:
		default:
		}
	}
}

func (h *reviewEventHub) isAgentOnline(reviewID string) bool {
	if h == nil {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return false
	}
	room := h.rooms[reviewID]
	if room == nil {
		return false
	}
	st := room.presenceStatus(time.Now())
	return st == api.AgentStatusListening || st == api.AgentStatusReplying
}

func (h *reviewEventHub) subscribe(reviewID string, isAgent bool) (*reviewSubscriber, api.ReviewEvent) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil, api.ReviewEvent{Event: "presence", ReviewID: reviewID, AgentStatus: api.AgentStatusOffline}
	}
	now := time.Now()
	room := h.getOrCreateRoomLocked(reviewID)
	prevStatus := room.presenceStatus(now)

	sub := &reviewSubscriber{
		reviewID: reviewID,
		isAgent:  isAgent,
		ch:       make(chan api.ReviewEvent, 32),
	}
	existing := slices.Collect(maps.Keys(room.subs))
	if isAgent {
		room.agentWatchers++
	}
	room.subs[sub] = struct{}{}

	presence := api.ReviewEvent{
		Event:             "presence",
		ReviewID:          reviewID,
		AgentStatus:       room.presenceStatus(now),
		Watchers:          room.agentWatchers,
		ReplyingCommentID: room.activeReplyingCommentID(now),
	}
	h.mu.Unlock()

	if presence.AgentStatus != prevStatus && len(existing) > 0 {
		fanOutReviewEvent(existing, &presence)
	}
	return sub, presence
}

func (h *reviewEventHub) unsubscribe(sub *reviewSubscriber) {
	if h == nil || sub == nil {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[sub.reviewID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	prevStatus := room.presenceStatus(now)
	delete(room.subs, sub)
	if sub.isAgent && room.agentWatchers > 0 {
		room.agentWatchers--
	}

	nextStatus := room.presenceStatus(now)
	var subs []*reviewSubscriber
	var presence api.ReviewEvent
	if len(room.subs) == 0 && room.agentWatchers == 0 && (room.replyingUntil.IsZero() || !now.Before(room.replyingUntil)) {
		if room.timer != nil {
			room.timer.Stop()
			room.timer = nil
		}
		delete(h.rooms, sub.reviewID)
		h.mu.Unlock()
		return
	}
	if nextStatus != prevStatus {
		subs = slices.Collect(maps.Keys(room.subs))
		presence = api.ReviewEvent{
			Event:             "presence",
			ReviewID:          sub.reviewID,
			AgentStatus:       nextStatus,
			Watchers:          room.agentWatchers,
			ReplyingCommentID: room.activeReplyingCommentID(now),
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutReviewEvent(subs, &presence)
	}
}

func (h *reviewEventHub) noteAgentActivity(reviewID string) {
	if h == nil || reviewID == "" {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	room := h.rooms[reviewID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	prevStatus := room.presenceStatus(now)
	if room.agentWatchers == 0 {
		h.setGraceLocked(reviewID, room, now, h.activityTTL)
	}
	nextStatus := room.presenceStatus(now)
	var subs []*reviewSubscriber
	var presence api.ReviewEvent
	if nextStatus != prevStatus {
		subs = slices.Collect(maps.Keys(room.subs))
		presence = api.ReviewEvent{
			Event:             "presence",
			ReviewID:          reviewID,
			AgentStatus:       nextStatus,
			Watchers:          room.agentWatchers,
			ReplyingCommentID: room.activeReplyingCommentID(now),
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutReviewEvent(subs, &presence)
	}
}

func (h *reviewEventHub) publish(ev *api.ReviewEvent) {
	if h == nil || ev == nil || ev.ReviewID == "" {
		return
	}
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return
	}
	room := h.rooms[ev.ReviewID]
	if room == nil {
		h.mu.Unlock()
		return
	}
	now := time.Now()
	prevReplying := room.activeReplyingCommentID(now)
	switch ev.Event {
	case "comment.created", "comment.replied":
		if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
			rootID := ev.Comment.ID
			if ev.Comment.ParentID != nil {
				rootID = *ev.Comment.ParentID
			}
			if room.agentWatchers > 0 || room.presenceStatus(now) == api.AgentStatusReplying {
				h.setGraceLocked(ev.ReviewID, room, now, h.humanGrace)
				room.replyingCommentID = rootID
			}
		} else if ev.Event == "comment.replied" && ev.Comment != nil && ev.Comment.Author == store.CommentAuthorAgent {
			if ev.Comment.ParentID != nil && *ev.Comment.ParentID == room.replyingCommentID {
				room.replyingCommentID = 0
			}
		}
	}
	var extraPresence *api.ReviewEvent
	nextReplying := room.activeReplyingCommentID(now)
	if room.presenceStatus(now) == api.AgentStatusReplying && nextReplying != prevReplying {
		extraPresence = &api.ReviewEvent{
			Event:             "presence",
			ReviewID:          ev.ReviewID,
			AgentStatus:       api.AgentStatusReplying,
			Watchers:          room.agentWatchers,
			ReplyingCommentID: nextReplying,
		}
	}
	subs := slices.Collect(maps.Keys(room.subs))
	if ev.Event == "review.deleted" {
		if room.timer != nil {
			room.timer.Stop()
			room.timer = nil
		}
		room.replyingUntil = time.Time{}
		room.replyingCommentID = 0
		delete(h.rooms, ev.ReviewID)
	}
	h.mu.Unlock()

	fanOutReviewEvent(subs, ev)
	if extraPresence != nil {
		fanOutReviewEvent(subs, extraPresence)
	}
}

func (s *Service) handleWatchReviewEvents(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "review_id is required"})
		return
	}
	afterComment, err := httpx.ParseNonNegativeInt64Query(r, "after_comment")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	var ignoreApproved bool
	if raw := strings.TrimSpace(r.URL.Query().Get("ignore_approved")); raw != "" {
		parsed, err := strconv.ParseBool(raw)
		if err != nil {
			httpx.WriteError(w, httpx.BadRequestError{Msg: "ignore_approved must be a boolean"})
			return
		}
		ignoreApproved = parsed
	}
	ignoreApprovedRev, err := httpx.ParseNonNegativeIntQuery(r, "ignore_approved_revision")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	if s.store == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "store unavailable"})
		return
	}

	// Subscribe before reading Postgres so concurrent browser comments cannot slip between query and stream attach.
	sub, _ := s.hub.subscribe(reviewID, true)
	if sub == nil {
		return
	}
	defer s.hub.unsubscribe(sub)

	watchState, err := s.store.ListHumanReviewCommentsAfter(r.Context(), reviewID, afterComment)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	missed := watchState.Comments
	reviewStatus := watchState.Status
	currentRevision := watchState.CurrentRevision

	var suppressedRev int
	if !ignoreApproved || reviewStatus != store.ReviewStatusApproved || (ignoreApprovedRev > 0 && currentRevision > ignoreApprovedRev) {
		ignoreApproved = false
	} else {
		suppressedRev = cmp.Or(ignoreApprovedRev, currentRevision)
	}

	var pendingAudit *store.ReviewAuditWakeup
	if len(missed) == 0 && reviewStatus != store.ReviewStatusArchived && (reviewStatus != store.ReviewStatusApproved || ignoreApproved) {
		pendingAudit, err = s.store.GetPendingReviewAuditWakeup(r.Context(), reviewID)
		if err != nil {
			httpx.WriteError(w, err)
			return
		}
	}

	w.Header().Set("X-Review-Status", reviewStatus)
	w.Header().Set("X-Review-Revision", strconv.Itoa(currentRevision))
	rc := httpx.BeginSSE(w)
	if err := httpx.WriteAndFlushSSE(rc, func() error {
		_, err := fmt.Fprint(w, ": connected\n\n")
		return err
	}); err != nil {
		return
	}

	replayMaxID := afterComment
	lastCursor := afterComment
	if len(missed) > 0 {
		for i := range missed {
			c := missed[i]
			evType := "comment.created"
			if c.ParentID != nil {
				evType = "comment.replied"
			}
			if err := httpx.WriteSSEEvent(w, rc, evType, &api.ReviewEvent{
				Event:        evType,
				ReviewID:     reviewID,
				Revision:     c.Revision,
				Comment:      &c,
				AfterComment: c.ID,
			}); err != nil {
				return
			}
			replayMaxID = max(replayMaxID, c.ID)
		}
		lastCursor = replayMaxID
	} else {
		if reviewStatus == store.ReviewStatusArchived || (reviewStatus == store.ReviewStatusApproved && !ignoreApproved) {
			_ = httpx.WriteSSEEvent(w, rc, "review.status", &api.ReviewEvent{
				Event:        "review.status",
				ReviewID:     reviewID,
				Revision:     currentRevision,
				Status:       reviewStatus,
				AfterComment: afterComment,
			})
			return
		}
		if pendingAudit != nil {
			if err := httpx.WriteSSEEvent(w, rc, pendingAudit.Event, &api.ReviewEvent{
				Event:        pendingAudit.Event,
				ReviewID:     reviewID,
				Revision:     pendingAudit.Revision,
				AuditID:      pendingAudit.AuditID,
				AuditStatus:  pendingAudit.AuditStatus,
				AfterComment: afterComment,
			}); err != nil {
				return
			}
		}
	}

	keepalive := time.NewTicker(s.hub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.hub.done:
			return
		case ev := <-sub.ch:
			if ev.Event == "revision.created" ||
				ev.Event == "revision.ready" ||
				(ev.Event == "review.status" && ev.Status != store.ReviewStatusApproved) ||
				(ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved && suppressedRev > 0 && ev.Revision > suppressedRev) {
				ignoreApproved = false
				suppressedRev = 0
			}
			if ignoreApproved && ev.Event == "review.status" && ev.Status == store.ReviewStatusApproved {
				continue
			}
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				lastCursor = max(lastCursor, ev.Comment.ID)
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if err := httpx.WriteSSEEvent(w, rc, ev.Event, &ev); err != nil {
				return
			}
			if ev.Event == "review.deleted" {
				return
			}
		case <-keepalive.C:
			if err := httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			}); err != nil {
				return
			}
		}
	}
}

func (s *Service) handleBrowserReviewEvents(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "review_id is required"})
		return
	}
	if s.store == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "store unavailable"})
		return
	}
	exists, err := s.store.ReviewExists(r.Context(), reviewID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	if !exists {
		httpx.WriteError(w, store.ErrNotFound)
		return
	}

	sub, initialPresence := s.hub.subscribe(reviewID, false)
	if sub == nil {
		return
	}
	defer s.hub.unsubscribe(sub)

	rc := httpx.BeginSSE(w)
	if err := httpx.WriteSSEEvent(w, rc, initialPresence.Event, &initialPresence); err != nil {
		return
	}

	keepalive := time.NewTicker(s.hub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.hub.done:
			return
		case ev := <-sub.ch:
			if err := httpx.WriteSSEEvent(w, rc, ev.Event, &ev); err != nil {
				return
			}
			if ev.Event == "review.deleted" {
				return
			}
		case <-keepalive.C:
			if err := httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			}); err != nil {
				return
			}
		}
	}
}
