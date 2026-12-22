package server

import (
	"context"
	"errors"
	"fmt"
	"strings"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

const maxMCPDiffHunkRunes = 1200

type mcpListGitHubReposInput struct {
	Owner           string `json:"owner,omitempty" jsonschema:"Optional GitHub owner filter"`
	Project         string `json:"project,omitempty" jsonschema:"Optional project name or alias filter"`
	IncludeArchived bool   `json:"include_archived,omitzero" jsonschema:"Include archived repositories (default false)"`
	Query           string `json:"query,omitempty" jsonschema:"Optional substring filter over repository name, description, or project"`
}

type mcpListGitHubReposOutput struct {
	Repos []store.GitHubRepo `json:"repos"`
}

type mcpListGitHubItemsInput struct {
	Owner        string `json:"owner,omitempty" jsonschema:"Optional GitHub owner filter"`
	RepoFullName string `json:"repo_full_name,omitempty" jsonschema:"Optional repository slug (<owner>/<repo>)"`
	Project      string `json:"project,omitempty" jsonschema:"Optional project name or alias filter"`
	Kind         string `json:"kind,omitempty" jsonschema:"Optional item kind filter: issue, pr, or discussion"`
	State        string `json:"state,omitempty" jsonschema:"Optional state filter: open, draft, closed, merged, or all"`
	Query        string `json:"query,omitempty" jsonschema:"Optional full-text query matching item text and synced comments"`
	Limit        int    `json:"limit,omitzero" jsonschema:"Maximum items to return (default 50, max 200)"`
	Cursor       string `json:"cursor,omitempty" jsonschema:"Optional pagination cursor from next_cursor"`
}

type mcpListGitHubItemsOutput struct {
	Items      []store.GitHubItem `json:"items"`
	NextCursor string             `json:"next_cursor,omitempty"`
}

type mcpGetGitHubItemInput struct {
	ID     string `json:"id,omitempty" jsonschema:"GitHub item ID (<owner>/<repo>#<kind>:<number>)"`
	Repo   string `json:"repo,omitempty" jsonschema:"Repository slug (<owner>/<repo>), used with number when id is omitted"`
	Number int    `json:"number,omitzero" jsonschema:"Issue, pull request, or discussion number, used with repo when id is omitted"`
}

func (s *Server) registerGitHubMCPTools(srv *mcp.Server) {
	mcp.AddTool(srv, &mcp.Tool{
		Name:        "list_github_repos",
		Description: "List tracked GitHub repositories with live metadata and open issue/PR counts (read-only).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpListGitHubReposInput) (*mcp.CallToolResult, mcpListGitHubReposOutput, error) {
		if s.store == nil {
			return nil, mcpListGitHubReposOutput{}, httpx.ServiceUnavailableError{Msg: "store is not configured"}
		}
		repos, err := s.store.ListGitHubRepos(ctx, store.GitHubRepoFilter{
			Owner:           in.Owner,
			Project:         in.Project,
			IncludeArchived: in.IncludeArchived,
			Query:           in.Query,
		})
		if repos == nil {
			repos = []store.GitHubRepo{}
		}
		return nil, mcpListGitHubReposOutput{Repos: repos}, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "list_github_items",
		Description: "List synced GitHub issues, pull requests, and discussions with filters, comment full-text search, and cursor pagination (read-only).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpListGitHubItemsInput) (*mcp.CallToolResult, mcpListGitHubItemsOutput, error) {
		if s.store == nil {
			return nil, mcpListGitHubItemsOutput{}, httpx.ServiceUnavailableError{Msg: "store is not configured"}
		}
		items, nextCursor, err := s.store.ListGitHubItemsPage(ctx, store.GitHubItemFilter{
			Owner:        in.Owner,
			RepoFullName: in.RepoFullName,
			Project:      in.Project,
			Kind:         in.Kind,
			State:        in.State,
			Query:        in.Query,
			Limit:        in.Limit,
			Cursor:       in.Cursor,
		})
		if items == nil {
			items = []store.GitHubItem{}
		}
		return nil, mcpListGitHubItemsOutput{Items: items, NextCursor: nextCursor}, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_github_item",
		Description: "Fetch one GitHub issue, pull request, or discussion with its repository, comments, and check runs by id or by repo and number (read-only).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetGitHubItemInput) (*mcp.CallToolResult, store.GitHubItemDetail, error) {
		detail, err := s.getGitHubItemForMCP(ctx, in)
		return nil, detail, err
	})
}

func (s *Server) getGitHubItemForMCP(ctx context.Context, in mcpGetGitHubItemInput) (store.GitHubItemDetail, error) {
	if s.store == nil {
		return store.GitHubItemDetail{}, httpx.ServiceUnavailableError{Msg: "store is not configured"}
	}
	id := strings.TrimSpace(in.ID)
	var (
		detail store.GitHubItemDetail
		err    error
	)
	if id != "" {
		detail, err = s.store.GetGitHubItemDetail(ctx, id)
	} else {
		owner, name, ok := store.ParseGitHubRepo(in.Repo)
		if !ok || in.Number <= 0 {
			return store.GitHubItemDetail{}, httpx.BadRequestError{Msg: "provide id or both valid repo (<owner>/<repo>) and positive number"}
		}
		full := owner + "/" + name
		err = store.ErrNotFound
		for _, kind := range []string{"pr", "issue", "discussion"} {
			candidate := fmt.Sprintf("%s#%s:%d", full, kind, in.Number)
			detail, err = s.store.GetGitHubItemDetail(ctx, candidate)
			if err == nil || !errors.Is(err, store.ErrNotFound) {
				break
			}
		}
	}
	if err != nil {
		return store.GitHubItemDetail{}, err
	}
	for i := range detail.Comments {
		detail.Comments[i].DiffHunk = truncateRunes(detail.Comments[i].DiffHunk, maxMCPDiffHunkRunes)
	}
	return detail, nil
}

func truncateRunes(s string, maxRunes int) string {
	if maxRunes <= 0 || len(s) <= maxRunes {
		return s
	}
	r := []rune(s)
	if len(r) <= maxRunes {
		return s
	}
	return string(r[:maxRunes])
}
