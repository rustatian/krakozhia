package store

import (
	"cmp"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"path"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"

	"github.com/rustatian/krakozhia/internal/secrets"
)

// Review lifecycle, revision, file, side, author, and comment status values.
const (
	ReviewStatusDraft            = "draft"
	ReviewStatusOpen             = "open"
	ReviewStatusChangesRequested = "changes_requested"
	ReviewStatusApproved         = "approved"
	ReviewStatusArchived         = "archived"

	RevisionStatusDraft = "draft"
	RevisionStatusReady = "ready"

	SnapshotOriginCommit      = "commit"
	SnapshotOriginWorkingTree = "working_tree"

	FileChangeAdded    = "added"
	FileChangeModified = "modified"
	FileChangeDeleted  = "deleted"
	FileChangeRenamed  = "renamed"
	FileChangeContext  = "context"

	SideAfter   = "after"
	SideBefore  = "before"
	SideFile    = "file"
	SideGeneral = "general"

	CommentAuthorHuman = "human"
	CommentAuthorAgent = "agent"

	CommentStatusOpen      = "open"
	CommentStatusAddressed = "addressed"
	CommentStatusResolved  = "resolved"

	maxCommentReferences     = 12
	maxReferenceSnippetBytes = 8 << 10
	maxDiagramGroups         = 16
	maxDiagramNodes          = 64
	maxDiagramEdges          = 128
	reviewWhyNoteColumns     = `id, review_id, revision, file_path, side, start_line, end_line, order_index, category, body_md, references_json, created_at`
	reviewCommentColumns     = `id, review_id, revision, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json, created_at, updated_at`
)

// Review holds top-level metadata for a pre-push interactive code review.
type Review struct {
	ID              string    `json:"id"`
	Project         string    `json:"project"`
	RepoFullName    string    `json:"repo_full_name,omitempty"`
	Title           string    `json:"title"`
	Branch          string    `json:"branch"`
	BaseRef         string    `json:"base_ref"`
	BaseSHA         string    `json:"base_sha"`
	DesignDocID     string    `json:"design_doc_id,omitempty"`
	Status          string    `json:"status"`
	CurrentRevision int       `json:"current_revision"`
	CreatedAt       time.Time `json:"created_at"`
	UpdatedAt       time.Time `json:"updated_at"`
}

// ReviewSummary extends Review with list-view aggregate counts.
type ReviewSummary struct {
	Review
	FileCount            int                 `json:"file_count"`
	AddedLines           int                 `json:"added_lines"`
	DeletedLines         int                 `json:"deleted_lines"`
	OpenCommentCount     int                 `json:"open_comment_count"`
	LatestRevisionStatus string              `json:"latest_revision_status"`
	AuditSummary         *ReviewAuditSummary `json:"audit_summary,omitempty"`
}

// ReviewRevisionInfo summarizes one uploaded revision of a review.
type ReviewRevisionInfo struct {
	Revision      int       `json:"revision"`
	HeadSHA       string    `json:"head_sha"`
	StepSummaryMD string    `json:"step_summary_md,omitempty"`
	Status        string    `json:"status"`
	SourceAgent   string    `json:"source_agent,omitempty"`
	CreatedAt     time.Time `json:"created_at"`
}

// ReviewTestEntry records one verified test or check command result attached to a revision.
type ReviewTestEntry struct {
	Command string `json:"command"`
	Scope   string `json:"scope,omitempty"`
	Passed  bool   `json:"passed"`
	Summary string `json:"summary,omitempty"`
}

// ReviewDiagramGroup represents one swimlane container inside a structured review diagram.
type ReviewDiagramGroup struct {
	ID    string `json:"id" jsonschema:"Unique group identifier within the diagram"`
	Title string `json:"title" jsonschema:"Display title of the diagram lane"`
	Tone  string `json:"tone,omitempty" jsonschema:"Optional lane tone: neutral (default), blue, green, amber, red, or purple"`
}

// ReviewDiagramNode represents one step card inside a structured review diagram.
type ReviewDiagramNode struct {
	ID         string                `json:"id" jsonschema:"Unique node identifier within the diagram"`
	Group      string                `json:"group,omitempty" jsonschema:"Optional group id placing this node inside a swimlane"`
	Label      string                `json:"label" jsonschema:"Primary node label (method, type, or short action; symbol tokens style as inline code and resolve cross-file previews)"`
	Detail     string                `json:"detail,omitempty" jsonschema:"Concise 1 to 2 sentence explanation of what this step does and why it exists (shown inside the diagram node card)"`
	Role       string                `json:"role,omitempty" jsonschema:"Optional semantic badge role: default, entry, guard, io, warn, error, or shutdown"`
	References []ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code excerpts for symbols declared outside the review diff"`
}

// ReviewDiagramEdge represents one directed connection between two diagram nodes.
type ReviewDiagramEdge struct {
	From  string `json:"from" jsonschema:"Source node id"`
	To    string `json:"to" jsonschema:"Target node id"`
	Label string `json:"label,omitempty" jsonschema:"Optional short connector label"`
	Style string `json:"style,omitempty" jsonschema:"Optional connector style: solid (default) or dashed"`
}

// ReviewDiagram holds a native structured flow diagram attached to a review revision.
type ReviewDiagram struct {
	Title     string               `json:"title,omitempty" jsonschema:"Optional diagram title"`
	Subtitle  string               `json:"subtitle,omitempty" jsonschema:"Optional one-sentence diagram summary"`
	Direction string               `json:"direction,omitempty" jsonschema:"Preferred layout direction: lr (default) or tb"`
	Groups    []ReviewDiagramGroup `json:"groups,omitempty" jsonschema:"Optional swimlane containers grouping related nodes"`
	Nodes     []ReviewDiagramNode  `json:"nodes" jsonschema:"Ordered step nodes rendered in the diagram (1 to 64 nodes; include a concise 1 to 2 sentence detail explaining each step)"`
	Edges     []ReviewDiagramEdge  `json:"edges,omitempty" jsonschema:"Optional directed connections between nodes"`
}

// ReviewRevision holds summary, step summary, tests, reading order, and diagram metadata for one revision.
type ReviewRevision struct {
	ReviewID             string            `json:"review_id"`
	Revision             int               `json:"revision"`
	BaseSHA              string            `json:"base_sha,omitempty"`
	HeadSHA              string            `json:"head_sha"`
	SummaryMD            string            `json:"summary_md"`
	StepSummaryMD        string            `json:"step_summary_md,omitempty"`
	Tests                []ReviewTestEntry `json:"tests"`
	ReadingOrder         []string          `json:"reading_order"`
	Diagram              *ReviewDiagram    `json:"diagram,omitempty"`
	DiagramMermaid       string            `json:"diagram_mermaid,omitempty"`
	GuidanceFromRevision int               `json:"guidance_from_revision,omitzero"`
	SnapshotOrigin       string            `json:"snapshot_origin,omitempty"`
	Status               string            `json:"status"`
	SourceAgent          string            `json:"source_agent,omitempty"`
	CreatedAt            time.Time         `json:"created_at"`
}

// ReviewFile holds diff and full-file snapshots for one file in a review revision.
type ReviewFile struct {
	ID            int64  `json:"id"`
	ReviewID      string `json:"review_id"`
	Revision      int    `json:"revision"`
	Path          string `json:"path"`
	OldPath       string `json:"old_path,omitempty"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	AddedLines    int    `json:"added_lines"`
	DeletedLines  int    `json:"deleted_lines"`
	BeforeContent string `json:"before_content"`
	AfterContent  string `json:"after_content"`
	BeforeSHA     string `json:"before_sha,omitempty"`
	AfterSHA      string `json:"after_sha,omitempty"`
	UnifiedDiff   string `json:"unified_diff"`
	OmittedReason string `json:"omitted_reason,omitempty"`
	Viewed        bool   `json:"viewed"`
}

// ReviewWhyNote stores one agent rationale annotation anchored to a file or line span.
type ReviewWhyNote struct {
	ID         int64                 `json:"id"`
	ReviewID   string                `json:"review_id"`
	Revision   int                   `json:"revision"`
	FilePath   string                `json:"file_path"`
	Side       string                `json:"side"`
	StartLine  int                   `json:"start_line"`
	EndLine    int                   `json:"end_line"`
	OrderIndex int                   `json:"order_index"`
	Category   string                `json:"category,omitempty"`
	BodyMD     string                `json:"body_md"`
	References []ReviewCodeReference `json:"references,omitempty"`
	CreatedAt  time.Time             `json:"created_at"`
}

// ReviewCodeReference attaches a collapsible code snippet from any repository file to a comment.
type ReviewCodeReference struct {
	FilePath  string `json:"file_path" jsonschema:"Repository-relative file path (for example crates/config/src/pool.rs)"`
	Symbol    string `json:"symbol,omitempty" jsonschema:"Optional symbol, function, or struct name shown on the collapsed chip (for example PoolSettings)"`
	StartLine int    `json:"start_line,omitzero" jsonschema:"1-based starting line number of snippet (0 if unknown)"`
	EndLine   int    `json:"end_line,omitzero" jsonschema:"1-based ending line number of snippet (defaults to start_line when start_line > 0)"`
	Snippet   string `json:"snippet" jsonschema:"Short verbatim code excerpt (at most ~40 lines) displayed when the reviewer expands the reference"`
}

// ReviewComment represents one root comment thread or single-level reply.
type ReviewComment struct {
	ID          int64                 `json:"id"`
	ReviewID    string                `json:"review_id"`
	Revision    int                   `json:"revision"`
	ParentID    *int64                `json:"parent_id,omitempty"`
	FilePath    string                `json:"file_path,omitempty"`
	Side        string                `json:"side"`
	StartLine   int                   `json:"start_line"`
	EndLine     int                   `json:"end_line"`
	CodeSnippet string                `json:"code_snippet,omitempty"`
	Author      string                `json:"author"`
	Body        string                `json:"body"`
	Status      string                `json:"status"`
	References  []ReviewCodeReference `json:"references,omitempty"`
	CreatedAt   time.Time             `json:"created_at"`
	UpdatedAt   time.Time             `json:"updated_at"`
}

// ReviewCommentThread groups a root comment with its replies and overlapping WHY notes.
type ReviewCommentThread struct {
	Root           ReviewComment   `json:"root"`
	Replies        []ReviewComment `json:"replies"`
	NearbyWhyNotes []ReviewWhyNote `json:"nearby_why_notes"`
}

// ReviewFileMeta holds metadata for one file in a review revision without its full text contents.
type ReviewFileMeta struct {
	ID            int64  `json:"id"`
	ReviewID      string `json:"review_id"`
	Revision      int    `json:"revision"`
	Path          string `json:"path"`
	OldPath       string `json:"old_path,omitempty"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	AddedLines    int    `json:"added_lines"`
	DeletedLines  int    `json:"deleted_lines"`
	BeforeSHA     string `json:"before_sha,omitempty"`
	AfterSHA      string `json:"after_sha,omitempty"`
	OmittedReason string `json:"omitted_reason,omitempty"`
	Viewed        bool   `json:"viewed"`
}

// ReviewPageData contains lightweight metadata for rendering the review workbench without file bodies.
type ReviewPageData struct {
	Review      Review                `json:"review"`
	DesignDoc   *Document             `json:"design_doc,omitempty"`
	Revisions   []ReviewRevisionInfo  `json:"revisions"`
	Revision    ReviewRevision        `json:"revision"`
	Files       []ReviewFileMeta      `json:"files"`
	Comments    []ReviewCommentThread `json:"comments"`
	LatestAudit *ReviewAuditDetail    `json:"latest_audit,omitempty"`
}

// ReviewDetail contains the complete payload for rendering one review revision.
type ReviewDetail struct {
	Review      Review                `json:"review"`
	Revisions   []ReviewRevisionInfo  `json:"revisions"`
	Revision    ReviewRevision        `json:"revision"`
	Files       []ReviewFile          `json:"files"`
	WhyNotes    []ReviewWhyNote       `json:"why_notes"`
	Comments    []ReviewCommentThread `json:"comments"`
	LatestAudit *ReviewAuditDetail    `json:"latest_audit,omitempty"`
}

// ReviewFileInput specifies one changed or reference file in a snapshot upload.
type ReviewFileInput struct {
	Path          string `json:"path"`
	OldPath       string `json:"old_path,omitempty"`
	ChangeType    string `json:"change_type"`
	Language      string `json:"language,omitempty"`
	AddedLines    int    `json:"added_lines,omitzero"`
	DeletedLines  int    `json:"deleted_lines,omitzero"`
	BeforeContent string `json:"before_content,omitempty"`
	AfterContent  string `json:"after_content,omitempty"`
	BeforeSHA     string `json:"before_sha,omitempty"`
	AfterSHA      string `json:"after_sha,omitempty"`
	UnifiedDiff   string `json:"unified_diff,omitempty"`
	OmittedReason string `json:"omitted_reason,omitempty"`
}

// CreateReviewInput specifies a new review and Revision 1 snapshot.
type CreateReviewInput struct {
	Project        string            `json:"project"`
	RepoFullName   string            `json:"repo_full_name,omitempty"`
	Title          string            `json:"title"`
	Branch         string            `json:"branch,omitempty"`
	BaseRef        string            `json:"base_ref,omitempty"`
	BaseSHA        string            `json:"base_sha,omitempty"`
	HeadSHA        string            `json:"head_sha,omitempty"`
	DesignDocID    string            `json:"design_doc_id,omitempty"`
	SnapshotOrigin string            `json:"snapshot_origin,omitempty"`
	SourceAgent    string            `json:"source_agent,omitempty"`
	Files          []ReviewFileInput `json:"files"`
}

// AddReviewRevisionInput specifies a new snapshot revision for an existing review.
type AddReviewRevisionInput struct {
	ReviewID       string            `json:"review_id"`
	RepoFullName   string            `json:"repo_full_name,omitempty"`
	Title          string            `json:"title,omitempty"`
	BaseSHA        string            `json:"base_sha,omitempty"`
	HeadSHA        string            `json:"head_sha,omitempty"`
	DesignDocID    string            `json:"design_doc_id,omitempty"`
	SnapshotOrigin string            `json:"snapshot_origin,omitempty"`
	SourceAgent    string            `json:"source_agent,omitempty"`
	Files          []ReviewFileInput `json:"files"`
}

// SyncReviewRevisionInput stores a synced branch snapshot directly as a ready revision.
type SyncReviewRevisionInput struct {
	ReviewID      string
	RepoFullName  string
	BaseSHA       string
	HeadSHA       string
	StepSummaryMD string
	SourceAgent   string
	Files         []ReviewFileInput
}

// SyncReviewRevisionResult describes the outcome of a server-side branch sync.
type SyncReviewRevisionResult struct {
	ID       string
	Project  string
	Revision int
	HeadSHA  string
	BaseSHA  string
	Status   string
	Synced   bool
	UpToDate bool
}

// ReviewSyncState holds the review metadata and latest revision files needed to sync a branch.
type ReviewSyncState struct {
	Review         Review
	BaseSHA        string
	HeadSHA        string
	SnapshotOrigin string
	Files          []ReviewFile
}

// ReviewFileManifest summarizes one persisted file and its parsed diff hunks.
type ReviewFileManifest struct {
	ID            int64      `json:"id"`
	Path          string     `json:"path"`
	OldPath       string     `json:"old_path,omitempty"`
	ChangeType    string     `json:"change_type"`
	AddedLines    int        `json:"added_lines"`
	DeletedLines  int        `json:"deleted_lines"`
	OmittedReason string     `json:"omitted_reason,omitempty"`
	Hunks         []DiffHunk `json:"hunks"`
}

// CreateReviewResult reports the created review revision and diff hunk manifest.
type CreateReviewResult struct {
	ID       string               `json:"id"`
	Project  string               `json:"project"`
	Revision int                  `json:"revision"`
	Status   string               `json:"status"`
	Files    []ReviewFileManifest `json:"files"`
}

// ReviewWhyNoteInput specifies one WHY annotation attached to a review revision.
type ReviewWhyNoteInput struct {
	FilePath   string                `json:"file_path" jsonschema:"Repository-relative path matching an uploaded file"`
	Side       string                `json:"side" jsonschema:"Target side: after (default for added/modified lines), before (pure deletions), or file (whole file)"`
	StartLine  int                   `json:"start_line" jsonschema:"1-based start line for after/before notes; 0 for file notes"`
	EndLine    int                   `json:"end_line" jsonschema:"1-based inclusive end line for after/before notes; 0 for file notes"`
	OrderIndex int                   `json:"order_index,omitzero" jsonschema:"Optional reading order index"`
	Category   string                `json:"category,omitempty" jsonschema:"Optional short category tag (for example safety, perf, api, test)"`
	BodyMD     string                `json:"body_md" jsonschema:"Concise Markdown WHY explanation"`
	References []ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code excerpts for referenced files or symbols outside the diff so reviewers can expand them inline inside the WHY card"`
}

// SaveReviewNotesInput attaches structured summary, step summary, test verification, reading order, and WHY notes.
type SaveReviewNotesInput struct {
	ReviewID       string               `json:"review_id"`
	Revision       int                  `json:"revision,omitzero"`
	Title          string               `json:"title,omitempty"`
	DesignDocID    string               `json:"design_doc_id,omitempty"`
	SummaryMD      string               `json:"summary_md"`
	StepSummaryMD  string               `json:"step_summary_md,omitempty"`
	Tests          []ReviewTestEntry    `json:"tests"`
	ReadingOrder   []string             `json:"reading_order"`
	Diagram        *ReviewDiagram       `json:"diagram,omitempty"`
	DiagramMermaid string               `json:"diagram_mermaid,omitempty"`
	SourceAgent    string               `json:"source_agent,omitempty"`
	WhyNotes       []ReviewWhyNoteInput `json:"why_notes"`
}

// SaveReviewNotesResult reports the promoted revision and hunk coverage summary.
type SaveReviewNotesResult struct {
	ID       string         `json:"id"`
	Revision int            `json:"revision"`
	Status   string         `json:"status"`
	Coverage ReviewCoverage `json:"coverage"`
}

// ReviewFilter narrows review list queries.
type ReviewFilter struct {
	Project string
	Status  string
	Limit   int
}

// AddReviewCommentInput creates a new root comment thread or a single-level reply.
type AddReviewCommentInput struct {
	ReviewID        string
	Revision        int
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

// ReviewCommentFilter narrows comment thread list queries.
type ReviewCommentFilter struct {
	ReviewID string
	Revision int
	Status   string
}

// generatePrefixedID returns a compact opaque identifier (<prefix><16 hex chars>).
func generatePrefixedID(prefix string) (string, error) {
	var raw [8]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", fmt.Errorf("generate id: %w", err)
	}
	return prefix + hex.EncodeToString(raw[:]), nil
}

// ValidateRelativePath validates and normalizes a repository-relative file path.
func ValidateRelativePath(raw string) (string, error) {
	return normalizeReviewPath(raw)
}

func normalizeReviewPath(raw string) (string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return "", fmt.Errorf("%w: file path is required", ErrInvalidInput)
	}
	if strings.ContainsRune(trimmed, 0) || strings.ContainsRune(trimmed, '\\') {
		return "", fmt.Errorf("%w: invalid file path %q", ErrInvalidInput, raw)
	}
	if strings.HasPrefix(trimmed, "/") {
		return "", fmt.Errorf("%w: file path %q must be repository-relative", ErrInvalidInput, raw)
	}
	cleaned := path.Clean(trimmed)
	if cleaned == "." || cleaned == ".." || strings.HasPrefix(cleaned, "../") {
		return "", fmt.Errorf("%w: invalid relative file path %q", ErrInvalidInput, raw)
	}
	return cleaned, nil
}

func validateChangeType(ct string) (string, error) {
	switch strings.TrimSpace(ct) {
	case FileChangeAdded, FileChangeModified, FileChangeDeleted, FileChangeRenamed, FileChangeContext:
		return strings.TrimSpace(ct), nil
	default:
		return "", fmt.Errorf("%w: invalid change_type %q", ErrInvalidInput, ct)
	}
}

func validateAndNormalizeReviewFiles(rawFiles []ReviewFileInput) ([]ReviewFileInput, error) {
	if len(rawFiles) == 0 {
		return nil, fmt.Errorf("%w: at least one file is required", ErrInvalidInput)
	}
	seen := make(map[string]struct{}, len(rawFiles))
	out := make([]ReviewFileInput, 0, len(rawFiles))

	for i := range rawFiles {
		f := &rawFiles[i]
		cleanPath, err := normalizeReviewPath(f.Path)
		if err != nil {
			return nil, err
		}
		if _, dup := seen[cleanPath]; dup {
			return nil, fmt.Errorf("%w: duplicate file path %q", ErrInvalidInput, cleanPath)
		}
		seen[cleanPath] = struct{}{}

		cleanOld := ""
		if strings.TrimSpace(f.OldPath) != "" {
			cleanOld, err = normalizeReviewPath(f.OldPath)
			if err != nil {
				return nil, fmt.Errorf("old_path: %w", err)
			}
		}
		ct, err := validateChangeType(f.ChangeType)
		if err != nil {
			return nil, err
		}
		if f.AddedLines < 0 || f.DeletedLines < 0 {
			return nil, fmt.Errorf("%w: line counts must be non-negative for %q", ErrInvalidInput, cleanPath)
		}
		if strings.ContainsRune(f.BeforeContent, 0) || strings.ContainsRune(f.AfterContent, 0) || strings.ContainsRune(f.UnifiedDiff, 0) {
			return nil, fmt.Errorf("%w: binary NUL byte in text content for %q", ErrInvalidInput, cleanPath)
		}
		beforeSHA := strings.TrimSpace(f.BeforeSHA)
		afterSHA := strings.TrimSpace(f.AfterSHA)
		for _, sha := range []string{beforeSHA, afterSHA} {
			if strings.ContainsRune(sha, 0) {
				return nil, fmt.Errorf("%w: binary NUL byte in file SHA for %q", ErrInvalidInput, cleanPath)
			}
			if len(sha) > 128 {
				return nil, fmt.Errorf("%w: file SHA exceeds 128 bytes for %q", ErrInvalidInput, cleanPath)
			}
		}

		out = append(out, ReviewFileInput{
			Path:          cleanPath,
			OldPath:       cleanOld,
			ChangeType:    ct,
			Language:      strings.TrimSpace(f.Language),
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			BeforeContent: f.BeforeContent,
			AfterContent:  f.AfterContent,
			BeforeSHA:     beforeSHA,
			AfterSHA:      afterSHA,
			UnifiedDiff:   f.UnifiedDiff,
			OmittedReason: strings.TrimSpace(f.OmittedReason),
		})
	}
	return out, nil
}

func scanLabeledSecrets(label, text string) error {
	if text == "" {
		return nil
	}
	findings := secrets.Scan(text)
	if len(findings) == 0 {
		return nil
	}
	for i := range findings {
		findings[i].Rule = label + ":" + findings[i].Rule
	}
	return &secrets.FindingsError{Findings: findings}
}

func checkReviewFilesSecrets(files []ReviewFileInput) error {
	for i := range files {
		f := &files[i]
		if f.OmittedReason != "" {
			continue
		}
		if err := scanLabeledSecrets(f.Path+" (after)", f.AfterContent); err != nil {
			return err
		}
		if err := scanLabeledSecrets(f.Path+" (before)", f.BeforeContent); err != nil {
			return err
		}
		if err := scanLabeledSecrets(f.Path+" (diff)", f.UnifiedDiff); err != nil {
			return err
		}
	}
	return nil
}

type reviewFileState struct {
	OldPath       string
	ChangeType    string
	OmittedReason string
	BeforeSHA     string
	AfterSHA      string
	BeforeContent string
	AfterContent  string
}

func setReviewFileState(dst *reviewFileState, oldPath, changeType, omittedReason, beforeSHA, afterSHA, beforeContent, afterContent string) {
	dst.OldPath = oldPath
	dst.ChangeType = changeType
	dst.OmittedReason = omittedReason
	dst.BeforeSHA = beforeSHA
	dst.AfterSHA = afterSHA
	dst.BeforeContent = beforeContent
	dst.AfterContent = afterContent
}

func reviewFileUnchanged(a, b *reviewFileState) bool {
	if a.ChangeType != b.ChangeType || a.OldPath != b.OldPath || a.OmittedReason != b.OmittedReason {
		return false
	}
	if a.OmittedReason != "" {
		if a.BeforeSHA == "" && b.BeforeSHA == "" && a.AfterSHA == "" && b.AfterSHA == "" {
			return false
		}
		return a.BeforeSHA == b.BeforeSHA && a.AfterSHA == b.AfterSHA
	}
	if a.BeforeSHA != "" && b.BeforeSHA != "" && a.BeforeSHA != b.BeforeSHA {
		return false
	}
	if a.AfterSHA != "" && b.AfterSHA != "" && a.AfterSHA != b.AfterSHA {
		return false
	}
	return a.BeforeContent == b.BeforeContent && a.AfterContent == b.AfterContent
}

func collectUnchangedReviewFiles(prevFiles []ReviewFile, files []ReviewFileInput) (carryViewed map[string]bool, unchangedPaths []string) {
	prevByPath := make(map[string]*ReviewFile, len(prevFiles))
	for i := range prevFiles {
		prevByPath[prevFiles[i].Path] = &prevFiles[i]
	}
	carryViewed = make(map[string]bool, len(prevFiles))
	unchangedPaths = make([]string, 0, len(files))
	var prevState, nextState reviewFileState
	for i := range files {
		f := &files[i]
		prev, ok := prevByPath[f.Path]
		if !ok {
			continue
		}
		setReviewFileState(&prevState, prev.OldPath, prev.ChangeType, prev.OmittedReason, prev.BeforeSHA, prev.AfterSHA, prev.BeforeContent, prev.AfterContent)
		setReviewFileState(&nextState, f.OldPath, f.ChangeType, f.OmittedReason, f.BeforeSHA, f.AfterSHA, f.BeforeContent, f.AfterContent)
		if reviewFileUnchanged(&prevState, &nextState) {
			unchangedPaths = append(unchangedPaths, f.Path)
			if prev.Viewed {
				carryViewed[f.Path] = true
			}
		}
	}
	return carryViewed, unchangedPaths
}

func normalizeSnapshotOrigin(raw string) (string, error) {
	switch strings.TrimSpace(raw) {
	case "", SnapshotOriginCommit:
		return SnapshotOriginCommit, nil
	case SnapshotOriginWorkingTree:
		return SnapshotOriginWorkingTree, nil
	default:
		return "", fmt.Errorf("%w: invalid snapshot_origin %q", ErrInvalidInput, raw)
	}
}

func insertReviewRevisionFilesTx(
	ctx context.Context,
	tx pgx.Tx,
	reviewID string,
	revision int,
	baseSHA, headSHA, snapshotOrigin, sourceAgent string,
	files []ReviewFileInput,
	viewedByPath map[string]bool,
) ([]ReviewFileManifest, error) {
	if _, err := tx.Exec(ctx, `
		INSERT INTO review_revisions (review_id, revision, base_sha, head_sha, snapshot_origin, status, source_agent)
		VALUES ($1, $2, $3, $4, $5, $6, $7)`,
		reviewID, revision, strings.TrimSpace(baseSHA), strings.TrimSpace(headSHA), snapshotOrigin, RevisionStatusDraft, strings.TrimSpace(sourceAgent)); err != nil {
		return nil, err
	}

	manifests := make([]ReviewFileManifest, 0, len(files))
	for i := range files {
		f := &files[i]
		viewed := viewedByPath[f.Path]
		var fileID int64
		if err := tx.QueryRow(ctx, `
			INSERT INTO review_files (
				review_id, revision, path, old_path, change_type, language,
				added_lines, deleted_lines, before_content, after_content, before_sha, after_sha, unified_diff, omitted_reason, viewed
			)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
			RETURNING id`,
			reviewID, revision, f.Path, f.OldPath, f.ChangeType, f.Language,
			f.AddedLines, f.DeletedLines, f.BeforeContent, f.AfterContent, f.BeforeSHA, f.AfterSHA, f.UnifiedDiff, f.OmittedReason, viewed,
		).Scan(&fileID); err != nil {
			return nil, err
		}

		var hunks []DiffHunk
		if f.ChangeType != FileChangeContext && f.OmittedReason == "" {
			hunks = ParseUnifiedDiffHunks(f.Path, f.UnifiedDiff)
		} else {
			hunks = []DiffHunk{}
		}
		manifests = append(manifests, ReviewFileManifest{
			ID:            fileID,
			Path:          f.Path,
			OldPath:       f.OldPath,
			ChangeType:    f.ChangeType,
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			OmittedReason: f.OmittedReason,
			Hunks:         hunks,
		})
	}
	return manifests, nil
}

func resolveOptionalReviewDesignDocTx(ctx context.Context, tx pgx.Tx, raw string) (*string, error) {
	trimmed := strings.TrimSpace(raw)
	if trimmed == "" {
		return nil, nil
	}
	if _, err := tx.Exec(ctx, `LOCK TABLE project_aliases IN ROW EXCLUSIVE MODE`); err != nil {
		return nil, err
	}
	resolved, err := resolveDocumentIDTx(ctx, tx, trimmed)
	if err != nil {
		return nil, err
	}
	return &resolved, nil
}

func mapReviewDesignDocFKError(err error, docID *string) error {
	if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "23503" && pgErr.ConstraintName == "reviews_design_doc_id_fkey" && docID != nil {
		return fmt.Errorf("design document %s: %w", *docID, ErrNotFound)
	}
	return err
}

// CreateReview stores a new review and Revision 1 snapshot in draft state.
func (s *Store) CreateReview(ctx context.Context, in *CreateReviewInput) (CreateReviewResult, error) {
	if in == nil {
		return CreateReviewResult{}, fmt.Errorf("%w: review input is required", ErrInvalidInput)
	}
	project, err := ValidateProjectName(in.Project)
	if err != nil {
		return CreateReviewResult{}, err
	}
	title := strings.TrimSpace(in.Title)
	if title == "" {
		return CreateReviewResult{}, fmt.Errorf("%w: title is required", ErrInvalidInput)
	}
	files, err := validateAndNormalizeReviewFiles(in.Files)
	if err != nil {
		return CreateReviewResult{}, err
	}
	if err := scanLabeledSecrets("title", title); err != nil {
		return CreateReviewResult{}, err
	}
	if err := checkReviewFilesSecrets(files); err != nil {
		return CreateReviewResult{}, err
	}
	snapshotOrigin, err := normalizeSnapshotOrigin(in.SnapshotOrigin)
	if err != nil {
		return CreateReviewResult{}, err
	}

	reviewID, err := generatePrefixedID("rev_")
	if err != nil {
		return CreateReviewResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return CreateReviewResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	canonicalProject, err := resolveProjectForWriteTx(ctx, tx, project)
	if err != nil {
		return CreateReviewResult{}, err
	}
	designDocID, err := resolveOptionalReviewDesignDocTx(ctx, tx, in.DesignDocID)
	if err != nil {
		return CreateReviewResult{}, err
	}

	repoFullName := NormalizeRepoFullName(in.RepoFullName)
	if _, err := tx.Exec(ctx, `
		INSERT INTO reviews (id, project, repo_full_name, title, branch, base_ref, base_sha, design_doc_id, status, current_revision)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1)`,
		reviewID, canonicalProject, repoFullName, title, strings.TrimSpace(in.Branch),
		strings.TrimSpace(in.BaseRef), strings.TrimSpace(in.BaseSHA), designDocID, ReviewStatusDraft); err != nil {
		return CreateReviewResult{}, mapReviewDesignDocFKError(err, designDocID)
	}

	manifests, err := insertReviewRevisionFilesTx(ctx, tx, reviewID, 1, in.BaseSHA, in.HeadSHA, snapshotOrigin, in.SourceAgent, files, nil)
	if err != nil {
		return CreateReviewResult{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return CreateReviewResult{}, err
	}

	return CreateReviewResult{
		ID:       reviewID,
		Project:  canonicalProject,
		Revision: 1,
		Status:   ReviewStatusDraft,
		Files:    manifests,
	}, nil
}

// AddReviewRevision uploads a new draft revision snapshot under an existing review.
func (s *Store) AddReviewRevision(ctx context.Context, in *AddReviewRevisionInput) (CreateReviewResult, error) {
	if in == nil {
		return CreateReviewResult{}, fmt.Errorf("%w: revision input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" {
		return CreateReviewResult{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	files, err := validateAndNormalizeReviewFiles(in.Files)
	if err != nil {
		return CreateReviewResult{}, err
	}
	title := strings.TrimSpace(in.Title)
	if title != "" {
		if err := scanLabeledSecrets("title", title); err != nil {
			return CreateReviewResult{}, err
		}
	}
	if err := checkReviewFilesSecrets(files); err != nil {
		return CreateReviewResult{}, err
	}
	snapshotOrigin, err := normalizeSnapshotOrigin(in.SnapshotOrigin)
	if err != nil {
		return CreateReviewResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return CreateReviewResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	designDocID, err := resolveOptionalReviewDesignDocTx(ctx, tx, in.DesignDocID)
	if err != nil {
		return CreateReviewResult{}, err
	}

	var project, status string
	var currentRev int
	err = tx.QueryRow(ctx, `
		SELECT project, status, current_revision
		FROM reviews
		WHERE id = $1
		FOR UPDATE`, reviewID).Scan(&project, &status, &currentRev)
	if errors.Is(err, pgx.ErrNoRows) {
		return CreateReviewResult{}, ErrNotFound
	}
	if err != nil {
		return CreateReviewResult{}, err
	}

	prevFiles, err := loadReviewFilesTx(ctx, tx, reviewID, currentRev)
	if err != nil {
		return CreateReviewResult{}, err
	}
	carryViewed, _ := collectUnchangedReviewFiles(prevFiles, files)

	nextRev := currentRev + 1
	baseSHA := strings.TrimSpace(in.BaseSHA)
	manifests, err := insertReviewRevisionFilesTx(ctx, tx, reviewID, nextRev, baseSHA, in.HeadSHA, snapshotOrigin, in.SourceAgent, files, carryViewed)
	if err != nil {
		return CreateReviewResult{}, err
	}

	repoFullName := NormalizeRepoFullName(in.RepoFullName)
	err = tx.QueryRow(ctx, `
		UPDATE reviews
		SET current_revision = $2,
		    title = CASE WHEN $3 <> '' THEN $3 ELSE title END,
		    repo_full_name = CASE WHEN repo_full_name = '' AND $4 <> '' THEN $4 ELSE repo_full_name END,
		    design_doc_id = COALESCE($5, design_doc_id),
		    base_sha = CASE WHEN $6 <> '' THEN $6 ELSE base_sha END,
		    status = CASE WHEN status = 'approved' THEN 'open' ELSE status END,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING status`, reviewID, nextRev, title, repoFullName, designDocID, baseSHA).Scan(&status)
	if err != nil {
		return CreateReviewResult{}, mapReviewDesignDocFKError(err, designDocID)
	}

	if err := tx.Commit(ctx); err != nil {
		return CreateReviewResult{}, err
	}
	return CreateReviewResult{
		ID:       reviewID,
		Project:  project,
		Revision: nextRev,
		Status:   status,
		Files:    manifests,
	}, nil
}

// GetReviewSyncState loads review metadata, latest head SHA, and latest files for branch sync.
func (s *Store) GetReviewSyncState(ctx context.Context, reviewID string) (ReviewSyncState, error) {
	id := strings.TrimSpace(reviewID)
	if id == "" {
		return ReviewSyncState{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	var out ReviewSyncState
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, repo_full_name, title, branch, base_ref, base_sha, COALESCE(design_doc_id, ''), status, current_revision, created_at, updated_at
		FROM reviews
		WHERE id = $1`, id).Scan(
		&out.Review.ID, &out.Review.Project, &out.Review.RepoFullName, &out.Review.Title,
		&out.Review.Branch, &out.Review.BaseRef, &out.Review.BaseSHA, &out.Review.DesignDocID, &out.Review.Status,
		&out.Review.CurrentRevision, &out.Review.CreatedAt, &out.Review.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewSyncState{}, ErrNotFound
	}
	if err != nil {
		return ReviewSyncState{}, err
	}
	if out.Review.Status == ReviewStatusArchived {
		return out, nil
	}
	err = s.pool.QueryRow(ctx, `
		SELECT head_sha, base_sha, snapshot_origin
		FROM review_revisions
		WHERE review_id = $1 AND revision = $2`, id, out.Review.CurrentRevision).Scan(&out.HeadSHA, &out.BaseSHA, &out.SnapshotOrigin)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return ReviewSyncState{}, err
	}
	files, err := loadReviewFilesTx(ctx, s.pool, id, out.Review.CurrentRevision)
	if err != nil {
		return ReviewSyncState{}, err
	}
	out.Files = files
	return out, nil
}

// ResolveReviewRepo returns the "owner/repo" GitHub repository for a review, falling back to project mappings.
func (s *Store) ResolveReviewRepo(ctx context.Context, project, storedRepo string) (string, error) {
	if clean := NormalizeRepoFullName(storedRepo); clean != "" {
		return clean, nil
	}
	resolvedProject, err := resolveProjectName(ctx, s.pool, project)
	if err != nil {
		return "", err
	}
	rows, err := s.pool.Query(ctx, `
		SELECT DISTINCT repo_full_name
		FROM (
			SELECT repo_full_name FROM project_repos WHERE project = $1
			UNION
			SELECT full_name AS repo_full_name FROM github_repos
			WHERE (project = $1 OR name = $1) AND NOT is_archived
		) r
		WHERE repo_full_name <> ''
		ORDER BY repo_full_name ASC`, resolvedProject)
	if err != nil {
		return "", err
	}
	defer rows.Close()

	var candidates []string
	for rows.Next() {
		var raw string
		if err := rows.Scan(&raw); err != nil {
			return "", err
		}
		if norm := NormalizeRepoFullName(raw); norm != "" {
			candidates = append(candidates, norm)
		}
	}
	if err := rows.Err(); err != nil {
		return "", err
	}
	switch len(candidates) {
	case 0:
		return "", fmt.Errorf("%w: no GitHub repository mapped for project %q; push a revision with krakozhia review push or sync chats first", ErrInvalidInput, resolvedProject)
	case 1:
		return candidates[0], nil
	default:
		var matched []string
		for _, cand := range candidates {
			_, repoName, _ := strings.Cut(cand, "/")
			if strings.EqualFold(repoName, resolvedProject) {
				matched = append(matched, cand)
			}
		}
		if len(matched) == 1 {
			return matched[0], nil
		}
		return "", fmt.Errorf("%w: multiple GitHub repositories mapped for project %q (%s); push a revision with krakozhia review push to bind the repository", ErrInvalidInput, resolvedProject, strings.Join(candidates, ", "))
	}
}

// SyncReviewRevision records a remote branch snapshot directly as a ready revision.
// It is idempotent when (headSHA, baseSHA) already match the latest revision, revokes prior approval,
// and carries forward viewed flags, revision metadata, and WHY notes for unchanged files.
func (s *Store) SyncReviewRevision(ctx context.Context, in *SyncReviewRevisionInput) (SyncReviewRevisionResult, error) {
	if in == nil {
		return SyncReviewRevisionResult{}, fmt.Errorf("%w: sync input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" {
		return SyncReviewRevisionResult{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	headSHA := strings.TrimSpace(in.HeadSHA)
	if headSHA == "" {
		return SyncReviewRevisionResult{}, fmt.Errorf("%w: head_sha is required", ErrInvalidInput)
	}
	baseSHA := strings.TrimSpace(in.BaseSHA)
	stepSummary := strings.TrimSpace(in.StepSummaryMD)
	if stepSummary != "" {
		if err := scanLabeledSecrets("step_summary_md", stepSummary); err != nil {
			return SyncReviewRevisionResult{}, err
		}
	}
	files, err := validateAndNormalizeReviewFiles(in.Files)
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}
	if err := checkReviewFilesSecrets(files); err != nil {
		return SyncReviewRevisionResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var project, currentBaseSHA, status string
	var currentRev int
	err = tx.QueryRow(ctx, `
		SELECT project, base_sha, status, current_revision
		FROM reviews
		WHERE id = $1
		FOR UPDATE`, reviewID).Scan(&project, &currentBaseSHA, &status, &currentRev)
	if errors.Is(err, pgx.ErrNoRows) {
		return SyncReviewRevisionResult{}, ErrNotFound
	}
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}
	if status == ReviewStatusArchived {
		return SyncReviewRevisionResult{}, fmt.Errorf("%w: review is archived, reopen it before syncing", ErrConflict)
	}

	var currentHeadSHA, currentRevBaseSHA, currentOrigin string
	err = tx.QueryRow(ctx, `
		SELECT head_sha, base_sha, snapshot_origin
		FROM review_revisions
		WHERE review_id = $1 AND revision = $2`, reviewID, currentRev).Scan(&currentHeadSHA, &currentRevBaseSHA, &currentOrigin)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return SyncReviewRevisionResult{}, err
	}
	if currentOrigin != SnapshotOriginWorkingTree && currentHeadSHA == headSHA && (baseSHA == "" || currentRevBaseSHA == baseSHA) {
		return SyncReviewRevisionResult{
			ID:       reviewID,
			Project:  project,
			Revision: currentRev,
			HeadSHA:  currentHeadSHA,
			BaseSHA:  cmp.Or(currentRevBaseSHA, currentBaseSHA),
			Status:   status,
			Synced:   false,
			UpToDate: true,
		}, nil
	}

	var metaRev, prevGuidanceFromRev int
	var summaryMD, diagramMermaid string
	var orderRaw, diagramRaw []byte
	err = tx.QueryRow(ctx, `
		SELECT revision, summary_md, reading_order, diagram_mermaid, diagram_json, guidance_from_revision
		FROM review_revisions
		WHERE review_id = $1
		ORDER BY (status = $2) DESC, revision DESC
		LIMIT 1`, reviewID, RevisionStatusReady).Scan(
		&metaRev, &summaryMD, &orderRaw, &diagramMermaid, &diagramRaw, &prevGuidanceFromRev)
	if err != nil && !errors.Is(err, pgx.ErrNoRows) {
		return SyncReviewRevisionResult{}, err
	}

	prevFiles, err := loadReviewFilesTx(ctx, tx, reviewID, currentRev)
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}
	carryViewed, unchangedPaths := collectUnchangedReviewFiles(prevFiles, files)
	nextPaths := make(map[string]struct{}, len(files))
	for i := range files {
		nextPaths[files[i].Path] = struct{}{}
	}

	var prevOrder []string
	if len(orderRaw) > 0 {
		_ = json.Unmarshal(orderRaw, &prevOrder)
	}
	filteredOrder := make([]string, 0, len(prevOrder))
	for _, p := range prevOrder {
		if _, ok := nextPaths[p]; ok {
			filteredOrder = append(filteredOrder, p)
		}
	}
	filteredOrderJSON, err := json.Marshal(filteredOrder)
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}
	var diagramArg any
	hasDiagram := len(diagramRaw) > 0 && string(diagramRaw) != "null"
	if hasDiagram {
		diagramArg = string(diagramRaw)
	}
	guidanceFromRev := 0
	if summaryMD != "" || diagramMermaid != "" || hasDiagram {
		guidanceFromRev = cmp.Or(prevGuidanceFromRev, metaRev)
	}

	nextRev := currentRev + 1
	sourceAgent := cmp.Or(strings.TrimSpace(in.SourceAgent), "github-sync")
	if _, err := tx.Exec(ctx, `
		INSERT INTO review_revisions (
			review_id, revision, base_sha, head_sha, summary_md, step_summary_md,
			tests_json, reading_order, diagram_mermaid, diagram_json, guidance_from_revision, status, source_agent
		)
		VALUES ($1, $2, $3, $4, $5, $6, '[]'::jsonb, $7, $8, $9::jsonb, $10, $11, $12)`,
		reviewID, nextRev, baseSHA, headSHA, summaryMD, stepSummary,
		filteredOrderJSON, diagramMermaid, diagramArg, guidanceFromRev, RevisionStatusReady, sourceAgent); err != nil {
		return SyncReviewRevisionResult{}, err
	}

	for i := range files {
		f := &files[i]
		viewed := carryViewed[f.Path]
		if _, err := tx.Exec(ctx, `
			INSERT INTO review_files (
				review_id, revision, path, old_path, change_type, language,
				added_lines, deleted_lines, before_content, after_content, before_sha, after_sha, unified_diff, omitted_reason, viewed
			)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)`,
			reviewID, nextRev, f.Path, f.OldPath, f.ChangeType, f.Language,
			f.AddedLines, f.DeletedLines, f.BeforeContent, f.AfterContent, f.BeforeSHA, f.AfterSHA, f.UnifiedDiff, f.OmittedReason, viewed,
		); err != nil {
			return SyncReviewRevisionResult{}, err
		}
	}

	if metaRev == currentRev && len(unchangedPaths) > 0 {
		if _, err := tx.Exec(ctx, `
			INSERT INTO review_why_notes (
				review_id, revision, file_path, side, start_line, end_line, order_index, category, body_md, references_json
			)
			SELECT review_id, $2, file_path, side, start_line, end_line, order_index, category, body_md, references_json
			FROM review_why_notes
			WHERE review_id = $1 AND revision = $3 AND file_path = ANY($4)
			ORDER BY order_index ASC, id ASC`,
			reviewID, nextRev, currentRev, unchangedPaths); err != nil {
			return SyncReviewRevisionResult{}, err
		}
	}

	repoFullName := NormalizeRepoFullName(in.RepoFullName)
	var finalStatus, finalBaseSHA string
	err = tx.QueryRow(ctx, `
		UPDATE reviews
		SET current_revision = $2,
		    base_sha = CASE WHEN $3 <> '' THEN $3 ELSE base_sha END,
		    repo_full_name = CASE WHEN repo_full_name = '' AND $4 <> '' THEN $4 ELSE repo_full_name END,
		    status = CASE WHEN status IN ('draft', 'approved', 'changes_requested') THEN 'open' ELSE status END,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING status, base_sha`,
		reviewID, nextRev, baseSHA, repoFullName).Scan(&finalStatus, &finalBaseSHA)
	if err != nil {
		return SyncReviewRevisionResult{}, err
	}

	if err := tx.Commit(ctx); err != nil {
		return SyncReviewRevisionResult{}, err
	}
	return SyncReviewRevisionResult{
		ID:       reviewID,
		Project:  project,
		Revision: nextRev,
		HeadSHA:  headSHA,
		BaseSHA:  finalBaseSHA,
		Status:   finalStatus,
		Synced:   true,
		UpToDate: false,
	}, nil
}

// SaveReviewNotes validates WHY annotations, promotes the revision to ready, and computes hunk coverage.
func (s *Store) SaveReviewNotes(ctx context.Context, in *SaveReviewNotesInput) (SaveReviewNotesResult, error) {
	if in == nil {
		return SaveReviewNotesResult{}, fmt.Errorf("%w: notes input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" {
		return SaveReviewNotesResult{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	if in.Revision < 0 {
		return SaveReviewNotesResult{}, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}
	cleanIn := *in
	cleanIn.Title = strings.TrimSpace(normalizeEscapedNamespaces(in.Title))
	cleanIn.SummaryMD = strings.TrimSpace(normalizeEscapedNamespaces(in.SummaryMD))
	cleanIn.StepSummaryMD = strings.TrimSpace(normalizeEscapedNamespaces(in.StepSummaryMD))
	cleanIn.WhyNotes = normalizeWhyNoteInputs(in.WhyNotes)
	if err := checkReviewNotesSecrets(&cleanIn); err != nil {
		return SaveReviewNotesResult{}, err
	}
	normalizedDiagram, err := normalizeReviewDiagram(in.Diagram)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}
	var diagramJSON any
	if normalizedDiagram != nil {
		rawDiagram, err := json.Marshal(normalizedDiagram)
		if err != nil {
			return SaveReviewNotesResult{}, err
		}
		diagramJSON = string(rawDiagram)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	designDocID, err := resolveOptionalReviewDesignDocTx(ctx, tx, in.DesignDocID)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}

	var currentRev int
	var reviewStatus string
	err = tx.QueryRow(ctx, `
		SELECT current_revision, status
		FROM reviews
		WHERE id = $1
		FOR UPDATE`, reviewID).Scan(&currentRev, &reviewStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return SaveReviewNotesResult{}, ErrNotFound
	}
	if err != nil {
		return SaveReviewNotesResult{}, err
	}

	targetRev := in.Revision
	if targetRev == 0 {
		targetRev = currentRev
	}

	var revExists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND revision = $2)`,
		reviewID, targetRev).Scan(&revExists); err != nil {
		return SaveReviewNotesResult{}, err
	}
	if !revExists {
		return SaveReviewNotesResult{}, ErrNotFound
	}

	if targetRev > 1 && cleanIn.StepSummaryMD == "" {
		return SaveReviewNotesResult{}, fmt.Errorf("%w: step_summary_md is required for revision %d to explain changes since revision %d",
			ErrInvalidInput, targetRev, targetRev-1)
	}

	files, err := loadReviewFilesTx(ctx, tx, reviewID, targetRev)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}
	fileByPath := make(map[string]*ReviewFile, len(files))
	for i := range files {
		fileByPath[files[i].Path] = &files[i]
	}

	readingOrder, err := validateReadingOrder(in.ReadingOrder, fileByPath)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}
	validatedNotes, err := validateWhyNotes(cleanIn.WhyNotes, fileByPath)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}

	tests := in.Tests
	if tests == nil {
		tests = []ReviewTestEntry{}
	}
	testsJSON, err := json.Marshal(tests)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}
	orderJSON, err := json.Marshal(readingOrder)
	if err != nil {
		return SaveReviewNotesResult{}, err
	}

	if _, err := tx.Exec(ctx, `
		DELETE FROM review_why_notes WHERE review_id = $1 AND revision = $2`,
		reviewID, targetRev); err != nil {
		return SaveReviewNotesResult{}, err
	}

	savedNotes := make([]ReviewWhyNote, 0, len(validatedNotes))
	for _, n := range validatedNotes {
		refsJSON, err := marshalReviewCodeReferences(n.References)
		if err != nil {
			return SaveReviewNotesResult{}, err
		}
		saved, err := scanReviewWhyNote(tx.QueryRow(ctx, `
			INSERT INTO review_why_notes (review_id, revision, file_path, side, start_line, end_line, order_index, category, body_md, references_json)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::jsonb)
			RETURNING `+reviewWhyNoteColumns,
			reviewID, targetRev, n.FilePath, n.Side, n.StartLine, n.EndLine, n.OrderIndex, n.Category, n.BodyMD, refsJSON,
		))
		if err != nil {
			return SaveReviewNotesResult{}, err
		}
		savedNotes = append(savedNotes, saved)
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_revisions
		SET summary_md = $3,
		    step_summary_md = $4,
		    tests_json = $5,
		    reading_order = $6,
		    diagram_mermaid = $7,
		    diagram_json = $8::jsonb,
		    guidance_from_revision = 0,
		    source_agent = CASE WHEN $9 <> '' THEN $9 ELSE source_agent END,
		    status = $10
		WHERE review_id = $1 AND revision = $2`,
		reviewID, targetRev, cleanIn.SummaryMD, cleanIn.StepSummaryMD, testsJSON, orderJSON,
		strings.TrimSpace(in.DiagramMermaid), diagramJSON, strings.TrimSpace(in.SourceAgent), RevisionStatusReady); err != nil {
		return SaveReviewNotesResult{}, err
	}

	var finalStatus string
	if err := tx.QueryRow(ctx, `
		UPDATE reviews
		SET title = CASE WHEN $2 <> '' THEN $2 ELSE title END,
		    design_doc_id = COALESCE($3, design_doc_id),
		    status = CASE WHEN status IN ('draft', 'changes_requested') THEN 'open' ELSE status END,
		    updated_at = NOW()
		WHERE id = $1
		RETURNING status`, reviewID, cleanIn.Title, designDocID).Scan(&finalStatus); err != nil {
		return SaveReviewNotesResult{}, mapReviewDesignDocFKError(err, designDocID)
	}

	if err := tx.Commit(ctx); err != nil {
		return SaveReviewNotesResult{}, err
	}

	return SaveReviewNotesResult{
		ID:       reviewID,
		Revision: targetRev,
		Status:   finalStatus,
		Coverage: ComputeReviewCoverage(files, savedNotes),
	}, nil
}

func normalizeWhyNoteInputs(raw []ReviewWhyNoteInput) []ReviewWhyNoteInput {
	if len(raw) == 0 {
		return nil
	}
	out := slices.Clone(raw)
	for i := range out {
		out[i].BodyMD = normalizeEscapedNamespaces(out[i].BodyMD)
	}
	return out
}

func checkReviewNotesSecrets(in *SaveReviewNotesInput) error {
	if err := scanLabeledSecrets("title", in.Title); err != nil {
		return err
	}
	if err := scanLabeledSecrets("summary_md", in.SummaryMD); err != nil {
		return err
	}
	if err := scanLabeledSecrets("step_summary_md", in.StepSummaryMD); err != nil {
		return err
	}
	if err := scanLabeledSecrets("diagram_mermaid", in.DiagramMermaid); err != nil {
		return err
	}
	for i, t := range in.Tests {
		label := fmt.Sprintf("tests[%d]", i)
		if err := scanLabeledSecrets(label+".command", t.Command); err != nil {
			return err
		}
		if err := scanLabeledSecrets(label+".scope", t.Scope); err != nil {
			return err
		}
		if err := scanLabeledSecrets(label+".summary", t.Summary); err != nil {
			return err
		}
	}
	for i := range in.WhyNotes {
		label := fmt.Sprintf("why_notes[%d]", i)
		if err := scanLabeledSecrets(label, in.WhyNotes[i].BodyMD); err != nil {
			return err
		}
	}
	return nil
}

func validateReadingOrder(raw []string, fileByPath map[string]*ReviewFile) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	seen := make(map[string]struct{}, len(raw))
	out := make([]string, 0, len(raw))
	for _, p := range raw {
		clean, err := normalizeReviewPath(p)
		if err != nil {
			return nil, fmt.Errorf("reading_order: %w", err)
		}
		if _, ok := fileByPath[clean]; !ok {
			return nil, fmt.Errorf("%w: reading_order references unknown file %q", ErrInvalidInput, clean)
		}
		if _, dup := seen[clean]; dup {
			continue
		}
		seen[clean] = struct{}{}
		out = append(out, clean)
	}
	return out, nil
}

func validateWhyNotes(raw []ReviewWhyNoteInput, fileByPath map[string]*ReviewFile) ([]ReviewWhyNoteInput, error) {
	hasExplicitOrder := slices.ContainsFunc(raw, func(n ReviewWhyNoteInput) bool {
		return n.OrderIndex != 0
	})
	out := make([]ReviewWhyNoteInput, 0, len(raw))
	for i := range raw {
		n := raw[i]
		cleanPath, err := normalizeReviewPath(n.FilePath)
		if err != nil {
			return nil, err
		}
		f, ok := fileByPath[cleanPath]
		if !ok {
			return nil, fmt.Errorf("%w: why_note references unknown file %q", ErrInvalidInput, cleanPath)
		}
		body := strings.TrimSpace(n.BodyMD)
		if body == "" {
			return nil, fmt.Errorf("%w: why_note body_md is required for %q", ErrInvalidInput, cleanPath)
		}
		side := strings.TrimSpace(n.Side)
		switch side {
		case SideFile:
			if n.StartLine != 0 || n.EndLine != 0 {
				return nil, fmt.Errorf("%w: file-level why_note for %q must have start_line=0 and end_line=0", ErrInvalidInput, cleanPath)
			}
		case SideAfter, SideBefore:
			if f.OmittedReason != "" {
				return nil, fmt.Errorf("%w: omitted file %q (%s) supports only side=\"file\" why_notes", ErrInvalidInput, cleanPath, f.OmittedReason)
			}
			content := f.AfterContent
			if side == SideBefore {
				content = f.BeforeContent
			}
			maxLines := CountLines(content)
			if maxLines == 0 {
				return nil, fmt.Errorf("%w: file %q has no %s content for line-anchored why_note", ErrInvalidInput, cleanPath, side)
			}
			if n.StartLine < 1 || n.EndLine < n.StartLine || n.EndLine > maxLines {
				return nil, fmt.Errorf("%w: why_note range %d..%d out of bounds for %s (%s has %d lines)",
					ErrInvalidInput, n.StartLine, n.EndLine, cleanPath, side, maxLines)
			}
		default:
			return nil, fmt.Errorf("%w: invalid why_note side %q", ErrInvalidInput, n.Side)
		}

		refs, err := normalizeReviewCodeReferences(n.References)
		if err != nil {
			return nil, err
		}

		orderIdx := n.OrderIndex
		if !hasExplicitOrder {
			orderIdx = i
		}
		out = append(out, ReviewWhyNoteInput{
			FilePath:   cleanPath,
			Side:       side,
			StartLine:  n.StartLine,
			EndLine:    n.EndLine,
			OrderIndex: orderIdx,
			Category:   strings.TrimSpace(n.Category),
			BodyMD:     body,
			References: refs,
		})
	}
	return out, nil
}

// ListReviews returns review summaries ordered by most recently updated first.
// By default (Status == ""), archived reviews are excluded; pass Status == "all" to include them.
func (s *Store) ListReviews(ctx context.Context, filter *ReviewFilter) ([]ReviewSummary, error) {
	var f ReviewFilter
	if filter != nil {
		f = *filter
	}
	limit := f.Limit
	if limit <= 0 {
		limit = 50
	}
	limit = min(limit, 200)

	resolvedProject, err := resolveProjectName(ctx, s.pool, f.Project)
	if err != nil {
		return nil, err
	}

	statusFilter := strings.TrimSpace(f.Status)
	if statusFilter != "" && statusFilter != "all" {
		if _, err := validateReviewStatusFilter(statusFilter); err != nil {
			return nil, err
		}
	}

	rows, err := s.pool.Query(ctx, `
		SELECT r.id, r.project, r.repo_full_name, r.title, r.branch, r.base_ref, r.base_sha,
		       COALESCE(r.design_doc_id, ''), r.status, r.current_revision, r.created_at, r.updated_at,
		       coalesce(f.file_count, 0),
		       coalesce(f.added_lines, 0),
		       coalesce(f.deleted_lines, 0),
		       coalesce(c.open_comments, 0),
		       coalesce(rev.status, 'draft')
		FROM reviews r
		LEFT JOIN review_revisions rev
		  ON rev.review_id = r.id AND rev.revision = r.current_revision
		LEFT JOIN (
			SELECT review_id, revision,
			       count(*) FILTER (WHERE change_type <> 'context') AS file_count,
			       coalesce(sum(added_lines), 0) AS added_lines,
			       coalesce(sum(deleted_lines), 0) AS deleted_lines
			FROM review_files
			GROUP BY review_id, revision
		) f ON f.review_id = r.id AND f.revision = r.current_revision
		LEFT JOIN (
			SELECT review_id, count(*) AS open_comments
			FROM review_comments
			WHERE parent_id IS NULL AND status = 'open'
			GROUP BY review_id
		) c ON c.review_id = r.id
		WHERE ($1 = '' OR r.project = $1)
		  AND (
			($2 = '' AND r.status <> 'archived')
			OR $2 = 'all'
			OR r.status = $2
		  )
		ORDER BY r.updated_at DESC, r.id ASC
		LIMIT $3`, resolvedProject, statusFilter, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewSummary{}
	reviewIDs := make([]string, 0)
	for rows.Next() {
		rs, err := scanReviewSummary(rows)
		if err != nil {
			return nil, err
		}
		reviewIDs = append(reviewIDs, rs.ID)
		out = append(out, rs)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	summaries, err := loadReviewAuditSummaries(ctx, s.pool, reviewIDs)
	if err != nil {
		return nil, err
	}
	for i := range out {
		out[i].AuditSummary = summaries[out[i].ID]
	}
	return out, nil
}

// GetReviewSummary returns one review summary with counts and latest audit summary by ID.
func (s *Store) GetReviewSummary(ctx context.Context, id string) (ReviewSummary, error) {
	reviewID := strings.TrimSpace(id)
	if reviewID == "" {
		return ReviewSummary{}, fmt.Errorf("%w: review id is required", ErrInvalidInput)
	}
	row := s.pool.QueryRow(ctx, `
		SELECT r.id, r.project, r.repo_full_name, r.title, r.branch, r.base_ref, r.base_sha,
		       COALESCE(r.design_doc_id, ''), r.status, r.current_revision, r.created_at, r.updated_at,
		       coalesce(f.file_count, 0),
		       coalesce(f.added_lines, 0),
		       coalesce(f.deleted_lines, 0),
		       coalesce(c.open_comments, 0),
		       coalesce(rev.status, 'draft')
		FROM reviews r
		LEFT JOIN review_revisions rev
		  ON rev.review_id = r.id AND rev.revision = r.current_revision
		LEFT JOIN (
			SELECT review_id, revision,
			       count(*) FILTER (WHERE change_type <> 'context') AS file_count,
			       coalesce(sum(added_lines), 0) AS added_lines,
			       coalesce(sum(deleted_lines), 0) AS deleted_lines
			FROM review_files
			WHERE review_id = $1
			GROUP BY review_id, revision
		) f ON f.review_id = r.id AND f.revision = r.current_revision
		LEFT JOIN (
			SELECT review_id, count(*) AS open_comments
			FROM review_comments
			WHERE review_id = $1 AND parent_id IS NULL AND status = 'open'
			GROUP BY review_id
		) c ON c.review_id = r.id
		WHERE r.id = $1`, reviewID)
	rs, err := scanReviewSummary(row)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewSummary{}, ErrNotFound
	}
	if err != nil {
		return ReviewSummary{}, err
	}
	summaries, err := loadReviewAuditSummaries(ctx, s.pool, []string{rs.ID})
	if err != nil {
		return ReviewSummary{}, err
	}
	rs.AuditSummary = summaries[rs.ID]
	return rs, nil
}

func scanReviewSummary(row pgx.Row) (ReviewSummary, error) {
	var rs ReviewSummary
	if err := row.Scan(
		&rs.ID, &rs.Project, &rs.RepoFullName, &rs.Title, &rs.Branch, &rs.BaseRef, &rs.BaseSHA,
		&rs.DesignDocID, &rs.Status, &rs.CurrentRevision, &rs.CreatedAt, &rs.UpdatedAt,
		&rs.FileCount, &rs.AddedLines, &rs.DeletedLines,
		&rs.OpenCommentCount, &rs.LatestRevisionStatus,
	); err != nil {
		return ReviewSummary{}, err
	}
	return rs, nil
}

// GetReview fetches one review and its requested revision (or current revision when revision == 0).
func (s *Store) GetReview(ctx context.Context, id string, revision int) (ReviewDetail, error) {
	reviewID := strings.TrimSpace(id)
	if reviewID == "" {
		return ReviewDetail{}, fmt.Errorf("%w: review id is required", ErrInvalidInput)
	}
	if revision < 0 {
		return ReviewDetail{}, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}

	var r Review
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, repo_full_name, title, branch, base_ref, base_sha, COALESCE(design_doc_id, ''), status, current_revision, created_at, updated_at
		FROM reviews
		WHERE id = $1`, reviewID).Scan(
		&r.ID, &r.Project, &r.RepoFullName, &r.Title, &r.Branch, &r.BaseRef, &r.BaseSHA,
		&r.DesignDocID, &r.Status, &r.CurrentRevision, &r.CreatedAt, &r.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewDetail{}, err
	}

	revisions, err := s.listReviewRevisionsInfo(ctx, reviewID)
	if err != nil {
		return ReviewDetail{}, err
	}

	targetRev := revision
	if targetRev == 0 {
		targetRev = latestReadyRevision(revisions, r.CurrentRevision)
	}

	rev, err := s.getReviewRevision(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewDetail{}, err
	}

	files, err := loadReviewFilesTx(ctx, s.pool, reviewID, targetRev)
	if err != nil {
		return ReviewDetail{}, err
	}
	whyNotes, err := s.listReviewWhyNotes(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewDetail{}, err
	}
	comments, err := s.listReviewCommentThreads(ctx, reviewID, 0, "", true)
	if err != nil {
		return ReviewDetail{}, err
	}
	latestAudit, err := s.GetLatestReviewAudit(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewDetail{}, err
	}
	if latestAudit == nil {
		latestAudit, err = s.GetLatestReviewAudit(ctx, reviewID, 0)
		if err != nil {
			return ReviewDetail{}, err
		}
	}

	return ReviewDetail{
		Review:      r,
		Revisions:   revisions,
		Revision:    rev,
		Files:       files,
		WhyNotes:    whyNotes,
		Comments:    comments,
		LatestAudit: latestAudit,
	}, nil
}

// GetReviewPageData fetches review metadata, file index entries (without file bodies), comments, and the latest audit.
func (s *Store) GetReviewPageData(ctx context.Context, id string, revision int) (ReviewPageData, error) {
	reviewID := strings.TrimSpace(id)
	if reviewID == "" {
		return ReviewPageData{}, fmt.Errorf("%w: review id is required", ErrInvalidInput)
	}
	if revision < 0 {
		return ReviewPageData{}, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}

	var r Review
	err := s.pool.QueryRow(ctx, `
		SELECT id, project, repo_full_name, title, branch, base_ref, base_sha, COALESCE(design_doc_id, ''), status, current_revision, created_at, updated_at
		FROM reviews
		WHERE id = $1`, reviewID).Scan(
		&r.ID, &r.Project, &r.RepoFullName, &r.Title, &r.Branch, &r.BaseRef, &r.BaseSHA,
		&r.DesignDocID, &r.Status, &r.CurrentRevision, &r.CreatedAt, &r.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewPageData{}, ErrNotFound
	}
	if err != nil {
		return ReviewPageData{}, err
	}

	var designDoc *Document
	if r.DesignDocID != "" {
		doc, docErr := s.GetDocument(ctx, r.DesignDocID, 0)
		switch {
		case docErr == nil:
			designDoc = &doc
		case errors.Is(docErr, ErrNotFound):
		default:
			return ReviewPageData{}, docErr
		}
	}

	revisions, err := s.listReviewRevisionsInfo(ctx, reviewID)
	if err != nil {
		return ReviewPageData{}, err
	}

	targetRev := revision
	if targetRev == 0 {
		targetRev = latestReadyRevision(revisions, r.CurrentRevision)
	}

	rev, err := s.getReviewRevision(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewPageData{}, err
	}

	files, err := s.GetReviewFilesMeta(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewPageData{}, err
	}
	comments, err := s.listReviewCommentThreads(ctx, reviewID, 0, "", false)
	if err != nil {
		return ReviewPageData{}, err
	}
	latestAudit, err := s.GetLatestReviewAudit(ctx, reviewID, targetRev)
	if err != nil {
		return ReviewPageData{}, err
	}
	if latestAudit == nil {
		latestAudit, err = s.GetLatestReviewAudit(ctx, reviewID, 0)
		if err != nil {
			return ReviewPageData{}, err
		}
	}

	return ReviewPageData{
		Review:      r,
		DesignDoc:   designDoc,
		Revisions:   revisions,
		Revision:    rev,
		Files:       files,
		Comments:    comments,
		LatestAudit: latestAudit,
	}, nil
}

// GetReviewFilesMetaForContext loads metadata-only file rows for revision (or the latest ready revision, falling back to current_revision, when revision <= 0).
func (s *Store) GetReviewFilesMetaForContext(ctx context.Context, reviewID string, revision int) ([]ReviewFileMeta, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	if revision < 0 {
		return nil, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}
	var targetRev int
	err := s.pool.QueryRow(ctx, `
		SELECT COALESCE(
			NULLIF($2, 0),
			(SELECT MAX(rr.revision) FROM review_revisions rr WHERE rr.review_id = r.id AND rr.status = $3),
			r.current_revision
		)
		FROM reviews r
		WHERE r.id = $1`, cleanID, revision, RevisionStatusReady).Scan(&targetRev)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	if targetRev <= 0 {
		return []ReviewFileMeta{}, nil
	}
	return s.GetReviewFilesMeta(ctx, cleanID, targetRev)
}

// GetReviewFilesMeta fetches metadata-only file rows for one review revision.
func (s *Store) GetReviewFilesMeta(ctx context.Context, reviewID string, revision int) ([]ReviewFileMeta, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" || revision <= 0 {
		return nil, fmt.Errorf("%w: review_id and positive revision are required", ErrInvalidInput)
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, review_id, revision, path, old_path, change_type, language,
		       added_lines, deleted_lines, before_sha, after_sha, omitted_reason, viewed
		FROM review_files
		WHERE review_id = $1 AND revision = $2
		ORDER BY id ASC`, cleanID, revision)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewFileMeta{}
	for rows.Next() {
		var f ReviewFileMeta
		if err := rows.Scan(
			&f.ID, &f.ReviewID, &f.Revision, &f.Path, &f.OldPath, &f.ChangeType, &f.Language,
			&f.AddedLines, &f.DeletedLines, &f.BeforeSHA, &f.AfterSHA, &f.OmittedReason, &f.Viewed,
		); err != nil {
			return nil, err
		}
		out = append(out, f)
	}
	return out, rows.Err()
}

// GetReviewFile fetches one file snapshot (before and after contents) by primary key.
func (s *Store) GetReviewFile(ctx context.Context, reviewID string, fileID int64) (ReviewFile, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" || fileID <= 0 {
		return ReviewFile{}, fmt.Errorf("%w: review_id and positive file_id are required", ErrInvalidInput)
	}
	var f ReviewFile
	err := s.pool.QueryRow(ctx, `
		SELECT id, review_id, revision, path, old_path, change_type, language,
		       added_lines, deleted_lines, before_content, after_content, before_sha, after_sha, omitted_reason, viewed
		FROM review_files
		WHERE id = $1 AND review_id = $2`, fileID, cleanID).Scan(
		&f.ID, &f.ReviewID, &f.Revision, &f.Path, &f.OldPath, &f.ChangeType, &f.Language,
		&f.AddedLines, &f.DeletedLines, &f.BeforeContent, &f.AfterContent, &f.BeforeSHA, &f.AfterSHA, &f.OmittedReason, &f.Viewed,
	)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewFile{}, ErrNotFound
	}
	return f, err
}

// GetReviewFileByPath fetches one file snapshot for a specific revision and repository path.
func (s *Store) GetReviewFileByPath(ctx context.Context, reviewID string, revision int, filePath string) (ReviewFile, error) {
	cleanID := strings.TrimSpace(reviewID)
	cleanPath := strings.TrimSpace(filePath)
	if cleanID == "" || revision <= 0 || cleanPath == "" {
		return ReviewFile{}, fmt.Errorf("%w: review_id, positive revision, and path are required", ErrInvalidInput)
	}
	var f ReviewFile
	err := s.pool.QueryRow(ctx, `
		SELECT id, review_id, revision, path, old_path, change_type, language,
		       added_lines, deleted_lines, before_content, after_content, before_sha, after_sha, omitted_reason, viewed
		FROM review_files
		WHERE review_id = $1 AND revision = $2 AND path = $3`, cleanID, revision, cleanPath).Scan(
		&f.ID, &f.ReviewID, &f.Revision, &f.Path, &f.OldPath, &f.ChangeType, &f.Language,
		&f.AddedLines, &f.DeletedLines, &f.BeforeContent, &f.AfterContent, &f.BeforeSHA, &f.AfterSHA, &f.OmittedReason, &f.Viewed,
	)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewFile{}, ErrNotFound
	}
	return f, err
}

// DeleteReview removes a review and all child revisions, files, WHY notes, and comments.
func (s *Store) DeleteReview(ctx context.Context, id string) error {
	tag, err := s.pool.Exec(ctx, `DELETE FROM reviews WHERE id = $1`, strings.TrimSpace(id))
	if err != nil {
		return err
	}
	if tag.RowsAffected() == 0 {
		return ErrNotFound
	}
	return nil
}

// UpdateReviewStatus updates a review's overall decision status.
// Approving a review requires a non-archived review and expectedRevision > 0 matching the current ready revision.
func (s *Store) UpdateReviewStatus(ctx context.Context, id, status string, expectedRevision int) (Review, error) {
	cleanID := strings.TrimSpace(id)
	if cleanID == "" {
		return Review{}, fmt.Errorf("%w: review id is required", ErrInvalidInput)
	}
	if expectedRevision < 0 {
		return Review{}, fmt.Errorf("%w: expected_revision must be non-negative", ErrInvalidInput)
	}
	cleanStatus := strings.TrimSpace(status)
	switch cleanStatus {
	case ReviewStatusOpen, ReviewStatusChangesRequested, ReviewStatusApproved, ReviewStatusArchived:
	default:
		return Review{}, fmt.Errorf("%w: invalid review status %q", ErrInvalidInput, status)
	}

	if cleanStatus == ReviewStatusApproved {
		if expectedRevision == 0 {
			return Review{}, fmt.Errorf("%w: expected_revision is required to approve a review", ErrInvalidInput)
		}
		var r Review
		err := s.pool.QueryRow(ctx, `
			UPDATE reviews
			SET status = $2, updated_at = NOW()
			WHERE id = $1
			  AND status <> $5
			  AND current_revision = $3
			  AND EXISTS (
				SELECT 1
				FROM review_revisions
				WHERE review_id = $1 AND revision = $3 AND status = $4
			  )
			  AND NOT EXISTS (
				SELECT 1
				FROM review_audits
				WHERE review_id = $1
				  AND revision = $3
				  AND status IN ('queued', 'reviewing', 'awaiting_triage', 'rebuttal_running')
			  )
			RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha, COALESCE(design_doc_id, ''), status, current_revision, created_at, updated_at`,
			cleanID, cleanStatus, expectedRevision, RevisionStatusReady, ReviewStatusArchived).Scan(
			&r.ID, &r.Project, &r.RepoFullName, &r.Title, &r.Branch, &r.BaseRef, &r.BaseSHA,
			&r.DesignDocID, &r.Status, &r.CurrentRevision, &r.CreatedAt, &r.UpdatedAt)
		if err == nil {
			return r, nil
		}
		if !errors.Is(err, pgx.ErrNoRows) {
			return Review{}, err
		}

		var curStatus string
		var curRev int
		var curRevStatus string
		var activeAuditStatus string
		diagErr := s.pool.QueryRow(ctx, `
			SELECT r.status, r.current_revision, COALESCE(rr.status, ''),
			       COALESCE((
			           SELECT status FROM review_audits
			           WHERE review_id = r.id AND revision = r.current_revision
			             AND status IN ('queued', 'reviewing', 'awaiting_triage', 'rebuttal_running')
			           ORDER BY created_at DESC LIMIT 1
			       ), '')
			FROM reviews r
			LEFT JOIN review_revisions rr
			  ON rr.review_id = r.id AND rr.revision = r.current_revision
			WHERE r.id = $1`, cleanID).Scan(&curStatus, &curRev, &curRevStatus, &activeAuditStatus)
		if errors.Is(diagErr, pgx.ErrNoRows) {
			return Review{}, ErrNotFound
		}
		if diagErr != nil {
			return Review{}, diagErr
		}
		if curStatus == ReviewStatusArchived {
			return Review{}, fmt.Errorf("%w: review is archived, reopen it before approving", ErrConflict)
		}
		if activeAuditStatus != "" {
			return Review{}, fmt.Errorf("%w: wait for or cancel active audit (%s) before approving", ErrConflict, activeAuditStatus)
		}
		return Review{}, fmt.Errorf(
			"%w: review is at revision %d (%s), cannot approve revision %d",
			ErrConflict, curRev, curRevStatus, expectedRevision,
		)
	}

	var r Review
	err := s.pool.QueryRow(ctx, `
		UPDATE reviews
		SET status = $2, updated_at = NOW()
		WHERE id = $1
		RETURNING id, project, repo_full_name, title, branch, base_ref, base_sha, COALESCE(design_doc_id, ''), status, current_revision, created_at, updated_at`,
		cleanID, cleanStatus).Scan(
		&r.ID, &r.Project, &r.RepoFullName, &r.Title, &r.Branch, &r.BaseRef, &r.BaseSHA,
		&r.DesignDocID, &r.Status, &r.CurrentRevision, &r.CreatedAt, &r.UpdatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return Review{}, ErrNotFound
	}
	return r, err
}

// SetReviewFileViewed toggles whether a file row has been marked viewed and propagates to unchanged later revisions.
func (s *Store) SetReviewFileViewed(ctx context.Context, reviewID string, fileID int64, viewed bool) (bool, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" || fileID <= 0 {
		return false, fmt.Errorf("%w: review_id and positive file_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return false, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var lockedID string
	err = tx.QueryRow(ctx, `SELECT id FROM reviews WHERE id = $1 FOR UPDATE`, cleanID).Scan(&lockedID)
	if errors.Is(err, pgx.ErrNoRows) {
		return false, ErrNotFound
	}
	if err != nil {
		return false, err
	}

	var revNum int
	var filePath string
	var targetState reviewFileState
	var out bool
	err = tx.QueryRow(ctx, `
		UPDATE review_files
		SET viewed = $3
		WHERE id = $1 AND review_id = $2
		RETURNING revision, path, old_path, change_type, before_content, after_content, before_sha, after_sha, omitted_reason, viewed`,
		fileID, cleanID, viewed,
	).Scan(
		&revNum, &filePath, &targetState.OldPath, &targetState.ChangeType,
		&targetState.BeforeContent, &targetState.AfterContent,
		&targetState.BeforeSHA, &targetState.AfterSHA, &targetState.OmittedReason, &out,
	)
	if errors.Is(err, pgx.ErrNoRows) {
		return false, ErrNotFound
	}
	if err != nil {
		return false, err
	}

	propagateIDs, err := findUnchangedFollowingFileIDsTx(ctx, tx, cleanID, filePath, revNum, &targetState)
	if err != nil {
		return false, err
	}

	if len(propagateIDs) > 0 {
		if _, err := tx.Exec(ctx, `UPDATE review_files SET viewed = $2 WHERE id = ANY($1)`, propagateIDs, out); err != nil {
			return false, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return false, err
	}
	return out, nil
}

func findUnchangedFollowingFileIDsTx(
	ctx context.Context,
	tx pgx.Tx,
	reviewID, filePath string,
	afterRev int,
	target *reviewFileState,
) ([]int64, error) {
	rows, err := tx.Query(ctx, `
		SELECT id, revision, old_path, change_type, before_content, after_content, before_sha, after_sha, omitted_reason
		FROM review_files
		WHERE review_id = $1 AND path = $2 AND revision > $3
		ORDER BY revision ASC`,
		reviewID, filePath, afterRev,
	)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	var ids []int64
	var nextState reviewFileState
	expectedRev := afterRev + 1
	for rows.Next() {
		var nextID int64
		var nextRev int
		if err := rows.Scan(
			&nextID, &nextRev, &nextState.OldPath, &nextState.ChangeType,
			&nextState.BeforeContent, &nextState.AfterContent,
			&nextState.BeforeSHA, &nextState.AfterSHA, &nextState.OmittedReason,
		); err != nil {
			return nil, err
		}
		if nextRev != expectedRev || !reviewFileUnchanged(target, &nextState) {
			break
		}
		ids = append(ids, nextID)
		expectedRev++
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return ids, nil
}

// AddReviewComment inserts either a root comment thread or a single-level reply.
func (s *Store) AddReviewComment(ctx context.Context, in *AddReviewCommentInput) (ReviewComment, error) {
	if in == nil {
		return ReviewComment{}, fmt.Errorf("%w: comment input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" {
		return ReviewComment{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	author := strings.TrimSpace(in.Author)
	if author != CommentAuthorHuman && author != CommentAuthorAgent {
		return ReviewComment{}, fmt.Errorf("%w: invalid comment author %q", ErrInvalidInput, in.Author)
	}
	body := strings.TrimSpace(in.Body)
	if author == CommentAuthorAgent {
		body = strings.TrimSpace(normalizeEscapedNamespaces(body))
	}
	if body == "" {
		return ReviewComment{}, fmt.Errorf("%w: comment body is required", ErrInvalidInput)
	}
	if err := scanLabeledSecrets("comment", body); err != nil {
		return ReviewComment{}, err
	}
	if err := scanLabeledSecrets("code_snippet", in.CodeSnippet); err != nil {
		return ReviewComment{}, err
	}
	refs, err := normalizeReviewCodeReferences(in.References)
	if err != nil {
		return ReviewComment{}, err
	}
	refsJSON, err := marshalReviewCodeReferences(refs)
	if err != nil {
		return ReviewComment{}, err
	}
	cleanParentStatus := ""
	if in.SetParentStatus != "" {
		var err error
		cleanParentStatus, err = validateCommentStatus(in.SetParentStatus)
		if err != nil {
			return ReviewComment{}, err
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewComment{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if in.ParentID != nil {
		return addReviewReplyTx(ctx, tx, reviewID, author, body, cleanParentStatus, refsJSON, *in.ParentID)
	}

	var currentRev int
	err = tx.QueryRow(ctx, `
		SELECT current_revision FROM reviews WHERE id = $1 FOR UPDATE`, reviewID).Scan(&currentRev)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewComment{}, ErrNotFound
	}
	if err != nil {
		return ReviewComment{}, err
	}

	targetRev := in.Revision
	if targetRev == 0 {
		targetRev = currentRev
	}
	if targetRev < 0 {
		return ReviewComment{}, fmt.Errorf("%w: revision must be positive", ErrInvalidInput)
	}

	var revExists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND revision = $2)`,
		reviewID, targetRev).Scan(&revExists); err != nil {
		return ReviewComment{}, err
	}
	if !revExists {
		return ReviewComment{}, ErrNotFound
	}

	side := strings.TrimSpace(in.Side)
	var filePath, snippet string
	startLine, endLine := in.StartLine, in.EndLine

	switch side {
	case SideGeneral:
		if strings.TrimSpace(in.FilePath) != "" || startLine != 0 || endLine != 0 {
			return ReviewComment{}, fmt.Errorf("%w: general comment cannot set file_path or line numbers", ErrInvalidInput)
		}
		snippet = strings.TrimSpace(in.CodeSnippet)
	case SideAfter, SideBefore:
		var err error
		filePath, err = normalizeReviewPath(in.FilePath)
		if err != nil {
			return ReviewComment{}, err
		}
		var beforeContent, afterContent, omittedReason string
		err = tx.QueryRow(ctx, `
			SELECT before_content, after_content, omitted_reason
			FROM review_files
			WHERE review_id = $1 AND revision = $2 AND path = $3`,
			reviewID, targetRev, filePath).Scan(&beforeContent, &afterContent, &omittedReason)
		if errors.Is(err, pgx.ErrNoRows) {
			return ReviewComment{}, fmt.Errorf("%w: file %q not found in revision %d", ErrInvalidInput, filePath, targetRev)
		}
		if err != nil {
			return ReviewComment{}, err
		}
		if omittedReason != "" {
			return ReviewComment{}, fmt.Errorf("%w: cannot line-comment omitted file %q (%s)", ErrInvalidInput, filePath, omittedReason)
		}
		content := afterContent
		if side == SideBefore {
			content = beforeContent
		}
		maxLines := CountLines(content)
		if maxLines == 0 {
			return ReviewComment{}, fmt.Errorf("%w: file %q has no %s content", ErrInvalidInput, filePath, side)
		}
		if startLine < 1 || endLine < startLine || endLine > maxLines {
			return ReviewComment{}, fmt.Errorf("%w: comment line range %d..%d out of bounds for %s (%s has %d lines)",
				ErrInvalidInput, startLine, endLine, filePath, side, maxLines)
		}
		snippet = in.CodeSnippet
		if strings.TrimSpace(snippet) == "" {
			snippet = ExtractLineSnippet(content, startLine, endLine)
		}
	default:
		return ReviewComment{}, fmt.Errorf("%w: invalid comment side %q", ErrInvalidInput, in.Side)
	}

	created, err := scanReviewComment(tx.QueryRow(ctx, `
		INSERT INTO review_comments (review_id, revision, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json)
		VALUES ($1, $2, NULL, $3, $4, $5, $6, $7, $8, $9, $10, $11::jsonb)
		RETURNING `+reviewCommentColumns,
		reviewID, targetRev, filePath, side, startLine, endLine, snippet, author, body, CommentStatusOpen, refsJSON,
	))
	if err != nil {
		return ReviewComment{}, err
	}

	if _, err := tx.Exec(ctx, `UPDATE reviews SET updated_at = NOW() WHERE id = $1`, reviewID); err != nil {
		return ReviewComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewComment{}, err
	}
	return created, nil
}

func addReviewReplyTx(
	ctx context.Context,
	tx pgx.Tx,
	reviewID, author, body, setParentStatus, refsJSON string,
	parentID int64,
) (ReviewComment, error) {
	var parentReviewID, filePath, side string
	var parentParent *int64
	var rev, startLine, endLine int
	err := tx.QueryRow(ctx, `
		SELECT review_id, revision, parent_id, file_path, side, start_line, end_line
		FROM review_comments
		WHERE id = $1
		FOR UPDATE`, parentID).Scan(
		&parentReviewID, &rev, &parentParent, &filePath, &side, &startLine, &endLine)
	if errors.Is(err, pgx.ErrNoRows) || parentReviewID != reviewID {
		return ReviewComment{}, ErrNotFound
	}
	if err != nil {
		return ReviewComment{}, err
	}
	if parentParent != nil {
		return ReviewComment{}, fmt.Errorf("%w: nested replies are not supported", ErrInvalidInput)
	}

	created, err := scanReviewComment(tx.QueryRow(ctx, `
		INSERT INTO review_comments (review_id, revision, parent_id, file_path, side, start_line, end_line, code_snippet, author, body, status, references_json)
		VALUES ($1, $2, $3, $4, $5, $6, $7, '', $8, $9, $10, $11::jsonb)
		RETURNING `+reviewCommentColumns,
		reviewID, rev, parentID, filePath, side, startLine, endLine, author, body, CommentStatusOpen, refsJSON,
	))
	if err != nil {
		return ReviewComment{}, err
	}

	if setParentStatus != "" {
		if _, err := tx.Exec(ctx, `
			UPDATE review_comments SET status = $2, updated_at = NOW() WHERE id = $1`,
			parentID, setParentStatus); err != nil {
			return ReviewComment{}, err
		}
	}
	if _, err := tx.Exec(ctx, `UPDATE reviews SET updated_at = NOW() WHERE id = $1`, reviewID); err != nil {
		return ReviewComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewComment{}, err
	}
	return created, nil
}

func latestReadyRevision(revisions []ReviewRevisionInfo, fallback int) int {
	for _, rev := range slices.Backward(revisions) {
		if rev.Status == RevisionStatusReady {
			return rev.Revision
		}
	}
	return fallback
}

// UpdateReviewCommentStatus sets a root comment thread's resolution status.
func (s *Store) UpdateReviewCommentStatus(ctx context.Context, reviewID string, commentID int64, status string) (ReviewComment, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" || commentID <= 0 {
		return ReviewComment{}, fmt.Errorf("%w: review_id and positive comment_id are required", ErrInvalidInput)
	}
	cleanStatus, err := validateCommentStatus(status)
	if err != nil {
		return ReviewComment{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewComment{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var parentID *int64
	err = tx.QueryRow(ctx, `
		SELECT parent_id FROM review_comments WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		commentID, cleanID).Scan(&parentID)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewComment{}, ErrNotFound
	}
	if err != nil {
		return ReviewComment{}, err
	}
	if parentID != nil {
		return ReviewComment{}, fmt.Errorf("%w: status can only be changed on root comment threads", ErrInvalidInput)
	}

	updated, err := scanReviewComment(tx.QueryRow(ctx, `
		UPDATE review_comments
		SET status = $3, updated_at = NOW()
		WHERE id = $1 AND review_id = $2
		RETURNING `+reviewCommentColumns,
		commentID, cleanID, cleanStatus))
	if err != nil {
		return ReviewComment{}, err
	}

	if _, err := tx.Exec(ctx, `UPDATE reviews SET updated_at = NOW() WHERE id = $1`, cleanID); err != nil {
		return ReviewComment{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewComment{}, err
	}
	return updated, nil
}

// ListReviewComments returns comment threads filtered by optional revision and status.
func (s *Store) ListReviewComments(ctx context.Context, filter *ReviewCommentFilter) ([]ReviewCommentThread, error) {
	if filter == nil {
		return nil, fmt.Errorf("%w: filter is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(filter.ReviewID)
	if reviewID == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	if filter.Revision < 0 {
		return nil, fmt.Errorf("%w: revision must be non-negative", ErrInvalidInput)
	}

	statusFilter := strings.TrimSpace(filter.Status)
	if statusFilter != "" && statusFilter != "all" {
		var err error
		statusFilter, err = validateCommentStatus(statusFilter)
		if err != nil {
			return nil, err
		}
	}

	var exists bool
	if err := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM reviews WHERE id = $1)`, reviewID).Scan(&exists); err != nil {
		return nil, err
	}
	if !exists {
		return nil, ErrNotFound
	}

	return s.listReviewCommentThreads(ctx, reviewID, filter.Revision, statusFilter, true)
}

type rowsQuerier interface {
	Query(ctx context.Context, sql string, args ...any) (pgx.Rows, error)
}

func loadReviewFilesTx(ctx context.Context, q rowsQuerier, reviewID string, revision int) ([]ReviewFile, error) {
	rows, err := q.Query(ctx, `
		SELECT id, review_id, revision, path, old_path, change_type, language,
		       added_lines, deleted_lines, before_content, after_content, before_sha, after_sha, unified_diff, omitted_reason, viewed
		FROM review_files
		WHERE review_id = $1 AND revision = $2
		ORDER BY id ASC`, reviewID, revision)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewFile{}
	for rows.Next() {
		var f ReviewFile
		if err := rows.Scan(
			&f.ID, &f.ReviewID, &f.Revision, &f.Path, &f.OldPath, &f.ChangeType, &f.Language,
			&f.AddedLines, &f.DeletedLines, &f.BeforeContent, &f.AfterContent, &f.BeforeSHA, &f.AfterSHA, &f.UnifiedDiff, &f.OmittedReason, &f.Viewed,
		); err != nil {
			return nil, err
		}
		out = append(out, f)
	}
	return out, rows.Err()
}

func (s *Store) listReviewRevisionsInfo(ctx context.Context, reviewID string) ([]ReviewRevisionInfo, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT revision, head_sha, step_summary_md, status, source_agent, created_at
		FROM review_revisions
		WHERE review_id = $1
		ORDER BY revision ASC`, reviewID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewRevisionInfo{}
	for rows.Next() {
		var info ReviewRevisionInfo
		if err := rows.Scan(&info.Revision, &info.HeadSHA, &info.StepSummaryMD, &info.Status, &info.SourceAgent, &info.CreatedAt); err != nil {
			return nil, err
		}
		out = append(out, info)
	}
	return out, rows.Err()
}

func (s *Store) getReviewRevision(ctx context.Context, reviewID string, revision int) (ReviewRevision, error) {
	var rev ReviewRevision
	var testsRaw, orderRaw, diagramRaw []byte
	err := s.pool.QueryRow(ctx, `
		SELECT review_id, revision, base_sha, head_sha, summary_md, step_summary_md, tests_json, reading_order, diagram_mermaid, diagram_json, guidance_from_revision, snapshot_origin, status, source_agent, created_at
		FROM review_revisions
		WHERE review_id = $1 AND revision = $2`, reviewID, revision).Scan(
		&rev.ReviewID, &rev.Revision, &rev.BaseSHA, &rev.HeadSHA, &rev.SummaryMD, &rev.StepSummaryMD,
		&testsRaw, &orderRaw, &rev.DiagramMermaid, &diagramRaw, &rev.GuidanceFromRevision, &rev.SnapshotOrigin, &rev.Status, &rev.SourceAgent, &rev.CreatedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewRevision{}, ErrNotFound
	}
	if err != nil {
		return ReviewRevision{}, err
	}
	if len(testsRaw) > 0 {
		if err := json.Unmarshal(testsRaw, &rev.Tests); err != nil {
			return ReviewRevision{}, err
		}
	}
	if len(orderRaw) > 0 {
		if err := json.Unmarshal(orderRaw, &rev.ReadingOrder); err != nil {
			return ReviewRevision{}, err
		}
	}
	if len(diagramRaw) > 0 && string(diagramRaw) != "null" {
		var diagram ReviewDiagram
		if err := json.Unmarshal(diagramRaw, &diagram); err != nil {
			return ReviewRevision{}, fmt.Errorf("decode review diagram: %w", err)
		}
		rev.Diagram = &diagram
	}
	if rev.Tests == nil {
		rev.Tests = []ReviewTestEntry{}
	}
	if rev.ReadingOrder == nil {
		rev.ReadingOrder = []string{}
	}
	return rev, nil
}

func (s *Store) listReviewWhyNotes(ctx context.Context, reviewID string, revision int) ([]ReviewWhyNote, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT `+reviewWhyNoteColumns+`
		FROM review_why_notes
		WHERE review_id = $1 AND ($2 = 0 OR revision = $2)
		ORDER BY order_index ASC, id ASC`, reviewID, revision)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewWhyNote{}
	for rows.Next() {
		n, err := scanReviewWhyNote(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, n)
	}
	return out, rows.Err()
}

func scanReviewWhyNote(row pgx.Row) (ReviewWhyNote, error) {
	var n ReviewWhyNote
	var refsRaw []byte
	err := row.Scan(
		&n.ID, &n.ReviewID, &n.Revision, &n.FilePath, &n.Side,
		&n.StartLine, &n.EndLine, &n.OrderIndex, &n.Category, &n.BodyMD, &refsRaw, &n.CreatedAt,
	)
	if err != nil {
		return n, err
	}
	refs, err := decodeReviewCodeReferences(refsRaw)
	if err != nil {
		return n, err
	}
	n.References = refs
	return n, nil
}

func (s *Store) listReviewCommentThreads(ctx context.Context, reviewID string, revision int, statusFilter string, includeWhy bool) ([]ReviewCommentThread, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT `+reviewCommentColumns+`
		FROM review_comments
		WHERE review_id = $1
		  AND parent_id IS NULL
		  AND ($2 = 0 OR revision = $2)
		  AND ($3 = '' OR $3 = 'all' OR status = $3)
		ORDER BY id ASC`, reviewID, revision, statusFilter)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	roots := []ReviewComment{}
	rootIDs := []int64{}
	for rows.Next() {
		c, err := scanReviewComment(rows)
		if err != nil {
			return nil, err
		}
		roots = append(roots, c)
		rootIDs = append(rootIDs, c.ID)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(roots) == 0 {
		return []ReviewCommentThread{}, nil
	}

	repliesByParent, err := s.listReviewCommentReplies(ctx, rootIDs)
	if err != nil {
		return nil, err
	}
	var allWhyNotes []ReviewWhyNote
	if includeWhy {
		allWhyNotes, err = s.listReviewWhyNotes(ctx, reviewID, revision)
		if err != nil {
			return nil, err
		}
	}

	threads := make([]ReviewCommentThread, 0, len(roots))
	for i := range roots {
		root := &roots[i]
		replies := repliesByParent[root.ID]
		if replies == nil {
			replies = []ReviewComment{}
		}
		nearby := []ReviewWhyNote{}
		if includeWhy {
			nearby = matchingWhyNotesForComment(root, allWhyNotes)
		}
		threads = append(threads, ReviewCommentThread{
			Root:           *root,
			Replies:        replies,
			NearbyWhyNotes: nearby,
		})
	}
	return threads, nil
}

// ReviewExists reports whether a review with reviewID exists.
func (s *Store) ReviewExists(ctx context.Context, reviewID string) (bool, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return false, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	var exists bool
	err := s.pool.QueryRow(ctx, `SELECT EXISTS (SELECT 1 FROM reviews WHERE id = $1)`, cleanID).Scan(&exists)
	return exists, err
}

// ReviewWatchState holds human comments after a cursor along with the review's current status and revision.
type ReviewWatchState struct {
	Comments        []ReviewComment
	Status          string
	CurrentRevision int
}

// GetReviewWatchState returns the status and current revision for reviewID without loading comments.
func (s *Store) GetReviewWatchState(ctx context.Context, reviewID string) (ReviewWatchState, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" {
		return ReviewWatchState{}, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}
	var state ReviewWatchState
	err := s.pool.QueryRow(ctx, `SELECT status, current_revision FROM reviews WHERE id = $1`, cleanID).Scan(&state.Status, &state.CurrentRevision)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewWatchState{}, ErrNotFound
	}
	if err != nil {
		return ReviewWatchState{}, err
	}
	return state, nil
}

// ListHumanReviewCommentsAfter returns human comments with ID > afterID for reviewID along with the review status and current revision.
func (s *Store) ListHumanReviewCommentsAfter(ctx context.Context, reviewID string, afterID int64) (ReviewWatchState, error) {
	cleanID := strings.TrimSpace(reviewID)
	if cleanID == "" || afterID < 0 {
		return ReviewWatchState{}, fmt.Errorf("%w: review_id is required and after_comment must be non-negative", ErrInvalidInput)
	}

	state, err := s.GetReviewWatchState(ctx, cleanID)
	if err != nil {
		return ReviewWatchState{}, err
	}

	rows, err := s.pool.Query(ctx, `
		SELECT `+reviewCommentColumns+`
		FROM review_comments
		WHERE review_id = $1 AND author = $2 AND id > $3
		ORDER BY id ASC`, cleanID, CommentAuthorHuman, afterID)
	if err != nil {
		return ReviewWatchState{}, err
	}
	defer rows.Close()

	state.Comments = []ReviewComment{}
	for rows.Next() {
		c, err := scanReviewComment(rows)
		if err != nil {
			return ReviewWatchState{}, err
		}
		state.Comments = append(state.Comments, c)
	}
	if err := rows.Err(); err != nil {
		return ReviewWatchState{}, err
	}
	return state, nil
}

func (s *Store) listReviewCommentReplies(ctx context.Context, rootIDs []int64) (map[int64][]ReviewComment, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT `+reviewCommentColumns+`
		FROM review_comments
		WHERE parent_id = ANY($1)
		ORDER BY id ASC`, rootIDs)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make(map[int64][]ReviewComment, len(rootIDs))
	for rows.Next() {
		c, err := scanReviewComment(rows)
		if err != nil {
			return nil, err
		}
		if c.ParentID != nil {
			out[*c.ParentID] = append(out[*c.ParentID], c)
		}
	}
	return out, rows.Err()
}

func scanReviewComment(row pgx.Row) (ReviewComment, error) {
	var c ReviewComment
	var refsRaw []byte
	err := row.Scan(
		&c.ID, &c.ReviewID, &c.Revision, &c.ParentID,
		&c.FilePath, &c.Side, &c.StartLine, &c.EndLine,
		&c.CodeSnippet, &c.Author, &c.Body, &c.Status, &refsRaw,
		&c.CreatedAt, &c.UpdatedAt,
	)
	if err != nil {
		return c, err
	}
	refs, err := decodeReviewCodeReferences(refsRaw)
	if err != nil {
		return c, err
	}
	c.References = refs
	return c, nil
}

func marshalReviewCodeReferences(refs []ReviewCodeReference) (string, error) {
	if len(refs) == 0 {
		return "[]", nil
	}
	raw, err := json.Marshal(refs)
	if err != nil {
		return "", err
	}
	return string(raw), nil
}

func decodeReviewCodeReferences(refsRaw []byte) ([]ReviewCodeReference, error) {
	if len(refsRaw) == 0 || string(refsRaw) == "[]" {
		return nil, nil
	}
	var refs []ReviewCodeReference
	if err := json.Unmarshal(refsRaw, &refs); err != nil {
		return nil, fmt.Errorf("decode review references: %w", err)
	}
	if len(refs) == 0 {
		return nil, nil
	}
	return refs, nil
}

func unescapeSingleLineCodeSnippet(raw string) string {
	normalized := strings.ReplaceAll(strings.ReplaceAll(raw, "\r\n", "\n"), "\r", "\n")
	if strings.ContainsRune(normalized, '\n') ||
		(!strings.Contains(normalized, `\n`) && !strings.Contains(normalized, `\t`) && !strings.Contains(normalized, `\r`)) {
		return normalized
	}

	var out strings.Builder
	out.Grow(len(normalized))

	inDoubleQuote := false
	inBacktick := false
	inLineComment := false
	outerNewlines := 0
	outerTabs := 0

	for i := 0; i < len(normalized); {
		ch := normalized[i]
		var next byte
		if i+1 < len(normalized) {
			next = normalized[i+1]
		}

		if inDoubleQuote {
			if ch == '\\' && i+1 < len(normalized) {
				out.WriteByte(ch)
				out.WriteByte(next)
				i += 2
				continue
			}
			out.WriteByte(ch)
			if ch == '"' {
				inDoubleQuote = false
			}
			i++
			continue
		}

		if inBacktick {
			out.WriteByte(ch)
			if ch == '`' {
				inBacktick = false
			}
			i++
			continue
		}

		if ch == '\\' {
			if strings.HasPrefix(normalized[i:], `\r\n`) {
				out.WriteByte('\n')
				outerNewlines++
				inLineComment = false
				i += 4
				continue
			}
			if next == 'n' || next == 'r' {
				out.WriteByte('\n')
				outerNewlines++
				inLineComment = false
				i += 2
				continue
			}
			if next == 't' {
				out.WriteByte('\t')
				outerTabs++
				i += 2
				continue
			}
			out.WriteByte(ch)
			i++
			continue
		}

		if !inLineComment {
			if ch == '/' && next == '/' {
				inLineComment = true
				out.WriteString("//")
				i += 2
				continue
			}
			// Preserve character literals like '\n' or '"' without treating comment apostrophes as delimiters.
			if ch == '\'' {
				if i+2 < len(normalized) && next != '\'' && next != '\\' && normalized[i+2] == '\'' {
					out.WriteString(normalized[i : i+3])
					i += 3
					continue
				}
				if i+3 < len(normalized) && next == '\\' && normalized[i+3] == '\'' {
					out.WriteString(normalized[i : i+4])
					i += 4
					continue
				}
			}
			switch ch {
			case '"':
				inDoubleQuote = true
			case '`':
				inBacktick = true
			}
		}

		out.WriteByte(ch)
		i++
	}

	leadingTab := strings.HasPrefix(strings.TrimLeft(normalized, " "), `\t`)
	if outerNewlines > 0 || (leadingTab && outerTabs > 0) {
		return out.String()
	}
	return normalized
}

func normalizeReviewCodeReferences(refs []ReviewCodeReference) ([]ReviewCodeReference, error) {
	if len(refs) == 0 {
		return nil, nil
	}
	if len(refs) > maxCommentReferences {
		return nil, fmt.Errorf("%w: at most %d references are allowed per entry", ErrInvalidInput, maxCommentReferences)
	}
	out := make([]ReviewCodeReference, 0, len(refs))
	for _, ref := range refs {
		filePath, err := normalizeReviewPath(ref.FilePath)
		if err != nil {
			return nil, fmt.Errorf("reference file_path: %w", err)
		}
		symbol := strings.TrimSpace(ref.Symbol)
		if strings.ContainsRune(symbol, 0) {
			return nil, fmt.Errorf("%w: binary NUL byte in reference symbol for %s", ErrInvalidInput, filePath)
		}
		if err := scanLabeledSecrets("reference_symbol", symbol); err != nil {
			return nil, err
		}
		startLine, endLine := ref.StartLine, ref.EndLine
		if startLine < 0 || endLine < 0 {
			return nil, fmt.Errorf("%w: reference line numbers must be non-negative", ErrInvalidInput)
		}
		if startLine == 0 && endLine > 0 {
			startLine = endLine
		}
		if startLine > 0 && endLine == 0 {
			endLine = startLine
		}
		if endLine > 0 && endLine < startLine {
			return nil, fmt.Errorf("%w: reference end_line %d precedes start_line %d", ErrInvalidInput, endLine, startLine)
		}
		snippet := unescapeSingleLineCodeSnippet(ref.Snippet)
		snippet = strings.TrimRight(strings.TrimLeft(snippet, "\n"), "\n \t")
		if strings.ContainsRune(snippet, 0) {
			return nil, fmt.Errorf("%w: binary NUL byte in reference snippet for %s", ErrInvalidInput, filePath)
		}
		if strings.TrimSpace(snippet) == "" {
			return nil, fmt.Errorf("%w: reference snippet is required for %s", ErrInvalidInput, filePath)
		}
		if len(snippet) > maxReferenceSnippetBytes {
			return nil, fmt.Errorf("%w: reference snippet for %s exceeds %d bytes", ErrInvalidInput, filePath, maxReferenceSnippetBytes)
		}
		if err := scanLabeledSecrets("reference_snippet", snippet); err != nil {
			return nil, err
		}
		out = append(out, ReviewCodeReference{
			FilePath:  filePath,
			Symbol:    symbol,
			StartLine: startLine,
			EndLine:   endLine,
			Snippet:   snippet,
		})
	}
	return out, nil
}

func matchingWhyNotesForComment(c *ReviewComment, notes []ReviewWhyNote) []ReviewWhyNote {
	out := []ReviewWhyNote{}
	if c.Side == SideGeneral {
		return out
	}
	for i := range notes {
		n := &notes[i]
		if n.Revision != c.Revision || n.FilePath != c.FilePath {
			continue
		}
		if n.Side == SideFile || (n.Side == c.Side && n.StartLine <= c.EndLine && n.EndLine >= c.StartLine) {
			out = append(out, *n)
		}
	}
	return out
}

func validateReviewStatusFilter(status string) (string, error) {
	switch status {
	case ReviewStatusDraft, ReviewStatusOpen, ReviewStatusChangesRequested, ReviewStatusApproved, ReviewStatusArchived:
		return status, nil
	default:
		return "", fmt.Errorf("%w: invalid review status %q", ErrInvalidInput, status)
	}
}

func validateCommentStatus(status string) (string, error) {
	clean := strings.TrimSpace(status)
	switch clean {
	case CommentStatusOpen, CommentStatusAddressed, CommentStatusResolved:
		return clean, nil
	default:
		return "", fmt.Errorf("%w: invalid comment status %q", ErrInvalidInput, status)
	}
}

func isASCIIUpper(b byte) bool {
	return b >= 'A' && b <= 'Z'
}

func isASCIILower(b byte) bool {
	return b >= 'a' && b <= 'z'
}

func isASCIIDigit(b byte) bool {
	return b >= '0' && b <= '9'
}

func isASCIIWord(b byte) bool {
	return isASCIIUpper(b) || isASCIILower(b) || isASCIIDigit(b) || b == '_'
}

func hasASCIILower(s string) bool {
	for i := range len(s) {
		if isASCIILower(s[i]) {
			return true
		}
	}
	return false
}

func isDisallowedNamespaceLeftChar(b byte) bool {
	return isASCIIWord(b) || b == ':' || b == '\\' || b == '/'
}

func readASCIIIdent(s string, pos int) (string, int, bool) {
	if pos >= len(s) {
		return "", 0, false
	}
	first := s[pos]
	if !isASCIIUpper(first) && !isASCIILower(first) && first != '_' {
		return "", 0, false
	}
	end := pos + 1
	for end < len(s) && isASCIIWord(s[end]) {
		end++
	}
	return s[pos:end], end, true
}

func findClosingQuote(s string, openPos int, quote byte) int {
	for i := openPos + 1; i < len(s); {
		if s[i] == '\\' {
			i += 2
			continue
		}
		if s[i] == quote {
			return i
		}
		i++
	}
	return -1
}

func isPossessiveApostrophe(s string, pos int) bool {
	if pos > 0 && isASCIIWord(s[pos-1]) {
		return true
	}
	if pos+1 < len(s) && (s[pos+1] == 's' || s[pos+1] == 'S') {
		return pos+2 == len(s) || !isASCIIWord(s[pos+2])
	}
	return false
}

func classifyNamespaceSegment(ident string, priorCount int) (accepted, terminal bool) {
	if isASCIIUpper(ident[0]) && len(ident) >= 2 {
		return true, false
	}
	if (isASCIILower(ident[0]) || ident[0] == '_') && len(ident) >= 3 && strings.ContainsRune(ident, '_') {
		return true, true
	}
	if priorCount >= 2 && isASCIILower(ident[0]) && len(ident) >= 2 {
		return true, true
	}
	return false, false
}

func parseEscapedNamespaceToken(seg string, start int) (string, int, bool) {
	pos := start
	for pos < len(seg) && seg[pos] == '\\' {
		pos++
	}
	leadCount := pos - start

	firstIdent, pos, ok := readASCIIIdent(seg, pos)
	if !ok || !isASCIIUpper(firstIdent[0]) || len(firstIdent) < 2 {
		return "", 0, false
	}

	segments := []string{firstIdent}
	hasDoubleInternal := false

	for pos < len(seg) && seg[pos] == '\\' {
		sepStart := pos
		for pos < len(seg) && seg[pos] == '\\' {
			pos++
		}
		sepCount := pos - sepStart
		ident, next, identOK := readASCIIIdent(seg, pos)
		if !identOK {
			pos = sepStart
			break
		}
		accepted, terminal := classifyNamespaceSegment(ident, len(segments))
		if !accepted {
			pos = sepStart
			break
		}
		pos = next
		segments = append(segments, ident)
		if sepCount >= 2 {
			hasDoubleInternal = true
		}
		if terminal {
			break
		}
	}

	if pos < len(seg) && seg[pos] == '\\' {
		return "", 0, false
	}
	if len(segments) >= 2 && !hasDoubleInternal {
		return "", 0, false
	}
	if len(segments) == 1 && (leadCount < 2 || !hasASCIILower(segments[0])) {
		return "", 0, false
	}

	joined := strings.Join(segments, `\`)
	if leadCount > 0 {
		return `\` + joined, pos, true
	}
	return joined, pos, true
}

func normalizeEscapedNamespacesSegment(seg string, inCodeSpan bool) string {
	if !strings.Contains(seg, `\\`) {
		return seg
	}
	var out strings.Builder
	out.Grow(len(seg))

	for i := 0; i < len(seg); {
		ch := seg[i]
		if ch == '"' || (ch == '\'' && (inCodeSpan || !isPossessiveApostrophe(seg, i))) {
			if end := findClosingQuote(seg, i, ch); end >= 0 {
				out.WriteString(seg[i : end+1])
				i = end + 1
				continue
			}
		}
		if (ch == '\\' || isASCIIUpper(ch)) && (i == 0 || !isDisallowedNamespaceLeftChar(seg[i-1])) {
			if repl, nextPos, ok := parseEscapedNamespaceToken(seg, i); ok {
				out.WriteString(repl)
				i = nextPos
				continue
			}
		}
		out.WriteByte(ch)
		i++
	}

	return out.String()
}

func findClosingBacktickRun(line string, start, tickLen int) int {
	for i := start; i < len(line); {
		if line[i] != '`' {
			i++
			continue
		}
		runEnd := i + 1
		for runEnd < len(line) && line[runEnd] == '`' {
			runEnd++
		}
		if runEnd-i == tickLen {
			return i
		}
		i = runEnd
	}
	return -1
}

func normalizeEscapedNamespacesLine(line string) string {
	if !strings.Contains(line, `\\`) {
		return line
	}
	var out strings.Builder
	out.Grow(len(line))

	for i := 0; i < len(line); {
		if line[i] != '`' {
			nextTick := strings.IndexByte(line[i:], '`')
			if nextTick < 0 {
				out.WriteString(normalizeEscapedNamespacesSegment(line[i:], false))
				break
			}
			out.WriteString(normalizeEscapedNamespacesSegment(line[i:i+nextTick], false))
			i += nextTick
			continue
		}

		runEnd := i + 1
		for runEnd < len(line) && line[runEnd] == '`' {
			runEnd++
		}
		closeIdx := findClosingBacktickRun(line, runEnd, runEnd-i)
		if closeIdx < 0 {
			out.WriteString(line[i:runEnd])
			i = runEnd
			continue
		}
		out.WriteString(line[i:runEnd])
		out.WriteString(normalizeEscapedNamespacesSegment(line[runEnd:closeIdx], true))
		closeEnd := closeIdx + (runEnd - i)
		out.WriteString(line[closeIdx:closeEnd])
		i = closeEnd
	}

	return out.String()
}

// normalizeEscapedNamespaces collapses repeated backslashes produced when JSON callers over-escape PHP-style namespaces outside fenced blocks and quotes.
func normalizeEscapedNamespaces(raw string) string {
	if !strings.Contains(raw, `\\`) {
		return raw
	}
	var out strings.Builder
	out.Grow(len(raw))
	inFence := false

	rest := raw
	for rest != "" {
		line, after, hasNL := strings.Cut(rest, "\n")
		rest = after
		eol := ""
		if hasNL {
			if trimmed, hadCR := strings.CutSuffix(line, "\r"); hadCR {
				line = trimmed
				eol = "\r\n"
			} else {
				eol = "\n"
			}
		}

		if strings.HasPrefix(strings.TrimLeft(line, " \t"), "```") {
			inFence = !inFence
		} else if !inFence {
			line = normalizeEscapedNamespacesLine(line)
		}
		out.WriteString(line)
		out.WriteString(eol)
	}

	return out.String()
}

func cleanDiagramDisplayText(fieldLabel, raw string, required bool) (string, error) {
	return cleanDiagramText(fieldLabel, normalizeEscapedNamespaces(raw), required)
}

func cleanDiagramText(fieldLabel, raw string, required bool) (string, error) {
	if strings.ContainsRune(raw, 0) {
		return "", fmt.Errorf("%w: binary NUL byte in %s", ErrInvalidInput, fieldLabel)
	}
	clean := strings.TrimSpace(raw)
	if required && clean == "" {
		return "", fmt.Errorf("%w: %s is required", ErrInvalidInput, fieldLabel)
	}
	if err := scanLabeledSecrets(fieldLabel, clean); err != nil {
		return "", err
	}
	return clean, nil
}

func validateDiagramEnum(fieldLabel, raw string, allowed []string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(raw))
	if clean == "" {
		return "", nil
	}
	if slices.Contains(allowed, clean) {
		return clean, nil
	}
	return "", fmt.Errorf("%w: invalid %s %q", ErrInvalidInput, fieldLabel, raw)
}

func normalizeReviewDiagram(d *ReviewDiagram) (*ReviewDiagram, error) {
	if d == nil {
		return nil, nil
	}
	if len(d.Nodes) == 0 {
		return nil, fmt.Errorf("%w: diagram requires at least one node", ErrInvalidInput)
	}
	if len(d.Groups) > maxDiagramGroups {
		return nil, fmt.Errorf("%w: diagram allows at most %d groups", ErrInvalidInput, maxDiagramGroups)
	}
	if len(d.Nodes) > maxDiagramNodes {
		return nil, fmt.Errorf("%w: diagram allows at most %d nodes", ErrInvalidInput, maxDiagramNodes)
	}
	if len(d.Edges) > maxDiagramEdges {
		return nil, fmt.Errorf("%w: diagram allows at most %d edges", ErrInvalidInput, maxDiagramEdges)
	}

	title, err := cleanDiagramDisplayText("diagram.title", d.Title, false)
	if err != nil {
		return nil, err
	}
	subtitle, err := cleanDiagramDisplayText("diagram.subtitle", d.Subtitle, false)
	if err != nil {
		return nil, err
	}
	direction, err := validateDiagramEnum("diagram.direction", d.Direction, []string{"lr", "tb"})
	if err != nil {
		return nil, err
	}

	groupIDs := make(map[string]struct{}, len(d.Groups))
	groups := make([]ReviewDiagramGroup, 0, len(d.Groups))
	for i, g := range d.Groups {
		id, err := cleanDiagramText(fmt.Sprintf("diagram.groups[%d].id", i), g.ID, true)
		if err != nil {
			return nil, err
		}
		if _, dup := groupIDs[id]; dup {
			return nil, fmt.Errorf("%w: duplicate diagram group id %q", ErrInvalidInput, id)
		}
		groupIDs[id] = struct{}{}

		gTitle, err := cleanDiagramDisplayText(fmt.Sprintf("diagram.groups[%d].title", i), g.Title, true)
		if err != nil {
			return nil, err
		}
		tone, err := validateDiagramEnum(fmt.Sprintf("diagram.groups[%d].tone", i), g.Tone, []string{"neutral", "blue", "green", "amber", "red", "purple"})
		if err != nil {
			return nil, err
		}
		groups = append(groups, ReviewDiagramGroup{
			ID:    id,
			Title: gTitle,
			Tone:  tone,
		})
	}

	nodeIDs := make(map[string]struct{}, len(d.Nodes))
	nodes := make([]ReviewDiagramNode, 0, len(d.Nodes))
	for i, n := range d.Nodes {
		id, err := cleanDiagramText(fmt.Sprintf("diagram.nodes[%d].id", i), n.ID, true)
		if err != nil {
			return nil, err
		}
		if _, dup := nodeIDs[id]; dup {
			return nil, fmt.Errorf("%w: duplicate diagram node id %q", ErrInvalidInput, id)
		}
		nodeIDs[id] = struct{}{}

		groupID, err := cleanDiagramText(fmt.Sprintf("diagram.nodes[%d].group", i), n.Group, false)
		if err != nil {
			return nil, err
		}
		if groupID != "" {
			if _, ok := groupIDs[groupID]; !ok {
				return nil, fmt.Errorf("%w: diagram node %q references unknown group %q", ErrInvalidInput, id, groupID)
			}
		}

		label, err := cleanDiagramDisplayText(fmt.Sprintf("diagram.nodes[%d].label", i), n.Label, true)
		if err != nil {
			return nil, err
		}
		detail, err := cleanDiagramDisplayText(fmt.Sprintf("diagram.nodes[%d].detail", i), n.Detail, false)
		if err != nil {
			return nil, err
		}
		role, err := validateDiagramEnum(fmt.Sprintf("diagram.nodes[%d].role", i), n.Role, []string{"default", "entry", "guard", "io", "warn", "error", "shutdown"})
		if err != nil {
			return nil, err
		}
		refs, err := normalizeReviewCodeReferences(n.References)
		if err != nil {
			return nil, err
		}
		nodes = append(nodes, ReviewDiagramNode{
			ID:         id,
			Group:      groupID,
			Label:      label,
			Detail:     detail,
			Role:       role,
			References: refs,
		})
	}

	edges := make([]ReviewDiagramEdge, 0, len(d.Edges))
	for i, e := range d.Edges {
		from, err := cleanDiagramText(fmt.Sprintf("diagram.edges[%d].from", i), e.From, true)
		if err != nil {
			return nil, err
		}
		to, err := cleanDiagramText(fmt.Sprintf("diagram.edges[%d].to", i), e.To, true)
		if err != nil {
			return nil, err
		}
		if _, ok := nodeIDs[from]; !ok {
			return nil, fmt.Errorf("%w: diagram edge references unknown source node %q", ErrInvalidInput, from)
		}
		if _, ok := nodeIDs[to]; !ok {
			return nil, fmt.Errorf("%w: diagram edge references unknown target node %q", ErrInvalidInput, to)
		}
		eLabel, err := cleanDiagramDisplayText(fmt.Sprintf("diagram.edges[%d].label", i), e.Label, false)
		if err != nil {
			return nil, err
		}
		style, err := validateDiagramEnum(fmt.Sprintf("diagram.edges[%d].style", i), e.Style, []string{"solid", "dashed"})
		if err != nil {
			return nil, err
		}
		edges = append(edges, ReviewDiagramEdge{
			From:  from,
			To:    to,
			Label: eLabel,
			Style: style,
		})
	}

	return &ReviewDiagram{
		Title:     title,
		Subtitle:  subtitle,
		Direction: direction,
		Groups:    groups,
		Nodes:     nodes,
		Edges:     edges,
	}, nil
}
