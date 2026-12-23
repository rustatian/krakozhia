package reviewsvc

import (
	"cmp"
	"context"
	"maps"
	"slices"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// WatchOptions configures transport-neutral review event streaming.
type WatchOptions struct {
	ReviewID               string
	IsAgent                bool
	IgnoreApproved         bool
	IgnoreApprovedRevision int
}

// WatchInitialState describes the initial review and presence state emitted when a watch stream starts.
type WatchInitialState struct {
	ReviewID        string
	ReviewStatus    string
	CurrentRevision int
	AgentStatus     string
	Watchers        int
}

// Watch streams review lifecycle, audit, and presence events for an agent or passive viewer.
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
	if opts.IgnoreApprovedRevision < 0 {
		return httpx.BadRequestError{Msg: "ignore_approved_revision must be non-negative"}
	}
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	if !opts.IsAgent {
		return s.watchViewerStream(ctx, reviewID, emitInitial, emitEvent)
	}
	return s.watchAgentStream(ctx, WatchOptions{
		ReviewID:               reviewID,
		IsAgent:                true,
		IgnoreApproved:         opts.IgnoreApproved,
		IgnoreApprovedRevision: opts.IgnoreApprovedRevision,
	}, emitInitial, emitEvent)
}

func (s *Service) watchAgentStream(
	ctx context.Context,
	opts WatchOptions,
	emitInitial func(WatchInitialState) error,
	emitEvent func(api.ReviewEvent) error,
) error {
	// Subscribe before reading Postgres so concurrent updates cannot slip between query and stream attach.
	sub, initialPresence := s.hub.subscribe(opts.ReviewID, true)
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribe(sub)

	watchState, err := s.store.GetReviewWatchState(ctx, opts.ReviewID)
	if err != nil {
		return err
	}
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
	if reviewStatus != store.ReviewStatusArchived && (reviewStatus != store.ReviewStatusApproved || ignoreApproved) {
		pendingAudit, err = s.store.GetPendingReviewAuditWakeup(ctx, opts.ReviewID)
		if err != nil {
			return err
		}
	}

	if emitInitial != nil {
		if err := emitInitial(WatchInitialState{
			ReviewID:        opts.ReviewID,
			ReviewStatus:    reviewStatus,
			CurrentRevision: currentRevision,
			AgentStatus:     initialPresence.AgentStatus,
			Watchers:        initialPresence.Watchers,
		}); err != nil {
			return err
		}
	}

	if reviewStatus == store.ReviewStatusArchived || (reviewStatus == store.ReviewStatusApproved && !ignoreApproved) {
		if emitEvent != nil {
			return emitEvent(api.ReviewEvent{
				Event:    "review.status",
				ReviewID: opts.ReviewID,
				Revision: currentRevision,
				Status:   reviewStatus,
			})
		}
		return nil
	}
	if pendingAudit != nil && emitEvent != nil {
		if err := emitEvent(api.ReviewEvent{
			Event:       pendingAudit.Event,
			ReviewID:    opts.ReviewID,
			Revision:    pendingAudit.Revision,
			AuditID:     pendingAudit.AuditID,
			AuditStatus: pendingAudit.AuditStatus,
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
			if emitEvent != nil {
				if err := emitEvent(ev); err != nil {
					return err
				}
			}
			if ev.Event == "review.deleted" {
				return nil
			}
		}
	}
}

func (s *Service) watchViewerStream(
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

	state, err := s.store.GetReviewWatchState(ctx, reviewID)
	if err != nil {
		return err
	}

	if emitInitial != nil {
		if err := emitInitial(WatchInitialState{
			ReviewID:        reviewID,
			ReviewStatus:    state.Status,
			CurrentRevision: state.CurrentRevision,
			AgentStatus:     initialPresence.AgentStatus,
			Watchers:        initialPresence.Watchers,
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
			if emitEvent != nil {
				if err := emitEvent(ev); err != nil {
					return err
				}
			}
			if ev.Event == "review.deleted" {
				return nil
			}
		}
	}
}

const agentActivityGrace = 15 * time.Second

type reviewSubscriber struct {
	reviewID string
	isAgent  bool
	ch       chan api.ReviewEvent
}

type reviewRoom struct {
	subs          map[*reviewSubscriber]struct{}
	agentWatchers int
	replyingUntil time.Time
	timer         *time.Timer
	timerGen      uint64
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

type reviewEventHub struct {
	mu           sync.Mutex
	rooms        map[string]*reviewRoom
	bus          *eventbus.Bus
	activityTTL  time.Duration
	nextTimerGen uint64
	done         chan struct{}
	closeOnce    sync.Once
	closed       bool
}

func newReviewEventHub() *reviewEventHub {
	return &reviewEventHub{
		rooms:       map[string]*reviewRoom{},
		activityTTL: agentActivityGrace,
		done:        make(chan struct{}),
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

func (h *reviewEventHub) publishPresenceHealthIfChanged(wasOnline, isOnline bool, reviewID string) {
	if h != nil && h.bus != nil && wasOnline != isOnline {
		h.bus.Publish(eventbus.Event{
			Topic:    eventbus.TopicHealth,
			Action:   "review_agent.presence",
			TargetID: reviewID,
		})
	}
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
	wasOnline := room.agentWatchers > 0 || !room.replyingUntil.IsZero()
	room.replyingUntil = time.Time{}
	room.timer = nil
	if len(room.subs) == 0 && room.agentWatchers == 0 {
		delete(h.rooms, reviewID)
		h.mu.Unlock()
		h.publishPresenceHealthIfChanged(wasOnline, false, reviewID)
		return
	}
	nextStatus := room.presenceStatus(now)
	presence := api.ReviewEvent{
		Event:       "presence",
		ReviewID:    reviewID,
		AgentStatus: nextStatus,
		Watchers:    room.agentWatchers,
	}
	subs := slices.Collect(maps.Keys(room.subs))
	h.mu.Unlock()
	fanOutReviewEvent(subs, &presence)
	h.publishPresenceHealthIfChanged(wasOnline, nextStatus != api.AgentStatusOffline, reviewID)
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

func (h *reviewEventHub) hasSubscribers(reviewID string) bool {
	if h == nil || reviewID == "" {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return false
	}
	room := h.rooms[reviewID]
	return room != nil && len(room.subs) > 0
}

func (h *reviewEventHub) activeAgentCount() int {
	if h == nil {
		return 0
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return 0
	}
	now := time.Now()
	count := 0
	for _, room := range h.rooms {
		if room.presenceStatus(now) != api.AgentStatusOffline {
			count++
		}
	}
	return count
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
		Event:       "presence",
		ReviewID:    reviewID,
		AgentStatus: room.presenceStatus(now),
		Watchers:    room.agentWatchers,
	}
	h.mu.Unlock()

	if presence.AgentStatus != prevStatus && len(existing) > 0 {
		fanOutReviewEvent(existing, &presence)
	}
	h.publishPresenceHealthIfChanged(prevStatus != api.AgentStatusOffline, presence.AgentStatus != api.AgentStatusOffline, reviewID)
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
		wasOnline := prevStatus != api.AgentStatusOffline || !room.replyingUntil.IsZero()
		if room.timer != nil {
			room.timer.Stop()
			room.timer = nil
		}
		delete(h.rooms, sub.reviewID)
		h.mu.Unlock()
		h.publishPresenceHealthIfChanged(wasOnline, false, sub.reviewID)
		return
	}
	if nextStatus != prevStatus {
		subs = slices.Collect(maps.Keys(room.subs))
		presence = api.ReviewEvent{
			Event:       "presence",
			ReviewID:    sub.reviewID,
			AgentStatus: nextStatus,
			Watchers:    room.agentWatchers,
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutReviewEvent(subs, &presence)
	}
	h.publishPresenceHealthIfChanged(prevStatus != api.AgentStatusOffline, nextStatus != api.AgentStatusOffline, sub.reviewID)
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
			Event:       "presence",
			ReviewID:    reviewID,
			AgentStatus: nextStatus,
			Watchers:    room.agentWatchers,
		}
	}
	h.mu.Unlock()

	if len(subs) > 0 {
		fanOutReviewEvent(subs, &presence)
	}
	h.publishPresenceHealthIfChanged(prevStatus != api.AgentStatusOffline, nextStatus != api.AgentStatusOffline, reviewID)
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
	subs := slices.Collect(maps.Keys(room.subs))
	var wasOnline bool
	if ev.Event == "review.deleted" {
		wasOnline = room.presenceStatus(now) != api.AgentStatusOffline || !room.replyingUntil.IsZero()
		if room.timer != nil {
			room.timer.Stop()
			room.timer = nil
		}
		room.replyingUntil = time.Time{}
		delete(h.rooms, ev.ReviewID)
	}
	h.mu.Unlock()

	fanOutReviewEvent(subs, ev)
	if ev.Event == "review.deleted" {
		h.publishPresenceHealthIfChanged(wasOnline, false, ev.ReviewID)
	}
}
