package eventbus

import (
	"fmt"
	"sync"
	"testing"
	"time"
)

func TestBusNilSafety(t *testing.T) {
	var bus *Bus
	if seq := bus.Publish(Event{Topic: TopicReview, TargetID: "rev_1"}); seq != 0 {
		t.Fatalf("nil bus Publish seq = %d, want 0", seq)
	}
	if seq := bus.Seq(); seq != 0 {
		t.Fatalf("nil bus Seq = %d, want 0", seq)
	}
	if ch := bus.JobWake(); ch != nil {
		t.Fatalf("nil bus JobWake = %v, want nil", ch)
	}
	if items := bus.RecentActivity(10); len(items) != 0 {
		t.Fatalf("nil bus RecentActivity len = %d, want 0", len(items))
	}
	bus.SeedActivity([]Activity{{Title: "ignored"}})
	sub := bus.Subscribe()
	if _, ok := <-sub.Events(); ok {
		t.Fatal("nil bus Subscribe channel should be closed")
	}
	if sub.TakeOverflow() {
		t.Fatal("nil bus sub TakeOverflow should be false")
	}
	sub.Close()
	bus.Close()
}

func TestBusPublishOrderAndActivityHistory(t *testing.T) {
	bus := New()
	defer bus.Close()

	baseTime := time.Date(2026, 12, 18, 12, 0, 0, 0, time.UTC)
	seed := make([]Activity, 0, MaxRecentActivity+8)
	// Pass newest-first plus tied timestamps (unlike chronological order) to verify SeedActivity comparator.
	for i := MaxRecentActivity + 5; i >= 0; i-- {
		seed = append(seed, Activity{
			Topic:      TopicDocument,
			Action:     "saved",
			Project:    "krakozhia",
			TargetID:   fmt.Sprintf("krakozhia/doc-%03d", i),
			Title:      fmt.Sprintf("Doc %03d", i),
			OccurredAt: baseTime.Add(time.Duration(i) * time.Second),
		})
	}
	tiedAt := baseTime.Add(time.Duration(MaxRecentActivity+5) * time.Second)
	seed = append(seed,
		Activity{Topic: TopicNote, Action: "saved", Project: "krakozhia", TargetID: "krakozhia/tie-b", Title: "Tie B", OccurredAt: tiedAt},
		Activity{Topic: TopicReview, Action: "open", Project: "krakozhia", TargetID: "krakozhia/tie-a", Title: "Tie A", OccurredAt: tiedAt},
	)
	bus.SeedActivity(seed)

	seededRecent := bus.RecentActivity(MaxRecentActivity)
	if len(seededRecent) != MaxRecentActivity {
		t.Fatalf("seeded RecentActivity len = %d, want %d", len(seededRecent), MaxRecentActivity)
	}
	if seededRecent[0].Topic != TopicReview || seededRecent[0].TargetID != "krakozhia/tie-a" {
		t.Fatalf("newest seeded item = %+v, want review tie-a", seededRecent[0])
	}

	sub1 := bus.Subscribe()
	defer sub1.Close()
	sub2 := bus.Subscribe()
	defer sub2.Close()

	seq1 := bus.Publish(Event{
		Topic:        TopicReview,
		Action:       "review.created",
		Project:      "krakozhia",
		TargetID:     "rev_123",
		AffectsStats: true,
		Activity: &Activity{
			Title:  "New review",
			Detail: "open",
		},
	})
	if seq1 != 1 || bus.Seq() != 1 {
		t.Fatalf("seq1 = %d, bus.Seq() = %d, want 1", seq1, bus.Seq())
	}

	for idx, sub := range []*Subscription{sub1, sub2} {
		select {
		case got := <-sub.Events():
			if got.Seq != 1 || got.TargetID != "rev_123" || got.Activity == nil || got.Activity.Title != "New review" {
				t.Fatalf("sub[%d] got unexpected event: %+v", idx, got)
			}
			if got.Activity.Topic != TopicReview || got.Activity.Action != "review.created" {
				t.Fatalf("sub[%d] activity defaults not populated: %+v", idx, got.Activity)
			}
		case <-time.After(time.Second):
			t.Fatalf("sub[%d] timed out waiting for event", idx)
		}
	}

	type limitCase struct {
		name      string
		limit     int
		wantLen   int
		wantFirst string
	}
	cases := []limitCase{
		{name: "zero defaults to all up to cap", limit: 0, wantLen: MaxRecentActivity, wantFirst: "rev_123"},
		{name: "negative defaults to all up to cap", limit: -5, wantLen: MaxRecentActivity, wantFirst: "rev_123"},
		{name: "limit one returns newest only", limit: 1, wantLen: 1, wantFirst: "rev_123"},
		{name: "limit above cap clamps to stored count", limit: MaxRecentActivity + 50, wantLen: MaxRecentActivity, wantFirst: "rev_123"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := bus.RecentActivity(tc.limit)
			if len(got) != tc.wantLen {
				t.Fatalf("RecentActivity(%d) len = %d, want %d", tc.limit, len(got), tc.wantLen)
			}
			if got[0].TargetID != tc.wantFirst {
				t.Fatalf("RecentActivity(%d)[0].TargetID = %s, want %s", tc.limit, got[0].TargetID, tc.wantFirst)
			}
		})
	}
}

func TestBusOverflowResetsAndJobWakeCoalesces(t *testing.T) {
	bus := New()
	defer bus.Close()

	slow := bus.Subscribe()
	defer slow.Close()
	fast := bus.Subscribe()
	defer fast.Close()

	total := subChannelSize + 10
	for i := range total {
		bus.Publish(Event{
			Topic:       TopicDocument,
			Action:      "saved",
			TargetID:    fmt.Sprintf("doc-%d", i),
			AffectsJobs: true,
			WakeJobs:    true,
		})
		select {
		case <-fast.Events():
		case <-time.After(time.Second):
			t.Fatalf("fast subscriber stalled on iteration %d", i)
		}
	}

	if !slow.TakeOverflow() {
		t.Fatal("expected overflow flag to be set after exceeding subscriber buffer")
	}
	if fast.TakeOverflow() {
		t.Fatal("expected fast subscriber not to overflow")
	}
	if slow.TakeOverflow() {
		t.Fatal("expected TakeOverflow to reset flag")
	}

	drained := 0
drainLoop:
	for {
		select {
		case <-slow.Events():
			drained++
		default:
			break drainLoop
		}
	}
	if drained != subChannelSize {
		t.Fatalf("drained = %d, want %d", drained, subChannelSize)
	}

	select {
	case <-bus.JobWake():
	default:
		t.Fatal("expected JobWake signal when WakeJobs=true")
	}
	select {
	case <-bus.JobWake():
		t.Fatal("expected JobWake signals to coalesce into one pending wakeup")
	default:
	}
}

func TestBusCloseAndConcurrentPublishRace(t *testing.T) {
	bus := New()
	ctx := t.Context()

	sub := bus.Subscribe()
	var wg sync.WaitGroup
	wg.Go(func() {
		for range 80 {
			if ctx.Err() != nil {
				return
			}
			if bus.Publish(Event{
				Topic:    TopicLearning,
				Action:   "updated",
				TargetID: "learn-1",
				WakeJobs: true,
				Activity: &Activity{Title: "Learning updated"},
			}) == 0 {
				return
			}
		}
	})
	wg.Go(func() {
		for range 20 {
			_ = bus.RecentActivity(10)
			_ = bus.Seq()
		}
	})
	wg.Go(func() {
		for range 10 {
			s := bus.Subscribe()
			s.Close()
		}
	})
	wg.Go(func() {
		time.Sleep(time.Millisecond)
		bus.Close()
		bus.Close() // idempotent
	})
	wg.Wait()

closeLoop:
	for {
		select {
		case _, ok := <-sub.Events():
			if !ok {
				break closeLoop
			}
		case <-time.After(time.Second):
			t.Fatal("subscriber channel did not close on bus.Close")
		}
	}
	closedSub := bus.Subscribe()
	if _, ok := <-closedSub.Events(); ok {
		t.Fatal("Subscribe after Close should return already-closed channel")
	}
	if seq := bus.Publish(Event{Topic: TopicNote, TargetID: "after-close"}); seq != 0 {
		t.Fatalf("Publish after Close = %d, want 0", seq)
	}
}
