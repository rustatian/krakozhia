// Package enrich asynchronously generates derived summaries, chunk context prefixes, tags, links, and project briefs.
package enrich

import (
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"slices"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// InferenceClient abstracts LLM chat and document embedding operations.
type InferenceClient interface {
	EmbedDocument(ctx context.Context, text string) ([]float32, error)
	EmbedDocuments(ctx context.Context, texts []string) ([][]float32, error)
	Chat(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error)
	ChatJSON(ctx context.Context, systemPrompt, userPrompt string, maxTokens int) (string, error)
}

// Config configures an enrichment Worker.
type Config struct {
	Store           *store.Store
	Inference       InferenceClient
	GlobalRules     *store.GlobalRuleCache
	PollInterval    time.Duration
	MaxChunksPerDoc int
	Logger          *slog.Logger
}

// Worker processes queued enrichment jobs against a local GPU inference server.
type Worker struct {
	store           *store.Store
	inf             InferenceClient
	globalRules     *store.GlobalRuleCache
	pollInterval    time.Duration
	maxChunksPerDoc int
	log             *slog.Logger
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

// ChatDistill holds a distilled chat session summary ready to store as a document.
type ChatDistill struct {
	Title    string   `json:"title"`
	Summary  string   `json:"summary"`
	Tags     []string `json:"tags"`
	Markdown string   `json:"markdown"`
}

// New returns a configured enrichment Worker.
func New(cfg Config) *Worker {
	poll := cfg.PollInterval
	if poll <= 0 {
		poll = 3 * time.Second
	}
	maxChunks := cfg.MaxChunksPerDoc
	if maxChunks <= 0 {
		maxChunks = 25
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
		store:           cfg.Store,
		inf:             cfg.Inference,
		globalRules:     globalRules,
		pollInterval:    poll,
		maxChunksPerDoc: maxChunks,
		log:             logger,
	}
}

// Run polls and processes enrichment jobs until ctx is canceled.
func (w *Worker) Run(ctx context.Context) {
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
		case <-timer.C:
		}
	}
}

// ProcessOnce claims and runs one pending job. It returns false when no ready job exists.
func (w *Worker) ProcessOnce(ctx context.Context) (bool, error) {
	job, err := w.store.ClaimNextJob(ctx)
	if err != nil || job == nil {
		return false, err
	}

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
	case "distill_chat":
		runErr = w.distillChat(jobCtx, job.TargetID)
	case "extract_learnings":
		runErr = w.extractLearnings(jobCtx, job.TargetID)
	case "embed_github_item":
		runErr = w.embedGitHubItem(jobCtx, job.TargetID)
	case "distill_org_roadmap":
		runErr = w.distillOrgRoadmap(jobCtx, job.TargetID)
	case "distill_project_roadmap":
		runErr = w.distillProjectRoadmap(jobCtx, job.TargetID)
	case "refresh_brief":
		runErr = w.refreshBrief(jobCtx, job.TargetID)
	default:
		runErr = fmt.Errorf("unknown job_type %q", job.JobType)
	}
	hbCancel()
	hbWG.Wait()

	if runErr != nil {
		finCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		if fErr := w.store.FailJob(finCtx, job.ID, job.LeaseOwner, job.Attempts, runErr.Error(), Backoff(job.Attempts)); fErr != nil {
			w.log.Error("failed to record job error", "job_id", job.ID, "err", fErr)
		}
		return true, runErr
	}
	finCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancel()
	if err := w.store.CompleteJob(finCtx, job.ID, job.LeaseOwner, job.Attempts); err != nil {
		return true, err
	}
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
	if doc.Project != "" {
		if err := w.store.EnqueueJob(ctx, "refresh_brief", "project", doc.Project); err != nil {
			return err
		}
	}

	chunks, err := w.store.ListChunks(ctx, doc.ID)
	if err != nil {
		return err
	}
	limit := min(len(chunks), w.maxChunksPerDoc)
	for _, ch := range chunks[:limit] {
		prefix, err := w.inf.Chat(ctx, chunkPrefixSystemPrompt, buildChunkPrefixPrompt(doc, ch), 128)
		if err != nil {
			return err
		}
		prefix = stripCodeFence(prefix)
		embedInput := prefix + "\n" + ch.HeadingPath + "\n\n" + ch.Content
		vec, err := w.inf.EmbedDocument(ctx, embedInput)
		if err != nil {
			return err
		}
		ok, err := w.store.UpdateChunkEnrichment(ctx, ch.ID, rev, prefix, vec)
		if err != nil || !ok {
			return err
		}
	}

	// Recover base embeddings for any tail sections beyond MaxChunksPerDoc left unembedded by write-time outages.
	var missingTail []store.Chunk
	for _, ch := range chunks[limit:] {
		if !ch.HasEmbedding {
			missingTail = append(missingTail, ch)
		}
	}
	if len(missingTail) == 0 {
		return nil
	}
	texts := make([]string, len(missingTail))
	for i, ch := range missingTail {
		texts[i] = chunk.Section{HeadingPath: ch.HeadingPath, Content: ch.Content}.EmbedText()
	}
	vecs, err := w.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return err
	}
	if len(vecs) != len(missingTail) {
		return fmt.Errorf("inference returned %d embeddings for %d tail chunks", len(vecs), len(missingTail))
	}
	for i, ch := range missingTail {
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
	if n.Project != "" {
		if err := w.store.EnqueueJob(ctx, "refresh_brief", "project", n.Project); err != nil {
			return err
		}
	}
	embedText := store.NoteEmbedText(n.Name, n.Description, meta.Summary, meta.Tags, n.Content)
	vec, err := w.inf.EmbedDocument(ctx, embedText)
	if err != nil {
		return err
	}
	_, err = w.store.UpdateNoteEmbedding(ctx, n.ID, n.ContentHash, vec)
	return err
}

func (w *Worker) distillChat(ctx context.Context, chatID string) error {
	cs, err := w.store.GetChatSession(ctx, chatID)
	if errors.Is(err, store.ErrNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	if cs.DistilledHash == cs.TranscriptHash || strings.TrimSpace(cs.RawExcerpt) == "" {
		return nil
	}

	raw, err := w.inf.Chat(ctx, chatDistillSystemPrompt, buildChatDistillPrompt(cs), 1024)
	if err != nil {
		return err
	}
	distilled, err := ParseChatDistill(raw, cs.Title)
	if err != nil {
		return err
	}

	title, _ := secrets.Redact(distilled.Title)
	summary, _ := secrets.Redact(distilled.Summary)

	var docBody strings.Builder
	fmt.Fprintf(&docBody, "# %s\n\n", title)
	fmt.Fprintf(&docBody, "- Agent: `%s`\n- Date: `%s`\n- Session: `%s`\n", cs.SourceAgent, cs.UpdatedAt.UTC().Format(time.DateOnly), cs.ExternalID)
	if cs.WorkspacePath != "" {
		fmt.Fprintf(&docBody, "- Workspace: `%s`\n", cs.WorkspacePath)
	}
	docBody.WriteString("\n")
	docBody.WriteString(strings.TrimSpace(distilled.Markdown))
	docBody.WriteString("\n")

	content, _ := secrets.Redact(docBody.String())
	chunkInputs, err := w.embedSections(ctx, content, title)
	if err != nil {
		return err
	}

	docName := chatDocumentName(cs.SourceAgent, cs.ExternalID)
	saved, err := w.store.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          cs.Project,
		Name:             docName,
		DocType:          "chat",
		Title:            title,
		Summary:          summary,
		Tags:             distilled.Tags,
		Content:          content,
		SourceAgent:      cs.SourceAgent,
		UpdatedAt:        new(cs.UpdatedAt),
		SkipEnrichDoc:    true,
		SkipRefreshBrief: true,
		Chunks:           chunkInputs,
	})
	if err != nil {
		return err
	}
	canonicalProject := cs.Project
	if proj, _, ok := strings.Cut(saved.ID, "/"); ok && proj != "" {
		canonicalProject = proj
	}
	if err := w.linkDocumentPeers(ctx, &store.Document{
		ID:              saved.ID,
		Project:         canonicalProject,
		DocType:         "chat",
		Title:           title,
		CurrentRevision: saved.Revision,
		ContentMD:       content,
	}); err != nil {
		return err
	}
	if err := w.store.EnqueueJob(ctx, "refresh_brief", "project", canonicalProject); err != nil {
		return err
	}
	return w.store.MarkChatDistilled(ctx, cs.ID, saved.ID, cs.TranscriptHash)
}

func (w *Worker) linkDocumentPeers(ctx context.Context, doc *store.Document) error {
	peers, err := w.store.FindSimilarProjectDocuments(ctx, doc.ID, doc.Project, 12)
	if err != nil || len(peers) == 0 {
		return err
	}
	prompt, peerIDs := buildDocMetaPrompt(doc, peers)
	rawLinks, err := w.inf.ChatJSON(ctx, docLinksSystemPrompt, prompt, 1024)
	if err != nil {
		return err
	}
	supersedes, related, err := ParseDocLinks(rawLinks, peerIDs, doc.ID)
	if err != nil {
		return err
	}
	autoLinks := buildAutoDocLinks(doc.ID, supersedes, related)
	_, err = w.store.ReplaceAutoRecordLinks(ctx, "doc", doc.ID, doc.CurrentRevision, autoLinks)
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
	vec, err := w.inf.EmbedDocument(ctx, buildGitHubItemEmbedText(item))
	if err != nil {
		return err
	}
	_, err = w.store.UpdateGitHubItemEmbedding(ctx, item.ID, item.ContentHash, vec)
	return err
}

func (w *Worker) distillOrgRoadmap(ctx context.Context, owner string) error {
	repos, err := w.store.ListGitHubReposByOwner(ctx, owner)
	if err != nil {
		return err
	}
	items, err := w.store.ListGitHubItems(ctx, store.GitHubItemFilter{Owner: owner, Limit: 160})
	if err != nil {
		return err
	}
	if len(repos) == 0 && len(items) == 0 {
		return nil
	}
	var milestones []store.GitHubMilestone
	for i := range repos {
		if i >= 30 {
			break
		}
		ms, err := w.store.ListGitHubMilestones(ctx, repos[i].FullName)
		if err != nil {
			return err
		}
		milestones = append(milestones, ms...)
	}

	rawMD, err := w.inf.Chat(ctx, orgRoadmapSystemPrompt, buildOrgRoadmapPrompt(owner, repos, milestones, items), 1400)
	if err != nil {
		return err
	}
	body := stripCodeFence(rawMD)
	if body == "" {
		return errors.New("empty org roadmap response")
	}

	title := fmt.Sprintf("%s Organization Roadmap", owner)
	var docBody strings.Builder
	fmt.Fprintf(&docBody, "# %s\n\n", title)
	fmt.Fprintf(&docBody, "- Owner: `%s`\n- Repositories tracked: `%d`\n- Items synthesized: `%d`\n\n", owner, len(repos), len(items))
	docBody.WriteString(body)
	docBody.WriteString("\n")

	redactedBody, _ := secrets.Redact(body)
	content, _ := secrets.Redact(docBody.String())
	if err := w.saveRoadmapDocument(ctx, owner, "org-roadmap", title, firstSummaryLine(redactedBody, title), []string{"roadmap", "github", strings.ToLower(owner)}, content, true); err != nil {
		return err
	}

	chatProjects, err := w.store.ListChatProjects(ctx)
	if err != nil {
		return err
	}
	projects, err := w.store.ListProjectsForOwner(ctx, owner)
	if err != nil {
		return err
	}
	for _, proj := range projects {
		if !chatProjects[proj] {
			continue
		}
		if err := w.store.EnqueueJob(ctx, "refresh_brief", "project", proj); err != nil {
			return err
		}
	}
	return nil
}

func (w *Worker) distillProjectRoadmap(ctx context.Context, project string) error {
	resolved, err := w.store.ResolveProjectAlias(ctx, project)
	if err != nil {
		return err
	}
	if resolved != "" {
		project = resolved
	}
	repos, err := w.store.ListReposForProject(ctx, project)
	if err != nil {
		return err
	}
	items, err := w.store.ListGitHubItems(ctx, store.GitHubItemFilter{Project: project, Limit: 120})
	if err != nil {
		return err
	}
	if len(repos) == 0 && len(items) == 0 {
		return nil
	}
	var milestones []store.GitHubMilestone
	for i := range repos {
		ms, err := w.store.ListGitHubMilestones(ctx, repos[i].FullName)
		if err != nil {
			return err
		}
		milestones = append(milestones, ms...)
	}
	orgRoadmaps, err := w.loadOrgRoadmapsForProject(ctx, project)
	if err != nil {
		return err
	}

	rawMD, err := w.inf.Chat(ctx, projectRoadmapSystemPrompt, buildProjectRoadmapPrompt(project, repos, milestones, items, orgRoadmaps), 1200)
	if err != nil {
		return err
	}
	body := stripCodeFence(rawMD)
	if body == "" {
		return errors.New("empty project roadmap response")
	}

	title := fmt.Sprintf("%s Roadmap", project)
	var docBody strings.Builder
	fmt.Fprintf(&docBody, "# %s\n\n", title)
	if len(repos) > 0 {
		names := make([]string, len(repos))
		for i := range repos {
			names[i] = repos[i].FullName
		}
		fmt.Fprintf(&docBody, "- Repositories: `%s`\n", strings.Join(names, "`, `"))
	}
	fmt.Fprintf(&docBody, "- Items synthesized: `%d`\n\n", len(items))
	docBody.WriteString(body)
	docBody.WriteString("\n")

	redactedBody, _ := secrets.Redact(body)
	content, _ := secrets.Redact(docBody.String())
	tags := []string{"roadmap", "github"}
	for i := range orgRoadmaps {
		tags = append(tags, strings.ToLower(orgRoadmaps[i].Project))
	}
	return w.saveRoadmapDocument(ctx, project, "roadmap", title, firstSummaryLine(redactedBody, title), normalizeTags(tags), content, false)
}

func (w *Worker) embedSections(ctx context.Context, content, title string) ([]store.ChunkInput, error) {
	sections := chunk.Split(content, title)
	if len(sections) == 0 {
		return nil, nil
	}
	texts := make([]string, len(sections))
	for i, sec := range sections {
		texts[i] = sec.EmbedText()
	}
	vecs, err := w.inf.EmbedDocuments(ctx, texts)
	if err != nil {
		return nil, err
	}
	if len(vecs) != len(sections) {
		return nil, fmt.Errorf("inference returned %d embeddings for %d sections", len(vecs), len(sections))
	}
	chunkInputs := make([]store.ChunkInput, len(sections))
	for i, sec := range sections {
		chunkInputs[i] = store.ChunkInput{Section: sec, Embedding: vecs[i]}
	}
	return chunkInputs, nil
}

func (w *Worker) saveRoadmapDocument(ctx context.Context, project, name, title, summary string, tags []string, content string, skipRefreshBrief bool) error {
	chunkInputs, err := w.embedSections(ctx, content, title)
	if err != nil {
		return err
	}
	_, err = w.store.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          project,
		Name:             name,
		DocType:          "roadmap",
		Title:            title,
		Summary:          summary,
		Tags:             tags,
		Content:          content,
		SourceAgent:      "githubsync",
		SkipEnrichDoc:    true,
		SkipRefreshBrief: skipRefreshBrief,
		Chunks:           chunkInputs,
	})
	return err
}

func (w *Worker) loadOrgRoadmapsForProject(ctx context.Context, project string) ([]store.Document, error) {
	owners, err := w.store.ListOwnersForProject(ctx, project)
	if err != nil {
		return nil, err
	}
	var out []store.Document
	for _, owner := range owners {
		doc, err := w.store.GetDocument(ctx, owner+"/org-roadmap", 0)
		if errors.Is(err, store.ErrNotFound) {
			continue
		}
		if err != nil {
			return nil, err
		}
		out = append(out, doc)
	}
	return out, nil
}

func firstSummaryLine(md, fallback string) string {
	for line := range strings.SplitSeq(md, "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed == "" || strings.HasPrefix(trimmed, "#") {
			continue
		}
		trimmed = strings.TrimLeft(trimmed, "-* ")
		if trimmed != "" {
			return truncateRunes(trimmed, 220)
		}
	}
	return fallback
}

type briefSnapshot struct {
	foundationalDocs []store.Document
	activityDocs     []store.Document
	superseded       map[string]string
	notes            []store.Note
	benches          []store.Benchmark
	repos            []store.GitHubRepo
	projectRoadmap   *store.Document
	orgRoadmaps      []store.Document
	sourceHash       string
	empty            bool
}

func (w *Worker) loadBriefSnapshot(ctx context.Context, project string) (briefSnapshot, error) {
	foundationalDocs, activityDocs, err := w.store.ListBriefDocuments(ctx, project, 12, 12)
	if err != nil {
		return briefSnapshot{}, err
	}
	notes, err := w.store.ListNotes(ctx, project, "", 20)
	if err != nil {
		return briefSnapshot{}, err
	}
	benches, err := w.store.QueryBenchmarks(ctx, store.BenchmarkFilter{
		Project:    project,
		LatestOnly: true,
		Limit:      30,
	})
	if err != nil {
		return briefSnapshot{}, err
	}
	repos, err := w.store.ListReposForProject(ctx, project)
	if err != nil {
		return briefSnapshot{}, err
	}
	var projectRoadmap *store.Document
	if doc, err := w.store.GetDocument(ctx, project+"/roadmap", 0); err == nil {
		projectRoadmap = new(doc)
	} else if !errors.Is(err, store.ErrNotFound) {
		return briefSnapshot{}, err
	}
	orgRoadmaps, err := w.loadOrgRoadmapsForProject(ctx, project)
	if err != nil {
		return briefSnapshot{}, err
	}
	if len(foundationalDocs) == 0 && len(activityDocs) == 0 && len(notes) == 0 && len(benches) == 0 && projectRoadmap == nil && len(orgRoadmaps) == 0 {
		return briefSnapshot{empty: true}, nil
	}

	docIDs := make([]string, 0, len(foundationalDocs)+len(activityDocs))
	for i := range foundationalDocs {
		docIDs = append(docIDs, foundationalDocs[i].ID)
	}
	for i := range activityDocs {
		docIDs = append(docIDs, activityDocs[i].ID)
	}
	superseded, err := w.store.ListSupersededDocs(ctx, docIDs)
	if err != nil {
		return briefSnapshot{}, err
	}

	return briefSnapshot{
		foundationalDocs: foundationalDocs,
		activityDocs:     activityDocs,
		superseded:       superseded,
		notes:            notes,
		benches:          benches,
		repos:            repos,
		projectRoadmap:   projectRoadmap,
		orgRoadmaps:      orgRoadmaps,
		sourceHash:       hashBriefInputs(foundationalDocs, activityDocs, superseded, notes, benches, repos, projectRoadmap, orgRoadmaps),
	}, nil
}

func (w *Worker) refreshBrief(ctx context.Context, project string) error {
	resolved, err := w.store.ResolveProjectAlias(ctx, project)
	if err != nil {
		return err
	}
	if resolved != "" {
		project = resolved
	}
	snap, err := w.loadBriefSnapshot(ctx, project)
	if err != nil {
		return err
	}
	if snap.empty {
		return w.store.DeleteProjectBrief(ctx, project)
	}

	existing, err := w.store.GetProjectBrief(ctx, project)
	if err == nil && existing.SourceHash == snap.sourceHash {
		return nil
	}
	if err != nil && !errors.Is(err, store.ErrNotFound) {
		return err
	}

	briefMD, err := w.inf.Chat(ctx, briefSystemPrompt, buildBriefPrompt(project, time.Now().UTC(), snap.foundationalDocs, snap.activityDocs, snap.superseded, snap.notes, snap.benches, snap.repos, snap.projectRoadmap, snap.orgRoadmaps), 2048)
	if err != nil {
		return err
	}
	briefMD = stripCodeFence(briefMD)
	if briefMD == "" {
		return errors.New("empty project brief response")
	}

	latest, err := w.loadBriefSnapshot(ctx, project)
	if err != nil {
		return err
	}
	if latest.empty {
		return w.store.DeleteProjectBrief(ctx, project)
	}
	if latest.sourceHash != snap.sourceHash {
		return w.store.EnqueueJob(ctx, "refresh_brief", "project", project)
	}
	return w.store.UpsertProjectBrief(ctx, project, briefMD, snap.sourceHash)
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

// ParseDocLinks parses and validates JSON peer-linking output for distilled documents.
func ParseDocLinks(raw string, peerIDs []string, selfID string) (supersedes, related []SupersedeHint, err error) {
	cleaned := ExtractJSONObject(raw)
	var wire struct {
		PossibleSupersedes []docLinkWire `json:"possible_supersedes"`
		RelatedDocs        []docLinkWire `json:"related_docs"`
	}
	if err := json.Unmarshal([]byte(cleaned), &wire); err != nil {
		return nil, nil, fmt.Errorf("parse doc links: %w", err)
	}
	supersedes, related = filterDocLinkHints(wire.PossibleSupersedes, wire.RelatedDocs, peerIDs, selfID)
	return supersedes, related, nil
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

// ParseChatDistill parses structured Markdown chat distillation output with a metadata header.
func ParseChatDistill(raw, fallbackTitle string) (ChatDistill, error) {
	cleaned := stripCodeFence(strings.ReplaceAll(raw, "\r\n", "\n"))
	if cleaned == "" {
		return ChatDistill{}, errors.New("empty chat distillation response")
	}
	if strings.HasPrefix(cleaned, "{") {
		return ChatDistill{}, errors.New("unexpected json chat distillation response")
	}

	var (
		title     string
		summary   string
		rawTags   string
		hasHeader bool
		inBody    bool
		bodyLines []string
	)
	for line := range strings.SplitSeq(cleaned, "\n") {
		if inBody {
			bodyLines = append(bodyLines, line)
			continue
		}
		trimmed := strings.TrimSpace(line)
		if trimmed == "" {
			continue
		}
		if isMarkdownRule(trimmed) {
			if hasHeader {
				inBody = true
			}
			continue
		}
		if key, val, ok := parseHeaderField(trimmed); ok {
			hasHeader = true
			switch key {
			case "title":
				title = val
			case "summary":
				summary = val
			case "tags":
				rawTags = val
			}
			continue
		}
		if !hasHeader {
			return ChatDistill{}, errors.New("chat distillation missing metadata header")
		}
		inBody = true
		bodyLines = append(bodyLines, line)
	}

	md := strings.TrimSpace(strings.Join(bodyLines, "\n"))
	if md == "" {
		return ChatDistill{}, errors.New("chat distillation markdown is empty")
	}
	title = cmp.Or(strings.TrimSpace(title), strings.TrimSpace(fallbackTitle), "Session Summary")
	summary = cmp.Or(strings.TrimSpace(summary), title)
	tags := parseTagString(rawTags)
	if len(tags) == 0 {
		tags = []string{"chat"}
	}
	return ChatDistill{
		Title:    title,
		Summary:  summary,
		Tags:     tags,
		Markdown: md,
	}, nil
}

func isMarkdownRule(s string) bool {
	return len(s) >= 3 && strings.Trim(s, "-") == ""
}

func parseHeaderField(line string) (string, string, bool) {
	rawKey, rawVal, ok := strings.Cut(line, ":")
	if !ok {
		return "", "", false
	}
	trimmedKey := strings.TrimSpace(strings.TrimLeft(strings.TrimSpace(rawKey), "- "))
	val := strings.TrimSpace(rawVal)
	if strings.HasPrefix(trimmedKey, "**") && !strings.HasSuffix(trimmedKey, "**") {
		val = strings.TrimSpace(strings.TrimPrefix(val, "**"))
	}
	key := strings.ToLower(strings.Trim(trimmedKey, "* "))
	switch key {
	case "title", "summary", "tags":
		return key, val, true
	default:
		return "", "", false
	}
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

func chatDocumentName(agent, externalID string) string {
	clean := func(s string, maxLen int) string {
		var b strings.Builder
		for _, r := range strings.ToLower(s) {
			if (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == '-' {
				b.WriteRune(r)
			} else if r == '_' || r == '.' || r == ':' || r == '/' {
				b.WriteByte('-')
			}
			if b.Len() >= maxLen {
				break
			}
		}
		return strings.Trim(b.String(), "-")
	}
	a := cmp.Or(clean(agent, 12), "agent")
	id := cmp.Or(clean(externalID, 32), "session")
	return "chat-" + a + "-" + id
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

func hashBriefInputs(
	foundationalDocs []store.Document,
	activityDocs []store.Document,
	superseded map[string]string,
	notes []store.Note,
	benches []store.Benchmark,
	repos []store.GitHubRepo,
	projectRoadmap *store.Document,
	orgRoadmaps []store.Document,
) string {
	h := sha256.New()
	for i := range repos {
		r := &repos[i]
		_, _ = fmt.Fprintf(h, "r:%s:%s\n", r.FullName, strings.TrimSpace(r.Description))
	}
	if projectRoadmap != nil {
		_, _ = fmt.Fprintf(h, "prm:%s:%d:%s\n", projectRoadmap.ID, projectRoadmap.CurrentRevision, projectRoadmap.Summary)
	}
	for i := range orgRoadmaps {
		orm := &orgRoadmaps[i]
		_, _ = fmt.Fprintf(h, "orm:%s:%d:%s\n", orm.ID, orm.CurrentRevision, orm.Summary)
	}
	for i := range foundationalDocs {
		d := &foundationalDocs[i]
		_, _ = fmt.Fprintf(h, "fd:%s:%d:%s\n", d.ID, d.CurrentRevision, d.Summary)
	}
	for i := range activityDocs {
		d := &activityDocs[i]
		_, _ = fmt.Fprintf(h, "ad:%s:%d:%s\n", d.ID, d.CurrentRevision, d.Summary)
	}
	for _, docID := range slices.Sorted(maps.Keys(superseded)) {
		_, _ = fmt.Fprintf(h, "sup:%s:%s\n", docID, superseded[docID])
	}
	for i := range notes {
		n := &notes[i]
		_, _ = fmt.Fprintf(h, "n:%s:%s:%s\n", n.ID, n.ContentHash, n.Summary)
	}
	for i := range benches {
		b := &benches[i]
		_, _ = fmt.Fprintf(h, "b:%d:%s:%s:%g:%s\n", b.ID, b.Suite, b.Metric, b.Value, b.Status)
	}
	return hex.EncodeToString(h.Sum(nil))
}
