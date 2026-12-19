package api

// ReembedTarget identifies a vector table eligible for embedding backfill.
type ReembedTarget string

const (
	ReembedTargetChunks    ReembedTarget = "chunks"
	ReembedTargetNotes     ReembedTarget = "notes"
	ReembedTargetGitHub    ReembedTarget = "github"
	ReembedTargetLearnings ReembedTarget = "learnings"
	ReembedTargetResources ReembedTarget = "resources"
)

// ReembedRequest configures an embedding backfill operation.
// When Target is empty, all five vector tables are re-embedded to completion in one call.
// When Target is set, one cursor page of up to BatchSize rows is processed starting after AfterID.
type ReembedRequest struct {
	Target    ReembedTarget `json:"target,omitempty"`
	AfterID   string        `json:"after_id,omitempty"`
	BatchSize int           `json:"batch_size,omitzero"`
}

// ReembedTableResult reports backfill counts for one table or page.
type ReembedTableResult struct {
	Target      ReembedTarget `json:"target"`
	Processed   int           `json:"processed"`
	Updated     int           `json:"updated"`
	NextAfterID string        `json:"next_after_id,omitempty"`
	Done        bool          `json:"done"`
}

// ReembedResponse reports the outcome of an embedding backfill operation.
type ReembedResponse struct {
	Results          []ReembedTableResult `json:"results"`
	GlobalRulesReset bool                 `json:"global_rules_reset"`
}
