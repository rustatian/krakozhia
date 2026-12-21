package store

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
)

// Tutorial lifecycle, step visual, note category, callout, and comment constants.
const (
	TutorialStatusRequested  = "requested"
	TutorialStatusGenerating = "generating"
	TutorialStatusReady      = "ready"
	TutorialStatusFailed     = "failed"
	TutorialStatusCancelled  = "cancelled"

	TutorialNoteCategoryWhy       = "why"
	TutorialNoteCategoryInvariant = "invariant"
	TutorialNoteCategoryGotcha    = "gotcha"
	TutorialNoteCategorySkipRisk  = "skip_risk"

	TutorialCommentSideFile    = "file"
	TutorialCommentSideBefore  = "before"
	TutorialCommentSideAfter   = "after"
	TutorialCommentSideGeneral = "general"

	TutorialVisualKindDiagram    = "diagram"
	TutorialVisualKindComparison = "comparison"
	TutorialVisualKindExplorer   = "explorer"

	TutorialExplorerModeLayout  = "layout"
	TutorialExplorerModeMatrix  = "matrix"
	TutorialExplorerModePresets = "presets"

	TutorialCalloutKindBreaksIfSkipped = "breaks_if_skipped"
	TutorialCalloutKindInvariant       = "invariant"
	TutorialCalloutKindGotcha          = "gotcha"
	TutorialCalloutKindTip             = "tip"

	manualWorkerID            = "manual"
	defaultTutorialClaimStale = 5 * time.Minute
	defaultTutorialListLimit  = 50
	maxTutorialListLimit      = 200
	maxTutorialVisualsPerStep = 8
	maxTutorialCards          = 8
	maxTutorialExplorerItems  = 32
	maxTutorialSources        = 64
	tutorialColumns           = `id, review_id, project, title, subtitle, language, focus_prompt, status, status_message, error_message, overview_md, scope_json, diagram_json, sources_json, source_agent, source_conversation_id, worker_id, claim_token, heartbeat_at, created_at, updated_at`
)

// Tutorial holds top-level metadata and overview fields for an interactive standalone tutorial.
type Tutorial struct {
	ID                   string                `json:"id"`
	ReviewID             *string               `json:"review_id,omitzero"`
	Project              string                `json:"project"`
	Title                string                `json:"title"`
	Subtitle             string                `json:"subtitle,omitempty"`
	Language             string                `json:"language,omitempty"`
	FocusPrompt          string                `json:"focus_prompt,omitempty"`
	Status               string                `json:"status"`
	StatusMessage        string                `json:"status_message,omitempty"`
	ErrorMessage         string                `json:"error_message,omitempty"`
	OverviewMD           string                `json:"overview_md,omitempty"`
	Scope                TutorialScope         `json:"scope,omitzero"`
	Diagram              *ReviewDiagram        `json:"diagram,omitzero"`
	Sources              []TutorialSourceGroup `json:"sources,omitempty"`
	SourceAgent          string                `json:"source_agent,omitempty"`
	SourceConversationID string                `json:"source_conversation_id,omitempty"`
	WorkerID             string                `json:"worker_id,omitempty"`
	ClaimToken           string                `json:"claim_token,omitempty"`
	HeartbeatAt          *time.Time            `json:"heartbeat_at,omitzero"`
	CreatedAt            time.Time             `json:"created_at"`
	UpdatedAt            time.Time             `json:"updated_at"`
}

// TutorialSummary extends Tutorial with aggregate progress and open question counts.
type TutorialSummary struct {
	Tutorial
	StepCount          int `json:"step_count"`
	CompletedStepCount int `json:"completed_step_count"`
	OpenCommentCount   int `json:"open_comment_count"`
}

// TutorialScopeItem describes one core mechanism implemented standalone in the tutorial.
type TutorialScopeItem struct {
	Title   string   `json:"title"`
	Summary string   `json:"summary"`
	Files   []string `json:"files,omitempty"`
}

// TutorialOmittedItem describes one production concern omitted from the tutorial with an optional PR link.
type TutorialOmittedItem struct {
	Title           string `json:"title"`
	Reason          string `json:"reason"`
	ReviewFilePath  string `json:"review_file_path,omitempty"`
	ReviewStartLine int    `json:"review_start_line,omitzero"`
	ReviewEndLine   int    `json:"review_end_line,omitzero"`
	Snippet         string `json:"snippet,omitempty"`
}

// TutorialScope captures the 20-30% standalone learning scope relative to the source PR.
type TutorialScope struct {
	Included []TutorialScopeItem   `json:"included,omitempty"`
	Omitted  []TutorialOmittedItem `json:"omitted,omitempty"`
}

// TutorialSourceLink describes one verified external documentation link.
type TutorialSourceLink struct {
	Title string `json:"title"`
	URL   string `json:"url"`
	Note  string `json:"note,omitempty"`
}

// TutorialSourceGroup groups verified external documentation links by category.
type TutorialSourceGroup struct {
	Group string               `json:"group"`
	Links []TutorialSourceLink `json:"links"`
}

// TutorialComparisonCard represents one option card inside a declarative comparison visual block.
type TutorialComparisonCard struct {
	Title   string   `json:"title"`
	Tone    string   `json:"tone,omitempty"`
	Summary string   `json:"summary"`
	Points  []string `json:"points,omitempty"`
}

// TutorialExplorerItem represents one selectable region, operation, or preset inside an explorer block.
type TutorialExplorerItem struct {
	ID       string   `json:"id"`
	Label    string   `json:"label"`
	Meta     string   `json:"meta,omitempty"`
	Tone     string   `json:"tone,omitempty"`
	DetailMD string   `json:"detail_md"`
	Steps    []string `json:"steps,omitempty"`
}

// TutorialExplorer models a declarative interactive layout, matrix, or preset trace explorer.
type TutorialExplorer struct {
	Mode   string                 `json:"mode"`
	Prompt string                 `json:"prompt,omitempty"`
	Items  []TutorialExplorerItem `json:"items"`
}

// TutorialVisual holds one declarative visual aid attached to a tutorial step.
type TutorialVisual struct {
	Kind     string                   `json:"kind"`
	Title    string                   `json:"title,omitempty"`
	Subtitle string                   `json:"subtitle,omitempty"`
	Diagram  *ReviewDiagram           `json:"diagram,omitzero"`
	Cards    []TutorialComparisonCard `json:"cards,omitempty"`
	Explorer *TutorialExplorer        `json:"explorer,omitzero"`
}

// TutorialCallout highlights an invariant, pitfall, or skip risk inside a tutorial sub-step.
type TutorialCallout struct {
	Kind   string `json:"kind"`
	Title  string `json:"title"`
	BodyMD string `json:"body_md"`
}

// TutorialSection defines one numbered sub-step anchored to a line range in a step commit.
type TutorialSection struct {
	ID        string            `json:"id"`
	Title     string            `json:"title"`
	FilePath  string            `json:"file_path,omitempty"`
	StartLine int               `json:"start_line,omitzero"`
	EndLine   int               `json:"end_line,omitzero"`
	IntroMD   string            `json:"intro_md,omitempty"`
	AfterMD   string            `json:"after_md,omitempty"`
	HintMD    string            `json:"hint_md,omitempty"`
	Command   string            `json:"command,omitempty"`
	Callouts  []TutorialCallout `json:"callouts,omitempty"`
}

// TutorialCheck records one verified build or test check command run during step authoring.
type TutorialCheck struct {
	Command       string `json:"command"`
	Passed        bool   `json:"passed"`
	OutputExcerpt string `json:"output_excerpt,omitempty"`
}

// TutorialStep holds one major commit-backed step of a tutorial.
type TutorialStep struct {
	ID         int64             `json:"id"`
	TutorialID string            `json:"tutorial_id"`
	StepIndex  int               `json:"step_index"`
	Title      string            `json:"title"`
	SummaryMD  string            `json:"summary_md,omitempty"`
	CommitSHA  string            `json:"commit_sha,omitempty"`
	Completed  bool              `json:"completed"`
	Visuals    []TutorialVisual  `json:"visuals,omitempty"`
	Sections   []TutorialSection `json:"sections,omitempty"`
	Checks     []TutorialCheck   `json:"checks,omitempty"`
	CreatedAt  time.Time         `json:"created_at"`
}

// TutorialFile holds diff and snapshot contents for one file in one tutorial step.
type TutorialFile struct {
	ID            int64  `json:"id"`
	TutorialID    string `json:"tutorial_id"`
	StepIndex     int    `json:"step_index"`
	Path          string `json:"path"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	AddedLines    int    `json:"added_lines"`
	DeletedLines  int    `json:"deleted_lines"`
	BeforeContent string `json:"before_content"`
	AfterContent  string `json:"after_content"`
	UnifiedDiff   string `json:"unified_diff"`
}

// TutorialNote holds one line-anchored rationale, invariant, gotcha, or skip-risk card.
type TutorialNote struct {
	ID         int64                 `json:"id"`
	TutorialID string                `json:"tutorial_id"`
	StepIndex  int                   `json:"step_index"`
	FilePath   string                `json:"file_path"`
	StartLine  int                   `json:"start_line"`
	EndLine    int                   `json:"end_line"`
	OrderIndex int                   `json:"order_index"`
	Category   string                `json:"category"`
	BodyMD     string                `json:"body_md"`
	References []ReviewCodeReference `json:"references,omitempty"`
	CreatedAt  time.Time             `json:"created_at"`
}

// TutorialComment represents one root question thread or single-level reply inside a tutorial.
type TutorialComment struct {
	ID          int64                 `json:"id"`
	TutorialID  string                `json:"tutorial_id"`
	StepIndex   int                   `json:"step_index"`
	ParentID    *int64                `json:"parent_id,omitzero"`
	FilePath    string                `json:"file_path,omitempty"`
	Side        string                `json:"side"`
	StartLine   int                   `json:"start_line,omitzero"`
	EndLine     int                   `json:"end_line,omitzero"`
	CodeSnippet string                `json:"code_snippet,omitempty"`
	Author      string                `json:"author"`
	Body        string                `json:"body"`
	Status      string                `json:"status"`
	References  []ReviewCodeReference `json:"references,omitempty"`
	CreatedAt   time.Time             `json:"created_at"`
	UpdatedAt   time.Time             `json:"updated_at"`
}

// TutorialCommentThread bundles one root question and its ordered replies.
type TutorialCommentThread struct {
	Root    TutorialComment   `json:"root"`
	Replies []TutorialComment `json:"replies"`
}

// TutorialDetail aggregates a complete tutorial with steps, files, notes, and comment threads.
type TutorialDetail struct {
	Tutorial Tutorial                `json:"tutorial"`
	Steps    []TutorialStep          `json:"steps"`
	Files    []TutorialFile          `json:"files"`
	Notes    []TutorialNote          `json:"notes"`
	Comments []TutorialCommentThread `json:"comments"`
}

// CreateTutorialInput configures a standalone or review-linked tutorial shell.
type CreateTutorialInput struct {
	Project     string  `json:"project"`
	ReviewID    *string `json:"review_id,omitzero"`
	Title       string  `json:"title"`
	Subtitle    string  `json:"subtitle,omitempty"`
	Language    string  `json:"language,omitempty"`
	FocusPrompt string  `json:"focus_prompt,omitempty"`
	SourceAgent string  `json:"source_agent,omitempty"`
	Manual      bool    `json:"manual,omitzero"`
}

// TutorialStepFileInput supplies one file snapshot inside an uploaded tutorial step.
type TutorialStepFileInput struct {
	Path          string `json:"path"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	AddedLines    int    `json:"added_lines,omitzero"`
	DeletedLines  int    `json:"deleted_lines,omitzero"`
	BeforeContent string `json:"before_content"`
	AfterContent  string `json:"after_content"`
	UnifiedDiff   string `json:"unified_diff"`
}

// TutorialStepUploadInput supplies one git-commit step snapshot uploaded by krakozhia tutorial push.
type TutorialStepUploadInput struct {
	StepIndex int                     `json:"step_index"`
	Title     string                  `json:"title,omitempty"`
	CommitSHA string                  `json:"commit_sha,omitempty"`
	Files     []TutorialStepFileInput `json:"files"`
}

// TutorialFileManifest summarizes one uploaded step file with its exact 1-based line count.
type TutorialFileManifest struct {
	Path         string `json:"path"`
	ChangeType   string `json:"change_type"`
	Language     string `json:"language,omitempty"`
	LineCount    int    `json:"line_count"`
	AddedLines   int    `json:"added_lines"`
	DeletedLines int    `json:"deleted_lines"`
}

// TutorialStepManifest summarizes one uploaded step returned to the authoring agent.
type TutorialStepManifest struct {
	StepIndex int                    `json:"step_index"`
	Title     string                 `json:"title,omitempty"`
	CommitSHA string                 `json:"commit_sha,omitempty"`
	Files     []TutorialFileManifest `json:"files"`
}

// SaveTutorialNotesStepInput attaches narrative structure, visuals, and checks to one step.
type SaveTutorialNotesStepInput struct {
	StepIndex int               `json:"step_index"`
	Title     string            `json:"title" jsonschema:"Step heading"`
	SummaryMD string            `json:"summary_md,omitempty" jsonschema:"Step summary Markdown"`
	Visuals   []TutorialVisual  `json:"visuals,omitempty" jsonschema:"Optional declarative diagram, comparison cards, or explorer blocks"`
	Sections  []TutorialSection `json:"sections,omitempty" jsonschema:"Ordered sub-steps referencing line ranges in this step"`
	Checks    []TutorialCheck   `json:"checks,omitempty" jsonschema:"Verified build and test commands run for this step"`
}

// TutorialNoteInput attaches one line-anchored explanation card inside a step.
type TutorialNoteInput struct {
	StepIndex  int                   `json:"step_index" jsonschema:"0-based step index"`
	FilePath   string                `json:"file_path" jsonschema:"Repository-relative path inside the tutorial step"`
	StartLine  int                   `json:"start_line" jsonschema:"1-based starting line number"`
	EndLine    int                   `json:"end_line" jsonschema:"1-based ending line number"`
	OrderIndex int                   `json:"order_index,omitzero" jsonschema:"Display order within the step"`
	Category   string                `json:"category,omitempty" jsonschema:"Note category: why (default), invariant, gotcha, or skip_risk"`
	BodyMD     string                `json:"body_md" jsonschema:"Markdown explanation"`
	References []ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional expandable references back to the source PR or external files"`
}

// SaveTutorialNotesInput attaches overview, scope, sources, step prose, and inline notes to promote a tutorial to ready.
type SaveTutorialNotesInput struct {
	TutorialID  string                       `json:"tutorial_id" jsonschema:"Tutorial ID (tut_...)"`
	ClaimToken  string                       `json:"claim_token,omitempty" jsonschema:"Worker lease claim token required when publishing a claimed tutorial"`
	Title       string                       `json:"title,omitempty" jsonschema:"Optional updated tutorial title"`
	Subtitle    string                       `json:"subtitle,omitempty" jsonschema:"Optional concise subtitle"`
	Language    string                       `json:"language,omitempty" jsonschema:"Primary programming language(s)"`
	OverviewMD  string                       `json:"overview_md" jsonschema:"Overview Markdown framing the problem and standalone implementation"`
	Scope       *TutorialScope               `json:"scope,omitzero" jsonschema:"20-30% scope budget listing implemented mechanisms and omitted production concerns"`
	Diagram     *ReviewDiagram               `json:"diagram,omitzero" jsonschema:"Optional top-level architecture diagram"`
	Sources     []TutorialSourceGroup        `json:"sources,omitempty" jsonschema:"Grouped verified external documentation URLs"`
	SourceAgent string                       `json:"source_agent,omitempty" jsonschema:"Agent writing the tutorial notes"`
	Steps       []SaveTutorialNotesStepInput `json:"steps" jsonschema:"Step metadata, visuals, sub-steps, and verification checks"`
	Notes       []TutorialNoteInput          `json:"notes,omitempty" jsonschema:"Line-anchored inline explanation cards"`
}

// SaveTutorialNotesResult reports the promoted tutorial state and counts.
type SaveTutorialNotesResult struct {
	ID           string `json:"id"`
	Status       string `json:"status"`
	StepCount    int    `json:"step_count"`
	SectionCount int    `json:"section_count"`
	NoteCount    int    `json:"note_count"`
}

// TutorialFilter restricts tutorial list queries.
type TutorialFilter struct {
	Project    string
	ReviewID   string
	Status     string
	ActiveOnly bool
	Limit      int
}

// AddTutorialCommentInput adds a human or agent comment or reply on a tutorial.
type AddTutorialCommentInput struct {
	TutorialID      string
	StepIndex       int
	ParentID        *int64
	FilePath        string
	Side            string
	StartLine       int
	EndLine         int
	CodeSnippet     string
	Author          string
	Body            string
	References      []ReviewCodeReference
	SetParentStatus string
}

// TutorialCommentFilter restricts tutorial comment queries.
type TutorialCommentFilter struct {
	TutorialID string
	StepIndex  *int
	Status     string
}

// ValidateTutorialExternalURL verifies that raw uses an http or https URL with a non-empty host.
func ValidateTutorialExternalURL(raw string) (string, error) {
	return NormalizeResourceURL(raw)
}

// CreateTutorial creates a new standalone or review-linked tutorial shell.
func (s *Store) CreateTutorial(ctx context.Context, in *CreateTutorialInput) (Tutorial, error) {
	if in == nil {
		return Tutorial{}, fmt.Errorf("%w: tutorial input is required", ErrInvalidInput)
	}
	project, err := ValidateProjectName(in.Project)
	if err != nil {
		return Tutorial{}, err
	}
	title, err := cleanTutorialText("title", in.Title, true)
	if err != nil {
		return Tutorial{}, err
	}
	subtitle, err := cleanTutorialText("subtitle", in.Subtitle, false)
	if err != nil {
		return Tutorial{}, err
	}
	language, err := cleanTutorialText("language", in.Language, false)
	if err != nil {
		return Tutorial{}, err
	}
	focusPrompt, err := cleanTutorialText("focus_prompt", in.FocusPrompt, false)
	if err != nil {
		return Tutorial{}, err
	}
	sourceAgent, err := cleanTutorialText("source_agent", in.SourceAgent, false)
	if err != nil {
		return Tutorial{}, err
	}

	var reviewID *string
	if in.ReviewID != nil {
		trimmed := strings.TrimSpace(*in.ReviewID)
		if trimmed != "" {
			reviewID = &trimmed
		}
	}

	tutorialID, err := generatePrefixedID("tut_")
	if err != nil {
		return Tutorial{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Tutorial{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	canonicalProject, err := resolveProjectForWriteTx(ctx, tx, project)
	if err != nil {
		return Tutorial{}, err
	}
	if reviewID != nil {
		if err := ensureReviewReadyForTutorialTx(ctx, tx, *reviewID); err != nil {
			return Tutorial{}, err
		}
	}

	status := TutorialStatusRequested
	statusMsg := "queued for worker"
	workerID := ""
	var heartbeatExpr any
	if in.Manual {
		status = TutorialStatusGenerating
		statusMsg = "uploading steps"
		workerID = manualWorkerID
		heartbeatExpr = time.Now().UTC()
	}

	var created Tutorial
	row := tx.QueryRow(ctx, `
		INSERT INTO tutorials (
			id, review_id, project, title, subtitle, language, focus_prompt,
			status, status_message, source_agent, worker_id, heartbeat_at
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
		RETURNING `+tutorialColumns,
		tutorialID, reviewID, canonicalProject, title, subtitle, language, focusPrompt,
		status, statusMsg, sourceAgent, workerID, heartbeatExpr)
	created, err = scanTutorialRow(row)
	if err != nil {
		return Tutorial{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Tutorial{}, err
	}
	return created, nil
}

// RequestTutorialFromReview creates a queued tutorial linked to a ready code review.
func (s *Store) RequestTutorialFromReview(ctx context.Context, reviewID, focusPrompt string) (Tutorial, error) {
	id := strings.TrimSpace(reviewID)
	if id == "" {
		return Tutorial{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	cleanFocus, err := cleanTutorialText("focus_prompt", focusPrompt, false)
	if err != nil {
		return Tutorial{}, err
	}

	tutorialID, err := generatePrefixedID("tut_")
	if err != nil {
		return Tutorial{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Tutorial{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var reviewProject, reviewTitle, reviewStatus string
	err = tx.QueryRow(ctx, `
		SELECT project, title, status FROM reviews WHERE id = $1`, id).Scan(&reviewProject, &reviewTitle, &reviewStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return Tutorial{}, ErrNotFound
	}
	if err != nil {
		return Tutorial{}, err
	}
	if err := checkReviewReadyForTutorialTx(ctx, tx, id, reviewStatus); err != nil {
		return Tutorial{}, err
	}

	title := "Learn: " + strings.TrimSpace(reviewTitle)
	row := tx.QueryRow(ctx, `
		INSERT INTO tutorials (
			id, review_id, project, title, focus_prompt, status, status_message
		) VALUES ($1, $2, $3, $4, $5, $6, $7)
		RETURNING `+tutorialColumns,
		tutorialID, id, reviewProject, title, cleanFocus, TutorialStatusRequested, "queued for worker")
	created, err := scanTutorialRow(row)
	if err != nil {
		return Tutorial{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Tutorial{}, err
	}
	return created, nil
}

func ensureReviewReadyForTutorialTx(ctx context.Context, tx pgx.Tx, reviewID string) error {
	var reviewStatus string
	err := tx.QueryRow(ctx, `SELECT status FROM reviews WHERE id = $1`, reviewID).Scan(&reviewStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return fmt.Errorf("%w: referenced review %q not found", ErrNotFound, reviewID)
	}
	if err != nil {
		return err
	}
	return checkReviewReadyForTutorialTx(ctx, tx, reviewID, reviewStatus)
}

func checkReviewReadyForTutorialTx(ctx context.Context, tx pgx.Tx, reviewID, reviewStatus string) error {
	switch reviewStatus {
	case ReviewStatusOpen, ReviewStatusApproved, ReviewStatusArchived:
	default:
		return fmt.Errorf("%w: review status %q cannot generate a tutorial", ErrConflict, reviewStatus)
	}
	var hasReady bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND status = $2)`,
		reviewID, RevisionStatusReady).Scan(&hasReady); err != nil {
		return err
	}
	if !hasReady {
		return fmt.Errorf("%w: review has no ready revision", ErrConflict)
	}
	return nil
}

// ReplaceTutorialSteps uploads deterministic commit-backed steps and file snapshots for a tutorial.
// When claimToken is non-empty, it must match the tutorial's active lease token.
func (s *Store) ReplaceTutorialSteps(ctx context.Context, tutorialID, claimToken string, rawSteps []TutorialStepUploadInput) ([]TutorialStepManifest, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return nil, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	steps, err := validateAndNormalizeTutorialSteps(rawSteps)
	if err != nil {
		return nil, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var curStatus, curClaimToken string
	err = tx.QueryRow(ctx, `SELECT status, claim_token FROM tutorials WHERE id = $1 FOR UPDATE`, id).Scan(&curStatus, &curClaimToken)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	if curStatus == TutorialStatusCancelled {
		return nil, fmt.Errorf("%w: cannot upload steps to a cancelled tutorial", ErrConflict)
	}
	tok := strings.TrimSpace(claimToken)
	if (tok != "" && curClaimToken != tok) || (tok == "" && curStatus == TutorialStatusGenerating && curClaimToken != "") {
		return nil, fmt.Errorf("%w: tutorial %s claim token mismatch", ErrConflict, id)
	}

	existingSteps, existingFiles, err := loadTutorialStepsAndFilesQuerier(ctx, tx, id)
	if err != nil {
		return nil, err
	}
	if len(existingSteps) > 0 && tutorialStepsMatchExisting(existingSteps, existingFiles, steps) {
		return buildTutorialStepManifestsFromStored(existingSteps, existingFiles), nil
	}
	if curStatus == TutorialStatusReady {
		return nil, fmt.Errorf("%w: ready tutorial steps cannot be replaced with different content; create a new tutorial instead", ErrConflict)
	}

	if _, err := tx.Exec(ctx, `DELETE FROM tutorial_steps WHERE tutorial_id = $1`, id); err != nil {
		return nil, err
	}

	manifests := make([]TutorialStepManifest, 0, len(steps))
	for _, st := range steps {
		if _, err := tx.Exec(ctx, `
			INSERT INTO tutorial_steps (tutorial_id, step_index, title, commit_sha)
			VALUES ($1, $2, $3, $4)`,
			id, st.StepIndex, st.Title, st.CommitSHA); err != nil {
			return nil, err
		}

		fileManifests := make([]TutorialFileManifest, 0, len(st.Files))
		for _, f := range st.Files {
			if _, err := tx.Exec(ctx, `
				INSERT INTO tutorial_files (
					tutorial_id, step_index, path, change_type, language,
					added_lines, deleted_lines, before_content, after_content, unified_diff
				) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)`,
				id, st.StepIndex, f.Path, f.ChangeType, f.Language,
				f.AddedLines, f.DeletedLines, f.BeforeContent, f.AfterContent, f.UnifiedDiff); err != nil {
				return nil, err
			}
			fileManifests = append(fileManifests, makeTutorialFileManifest(f.Path, f.ChangeType, f.Language, f.AddedLines, f.DeletedLines, f.BeforeContent, f.AfterContent))
		}

		manifests = append(manifests, TutorialStepManifest{
			StepIndex: st.StepIndex,
			Title:     st.Title,
			CommitSHA: st.CommitSHA,
			Files:     fileManifests,
		})
	}

	if _, err := tx.Exec(ctx, `
		UPDATE tutorials SET updated_at = NOW() WHERE id = $1`, id); err != nil {
		return nil, err
	}
	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	return manifests, nil
}

func tutorialStepsMatchExisting(existingSteps []TutorialStep, existingFiles []TutorialFile, incoming []TutorialStepUploadInput) bool {
	if len(existingSteps) != len(incoming) {
		return false
	}
	filesByStep := make(map[int][]TutorialFile, len(existingSteps))
	for i := range existingFiles {
		f := &existingFiles[i]
		filesByStep[f.StepIndex] = append(filesByStep[f.StepIndex], *f)
	}
	for i, st := range incoming {
		ex := existingSteps[i]
		if ex.StepIndex != st.StepIndex || ex.CommitSHA != st.CommitSHA {
			return false
		}
		exFiles := slices.Clone(filesByStep[st.StepIndex])
		if len(exFiles) != len(st.Files) {
			return false
		}
		slices.SortFunc(exFiles, func(a, b TutorialFile) int {
			return strings.Compare(a.Path, b.Path)
		})
		inFiles := slices.Clone(st.Files)
		slices.SortFunc(inFiles, func(a, b TutorialStepFileInput) int {
			return strings.Compare(a.Path, b.Path)
		})
		for j, inf := range inFiles {
			exf := exFiles[j]
			if exf.Path != inf.Path ||
				exf.ChangeType != inf.ChangeType ||
				exf.Language != inf.Language ||
				exf.AddedLines != inf.AddedLines ||
				exf.DeletedLines != inf.DeletedLines ||
				exf.BeforeContent != inf.BeforeContent ||
				exf.AfterContent != inf.AfterContent ||
				exf.UnifiedDiff != inf.UnifiedDiff {
				return false
			}
		}
	}
	return true
}

func makeTutorialFileManifest(path, changeType, language string, added, deleted int, beforeContent, afterContent string) TutorialFileManifest {
	lineCount := CountLines(afterContent)
	if changeType == FileChangeDeleted {
		lineCount = CountLines(beforeContent)
	}
	return TutorialFileManifest{
		Path:         path,
		ChangeType:   changeType,
		Language:     language,
		LineCount:    lineCount,
		AddedLines:   added,
		DeletedLines: deleted,
	}
}

func buildTutorialStepManifestsFromStored(steps []TutorialStep, files []TutorialFile) []TutorialStepManifest {
	filesByStep := make(map[int][]TutorialFileManifest, len(steps))
	for i := range files {
		f := &files[i]
		filesByStep[f.StepIndex] = append(filesByStep[f.StepIndex], makeTutorialFileManifest(f.Path, f.ChangeType, f.Language, f.AddedLines, f.DeletedLines, f.BeforeContent, f.AfterContent))
	}
	manifests := make([]TutorialStepManifest, 0, len(steps))
	for i := range steps {
		st := &steps[i]
		fm := filesByStep[st.StepIndex]
		if fm == nil {
			fm = []TutorialFileManifest{}
		}
		manifests = append(manifests, TutorialStepManifest{
			StepIndex: st.StepIndex,
			Title:     st.Title,
			CommitSHA: st.CommitSHA,
			Files:     fm,
		})
	}
	return manifests
}

func validateAndNormalizeTutorialSteps(rawSteps []TutorialStepUploadInput) ([]TutorialStepUploadInput, error) {
	if len(rawSteps) == 0 {
		return nil, fmt.Errorf("%w: at least one step is required", ErrInvalidInput)
	}
	steps := make([]TutorialStepUploadInput, len(rawSteps))
	seenIdx := make(map[int]struct{}, len(rawSteps))

	for i, raw := range rawSteps {
		if raw.StepIndex < 0 {
			return nil, fmt.Errorf("%w: step_index must be non-negative", ErrInvalidInput)
		}
		if _, dup := seenIdx[raw.StepIndex]; dup {
			return nil, fmt.Errorf("%w: duplicate step_index %d", ErrInvalidInput, raw.StepIndex)
		}
		seenIdx[raw.StepIndex] = struct{}{}

		title, err := cleanTutorialText(fmt.Sprintf("steps[%d].title", i), raw.Title, false)
		if err != nil {
			return nil, err
		}
		sha := strings.TrimSpace(raw.CommitSHA)
		if strings.ContainsRune(sha, 0) || len(sha) > 128 {
			return nil, fmt.Errorf("%w: invalid commit_sha for step %d", ErrInvalidInput, raw.StepIndex)
		}

		files, err := validateAndNormalizeTutorialFiles(raw.StepIndex, raw.Files)
		if err != nil {
			return nil, err
		}
		steps[i] = TutorialStepUploadInput{
			StepIndex: raw.StepIndex,
			Title:     title,
			CommitSHA: sha,
			Files:     files,
		}
	}

	slices.SortFunc(steps, func(a, b TutorialStepUploadInput) int {
		return cmp.Compare(a.StepIndex, b.StepIndex)
	})
	for expected, st := range steps {
		if st.StepIndex != expected {
			return nil, fmt.Errorf("%w: step_index must be sequential starting at 0 (expected %d, got %d)", ErrInvalidInput, expected, st.StepIndex)
		}
	}
	return steps, nil
}

func validateAndNormalizeTutorialFiles(stepIndex int, rawFiles []TutorialStepFileInput) ([]TutorialStepFileInput, error) {
	seen := make(map[string]struct{}, len(rawFiles))
	out := make([]TutorialStepFileInput, 0, len(rawFiles))

	for _, f := range rawFiles {
		cleanPath, err := normalizeReviewPath(f.Path)
		if err != nil {
			return nil, fmt.Errorf("step %d: %w", stepIndex, err)
		}
		if _, dup := seen[cleanPath]; dup {
			return nil, fmt.Errorf("%w: step %d duplicate file path %q", ErrInvalidInput, stepIndex, cleanPath)
		}
		seen[cleanPath] = struct{}{}

		ct := strings.TrimSpace(f.ChangeType)
		switch ct {
		case FileChangeAdded, FileChangeModified, FileChangeDeleted, FileChangeRenamed:
		default:
			return nil, fmt.Errorf("%w: step %d invalid change_type %q for %q", ErrInvalidInput, stepIndex, f.ChangeType, cleanPath)
		}
		if f.AddedLines < 0 || f.DeletedLines < 0 {
			return nil, fmt.Errorf("%w: step %d line counts must be non-negative for %q", ErrInvalidInput, stepIndex, cleanPath)
		}
		if strings.ContainsRune(f.BeforeContent, 0) || strings.ContainsRune(f.AfterContent, 0) || strings.ContainsRune(f.UnifiedDiff, 0) {
			return nil, fmt.Errorf("%w: step %d binary NUL byte in text content for %q", ErrInvalidInput, stepIndex, cleanPath)
		}
		if err := scanLabeledSecrets(fmt.Sprintf("step %d %s (after)", stepIndex, cleanPath), f.AfterContent); err != nil {
			return nil, err
		}
		if err := scanLabeledSecrets(fmt.Sprintf("step %d %s (before)", stepIndex, cleanPath), f.BeforeContent); err != nil {
			return nil, err
		}
		if err := scanLabeledSecrets(fmt.Sprintf("step %d %s (diff)", stepIndex, cleanPath), f.UnifiedDiff); err != nil {
			return nil, err
		}

		out = append(out, TutorialStepFileInput{
			Path:          cleanPath,
			ChangeType:    ct,
			Language:      strings.TrimSpace(f.Language),
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			BeforeContent: f.BeforeContent,
			AfterContent:  f.AfterContent,
			UnifiedDiff:   f.UnifiedDiff,
		})
	}
	return out, nil
}

// SaveTutorialNotes validates step narratives, sub-step line slices, notes, visuals, and sources, and marks the tutorial ready.
func (s *Store) SaveTutorialNotes(ctx context.Context, in *SaveTutorialNotesInput) (SaveTutorialNotesResult, error) {
	if in == nil {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: tutorial notes input is required", ErrInvalidInput)
	}
	id := strings.TrimSpace(in.TutorialID)
	if id == "" {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}

	overviewMD := strings.TrimSpace(normalizeEscapedNamespaces(in.OverviewMD))
	if overviewMD == "" {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: overview_md is required", ErrInvalidInput)
	}
	cleanTitle, err := cleanTutorialText("title", in.Title, false)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	cleanSubtitle, err := cleanTutorialText("subtitle", in.Subtitle, false)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	cleanLanguage, err := cleanTutorialText("language", in.Language, false)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	cleanAgent, err := cleanTutorialText("source_agent", in.SourceAgent, false)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	if err := scanLabeledSecrets("overview_md", overviewMD); err != nil {
		return SaveTutorialNotesResult{}, err
	}

	scope, err := validateAndNormalizeTutorialScope(in.Scope)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	diagram, err := normalizeReviewDiagram(in.Diagram)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	sources, err := validateAndNormalizeTutorialSources(in.Sources)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var curStatus, curClaimToken string
	err = tx.QueryRow(ctx, `SELECT status, claim_token FROM tutorials WHERE id = $1 FOR UPDATE`, id).Scan(&curStatus, &curClaimToken)
	if errors.Is(err, pgx.ErrNoRows) {
		return SaveTutorialNotesResult{}, ErrNotFound
	}
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	if curStatus == TutorialStatusCancelled {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: cannot publish notes for a cancelled tutorial", ErrConflict)
	}
	tok := strings.TrimSpace(in.ClaimToken)
	if (tok != "" && curClaimToken != tok) || (tok == "" && curStatus == TutorialStatusGenerating && curClaimToken != "") {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: tutorial %s claim token mismatch", ErrConflict, id)
	}

	steps, files, err := loadTutorialStepsAndFilesQuerier(ctx, tx, id)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	if len(steps) == 0 {
		return SaveTutorialNotesResult{}, fmt.Errorf("%w: upload tutorial steps before saving notes", ErrInvalidInput)
	}

	filesByStep := indexTutorialFilesByStep(files)
	normalizedSteps, sectionCount, err := validateAndNormalizeTutorialStepNotes(in.Steps, steps, filesByStep)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}
	normalizedNotes, err := validateAndNormalizeTutorialNotes(in.Notes, filesByStep)
	if err != nil {
		return SaveTutorialNotesResult{}, err
	}

	scopeJSON, err := json.Marshal(scope)
	if err != nil {
		return SaveTutorialNotesResult{}, fmt.Errorf("marshal scope: %w", err)
	}
	var diagramJSON []byte
	if diagram != nil {
		diagramJSON, err = json.Marshal(diagram)
		if err != nil {
			return SaveTutorialNotesResult{}, fmt.Errorf("marshal diagram: %w", err)
		}
	}
	sourcesJSON, err := json.Marshal(sources)
	if err != nil {
		return SaveTutorialNotesResult{}, fmt.Errorf("marshal sources: %w", err)
	}

	for _, st := range normalizedSteps {
		visualsJSON, err := json.Marshal(st.Visuals)
		if err != nil {
			return SaveTutorialNotesResult{}, fmt.Errorf("marshal step %d visuals: %w", st.StepIndex, err)
		}
		sectionsJSON, err := json.Marshal(st.Sections)
		if err != nil {
			return SaveTutorialNotesResult{}, fmt.Errorf("marshal step %d sections: %w", st.StepIndex, err)
		}
		checksJSON, err := json.Marshal(st.Checks)
		if err != nil {
			return SaveTutorialNotesResult{}, fmt.Errorf("marshal step %d checks: %w", st.StepIndex, err)
		}
		if _, err := tx.Exec(ctx, `
			UPDATE tutorial_steps
			SET title = $3,
			    summary_md = $4,
			    visuals_json = $5,
			    sections_json = $6,
			    checks_json = $7
			WHERE tutorial_id = $1 AND step_index = $2`,
			id, st.StepIndex, st.Title, st.SummaryMD, visualsJSON, sectionsJSON, checksJSON); err != nil {
			return SaveTutorialNotesResult{}, err
		}
	}

	if _, err := tx.Exec(ctx, `DELETE FROM tutorial_notes WHERE tutorial_id = $1`, id); err != nil {
		return SaveTutorialNotesResult{}, err
	}
	for _, n := range normalizedNotes {
		refsJSON, err := json.Marshal(n.References)
		if err != nil {
			return SaveTutorialNotesResult{}, fmt.Errorf("marshal note references: %w", err)
		}
		if _, err := tx.Exec(ctx, `
			INSERT INTO tutorial_notes (
				tutorial_id, step_index, file_path, start_line, end_line,
				order_index, category, body_md, references_json
			) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)`,
			id, n.StepIndex, n.FilePath, n.StartLine, n.EndLine,
			n.OrderIndex, n.Category, n.BodyMD, refsJSON); err != nil {
			return SaveTutorialNotesResult{}, err
		}
	}

	if _, err := tx.Exec(ctx, `
		UPDATE tutorials
		SET title = CASE WHEN $2 <> '' THEN $2 ELSE title END,
		    subtitle = CASE WHEN $3 <> '' THEN $3 ELSE subtitle END,
		    language = CASE WHEN $4 <> '' THEN $4 ELSE language END,
		    overview_md = $5,
		    scope_json = $6,
		    diagram_json = $7,
		    sources_json = $8,
		    source_agent = CASE WHEN $9 <> '' THEN $9 ELSE source_agent END,
		    status = $10,
		    status_message = 'ready',
		    error_message = '',
		    updated_at = NOW()
		WHERE id = $1`,
		id, cleanTitle, cleanSubtitle, cleanLanguage, overviewMD,
		scopeJSON, diagramJSON, sourcesJSON, cleanAgent, TutorialStatusReady); err != nil {
		return SaveTutorialNotesResult{}, err
	}

	if err := tx.Commit(ctx); err != nil {
		return SaveTutorialNotesResult{}, err
	}
	return SaveTutorialNotesResult{
		ID:           id,
		Status:       TutorialStatusReady,
		StepCount:    len(normalizedSteps),
		SectionCount: sectionCount,
		NoteCount:    len(normalizedNotes),
	}, nil
}

// ClaimTutorial attempts to atomically lease a queued or stale-generating tutorial for a worker.
func (s *Store) ClaimTutorial(ctx context.Context, tutorialID, workerID string, staleAfter time.Duration) (Tutorial, bool, error) {
	id := strings.TrimSpace(tutorialID)
	wID := strings.TrimSpace(workerID)
	if id == "" || wID == "" {
		return Tutorial{}, false, fmt.Errorf("%w: tutorial_id and worker_id are required", ErrInvalidInput)
	}
	if staleAfter <= 0 {
		staleAfter = defaultTutorialClaimStale
	}
	staleMillis := staleAfter.Milliseconds()
	claimToken, err := generatePrefixedID("clm_")
	if err != nil {
		return Tutorial{}, false, err
	}

	row := s.pool.QueryRow(ctx, `
		UPDATE tutorials
		SET status = $3,
		    worker_id = $2,
		    claim_token = $7,
		    status_message = 'claimed by worker',
		    error_message = '',
		    heartbeat_at = NOW(),
		    updated_at = NOW()
		WHERE id = $1
		  AND (
		      status = $4
		      OR (status = $3 AND worker_id <> $5 AND (heartbeat_at IS NULL OR heartbeat_at < NOW() - ($6 * INTERVAL '1 millisecond')))
		  )
		RETURNING `+tutorialColumns,
		id, wID, TutorialStatusGenerating, TutorialStatusRequested, manualWorkerID, staleMillis, claimToken)
	tut, err := scanTutorialRow(row)
	if errors.Is(err, pgx.ErrNoRows) {
		var exists bool
		if checkErr := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM tutorials WHERE id = $1)`, id).Scan(&exists); checkErr != nil {
			return Tutorial{}, false, checkErr
		}
		if !exists {
			return Tutorial{}, false, ErrNotFound
		}
		return Tutorial{}, false, nil
	}
	if err != nil {
		return Tutorial{}, false, err
	}
	return tut, true, nil
}

// HeartbeatTutorial refreshes the worker lease timestamp and optional progress message on a generating tutorial.
// When claimToken is non-empty, it must match the active claim token.
func (s *Store) HeartbeatTutorial(ctx context.Context, tutorialID, workerID, claimToken, statusMessage, conversationID string) error {
	id := strings.TrimSpace(tutorialID)
	wID := strings.TrimSpace(workerID)
	tok := strings.TrimSpace(claimToken)
	if id == "" || wID == "" {
		return fmt.Errorf("%w: tutorial_id and worker_id are required", ErrInvalidInput)
	}
	cleanMsg, err := cleanTutorialText("status_message", statusMessage, false)
	if err != nil {
		return err
	}
	cleanConv, err := cleanTutorialText("source_conversation_id", conversationID, false)
	if err != nil {
		return err
	}

	tag, err := s.pool.Exec(ctx, `
		UPDATE tutorials
		SET heartbeat_at = NOW(),
		    status_message = CASE WHEN $3 <> '' THEN $3 ELSE status_message END,
		    source_conversation_id = CASE WHEN $4 <> '' THEN $4 ELSE source_conversation_id END,
		    updated_at = NOW()
		WHERE id = $1
		  AND status = $5
		  AND worker_id = $2
		  AND (claim_token = '' OR claim_token = $6)`,
		id, wID, cleanMsg, cleanConv, TutorialStatusGenerating, tok)
	if err != nil {
		return err
	}
	if tag.RowsAffected() > 0 {
		return nil
	}

	var curStatus, curWorker string
	err = s.pool.QueryRow(ctx, `SELECT status, worker_id FROM tutorials WHERE id = $1`, id).Scan(&curStatus, &curWorker)
	if errors.Is(err, pgx.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	return fmt.Errorf("%w: tutorial %s lease held by %q in status %q", ErrConflict, id, curWorker, curStatus)
}

// UpdateTutorialStatusInput specifies generation progress, failure state, or conversation ID updates.
type UpdateTutorialStatusInput struct {
	TutorialID           string
	Status               string
	StatusMessage        string
	ErrorMessage         string
	SourceConversationID string
	ClaimToken           string
}

// UpdateTutorialStatus updates generation progress, failure state, or agent conversation ID on a tutorial.
// When ClaimToken is non-empty, the update requires matching lease ownership.
func (s *Store) UpdateTutorialStatus(ctx context.Context, in *UpdateTutorialStatusInput) (Tutorial, error) {
	if in == nil {
		return Tutorial{}, fmt.Errorf("%w: status input is required", ErrInvalidInput)
	}
	id := strings.TrimSpace(in.TutorialID)
	if id == "" {
		return Tutorial{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	cleanStatus, err := validateTutorialStatus(in.Status)
	if err != nil {
		return Tutorial{}, err
	}
	cleanMsg, err := cleanTutorialText("status_message", in.StatusMessage, false)
	if err != nil {
		return Tutorial{}, err
	}
	cleanErr, err := cleanTutorialText("error_message", in.ErrorMessage, false)
	if err != nil {
		return Tutorial{}, err
	}
	cleanConv, err := cleanTutorialText("source_conversation_id", in.SourceConversationID, false)
	if err != nil {
		return Tutorial{}, err
	}
	claimToken := strings.TrimSpace(in.ClaimToken)

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Tutorial{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var curStatus, curClaimToken string
	err = tx.QueryRow(ctx, `SELECT status, claim_token FROM tutorials WHERE id = $1 FOR UPDATE`, id).Scan(&curStatus, &curClaimToken)
	if errors.Is(err, pgx.ErrNoRows) {
		return Tutorial{}, ErrNotFound
	}
	if err != nil {
		return Tutorial{}, err
	}
	if curStatus == TutorialStatusCancelled && cleanStatus != TutorialStatusRequested && cleanStatus != TutorialStatusCancelled {
		return Tutorial{}, fmt.Errorf("%w: cancelled tutorial cannot transition to %q", ErrConflict, cleanStatus)
	}
	if claimToken != "" {
		if curClaimToken != claimToken {
			return Tutorial{}, fmt.Errorf("%w: tutorial %s claim token mismatch", ErrConflict, id)
		}
		if cleanStatus == TutorialStatusFailed && curStatus != TutorialStatusGenerating {
			return Tutorial{}, fmt.Errorf("%w: tutorial %s in status %q cannot transition to failed", ErrConflict, id, curStatus)
		}
	} else if curStatus == TutorialStatusGenerating && curClaimToken != "" &&
		cleanStatus != TutorialStatusCancelled && cleanStatus != TutorialStatusRequested {
		return Tutorial{}, fmt.Errorf("%w: tutorial %s requires matching claim token while generating", ErrConflict, id)
	}

	row := tx.QueryRow(ctx, `
		UPDATE tutorials
		SET status = $2,
		    status_message = CASE WHEN $3 <> '' THEN $3 ELSE status_message END,
		    error_message = CASE WHEN $2 = 'failed' THEN $4 WHEN $2 IN ('ready','requested') THEN '' ELSE error_message END,
		    source_conversation_id = CASE WHEN $5 <> '' THEN $5 ELSE source_conversation_id END,
		    heartbeat_at = CASE WHEN $2 = 'generating' THEN NOW() ELSE heartbeat_at END,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING `+tutorialColumns,
		id, cleanStatus, cleanMsg, cleanErr, cleanConv)
	updated, err := scanTutorialRow(row)
	if err != nil {
		return Tutorial{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Tutorial{}, err
	}
	return updated, nil
}

// RetryTutorial re-queues a failed, cancelled, or stalled tutorial for worker generation.
func (s *Store) RetryTutorial(ctx context.Context, tutorialID string) (Tutorial, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return Tutorial{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Tutorial{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var curStatus string
	err = tx.QueryRow(ctx, `SELECT status FROM tutorials WHERE id = $1 FOR UPDATE`, id).Scan(&curStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return Tutorial{}, ErrNotFound
	}
	if err != nil {
		return Tutorial{}, err
	}
	if curStatus == TutorialStatusReady {
		return Tutorial{}, fmt.Errorf("%w: ready tutorial cannot be retried", ErrConflict)
	}

	row := tx.QueryRow(ctx, `
		UPDATE tutorials
		SET status = $2,
		    status_message = 'queued for retry',
		    error_message = '',
		    worker_id = '',
		    claim_token = '',
		    heartbeat_at = NULL,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING `+tutorialColumns, id, TutorialStatusRequested)
	updated, err := scanTutorialRow(row)
	if err != nil {
		return Tutorial{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Tutorial{}, err
	}
	return updated, nil
}

// CancelTutorial cancels a queued or active tutorial generation job.
func (s *Store) CancelTutorial(ctx context.Context, tutorialID string) (Tutorial, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return Tutorial{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return Tutorial{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var curStatus string
	err = tx.QueryRow(ctx, `SELECT status FROM tutorials WHERE id = $1 FOR UPDATE`, id).Scan(&curStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return Tutorial{}, ErrNotFound
	}
	if err != nil {
		return Tutorial{}, err
	}
	if curStatus != TutorialStatusRequested && curStatus != TutorialStatusGenerating {
		return Tutorial{}, fmt.Errorf("%w: tutorial in status %q cannot be cancelled", ErrConflict, curStatus)
	}

	row := tx.QueryRow(ctx, `
		UPDATE tutorials
		SET status = $2,
		    status_message = 'cancelled by user',
		    claim_token = '',
		    updated_at = NOW()
		WHERE id = $1
		RETURNING `+tutorialColumns, id, TutorialStatusCancelled)
	updated, err := scanTutorialRow(row)
	if err != nil {
		return Tutorial{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return Tutorial{}, err
	}
	return updated, nil
}

// SetTutorialStepCompleted toggles persistent reader completion on one tutorial step.
func (s *Store) SetTutorialStepCompleted(ctx context.Context, tutorialID string, stepIndex int, completed bool) (TutorialStep, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return TutorialStep{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	if stepIndex < 0 {
		return TutorialStep{}, fmt.Errorf("%w: step_index must be non-negative", ErrInvalidInput)
	}

	row := s.pool.QueryRow(ctx, `
		UPDATE tutorial_steps
		SET completed = $3
		WHERE tutorial_id = $1 AND step_index = $2
		RETURNING id, tutorial_id, step_index, title, summary_md, commit_sha, completed, visuals_json, sections_json, checks_json, created_at`,
		id, stepIndex, completed)
	step, err := scanTutorialStepRow(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialStep{}, ErrNotFound
	}
	if err != nil {
		return TutorialStep{}, err
	}
	return step, nil
}

// GetTutorial returns a complete tutorial with ordered steps, files, notes, and nested comments.
func (s *Store) GetTutorial(ctx context.Context, tutorialID string) (TutorialDetail, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return TutorialDetail{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}

	row := s.pool.QueryRow(ctx, `SELECT `+tutorialColumns+` FROM tutorials WHERE id = $1`, id)
	tut, err := scanTutorialRow(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialDetail{}, ErrNotFound
	}
	if err != nil {
		return TutorialDetail{}, err
	}

	steps, files, err := loadTutorialStepsAndFilesQuerier(ctx, s.pool, id)
	if err != nil {
		return TutorialDetail{}, err
	}
	notes, err := listTutorialNotes(ctx, s.pool, id)
	if err != nil {
		return TutorialDetail{}, err
	}
	comments, err := s.ListTutorialComments(ctx, &TutorialCommentFilter{TutorialID: id})
	if err != nil {
		return TutorialDetail{}, err
	}

	return TutorialDetail{
		Tutorial: tut,
		Steps:    steps,
		Files:    files,
		Notes:    notes,
		Comments: comments,
	}, nil
}

// TutorialFileMeta holds metadata for one file in a tutorial step without its text contents.
type TutorialFileMeta struct {
	ID           int64  `json:"id"`
	TutorialID   string `json:"tutorial_id"`
	StepIndex    int    `json:"step_index"`
	Path         string `json:"path"`
	ChangeType   string `json:"change_type"`
	Language     string `json:"language,omitempty"`
	AddedLines   int    `json:"added_lines"`
	DeletedLines int    `json:"deleted_lines"`
}

// TutorialPageData returns tutorial metadata, steps, file index entries, notes, and comments without step file bodies.
type TutorialPageData struct {
	Tutorial Tutorial                `json:"tutorial"`
	Steps    []TutorialStep          `json:"steps"`
	Files    []TutorialFileMeta      `json:"files"`
	Notes    []TutorialNote          `json:"notes"`
	Comments []TutorialCommentThread `json:"comments"`
}

// TutorialContextTarget holds the minimal tutorial columns needed to scope instructions, learnings, and skills.
type TutorialContextTarget struct {
	ID       string
	ReviewID *string
	Project  string
	Language string
}

// GetTutorialContextTarget loads minimal tutorial scoping metadata without querying steps, files, notes, or comments.
func (s *Store) GetTutorialContextTarget(ctx context.Context, tutorialID string) (TutorialContextTarget, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return TutorialContextTarget{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	var target TutorialContextTarget
	err := s.pool.QueryRow(ctx, `
		SELECT id, review_id, project, language
		FROM tutorials
		WHERE id = $1`, id).Scan(&target.ID, &target.ReviewID, &target.Project, &target.Language)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialContextTarget{}, ErrNotFound
	}
	return target, err
}

// GetTutorialPageData returns lightweight tutorial data for initial HTML rendering without loading all step file bodies.
func (s *Store) GetTutorialPageData(ctx context.Context, tutorialID string) (TutorialPageData, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return TutorialPageData{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}

	row := s.pool.QueryRow(ctx, `SELECT `+tutorialColumns+` FROM tutorials WHERE id = $1`, id)
	tut, err := scanTutorialRow(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialPageData{}, ErrNotFound
	}
	if err != nil {
		return TutorialPageData{}, err
	}

	steps, err := listTutorialStepsQuerier(ctx, s.pool, id)
	if err != nil {
		return TutorialPageData{}, err
	}

	fileRows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, path, change_type, language, added_lines, deleted_lines
		FROM tutorial_files
		WHERE tutorial_id = $1
		ORDER BY step_index ASC, path ASC`, id)
	if err != nil {
		return TutorialPageData{}, err
	}
	defer fileRows.Close()

	files := []TutorialFileMeta{}
	for fileRows.Next() {
		var f TutorialFileMeta
		if err := fileRows.Scan(
			&f.ID, &f.TutorialID, &f.StepIndex, &f.Path, &f.ChangeType, &f.Language,
			&f.AddedLines, &f.DeletedLines,
		); err != nil {
			return TutorialPageData{}, err
		}
		files = append(files, f)
	}
	if err := fileRows.Err(); err != nil {
		return TutorialPageData{}, err
	}

	notes, err := listTutorialNotes(ctx, s.pool, id)
	if err != nil {
		return TutorialPageData{}, err
	}
	comments, err := s.ListTutorialComments(ctx, &TutorialCommentFilter{TutorialID: id})
	if err != nil {
		return TutorialPageData{}, err
	}

	return TutorialPageData{
		Tutorial: tut,
		Steps:    steps,
		Files:    files,
		Notes:    notes,
		Comments: comments,
	}, nil
}

// GetTutorialStepFiles fetches full file snapshots and the current tutorial status for a single step.
func (s *Store) GetTutorialStepFiles(ctx context.Context, tutorialID string, stepIndex int) ([]TutorialFile, string, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" || stepIndex < 0 {
		return nil, "", fmt.Errorf("%w: tutorial_id and non-negative step_index are required", ErrInvalidInput)
	}
	var status string
	if err := s.pool.QueryRow(ctx, `SELECT status FROM tutorials WHERE id = $1`, id).Scan(&status); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return nil, "", ErrNotFound
		}
		return nil, "", err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, path, change_type, language, added_lines, deleted_lines, before_content, after_content, unified_diff
		FROM tutorial_files
		WHERE tutorial_id = $1 AND step_index = $2
		ORDER BY path ASC`, id, stepIndex)
	if err != nil {
		return nil, "", err
	}
	defer rows.Close()

	out := []TutorialFile{}
	for rows.Next() {
		var f TutorialFile
		if err := rows.Scan(
			&f.ID, &f.TutorialID, &f.StepIndex, &f.Path, &f.ChangeType, &f.Language,
			&f.AddedLines, &f.DeletedLines, &f.BeforeContent, &f.AfterContent, &f.UnifiedDiff,
		); err != nil {
			return nil, "", err
		}
		out = append(out, f)
	}
	return out, status, rows.Err()
}

// ListTutorials returns matching tutorial summaries ordered by most recent update.
func (s *Store) ListTutorials(ctx context.Context, filter *TutorialFilter) ([]TutorialSummary, error) {
	f := TutorialFilter{}
	if filter != nil {
		f = *filter
	}
	limit := f.Limit
	if limit <= 0 {
		limit = defaultTutorialListLimit
	}
	if limit > maxTutorialListLimit {
		limit = maxTutorialListLimit
	}

	var conds []string
	var args []any

	if p := strings.TrimSpace(f.Project); p != "" {
		resolved, err := resolveProjectName(ctx, s.pool, p)
		if err != nil {
			return nil, err
		}
		args = append(args, resolved)
		conds = append(conds, fmt.Sprintf("t.project = $%d", len(args)))
	}
	if rID := strings.TrimSpace(f.ReviewID); rID != "" {
		args = append(args, rID)
		conds = append(conds, fmt.Sprintf("t.review_id = $%d", len(args)))
	}
	if rawStatus := strings.TrimSpace(f.Status); rawStatus != "" && rawStatus != "all" {
		cleanStatus, err := validateTutorialStatus(rawStatus)
		if err != nil {
			return nil, err
		}
		args = append(args, cleanStatus)
		conds = append(conds, fmt.Sprintf("t.status = $%d", len(args)))
	} else if f.ActiveOnly {
		conds = append(conds, "t.status IN ('requested', 'generating', 'ready')")
	}

	whereClause := ""
	if len(conds) > 0 {
		whereClause = "WHERE " + strings.Join(conds, " AND ")
	}
	args = append(args, limit)
	limitPlaceholder := fmt.Sprintf("$%d", len(args))

	query := `
		WITH step_agg AS (
			SELECT tutorial_id,
			       count(*)::int AS step_count,
			       count(*) FILTER (WHERE completed)::int AS completed_count
			FROM tutorial_steps
			GROUP BY tutorial_id
		),
		comment_agg AS (
			SELECT tutorial_id,
			       count(*) FILTER (WHERE parent_id IS NULL AND status = 'open')::int AS open_comments
			FROM tutorial_comments
			GROUP BY tutorial_id
		)
		SELECT t.id, t.review_id, t.project, t.title, t.subtitle, t.language, t.focus_prompt,
		       t.status, t.status_message, t.error_message, t.overview_md, t.scope_json, t.diagram_json,
		       t.sources_json, t.source_agent, t.source_conversation_id, t.worker_id, t.heartbeat_at,
		       t.created_at, t.updated_at,
		       COALESCE(sa.step_count, 0),
		       COALESCE(sa.completed_count, 0),
		       COALESCE(ca.open_comments, 0)
		FROM tutorials t
		LEFT JOIN step_agg sa ON sa.tutorial_id = t.id
		LEFT JOIN comment_agg ca ON ca.tutorial_id = t.id
		` + whereClause + `
		ORDER BY t.updated_at DESC, t.id DESC
		LIMIT ` + limitPlaceholder

	rows, err := s.pool.Query(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []TutorialSummary{}
	for rows.Next() {
		item, err := scanTutorialSummary(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// GetTutorialSummary returns one tutorial summary with step and open comment counts by ID.
func (s *Store) GetTutorialSummary(ctx context.Context, id string) (TutorialSummary, error) {
	cleanID := strings.TrimSpace(id)
	if cleanID == "" {
		return TutorialSummary{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	row := s.pool.QueryRow(ctx, `
		WITH step_agg AS (
			SELECT tutorial_id,
			       count(*)::int AS step_count,
			       count(*) FILTER (WHERE completed)::int AS completed_count
			FROM tutorial_steps
			WHERE tutorial_id = $1
			GROUP BY tutorial_id
		),
		comment_agg AS (
			SELECT tutorial_id,
			       count(*) FILTER (WHERE parent_id IS NULL AND status = 'open')::int AS open_comments
			FROM tutorial_comments
			WHERE tutorial_id = $1
			GROUP BY tutorial_id
		)
		SELECT t.id, t.review_id, t.project, t.title, t.subtitle, t.language, t.focus_prompt,
		       t.status, t.status_message, t.error_message, t.overview_md, t.scope_json, t.diagram_json,
		       t.sources_json, t.source_agent, t.source_conversation_id, t.worker_id, t.heartbeat_at,
		       t.created_at, t.updated_at,
		       COALESCE(sa.step_count, 0),
		       COALESCE(sa.completed_count, 0),
		       COALESCE(ca.open_comments, 0)
		FROM tutorials t
		LEFT JOIN step_agg sa ON sa.tutorial_id = t.id
		LEFT JOIN comment_agg ca ON ca.tutorial_id = t.id
		WHERE t.id = $1`, cleanID)
	item, err := scanTutorialSummary(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialSummary{}, ErrNotFound
	}
	return item, err
}

func scanTutorialSummary(row pgx.Row) (TutorialSummary, error) {
	var (
		item      TutorialSummary
		scopeRaw  []byte
		diagRaw   []byte
		sourceRaw []byte
	)
	if err := row.Scan(
		&item.ID, &item.ReviewID, &item.Project, &item.Title, &item.Subtitle, &item.Language, &item.FocusPrompt,
		&item.Status, &item.StatusMessage, &item.ErrorMessage, &item.OverviewMD, &scopeRaw, &diagRaw,
		&sourceRaw, &item.SourceAgent, &item.SourceConversationID, &item.WorkerID, &item.HeartbeatAt,
		&item.CreatedAt, &item.UpdatedAt,
		&item.StepCount, &item.CompletedStepCount, &item.OpenCommentCount,
	); err != nil {
		return TutorialSummary{}, err
	}
	if err := unmarshalTutorialJSONColumns(scopeRaw, diagRaw, sourceRaw, &item.Tutorial); err != nil {
		return TutorialSummary{}, err
	}
	return item, nil
}

// TutorialExists checks whether a tutorial row exists by ID.
func (s *Store) TutorialExists(ctx context.Context, tutorialID string) (bool, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return false, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	var exists bool
	if err := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM tutorials WHERE id = $1)`, id).Scan(&exists); err != nil {
		return false, err
	}
	return exists, nil
}

// GetTutorialStatus returns the lifecycle status for tutorialID without loading steps or files.
func (s *Store) GetTutorialStatus(ctx context.Context, tutorialID string) (string, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return "", fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	var status string
	err := s.pool.QueryRow(ctx, `SELECT status FROM tutorials WHERE id = $1`, id).Scan(&status)
	if errors.Is(err, pgx.ErrNoRows) {
		return "", ErrNotFound
	}
	if err != nil {
		return "", err
	}
	return status, nil
}

// DeleteTutorial deletes a tutorial and all cascading child records.
func (s *Store) DeleteTutorial(ctx context.Context, tutorialID string) error {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	tag, err := s.pool.Exec(ctx, `DELETE FROM tutorials WHERE id = $1`, id)
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// AddTutorialComment inserts either a root question thread or a single-level reply on a tutorial.
func (s *Store) AddTutorialComment(ctx context.Context, in *AddTutorialCommentInput) (TutorialComment, error) {
	if in == nil {
		return TutorialComment{}, fmt.Errorf("%w: comment input is required", ErrInvalidInput)
	}
	tutorialID := strings.TrimSpace(in.TutorialID)
	if tutorialID == "" {
		return TutorialComment{}, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	author := strings.TrimSpace(in.Author)
	if author != CommentAuthorHuman && author != CommentAuthorAgent {
		return TutorialComment{}, fmt.Errorf("%w: invalid comment author %q", ErrInvalidInput, in.Author)
	}
	body := strings.TrimSpace(in.Body)
	if author == CommentAuthorAgent {
		body = strings.TrimSpace(normalizeEscapedNamespaces(body))
	}
	if body == "" {
		return TutorialComment{}, fmt.Errorf("%w: comment body is required", ErrInvalidInput)
	}
	if err := scanLabeledSecrets("comment", body); err != nil {
		return TutorialComment{}, err
	}
	if err := scanLabeledSecrets("code_snippet", in.CodeSnippet); err != nil {
		return TutorialComment{}, err
	}
	refs, err := normalizeReviewCodeReferences(in.References)
	if err != nil {
		return TutorialComment{}, err
	}
	refsJSON, err := json.Marshal(refs)
	if err != nil {
		return TutorialComment{}, fmt.Errorf("marshal comment references: %w", err)
	}
	cleanParentStatus := ""
	if in.SetParentStatus != "" {
		cleanParentStatus, err = validateCommentStatus(in.SetParentStatus)
		if err != nil {
			return TutorialComment{}, err
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return TutorialComment{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if in.ParentID != nil {
		return addTutorialReplyTx(ctx, tx, tutorialID, author, body, cleanParentStatus, refsJSON, *in.ParentID)
	}

	var exists bool
	if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM tutorials WHERE id = $1 FOR UPDATE)`, tutorialID).Scan(&exists); err != nil {
		return TutorialComment{}, err
	}
	if !exists {
		return TutorialComment{}, ErrNotFound
	}
	if in.StepIndex < 0 {
		return TutorialComment{}, fmt.Errorf("%w: step_index must be non-negative", ErrInvalidInput)
	}

	side := strings.TrimSpace(in.Side)
	var filePath, snippet string
	startLine, endLine := in.StartLine, in.EndLine

	switch side {
	case TutorialCommentSideGeneral:
		if strings.TrimSpace(in.FilePath) != "" || startLine != 0 || endLine != 0 {
			return TutorialComment{}, fmt.Errorf("%w: general comment cannot set file_path or line numbers", ErrInvalidInput)
		}
		if in.StepIndex > 0 {
			var stepExists bool
			if err := tx.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM tutorial_steps WHERE tutorial_id = $1 AND step_index = $2)`, tutorialID, in.StepIndex).Scan(&stepExists); err != nil {
				return TutorialComment{}, err
			}
			if !stepExists {
				return TutorialComment{}, ErrNotFound
			}
		}
		snippet = strings.TrimSpace(in.CodeSnippet)
	case TutorialCommentSideFile, TutorialCommentSideBefore, TutorialCommentSideAfter:
		filePath, err = normalizeReviewPath(in.FilePath)
		if err != nil {
			return TutorialComment{}, err
		}
		var changeType, beforeContent, afterContent string
		err = tx.QueryRow(ctx, `
			SELECT change_type, before_content, after_content
			FROM tutorial_files
			WHERE tutorial_id = $1 AND step_index = $2 AND path = $3`,
			tutorialID, in.StepIndex, filePath).Scan(&changeType, &beforeContent, &afterContent)
		if errors.Is(err, pgx.ErrNoRows) {
			return TutorialComment{}, ErrNotFound
		}
		if err != nil {
			return TutorialComment{}, err
		}
		content := afterContent
		if side == TutorialCommentSideBefore || (side == TutorialCommentSideFile && changeType == FileChangeDeleted) {
			content = beforeContent
		}
		lineCount := CountLines(content)
		if startLine < 1 || endLine < startLine || endLine > lineCount {
			return TutorialComment{}, fmt.Errorf("%w: comment line range %d-%d out of bounds for step %d %s (1-%d)", ErrInvalidInput, startLine, endLine, in.StepIndex, filePath, lineCount)
		}
		snippet = ExtractLineSnippet(content, startLine, endLine)
	default:
		return TutorialComment{}, fmt.Errorf("%w: invalid comment side %q", ErrInvalidInput, in.Side)
	}

	initialStatus := CommentStatusOpen
	if author == CommentAuthorAgent {
		initialStatus = CommentStatusAddressed
	}

	row := tx.QueryRow(ctx, `
		INSERT INTO tutorial_comments (
			tutorial_id, step_index, file_path, side, start_line, end_line,
			code_snippet, author, body, status, references_json
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
		RETURNING id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at`,
		tutorialID, in.StepIndex, filePath, side, startLine, endLine, snippet, author, body, initialStatus, refsJSON)
	comment, err := scanTutorialCommentRow(row)
	if err != nil {
		return TutorialComment{}, err
	}
	if _, err := tx.Exec(ctx, `UPDATE tutorials SET updated_at = NOW() WHERE id = $1`, tutorialID); err != nil {
		return TutorialComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return TutorialComment{}, err
	}
	return comment, nil
}

func addTutorialReplyTx(ctx context.Context, tx pgx.Tx, tutorialID, author, body, setParentStatus string, refsJSON []byte, parentID int64) (TutorialComment, error) {
	var (
		pStep        int
		pGrand       *int64
		pPath, pSide string
		pStart, pEnd int
		pStatus      string
	)
	err := tx.QueryRow(ctx, `
		SELECT step_index, parent_id, file_path, side, start_line, end_line, status
		FROM tutorial_comments
		WHERE id = $1 AND tutorial_id = $2
		FOR UPDATE`, parentID, tutorialID).Scan(&pStep, &pGrand, &pPath, &pSide, &pStart, &pEnd, &pStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialComment{}, ErrNotFound
	}
	if err != nil {
		return TutorialComment{}, err
	}
	if pGrand != nil {
		return TutorialComment{}, fmt.Errorf("%w: nested replies beyond one level are not allowed", ErrInvalidInput)
	}

	replyStatus := pStatus
	nextParentStatus := pStatus
	switch {
	case setParentStatus != "":
		nextParentStatus = setParentStatus
		replyStatus = setParentStatus
	case author == CommentAuthorAgent:
		nextParentStatus = CommentStatusAddressed
		replyStatus = CommentStatusAddressed
	case pStatus == CommentStatusResolved:
		nextParentStatus = CommentStatusOpen
		replyStatus = CommentStatusOpen
	}

	row := tx.QueryRow(ctx, `
		INSERT INTO tutorial_comments (
			tutorial_id, step_index, parent_id, file_path, side, start_line, end_line,
			author, body, status, references_json
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
		RETURNING id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at`,
		tutorialID, pStep, parentID, pPath, pSide, pStart, pEnd, author, body, replyStatus, refsJSON)
	reply, err := scanTutorialCommentRow(row)
	if err != nil {
		return TutorialComment{}, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE tutorial_comments
		SET status = $2, updated_at = NOW()
		WHERE id = $1 OR parent_id = $1`, parentID, nextParentStatus); err != nil {
		return TutorialComment{}, err
	}
	if _, err := tx.Exec(ctx, `UPDATE tutorials SET updated_at = NOW() WHERE id = $1`, tutorialID); err != nil {
		return TutorialComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return TutorialComment{}, err
	}
	return reply, nil
}

// UpdateTutorialCommentStatus changes a root tutorial thread's status between open, addressed, and resolved.
func (s *Store) UpdateTutorialCommentStatus(ctx context.Context, tutorialID string, commentID int64, status string) (TutorialComment, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" || commentID <= 0 {
		return TutorialComment{}, fmt.Errorf("%w: tutorial_id and positive comment_id are required", ErrInvalidInput)
	}
	cleanStatus, err := validateCommentStatus(status)
	if err != nil {
		return TutorialComment{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return TutorialComment{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	row := tx.QueryRow(ctx, `
		UPDATE tutorial_comments
		SET status = $3, updated_at = NOW()
		WHERE id = $1 AND tutorial_id = $2 AND parent_id IS NULL
		RETURNING id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at`,
		commentID, id, cleanStatus)
	updated, err := scanTutorialCommentRow(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return TutorialComment{}, ErrNotFound
	}
	if err != nil {
		return TutorialComment{}, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE tutorial_comments
		SET status = $3, updated_at = NOW()
		WHERE parent_id = $1 AND tutorial_id = $2`,
		commentID, id, cleanStatus); err != nil {
		return TutorialComment{}, err
	}
	if _, err := tx.Exec(ctx, `UPDATE tutorials SET updated_at = NOW() WHERE id = $1`, id); err != nil {
		return TutorialComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return TutorialComment{}, err
	}
	return updated, nil
}

// ListTutorialComments returns nested root threads and replies matching filter.
func (s *Store) ListTutorialComments(ctx context.Context, filter *TutorialCommentFilter) ([]TutorialCommentThread, error) {
	if filter == nil || strings.TrimSpace(filter.TutorialID) == "" {
		return nil, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	tutorialID := strings.TrimSpace(filter.TutorialID)

	conds := []string{"tutorial_id = $1"}
	args := []any{tutorialID}

	if filter.StepIndex != nil {
		args = append(args, *filter.StepIndex)
		conds = append(conds, fmt.Sprintf("step_index = $%d", len(args)))
	}
	if status := strings.TrimSpace(filter.Status); status != "" && status != "all" {
		cleanStatus, err := validateCommentStatus(status)
		if err != nil {
			return nil, err
		}
		args = append(args, cleanStatus)
		conds = append(conds, fmt.Sprintf("status = $%d", len(args)))
	}

	rootRows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at
		FROM tutorial_comments
		WHERE parent_id IS NULL AND `+strings.Join(conds, " AND ")+`
		ORDER BY step_index ASC, id ASC`, args...)
	if err != nil {
		return nil, err
	}
	defer rootRows.Close()

	roots := []TutorialComment{}
	rootIDs := []int64{}
	for rootRows.Next() {
		c, err := scanTutorialCommentRow(rootRows)
		if err != nil {
			return nil, err
		}
		roots = append(roots, c)
		rootIDs = append(rootIDs, c.ID)
	}
	if err := rootRows.Err(); err != nil {
		return nil, err
	}
	if len(roots) == 0 {
		return []TutorialCommentThread{}, nil
	}

	replyRows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at
		FROM tutorial_comments
		WHERE tutorial_id = $1 AND parent_id = ANY($2)
		ORDER BY id ASC`, tutorialID, rootIDs)
	if err != nil {
		return nil, err
	}
	defer replyRows.Close()

	repliesByParent := make(map[int64][]TutorialComment, len(roots))
	for replyRows.Next() {
		r, err := scanTutorialCommentRow(replyRows)
		if err != nil {
			return nil, err
		}
		if r.ParentID != nil {
			repliesByParent[*r.ParentID] = append(repliesByParent[*r.ParentID], r)
		}
	}
	if err := replyRows.Err(); err != nil {
		return nil, err
	}

	out := make([]TutorialCommentThread, 0, len(roots))
	for i := range roots {
		root := &roots[i]
		replies := repliesByParent[root.ID]
		if replies == nil {
			replies = []TutorialComment{}
		}
		out = append(out, TutorialCommentThread{
			Root:    *root,
			Replies: replies,
		})
	}
	return out, nil
}

// ListPendingTutorials returns queued or stale-generating tutorials ordered oldest-first for worker catch-up replay.
func (s *Store) ListPendingTutorials(ctx context.Context, staleAfter time.Duration) ([]Tutorial, error) {
	if staleAfter <= 0 {
		staleAfter = defaultTutorialClaimStale
	}
	rows, err := s.pool.Query(ctx, `
		SELECT `+tutorialColumns+`
		FROM tutorials
		WHERE status = $1
		   OR (status = $2 AND worker_id <> $3 AND (heartbeat_at IS NULL OR heartbeat_at < NOW() - ($4 * INTERVAL '1 millisecond')))
		ORDER BY created_at ASC, id ASC`,
		TutorialStatusRequested, TutorialStatusGenerating, manualWorkerID, staleAfter.Milliseconds())
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []Tutorial{}
	for rows.Next() {
		t, err := scanTutorialRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, t)
	}
	return out, rows.Err()
}

// ListOpenHumanTutorialCommentsAfter returns unanswered human tutorial comments with id > afterID.
func (s *Store) ListOpenHumanTutorialCommentsAfter(ctx context.Context, afterID int64) ([]TutorialComment, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at
		FROM tutorial_comments
		WHERE id > $1
		  AND author = $2
		  AND status = $3
		  AND (
			  parent_id IS NULL
			  OR EXISTS (
				  SELECT 1
				  FROM tutorial_comments p
				  WHERE p.id = tutorial_comments.parent_id
				    AND p.status = $3
			  )
		  )
		  AND NOT EXISTS (
			  SELECT 1
			  FROM tutorial_comments r
			  WHERE r.parent_id = COALESCE(tutorial_comments.parent_id, tutorial_comments.id)
			    AND r.author = $4
			    AND r.id > tutorial_comments.id
		  )
		ORDER BY id ASC`,
		afterID, CommentAuthorHuman, CommentStatusOpen, CommentAuthorAgent)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []TutorialComment{}
	for rows.Next() {
		c, err := scanTutorialCommentRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// ListHumanTutorialCommentsAfter returns human comments on one tutorial with id > afterID for single-tutorial watching.
func (s *Store) ListHumanTutorialCommentsAfter(ctx context.Context, tutorialID string, afterID int64) ([]TutorialComment, error) {
	id := strings.TrimSpace(tutorialID)
	if id == "" {
		return nil, fmt.Errorf("%w: tutorial_id is required", ErrInvalidInput)
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, tutorial_id, step_index, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at
		FROM tutorial_comments
		WHERE tutorial_id = $1 AND id > $2 AND author = $3
		ORDER BY id ASC`, id, afterID, CommentAuthorHuman)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []TutorialComment{}
	for rows.Next() {
		c, err := scanTutorialCommentRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

func validateTutorialStatus(status string) (string, error) {
	clean := strings.TrimSpace(status)
	switch clean {
	case TutorialStatusRequested, TutorialStatusGenerating, TutorialStatusReady, TutorialStatusFailed, TutorialStatusCancelled:
		return clean, nil
	default:
		return "", fmt.Errorf("%w: invalid tutorial status %q", ErrInvalidInput, status)
	}
}

func cleanTutorialText(fieldLabel, raw string, required bool) (string, error) {
	if strings.ContainsRune(raw, 0) {
		return "", fmt.Errorf("%w: binary NUL byte in %s", ErrInvalidInput, fieldLabel)
	}
	clean := strings.TrimSpace(normalizeEscapedNamespaces(raw))
	if required && clean == "" {
		return "", fmt.Errorf("%w: %s is required", ErrInvalidInput, fieldLabel)
	}
	if err := scanLabeledSecrets(fieldLabel, clean); err != nil {
		return "", err
	}
	return clean, nil
}

func validateAndNormalizeTutorialScope(raw *TutorialScope) (TutorialScope, error) {
	if raw == nil {
		return TutorialScope{}, nil
	}
	out := TutorialScope{
		Included: make([]TutorialScopeItem, 0, len(raw.Included)),
		Omitted:  make([]TutorialOmittedItem, 0, len(raw.Omitted)),
	}
	for i, item := range raw.Included {
		title, err := cleanTutorialText(fmt.Sprintf("scope.included[%d].title", i), item.Title, true)
		if err != nil {
			return TutorialScope{}, err
		}
		summary, err := cleanTutorialText(fmt.Sprintf("scope.included[%d].summary", i), item.Summary, true)
		if err != nil {
			return TutorialScope{}, err
		}
		files := make([]string, 0, len(item.Files))
		for _, f := range item.Files {
			cleanPath, err := normalizeReviewPath(f)
			if err != nil {
				return TutorialScope{}, fmt.Errorf("scope.included[%d].files: %w", i, err)
			}
			files = append(files, cleanPath)
		}
		out.Included = append(out.Included, TutorialScopeItem{
			Title:   title,
			Summary: summary,
			Files:   files,
		})
	}
	for i, item := range raw.Omitted {
		title, err := cleanTutorialText(fmt.Sprintf("scope.omitted[%d].title", i), item.Title, true)
		if err != nil {
			return TutorialScope{}, err
		}
		reason, err := cleanTutorialText(fmt.Sprintf("scope.omitted[%d].reason", i), item.Reason, true)
		if err != nil {
			return TutorialScope{}, err
		}
		var revPath string
		if strings.TrimSpace(item.ReviewFilePath) != "" {
			revPath, err = normalizeReviewPath(item.ReviewFilePath)
			if err != nil {
				return TutorialScope{}, fmt.Errorf("scope.omitted[%d].review_file_path: %w", i, err)
			}
		}
		startLine, endLine := item.ReviewStartLine, item.ReviewEndLine
		if startLine < 0 || endLine < 0 {
			return TutorialScope{}, fmt.Errorf("%w: scope.omitted[%d] line numbers must be non-negative", ErrInvalidInput, i)
		}
		if startLine > 0 && endLine == 0 {
			endLine = startLine
		}
		if endLine > 0 && endLine < startLine {
			return TutorialScope{}, fmt.Errorf("%w: scope.omitted[%d] review_end_line precedes review_start_line", ErrInvalidInput, i)
		}
		snippet, err := cleanTutorialText(fmt.Sprintf("scope.omitted[%d].snippet", i), item.Snippet, false)
		if err != nil {
			return TutorialScope{}, err
		}
		out.Omitted = append(out.Omitted, TutorialOmittedItem{
			Title:           title,
			Reason:          reason,
			ReviewFilePath:  revPath,
			ReviewStartLine: startLine,
			ReviewEndLine:   endLine,
			Snippet:         snippet,
		})
	}
	return out, nil
}

func validateAndNormalizeTutorialSources(raw []TutorialSourceGroup) ([]TutorialSourceGroup, error) {
	if len(raw) == 0 {
		return []TutorialSourceGroup{}, nil
	}
	totalLinks := 0
	out := make([]TutorialSourceGroup, 0, len(raw))
	for i, grp := range raw {
		groupName, err := cleanTutorialText(fmt.Sprintf("sources[%d].group", i), grp.Group, true)
		if err != nil {
			return nil, err
		}
		links := make([]TutorialSourceLink, 0, len(grp.Links))
		for j, link := range grp.Links {
			totalLinks++
			if totalLinks > maxTutorialSources {
				return nil, fmt.Errorf("%w: at most %d primary source links allowed", ErrInvalidInput, maxTutorialSources)
			}
			title, err := cleanTutorialText(fmt.Sprintf("sources[%d].links[%d].title", i, j), link.Title, true)
			if err != nil {
				return nil, err
			}
			cleanURL, err := ValidateTutorialExternalURL(link.URL)
			if err != nil {
				return nil, err
			}
			note, err := cleanTutorialText(fmt.Sprintf("sources[%d].links[%d].note", i, j), link.Note, false)
			if err != nil {
				return nil, err
			}
			links = append(links, TutorialSourceLink{
				Title: title,
				URL:   cleanURL,
				Note:  note,
			})
		}
		out = append(out, TutorialSourceGroup{
			Group: groupName,
			Links: links,
		})
	}
	return out, nil
}

func validateAndNormalizeTutorialStepNotes(
	raw []SaveTutorialNotesStepInput,
	existing []TutorialStep,
	filesByStep map[int]map[string]TutorialFile,
) ([]SaveTutorialNotesStepInput, int, error) {
	if len(raw) == 0 {
		return nil, 0, fmt.Errorf("%w: steps are required", ErrInvalidInput)
	}
	existingByIdx := make(map[int]TutorialStep, len(existing))
	for i := range existing {
		st := &existing[i]
		existingByIdx[st.StepIndex] = *st
	}
	seen := make(map[int]struct{}, len(raw))
	out := make([]SaveTutorialNotesStepInput, 0, len(raw))
	sectionCount := 0

	for i, st := range raw {
		if _, ok := existingByIdx[st.StepIndex]; !ok {
			return nil, 0, fmt.Errorf("%w: unknown step_index %d", ErrInvalidInput, st.StepIndex)
		}
		if _, dup := seen[st.StepIndex]; dup {
			return nil, 0, fmt.Errorf("%w: duplicate step_index %d", ErrInvalidInput, st.StepIndex)
		}
		seen[st.StepIndex] = struct{}{}

		title, err := cleanTutorialText(fmt.Sprintf("steps[%d].title", i), st.Title, true)
		if err != nil {
			return nil, 0, err
		}
		summaryMD, err := cleanTutorialText(fmt.Sprintf("steps[%d].summary_md", i), st.SummaryMD, false)
		if err != nil {
			return nil, 0, err
		}
		visuals, err := validateAndNormalizeTutorialVisuals(st.StepIndex, st.Visuals)
		if err != nil {
			return nil, 0, err
		}
		sections, err := validateAndNormalizeTutorialSections(st.StepIndex, st.Sections, filesByStep[st.StepIndex])
		if err != nil {
			return nil, 0, err
		}
		checks, err := validateAndNormalizeTutorialChecks(st.StepIndex, st.Checks)
		if err != nil {
			return nil, 0, err
		}
		sectionCount += len(sections)
		out = append(out, SaveTutorialNotesStepInput{
			StepIndex: st.StepIndex,
			Title:     title,
			SummaryMD: summaryMD,
			Visuals:   visuals,
			Sections:  sections,
			Checks:    checks,
		})
	}
	if len(seen) != len(existing) {
		return nil, 0, fmt.Errorf("%w: steps must cover all %d uploaded steps", ErrInvalidInput, len(existing))
	}
	return out, sectionCount, nil
}

func validateAndNormalizeTutorialVisuals(stepIndex int, raw []TutorialVisual) ([]TutorialVisual, error) {
	if len(raw) > maxTutorialVisualsPerStep {
		return nil, fmt.Errorf("%w: step %d allows at most %d visuals", ErrInvalidInput, stepIndex, maxTutorialVisualsPerStep)
	}
	out := make([]TutorialVisual, 0, len(raw))
	for i, v := range raw {
		kind := strings.TrimSpace(v.Kind)
		title, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].title", stepIndex, i), v.Title, false)
		if err != nil {
			return nil, err
		}
		subtitle, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].subtitle", stepIndex, i), v.Subtitle, false)
		if err != nil {
			return nil, err
		}
		item := TutorialVisual{
			Kind:     kind,
			Title:    title,
			Subtitle: subtitle,
		}
		switch kind {
		case TutorialVisualKindDiagram:
			if v.Diagram == nil {
				return nil, fmt.Errorf("%w: step %d visuals[%d] kind=diagram requires diagram", ErrInvalidInput, stepIndex, i)
			}
			diag, err := normalizeReviewDiagram(v.Diagram)
			if err != nil {
				return nil, err
			}
			item.Diagram = diag
		case TutorialVisualKindComparison:
			cards, err := validateTutorialCards(stepIndex, i, v.Cards)
			if err != nil {
				return nil, err
			}
			item.Cards = cards
		case TutorialVisualKindExplorer:
			exp, err := validateTutorialExplorer(stepIndex, i, v.Explorer)
			if err != nil {
				return nil, err
			}
			item.Explorer = exp
		default:
			return nil, fmt.Errorf("%w: step %d invalid visual kind %q", ErrInvalidInput, stepIndex, v.Kind)
		}
		out = append(out, item)
	}
	return out, nil
}

func validateTutorialCards(stepIndex, visualIndex int, raw []TutorialComparisonCard) ([]TutorialComparisonCard, error) {
	if len(raw) == 0 || len(raw) > maxTutorialCards {
		return nil, fmt.Errorf("%w: step %d visuals[%d] comparison requires 1 to %d cards", ErrInvalidInput, stepIndex, visualIndex, maxTutorialCards)
	}
	out := make([]TutorialComparisonCard, 0, len(raw))
	for j, c := range raw {
		title, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].cards[%d].title", stepIndex, visualIndex, j), c.Title, true)
		if err != nil {
			return nil, err
		}
		tone, err := validateDiagramEnum(fmt.Sprintf("step %d visuals[%d].cards[%d].tone", stepIndex, visualIndex, j), c.Tone, []string{"neutral", "blue", "green", "amber", "red", "purple"})
		if err != nil {
			return nil, err
		}
		summary, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].cards[%d].summary", stepIndex, visualIndex, j), c.Summary, true)
		if err != nil {
			return nil, err
		}
		points := make([]string, 0, len(c.Points))
		for k, p := range c.Points {
			cleanP, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].cards[%d].points[%d]", stepIndex, visualIndex, j, k), p, true)
			if err != nil {
				return nil, err
			}
			points = append(points, cleanP)
		}
		out = append(out, TutorialComparisonCard{
			Title:   title,
			Tone:    tone,
			Summary: summary,
			Points:  points,
		})
	}
	return out, nil
}

func validateTutorialExplorer(stepIndex, visualIndex int, raw *TutorialExplorer) (*TutorialExplorer, error) {
	if raw == nil {
		return nil, fmt.Errorf("%w: step %d visuals[%d] kind=explorer requires explorer", ErrInvalidInput, stepIndex, visualIndex)
	}
	mode := strings.TrimSpace(raw.Mode)
	switch mode {
	case TutorialExplorerModeLayout, TutorialExplorerModeMatrix, TutorialExplorerModePresets:
	default:
		return nil, fmt.Errorf("%w: step %d invalid explorer mode %q", ErrInvalidInput, stepIndex, raw.Mode)
	}
	if len(raw.Items) == 0 || len(raw.Items) > maxTutorialExplorerItems {
		return nil, fmt.Errorf("%w: step %d explorer requires 1 to %d items", ErrInvalidInput, stepIndex, maxTutorialExplorerItems)
	}
	prompt, err := cleanTutorialText(fmt.Sprintf("step %d visuals[%d].explorer.prompt", stepIndex, visualIndex), raw.Prompt, false)
	if err != nil {
		return nil, err
	}
	seenIDs := make(map[string]struct{}, len(raw.Items))
	items := make([]TutorialExplorerItem, 0, len(raw.Items))
	for j, it := range raw.Items {
		itemID, err := cleanTutorialText(fmt.Sprintf("step %d explorer.items[%d].id", stepIndex, j), it.ID, true)
		if err != nil {
			return nil, err
		}
		if _, dup := seenIDs[itemID]; dup {
			return nil, fmt.Errorf("%w: step %d duplicate explorer item id %q", ErrInvalidInput, stepIndex, itemID)
		}
		seenIDs[itemID] = struct{}{}
		label, err := cleanTutorialText(fmt.Sprintf("step %d explorer.items[%d].label", stepIndex, j), it.Label, true)
		if err != nil {
			return nil, err
		}
		meta, err := cleanTutorialText(fmt.Sprintf("step %d explorer.items[%d].meta", stepIndex, j), it.Meta, false)
		if err != nil {
			return nil, err
		}
		tone, err := validateDiagramEnum(fmt.Sprintf("step %d explorer.items[%d].tone", stepIndex, j), it.Tone, []string{"neutral", "blue", "green", "amber", "red", "purple"})
		if err != nil {
			return nil, err
		}
		detailMD, err := cleanTutorialText(fmt.Sprintf("step %d explorer.items[%d].detail_md", stepIndex, j), it.DetailMD, true)
		if err != nil {
			return nil, err
		}
		steps := make([]string, 0, len(it.Steps))
		for k, sLine := range it.Steps {
			cleanStep, err := cleanTutorialText(fmt.Sprintf("step %d explorer.items[%d].steps[%d]", stepIndex, j, k), sLine, true)
			if err != nil {
				return nil, err
			}
			steps = append(steps, cleanStep)
		}
		items = append(items, TutorialExplorerItem{
			ID:       itemID,
			Label:    label,
			Meta:     meta,
			Tone:     tone,
			DetailMD: detailMD,
			Steps:    steps,
		})
	}
	return &TutorialExplorer{
		Mode:   mode,
		Prompt: prompt,
		Items:  items,
	}, nil
}

func validateAndNormalizeTutorialSections(stepIndex int, raw []TutorialSection, stepFiles map[string]TutorialFile) ([]TutorialSection, error) {
	seenIDs := make(map[string]struct{}, len(raw))
	out := make([]TutorialSection, 0, len(raw))
	for i := range raw {
		sec := &raw[i]
		secID, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].id", stepIndex, i), sec.ID, true)
		if err != nil {
			return nil, err
		}
		if _, dup := seenIDs[secID]; dup {
			return nil, fmt.Errorf("%w: step %d duplicate section id %q", ErrInvalidInput, stepIndex, secID)
		}
		seenIDs[secID] = struct{}{}

		title, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].title", stepIndex, i), sec.Title, true)
		if err != nil {
			return nil, err
		}
		introMD, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].intro_md", stepIndex, i), sec.IntroMD, false)
		if err != nil {
			return nil, err
		}
		afterMD, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].after_md", stepIndex, i), sec.AfterMD, false)
		if err != nil {
			return nil, err
		}
		hintMD, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].hint_md", stepIndex, i), sec.HintMD, false)
		if err != nil {
			return nil, err
		}
		cmd, err := cleanTutorialText(fmt.Sprintf("step %d sections[%d].command", stepIndex, i), sec.Command, false)
		if err != nil {
			return nil, err
		}

		var filePath string
		startLine, endLine := sec.StartLine, sec.EndLine
		if strings.TrimSpace(sec.FilePath) != "" {
			filePath, err = normalizeReviewPath(sec.FilePath)
			if err != nil {
				return nil, fmt.Errorf("step %d sections[%d]: %w", stepIndex, i, err)
			}
			f, ok := stepFiles[filePath]
			if !ok {
				return nil, fmt.Errorf("%w: step %d section %q references unknown file %q", ErrInvalidInput, stepIndex, secID, filePath)
			}
			if f.ChangeType == FileChangeDeleted {
				return nil, fmt.Errorf("%w: step %d section %q cannot slice deleted file %q", ErrInvalidInput, stepIndex, secID, filePath)
			}
			lineCount := CountLines(f.AfterContent)
			if startLine < 1 || endLine < startLine || endLine > lineCount {
				return nil, fmt.Errorf("%w: step %d section %q lines %d-%d out of bounds for %s (1-%d)", ErrInvalidInput, stepIndex, secID, startLine, endLine, filePath, lineCount)
			}
		} else if startLine != 0 || endLine != 0 {
			return nil, fmt.Errorf("%w: step %d section %q with line range requires file_path", ErrInvalidInput, stepIndex, secID)
		}

		callouts := make([]TutorialCallout, 0, len(sec.Callouts))
		for j, c := range sec.Callouts {
			kind := strings.TrimSpace(c.Kind)
			switch kind {
			case TutorialCalloutKindBreaksIfSkipped, TutorialCalloutKindInvariant, TutorialCalloutKindGotcha, TutorialCalloutKindTip:
			default:
				return nil, fmt.Errorf("%w: step %d section %q invalid callout kind %q", ErrInvalidInput, stepIndex, secID, c.Kind)
			}
			cTitle, err := cleanTutorialText(fmt.Sprintf("step %d section %s callouts[%d].title", stepIndex, secID, j), c.Title, true)
			if err != nil {
				return nil, err
			}
			cBody, err := cleanTutorialText(fmt.Sprintf("step %d section %s callouts[%d].body_md", stepIndex, secID, j), c.BodyMD, true)
			if err != nil {
				return nil, err
			}
			callouts = append(callouts, TutorialCallout{
				Kind:   kind,
				Title:  cTitle,
				BodyMD: cBody,
			})
		}

		out = append(out, TutorialSection{
			ID:        secID,
			Title:     title,
			FilePath:  filePath,
			StartLine: startLine,
			EndLine:   endLine,
			IntroMD:   introMD,
			AfterMD:   afterMD,
			HintMD:    hintMD,
			Command:   cmd,
			Callouts:  callouts,
		})
	}
	return out, nil
}

func validateAndNormalizeTutorialChecks(stepIndex int, raw []TutorialCheck) ([]TutorialCheck, error) {
	out := make([]TutorialCheck, 0, len(raw))
	for i, c := range raw {
		cmd, err := cleanTutorialText(fmt.Sprintf("step %d checks[%d].command", stepIndex, i), c.Command, true)
		if err != nil {
			return nil, err
		}
		excerpt, err := cleanTutorialText(fmt.Sprintf("step %d checks[%d].output_excerpt", stepIndex, i), c.OutputExcerpt, false)
		if err != nil {
			return nil, err
		}
		out = append(out, TutorialCheck{
			Command:       cmd,
			Passed:        c.Passed,
			OutputExcerpt: excerpt,
		})
	}
	return out, nil
}

func validateAndNormalizeTutorialNotes(raw []TutorialNoteInput, filesByStep map[int]map[string]TutorialFile) ([]TutorialNoteInput, error) {
	hasOrder := slices.ContainsFunc(raw, func(n TutorialNoteInput) bool {
		return n.OrderIndex != 0
	})
	out := make([]TutorialNoteInput, 0, len(raw))
	for i, n := range raw {
		stepFiles, ok := filesByStep[n.StepIndex]
		if !ok {
			return nil, fmt.Errorf("%w: note[%d] references unknown step_index %d", ErrInvalidInput, i, n.StepIndex)
		}
		cleanPath, err := normalizeReviewPath(n.FilePath)
		if err != nil {
			return nil, fmt.Errorf("note[%d]: %w", i, err)
		}
		f, ok := stepFiles[cleanPath]
		if !ok {
			return nil, fmt.Errorf("%w: note[%d] references unknown file %q in step %d", ErrInvalidInput, i, cleanPath, n.StepIndex)
		}
		if f.ChangeType == FileChangeDeleted {
			return nil, fmt.Errorf("%w: note[%d] cannot anchor to deleted file %q in step %d", ErrInvalidInput, i, cleanPath, n.StepIndex)
		}
		lineCount := CountLines(f.AfterContent)
		if n.StartLine < 1 || n.EndLine < n.StartLine || n.EndLine > lineCount {
			return nil, fmt.Errorf("%w: note[%d] line range %d-%d out of bounds for step %d %s (1-%d)", ErrInvalidInput, i, n.StartLine, n.EndLine, n.StepIndex, cleanPath, lineCount)
		}
		cat := cmp.Or(strings.TrimSpace(n.Category), TutorialNoteCategoryWhy)
		switch cat {
		case TutorialNoteCategoryWhy, TutorialNoteCategoryInvariant, TutorialNoteCategoryGotcha, TutorialNoteCategorySkipRisk:
		default:
			return nil, fmt.Errorf("%w: note[%d] invalid category %q", ErrInvalidInput, i, n.Category)
		}
		bodyMD, err := cleanTutorialText(fmt.Sprintf("notes[%d].body_md", i), n.BodyMD, true)
		if err != nil {
			return nil, err
		}
		refs, err := normalizeReviewCodeReferences(n.References)
		if err != nil {
			return nil, fmt.Errorf("note[%d]: %w", i, err)
		}
		orderIdx := n.OrderIndex
		if !hasOrder {
			orderIdx = i + 1
		}
		out = append(out, TutorialNoteInput{
			StepIndex:  n.StepIndex,
			FilePath:   cleanPath,
			StartLine:  n.StartLine,
			EndLine:    n.EndLine,
			OrderIndex: orderIdx,
			Category:   cat,
			BodyMD:     bodyMD,
			References: refs,
		})
	}
	return out, nil
}

func listTutorialStepsQuerier(ctx context.Context, q rowsQuerier, tutorialID string) ([]TutorialStep, error) {
	stepRows, err := q.Query(ctx, `
		SELECT id, tutorial_id, step_index, title, summary_md, commit_sha, completed, visuals_json, sections_json, checks_json, created_at
		FROM tutorial_steps
		WHERE tutorial_id = $1
		ORDER BY step_index ASC`, tutorialID)
	if err != nil {
		return nil, err
	}
	defer stepRows.Close()

	steps := []TutorialStep{}
	for stepRows.Next() {
		st, err := scanTutorialStepRow(stepRows)
		if err != nil {
			return nil, err
		}
		steps = append(steps, st)
	}
	if err := stepRows.Err(); err != nil {
		return nil, err
	}
	return steps, nil
}

func loadTutorialStepsAndFilesQuerier(ctx context.Context, q rowsQuerier, tutorialID string) ([]TutorialStep, []TutorialFile, error) {
	steps, err := listTutorialStepsQuerier(ctx, q, tutorialID)
	if err != nil {
		return nil, nil, err
	}

	fileRows, err := q.Query(ctx, `
		SELECT id, tutorial_id, step_index, path, change_type, language, added_lines, deleted_lines, before_content, after_content, unified_diff
		FROM tutorial_files
		WHERE tutorial_id = $1
		ORDER BY step_index ASC, path ASC`, tutorialID)
	if err != nil {
		return nil, nil, err
	}
	defer fileRows.Close()

	files := []TutorialFile{}
	for fileRows.Next() {
		var f TutorialFile
		if err := fileRows.Scan(
			&f.ID, &f.TutorialID, &f.StepIndex, &f.Path, &f.ChangeType, &f.Language,
			&f.AddedLines, &f.DeletedLines, &f.BeforeContent, &f.AfterContent, &f.UnifiedDiff,
		); err != nil {
			return nil, nil, err
		}
		files = append(files, f)
	}
	if err := fileRows.Err(); err != nil {
		return nil, nil, err
	}
	return steps, files, nil
}

func listTutorialNotes(ctx context.Context, q rowsQuerier, tutorialID string) ([]TutorialNote, error) {
	rows, err := q.Query(ctx, `
		SELECT id, tutorial_id, step_index, file_path, start_line, end_line, order_index, category, body_md, references_json, created_at
		FROM tutorial_notes
		WHERE tutorial_id = $1
		ORDER BY step_index ASC, order_index ASC, id ASC`, tutorialID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	notes := []TutorialNote{}
	for rows.Next() {
		var (
			n       TutorialNote
			refsRaw []byte
		)
		if err := rows.Scan(
			&n.ID, &n.TutorialID, &n.StepIndex, &n.FilePath, &n.StartLine, &n.EndLine,
			&n.OrderIndex, &n.Category, &n.BodyMD, &refsRaw, &n.CreatedAt,
		); err != nil {
			return nil, err
		}
		if err := unmarshalJSONSlice(refsRaw, &n.References); err != nil {
			return nil, fmt.Errorf("unmarshal tutorial note references: %w", err)
		}
		notes = append(notes, n)
	}
	return notes, rows.Err()
}

func indexTutorialFilesByStep(files []TutorialFile) map[int]map[string]TutorialFile {
	out := make(map[int]map[string]TutorialFile)
	for i := range files {
		f := &files[i]
		byPath := out[f.StepIndex]
		if byPath == nil {
			byPath = make(map[string]TutorialFile)
			out[f.StepIndex] = byPath
		}
		byPath[f.Path] = *f
	}
	return out
}

func scanTutorialRow(row pgx.Row) (Tutorial, error) {
	var (
		t         Tutorial
		scopeRaw  []byte
		diagRaw   []byte
		sourceRaw []byte
	)
	if err := row.Scan(
		&t.ID, &t.ReviewID, &t.Project, &t.Title, &t.Subtitle, &t.Language, &t.FocusPrompt,
		&t.Status, &t.StatusMessage, &t.ErrorMessage, &t.OverviewMD, &scopeRaw, &diagRaw,
		&sourceRaw, &t.SourceAgent, &t.SourceConversationID, &t.WorkerID, &t.ClaimToken, &t.HeartbeatAt,
		&t.CreatedAt, &t.UpdatedAt,
	); err != nil {
		return Tutorial{}, err
	}
	if err := unmarshalTutorialJSONColumns(scopeRaw, diagRaw, sourceRaw, &t); err != nil {
		return Tutorial{}, err
	}
	return t, nil
}

func unmarshalTutorialJSONColumns(scopeRaw, diagRaw, sourceRaw []byte, dst *Tutorial) error {
	if len(scopeRaw) > 0 {
		if err := json.Unmarshal(scopeRaw, &dst.Scope); err != nil {
			return fmt.Errorf("unmarshal tutorial scope: %w", err)
		}
	}
	if len(diagRaw) > 0 {
		var diag ReviewDiagram
		if err := json.Unmarshal(diagRaw, &diag); err != nil {
			return fmt.Errorf("unmarshal tutorial diagram: %w", err)
		}
		dst.Diagram = &diag
	}
	if err := unmarshalJSONSlice(sourceRaw, &dst.Sources); err != nil {
		return fmt.Errorf("unmarshal tutorial sources: %w", err)
	}
	return nil
}

func scanTutorialStepRow(row pgx.Row) (TutorialStep, error) {
	var (
		st          TutorialStep
		visualsRaw  []byte
		sectionsRaw []byte
		checksRaw   []byte
	)
	if err := row.Scan(
		&st.ID, &st.TutorialID, &st.StepIndex, &st.Title, &st.SummaryMD, &st.CommitSHA,
		&st.Completed, &visualsRaw, &sectionsRaw, &checksRaw, &st.CreatedAt,
	); err != nil {
		return TutorialStep{}, err
	}
	if err := unmarshalJSONSlice(visualsRaw, &st.Visuals); err != nil {
		return TutorialStep{}, fmt.Errorf("unmarshal step visuals: %w", err)
	}
	if err := unmarshalJSONSlice(sectionsRaw, &st.Sections); err != nil {
		return TutorialStep{}, fmt.Errorf("unmarshal step sections: %w", err)
	}
	if err := unmarshalJSONSlice(checksRaw, &st.Checks); err != nil {
		return TutorialStep{}, fmt.Errorf("unmarshal step checks: %w", err)
	}
	return st, nil
}

func scanTutorialCommentRow(row pgx.Row) (TutorialComment, error) {
	var (
		c       TutorialComment
		refsRaw []byte
	)
	if err := row.Scan(
		&c.ID, &c.TutorialID, &c.StepIndex, &c.ParentID, &c.FilePath, &c.Side,
		&c.StartLine, &c.EndLine, &c.CodeSnippet, &c.Author, &c.Body, &c.Status,
		&refsRaw, &c.CreatedAt, &c.UpdatedAt,
	); err != nil {
		return TutorialComment{}, err
	}
	if err := unmarshalJSONSlice(refsRaw, &c.References); err != nil {
		return TutorialComment{}, fmt.Errorf("unmarshal tutorial comment references: %w", err)
	}
	return c, nil
}

func unmarshalJSONSlice[T any](raw []byte, dst *[]T) error {
	if len(raw) == 0 {
		*dst = nil
		return nil
	}
	return json.Unmarshal(raw, dst)
}
