package tutorialsvc

import (
	"cmp"
	"context"
	"strings"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/store"
)

type mcpGetTutorialInput struct {
	TutorialID string `json:"tutorial_id" jsonschema:"Tutorial ID (for example tut_0123456789abcdef)"`
}

type mcpGetTutorialCommentsInput struct {
	TutorialID string `json:"tutorial_id" jsonschema:"Tutorial ID"`
	StepIndex  *int   `json:"step_index,omitzero" jsonschema:"Optional step index filter"`
	Status     string `json:"status,omitempty" jsonschema:"Optional status filter: open (default), addressed, resolved, or all"`
}

type mcpGetTutorialCommentsOutput struct {
	Threads []store.TutorialCommentThread `json:"threads"`
}

type mcpReplyTutorialCommentInput struct {
	TutorialID string                      `json:"tutorial_id" jsonschema:"Tutorial ID"`
	CommentID  int64                       `json:"comment_id" jsonschema:"Root question thread ID to reply to"`
	Body       string                      `json:"body" jsonschema:"Answer Markdown text"`
	Status     string                      `json:"status,omitempty" jsonschema:"Updated status for the parent thread: addressed (default), open, or resolved"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code references from the tutorial or source PR"`
}

// RegisterMCPTools registers all Learn the PR tutorial tools on srv.
func (s *Service) RegisterMCPTools(srv *mcp.Server) {
	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_tutorial_notes",
		Description: "Attach overview, 20-30% scope budget, primary-source links, step summaries, declarative visuals, line-anchored sub-steps, verification checks, and inline notes to a tutorial and mark it ready.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in store.SaveTutorialNotesInput) (*mcp.CallToolResult, api.SaveTutorialNotesResponse, error) {
		res, err := s.saveTutorialNotes(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_tutorial",
		Description: "Fetch a tutorial's metadata, overview, scope budget, step summaries and file line counts, notes, comments, and clickable URL.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetTutorialInput) (*mcp.CallToolResult, api.MCPGetTutorialResponse, error) {
		detail, err := s.store.GetTutorial(ctx, in.TutorialID)
		if err != nil {
			return nil, api.MCPGetTutorialResponse{}, err
		}
		return nil, toMCPGetTutorialResponse(s.tutorialURL(ctx, nil, detail.Tutorial.ID), &detail), nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_tutorial_comments",
		Description: "Fetch tutorial Q&A comment threads (defaulting to status=open) with anchored code snippets and replies.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetTutorialCommentsInput) (*mcp.CallToolResult, mcpGetTutorialCommentsOutput, error) {
		status := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusOpen)
		threads, err := s.store.ListTutorialComments(ctx, &store.TutorialCommentFilter{
			TutorialID: in.TutorialID,
			StepIndex:  in.StepIndex,
			Status:     status,
		})
		if err != nil {
			return nil, mcpGetTutorialCommentsOutput{}, err
		}
		return nil, mcpGetTutorialCommentsOutput{Threads: threads}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "reply_tutorial_comment",
		Description: "Reply to a tutorial Q&A thread as the coding agent, optionally attaching code references from the tutorial or source PR, and update parent thread status (addressed by default).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpReplyTutorialCommentInput) (*mcp.CallToolResult, store.TutorialComment, error) {
		reply, err := s.replyTutorialComment(ctx, &in)
		return nil, reply, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "update_tutorial_status",
		Description: "Update a tutorial's generation stage message, status (generating, ready, failed), or conversation ID.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in api.UpdateTutorialStatusRequest) (*mcp.CallToolResult, store.Tutorial, error) {
		updated, err := s.updateTutorialStatus(ctx, &in)
		return nil, updated, err
	})
}
