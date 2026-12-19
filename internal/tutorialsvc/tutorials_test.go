package tutorialsvc

import (
	"archive/tar"
	"bytes"
	"compress/gzip"
	"errors"
	"io"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBuildTutorialArchiveTarGz(t *testing.T) {
	t.Parallel()

	updatedAt := time.Date(2026, 12, 11, 12, 0, 0, 0, time.UTC)
	detail := &store.TutorialDetail{
		Tutorial: store.Tutorial{
			ID:        "tut_abc123",
			Title:     "Build Mini VFS!",
			UpdatedAt: updatedAt,
		},
		Steps: []store.TutorialStep{
			{StepIndex: 0, Title: "Init"},
			{StepIndex: 1, Title: "Add run.sh and refactor"},
			{StepIndex: 2, Title: "Future step"},
		},
		Files: []store.TutorialFile{
			{StepIndex: 0, Path: "Cargo.toml", ChangeType: store.FileChangeAdded, AfterContent: "[package]\n"},
			{StepIndex: 0, Path: "tmp.txt", ChangeType: store.FileChangeAdded, AfterContent: "temp\n"},
			{StepIndex: 1, Path: "tmp.txt", ChangeType: store.FileChangeDeleted, BeforeContent: "temp\n"},
			{StepIndex: 1, Path: "scripts/run.sh", ChangeType: store.FileChangeAdded, AfterContent: "#!/bin/sh\necho ok\n"},
			{StepIndex: 1, Path: "Cargo.toml", ChangeType: store.FileChangeModified, AfterContent: "[package]\nname = \"mini-vfs\"\n"},
			{StepIndex: 2, Path: "future.rs", ChangeType: store.FileChangeAdded, AfterContent: "fn future() {}\n"},
		},
	}

	raw, filename, err := buildTutorialArchiveTarGz(detail, 1)
	if err != nil {
		t.Fatalf("buildTutorialArchiveTarGz: %v", err)
	}
	if filename != "build-mini-vfs" {
		t.Fatalf("filename = %q, want build-mini-vfs", filename)
	}

	gz, err := gzip.NewReader(bytes.NewReader(raw))
	if err != nil {
		t.Fatalf("gzip.NewReader: %v", err)
	}
	defer func() { _ = gz.Close() }()
	tr := tar.NewReader(gz)

	type entry struct {
		name string
		mode int64
		body string
	}
	var got []entry
	for {
		hdr, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			t.Fatalf("tar.Next: %v", err)
		}
		data, err := io.ReadAll(tr)
		if err != nil {
			t.Fatalf("read tar entry %s: %v", hdr.Name, err)
		}
		got = append(got, entry{name: hdr.Name, mode: hdr.Mode, body: string(data)})
	}

	want := []entry{
		{name: "build-mini-vfs/Cargo.toml", mode: 0o644, body: "[package]\nname = \"mini-vfs\"\n"},
		{name: "build-mini-vfs/scripts/run.sh", mode: 0o755, body: "#!/bin/sh\necho ok\n"},
	}
	if !slices.Equal(got, want) {
		t.Fatalf("tar entries = %+v, want %+v", got, want)
	}
}

func TestBuildTutorialArchiveTarGzRejectsTraversal(t *testing.T) {
	t.Parallel()

	detail := &store.TutorialDetail{
		Tutorial: store.Tutorial{ID: "tut_bad", Title: "Bad"},
		Steps:    []store.TutorialStep{{StepIndex: 0}},
		Files:    []store.TutorialFile{{StepIndex: 0, Path: "../etc/passwd", ChangeType: store.FileChangeAdded, AfterContent: "x"}},
	}
	if _, _, err := buildTutorialArchiveTarGz(detail, 0); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("got %v, want ErrInvalidInput", err)
	}
}

func TestTutorialEventHubPresenceAndLifecycle(t *testing.T) {
	t.Parallel()

	hub := newTutorialEventHub(0)
	t.Cleanup(hub.close)

	browserSub, initial := hub.subscribeTutorial("tut_1", false)
	if browserSub == nil || initial.WorkerStatus != api.WorkerStatusOffline || initial.Workers != 0 {
		t.Fatalf("unexpected initial presence: %+v", initial)
	}

	// Connecting a global worker transitions existing browser rooms to online.
	workerSub := hub.subscribeGlobalWorker()
	if workerSub == nil {
		t.Fatal("expected non-nil global worker sub")
	}
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.WorkerStatus != api.WorkerStatusOnline || ev.Workers != 1 {
			t.Fatalf("unexpected presence after worker join: %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for worker online presence")
	}

	// Publishing a human question notifies global worker and moves browser room to replying.
	humanQ := store.TutorialComment{
		ID:         42,
		TutorialID: "tut_1",
		StepIndex:  1,
		Author:     store.CommentAuthorHuman,
		Body:       "Why?",
	}
	hub.publish(&api.TutorialEvent{
		Event:      "tutorial.comment.created",
		TutorialID: "tut_1",
		StepIndex:  new(1),
		Comment:    &humanQ,
	})

	select {
	case ev := <-workerSub.ch:
		if ev.Event != "tutorial.comment.created" || ev.Comment == nil || ev.Comment.ID != 42 {
			t.Fatalf("worker received unexpected event: %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for global worker event")
	}

	// Browser should receive the comment and replying presence.
	gotComment, gotReplying := false, false
	for range 2 {
		select {
		case ev := <-browserSub.ch:
			if ev.Event == "tutorial.comment.created" {
				gotComment = true
			}
			if ev.Event == "presence" && ev.WorkerStatus == api.WorkerStatusReplying && ev.ReplyingCommentID == 42 {
				gotReplying = true
			}
		case <-time.After(time.Second):
			t.Fatal("timed out waiting for browser comment/presence")
		}
	}
	if !gotComment || !gotReplying {
		t.Fatalf("gotComment=%v gotReplying=%v", gotComment, gotReplying)
	}

	// Agent reply transitions browser room back to online.
	agentReply := store.TutorialComment{
		ID:         43,
		TutorialID: "tut_1",
		ParentID:   new(int64(42)),
		Author:     store.CommentAuthorAgent,
		Body:       "Because.",
	}
	hub.publish(&api.TutorialEvent{
		Event:      "comment.replied",
		TutorialID: "tut_1",
		StepIndex:  new(1),
		Comment:    &agentReply,
	})
	gotReply, gotOnline := false, false
	for range 2 {
		select {
		case ev := <-browserSub.ch:
			if ev.Event == "comment.replied" {
				gotReply = true
			}
			if ev.Event == "presence" && ev.WorkerStatus == api.WorkerStatusOnline && ev.ReplyingCommentID == 0 {
				gotOnline = true
			}
		case <-time.After(time.Second):
			t.Fatal("timed out waiting for agent reply/presence")
		}
	}
	if !gotReply || !gotOnline {
		t.Fatalf("gotReply=%v gotOnline=%v", gotReply, gotOnline)
	}
	select {
	case ev := <-workerSub.ch:
		t.Fatalf("agent reply should not notify global worker: %+v", ev)
	default:
	}

	// Human follow-up reply notifies global worker immediately.
	humanFollowUp := store.TutorialComment{
		ID:         44,
		TutorialID: "tut_1",
		ParentID:   new(int64(42)),
		Author:     store.CommentAuthorHuman,
		Body:       "Thanks, what about locks?",
	}
	hub.publish(&api.TutorialEvent{
		Event:      "comment.replied",
		TutorialID: "tut_1",
		StepIndex:  new(1),
		Comment:    &humanFollowUp,
	})
	select {
	case ev := <-workerSub.ch:
		if ev.Event != "comment.replied" || ev.Comment == nil || ev.Comment.ID != 44 {
			t.Fatalf("worker received unexpected follow-up event: %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for human comment.replied worker event")
	}

	gotFollowUp, gotFollowUpPresence := false, false
	for range 2 {
		select {
		case ev := <-browserSub.ch:
			if ev.Event == "comment.replied" && ev.Comment != nil && ev.Comment.ID == 44 {
				gotFollowUp = true
			}
			if ev.Event == "presence" && ev.WorkerStatus == api.WorkerStatusReplying && ev.ReplyingCommentID == 42 {
				gotFollowUpPresence = true
			}
		case <-time.After(time.Second):
			t.Fatal("timed out waiting for browser follow-up events")
		}
	}
	if !gotFollowUp || !gotFollowUpPresence {
		t.Fatalf("gotFollowUp=%v gotFollowUpPresence=%v", gotFollowUp, gotFollowUpPresence)
	}

	// Unsubscribing global worker moves browser room back to offline.
	hub.unsubscribeGlobalWorker(workerSub)
	select {
	case ev := <-browserSub.ch:
		if ev.Event != "presence" || ev.WorkerStatus != api.WorkerStatusOffline {
			t.Fatalf("unexpected presence after worker disconnect: %+v", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for offline presence")
	}

	hub.unsubscribeTutorial(browserSub)
}

func TestTutorialHubHasSubscribers(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		setup    func(*testing.T) (*tutorialEventHub, string)
		wantSubs bool
	}{
		{
			name: "nil hub returns false",
			setup: func(*testing.T) (*tutorialEventHub, string) {
				return nil, "tut_1"
			},
			wantSubs: false,
		},
		{
			name: "empty tutorial id returns false",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				t.Cleanup(h.close)
				h.subscribeTutorial("tut_1", false)
				return h, ""
			},
			wantSubs: false,
		},
		{
			name: "no room or global workers returns false",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				t.Cleanup(h.close)
				return h, "tut_1"
			},
			wantSubs: false,
		},
		{
			name: "different room only returns false",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				t.Cleanup(h.close)
				h.subscribeTutorial("tut_other", false)
				return h, "tut_1"
			},
			wantSubs: false,
		},
		{
			name: "matching room viewer returns true",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				t.Cleanup(h.close)
				h.subscribeTutorial("tut_1", false)
				return h, "tut_1"
			},
			wantSubs: true,
		},
		{
			name: "global worker returns true for any tutorial id",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				t.Cleanup(h.close)
				h.subscribeGlobalWorker()
				return h, "tut_any"
			},
			wantSubs: true,
		},
		{
			name: "closed hub returns false",
			setup: func(t *testing.T) (*tutorialEventHub, string) {
				h := newTutorialEventHub(0)
				h.subscribeTutorial("tut_1", false)
				h.close()
				return h, "tut_1"
			},
			wantSubs: false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			hub, id := tc.setup(t)
			if got := hub.hasSubscribers(id); got != tc.wantSubs {
				t.Fatalf("hasSubscribers(%q) = %v, want %v", id, got, tc.wantSubs)
			}
		})
	}
}

func TestTutorialLifecycleEventPublishAndCommentStatus(t *testing.T) {
	t.Parallel()

	bus := eventbus.New()
	svc := New(Config{EventBus: bus})
	t.Cleanup(svc.Close)

	busSub := bus.Subscribe()
	defer busSub.Close()

	viewerSub, _ := svc.hub.subscribeTutorial("tut_live", false)
	defer svc.hub.unsubscribeTutorial(viewerSub)

	// 1. tutorial.steps reaches subscribed viewers when skipHub is not set.
	svc.publishTutorialLifecycleEvent(t.Context(), &api.TutorialEvent{
		Event:      "tutorial.steps",
		TutorialID: "tut_live",
		Project:    "krakozhia",
	}, tutorialBusOpts{affectsProjects: true})

	select {
	case ev := <-viewerSub.ch:
		if ev.Event != "tutorial.steps" || ev.TutorialID != "tut_live" {
			t.Fatalf("viewer received = %+v, want tutorial.steps", ev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for tutorial.steps viewer event")
	}
	select {
	case bev := <-busSub.Events():
		if bev.Topic != eventbus.TopicTutorial || bev.Action != "tutorial.steps" || !bev.AffectsProjects {
			t.Fatalf("bus event = %+v", bev)
		}
	case <-time.After(time.Second):
		t.Fatal("timed out waiting for tutorial.steps bus event")
	}

	// 2. comment lifecycle events carry parent status and activity metadata cleanly.
	cases := []struct {
		name           string
		evType         string
		parentStatus   string
		author         string
		parentID       *int64
		activityAction string
		wantStatus     string
	}{
		{
			name:           "root human question",
			evType:         "tutorial.comment.created",
			parentStatus:   store.CommentStatusOpen,
			author:         store.CommentAuthorHuman,
			activityAction: "commented",
			wantStatus:     "",
		},
		{
			name:           "human reply reopens thread",
			evType:         "comment.replied",
			parentStatus:   store.CommentStatusOpen,
			author:         store.CommentAuthorHuman,
			parentID:       new(int64(10)),
			activityAction: "replied",
			wantStatus:     store.CommentStatusOpen,
		},
		{
			name:           "agent reply addresses thread",
			evType:         "comment.replied",
			parentStatus:   store.CommentStatusAddressed,
			author:         store.CommentAuthorAgent,
			parentID:       new(int64(10)),
			activityAction: "replied",
			wantStatus:     store.CommentStatusAddressed,
		},
	}

	for i, tc := range cases {
		comment := store.TutorialComment{
			ID:         int64(50 + i),
			TutorialID: "tut_live",
			StepIndex:  1,
			ParentID:   tc.parentID,
			FilePath:   "src/lib.rs",
			Author:     tc.author,
			Body:       "Reply body",
		}
		ev := newTutorialCommentLifecycleEvent(tc.evType, tc.parentStatus, comment)
		svc.publishTutorialLifecycleEvent(t.Context(), ev, tutorialBusOpts{
			affectsProjects: true,
			activityAction:  tc.activityAction,
			activityTitle:   "Tour",
			activityDetail:  comment.FilePath,
		})

		select {
		case got := <-viewerSub.ch:
			if got.Event != tc.evType || got.Status != tc.wantStatus || got.AfterComment != comment.ID {
				t.Fatalf("%s: viewer ev = (%q, status=%q, after=%d), want (%q, %q, %d)",
					tc.name, got.Event, got.Status, got.AfterComment, tc.evType, tc.wantStatus, comment.ID)
			}
		case <-time.After(time.Second):
			t.Fatalf("%s: timed out waiting for viewer event", tc.name)
		}

		// Drain any presence event triggered by human comments before reading the next case.
		if tc.author == store.CommentAuthorHuman {
			select {
			case <-viewerSub.ch:
			default:
			}
		}

		select {
		case bev := <-busSub.Events():
			if bev.Action != tc.evType || bev.Activity == nil || bev.Activity.Action != tc.activityAction || bev.Activity.Detail != comment.FilePath {
				t.Fatalf("%s: bus event = %+v", tc.name, bev)
			}
		case <-time.After(time.Second):
			t.Fatalf("%s: timed out waiting for bus event", tc.name)
		}
	}
}
