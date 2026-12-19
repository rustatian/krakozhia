package tutorialsvc

import (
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
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// WatchTutorialOptions configures transport-neutral single-tutorial event streaming.
type WatchTutorialOptions struct {
	TutorialID   string
	IsWatcher    bool
	AfterComment int64
}

// WatchTutorialInitialState reports the initial tutorial status and worker presence on stream subscribe.
type WatchTutorialInitialState struct {
	TutorialID        string
	Status            string
	WorkerStatus      string
	Workers           int
	ReplyingCommentID int64
}

// WatchGlobalOptions configures transport-neutral global tutorial worker streaming.
type WatchGlobalOptions struct {
	AfterComment      int64
	StaleAfterSeconds int
}

type tutorialWatchHooks struct {
	onInitial   func(WatchTutorialInitialState) error
	onEvent     func(api.TutorialEvent) error
	onKeepalive func() error
}

type tutorialGlobalWatchHooks struct {
	onConnected func() error
	onEvent     func(api.TutorialEvent) error
	onKeepalive func() error
}

func tutorialRequestedEvent(t *store.Tutorial) api.TutorialEvent {
	return api.TutorialEvent{
		Event:         "tutorial.requested",
		TutorialID:    t.ID,
		ReviewID:      t.ReviewID,
		Project:       t.Project,
		Status:        t.Status,
		StatusMessage: t.StatusMessage,
	}
}

// WatchTutorial streams per-tutorial lifecycle, step, presence, and Q&A comment events.
func (s *Service) WatchTutorial(
	ctx context.Context,
	opts WatchTutorialOptions,
	emitInitial func(WatchTutorialInitialState) error,
	emitEvent func(api.TutorialEvent) error,
) error {
	tutorialID := strings.TrimSpace(opts.TutorialID)
	if tutorialID == "" {
		return httpx.BadRequestError{Msg: "tutorial_id is required"}
	}
	if opts.AfterComment < 0 {
		return httpx.BadRequestError{Msg: "after_comment must be non-negative"}
	}
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	hooks := tutorialWatchHooks{
		onInitial: emitInitial,
		onEvent:   emitEvent,
	}
	if !opts.IsWatcher {
		return s.watchTutorialViewerStream(ctx, tutorialID, hooks)
	}
	return s.watchTutorialWatcherStream(ctx, tutorialID, opts.AfterComment, hooks)
}

func (s *Service) watchTutorialWatcherStream(ctx context.Context, tutorialID string, afterComment int64, hooks tutorialWatchHooks) error {
	// Subscribe before reading Postgres so concurrent comments cannot slip between query and stream attach.
	sub, initialPresence := s.hub.subscribeTutorial(tutorialID, true)
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribeTutorial(sub)

	tutStatus, err := s.store.GetTutorialStatus(ctx, tutorialID)
	if err != nil {
		return err
	}
	missed, err := s.store.ListHumanTutorialCommentsAfter(ctx, tutorialID, afterComment)
	if err != nil {
		return err
	}

	if hooks.onInitial != nil {
		if err := hooks.onInitial(WatchTutorialInitialState{
			TutorialID:        tutorialID,
			Status:            tutStatus,
			WorkerStatus:      initialPresence.WorkerStatus,
			Workers:           initialPresence.Workers,
			ReplyingCommentID: initialPresence.ReplyingCommentID,
		}); err != nil {
			return err
		}
	}

	replayMaxID := afterComment
	lastCursor := afterComment
	for i := range missed {
		c := &missed[i]
		evType := "tutorial.comment.created"
		if c.ParentID != nil {
			evType = "comment.replied"
		}
		if hooks.onEvent != nil {
			if err := hooks.onEvent(api.TutorialEvent{
				Event:        evType,
				TutorialID:   tutorialID,
				StepIndex:    new(c.StepIndex),
				Comment:      c,
				AfterComment: c.ID,
			}); err != nil {
				return err
			}
		}
		replayMaxID = max(replayMaxID, c.ID)
		lastCursor = replayMaxID
	}

	var keepalive *time.Ticker
	var keepaliveCh <-chan time.Time
	if hooks.onKeepalive != nil {
		keepalive = time.NewTicker(s.hub.keepaliveDur)
		defer keepalive.Stop()
		keepaliveCh = keepalive.C
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.hub.done:
			return nil
		case ev := <-sub.ch:
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				lastCursor = max(lastCursor, ev.Comment.ID)
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if hooks.onEvent != nil {
				if err := hooks.onEvent(ev); err != nil {
					return err
				}
			}
			if ev.Event == "tutorial.deleted" {
				return nil
			}
		case <-keepaliveCh:
			if err := hooks.onKeepalive(); err != nil {
				return err
			}
		}
	}
}

func (s *Service) watchTutorialViewerStream(ctx context.Context, tutorialID string, hooks tutorialWatchHooks) error {
	// Subscribe before reading Postgres so concurrent worker presence updates are not missed.
	sub, initialPresence := s.hub.subscribeTutorial(tutorialID, false)
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribeTutorial(sub)

	tutStatus, err := s.store.GetTutorialStatus(ctx, tutorialID)
	if err != nil {
		return err
	}

	if hooks.onInitial != nil {
		if err := hooks.onInitial(WatchTutorialInitialState{
			TutorialID:        tutorialID,
			Status:            tutStatus,
			WorkerStatus:      initialPresence.WorkerStatus,
			Workers:           initialPresence.Workers,
			ReplyingCommentID: initialPresence.ReplyingCommentID,
		}); err != nil {
			return err
		}
	}

	var keepalive *time.Ticker
	var keepaliveCh <-chan time.Time
	if hooks.onKeepalive != nil {
		keepalive = time.NewTicker(s.hub.keepaliveDur)
		defer keepalive.Stop()
		keepaliveCh = keepalive.C
	}

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.hub.done:
			return nil
		case ev := <-sub.ch:
			if hooks.onEvent != nil {
				if err := hooks.onEvent(ev); err != nil {
					return err
				}
			}
			if ev.Event == "tutorial.deleted" {
				return nil
			}
		case <-keepaliveCh:
			if err := hooks.onKeepalive(); err != nil {
				return err
			}
		}
	}
}

// WatchGlobal streams pending tutorial requests, human questions, and stale-lease polls for global workers.
func (s *Service) WatchGlobal(
	ctx context.Context,
	opts WatchGlobalOptions,
	emitEvent func(api.TutorialEvent) error,
) error {
	if opts.AfterComment < 0 {
		return httpx.BadRequestError{Msg: "after_comment must be non-negative"}
	}
	staleSec := defaultClaimStaleSeconds
	if opts.StaleAfterSeconds != 0 {
		if opts.StaleAfterSeconds < 1 || opts.StaleAfterSeconds > maxClaimStaleSeconds {
			return httpx.BadRequestError{Msg: fmt.Sprintf("stale_after_seconds must be between 1 and %d", maxClaimStaleSeconds)}
		}
		staleSec = opts.StaleAfterSeconds
	}
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	return s.watchGlobalStream(ctx, opts.AfterComment, time.Duration(staleSec)*time.Second, tutorialGlobalWatchHooks{
		onEvent: emitEvent,
	})
}

func (s *Service) watchGlobalStream(ctx context.Context, afterComment int64, staleAfter time.Duration, hooks tutorialGlobalWatchHooks) error {
	sub := s.hub.subscribeGlobalWorker()
	if sub == nil {
		return nil
	}
	defer s.hub.unsubscribeGlobalWorker(sub)

	pending, err := s.store.ListPendingTutorials(ctx, staleAfter)
	if err != nil {
		return err
	}
	missedComments, err := s.store.ListOpenHumanTutorialCommentsAfter(ctx, afterComment)
	if err != nil {
		return err
	}

	if hooks.onConnected != nil {
		if err := hooks.onConnected(); err != nil {
			return err
		}
	}

	emitPending := func(rows []store.Tutorial) error {
		if hooks.onEvent == nil {
			return nil
		}
		for i := range rows {
			if err := hooks.onEvent(tutorialRequestedEvent(&rows[i])); err != nil {
				return err
			}
		}
		return nil
	}
	if err := emitPending(pending); err != nil {
		return err
	}

	replayMaxID := afterComment
	lastCursor := afterComment
	for i := range missedComments {
		c := &missedComments[i]
		evType := "tutorial.comment.created"
		if c.ParentID != nil {
			evType = "comment.replied"
		}
		if hooks.onEvent != nil {
			if err := hooks.onEvent(api.TutorialEvent{
				Event:        evType,
				TutorialID:   c.TutorialID,
				StepIndex:    new(c.StepIndex),
				Comment:      c,
				AfterComment: c.ID,
			}); err != nil {
				return err
			}
		}
		replayMaxID = max(replayMaxID, c.ID)
		lastCursor = replayMaxID
	}

	keepalive := time.NewTicker(s.hub.keepaliveDur)
	defer keepalive.Stop()

	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.hub.done:
			return nil
		case ev := <-sub.ch:
			if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman {
				if ev.Comment.ID <= replayMaxID {
					continue
				}
				lastCursor = max(lastCursor, ev.Comment.ID)
			}
			if ev.AfterComment == 0 && lastCursor > 0 {
				ev.AfterComment = lastCursor
			}
			if hooks.onEvent != nil {
				if err := hooks.onEvent(ev); err != nil {
					return err
				}
			}
		case <-keepalive.C:
			if hooks.onKeepalive != nil {
				if err := hooks.onKeepalive(); err != nil {
					return err
				}
			}
			// Re-check for stale generating leases so already-connected workers reclaim expired jobs without reconnecting.
			stalePending, err := s.store.ListPendingTutorials(ctx, staleAfter)
			if err != nil {
				continue
			}
			if err := emitPending(stalePending); err != nil {
				return err
			}
		}
	}
}

const (
	tutorialHumanReplyGrace = 90 * time.Second
	tutorialActivityGrace   = 15 * time.Second
)

type tutorialSubscriber struct {
	tutorialID string
	isGlobal   bool
	isWatcher  bool
	ch         chan api.TutorialEvent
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
		return api.WorkerStatusOffline
	}
	if !r.replyingUntil.IsZero() && now.Before(r.replyingUntil) {
		return api.WorkerStatusReplying
	}
	return api.WorkerStatusOnline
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
	bus           *eventbus.Bus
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
		keepalive = httpx.SSEKeepaliveInterval
	}
	return &tutorialEventHub{
		globalWorkers: map[*tutorialSubscriber]struct{}{},
		rooms:         map[string]*tutorialRoom{},
		humanGrace:    tutorialHumanReplyGrace,
		activityTTL:   tutorialActivityGrace,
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
	return room.presenceStatus(0, time.Now()) != api.WorkerStatusOffline
}

func (h *tutorialEventHub) onlineWorkerCount() int {
	if h == nil {
		return 0
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closed {
		return 0
	}
	return len(h.globalWorkers)
}

func (h *tutorialEventHub) hasSubscribers(tutorialID string) bool {
	if h == nil || tutorialID == "" {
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
	return room != nil && len(room.subs) > 0
}

func (h *tutorialEventHub) buildPresenceLocked(tutorialID string, room *tutorialRoom, now time.Time) api.TutorialEvent {
	workers := len(h.globalWorkers) + room.watchers
	status := room.presenceStatus(len(h.globalWorkers), now)
	var replyingID int64
	if status == api.WorkerStatusReplying {
		replyingID = room.activeReplyingCommentID(now)
	}
	return api.TutorialEvent{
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

func fanOutTutorialEvent(subs []*tutorialSubscriber, ev *api.TutorialEvent) {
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
		ch:       make(chan api.TutorialEvent, 64),
	}
	prevCount := len(h.globalWorkers)
	h.globalWorkers[sub] = struct{}{}
	var notifications []struct {
		subs []*tutorialSubscriber
		ev   api.TutorialEvent
	}
	if prevCount == 0 {
		now := time.Now()
		for tutID, room := range h.rooms {
			if len(room.subs) == 0 {
				continue
			}
			notifications = append(notifications, struct {
				subs []*tutorialSubscriber
				ev   api.TutorialEvent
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
	if h.bus != nil {
		h.bus.Publish(eventbus.Event{
			Topic:    eventbus.TopicHealth,
			Action:   "tutorial_worker.presence",
			TargetID: "global",
		})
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
		ev   api.TutorialEvent
	}
	if len(h.globalWorkers) == 0 {
		now := time.Now()
		for tutID, room := range h.rooms {
			if len(room.subs) == 0 {
				continue
			}
			notifications = append(notifications, struct {
				subs []*tutorialSubscriber
				ev   api.TutorialEvent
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
	if h.bus != nil {
		h.bus.Publish(eventbus.Event{
			Topic:    eventbus.TopicHealth,
			Action:   "tutorial_worker.presence",
			TargetID: "global",
		})
	}
}

func (h *tutorialEventHub) subscribeTutorial(tutorialID string, isWatcher bool) (*tutorialSubscriber, api.TutorialEvent) {
	h.mu.Lock()
	if h.closed {
		h.mu.Unlock()
		return nil, api.TutorialEvent{Event: "presence", TutorialID: tutorialID, WorkerStatus: api.WorkerStatusOffline}
	}
	now := time.Now()
	room := h.getOrCreateRoomLocked(tutorialID)
	prevStatus := room.presenceStatus(len(h.globalWorkers), now)

	sub := &tutorialSubscriber{
		tutorialID: tutorialID,
		isWatcher:  isWatcher,
		ch:         make(chan api.TutorialEvent, 32),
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
	var presence api.TutorialEvent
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
	var presence api.TutorialEvent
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

func (h *tutorialEventHub) publish(ev *api.TutorialEvent) {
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
	var extraPresence *api.TutorialEvent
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

func (s *Service) handleWatchGlobalTutorialEvents(w http.ResponseWriter, r *http.Request) {
	afterComment, err := httpx.ParseNonNegativeInt64Query(r, "after_comment")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	staleSec := defaultClaimStaleSeconds
	if raw := strings.TrimSpace(r.URL.Query().Get("stale_after_seconds")); raw != "" {
		parsed, parseErr := strconv.Atoi(raw)
		if parseErr != nil || parsed < 1 || parsed > maxClaimStaleSeconds {
			httpx.WriteError(w, httpx.BadRequestError{Msg: fmt.Sprintf("stale_after_seconds must be between 1 and %d", maxClaimStaleSeconds)})
			return
		}
		staleSec = parsed
	}
	if s.store == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "store unavailable"})
		return
	}

	started := false
	var rc *http.ResponseController
	err = s.watchGlobalStream(r.Context(), afterComment, time.Duration(staleSec)*time.Second, tutorialGlobalWatchHooks{
		onConnected: func() error {
			rc = httpx.BeginSSE(w)
			started = true
			return httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": connected\n\n")
				return err
			})
		},
		onEvent: func(ev api.TutorialEvent) error {
			return httpx.WriteSSEEvent(w, rc, ev.Event, &ev)
		},
		onKeepalive: func() error {
			return httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			})
		},
	})
	if err != nil && !started {
		httpx.WriteError(w, err)
	}
}

func (s *Service) handleWatchSingleTutorialEvents(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	if tutorialID == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "tutorial_id is required"})
		return
	}
	afterComment, err := httpx.ParseNonNegativeInt64Query(r, "after_comment")
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	if s.store == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "store unavailable"})
		return
	}

	started := false
	var rc *http.ResponseController
	err = s.watchTutorialWatcherStream(r.Context(), tutorialID, afterComment, tutorialWatchHooks{
		onInitial: func(init WatchTutorialInitialState) error {
			w.Header().Set("X-Tutorial-Status", init.Status)
			rc = httpx.BeginSSE(w)
			started = true
			return httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": connected\n\n")
				return err
			})
		},
		onEvent: func(ev api.TutorialEvent) error {
			return httpx.WriteSSEEvent(w, rc, ev.Event, &ev)
		},
		onKeepalive: func() error {
			return httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			})
		},
	})
	if err != nil && !started {
		httpx.WriteError(w, err)
	}
}

func (s *Service) handleBrowserTutorialEvents(w http.ResponseWriter, r *http.Request) {
	tutorialID := strings.TrimSpace(r.PathValue("id"))
	if tutorialID == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "tutorial_id is required"})
		return
	}
	if s.store == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "store unavailable"})
		return
	}

	started := false
	var rc *http.ResponseController
	err := s.watchTutorialViewerStream(r.Context(), tutorialID, tutorialWatchHooks{
		onInitial: func(init WatchTutorialInitialState) error {
			rc = httpx.BeginSSE(w)
			started = true
			ev := api.TutorialEvent{
				Event:             "presence",
				TutorialID:        tutorialID,
				WorkerStatus:      init.WorkerStatus,
				Workers:           init.Workers,
				ReplyingCommentID: init.ReplyingCommentID,
			}
			return httpx.WriteSSEEvent(w, rc, ev.Event, &ev)
		},
		onEvent: func(ev api.TutorialEvent) error {
			return httpx.WriteSSEEvent(w, rc, ev.Event, &ev)
		},
		onKeepalive: func() error {
			return httpx.WriteAndFlushSSE(rc, func() error {
				_, err := fmt.Fprint(w, ": keepalive\n\n")
				return err
			})
		},
	})
	if err != nil && !started {
		httpx.WriteError(w, err)
	}
}
