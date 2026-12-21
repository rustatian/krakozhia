package reviewsvc

import (
	"errors"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestReviewEventHubPresenceAndFanout(t *testing.T) {
	t.Parallel()

	hub := newReviewEventHub()
	hub.humanGrace = 120 * time.Millisecond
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

	// 3. Human comment arms grace timer, notifies both agent and browser, and keeps "replying" when agent disconnects.
	humanComment := store.ReviewComment{
		ID:       10,
		ReviewID: revID,
		Revision: 1,
		Author:   store.CommentAuthorHuman,
		Body:     "Why this mutex?",
	}
	hub.publish(&api.ReviewEvent{
		Event:        "comment.created",
		ReviewID:     revID,
		Revision:     1,
		Comment:      &humanComment,
		AfterComment: 10,
	})
	if got := <-agentSub.ch; got.Event != "comment.created" || got.Comment == nil || got.Comment.ID != 10 {
		t.Fatalf("agent event = %+v", got)
	}
	if got := <-browserSub.ch; got.Event != "comment.created" {
		t.Fatalf("browser event = %+v", got)
	}

	hub.unsubscribe(agentSub)
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusReplying || ev.ReplyingCommentID != 10 {
			t.Fatalf("expected AgentStatusReplying with ReplyingCommentID=10 after human comment wakeup, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for replying presence event")
	}

	// Posting in a second human thread updates ReplyingCommentID while still replying.
	secondHuman := store.ReviewComment{
		ID:       12,
		ReviewID: revID,
		Revision: 1,
		Author:   store.CommentAuthorHuman,
		Body:     "And why this constant?",
	}
	hub.publish(&api.ReviewEvent{
		Event:        "comment.created",
		ReviewID:     revID,
		Revision:     1,
		Comment:      &secondHuman,
		AfterComment: 12,
	})
	if got := <-browserSub.ch; got.Event != "comment.created" {
		t.Fatalf("browser event = %+v, want comment.created", got)
	}
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusReplying || ev.ReplyingCommentID != 12 {
			t.Fatalf("expected ReplyingCommentID=12 presence update, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for switched ReplyingCommentID event")
	}

	// Agent reply to thread 12 clears ReplyingCommentID cleanly.
	agentReply := store.ReviewComment{
		ID:       13,
		ReviewID: revID,
		Revision: 1,
		ParentID: new(int64(12)),
		Author:   store.CommentAuthorAgent,
		Body:     "Matches CLI default.",
	}
	hub.noteAgentActivity(revID)
	hub.publish(&api.ReviewEvent{
		Event:    "comment.replied",
		ReviewID: revID,
		Revision: 1,
		Comment:  &agentReply,
	})
	if got := <-browserSub.ch; got.Event != "comment.replied" {
		t.Fatalf("browser event = %+v, want comment.replied", got)
	}
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusReplying || ev.ReplyingCommentID != 0 {
			t.Fatalf("expected ReplyingCommentID=0 after agent reply, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for cleared ReplyingCommentID event")
	}

	// 4. Grace expiry transitions browser back to offline cleanly.
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.AgentStatus != api.AgentStatusOffline || ev.ReplyingCommentID != 0 {
			t.Fatalf("expected AgentStatusOffline with cleared ReplyingCommentID after grace expiry, got %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for offline transition")
	}

	// 5. noteAgentActivity pulses replying while browser watches and falls back to offline.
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

	// 6. Agent attach/detach without human comment transitions straight back to offline.
	agentSub2, _ := hub.subscribe(revID, true)
	<-browserSub.ch
	hub.unsubscribe(agentSub2)
	if ev := <-browserSub.ch; ev.AgentStatus != api.AgentStatusOffline {
		t.Fatalf("expected immediate offline transition, got %+v", ev)
	}

	// 7. Full subscriber channel does not block publish, and unsubscribing removes empty room.
	slowSub, _ := hub.subscribe(revID, false)
	for range cap(slowSub.ch) {
		slowSub.ch <- api.ReviewEvent{Event: "filler", ReviewID: revID}
	}
	hub.publish(&api.ReviewEvent{Event: "file.viewed", ReviewID: revID, FileID: 99})
	if ev := <-browserSub.ch; ev.Event != "file.viewed" {
		t.Fatalf("expected file.viewed on healthy subscriber, got %+v", ev)
	}

	hub.unsubscribe(slowSub)
	hub.unsubscribe(browserSub)
	hub.mu.Lock()
	roomsLeft := len(hub.rooms)
	hub.mu.Unlock()
	if roomsLeft != 0 {
		t.Fatalf("expected empty room map after unsubscribe, got %d", roomsLeft)
	}

	// 8. review.deleted clears rooms and stops grace timers cleanly.
	b2, _ := hub.subscribe(revID, false)
	a2, _ := hub.subscribe(revID, true)
	<-b2.ch
	hub.publish(&api.ReviewEvent{Event: "comment.created", ReviewID: revID, Comment: &humanComment})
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

	// 9. close stops timers, clears rooms, closes done channel, and rejects new subscriptions.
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
	hub.humanGrace = 150 * time.Millisecond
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

func TestCommentReplyEventStatusAndFanout(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		evType     string
		status     string
		author     string
		parentID   *int64
		wantStatus string
	}{
		{
			name:       "root comment has empty status",
			evType:     "comment.created",
			status:     "",
			author:     store.CommentAuthorHuman,
			wantStatus: "",
		},
		{
			name:       "human reply carries reopened parent status",
			evType:     "comment.replied",
			status:     store.CommentStatusOpen,
			author:     store.CommentAuthorHuman,
			parentID:   new(int64(10)),
			wantStatus: store.CommentStatusOpen,
		},
		{
			name:       "agent reply carries addressed parent status",
			evType:     "comment.replied",
			status:     store.CommentStatusAddressed,
			author:     store.CommentAuthorAgent,
			parentID:   new(int64(10)),
			wantStatus: store.CommentStatusAddressed,
		},
	}

	hub := newReviewEventHub()
	const revID = "rev_reply_status_1"
	sub, _ := hub.subscribe(revID, false)
	defer hub.unsubscribe(sub)

	for i, tc := range cases {
		comment := store.ReviewComment{
			ID:       int64(20 + i),
			ReviewID: revID,
			Revision: 1,
			ParentID: tc.parentID,
			Author:   tc.author,
			Body:     "Reply body",
		}
		ev := newCommentLifecycleEvent(tc.evType, tc.status, comment)
		hub.publish(ev)

		select {
		case got := <-sub.ch:
			if got.Event != tc.evType || got.Status != tc.wantStatus || got.AfterComment != comment.ID {
				t.Fatalf("%s: got Event=%q Status=%q AfterComment=%d, want %q/%q/%d",
					tc.name, got.Event, got.Status, got.AfterComment, tc.evType, tc.wantStatus, comment.ID)
			}
		case <-time.After(time.Second):
			t.Fatalf("%s: timed out waiting for published event", tc.name)
		}
	}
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
			name: "ask_finding_nil_workflow",
			call: func() error {
				_, err := svc.AskFinding(ctx, "rev_1", "aud_1", 1, "Why?")
				return err
			},
		},
		{
			name: "sync_branch_nil_syncer",
			call: func() error {
				_, err := svc.SyncBranch(ctx, "rev_1")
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
		{name: "negative_after_comment", opts: WatchOptions{ReviewID: "rev_1", AfterComment: -1}},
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
