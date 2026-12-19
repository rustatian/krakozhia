package api

import "github.com/rustatian/krakozhia/internal/store"

// Live agent presence states exposed over review SSE streams.
const (
	AgentStatusListening = "listening"
	AgentStatusReplying  = "replying"
	AgentStatusOffline   = "offline"
)

// ReviewEvent represents one live review lifecycle or comment event streamed over SSE.
type ReviewEvent struct {
	Event             string                   `json:"event"`
	ReviewID          string                   `json:"review_id"`
	Revision          int                      `json:"revision,omitzero"`
	Status            string                   `json:"status,omitempty"`
	AuditID           string                   `json:"audit_id,omitempty"`
	AuditStatus       string                   `json:"audit_status,omitempty"`
	FindingID         int64                    `json:"finding_id,omitzero"`
	Comment           *store.ReviewComment     `json:"comment,omitzero"`
	FileID            int64                    `json:"file_id,omitzero"`
	Viewed            *bool                    `json:"viewed,omitzero"`
	AgentStatus       string                   `json:"agent_status,omitempty"`
	Watchers          int                      `json:"watchers,omitzero"`
	ReplyingCommentID int64                    `json:"replying_comment_id,omitzero"`
	AfterComment      int64                    `json:"next_after_comment,omitzero"`
	AuditDetail       *store.ReviewAuditDetail `json:"-"`
	ReviewSummary     *store.ReviewSummary     `json:"-"`
}

// CreateReviewRequest uploads a new pre-push review snapshot and Revision 1.
type CreateReviewRequest struct {
	Project        string                  `json:"project"`
	RepoFullName   string                  `json:"repo_full_name,omitempty"`
	Title          string                  `json:"title"`
	Branch         string                  `json:"branch,omitempty"`
	BaseRef        string                  `json:"base_ref,omitempty"`
	BaseSHA        string                  `json:"base_sha,omitempty"`
	HeadSHA        string                  `json:"head_sha,omitempty"`
	DesignDocID    string                  `json:"design_doc_id,omitempty"`
	SnapshotOrigin string                  `json:"snapshot_origin,omitempty"`
	SourceAgent    string                  `json:"source_agent,omitempty"`
	Files          []store.ReviewFileInput `json:"files"`
}

// AddReviewRevisionRequest uploads a new revision snapshot under an existing review.
type AddReviewRevisionRequest struct {
	RepoFullName   string                  `json:"repo_full_name,omitempty"`
	Title          string                  `json:"title,omitempty"`
	HeadSHA        string                  `json:"head_sha,omitempty"`
	DesignDocID    string                  `json:"design_doc_id,omitempty"`
	SnapshotOrigin string                  `json:"snapshot_origin,omitempty"`
	SourceAgent    string                  `json:"source_agent,omitempty"`
	Files          []store.ReviewFileInput `json:"files"`
}

// SyncReviewResponse reports the outcome of syncing a review with its remote GitHub branch.
type SyncReviewResponse struct {
	ReviewID    string `json:"review_id"`
	Revision    int    `json:"revision"`
	HeadSHA     string `json:"head_sha"`
	BaseSHA     string `json:"base_sha"`
	Status      string `json:"status"`
	Synced      bool   `json:"synced"`
	UpToDate    bool   `json:"up_to_date"`
	CommitCount int    `json:"commit_count"`
	Message     string `json:"message"`
	URL         string `json:"url"`
}

// CreateReviewResponse returns the stored review metadata, clickable URL, and hunk manifest.
type CreateReviewResponse struct {
	ReviewID string                     `json:"review_id"`
	Project  string                     `json:"project"`
	Revision int                        `json:"revision"`
	Status   string                     `json:"status"`
	URL      string                     `json:"url"`
	Files    []store.ReviewFileManifest `json:"files"`
}

// ReviewSummaryResponse extends store.ReviewSummary with the review's clickable URL.
type ReviewSummaryResponse struct {
	URL string `json:"url"`
	store.ReviewSummary
}

// SaveReviewNotesRequest attaches agent summary, step summary, verified tests, reading order, and WHY notes.
type SaveReviewNotesRequest struct {
	ReviewID       string                     `json:"review_id"`
	Revision       int                        `json:"revision,omitzero"`
	Title          string                     `json:"title,omitempty"`
	DesignDocID    string                     `json:"design_doc_id,omitempty" jsonschema:"Optional krakozhia document ID (for example rapira/issue-365-kv-plugin-design) to render directly in the Overview tab across all revisions without duplicating Markdown. Omit to preserve an already linked design document."`
	SummaryMD      string                     `json:"summary_md" jsonschema:"Structured technical design overview of the full branch diff (Base -> HEAD) with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams. When design_doc_id is linked, summary_md serves as a concise implementation summary alongside the rendered design document."`
	StepSummaryMD  string                     `json:"step_summary_md,omitempty" jsonschema:"Concise Markdown explanation of changes in this step (Rev N-1 -> Rev N) and their reason. Required for revision 2 and later. Revision compare views display it."`
	Tests          []store.ReviewTestEntry    `json:"tests,omitempty"`
	ReadingOrder   []string                   `json:"reading_order"`
	Diagram        *store.ReviewDiagram       `json:"diagram,omitzero"`
	DiagramMermaid string                     `json:"diagram_mermaid,omitempty"`
	SourceAgent    string                     `json:"source_agent,omitempty"`
	WhyNotes       []store.ReviewWhyNoteInput `json:"why_notes,omitempty"`
}

// SaveReviewNotesResponse returns the promoted review URL and hunk coverage report.
type SaveReviewNotesResponse struct {
	ReviewID string               `json:"review_id"`
	Revision int                  `json:"revision"`
	Status   string               `json:"status"`
	URL      string               `json:"url"`
	Coverage store.ReviewCoverage `json:"coverage"`
}

// ReviewDetailResponse returns a complete review revision payload along with its clickable URL.
type ReviewDetailResponse struct {
	URL              string `json:"url"`
	AuditWorkflowURL string `json:"audit_workflow_url,omitempty"`
	store.ReviewDetail
}

// MCPReviewFileStats summarizes one file in a compact get_review MCP response without raw file contents.
type MCPReviewFileStats struct {
	ID            int64            `json:"id"`
	Path          string           `json:"path"`
	OldPath       string           `json:"old_path,omitempty"`
	ChangeType    string           `json:"change_type"`
	Language      string           `json:"language,omitempty"`
	AddedLines    int              `json:"added_lines"`
	DeletedLines  int              `json:"deleted_lines"`
	OmittedReason string           `json:"omitted_reason,omitempty"`
	Viewed        bool             `json:"viewed"`
	Hunks         []store.DiffHunk `json:"hunks"`
}

// MCPGetReviewResponse returns review metadata, summary, file stats, WHY notes, and comments for MCP callers.
type MCPGetReviewResponse struct {
	URL       string                      `json:"url"`
	Review    store.Review                `json:"review"`
	Revisions []store.ReviewRevisionInfo  `json:"revisions"`
	Revision  store.ReviewRevision        `json:"revision"`
	Files     []MCPReviewFileStats        `json:"files"`
	WhyNotes  []store.ReviewWhyNote       `json:"why_notes"`
	Comments  []store.ReviewCommentThread `json:"comments"`
}

// BrowserFileViewedRequest updates a review file's viewed flag from the diff island.
type BrowserFileViewedRequest struct {
	Viewed bool `json:"viewed"`
}

// ReviewCompareFileResponse returns the before/after snapshots for one file compared between two revisions.
type ReviewCompareFileResponse struct {
	Path          string `json:"path"`
	OldPath       string `json:"old_path,omitempty"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	BeforeContent string `json:"before_content"`
	AfterContent  string `json:"after_content"`
	OmittedReason string `json:"omitted_reason,omitempty"`
	Unchanged     bool   `json:"unchanged,omitzero"`
}
