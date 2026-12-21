package api

import "github.com/rustatian/krakozhia/internal/store"

// Live tutorial worker presence states exposed over tutorial event streams.
const (
	WorkerStatusOnline   = "online"
	WorkerStatusReplying = "replying"
	WorkerStatusOffline  = "offline"
)

// TutorialEvent represents one live tutorial lifecycle, progress, step completion, or Q&A event.
type TutorialEvent struct {
	Event             string                 `json:"event"`
	TutorialID        string                 `json:"tutorial_id"`
	ReviewID          *string                `json:"review_id,omitzero"`
	Project           string                 `json:"project,omitempty"`
	Status            string                 `json:"status,omitempty"`
	StatusMessage     string                 `json:"status_message,omitempty"`
	ErrorMessage      string                 `json:"error_message,omitempty"`
	StepIndex         *int                   `json:"step_index,omitzero"`
	Completed         *bool                  `json:"completed,omitzero"`
	Comment           *store.TutorialComment `json:"comment,omitzero"`
	WorkerStatus      string                 `json:"worker_status,omitempty"`
	Workers           int                    `json:"workers,omitzero"`
	ReplyingCommentID int64                  `json:"replying_comment_id,omitzero"`
	AfterComment      int64                  `json:"next_after_comment,omitzero"`
	TutorialSummary   *store.TutorialSummary `json:"-"`
}

// TutorialSummaryResponse extends store.TutorialSummary with its clickable URL.
type TutorialSummaryResponse struct {
	URL string `json:"url"`
	store.TutorialSummary
}

// TutorialDetailResponse returns a complete tutorial along with its clickable URL.
type TutorialDetailResponse struct {
	URL string `json:"url"`
	store.TutorialDetail
}

// TutorialStepFilesResponse returns the file snapshots for a single tutorial step.
type TutorialStepFilesResponse struct {
	TutorialID string               `json:"tutorial_id"`
	StepIndex  int                  `json:"step_index"`
	Files      []store.TutorialFile `json:"files"`
}

// PushTutorialStepsResponse returns the uploaded step manifests and tutorial URL.
type PushTutorialStepsResponse struct {
	TutorialID string                       `json:"tutorial_id"`
	URL        string                       `json:"url"`
	Steps      []store.TutorialStepManifest `json:"steps"`
}

// ClaimTutorialRequest claims a queued or stale-generating tutorial for a worker.
type ClaimTutorialRequest struct {
	WorkerID          string `json:"worker_id"`
	StaleAfterSeconds int    `json:"stale_after_seconds,omitzero"`
}

// ClaimTutorialResponse reports whether the caller acquired the tutorial lease.
type ClaimTutorialResponse struct {
	Claimed  bool           `json:"claimed"`
	Tutorial store.Tutorial `json:"tutorial"`
}

// HeartbeatTutorialRequest refreshes a worker's active lease on a tutorial.
type HeartbeatTutorialRequest struct {
	WorkerID             string `json:"worker_id"`
	ClaimToken           string `json:"claim_token,omitempty"`
	StatusMessage        string `json:"status_message,omitempty"`
	SourceConversationID string `json:"source_conversation_id,omitempty"`
}

// UpdateTutorialStatusRequest updates a tutorial's generation stage, error, or conversation ID.
type UpdateTutorialStatusRequest struct {
	TutorialID           string `json:"tutorial_id"`
	Status               string `json:"status"`
	StatusMessage        string `json:"status_message,omitempty"`
	ErrorMessage         string `json:"error_message,omitempty"`
	SourceConversationID string `json:"source_conversation_id,omitempty"`
	ClaimToken           string `json:"claim_token,omitempty"`
}

// SaveTutorialNotesResponse returns the promoted tutorial URL and counts.
type SaveTutorialNotesResponse struct {
	TutorialID   string `json:"tutorial_id"`
	Status       string `json:"status"`
	URL          string `json:"url"`
	StepCount    int    `json:"step_count"`
	SectionCount int    `json:"section_count"`
	NoteCount    int    `json:"note_count"`
}

// MCPTutorialStepStats summarizes one step in a compact get_tutorial response without raw file contents.
type MCPTutorialStepStats struct {
	StepIndex int                          `json:"step_index"`
	Title     string                       `json:"title"`
	SummaryMD string                       `json:"summary_md,omitempty"`
	CommitSHA string                       `json:"commit_sha,omitempty"`
	Completed bool                         `json:"completed"`
	Sections  []store.TutorialSection      `json:"sections,omitempty"`
	Checks    []store.TutorialCheck        `json:"checks,omitempty"`
	Files     []store.TutorialFileManifest `json:"files,omitempty"`
}

// MCPGetTutorialResponse returns tutorial metadata, overview, scope, step stats, notes, and comments.
type MCPGetTutorialResponse struct {
	URL      string                        `json:"url"`
	Tutorial store.Tutorial                `json:"tutorial"`
	Steps    []MCPTutorialStepStats        `json:"steps"`
	Notes    []store.TutorialNote          `json:"notes"`
	Comments []store.TutorialCommentThread `json:"comments"`
}

// TutorialContextResponse bundles global instructions, scoped learnings, and lens-filtered skills for tutorial workers.
type TutorialContextResponse struct {
	GlobalInstructions *store.GlobalInstructions `json:"global_instructions,omitempty"`
	Learnings          []store.Learning          `json:"learnings"`
	ReviewSkills       []store.ReviewSkill       `json:"review_skills"`
}
