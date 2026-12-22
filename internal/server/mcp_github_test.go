package server_test

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
	"unicode/utf8"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestMCPGitHubReadOnlyTools(t *testing.T) {
	st := openServerTestStore(t)
	ctx := t.Context()
	now := time.Now().UTC().Truncate(time.Second)

	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:        "rustatian/krakozhia",
		Project:         "krakozhia",
		Description:     "Main KB repo",
		DefaultBranch:   "main",
		PrimaryLanguage: "Go",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive main: %v", err)
	}
	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName:    "rustatian/archived-repo",
		Project:     "archived-repo",
		Description: "Old repo",
		IsArchived:  true,
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive archived: %v", err)
	}
	if _, err := st.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Project:         "krakozhia",
		Kind:            "pr",
		Number:          77,
		State:           "open",
		Title:           "MCP GitHub tools",
		Body:            "Read-only tools for agents.",
		HeadSHA:         "sha77",
		GitHubCreatedAt: now.Add(-1 * time.Hour),
		GitHubUpdatedAt: now.Add(-5 * time.Minute),
	}, false); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook pr 77: %v", err)
	}
	if _, err := st.UpsertGitHubItemFromWebhook(ctx, store.GitHubItem{
		RepoFullName:    "rustatian/krakozhia",
		Project:         "krakozhia",
		Kind:            "issue",
		Number:          12,
		State:           "open",
		Title:           "Follow-up issue",
		Body:            "Track docs.",
		GitHubCreatedAt: now.Add(-2 * time.Hour),
		GitHubUpdatedAt: now.Add(-30 * time.Minute),
	}, false); err != nil {
		t.Fatalf("UpsertGitHubItemFromWebhook issue 12: %v", err)
	}

	longDiffHunk := strings.Repeat("é", 1500)
	if _, _, _, err := st.UpsertGitHubComment(ctx, store.GitHubComment{
		ItemID:          "rustatian/krakozhia#pr:77",
		RepoFullName:    "rustatian/krakozhia",
		CommentKind:     "review_inline",
		GitHubID:        9001,
		AuthorLogin:     "reviewer",
		Body:            "Look closely at quasartoken handling.",
		Path:            "internal/server/mcp_github.go",
		DiffHunk:        longDiffHunk,
		CommitSHA:       "sha77",
		GitHubCreatedAt: now.Add(-2 * time.Minute),
		GitHubUpdatedAt: now.Add(-2 * time.Minute),
	}); err != nil {
		t.Fatalf("UpsertGitHubComment: %v", err)
	}
	if _, err := st.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
		ID:           "rustatian/krakozhia#check:770",
		RepoFullName: "rustatian/krakozhia",
		HeadSHA:      "sha77",
		SourceKind:   "check_run",
		Name:         "ci/test",
		Status:       "completed",
		Conclusion:   "success",
		UpdatedAt:    now,
	}); err != nil {
		t.Fatalf("UpsertGitHubCheckRun: %v", err)
	}

	const token = "mcp-github-token"
	srv := server.New(server.Config{
		Store:   st,
		Token:   token,
		Version: "test-v1",
	})
	t.Cleanup(srv.Close)

	ts := httptest.NewServer(srv.Handler())
	t.Cleanup(ts.Close)

	mcpClient := mcp.NewClient(&mcp.Implementation{Name: "test-client", Version: "0.1.0"}, nil)
	session, err := mcpClient.Connect(ctx, &mcp.StreamableClientTransport{
		Endpoint:             ts.URL + "/mcp",
		HTTPClient:           &http.Client{Transport: bearerTransport{token: token}},
		DisableStandaloneSSE: true,
	}, nil)
	if err != nil {
		t.Fatalf("MCP Connect: %v", err)
	}
	defer func() { _ = session.Close() }()

	// list_github_repos excludes archived by default.
	reposRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "list_github_repos",
		Arguments: map[string]any{"owner": "RUSTATIAN"},
	})
	if err != nil || reposRes.IsError {
		t.Fatalf("list_github_repos = (%+v, %v)", reposRes, err)
	}
	var reposOut struct {
		Repos []store.GitHubRepo `json:"repos"`
	}
	rawRepos, _ := json.Marshal(reposRes.StructuredContent)
	if err := json.Unmarshal(rawRepos, &reposOut); err != nil {
		t.Fatalf("unmarshal repos: %v (raw=%s)", err, rawRepos)
	}
	if len(reposOut.Repos) != 1 || reposOut.Repos[0].FullName != "rustatian/krakozhia" {
		t.Fatalf("list_github_repos = %+v", reposOut.Repos)
	}

	// list_github_items finds PR via comment FTS query and supports pagination cursor.
	ftsRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "list_github_items",
		Arguments: map[string]any{"query": "quasartoken"},
	})
	if err != nil || ftsRes.IsError {
		t.Fatalf("list_github_items(fts) = (%+v, %v)", ftsRes, err)
	}
	var itemsOut struct {
		Items      []store.GitHubItem `json:"items"`
		NextCursor string             `json:"next_cursor"`
	}
	rawFTS, _ := json.Marshal(ftsRes.StructuredContent)
	if err := json.Unmarshal(rawFTS, &itemsOut); err != nil {
		t.Fatalf("unmarshal fts items: %v (raw=%s)", err, rawFTS)
	}
	if len(itemsOut.Items) != 1 || itemsOut.Items[0].ID != "rustatian/krakozhia#pr:77" {
		t.Fatalf("list_github_items(fts) = %+v", itemsOut.Items)
	}

	page1Res, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "list_github_items",
		Arguments: map[string]any{"owner": "rustatian", "limit": 1},
	})
	if err != nil || page1Res.IsError {
		t.Fatalf("list_github_items(page1) = (%+v, %v)", page1Res, err)
	}
	rawPage1, _ := json.Marshal(page1Res.StructuredContent)
	itemsOut = struct {
		Items      []store.GitHubItem `json:"items"`
		NextCursor string             `json:"next_cursor"`
	}{}
	if err := json.Unmarshal(rawPage1, &itemsOut); err != nil || len(itemsOut.Items) != 1 || itemsOut.NextCursor == "" {
		t.Fatalf("page1 = (%s, %v)", rawPage1, err)
	}

	// get_github_item by id truncates multi-byte diff_hunk to 1200 runes.
	byIDRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_github_item",
		Arguments: map[string]any{"id": "rustatian/krakozhia#pr:77"},
	})
	if err != nil || byIDRes.IsError {
		t.Fatalf("get_github_item(id) = (%+v, %v)", byIDRes, err)
	}
	var detailByID store.GitHubItemDetail
	rawByID, _ := json.Marshal(byIDRes.StructuredContent)
	if err := json.Unmarshal(rawByID, &detailByID); err != nil {
		t.Fatalf("unmarshal detail by id: %v (raw=%s)", err, rawByID)
	}
	if detailByID.Item.ID != "rustatian/krakozhia#pr:77" ||
		detailByID.Repo.FullName != "rustatian/krakozhia" ||
		len(detailByID.CheckRuns) != 1 ||
		len(detailByID.Comments) != 1 ||
		utf8.RuneCountInString(detailByID.Comments[0].DiffHunk) != 1200 ||
		!utf8.ValidString(detailByID.Comments[0].DiffHunk) {
		t.Fatalf("unexpected get_github_item(id): item=%s repo=%s checks=%d comments=%d diff_runes=%d",
			detailByID.Item.ID, detailByID.Repo.FullName, len(detailByID.CheckRuns),
			len(detailByID.Comments), utf8.RuneCountInString(detailByID.Comments[0].DiffHunk))
	}

	// get_github_item by (repo, number) resolves PR and issue cleanly.
	byRepoNumRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_github_item",
		Arguments: map[string]any{"repo": "rustatian/krakozhia", "number": 77},
	})
	if err != nil || byRepoNumRes.IsError {
		t.Fatalf("get_github_item(repo, number) = (%+v, %v)", byRepoNumRes, err)
	}
	var detailByRepoNum store.GitHubItemDetail
	rawByRepoNum, _ := json.Marshal(byRepoNumRes.StructuredContent)
	if err := json.Unmarshal(rawByRepoNum, &detailByRepoNum); err != nil {
		t.Fatalf("unmarshal detail by repo+number: %v", err)
	}
	if detailByRepoNum.Item.ID != "rustatian/krakozhia#pr:77" || utf8.RuneCountInString(detailByRepoNum.Comments[0].DiffHunk) != 1200 {
		t.Fatalf("unexpected get_github_item(repo, number): %+v", detailByRepoNum.Item)
	}

	issueRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_github_item",
		Arguments: map[string]any{"repo": "rustatian/krakozhia", "number": 12},
	})
	if err != nil || issueRes.IsError {
		t.Fatalf("get_github_item(issue) = (%+v, %v)", issueRes, err)
	}
	var issueDetail store.GitHubItemDetail
	rawIssue, _ := json.Marshal(issueRes.StructuredContent)
	if err := json.Unmarshal(rawIssue, &issueDetail); err != nil || issueDetail.Item.ID != "rustatian/krakozhia#issue:12" {
		t.Fatalf("get_github_item(issue) = (%s, %v)", rawIssue, err)
	}

	// Missing id and repo/number returns tool error.
	badRes, err := session.CallTool(ctx, &mcp.CallToolParams{
		Name:      "get_github_item",
		Arguments: map[string]any{},
	})
	if err == nil && !badRes.IsError {
		t.Fatalf("expected error for empty get_github_item, got %+v", badRes)
	}
}
