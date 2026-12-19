// Package enrich asynchronously generates derived document and note metadata, links, embeddings, and learnings.
package enrich

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/store"
)

// InferenceClient abstracts LLM JSON chat and document embedding operations.
type InferenceClient interface {
	EmbedDocument(ctx context.Context, text string) ([]float32, error)
	EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error)
	ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error)
}

// Config configures an enrichment Worker.
type Config struct {
	Store        *store.Store
	Inference    InferenceClient
	GlobalRules  *store.GlobalRuleCache
	PollInterval time.Duration
	Logger       *slog.Logger
	EventBus     *eventbus.Bus
}

// Worker processes queued enrichment jobs against the configured inference client.
type Worker struct {
	store        *store.Store
	inf          InferenceClient
	globalRules  *store.GlobalRuleCache
	pollInterval time.Duration
	log          *slog.Logger
	bus          *eventbus.Bus
}

// DocMeta holds parsed document enrichment JSON.
type DocMeta struct {
	Summary            string          `json:"summary"`
	Tags               []string        `json:"tags"`
	PossibleSupersedes []SupersedeHint `json:"possible_supersedes"`
	RelatedDocs        []SupersedeHint `json:"related_docs"`
}

// SupersedeHint links a new document to an older candidate document.
type SupersedeHint struct {
	ID     string `json:"id"`
	Reason string `json:"reason"`
}

// NoteMeta holds parsed memory note enrichment JSON.
type NoteMeta struct {
	Summary string   `json:"summary"`
	Tags    []string `json:"tags"`
}

// New returns a configured enrichment Worker.
func New(cfg Config) *Worker {
	poll := cfg.PollInterval
	if poll <= 0 {
		poll = 3 * time.Second
	}
	logger := cfg.Logger
	if logger == nil {
		logger = slog.Default()
	}
	globalRules := cfg.GlobalRules
	if globalRules == nil {
		globalRules = store.NewGlobalRuleCache()
	}
	return &Worker{
		store:        cfg.Store,
		inf:          cfg.Inference,
		globalRules:  globalRules,
		pollInterval: poll,
		log:          logger,
		bus:          cfg.EventBus,
	}
}

func (w *Worker) publishBusEvent(ev eventbus.Event) {
	if w != nil && w.bus != nil {
		w.bus.Publish(ev)
	}
}

// Run polls and processes enrichment jobs (waking early on Bus JobWake) until ctx is canceled.
func (w *Worker) Run(ctx context.Context) {
	wakeCh := w.bus.JobWake()
	for {
		if ctx.Err() != nil {
			return
		}
		worked, err := w.ProcessOnce(ctx)
		if err != nil {
			w.log.Warn("enrichment job failed", "err", err)
		}
		if worked && ctx.Err() == nil {
			continue
		}
		timer := time.NewTimer(w.pollInterval)
		select {
		case <-ctx.Done():
			timer.Stop()
			return
		case <-wakeCh:
			timer.Stop()
		case <-timer.C:
		}
	}
}

func jobEventProject(job *store.EnrichmentJob) string {
	if job.JobType == "embed_github_item" {
		return ""
	}
	return job.Project
}

// ProcessOnce claims and runs one pending job. It returns false when no ready job exists.
func (w *Worker) ProcessOnce(ctx context.Context) (bool, error) {
	job, err := w.store.ClaimNextJob(ctx)
	if err != nil || job == nil {
		return false, err
	}
	project := jobEventProject(job)
	w.publishBusEvent(eventbus.Event{
		Topic:        eventbus.TopicJob,
		Action:       "claimed",
		Project:      project,
		TargetID:     strconv.FormatInt(job.ID, 10),
		AffectsJobs:  true,
		AffectsStats: true,
	})

	jobCtx, jobCancel := context.WithCancel(ctx)
	defer jobCancel()

	hbCtx, hbCancel := context.WithCancel(jobCtx)
	var hbWG sync.WaitGroup
	hbWG.Go(func() {
		ticker := time.NewTicker(store.DefaultJobLease / 3)
		defer ticker.Stop()
		for {
			select {
			case <-hbCtx.Done():
				return
			case <-ticker.C:
				ok, rErr := w.store.RenewJobLease(hbCtx, job.ID, job.LeaseOwner, job.Attempts, store.DefaultJobLease)
				if rErr == nil && !ok {
					w.log.Warn("enrichment job lease lost", "job_id", job.ID, "attempts", job.Attempts)
					jobCancel()
					return
				}
			}
		}
	})

	var runErr error
	switch job.JobType {
	case "enrich_doc":
		runErr = w.enrichDoc(jobCtx, job.TargetID)
	case "enrich_note":
		runErr = w.enrichNote(jobCtx, job.TargetID)
	case "extract_learnings":
		runErr = w.extractLearnings(jobCtx, job.TargetID)
	case "embed_github_item":
		runErr = w.embedGitHubItem(jobCtx, job.TargetID)
	default:
		runErr = fmt.Errorf("unknown job_type %q", job.JobType)
	}
	hbCancel()
	hbWG.Wait()

	if runErr != nil {
		finCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		nextStatus, fErr := w.store.FailJob(finCtx, job.ID, job.LeaseOwner, job.Attempts, runErr.Error(), Backoff(job.Attempts))
		if fErr != nil {
			w.log.Error("failed to record job error", "job_id", job.ID, "err", fErr)
			return true, runErr
		}
		if nextStatus == "" {
			return true, runErr
		}
		var act *eventbus.Activity
		terminalFailure := nextStatus == "failed"
		if terminalFailure {
			act = &eventbus.Activity{
				Topic:  eventbus.TopicJob,
				Action: "failed",
				Title:  fmt.Sprintf("%s (%s)", job.JobType, job.TargetID),
				Detail: runErr.Error(),
			}
		}
		w.publishBusEvent(eventbus.Event{
			Topic:           eventbus.TopicJob,
			Action:          "failed",
			Project:         project,
			TargetID:        strconv.FormatInt(job.ID, 10),
			AffectsJobs:     true,
			AffectsStats:    true,
			AffectsProjects: terminalFailure,
			Activity:        act,
		})
		return true, runErr
	}
	finCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancel()
	updated, err := w.store.CompleteJob(finCtx, job.ID, job.LeaseOwner, job.Attempts)
	if err != nil {
		return true, err
	}
	if !updated {
		return true, nil
	}
	w.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicJob,
		Action:          "completed",
		Project:         project,
		TargetID:        strconv.FormatInt(job.ID, 10),
		AffectsJobs:     true,
		AffectsStats:    true,
		AffectsProjects: true,
	})
	return true, nil
}

func (w *Worker) enrichDoc(ctx context.Context, docID string) error {
	doc, err := w.store.GetDocument(ctx, docID, 0)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	peers, err := w.store.FindSimilarProjectDocuments(ctx, doc.ID, doc.Project, 12)
	if err != nil {
		return err
	}

	rev := doc.CurrentRevision
	prompt, peerIDs := buildDocMetaPrompt(&doc, peers)
	rawMeta, err := w.inf.ChatJSON(ctx, docMetaSystemPrompt, prompt, 1024)
	if err != nil {
		return err
	}
	meta, err := ParseDocMeta(rawMeta, peerIDs, doc.ID)
	if err != nil {
		return err
	}
	updated, err := w.store.UpdateDocumentEnrichment(ctx, doc.ID, rev, meta.Summary, meta.Tags)
	if err != nil || !updated {
		return err
	}

	autoLinks := buildAutoDocLinks(doc.ID, meta.PossibleSupersedes, meta.RelatedDocs)
	replaced, err := w.store.ReplaceAutoRecordLinks(ctx, "doc", doc.ID, rev, autoLinks)
	if err != nil || !replaced {
		return err
	}

	chunks, err := w.store.ListChunks(ctx, doc.ID)
	if err != nil {
		return err
	}

	// Recover base embeddings for any sections left unembedded by write-time outages.
	var missing []store.Chunk
	for _, ch := range chunks {
		if !ch.HasEmbedding {
			missing = append(missing, ch)
		}
	}
	if len(missing) == 0 {
		return nil
	}
	texts := make([]string, len(missing))
	for i, ch := range missing {
		texts[i] = chunk.Section{HeadingPath: ch.HeadingPath, Content: ch.Content}.EmbedText()
	}
	vecs, err := w.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return err
	}
	if len(vecs) != len(missing) {
		return fmt.Errorf("inference returned %d embeddings for %d chunks", len(vecs), len(missing))
	}
	for i, ch := range missing {
		ok, err := w.store.UpdateChunkEmbedding(ctx, ch.ID, rev, vecs[i])
		if err != nil || !ok {
			return err
		}
	}
	return nil
}

func (w *Worker) enrichNote(ctx context.Context, noteID string) error {
	n, err := w.store.GetNote(ctx, noteID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	rawMeta, err := w.inf.ChatJSON(ctx, noteMetaSystemPrompt, buildNoteMetaPrompt(n), 256)
	if err != nil {
		return err
	}
	meta, err := ParseNoteMeta(rawMeta)
	if err != nil {
		return err
	}
	updated, err := w.store.UpdateNoteEnrichment(ctx, n.ID, n.ContentHash, meta.Summary, meta.Tags)
	if err != nil || !updated {
		return err
	}
	embedText := store.NoteEmbedText(n.Name, n.Description, meta.Summary, meta.Tags, n.Content)
	vec, err := w.inf.EmbedDocument(ctx, embedText)
	if err != nil {
		return err
	}
	_, err = w.store.UpdateNoteEmbedding(ctx, n.ID, n.ContentHash, vec)
	return err
}

func buildAutoDocLinks(docID string, supersedes, related []SupersedeHint) []store.RecordLink {
	out := make([]store.RecordLink, 0, len(supersedes)+len(related))
	for _, link := range supersedes {
		out = append(out, store.RecordLink{
			SourceKind: "doc",
			SourceID:   docID,
			TargetKind: "doc",
			TargetID:   link.ID,
			Relation:   "possible_supersedes",
			Source:     "auto",
			Note:       link.Reason,
		})
	}
	for _, link := range related {
		out = append(out, store.RecordLink{
			SourceKind: "doc",
			SourceID:   docID,
			TargetKind: "doc",
			TargetID:   link.ID,
			Relation:   "related_to",
			Source:     "auto",
			Note:       link.Reason,
		})
	}
	return out
}

func (w *Worker) embedGitHubItem(ctx context.Context, itemID string) error {
	item, err := w.store.GetGitHubItem(ctx, itemID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	vec, err := w.inf.EmbedDocument(ctx, store.GitHubItemEmbedText(item))
	if err != nil {
		return err
	}
	_, err = w.store.UpdateGitHubItemEmbedding(ctx, item.ID, item.ContentHash, vec)
	return err
}

type docLinkWire struct {
	Index  json.RawMessage `json:"index"`
	Reason string          `json:"reason"`
}

// ParseDocMeta parses and validates JSON document enrichment output.
func ParseDocMeta(raw string, peerIDs []string, selfID string) (DocMeta, error) {
	cleaned := ExtractJSONObject(raw)
	var wire struct {
		Summary            string          `json:"summary"`
		Tags               json.RawMessage `json:"tags"`
		PossibleSupersedes []docLinkWire   `json:"possible_supersedes"`
		RelatedDocs        []docLinkWire   `json:"related_docs"`
	}
	if err := json.Unmarshal([]byte(cleaned), &wire); err != nil {
		return DocMeta{}, fmt.Errorf("parse doc meta: %w", err)
	}
	meta := DocMeta{
		Summary: strings.TrimSpace(wire.Summary),
		Tags:    parseFlexibleTags(wire.Tags),
	}
	if meta.Summary == "" {
		return DocMeta{}, errors.New("doc summary is empty")
	}

	meta.PossibleSupersedes, meta.RelatedDocs = filterDocLinkHints(wire.PossibleSupersedes, wire.RelatedDocs, peerIDs, selfID)
	return meta, nil
}

func filterDocLinkHints(rawSupersedes, rawRelated []docLinkWire, peerIDs []string, selfID string) ([]SupersedeHint, []SupersedeHint) {
	seen := map[string]bool{selfID: true}
	collect := func(items []docLinkWire, limit int) []SupersedeHint {
		var out []SupersedeHint
		for _, item := range items {
			idx := parsePeerIndex(item.Index)
			if idx < 1 || idx > len(peerIDs) {
				continue
			}
			id := strings.TrimSpace(peerIDs[idx-1])
			if id == "" || seen[id] {
				continue
			}
			seen[id] = true
			out = append(out, SupersedeHint{ID: id, Reason: strings.TrimSpace(item.Reason)})
			if limit > 0 && len(out) == limit {
				break
			}
		}
		return out
	}
	return collect(rawSupersedes, 0), collect(rawRelated, 5)
}

func parsePeerIndex(raw json.RawMessage) int {
	if len(raw) == 0 {
		return 0
	}
	var n int
	if err := json.Unmarshal(raw, &n); err == nil {
		return n
	}
	var s string
	if err := json.Unmarshal(raw, &s); err != nil {
		return 0
	}
	n, err := strconv.Atoi(strings.Trim(strings.TrimSpace(s), "[]"))
	if err != nil {
		return 0
	}
	return n
}

// ParseNoteMeta parses and validates JSON note enrichment output.
func ParseNoteMeta(raw string) (NoteMeta, error) {
	cleaned := ExtractJSONObject(raw)
	var wire struct {
		Summary string          `json:"summary"`
		Tags    json.RawMessage `json:"tags"`
	}
	if err := json.Unmarshal([]byte(cleaned), &wire); err != nil {
		return NoteMeta{}, fmt.Errorf("parse note meta: %w", err)
	}
	meta := NoteMeta{
		Summary: strings.TrimSpace(wire.Summary),
		Tags:    parseFlexibleTags(wire.Tags),
	}
	if meta.Summary == "" {
		return NoteMeta{}, errors.New("note summary is empty")
	}
	return meta, nil
}

func parseFlexibleTags(raw json.RawMessage) []string {
	if len(raw) == 0 {
		return nil
	}
	var list []string
	if err := json.Unmarshal(raw, &list); err == nil {
		return normalizeTags(list)
	}
	var joined string
	if err := json.Unmarshal(raw, &joined); err != nil {
		return nil
	}
	return parseTagString(joined)
}

func parseTagString(joined string) []string {
	replacer := strings.NewReplacer(",", " ", ";", " ", "|", " ")
	var out []string
	for f := range strings.FieldsSeq(replacer.Replace(joined)) {
		if trimmed := strings.Trim(f, "-"); trimmed != "" {
			out = append(out, trimmed)
		}
	}
	return normalizeTags(out)
}

func stripCodeFence(raw string) string {
	s := stripThoughtBlocks(raw)
	rest, ok := strings.CutPrefix(s, "```")
	if !ok {
		return s
	}
	if _, after, ok := strings.Cut(rest, "\n"); ok {
		s = after
	} else {
		s = rest
	}
	s = strings.TrimSuffix(strings.TrimSpace(s), "```")
	return strings.TrimSpace(s)
}

// ExtractJSONObject strips thought blocks and Markdown code fences and slices out the outermost JSON object.
func ExtractJSONObject(raw string) string {
	s := stripCodeFence(raw)
	start := strings.IndexByte(s, '{')
	end := strings.LastIndexByte(s, '}')
	if start >= 0 && end > start {
		return strings.TrimSpace(s[start : end+1])
	}
	return s
}

func stripThoughtBlocks(raw string) string {
	s := strings.TrimSpace(raw)
	for _, pair := range [][2]string{
		{"<think>", "</think>"},
		{"<|channel>thought", "<channel|>"},
	} {
		for {
			before, rest, ok := strings.Cut(s, pair[0])
			if !ok {
				break
			}
			_, after, ok := strings.Cut(rest, pair[1])
			if !ok {
				break
			}
			s = strings.TrimSpace(before + after)
		}
	}
	return s
}

// Backoff returns exponential retry delay starting at 30s and capped at 15m.
func Backoff(attempt int) time.Duration {
	if attempt <= 1 {
		return 30 * time.Second
	}
	delay := 30 * time.Second << min(attempt-1, 10)
	return min(delay, 15*time.Minute)
}

func normalizeTags(tags []string) []string {
	var out []string
	for _, t := range tags {
		norm := strings.ToLower(strings.TrimSpace(t))
		norm = strings.ReplaceAll(norm, " ", "-")
		if norm == "" || slices.Contains(out, norm) {
			continue
		}
		out = append(out, norm)
		if len(out) == 8 {
			break
		}
	}
	return out
}
