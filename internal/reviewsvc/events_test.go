package reviewsvc

import (
	"errors"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
)

func TestReviewEventHubPresenceAndFanout(t *testing.T) {
	t.Parallel()

	hub := newReviewEventHub()
	hub.activityTTL = 80 * time.Millisecond

	const revID = "rev_hub_1"

	// 1. Browser subscribes with no agent connected.
	browserSub, initEv := hub.subscribe(revID, false)
	if initEv.Event != "presence" || initEv.AgentStatus != api.AgentStatusOffline || initEv.Watchers != 0 {
		t.Fatalf("initial browser presence = %+v", initEv)
	}

	// 2. Agent subscribes -> browser immediately notified of listening state.
	agentSub, agentInit := hub.subscribe(revID, true)
	if agentInit.AgentStatus != api.AgentStatusListening || agentInit.Watchers != 1 {
		t.Fatalf("agent initial presence = %+v", agentInit)
	}
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusListening {
			t.Fatalf("browser event = %+v, want listening", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for listening presence event")
	}

	// noteAgentActivity while agentWatchers > 0 keeps listening state and does not arm a detached replying grace.
	hub.noteAgentActivity(revID)
	select {
	case ev := <-browserSub.ch:
		t.Fatalf("unexpected presence change during active watcher: %+v", ev)
	default:
	}

	// 3. Agent disconnect without active grace transitions straight back to offline.
	hub.unsubscribe(agentSub)
	if ev := <-browserSub.ch; ev.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("expected immediate offline transition, got %+v", ev)
	}

	// 4. noteAgentActivity pulses replying while browser watches and falls back to offline.
	hub.noteAgentActivity(revID)
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusReplying {
			t.Fatalf("expected AgentStatusReplying after agent activity, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for activity replying event")
	}
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusOffline {
			t.Fatalf("expected AgentStatusOffline after activity expiry, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for activity offline transition")
	}

	// 5. Full subscriber channel does not block publish, and unsubscribing removes empty room.
	slowSub, _ := hub.subscribe(revID, false)
	for range cap(slowSub.ch) {
		slowSub.ch <- api.ReviewEvent{Event: "filler", ReviewID: revID}
	}
	hub.publish(&api.ReviewEvent{Event: "audit.updated", ReviewID: revID, AuditID: "aud_1"})
	if ev := <-browserSub.ch; ev.Event != "audit.updated" || ev.AuditID != "aud_1" {
		t.Fatalf("expected audit.updated on healthy subscriber, got %+v", ev)
	}

	hub.unsubscribe(slowSub)
	hub.unsubscribe(browserSub)
	hub.mu.Lock()
	roomsLeft := len(hub.rooms)
	hub.mu.Unlock()
	if roomsLeft != 0 {
		t.Fatalf("expected empty room map after unsubscribe, got %d", roomsLeft)
	}

	// 6. review.deleted clears rooms and stops grace timers cleanly.
	b2, _ := hub.subscribe(revID, false)
	a2, _ := hub.subscribe(revID, true)
	<-b2.ch
	hub.publish(&api.ReviewEvent{Event: "audit.updated", ReviewID: revID, AuditID: "aud_2"})
	<-a2.ch
	<-b2.ch
	hub.publish(&api.ReviewEvent{Event: "review.deleted", ReviewID: revID})
	if ev := <-b2.ch; ev.Event != "review.deleted" {
		t.Fatalf("expected review.deleted, got %+v", ev)
	}
	hub.mu.Lock()
	roomsAfterDelete := len(hub.rooms)
	hub.mu.Unlock()
	if roomsAfterDelete != 0 {
		t.Fatalf("expected 0 rooms after review.deleted, got %d", roomsAfterDelete)
	}

	// 7. close stops timers, clears rooms, closes done channel, and rejects new subscriptions.
	b3, _ := hub.subscribe(revID, false)
	_ = b3
	hub.noteAgentActivity(revID)
	hub.close()
	select {
	case <-hub.done:
	default:
		t.Fatal("expected hub.done channel to be closed")
	}
	if subAfterClose, _ := hub.subscribe(revID, false); subAfterClose != nil {
		t.Fatalf("expected nil subscriber after hub.close, got %+v", subAfterClose)
	}
}

func TestReviewEventHubPresenceHealthBusTransitions(t *testing.T) {
	t.Parallel()

	bus := eventbus.New()
	sub := bus.Subscribe()
	defer sub.Close()

	hub := newReviewEventHub()
	hub.bus = bus
	hub.activityTTL = 150 * time.Millisecond
	defer hub.close()

	const revID = "rev_health_1"

	expectHealthEvent := func(wantCount int) {
		t.Helper()
		select {
		case ev := <-sub.Events():
			if ev.Topic != eventbus.TopicHealth || ev.Action != "review_agent.presence" {
				t.Fatalf("unexpected health event: %+v", ev)
			}
			if got := hub.activeAgentCount(); got != wantCount {
				t.Fatalf("activeAgentCount = %d, want %d", got, wantCount)
			}
		case <-time.After(time.Second):
			t.Fatalf("timed out waiting for TopicHealth transition (wantCount=%d)", wantCount)
		}
	}

	// 1. Passive viewer does not affect active review agent count or emit TopicHealth.
	viewerSub, _ := hub.subscribe(revID, false)
	defer hub.unsubscribe(viewerSub)
	select {
	case ev := <-sub.Events():
		t.Fatalf("unexpected TopicHealth on viewer subscribe: %+v", ev)
	default:
	}
	if got := hub.activeAgentCount(); got != 0 {
		t.Fatalf("activeAgentCount = %d, want 0", got)
	}

	// 2. Detached agent activity arms grace timer and transitions 0 -> 1.
	hub.noteAgentActivity(revID)
	expectHealthEvent(1)

	// 3. Grace timer expiration emits TopicHealth and transitions 1 -> 0.
	expectHealthEvent(0)

	// 4. Live agent watcher transitions 0 -> 1, and unsubscribe transitions 1 -> 0.
	agentSub, _ := hub.subscribe(revID, true)
	expectHealthEvent(1)

	hub.unsubscribe(agentSub)
	expectHealthEvent(0)

	// 5. review.deleted after grace deadline elapsed before timer acquisition still emits TopicHealth.
	const revDeletedID = "rev_health_deleted_1"
	viewerDeletedSub, _ := hub.subscribe(revDeletedID, false)
	defer hub.unsubscribe(viewerDeletedSub)
	hub.noteAgentActivity(revDeletedID)
	expectHealthEvent(1)
	hub.mu.Lock()
	room := hub.rooms[revDeletedID]
	if room != nil && room.timer != nil {
		room.timer.Stop()
		room.timer = nil
	}
	if room != nil {
		room.replyingUntil = time.Now().Add(-time.Millisecond)
	}
	hub.mu.Unlock()
	hub.publish(&api.ReviewEvent{Event: "review.deleted", ReviewID: revDeletedID})
	expectHealthEvent(0)
}

func TestServiceUnavailableAndWatchValidation(t *testing.T) {
	t.Parallel()

	ctx := t.Context()
	svc := New(Config{})
	t.Cleanup(svc.Close)

	unavailableCases := []struct {
		name string
		call func() error
	}{
		{
			name: "start_audit_nil_store",
			call: func() error {
				_, err := svc.StartAudit(ctx, "rev_1", &api.StartReviewAuditRequest{})
				return err
			},
		},
		{
			name: "retry_audit_nil_workflow",
			call: func() error {
				_, err := svc.RetryAuditNode(ctx, "rev_1", "aud_1", "agy:general", "agy")
				return err
			},
		},
		{
			name: "watch_nil_store",
			call: func() error {
				return svc.Watch(ctx, WatchOptions{ReviewID: "rev_1"}, nil, nil)
			},
		},
	}

	for _, tc := range unavailableCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := tc.call()
			if _, ok := errors.AsType[httpx.ServiceUnavailableError](err); !ok {
				t.Fatalf("%s err = %v, want ServiceUnavailableError", tc.name, err)
			}
		})
	}

	badWatchCases := []struct {
		name string
		opts WatchOptions
	}{
		{name: "empty_review_id", opts: WatchOptions{ReviewID: "   "}},
		{name: "negative_ignore_approved_revision", opts: WatchOptions{ReviewID: "rev_1", IgnoreApprovedRevision: -2}},
	}

	for _, tc := range badWatchCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := svc.Watch(ctx, tc.opts, nil, nil)
			if _, ok := errors.AsType[httpx.BadRequestError](err); !ok {
				t.Fatalf("Watch(%+v) err = %v, want BadRequestError", tc.opts, err)
			}
		})
	}
}
