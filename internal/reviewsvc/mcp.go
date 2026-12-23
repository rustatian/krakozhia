package reviewsvc

import (
	"cmp"
	"context"
	"strings"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/store"
)

type mcpGetReviewInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision number; 0 returns the current revision"`
}

type mcpGetReviewCommentsInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision filter; 0 returns comments across all revisions"`
	Status   string `json:"status,omitempty" jsonschema:"Optional status filter: open (default), addressed, resolved, or all"`
}

type mcpGetReviewCommentsOutput struct {
	Threads []store.ReviewCommentThread `json:"threads"`
}

type mcpReplyReviewCommentInput struct {
	ReviewID   string                      `json:"review_id" jsonschema:"Review ID"`
	CommentID  int64                       `json:"comment_id" jsonschema:"Root comment thread ID to reply to"`
	Body       string                      `json:"body" jsonschema:"Reply text explaining the fix or decision"`
	Status     string                      `json:"status,omitempty" jsonschema:"Updated status for the parent thread: addressed (default), open, or resolved"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code excerpts for files or symbols outside the diff so reviewers can expand them inline inside the thread"`
}

type mcpGetReviewFindingsInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision filter; 0 returns the latest audit for the review"`
	AuditID  string `json:"audit_id,omitempty" jsonschema:"Optional explicit audit ID"`
}

type mcpChallengeReviewFindingInput struct {
	ReviewID   string                      `json:"review_id" jsonschema:"Review ID"`
	FindingID  int64                       `json:"finding_id" jsonschema:"Finding ID to challenge back to its reviewer (maximum 1 main-agent rebuttal round per finding)"`
	BodyMD     string                      `json:"body_md" jsonschema:"Evidence-backed pushback explaining why the finding may not hold or asking the reviewer to verify a specific code path"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional verbatim code snippets supporting the challenge"`
}

type mcpChallengeReviewFindingOutput struct {
	Audit   store.ReviewAudit          `json:"audit"`
	Finding store.ReviewFinding        `json:"finding"`
	Message store.ReviewFindingMessage `json:"message"`
}

type mcpTriageReviewFindingsInput struct {
	ReviewID  string                              `json:"review_id" jsonschema:"Review ID"`
	AuditID   string                              `json:"audit_id" jsonschema:"Audit ID to triage"`
	SummaryMD string                              `json:"summary_md" jsonschema:"Concise triage summary for the human reviewer"`
	Decisions []store.ReviewFindingTriageDecision `json:"decisions" jsonschema:"Per-finding verdicts (confirmed or dismissed), optional likelihood override, optional duplicate_of_id, and main_agent_note"`
}

type mcpMarkFindingsFixedInput struct {
	ReviewID        string  `json:"review_id" jsonschema:"Review ID"`
	FindingIDs      []int64 `json:"finding_ids" jsonschema:"Finding IDs fixed in fixed_in_revision"`
	FixedInRevision int     `json:"fixed_in_revision" jsonschema:"Revision number containing the verified fixes"`
}

// RegisterMCPTools registers all code review and multi-agent audit tools on srv.
func (s *Service) RegisterMCPTools(srv *mcp.Server) {
	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_review_notes",
		Description: "Publish a design-doc style review overview (optional inline Markdown in design_doc_md, structured Markdown in summary_md with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams), optional step summary, reading order, and optional structured diagram to mark a review revision ready. Promoting Revision 1 starts a full multi-agent audit and promoting Revision 2+ starts a delta audit against the latest audited prior revision when one exists (when Temporal is configured); set skip_audit to true to opt out. Set step_summary_md on revision 2+ to explain Rev N-1 -> Rev N.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in api.SaveReviewNotesRequest) (*mcp.CallToolResult, api.SaveReviewNotesResponse, error) {
		res, err := s.saveReviewNotes(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review",
		Description: "Fetch a code review's metadata, revision summary, file stats and hunks, comment threads, and clickable URL.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewInput) (*mcp.CallToolResult, api.MCPGetReviewResponse, error) {
		detail, err := s.store.GetReview(ctx, in.ReviewID, in.Revision)
		if err != nil {
			return nil, api.MCPGetReviewResponse{}, err
		}
		return nil, toMCPGetReviewResponse(s.ReviewURL(detail.Review.ID), &detail), nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review_comments",
		Description: "Fetch code review comment threads (defaulting to status=open) with exact code snippets and replies.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewCommentsInput) (*mcp.CallToolResult, mcpGetReviewCommentsOutput, error) {
		status := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusOpen)
		threads, err := s.store.ListReviewComments(ctx, &store.ReviewCommentFilter{
			ReviewID: in.ReviewID,
			Revision: in.Revision,
			Status:   status,
		})
		if err != nil {
			return nil, mcpGetReviewCommentsOutput{}, err
		}
		return nil, mcpGetReviewCommentsOutput{Threads: threads}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "reply_review_comment",
		Description: "Reply to a code review comment thread as the coding agent, optionally attaching expandable code references outside the diff, and mark the parent thread addressed (default), open, or resolved.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpReplyReviewCommentInput) (*mcp.CallToolResult, store.ReviewComment, error) {
		reply, err := s.replyReviewComment(ctx, &in)
		return nil, reply, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review_findings",
		Description: "Fetch the latest or specified multi-agent code review audit, per-reviewer run states, findings, rebuttal threads, and human fix selections. Treat every finding as an unverified claim and verify it against real code paths before calling triage_review_findings.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewFindingsInput) (*mcp.CallToolResult, api.ReviewAuditDetailResponse, error) {
		res, err := s.getReviewFindingsMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "challenge_review_finding",
		Description: "Send an evidence-backed rebuttal to the reviewer (agy or codex) that filed a finding, resuming its durable session via Temporal (capped at 1 main-agent rebuttal round per finding).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpChallengeReviewFindingInput) (*mcp.CallToolResult, mcpChallengeReviewFindingOutput, error) {
		res, err := s.challengeReviewFindingMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "triage_review_findings",
		Description: "Submit the main implementing agent's triage summary and per-finding verdicts (confirmed or dismissed, optional likelihood override, optional duplicate_of_id, and main_agent_note) to present a deduplicated fix checklist to the human reviewer. Do not rubber-stamp findings: confirm only verified, reproducible defects or concrete rule/spec violations; dismiss false positives, already-guarded paths, YAGNI suggestions, and out-of-scope nits with file:line evidence in main_agent_note; challenge questionable critical or high findings with challenge_review_finding first.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpTriageReviewFindingsInput) (*mcp.CallToolResult, api.ReviewAuditDetailResponse, error) {
		res, err := s.triageReviewFindingsMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "mark_findings_fixed",
		Description: "Record which human-approved findings were fixed in a pushed review revision and close the audit once all approved findings are fixed.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpMarkFindingsFixedInput) (*mcp.CallToolResult, api.ReviewAuditDetailResponse, error) {
		res, err := s.markFindingsFixedMCP(ctx, &in)
		return nil, res, err
	})
}
