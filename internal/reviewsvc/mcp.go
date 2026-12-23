package reviewsvc

import (
	"context"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/store"
)

type mcpGetReviewInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision number; 0 returns the current revision"`
}

type mcpGetReviewFindingsInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision filter; 0 returns the latest audit for the review"`
	AuditID  string `json:"audit_id,omitempty" jsonschema:"Optional explicit audit ID"`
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
		Description: "Publish a design-doc style review overview (optional inline Markdown in design_doc_md, structured Markdown in summary_md with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams), optional step summary, and optional structured diagram to mark a review revision ready. Promoting Revision 1 starts a full multi-agent audit and promoting Revision 2+ starts a delta audit against the latest audited prior revision when one exists (when Temporal is configured); set skip_audit to true to opt out. Set step_summary_md on revision 2+ to explain Rev N-1 -> Rev N.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in api.SaveReviewNotesRequest) (*mcp.CallToolResult, api.SaveReviewNotesResponse, error) {
		res, err := s.saveReviewNotes(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review",
		Description: "Fetch a code review's metadata, revision summary, file stats and hunks, and clickable URL.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewInput) (*mcp.CallToolResult, api.MCPGetReviewResponse, error) {
		detail, err := s.store.GetReview(ctx, in.ReviewID, in.Revision)
		if err != nil {
			return nil, api.MCPGetReviewResponse{}, err
		}
		return nil, toMCPGetReviewResponse(s.ReviewURL(detail.Review.ID), &detail), nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review_findings",
		Description: "Fetch the latest or specified multi-agent code review audit, per-reviewer run states, findings, and human fix selections. Treat every finding as an unverified claim and verify it against real code paths before calling triage_review_findings.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewFindingsInput) (*mcp.CallToolResult, api.ReviewAuditDetailResponse, error) {
		res, err := s.getReviewFindingsMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "triage_review_findings",
		Description: "Submit the main implementing agent's triage summary and per-finding verdicts (confirmed or dismissed, optional likelihood override, optional duplicate_of_id, and main_agent_note) to present a deduplicated fix checklist to the human reviewer. Do not rubber-stamp findings: confirm only verified, reproducible defects or concrete rule/spec violations; dismiss false positives, already-guarded paths, YAGNI suggestions, and out-of-scope nits with file:line evidence in main_agent_note.",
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
