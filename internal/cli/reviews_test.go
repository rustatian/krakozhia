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
	setTestHomeDir(t, home)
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
	writeTestRepoFile(t, repo, "web/bun.lock", []byte("{\n  \"lockfileVersion\": 1\n}\n"))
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
	if gotReq.Project != "sample-repo" || gotReq.Branch != "feat/review" || gotReq.BaseRef != "main" || gotReq.SnapshotOrigin != store.SnapshotOriginCommit {
		t.Fatalf("unexpected metadata: project=%q branch=%q base=%q origin=%q", gotReq.Project, gotReq.Branch, gotReq.BaseRef, gotReq.SnapshotOrigin)
	}

	byPath := map[string]store.ReviewFileInput{}
	for _, f := range gotReq.Files {
		byPath[f.Path] = f
	}
	if byPath["app.go"].ChangeType != store.FileChangeModified || byPath["app.go"].UnifiedDiff == "" {
		t.Fatalf("unexpected app.go: %+v", byPath["app.go"])
	}
	wantAppBefore := runGitTest(t, repo, "rev-parse", "main:app.go")
	wantAppAfter := runGitTest(t, repo, "rev-parse", "HEAD:app.go")
	if byPath["app.go"].BeforeSHA != wantAppBefore || byPath["app.go"].AfterSHA != wantAppAfter || wantAppBefore == wantAppAfter {
		t.Fatalf("app.go SHAs = (%q, %q), want (%q, %q)", byPath["app.go"].BeforeSHA, byPath["app.go"].AfterSHA, wantAppBefore, wantAppAfter)
	}
	if byPath["added.go"].ChangeType != store.FileChangeAdded || byPath["added.go"].AfterContent == "" {
		t.Fatalf("unexpected added.go: %+v", byPath["added.go"])
	}
	wantAddedAfter := runGitTest(t, repo, "rev-parse", "HEAD:added.go")
	if byPath["added.go"].BeforeSHA != "" || byPath["added.go"].AfterSHA != wantAddedAfter {
		t.Fatalf("added.go SHAs = (%q, %q), want (\"\", %q)", byPath["added.go"].BeforeSHA, byPath["added.go"].AfterSHA, wantAddedAfter)
	}
	if byPath["drop.go"].ChangeType != store.FileChangeDeleted || byPath["drop.go"].BeforeContent == "" {
		t.Fatalf("unexpected drop.go: %+v", byPath["drop.go"])
	}
	wantDropBefore := runGitTest(t, repo, "rev-parse", "main:drop.go")
	if byPath["drop.go"].BeforeSHA != wantDropBefore || byPath["drop.go"].AfterSHA != "" {
		t.Fatalf("drop.go SHAs = (%q, %q), want (%q, \"\")", byPath["drop.go"].BeforeSHA, byPath["drop.go"].AfterSHA, wantDropBefore)
	}
	if byPath["moved.go"].ChangeType != store.FileChangeRenamed || byPath["moved.go"].OldPath != "move.go" {
		t.Fatalf("unexpected moved.go: %+v", byPath["moved.go"])
	}
	wantBinAfter := runGitTest(t, repo, "rev-parse", "HEAD:bin.dat")
	if byPath["bin.dat"].OmittedReason != "binary" || byPath["bin.dat"].AfterSHA != wantBinAfter {
		t.Fatalf("expected binary omission + after_sha for bin.dat, got %+v", byPath["bin.dat"])
	}
	wantBigAfter := runGitTest(t, repo, "rev-parse", "HEAD:big.txt")
	if byPath["big.txt"].OmittedReason != "too_large" || byPath["big.txt"].AfterSHA != wantBigAfter {
		t.Fatalf("expected too_large omission + after_sha for big.txt, got %+v", byPath["big.txt"])
	}
	wantGoSumBefore := runGitTest(t, repo, "rev-parse", "main:go.sum")
	wantGoSumAfter := runGitTest(t, repo, "rev-parse", "HEAD:go.sum")
	if byPath["go.sum"].OmittedReason != "lockfile" || byPath["go.sum"].BeforeSHA != wantGoSumBefore || byPath["go.sum"].AfterSHA != wantGoSumAfter {
		t.Fatalf("expected lockfile omission + SHAs for go.sum, got %+v", byPath["go.sum"])
	}
	wantBunLockAfter := runGitTest(t, repo, "rev-parse", "HEAD:web/bun.lock")
	if byPath["web/bun.lock"].OmittedReason != "lockfile" || byPath["web/bun.lock"].AfterSHA != wantBunLockAfter {
		t.Fatalf("expected lockfile omission + after_sha for web/bun.lock, got %+v", byPath["web/bun.lock"])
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
	writeTestRepoFile(t, repo, "Cargo.lock", []byte("version = 3\n"))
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
	if gotRev2Req.SnapshotOrigin != store.SnapshotOriginWorkingTree {
		t.Fatalf("working-tree SnapshotOrigin = %q, want %q", gotRev2Req.SnapshotOrigin, store.SnapshotOriginWorkingTree)
	}
	wantUntrackedSHA := runGitTest(t, repo, "hash-object", "--", "untracked.go")
	wantCargoSHA := runGitTest(t, repo, "hash-object", "--", "Cargo.lock")
	wantDirtyAppBefore := runGitTest(t, repo, "rev-parse", "main:app.go")
	wantDirtyAppAfter := runGitTest(t, repo, "hash-object", "--", "app.go")
	hasUntracked := slices.ContainsFunc(gotRev2Req.Files, func(f store.ReviewFileInput) bool {
		return f.Path == "untracked.go" && f.ChangeType == store.FileChangeAdded && f.AfterSHA == wantUntrackedSHA && strings.Contains(f.UnifiedDiff, "+func Untracked() {}")
	})
	if !hasUntracked {
		t.Fatalf("expected untracked.go with SHA %q in working-tree upload, got %+v", wantUntrackedSHA, gotRev2Req.Files)
	}
	hasCargoLock := slices.ContainsFunc(gotRev2Req.Files, func(f store.ReviewFileInput) bool {
		return f.Path == "Cargo.lock" && f.OmittedReason == "lockfile" && f.AfterSHA == wantCargoSHA
	})
	if !hasCargoLock {
		t.Fatalf("expected omitted Cargo.lock with after_sha %q in working-tree upload, got %+v", wantCargoSHA, gotRev2Req.Files)
	}
	hasDirtyApp := slices.ContainsFunc(gotRev2Req.Files, func(f store.ReviewFileInput) bool {
		return f.Path == "app.go" && f.BeforeSHA == wantDirtyAppBefore && f.AfterSHA == wantDirtyAppAfter
	})
	if !hasDirtyApp {
		t.Fatalf("expected dirty app.go SHAs (%q, %q) in working-tree upload, got %+v", wantDirtyAppBefore, wantDirtyAppAfter, gotRev2Req.Files)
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

func TestReviewCLIWatchEventReconnectAndTimeout(t *testing.T) {
	setupCLIConfig(t, "http://127.0.0.1:1")

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"review", "watch"}, bytes.NewReader(nil), &out, &errBuf); err == nil || !strings.Contains(err.Error(), "usage:") {
		t.Fatalf("expected usage error for missing id, got %v", err)
	}
	if err := cli.Run([]string{"review", "watch", "--after-comment", "-1", "rev_1"}, bytes.NewReader(nil), &out, &errBuf); err == nil {
		t.Fatal("expected error for negative --after-comment")
	}
	if err := cli.Run([]string{"review", "watch", "--timeout", "-1s", "rev_1"}, bytes.NewReader(nil), &out, &errBuf); err == nil {
		t.Fatal("expected error for negative --timeout")
	}

	// 1. Retry on 503 and early EOF, ignore presence/keepalive/agent events, then wake on human comment.
	var attempts atomic.Int32
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/reviews/rev_watch/events" || r.URL.Query().Get("after_comment") != "5" {
			http.NotFound(w, r)
			return
		}
		if r.Header.Get("Authorization") != "Bearer secret-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		n := attempts.Add(1)
		switch n {
		case 1:
			w.WriteHeader(http.StatusServiceUnavailable)
		case 2:
			w.Header().Set("Content-Type", "text/event-stream")
			rc := http.NewResponseController(w)
			_, _ = w.Write([]byte("event: presence\ndata: {\"event\":\"presence\",\"review_id\":\"rev_watch\",\"agent_status\":\"listening\"}\n\n"))
			_, _ = w.Write([]byte(": keepalive\n\n"))
			_, _ = w.Write([]byte("event: comment.replied\ndata: {\"event\":\"comment.replied\",\"review_id\":\"rev_watch\",\"comment\":{\"id\":8,\"review_id\":\"rev_watch\",\"revision\":1,\"side\":\"after\",\"start_line\":1,\"end_line\":1,\"author\":\"agent\",\"body\":\"ignored\"}}\n\n"))
			_ = rc.Flush()
		default:
			w.Header().Set("Content-Type", "text/event-stream")
			rc := http.NewResponseController(w)
			_, _ = w.Write([]byte("event: comment.created\ndata: {\"event\":\"comment.created\",\"review_id\":\"rev_watch\",\"revision\":1,\"comment\":{\"id\":9,\"review_id\":\"rev_watch\",\"revision\":1,\"side\":\"after\",\"start_line\":2,\"end_line\":2,\"author\":\"human\",\"body\":\"Why this guard?\"},\"next_after_comment\":9}\n\n"))
			_ = rc.Flush()
		}
	}))
	t.Cleanup(ts.Close)
	setupCLIConfig(t, ts.URL)

	out.Reset()
	if err := cli.Run([]string{"review", "watch", "--after-comment", "5", "--timeout", "15s", "rev_watch"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review watch failed: %v", err)
	}
	var gotEv server.ReviewEvent
	if err := json.Unmarshal(out.Bytes(), &gotEv); err != nil {
		t.Fatalf("unmarshal watch output (%s): %v", out.String(), err)
	}
	if gotEv.Event != "comment.created" || gotEv.AfterComment != 9 || gotEv.Comment == nil || gotEv.Comment.Body != "Why this guard?" {
		t.Fatalf("unexpected watch event: %+v", gotEv)
	}
	if attempts.Load() < 3 {
		t.Fatalf("expected reconnect attempts >= 3, got %d", attempts.Load())
	}

	// 2. Timeout emits structured timeout JSON with next_after_comment preserved.
	hangServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/event-stream")
		_, _ = w.Write([]byte(": connected\n\n"))
		_ = http.NewResponseController(w).Flush()
		<-r.Context().Done()
	}))
	t.Cleanup(hangServer.Close)
	setupCLIConfig(t, hangServer.URL)

	out.Reset()
	if err := cli.Run([]string{"review", "watch", "--after-comment", "7", "--timeout", "80ms", "rev_hang"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review watch timeout returned error: %v", err)
	}
	var timeoutEv server.ReviewEvent
	if err := json.Unmarshal(out.Bytes(), &timeoutEv); err != nil {
		t.Fatalf("unmarshal timeout output (%s): %v", out.String(), err)
	}
	if timeoutEv.Event != "timeout" || timeoutEv.ReviewID != "rev_hang" || timeoutEv.AfterComment != 7 {
		t.Fatalf("unexpected timeout event: %+v", timeoutEv)
	}

	// 3. Non-retryable 404 fails on first attempt without retrying.
	var notFoundCalls atomic.Int32
	nfServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		notFoundCalls.Add(1)
		w.WriteHeader(http.StatusNotFound)
		_, _ = w.Write([]byte(`{"error":"not found"}`))
	}))
	t.Cleanup(nfServer.Close)
	setupCLIConfig(t, nfServer.URL)

	out.Reset()
	err := cli.Run([]string{"review", "watch", "--timeout", "2s", "rev_missing"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "404") || notFoundCalls.Load() != 1 {
		t.Fatalf("expected immediate 404 fail (calls=%d), got %v", notFoundCalls.Load(), err)
	}

	// 4. Non-retryable 401 fails immediately; retryable 429 retries cleanly; >1 MiB payload and status/delete wakeups succeed.
	t.Run("non_retryable_401", func(t *testing.T) {
		var calls atomic.Int32
		authSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			calls.Add(1)
			w.WriteHeader(http.StatusUnauthorized)
			_, _ = w.Write([]byte(`{"error":"unauthorized"}`))
		}))
		t.Cleanup(authSrv.Close)
		setupCLIConfig(t, authSrv.URL)

		var cmdOut, cmdErr bytes.Buffer
		err := cli.Run([]string{"review", "watch", "--timeout", "2s", "rev_auth"}, bytes.NewReader(nil), &cmdOut, &cmdErr)
		if err == nil || !strings.Contains(err.Error(), "401") || calls.Load() != 1 {
			t.Fatalf("expected immediate 401 fail (calls=%d), got %v", calls.Load(), err)
		}
	})

	t.Run("retryable_429_and_status_preserves_after_comment", func(t *testing.T) {
		var calls atomic.Int32
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			if calls.Add(1) == 1 {
				w.WriteHeader(http.StatusTooManyRequests)
				_, _ = w.Write([]byte(`{"error":"rate limited"}`))
				return
			}
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_429\",\"status\":\"changes_requested\"}\n\n"))
			_ = http.NewResponseController(w).Flush()
		}))
		t.Cleanup(srv.Close)
		setupCLIConfig(t, srv.URL)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "5s", "rev_429"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch 429 retry failed: %v", err)
		}
		var ev server.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal status output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusChangesRequested || ev.AfterComment != 12 || calls.Load() < 2 {
			t.Fatalf("unexpected status event (calls=%d): %+v", calls.Load(), ev)
		}
	})

	t.Run("large_payload_over_1mib_and_deleted", func(t *testing.T) {
		bigBody := strings.Repeat("a", 1200<<10)
		bigPayload, _ := json.Marshal(server.ReviewEvent{
			Event:    "comment.created",
			ReviewID: "rev_big",
			Revision: 1,
			Comment: &store.ReviewComment{
				ID:       42,
				ReviewID: "rev_big",
				Revision: 1,
				Author:   store.CommentAuthorHuman,
				Body:     bigBody,
			},
			AfterComment: 42,
		})
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("event: comment.created\ndata: "))
			_, _ = w.Write(bigPayload)
			_, _ = w.Write([]byte("\n\n"))
			_ = http.NewResponseController(w).Flush()
		}))
		t.Cleanup(srv.Close)
		setupCLIConfig(t, srv.URL)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--timeout", "5s", "rev_big"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch >1 MiB payload failed: %v", err)
		}
		var ev server.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal large event: %v", err)
		}
		if ev.AfterComment != 42 || ev.Comment == nil || len(ev.Comment.Body) != len(bigBody) {
			t.Fatalf("unexpected large comment body len=%v", ev.Comment)
		}

		delSrv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("event: review.deleted\ndata: {\"event\":\"review.deleted\",\"review_id\":\"rev_del\"}\n\n"))
			_ = http.NewResponseController(w).Flush()
		}))
		t.Cleanup(delSrv.Close)
		setupCLIConfig(t, delSrv.URL)

		cmdOut.Reset()
		if err := cli.Run([]string{"review", "watch", "--after-comment", "9", "--timeout", "5s", "rev_del"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch review.deleted failed: %v", err)
		}
		var delEv server.ReviewEvent
		_ = json.Unmarshal(cmdOut.Bytes(), &delEv)
		if delEv.Event != "review.deleted" || delEv.AfterComment != 9 {
			t.Fatalf("unexpected review.deleted event: %+v", delEv)
		}
	})
}

func TestReviewCLIWatchIgnoreApprovedAndZeroTimeout(t *testing.T) {
	tests := []struct {
		name               string
		args               []string
		respStatusHeader   string
		wantIgnoreApproved string
		wantAfterComment   string
		ssePayload         string
		wantEvent          string
		wantStatus         string
		wantCommentBody    string
		wantOutAfter       int64
	}{
		{
			name:               "ignore_approved_skips_approved_and_wakes_on_comment",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "0", "--ignore-approved", "rev_app"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "12",
			ssePayload: "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_app\",\"status\":\"approved\",\"next_after_comment\":12}\n\n" +
				"event: comment.created\ndata: {\"event\":\"comment.created\",\"review_id\":\"rev_app\",\"revision\":1,\"comment\":{\"id\":15,\"review_id\":\"rev_app\",\"revision\":1,\"author\":\"human\",\"body\":\"after approve\"},\"next_after_comment\":15}\n\n",
			wantEvent:       "comment.created",
			wantCommentBody: "after approve",
			wantOutAfter:    15,
		},
		{
			name:               "ignore_approved_still_wakes_on_archived",
			args:               []string{"review", "watch", "--after-comment", "15", "--timeout", "0", "--ignore-approved", "rev_arch"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "15",
			ssePayload:         "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_arch\",\"status\":\"archived\",\"next_after_comment\":15}\n\n",
			wantEvent:          "review.status",
			wantStatus:         store.ReviewStatusArchived,
			wantOutAfter:       15,
		},
		{
			name:               "ignore_approved_still_wakes_on_deleted",
			args:               []string{"review", "watch", "--after-comment", "15", "--timeout", "0", "--ignore-approved", "rev_del"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "15",
			ssePayload:         "event: review.deleted\ndata: {\"event\":\"review.deleted\",\"review_id\":\"rev_del\",\"next_after_comment\":15}\n\n",
			wantEvent:          "review.deleted",
			wantOutAfter:       15,
		},
		{
			name:               "default_watch_with_zero_timeout_wakes_on_approved",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "0", "rev_open"},
			wantIgnoreApproved: "",
			wantAfterComment:   "12",
			ssePayload:         "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_open\",\"status\":\"approved\",\"next_after_comment\":12}\n\n",
			wantEvent:          "review.status",
			wantStatus:         store.ReviewStatusApproved,
			wantOutAfter:       12,
		},
		{
			name:               "ignore_approved_resets_after_revision_created_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_rev2"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "12",
			ssePayload: "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_rev2\",\"status\":\"approved\",\"next_after_comment\":12}\n\n" +
				"event: revision.created\ndata: {\"event\":\"revision.created\",\"review_id\":\"rev_rev2\",\"revision\":2,\"status\":\"open\"}\n\n" +
				"event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_rev2\",\"status\":\"approved\",\"next_after_comment\":12}\n\n",
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_resets_after_revision_ready_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_sync"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "12",
			ssePayload: "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_sync\",\"revision\":1,\"status\":\"approved\",\"next_after_comment\":12}\n\n" +
				"event: revision.ready\ndata: {\"event\":\"revision.ready\",\"review_id\":\"rev_sync\",\"revision\":2,\"status\":\"open\"}\n\n" +
				"event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_sync\",\"revision\":2,\"status\":\"approved\",\"next_after_comment\":12}\n\n",
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_resets_after_status_open_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_reopen"},
			wantIgnoreApproved: "1",
			wantAfterComment:   "12",
			ssePayload: "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_reopen\",\"status\":\"approved\",\"next_after_comment\":12}\n\n" +
				"event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_reopen\",\"status\":\"open\",\"next_after_comment\":12}\n\n" +
				"event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_reopen\",\"status\":\"approved\",\"next_after_comment\":12}\n\n",
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_cleared_by_non_approved_status_header",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_hdr"},
			respStatusHeader:   store.ReviewStatusOpen,
			wantIgnoreApproved: "1",
			wantAfterComment:   "12",
			ssePayload:         "event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_hdr\",\"status\":\"approved\",\"next_after_comment\":12}\n\n",
			wantEvent:          "review.status",
			wantStatus:         store.ReviewStatusApproved,
			wantOutAfter:       12,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			var gotIgnoreApproved, gotAfterComment atomic.Value
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				gotIgnoreApproved.Store(r.URL.Query().Get("ignore_approved"))
				gotAfterComment.Store(r.URL.Query().Get("after_comment"))
				if tc.respStatusHeader != "" {
					w.Header().Set("X-Review-Status", tc.respStatusHeader)
				}
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(tc.ssePayload))
				_ = http.NewResponseController(w).Flush()
			}))
			t.Cleanup(srv.Close)
			setupCLIConfig(t, srv.URL)

			var cmdOut, cmdErr bytes.Buffer
			if err := cli.Run(tc.args, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
				t.Fatalf("watch failed: %v (stderr=%s)", err, cmdErr.String())
			}
			if got := gotIgnoreApproved.Load(); got != tc.wantIgnoreApproved {
				t.Fatalf("ignore_approved query = %v, want %q", got, tc.wantIgnoreApproved)
			}
			if got := gotAfterComment.Load(); got != tc.wantAfterComment {
				t.Fatalf("after_comment query = %v, want %q", got, tc.wantAfterComment)
			}
			var ev server.ReviewEvent
			if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
				t.Fatalf("unmarshal output: %v", err)
			}
			if ev.Event != tc.wantEvent || ev.Status != tc.wantStatus || ev.AfterComment != tc.wantOutAfter {
				t.Fatalf("unexpected event: %+v", ev)
			}
			if tc.wantCommentBody != "" && (ev.Comment == nil || ev.Comment.Body != tc.wantCommentBody) {
				t.Fatalf("unexpected comment: %+v", ev.Comment)
			}
		})
	}

	t.Run("ignore_approved_reconnect_drops_flag_after_revision_created", func(t *testing.T) {
		var calls atomic.Int32
		var firstIgnore, secondIgnore atomic.Value
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			n := calls.Add(1)
			if n == 1 {
				firstIgnore.Store(r.URL.Query().Get("ignore_approved"))
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte("event: revision.created\ndata: {\"event\":\"revision.created\",\"review_id\":\"rev_reconn\",\"revision\":2,\"status\":\"open\"}\n\n"))
				_ = http.NewResponseController(w).Flush()
				return
			}
			secondIgnore.Store(r.URL.Query().Get("ignore_approved"))
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_reconn\",\"status\":\"approved\",\"next_after_comment\":12}\n\n"))
			_ = http.NewResponseController(w).Flush()
		}))
		t.Cleanup(srv.Close)
		setupCLIConfig(t, srv.URL)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "3s", "--ignore-approved", "rev_reconn"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch reconnect failed: %v (stderr=%s)", err, cmdErr.String())
		}
		if got := firstIgnore.Load(); got != "1" {
			t.Fatalf("first ignore_approved = %v, want \"1\"", got)
		}
		if got := secondIgnore.Load(); got != "" {
			t.Fatalf("second ignore_approved after revision.created = %v, want empty", got)
		}
		var ev server.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusApproved || ev.AfterComment != 12 {
			t.Fatalf("unexpected reconnect event: %+v", ev)
		}
	})

	t.Run("ignore_approved_reconnect_scopes_to_original_revision", func(t *testing.T) {
		var calls atomic.Int32
		var secondIgnoreRev atomic.Value
		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			n := calls.Add(1)
			if n == 1 {
				w.Header().Set("X-Review-Status", store.ReviewStatusApproved)
				w.Header().Set("X-Review-Revision", "1")
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(": connected\n\n"))
				_ = http.NewResponseController(w).Flush()
				return
			}
			secondIgnoreRev.Store(r.URL.Query().Get("ignore_approved_revision"))
			w.Header().Set("X-Review-Status", store.ReviewStatusApproved)
			w.Header().Set("X-Review-Revision", "2")
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = w.Write([]byte("event: review.status\ndata: {\"event\":\"review.status\",\"review_id\":\"rev_scope\",\"revision\":2,\"status\":\"approved\",\"next_after_comment\":12}\n\n"))
			_ = http.NewResponseController(w).Flush()
		}))
		t.Cleanup(srv.Close)
		setupCLIConfig(t, srv.URL)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "3s", "--ignore-approved", "rev_scope"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch scoped reconnect failed: %v (stderr=%s)", err, cmdErr.String())
		}
		if got := secondIgnoreRev.Load(); got != "1" {
			t.Fatalf("second ignore_approved_revision = %v, want \"1\"", got)
		}
		var ev server.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusApproved || ev.Revision != 2 {
			t.Fatalf("unexpected scoped reconnect event: %+v", ev)
		}
	})
}

func TestReviewPushWorkingTreeVsCleanCheckoutOrigin(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "checkout", "-b", "feat/origin-check")
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Published() {}\n"))
	runGitTest(t, repo, "add", "app.go")
	runGitTest(t, repo, "commit", "-m", "feat: published")

	var lastReq server.CreateReviewRequest
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		lastReq = server.CreateReviewRequest{}
		if !decodeGzipJSON(t, w, r, &lastReq) {
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(server.CreateReviewResponse{
			ReviewID: "rev_origin",
			Project:  lastReq.Project,
			Revision: 1,
			Status:   store.ReviewStatusDraft,
			URL:      "https://kb.example.com/reviews/rev_origin",
		})
	}))
	t.Cleanup(ts.Close)
	setupCLIConfig(t, ts.URL)
	t.Chdir(repo)

	push := func(args ...string) server.CreateReviewRequest {
		t.Helper()
		var out, errBuf bytes.Buffer
		if err := cli.Run(append([]string{"review", "push", "--json"}, args...), bytes.NewReader(nil), &out, &errBuf); err != nil {
			t.Fatalf("review push %v: %v (stderr=%s)", args, err, errBuf.String())
		}
		return lastReq
	}

	// 1. Clean checkout without --working-tree records snapshot_origin="commit".
	cleanReq := push()
	if cleanReq.SnapshotOrigin != store.SnapshotOriginCommit {
		t.Fatalf("clean checkout SnapshotOrigin = %q, want %q", cleanReq.SnapshotOrigin, store.SnapshotOriginCommit)
	}

	// 2. Tracked edit with --working-tree records snapshot_origin="working_tree" with the same HEAD SHA.
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Dirty() {}\n"))
	dirtyReq := push("--working-tree")
	if dirtyReq.SnapshotOrigin != store.SnapshotOriginWorkingTree {
		t.Fatalf("tracked edit SnapshotOrigin = %q, want %q", dirtyReq.SnapshotOrigin, store.SnapshotOriginWorkingTree)
	}
	if dirtyReq.HeadSHA != cleanReq.HeadSHA {
		t.Fatalf("expected same HeadSHA %q, got %q", cleanReq.HeadSHA, dirtyReq.HeadSHA)
	}

	// 3. Untracked file on top of clean tracked files with --working-tree also records snapshot_origin="working_tree".
	runGitTest(t, repo, "checkout", "--", "app.go")
	writeTestRepoFile(t, repo, "untracked.go", []byte("package app\n\nfunc Untracked() {}\n"))
	untrackedReq := push("--working-tree")
	if untrackedReq.SnapshotOrigin != store.SnapshotOriginWorkingTree {
		t.Fatalf("untracked file SnapshotOrigin = %q, want %q", untrackedReq.SnapshotOrigin, store.SnapshotOriginWorkingTree)
	}
}
