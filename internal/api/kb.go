// Package api defines the HTTP and SSE wire request and response types shared by Krakozhia servers, clients, and workers.
package api

import (
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

// SearchRequest configures a hybrid search over documents, notes, GitHub items, learnings, and resources.
type SearchRequest struct {
	Form               string `json:"form,omitempty"`
	Query              string `json:"query"`
	Kind               string `json:"kind,omitempty"`
	Project            string `json:"project,omitempty"`
	ExcludeNoteProject string `json:"exclude_note_project,omitempty"`
	Type               string `json:"type,omitempty"`
	Tag                string `json:"tag,omitempty"`
	State              string `json:"state,omitempty"`
	Limit              int    `json:"limit,omitzero"`
	DedupeDocs         bool   `json:"dedupe_docs,omitzero"`
	Rerank             bool   `json:"rerank,omitzero"`
}

// SearchResponse returns ranked hits and step latencies.
type SearchResponse struct {
	Hits     []store.SearchHit `json:"hits"`
	EmbedMs  float64           `json:"embed_ms"`
	QueryMs  float64           `json:"query_ms"`
	RerankMs float64           `json:"rerank_ms"`
	Degraded bool              `json:"degraded"`
}

// SaveDocumentRequest specifies a document save payload.
type SaveDocumentRequest struct {
	Project          string `json:"project"`
	Name             string `json:"name"`
	DocType          string `json:"doc_type"`
	Title            string `json:"title,omitempty"`
	Content          string `json:"content"`
	SourceAgent      string `json:"source_agent,omitempty"`
	ExpectedRevision *int   `json:"expected_revision,omitzero" jsonschema:"Optional optimistic concurrency check: 0 requires a new document, N requires current_revision == N"`
}

// GetDocumentResponse wraps either a full document or a single section chunk.
type GetDocumentResponse struct {
	Kind     string          `json:"kind"`
	Document *store.Document `json:"document,omitzero"`
	Chunk    *store.Chunk    `json:"chunk,omitzero"`
}

// SaveNoteRequest specifies one memory note upsert payload.
type SaveNoteRequest struct {
	ID          string     `json:"id"`
	Project     string     `json:"project"`
	NoteType    string     `json:"note_type"`
	Name        string     `json:"name"`
	Description string     `json:"description"`
	Content     string     `json:"content"`
	SourceAgent string     `json:"source_agent,omitempty"`
	UpdatedAt   *time.Time `json:"updated_at,omitzero"`
}

// SyncNotesRequest batches note upserts and deletions.
type SyncNotesRequest struct {
	Notes     []SaveNoteRequest `json:"notes"`
	DeleteIDs []string          `json:"delete_ids"`
}

// SyncNotesResponse reports batch upsert and delete counts.
type SyncNotesResponse struct {
	Written int      `json:"written"`
	Deleted int      `json:"deleted"`
	Errors  []string `json:"errors,omitempty"`
}

// SaveGlobalInstructionsRequest specifies a global instructions upload payload.
type SaveGlobalInstructionsRequest struct {
	ContentMD   string `json:"content_md"`
	SourceAgent string `json:"source_agent,omitempty"`
}

// SaveLearningRequest specifies a learning upsert payload.
type SaveLearningRequest struct {
	ID          string               `json:"id"`
	Project     string               `json:"project,omitempty"`
	Languages   []string             `json:"languages,omitempty"`
	Category    string               `json:"category"`
	Title       string               `json:"title"`
	Content     string               `json:"content"`
	Evidence    string               `json:"evidence,omitempty"`
	Status      store.LearningStatus `json:"status,omitempty"`
	SourceAgent string               `json:"source_agent,omitempty"`
	CreateOnly  bool                 `json:"create_only,omitzero"`
}

// SaveLearningResponse wraps a persisted learning with an optional length or overlap warning.
type SaveLearningResponse struct {
	store.Learning
	Warning string                     `json:"warning,omitempty"`
	Similar []store.SimilarLearningRef `json:"similar,omitempty"`
}

// UpdateLearningStatusRequest specifies a learning status transition payload.
type UpdateLearningStatusRequest struct {
	ID     string               `json:"id"`
	Status store.LearningStatus `json:"status"`
}

// UpdateLearningProjectRequest specifies a learning project reassignment payload.
type UpdateLearningProjectRequest struct {
	ID      string `json:"id"`
	Project string `json:"project"`
}

// UpdateLearningLanguagesRequest specifies a learning languages reassignment payload.
type UpdateLearningLanguagesRequest struct {
	ID        string   `json:"id"`
	Languages []string `json:"languages"`
}

// MergeLearningsRequest specifies a candidate-to-candidate learning merge payload.
type MergeLearningsRequest struct {
	SourceID string `json:"source_id"`
	TargetID string `json:"target_id"`
}

// SaveResourceRequest specifies a curated reading resource upsert payload.
type SaveResourceRequest struct {
	ID          string   `json:"id" jsonschema:"Unique resource slug without whitespace or slashes (for example rust-perf-book-benchmarking)"`
	Project     string   `json:"project,omitempty" jsonschema:"Optional project name for repo-specific resources; omit or pass general for resources active across all projects"`
	Languages   []string `json:"languages,omitempty" jsonschema:"Optional programming languages this resource applies to (for example [\"rust\"] or [\"go\"]); omit for language-agnostic references"`
	Topics      []string `json:"topics,omitempty" jsonschema:"Optional topic slugs (for example [\"benchmarking\", \"performance\"])"`
	Title       string   `json:"title" jsonschema:"Short human-readable title of the resource"`
	URL         string   `json:"url" jsonschema:"Authoritative http or https URL to read"`
	WhenToRead  string   `json:"when_to_read" jsonschema:"Concise trigger describing when an agent should open and read this resource"`
	Notes       string   `json:"notes,omitempty" jsonschema:"Optional short takeaways, caveats, or section anchors"`
	SourceAgent string   `json:"source_agent,omitempty" jsonschema:"Agent name writing the resource"`
}

// IngestChatsRequest submits a batch of redacted chat excerpts for async learning extraction.
type IngestChatsRequest struct {
	Chats        []store.IngestChatInput  `json:"chats"`
	ProjectRepos []store.ProjectRepoInput `json:"project_repos,omitempty"`
}

// IngestChatsResponse reports batch chat ingestion counts.
type IngestChatsResponse struct {
	Queued    int      `json:"queued"`
	Unchanged int      `json:"unchanged"`
	Errors    []string `json:"errors,omitempty"`
}

// SetProjectAliasRequest binds an alias project name to a canonical project name.
type SetProjectAliasRequest struct {
	Alias     string `json:"alias"`
	Canonical string `json:"canonical"`
}

// MergeProjectRequest merges all records from From into canonical project To.
type MergeProjectRequest struct {
	From string `json:"from"`
	To   string `json:"to"`
}

// BenchmarksResponse wraps benchmark query and comparison results.
type BenchmarksResponse struct {
	Benchmarks []store.Benchmark `json:"benchmarks"`
}
