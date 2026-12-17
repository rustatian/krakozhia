package server

import (
	"cmp"
	json "encoding/json/v2"
	"errors"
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

// Live agent presence states exposed over SSE.
const (
	AgentStatusListening = "listening"
	AgentStatusReplying  = "replying"
	AgentStatusOffline   = "offline"

	humanCommentReplyGrace = 90 * time.Second
	agentActivityGrace     = 15 * time.Second
	sseKeepaliveInterval   = 25 * time.Second
	sseWriteTimeout        = 15 * time.Second
)

// ReviewEvent represents one live review lifecycle or comment event streamed over SSE.
type ReviewEvent struct {
	Event             string               `json:"event"`
	ReviewID          string               `json:"review_id"`
	Revision          int                  `json:"revision,omitzero"`
	Status            string               `json:"status,omitempty"`
	AuditID           string               `json:"audit_id,omitempty"`
	AuditStatus       string               `json:"audit_status,omitempty"`
	FindingID         int64                `json:"finding_id,omitzero"`
	Comment           *store.ReviewComment `json:"comment,omitempty"`
	FileID            int64                `json:"file_id,omitzero"`
	Viewed            *bool                `json:"viewed,omitempty"`
	AgentStatus       string               `json:"agent_status,omitempty"`
	Watchers          int                  `json:"watchers,omitzero"`
	ReplyingCommentID int64                `json:"replying_comment_id,omitzero"`
	AfterComment      int64                `json:"next_after_comment,omitzero"`
}

type reviewSubscriber struct {
	reviewID string
	isAgent  bool
	ch       chan ReviewEvent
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
		return AgentStatusListening
	}
	if !r.replyingUntil.IsZero() && now.Before(r.replyingUntil) {
		return AgentStatusReplying
	}
	return AgentStatusOffline
}

func (r *reviewRoom) activeReplyingCommentID(now time.Time) int64 {
	if r.presenceStatus(now) != AgentStatusReplying {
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
		keepaliveDur: sseKeepaliveInterval,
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
	presence := ReviewEvent{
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

func fanOutReviewEvent(subs []*reviewSubscriber, ev *ReviewEvent) {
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
	return st == AgentStatusListening || st == AgentStatusReplying
}

func (h *reviewEventHub) subscribe(reviewID string, isAgent bool) (*reviewSubscriber, ReviewEvent) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil, ReviewEvent{Event: "presence", ReviewID: reviewID, AgentStatus: AgentStatusOffline}
	}
	now := time.Now()
	room := h.getOrCreateRoomLocked(reviewID)
	prevStatus := room.presenceStatus(now)

	sub := &reviewSubscriber{
		reviewID: reviewID,
		isAgent:  isAgent,
		ch:       make(chan ReviewEvent, 32),
	}
	existing := slices.Collect(maps.Keys(room.subs))
	if isAgent {
		room.agentWatchers++
	}
	room.subs[sub] = struct{}{}

	presence := ReviewEvent{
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
	var presence ReviewEvent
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
		presence = ReviewEvent{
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
	var presence ReviewEvent
	if nextStatus != prevStatus {
		subs = slices.Collect(maps.Keys(room.subs))
		presence = ReviewEvent{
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

func (h *reviewEventHub) publish(ev *ReviewEvent) {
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
			if room.agentWatchers > 0 || room.presenceStatus(now) == AgentStatusReplying {
				h.setGraceLocked(ev.ReviewID, room, now, h.humanGrace)
				room.replyingCommentID = rootID
			}
		} else if ev.Event == "comment.replied" && ev.Comment != nil && ev.Comment.Author == store.CommentAuthorAgent {
			if ev.Comment.ParentID != nil && *ev.Comment.ParentID == room.replyingCommentID {
				room.replyingCommentID = 0
			}
		}
	}
	var extraPresence *ReviewEvent
	nextReplying := room.activeReplyingCommentID(now)
	if room.presenceStatus(now) == AgentStatusReplying && nextReplying != prevReplying {
		extraPresence = &ReviewEvent{
			Event:             "presence",
			ReviewID:          ev.ReviewID,
			AgentStatus:       AgentStatusReplying,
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

func (s *Server) handleWatchReviewEvents(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		writeError(w, badRequestError{msg: "review_id is required"})
		return
	}
	var afterComment int64
	if raw := strings.TrimSpace(r.URL.Query().Get("after_comment")); raw != "" {
		parsed, err := strconv.ParseInt(raw, 10, 64)
		if err != nil || parsed < 0 {
			writeError(w, badRequestError{msg: "after_comment must be a non-negative integer"})
			return
		}
		afterComment = parsed
	}
	var ignoreApproved bool
	if raw := strings.TrimSpace(r.URL.Query().Get("ignore_approved")); raw != "" {
		parsed, err := strconv.ParseBool(raw)
		if err != nil {
			writeError(w, badRequestError{msg: "ignore_approved must be a boolean"})
			return
		}
		ignoreApproved = parsed
	}
	var ignoreApprovedRev int
	if raw := strings.TrimSpace(r.URL.Query().Get("ignore_approved_revision")); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil || parsed < 0 {
			writeError(w, badRequestError{msg: "ignore_approved_revision must be a non-negative integer"})
			return
		}
		ignoreApprovedRev = parsed
	}
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}

	// Subscribe before reading Postgres so concurrent browser comments cannot slip between query and stream attach.
	sub, _ := s.reviewHub.subscribe(reviewID, true)
	if sub == nil {
		return
	}
	defer s.reviewHub.unsubscribe(sub)

	watchState, err := s.store.ListHumanReviewCommentsAfter(r.Context(), reviewID, afterComment)
	if err != nil {
		writeError(w, err)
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
			writeError(w, err)
			return
		}
	}

	w.Header().Set("X-Review-Status", reviewStatus)
	w.Header().Set("X-Review-Revision", strconv.Itoa(currentRevision))
	rc := beginReviewSSE(w)
	if err := writeAndFlushSSE(rc, func() error {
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
			if err := writeReviewSSEEvent(w, rc, &ReviewEvent{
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
			_ = writeReviewSSEEvent(w, rc, &ReviewEvent{
				Event:        "review.status",
				ReviewID:     reviewID,
				Revision:     currentRevision,
				Status:       reviewStatus,
				AfterComment: afterComment,
			})
			return
		}
		if pendingAudit != nil {
			if err := writeReviewSSEEvent(w, rc, &ReviewEvent{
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

	keepalive := time.NewTicker(s.reviewHub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.reviewHub.done:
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
			if err := writeReviewSSEEvent(w, rc, &ev); err != nil {
				return
			}
			if ev.Event == "review.deleted" {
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

func (s *Server) handleBrowserReviewEvents(w http.ResponseWriter, r *http.Request) {
	reviewID := strings.TrimSpace(r.PathValue("id"))
	if reviewID == "" {
		writeError(w, badRequestError{msg: "review_id is required"})
		return
	}
	if s.store == nil {
		writeError(w, serviceUnavailableError{msg: "store unavailable"})
		return
	}
	exists, err := s.store.ReviewExists(r.Context(), reviewID)
	if err != nil {
		writeError(w, err)
		return
	}
	if !exists {
		writeError(w, store.ErrNotFound)
		return
	}

	sub, initialPresence := s.reviewHub.subscribe(reviewID, false)
	if sub == nil {
		return
	}
	defer s.reviewHub.unsubscribe(sub)

	rc := beginReviewSSE(w)
	if err := writeReviewSSEEvent(w, rc, &initialPresence); err != nil {
		return
	}

	keepalive := time.NewTicker(s.reviewHub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case <-s.reviewHub.done:
			return
		case ev := <-sub.ch:
			if err := writeReviewSSEEvent(w, rc, &ev); err != nil {
				return
			}
			if ev.Event == "review.deleted" {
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

func beginReviewSSE(w http.ResponseWriter) *http.ResponseController {
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("X-Accel-Buffering", "no")
	return http.NewResponseController(w)
}

func writeAndFlushSSE(rc *http.ResponseController, writeFn func() error) error {
	_ = rc.SetWriteDeadline(time.Now().Add(sseWriteTimeout))
	defer func() { _ = rc.SetWriteDeadline(time.Time{}) }()

	if err := writeFn(); err != nil {
		return err
	}
	if err := rc.Flush(); err != nil && !errors.Is(err, http.ErrNotSupported) {
		return err
	}
	return nil
}

func writeReviewSSEEvent(w http.ResponseWriter, rc *http.ResponseController, ev *ReviewEvent) error {
	payload, err := json.Marshal(ev)
	if err != nil {
		return err
	}
	return writeAndFlushSSE(rc, func() error {
		_, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", ev.Event, payload) //nolint:gosec // JSON-marshaled SSE payload served as text/event-stream with nosniff.
		return err
	})
}
