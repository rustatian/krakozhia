// Package eventbus provides an in-process monotonic sequence hub for workspace and job events.
package eventbus

import (
	"cmp"
	"slices"
	"sync"
	"time"
)

const (
	// MaxRecentActivity caps the in-memory recent workspace activity timeline.
	MaxRecentActivity = 64
	subChannelSize    = 64
)

// Topic identifies the domain category of a published workspace event.
type Topic string

const (
	TopicReview    Topic = "review"
	TopicAudit     Topic = "audit"
	TopicLearning  Topic = "learning"
	TopicTutorial  Topic = "tutorial"
	TopicDocument  Topic = "document"
	TopicNote      Topic = "note"
	TopicResource  Topic = "resource"
	TopicBenchmark Topic = "benchmark"
	TopicJob       Topic = "job"
	TopicProject   Topic = "project"
	TopicHealth    Topic = "health"
	TopicGitHub    Topic = "github"
)

// Activity describes one user-visible milestone in the recent workspace timeline.
type Activity struct {
	Seq        uint64
	Topic      Topic
	Action     string
	Project    string
	TargetID   string
	Title      string
	Detail     string
	OccurredAt time.Time
}

// Event carries one domain mutation signal distributed to workspace and job streams.
type Event struct {
	Seq             uint64
	Topic           Topic
	Action          string
	Project         string
	TargetID        string
	Deleted         bool
	AffectsJobs     bool
	AffectsStats    bool
	AffectsProjects bool
	WakeJobs        bool
	Activity        *Activity
	OccurredAt      time.Time
}

// Subscription receives published workspace events until closed.
type Subscription struct {
	bus      *Bus
	ch       chan Event
	overflow bool
	once     sync.Once
}

// Events returns the buffered channel receiving published events.
func (s *Subscription) Events() <-chan Event {
	if s == nil {
		return nil
	}
	return s.ch
}

// TakeOverflow reports whether events were dropped due to a full buffer and resets the flag.
func (s *Subscription) TakeOverflow() bool {
	if s == nil || s.bus == nil {
		return false
	}
	s.bus.mu.Lock()
	over := s.overflow
	s.overflow = false
	s.bus.mu.Unlock()
	return over
}

// Close unregisters the subscription and closes its event channel.
func (s *Subscription) Close() {
	if s == nil {
		return
	}
	if s.bus == nil {
		s.closeChan()
		return
	}
	s.bus.mu.Lock()
	delete(s.bus.subs, s)
	s.closeChan()
	s.bus.mu.Unlock()
}

func (s *Subscription) closeChan() {
	s.once.Do(func() {
		close(s.ch)
	})
}

// Bus coordinates non-blocking event fan-out, worker wakeup signals, and recent activity history.
type Bus struct {
	mu        sync.Mutex
	seq       uint64
	closed    bool
	subs      map[*Subscription]struct{}
	recent    []Activity // stored oldest-to-newest
	jobWakeCh chan struct{}
}

// New constructs an initialized event Bus.
func New() *Bus {
	return &Bus{
		subs:      map[*Subscription]struct{}{},
		jobWakeCh: make(chan struct{}, 1),
	}
}

// Subscribe registers a buffered event stream subscription.
// If the bus is already closed, the returned subscription's channel is already closed.
func (b *Bus) Subscribe() *Subscription {
	sub := &Subscription{
		bus: b,
		ch:  make(chan Event, subChannelSize),
	}
	if b == nil {
		sub.closeChan()
		return sub
	}
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		sub.closeChan()
		return sub
	}
	b.subs[sub] = struct{}{}
	b.mu.Unlock()
	return sub
}

// JobWake returns a coalesced signal channel that receives when new jobs become ready to claim.
func (b *Bus) JobWake() <-chan struct{} {
	if b == nil {
		return nil
	}
	return b.jobWakeCh
}

// Seq returns the latest assigned monotonic sequence number.
func (b *Bus) Seq() uint64 {
	if b == nil {
		return 0
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.seq
}

// SeedActivity populates initial historical timeline items at server startup without notifying subscribers.
func (b *Bus) SeedActivity(items []Activity) {
	if b == nil || len(items) == 0 {
		return
	}
	cloned := slices.Clone(items)
	slices.SortFunc(cloned, func(a, c Activity) int {
		if d := a.OccurredAt.Compare(c.OccurredAt); d != 0 {
			return d
		}
		if d := cmp.Compare(a.Topic, c.Topic); d != 0 {
			return d
		}
		return cmp.Compare(a.TargetID, c.TargetID)
	})
	if len(cloned) > MaxRecentActivity {
		cloned = cloned[len(cloned)-MaxRecentActivity:]
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return
	}
	b.recent = append(b.recent, cloned...)
	if len(b.recent) > MaxRecentActivity {
		b.recent = slices.Clone(b.recent[len(b.recent)-MaxRecentActivity:])
	}
}

// RecentActivity returns up to limit recent timeline items ordered newest first.
func (b *Bus) RecentActivity(limit int) []Activity {
	if b == nil {
		return nil
	}
	if limit <= 0 || limit > MaxRecentActivity {
		limit = MaxRecentActivity
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if len(b.recent) == 0 {
		return nil
	}
	n := min(limit, len(b.recent))
	out := make([]Activity, 0, n)
	for i := len(b.recent) - 1; i >= 0 && len(out) < n; i-- {
		out = append(out, b.recent[i])
	}
	return out
}

// Publish assigns a monotonic sequence number and fans out ev without blocking callers.
// It is a safe no-op returning 0 when b is nil or already closed.
func (b *Bus) Publish(ev Event) uint64 {
	if b == nil {
		return 0
	}
	if ev.OccurredAt.IsZero() {
		ev.OccurredAt = time.Now().UTC()
	}

	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return 0
	}
	b.seq++
	seq := b.seq
	ev.Seq = seq
	if ev.Activity != nil {
		act := *ev.Activity
		act.Seq = seq
		act.Topic = cmp.Or(act.Topic, ev.Topic)
		act.Action = cmp.Or(act.Action, ev.Action)
		act.Project = cmp.Or(act.Project, ev.Project)
		act.TargetID = cmp.Or(act.TargetID, ev.TargetID)
		if act.OccurredAt.IsZero() {
			act.OccurredAt = ev.OccurredAt
		}
		ev.Activity = &act
		b.recent = append(b.recent, act)
		if len(b.recent) > MaxRecentActivity {
			// Compact to release older slice backing memory.
			b.recent = slices.Clone(b.recent[len(b.recent)-MaxRecentActivity:])
		}
	}
	for sub := range b.subs {
		select {
		case sub.ch <- ev:
		default:
			sub.overflow = true
		}
	}
	b.mu.Unlock()

	if ev.WakeJobs && b.jobWakeCh != nil {
		select {
		case b.jobWakeCh <- struct{}{}:
		default:
		}
	}
	return seq
}

// Close stops the bus and closes all active subscriber channels cleanly.
func (b *Bus) Close() {
	if b == nil {
		return
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.closed {
		return
	}
	b.closed = true
	for sub := range b.subs {
		sub.closeChan()
	}
	clear(b.subs)
}
