package cli_test

import (
	"bytes"
	"compress/gzip"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func runGitTest(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.CommandContext(t.Context(), "git", append([]string{"-C", dir}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v failed: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

func writeTestRepoFile(t *testing.T, dir, rel string, content []byte) {
	t.Helper()
	full := filepath.Join(dir, filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", full, err)
	}
	if err := os.WriteFile(full, content, 0o644); err != nil {
		t.Fatalf("write %s: %v", full, err)
	}
}

func setupTempGitRepo(t *testing.T) string {
	t.Helper()
	repo := filepath.Join(t.TempDir(), "sample-repo")
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatalf("mkdir repo: %v", err)
	}
	runGitTest(t, repo, "init", "-b", "main")
	runGitTest(t, repo, "config", "user.name", "Test")
	runGitTest(t, repo, "config", "user.email", "test@example.com")
	runGitTest(t, repo, "config", "commit.gpgsign", "false")

	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Old() {}\n"))
	writeTestRepoFile(t, repo, "drop.go", []byte("package app\n\nfunc Drop() {}\n"))
	writeTestRepoFile(t, repo, "ref.go", []byte("package app\n\nconst Ref = 1\n"))
	writeTestRepoFile(t, repo, "move.go", []byte("package app\n\nfunc Move() int { return 1 }\n"))
	writeTestRepoFile(t, repo, "go.sum", []byte("example.com/mod v1.0.0 h1:abc\n"))
	runGitTest(t, repo, "add", ".")
	runGitTest(t, repo, "commit", "-m", "initial commit")
	return repo
}

func setupCLIConfig(t *testing.T, serverURL string) {
	t.Helper()
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	cfgRaw := []byte(`{"url":"` + serverURL + `","token":"secret-token","source_agent":"cli-test"}`)
	if err := os.WriteFile(cfgPath, cfgRaw, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	t.Setenv("HOME", home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
}

func TestReviewCLIPushCommittedAndContext(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "checkout", "-b", "feat/review")

	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc New() {}\n"))
	writeTestRepoFile(t, repo, "added.go", []byte("package app\n\nfunc Added() {}\n"))
	runGitTest(t, repo, "rm", "drop.go")
	runGitTest(t, repo, "mv", "move.go", "moved.go")
	writeTestRepoFile(t, repo, "bin.dat", []byte{0x00, 0x01, 0x02})
	writeTestRepoFile(t, repo, "big.txt", bytes.Repeat([]byte("x\n"), (256<<10)/2+10))
	writeTestRepoFile(t, repo, "go.sum", []byte("example.com/mod v1.1.0 h1:xyz\n"))
	runGitTest(t, repo, "add", ".")
	runGitTest(t, repo, "commit", "-m", "feat: add and modify files")

	var gotEncoding string
	var gotReq server.CreateReviewRequest
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer secret-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		if r.Method == http.MethodPost && r.URL.Path == "/api/v1/reviews" {
			gotEncoding = r.Header.Get("Content-Encoding")
			if !decodeGzipJSON(t, w, r, &gotReq) {
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(server.CreateReviewResponse{
				ReviewID: "rev_11223344",
				Project:  gotReq.Project,
				Revision: 1,
				Status:   store.ReviewStatusDraft,
				URL:      "https://kb.example.com/reviews/rev_11223344",
				Files: []store.ReviewFileManifest{
					{Path: "app.go", ChangeType: store.FileChangeModified, AddedLines: 1, DeletedLines: 1},
				},
			})
			return
		}
		w.WriteHeader(http.StatusNotFound)
	}))
	t.Cleanup(ts.Close)
	setupCLIConfig(t, ts.URL)
	t.Chdir(repo)

	var stdout, stderr bytes.Buffer
	err := cli.Run([]string{"review", "push", "--context", "ref.go"}, bytes.NewReader(nil), &stdout, &stderr)
	if err != nil {
		t.Fatalf("cli.Run review push: %v", err)
	}
	if gotEncoding != "gzip" {
		t.Fatalf("Content-Encoding = %q, want gzip", gotEncoding)
	}
	if gotReq.Project != "sample-repo" || gotReq.Branch != "feat/review" || gotReq.BaseRef != "main" {
		t.Fatalf("unexpected metadata: project=%q branch=%q base=%q", gotReq.Project, gotReq.Branch, gotReq.BaseRef)
	}

	byPath := map[string]store.ReviewFileInput{}
	for _, f := range gotReq.Files {
		byPath[f.Path] = f
	}
	if byPath["app.go"].ChangeType != store.FileChangeModified || byPath["app.go"].UnifiedDiff == "" {
		t.Fatalf("unexpected app.go: %+v", byPath["app.go"])
	}
	if byPath["added.go"].ChangeType != store.FileChangeAdded || byPath["added.go"].AfterContent == "" {
		t.Fatalf("unexpected added.go: %+v", byPath["added.go"])
	}
	if byPath["drop.go"].ChangeType != store.FileChangeDeleted || byPath["drop.go"].BeforeContent == "" {
		t.Fatalf("unexpected drop.go: %+v", byPath["drop.go"])
	}
	if byPath["moved.go"].ChangeType != store.FileChangeRenamed || byPath["moved.go"].OldPath != "move.go" {
		t.Fatalf("unexpected moved.go: %+v", byPath["moved.go"])
	}
	if byPath["bin.dat"].OmittedReason != "binary" {
		t.Fatalf("expected binary omission for bin.dat, got %+v", byPath["bin.dat"])
	}
	if byPath["big.txt"].OmittedReason != "too_large" {
		t.Fatalf("expected too_large omission for big.txt, got %+v", byPath["big.txt"])
	}
	if byPath["go.sum"].OmittedReason != "lockfile" {
		t.Fatalf("expected lockfile omission for go.sum, got %+v", byPath["go.sum"])
	}
	if byPath["ref.go"].ChangeType != store.FileChangeContext || !strings.Contains(byPath["ref.go"].AfterContent, "const Ref = 1") {
		t.Fatalf("unexpected ref.go context: %+v", byPath["ref.go"])
	}
	if !strings.Contains(stdout.String(), "Review URL: https://kb.example.com/reviews/rev_11223344") {
		t.Fatalf("unexpected stdout:\n%s", stdout.String())
	}

	// Explicit --range <a..b> and --title work cleanly.
	stdout.Reset()
	err = cli.Run([]string{"review", "push", "--range", "main..HEAD", "--title", "Custom Range Title"}, bytes.NewReader(nil), &stdout, &stderr)
	if err != nil {
		t.Fatalf("cli.Run review push --range: %v", err)
	}
	if gotReq.Title != "Custom Range Title" || gotReq.BaseRef != "main" {
		t.Fatalf("unexpected --range request: title=%q base=%q", gotReq.Title, gotReq.BaseRef)
	}
}

func TestReviewCLIPushModesErrorsAndManagement(t *testing.T) {
	repo := setupTempGitRepo(t)
	writeTestRepoFile(t, repo, "untracked.go", []byte("package app\n\nfunc Untracked() {}\n"))
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Dirty() {}\n"))

	var serverCalls atomic.Int32
	var gotRev2Req server.AddReviewRevisionRequest
	var deletedID string

	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		serverCalls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/reviews/rev_existing/revisions":
			if !decodeGzipJSON(t, w, r, &gotRev2Req) {
				return
			}
			_ = json.NewEncoder(w).Encode(server.CreateReviewResponse{
				ReviewID: "rev_existing",
				Project:  "sample-repo",
				Revision: 2,
				Status:   store.ReviewStatusOpen,
				URL:      "https://kb.example.com/reviews/rev_existing",
			})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/reviews":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"reviews": []server.ReviewSummaryResponse{
					{
						URL:              "https://kb.example.com/reviews/rev_existing",
						ID:               "rev_existing",
						Project:          "sample-repo",
						Title:            "feat: wip",
						Branch:           "main",
						Status:           store.ReviewStatusOpen,
						CurrentRevision:  2,
						UpdatedAt:        time.Now().UTC(),
						AddedLines:       5,
						DeletedLines:     1,
						OpenCommentCount: 1,
					},
				},
			})
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/reviews/rev_existing":
			deletedID = "rev_existing"
			_ = json.NewEncoder(w).Encode(map[string]string{"deleted": deletedID})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	t.Cleanup(ts.Close)
	setupCLIConfig(t, ts.URL)
	t.Chdir(repo)

	// 1. Without --working-tree, dirty repo with zero commits ahead tells user what to do without hitting server.
	var out, errBuf bytes.Buffer
	err := cli.Run([]string{"review", "push"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "pass --working-tree") {
		t.Fatalf("expected --working-tree hint, got %v", err)
	}
	if serverCalls.Load() != 0 {
		t.Fatalf("expected 0 server calls on dirty guard, got %d", serverCalls.Load())
	}

	// 2. Context path traversal rejected before hitting server.
	err = cli.Run([]string{"review", "push", "--working-tree", "--context", "../outside.txt"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "escapes repository root") {
		t.Fatalf("expected path traversal rejection, got %v", err)
	}

	// 3. Mutually exclusive --range and --working-tree rejected.
	err = cli.Run([]string{"review", "push", "--working-tree", "--range", "HEAD~1..HEAD"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "cannot be combined") {
		t.Fatalf("expected mutual-exclusion error, got %v", err)
	}

	// 4. Local secret scanner blocks upload before hitting server.
	writeTestRepoFile(t, repo, "leak.go", []byte("package app\nconst tok = \""+"ghp_"+"ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\"\n"))
	err = cli.Run([]string{"review", "push", "--working-tree"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "secret pattern detected") {
		t.Fatalf("expected local secret scan error, got %v", err)
	}
	if serverCalls.Load() != 0 {
		t.Fatalf("expected 0 server calls after secret scan rejection, got %d", serverCalls.Load())
	}
	_ = os.Remove(filepath.Join(repo, "leak.go"))

	// 5. Working-tree push onto existing review adds revision 2 including untracked file.
	out.Reset()
	err = cli.Run([]string{"review", "push", "--working-tree", "--review", "rev_existing", "--json"}, bytes.NewReader(nil), &out, &errBuf)
	if err != nil {
		t.Fatalf("review push --working-tree --review: %v", err)
	}
	hasUntracked := slices.ContainsFunc(gotRev2Req.Files, func(f store.ReviewFileInput) bool {
		return f.Path == "untracked.go" && f.ChangeType == store.FileChangeAdded && strings.Contains(f.UnifiedDiff, "+func Untracked() {}")
	})
	if !hasUntracked {
		t.Fatalf("expected untracked.go in working-tree upload, got %+v", gotRev2Req.Files)
	}

	// 6. List and delete subcommands.
	out.Reset()
	if err := cli.Run([]string{"review", "list", "--project", "sample-repo"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review list: %v", err)
	}
	if !strings.Contains(out.String(), "rev_existing") || !strings.Contains(out.String(), "https://kb.example.com/reviews/rev_existing") {
		t.Fatalf("expected rev_existing and URL in list output:\n%s", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"review", "delete", "rev_existing"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review delete: %v", err)
	}
	if deletedID != "rev_existing" || !strings.Contains(out.String(), "deleted review rev_existing") {
		t.Fatalf("unexpected delete result: id=%q out=%q", deletedID, out.String())
	}
}

func decodeGzipJSON(t *testing.T, w http.ResponseWriter, r *http.Request, dst any) bool {
	t.Helper()
	gz, err := gzip.NewReader(r.Body)
	if err != nil {
		t.Errorf("gzip reader: %v", err)
		http.Error(w, err.Error(), http.StatusBadRequest)
		return false
	}
	defer func() { _ = gz.Close() }()
	if err := json.NewDecoder(gz).Decode(dst); err != nil {
		t.Errorf("decode gzip JSON: %v", err)
		http.Error(w, err.Error(), http.StatusBadRequest)
		return false
	}
	return true
}

func TestReviewCLIIgnoresExternalDiffConfig(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "config", "diff.external", "false")
	runGitTest(t, repo, "config", "diff.mnemonicPrefix", "true")
	runGitTest(t, repo, "config", "diff.noprefix", "true")
	runGitTest(t, repo, "checkout", "-b", "feat/ext-diff")
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Updated() {}\n"))
	runGitTest(t, repo, "add", "app.go")
	runGitTest(t, repo, "commit", "-m", "feat: update app")

	var gotReq server.CreateReviewRequest
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !decodeGzipJSON(t, w, r, &gotReq) {
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(server.CreateReviewResponse{
			ReviewID: "rev_ext",
			Project:  gotReq.Project,
			Revision: 1,
			Status:   store.ReviewStatusDraft,
			URL:      "https://kb.example.com/reviews/rev_ext",
		})
	}))
	t.Cleanup(ts.Close)
	setupCLIConfig(t, ts.URL)
	t.Chdir(repo)

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"review", "push", "--json"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review push with diff.external configured failed: %v", err)
	}
	if len(gotReq.Files) != 1 || !strings.Contains(gotReq.Files[0].UnifiedDiff, "@@ ") || !strings.Contains(gotReq.Files[0].UnifiedDiff, "--- a/app.go") {
		t.Fatalf("expected standard unified diff hunk despite external diff config, got: %+v", gotReq.Files)
	}
}
