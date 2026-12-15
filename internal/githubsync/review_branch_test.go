package githubsync_test

import (
	"encoding/base64"
	json "encoding/json/v2"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBranchClientFetchSnapshot(t *testing.T) {
	t.Parallel()

	const (
		baseSHA     = "1111111111111111111111111111111111111111"
		prevHeadSHA = "2222222222222222222222222222222222222222"
		newHeadSHA  = "3333333333333333333333333333333333333333"
	)

	var keepContentCalls atomic.Int32
	var gotAuthHeader atomic.Value
	var gotCommitEscapedPath atomic.Value

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotAuthHeader.Store(r.Header.Get("Authorization"))
		w.Header().Set("Content-Type", "application/json")

		escaped := r.URL.EscapedPath()
		switch {
		case escaped == "/repos/rustatian/krakozhia/commits/feat%2Fsync-branch":
			gotCommitEscapedPath.Store(escaped)
			_ = json.MarshalWrite(w, map[string]any{
				"sha": newHeadSHA,
				"commit": map[string]any{
					"message": "fix: latest push",
				},
			})

		case escaped == "/repos/rustatian/krakozhia/compare/main..."+newHeadSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"total_commits":     2,
				"commits": []map[string]any{
					{"sha": prevHeadSHA, "commit": map[string]any{"message": "feat: initial\n\nbody"}},
					{"sha": newHeadSHA, "commit": map[string]any{"message": "fix: latest push"}},
				},
				"files": []map[string]any{
					{
						"filename":  "keep.go",
						"status":    "modified",
						"sha":       "aaaa000000000000000000000000000000000002",
						"additions": 1,
						"deletions": 1,
						"patch":     "@@ -1,2 +1,2 @@\n package p\n-var a = 1\n+var a = 2",
					},
					{
						"filename":  "dir/my file.go",
						"status":    "added",
						"sha":       "bbbb000000000000000000000000000000000001",
						"additions": 2,
						"deletions": 0,
						"patch":     "@@ -0,0 +1,2 @@\n+package dir\n+var x = 1",
					},
					{
						"filename":          "renamed.go",
						"previous_filename": "old name.go",
						"status":            "renamed",
						"sha":               "cccc000000000000000000000000000000000002",
						"additions":         1,
						"deletions":         1,
						"patch":             "@@ -1 +1 @@\n-var old = 1\n+var renamed = 2",
					},
					{
						"filename":  "gone.go",
						"status":    "removed",
						"sha":       "dddd000000000000000000000000000000000001",
						"additions": 0,
						"deletions": 1,
						"patch":     "@@ -1 +0,0 @@\n-var gone = true",
					},
					{
						"filename":  "web/bun.lock",
						"status":    "modified",
						"sha":       "eeee000000000000000000000000000000000002",
						"additions": 100,
						"deletions": 50,
					},
					{
						"filename":  "go.sum",
						"status":    "modified",
						"sha":       "5555000000000000000000000000000000000002",
						"additions": 10,
						"deletions": 2,
					},
					{
						"filename":  "huge.txt",
						"status":    "added",
						"sha":       "ffff000000000000000000000000000000000001",
						"additions": 5000,
					},
					{
						"filename": "img.png",
						"status":   "added",
						"sha":      "1234000000000000000000000000000000000001",
					},
				},
			})

		case escaped == "/repos/rustatian/krakozhia/contents/keep.go":
			keepContentCalls.Add(1)
			http.Error(w, "should have reused keep.go from prevFiles", http.StatusInternalServerError)

		case escaped == "/repos/rustatian/krakozhia/contents/dir/my%20file.go" && r.URL.Query().Get("ref") == newHeadSHA:
			encoded := base64.StdEncoding.EncodeToString([]byte("package dir\nvar x = 1\n"))
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "bbbb000000000000000000000000000000000001",
				"size":     22,
				"encoding": "base64",
				"content":  encoded[:8] + "\n" + encoded[8:],
			})

		case escaped == "/repos/rustatian/krakozhia/contents/old%20name.go" && r.URL.Query().Get("ref") == baseSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "cccc000000000000000000000000000000000001",
				"size":     12,
				"encoding": "base64",
				"content":  base64.StdEncoding.EncodeToString([]byte("var old = 1\n")),
			})

		case escaped == "/repos/rustatian/krakozhia/contents/renamed.go" && r.URL.Query().Get("ref") == newHeadSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "cccc000000000000000000000000000000000002",
				"size":     16,
				"encoding": "base64",
				"content":  base64.StdEncoding.EncodeToString([]byte("var renamed = 2\n")),
			})

		case escaped == "/repos/rustatian/krakozhia/contents/gone.go" && r.URL.Query().Get("ref") == baseSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "dddd000000000000000000000000000000000001",
				"size":     16,
				"encoding": "base64",
				"content":  base64.StdEncoding.EncodeToString([]byte("var gone = true\n")),
			})

		case escaped == "/repos/rustatian/krakozhia/contents/huge.txt" && r.URL.Query().Get("ref") == newHeadSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"type": "file",
				"sha":  "ffff000000000000000000000000000000000001",
				"size": store.MaxReviewFileBytes + 1,
			})

		case escaped == "/repos/rustatian/krakozhia/contents/img.png" && r.URL.Query().Get("ref") == newHeadSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "1234000000000000000000000000000000000001",
				"size":     4,
				"encoding": "base64",
				"content":  base64.StdEncoding.EncodeToString([]byte{0x89, 0x50, 0x00, 0x47}),
			})

		default:
			t.Errorf("unexpected GitHub request: %s %s?%s", r.Method, escaped, r.URL.RawQuery)
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)

	client := githubsync.NewBranchClient(githubsync.BranchClientConfig{
		DefaultToken: "default-tok",
		OwnerTokens:  map[string]string{"rustatian": "owner-tok"},
		APIBaseURL:   srv.URL,
		HTTPClient:   srv.Client(),
	})

	snap, err := client.FetchBranchSnapshot(t.Context(), &githubsync.BranchSnapshotRequest{
		RepoFullName: "rustatian/krakozhia",
		Branch:       "origin/feat/sync-branch",
		BaseRef:      "origin/main",
		BaseSHA:      baseSHA,
		PrevHeadSHA:  prevHeadSHA,
		PrevFiles: []store.ReviewFile{
			{
				Path:          "keep.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    1,
				DeletedLines:  1,
				BeforeContent: "package p\nvar a = 1\n",
				AfterContent:  "package p\nvar a = 2\n",
				BeforeSHA:     "aaaa000000000000000000000000000000000001",
				AfterSHA:      "aaaa000000000000000000000000000000000002",
				UnifiedDiff:   "--- a/keep.go\n+++ b/keep.go\n@@ -1,2 +1,2 @@\n package p\n-var a = 1\n+var a = 2\n",
			},
			{
				Path:          "go.sum",
				ChangeType:    store.FileChangeModified,
				BeforeSHA:     "5555000000000000000000000000000000000001",
				AfterSHA:      "5555000000000000000000000000000000000002",
				OmittedReason: "lockfile",
			},
			{
				Path:         "ref.go",
				ChangeType:   store.FileChangeContext,
				Language:     "go",
				AfterContent: "package p\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("FetchBranchSnapshot: %v", err)
	}

	if gotAuthHeader.Load() != "Bearer owner-tok" {
		t.Fatalf("Authorization header = %v, want Bearer owner-tok", gotAuthHeader.Load())
	}
	if gotCommitEscapedPath.Load() != "/repos/rustatian/krakozhia/commits/feat%2Fsync-branch" {
		t.Fatalf("commit path = %v", gotCommitEscapedPath.Load())
	}
	if keepContentCalls.Load() != 0 {
		t.Fatalf("expected keep.go to be reused without content API calls, got %d calls", keepContentCalls.Load())
	}
	if snap.UpToDate || snap.HeadSHA != newHeadSHA || snap.BaseSHA != baseSHA || snap.CommitCount != 1 {
		t.Fatalf("unexpected snapshot header: %+v", snap)
	}
	if !strings.Contains(snap.StepSummaryMD, "fix: latest push") || !strings.Contains(snap.StepSummaryMD, "3333333") {
		t.Fatalf("unexpected step summary: %q", snap.StepSummaryMD)
	}

	byPath := make(map[string]store.ReviewFileInput, len(snap.Files))
	for _, f := range snap.Files {
		byPath[f.Path] = f
	}
	if len(byPath) != 9 {
		t.Fatalf("expected 9 files (8 changed + 1 context), got %d", len(byPath))
	}
	if f := byPath["dir/my file.go"]; f.ChangeType != store.FileChangeAdded || f.AfterContent != "package dir\nvar x = 1\n" || f.Language != "go" {
		t.Fatalf("unexpected added file: %+v", f)
	}
	if f := byPath["renamed.go"]; f.ChangeType != store.FileChangeRenamed || f.OldPath != "old name.go" || f.BeforeContent != "var old = 1\n" || f.AfterContent != "var renamed = 2\n" {
		t.Fatalf("unexpected renamed file: %+v", f)
	}
	if f := byPath["gone.go"]; f.ChangeType != store.FileChangeDeleted || f.BeforeContent != "var gone = true\n" || f.AfterContent != "" {
		t.Fatalf("unexpected deleted file: %+v", f)
	}
	if f := byPath["web/bun.lock"]; f.OmittedReason != "lockfile" || f.AfterContent != "" {
		t.Fatalf("unexpected lockfile: %+v", f)
	}
	if f := byPath["go.sum"]; f.OmittedReason != "lockfile" || f.BeforeSHA != "5555000000000000000000000000000000000001" || f.AfterSHA != "5555000000000000000000000000000000000002" {
		t.Fatalf("expected unchanged lockfile to preserve before_sha and after_sha, got %+v", f)
	}
	if f := byPath["huge.txt"]; f.OmittedReason != "too_large" {
		t.Fatalf("unexpected large file: %+v", f)
	}
	if f := byPath["img.png"]; f.OmittedReason != "binary" {
		t.Fatalf("unexpected binary file: %+v", f)
	}
	if f := byPath["ref.go"]; f.ChangeType != store.FileChangeContext || f.AfterContent != "package p\n" {
		t.Fatalf("expected context file preserved, got %+v", f)
	}
}

func TestBranchClientUpToDateAndErrors(t *testing.T) {
	t.Parallel()

	const (
		baseSHA = "1111111111111111111111111111111111111111"
		headSHA = "2222222222222222222222222222222222222222"
	)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.EscapedPath() {
		case "/repos/rustatian/krakozhia/commits/same-branch":
			_ = json.MarshalWrite(w, map[string]any{"sha": headSHA})
		case "/repos/rustatian/krakozhia/compare/main..." + headSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"files":             []map[string]any{{"filename": "a.go", "status": "modified", "sha": "abc"}},
			})
		case "/repos/rustatian/krakozhia/compare/local-main..." + headSHA:
			w.WriteHeader(http.StatusNotFound)
			_ = json.MarshalWrite(w, map[string]any{"message": "Not Found"})
		case "/repos/rustatian/krakozhia/compare/" + baseSHA + "..." + headSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"total_commits":     1,
				"commits":           []map[string]any{{"sha": headSHA, "commit": map[string]any{"message": "chore: update submodule"}}},
				"files": []map[string]any{
					{"filename": "third_party/sub", "status": "modified", "sha": "subsha1111111111111111111111111111111111"},
				},
			})
		case "/repos/rustatian/krakozhia/contents/third_party/sub":
			_ = json.MarshalWrite(w, map[string]any{
				"type": "submodule",
				"sha":  "subsha1111111111111111111111111111111111",
			})
		case "/repos/rustatian/krakozhia/commits/empty-branch":
			_ = json.MarshalWrite(w, map[string]any{"sha": "4444444444444444444444444444444444444444"})
		case "/repos/rustatian/krakozhia/compare/main...4444444444444444444444444444444444444444":
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"files":             []map[string]any{},
			})
		case "/repos/rustatian/krakozhia/commits/traversal-branch":
			_ = json.MarshalWrite(w, map[string]any{"sha": "5555555555555555555555555555555555555555"})
		case "/repos/rustatian/krakozhia/compare/main...5555555555555555555555555555555555555555":
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"files":             []map[string]any{{"filename": "../escape.go", "status": "added", "sha": "abc"}},
			})
		case "/repos/rustatian/krakozhia/commits/missing-branch":
			w.WriteHeader(http.StatusNotFound)
			_ = json.MarshalWrite(w, map[string]any{"message": "No commit found for SHA: missing-branch"})
		case "/repos/rustatian/private/commits/feat":
			w.WriteHeader(http.StatusForbidden)
			_ = json.MarshalWrite(w, map[string]any{"message": "Resource not accessible by personal access token"})
		default:
			t.Errorf("unexpected GitHub request: %s %s", r.Method, r.URL.EscapedPath())
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)

	client := githubsync.NewBranchClient(githubsync.BranchClientConfig{
		DefaultToken: "tok",
		APIBaseURL:   srv.URL,
		HTTPClient:   srv.Client(),
	})

	snap, err := client.FetchBranchSnapshot(t.Context(), &githubsync.BranchSnapshotRequest{
		RepoFullName: "rustatian/krakozhia",
		Branch:       "same-branch",
		BaseRef:      "main",
		BaseSHA:      baseSHA,
		PrevHeadSHA:  headSHA,
	})
	if err != nil {
		t.Fatalf("expected up-to-date success, got %v", err)
	}
	if !snap.UpToDate || snap.HeadSHA != headSHA {
		t.Fatalf("expected UpToDate=true, got %+v", snap)
	}

	fallbackSnap, err := client.FetchBranchSnapshot(t.Context(), &githubsync.BranchSnapshotRequest{
		RepoFullName: "rustatian/krakozhia",
		Branch:       "same-branch",
		BaseRef:      "local-main",
		BaseSHA:      baseSHA,
		PrevHeadSHA:  "0000000000000000000000000000000000000000",
	})
	if err != nil {
		t.Fatalf("expected fallback to base_sha on 404 base_ref, got %v", err)
	}
	if len(fallbackSnap.Files) != 1 || fallbackSnap.Files[0].OmittedReason != "submodule" {
		t.Fatalf("expected submodule file from fallback compare, got %+v", fallbackSnap.Files)
	}

	errCases := []struct {
		name       string
		req        githubsync.BranchSnapshotRequest
		wantStatus int
		wantSubstr string
	}{
		{
			name:       "rejects detached HEAD",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "rustatian/krakozhia", Branch: "HEAD", BaseRef: "main"},
			wantStatus: http.StatusBadRequest,
			wantSubstr: "named branch",
		},
		{
			name:       "rejects invalid repo slug",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "bad/repo/path", Branch: "feat", BaseRef: "main"},
			wantStatus: http.StatusBadRequest,
			wantSubstr: "repository",
		},
		{
			name:       "maps 404 branch to actionable not found",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "rustatian/krakozhia", Branch: "missing-branch", BaseRef: "main"},
			wantStatus: http.StatusNotFound,
			wantSubstr: "push",
		},
		{
			name:       "maps 403 permission error to bad gateway with hint",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "rustatian/private", Branch: "feat", BaseRef: "main"},
			wantStatus: http.StatusBadGateway,
			wantSubstr: "Contents",
		},
		{
			name:       "rejects branch with zero file changes",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "rustatian/krakozhia", Branch: "empty-branch", BaseRef: "main", BaseSHA: baseSHA},
			wantStatus: http.StatusBadRequest,
			wantSubstr: "no changes",
		},
		{
			name:       "rejects traversal file path before contents fetch",
			req:        githubsync.BranchSnapshotRequest{RepoFullName: "rustatian/krakozhia", Branch: "traversal-branch", BaseRef: "main", BaseSHA: baseSHA},
			wantStatus: http.StatusBadGateway,
			wantSubstr: "invalid file path",
		},
	}

	for _, tc := range errCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			_, err := client.FetchBranchSnapshot(t.Context(), &tc.req)
			syncErr, ok := errors.AsType[*githubsync.BranchSyncError](err)
			if !ok {
				t.Fatalf("expected *BranchSyncError, got %T (%v)", err, err)
			}
			if syncErr.StatusCode != tc.wantStatus || !strings.Contains(syncErr.Message, tc.wantSubstr) {
				t.Fatalf("got status=%d msg=%q, want status=%d containing %q", syncErr.StatusCode, syncErr.Message, tc.wantStatus, tc.wantSubstr)
			}
		})
	}
}

func TestBranchClientWorkingTreeOriginBypassesUpToDateShortcut(t *testing.T) {
	t.Parallel()

	const (
		baseSHA = "1111111111111111111111111111111111111111"
		headSHA = "2222222222222222222222222222222222222222"
	)

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch r.URL.EscapedPath() {
		case "/repos/rustatian/krakozhia/commits/feat%2Fwt":
			_ = json.MarshalWrite(w, map[string]any{"sha": headSHA})
		case "/repos/rustatian/krakozhia/compare/main..." + headSHA:
			_ = json.MarshalWrite(w, map[string]any{
				"merge_base_commit": map[string]any{"sha": baseSHA},
				"total_commits":     1,
				"commits":           []map[string]any{{"sha": headSHA, "commit": map[string]any{"message": "feat: published"}}},
				"files": []map[string]any{
					{
						"filename":  "a.go",
						"status":    "added",
						"sha":       "aaaa000000000000000000000000000000000001",
						"additions": 1,
						"deletions": 0,
						"patch":     "@@ -0,0 +1 @@\n+func Published() {}",
					},
				},
			})
		case "/repos/rustatian/krakozhia/contents/a.go":
			_ = json.MarshalWrite(w, map[string]any{
				"type":     "file",
				"sha":      "aaaa000000000000000000000000000000000001",
				"size":     19,
				"encoding": "base64",
				"content":  base64.StdEncoding.EncodeToString([]byte("func Published() {}\n")),
			})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(srv.Close)

	client := githubsync.NewBranchClient(githubsync.BranchClientConfig{
		APIBaseURL: srv.URL,
		HTTPClient: srv.Client(),
	})

	snap, err := client.FetchBranchSnapshot(t.Context(), &githubsync.BranchSnapshotRequest{
		RepoFullName:       "rustatian/krakozhia",
		Branch:             "feat/wt",
		BaseRef:            "main",
		BaseSHA:            baseSHA,
		PrevHeadSHA:        headSHA,
		PrevSnapshotOrigin: store.SnapshotOriginWorkingTree,
		PrevFiles: []store.ReviewFile{
			{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "func Dirty() {}\n", AfterSHA: "aaaa000000000000000000000000000000000001"},
		},
	})
	if err != nil {
		t.Fatalf("FetchBranchSnapshot: %v", err)
	}
	if snap.UpToDate {
		t.Fatalf("expected working-tree origin to bypass UpToDate shortcut")
	}
	if len(snap.Files) != 1 || snap.Files[0].AfterContent != "func Published() {}\n" {
		t.Fatalf("expected published commit bytes, got %+v", snap.Files)
	}
}

func TestBranchClientCompareFileLimit(t *testing.T) {
	t.Parallel()

	const (
		baseSHA = "1111111111111111111111111111111111111111"
		headSHA = "3333333333333333333333333333333333333333"
	)

	cases := []struct {
		name       string
		fileCount  int
		wantStatus int
	}{
		{name: "allows_299_files", fileCount: 299},
		{name: "rejects_300_files_at_github_cap", fileCount: 300, wantStatus: http.StatusUnprocessableEntity},
		{name: "rejects_301_files_above_cap", fileCount: 301, wantStatus: http.StatusUnprocessableEntity},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch {
				case r.URL.EscapedPath() == "/repos/rustatian/krakozhia/commits/feat%2Flarge":
					_ = json.MarshalWrite(w, map[string]any{"sha": headSHA})
				case r.URL.EscapedPath() == "/repos/rustatian/krakozhia/compare/main..."+headSHA:
					files := make([]map[string]any, tc.fileCount)
					for i := range tc.fileCount {
						// Use lockfile names so the 299-file control needs zero per-file content fetches.
						files[i] = map[string]any{
							"filename":  "pkg-" + base64.RawURLEncoding.EncodeToString([]byte{byte(i >> 8), byte(i)}) + "/go.sum",
							"status":    "added",
							"sha":       "aaaa000000000000000000000000000000000001",
							"additions": 1,
						}
					}
					_ = json.MarshalWrite(w, map[string]any{
						"merge_base_commit": map[string]any{"sha": baseSHA},
						"total_commits":     1,
						"commits":           []map[string]any{{"sha": headSHA, "commit": map[string]any{"message": "feat: large"}}},
						"files":             files,
					})
				default:
					http.NotFound(w, r)
				}
			}))
			t.Cleanup(srv.Close)

			client := githubsync.NewBranchClient(githubsync.BranchClientConfig{
				APIBaseURL: srv.URL,
				HTTPClient: srv.Client(),
			})
			snap, err := client.FetchBranchSnapshot(t.Context(), &githubsync.BranchSnapshotRequest{
				RepoFullName: "rustatian/krakozhia",
				Branch:       "feat/large",
				BaseRef:      "main",
				BaseSHA:      baseSHA,
			})
			if tc.wantStatus == 0 {
				if err != nil {
					t.Fatalf("FetchBranchSnapshot(%d): %v", tc.fileCount, err)
				}
				if len(snap.Files) != tc.fileCount {
					t.Fatalf("len(snap.Files) = %d, want %d", len(snap.Files), tc.fileCount)
				}
				return
			}
			syncErr, ok := errors.AsType[*githubsync.BranchSyncError](err)
			if !ok {
				t.Fatalf("expected *BranchSyncError, got %T (%v)", err, err)
			}
			if syncErr.StatusCode != tc.wantStatus || !strings.Contains(syncErr.Message, "krakozhia review push") {
				t.Fatalf("got status=%d msg=%q, want status=%d mentioning krakozhia review push", syncErr.StatusCode, syncErr.Message, tc.wantStatus)
			}
		})
	}
}
