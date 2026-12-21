package reviewworker

import (
	"bytes"
	"context"
	"encoding/base64"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerenv"
	"github.com/rustatian/krakozhia/internal/workerskills"
)

func TestParseGitHubRepoAndSHAAndTokenPrecedence(t *testing.T) {
	t.Parallel()

	repoCases := []struct {
		raw       string
		wantOwner string
		wantRepo  string
		wantOK    bool
	}{
		{raw: "rustatian/krakozhia", wantOwner: "rustatian", wantRepo: "krakozhia", wantOK: true},
		{raw: "roadrunner-server/roadrunner.git", wantOwner: "roadrunner-server", wantRepo: "roadrunner", wantOK: true},
		{raw: "owner/repo/extra", wantOK: false},
		{raw: "../evil", wantOK: false},
		{raw: "-bad/repo", wantOK: false},
		{raw: "owner/", wantOK: false},
		{raw: "owner/re po", wantOK: false},
	}
	for _, tc := range repoCases {
		o, r, ok := parseGitHubRepoFullName(tc.raw)
		if ok != tc.wantOK || o != tc.wantOwner || r != tc.wantRepo {
			t.Errorf("parseGitHubRepoFullName(%q) = (%q, %q, %v), want (%q, %q, %v)",
				tc.raw, o, r, ok, tc.wantOwner, tc.wantRepo, tc.wantOK)
		}
	}

	shaCases := []struct {
		raw  string
		want bool
	}{
		{raw: strings.Repeat("a", 40), want: true},
		{raw: strings.Repeat("0123456789abcdef", 4), want: true},
		{raw: strings.Repeat("a", 39), want: false},
		{raw: strings.Repeat("A", 40), want: false},
		{raw: "main", want: false},
		{raw: strings.Repeat("g", 40), want: false},
	}
	for _, tc := range shaCases {
		if got := isValidGitCommitSHA(tc.raw); got != tc.want {
			t.Errorf("isValidGitCommitSHA(%q) = %v, want %v", tc.raw, got, tc.want)
		}
	}

	cfg := repoFetchConfig{
		token:       "default-tok",
		ownerTokens: map[string]string{"rapira-rs": "rapira-tok"},
	}
	if got := cfg.tokenForOwner("Rapira-RS"); got != "rapira-tok" {
		t.Errorf("tokenForOwner(Rapira-RS) = %q, want rapira-tok", got)
	}
	if got := cfg.tokenForOwner("rustatian"); got != "default-tok" {
		t.Errorf("tokenForOwner(rustatian) = %q, want default-tok", got)
	}
}

func runTestGit(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.CommandContext(t.Context(), "git", args...)
	cmd.Dir = dir
	cmd.Env = workerenv.FilterGitEnv(
		os.Environ(),
		"GIT_AUTHOR_NAME=Test",
		"GIT_AUTHOR_EMAIL=test@example.com",
		"GIT_COMMITTER_NAME=Test",
		"GIT_COMMITTER_EMAIL=test@example.com",
	)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v failed: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

func TestMaterializeGitHubRepoOverlayLocalBareRepo(t *testing.T) {
	gitBin, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not installed")
	}

	tmpDir := t.TempDir()
	orgDir := filepath.Join(tmpDir, "acme")
	workRepo := filepath.Join(tmpDir, "src")
	bareRepo := filepath.Join(orgDir, "demo.git")
	if err := os.MkdirAll(workRepo, 0o700); err != nil {
		t.Fatalf("mkdir src: %v", err)
	}
	if err := os.MkdirAll(orgDir, 0o700); err != nil {
		t.Fatalf("mkdir org: %v", err)
	}

	runTestGit(t, workRepo, "init", "--initial-branch=main")
	write := func(rel, body string) {
		t.Helper()
		p := filepath.Join(workRepo, filepath.FromSlash(rel))
		if mkErr := os.MkdirAll(filepath.Dir(p), 0o700); mkErr != nil {
			t.Fatalf("mkdir %s: %v", p, mkErr)
		}
		if wrErr := os.WriteFile(p, []byte(body), 0o600); wrErr != nil {
			t.Fatalf("write %s: %v", p, wrErr)
		}
	}
	write("keep.txt", "unchanged base\n")
	write("nested/info.txt", "nested base\n")
	write("mod.txt", "old mod\n")
	write("del.txt", "remove me\n")
	write("old.txt", "rename source\n")
	write("big.bin", "stale base large file\n")
	runTestGit(t, workRepo, "add", ".")
	runTestGit(t, workRepo, "commit", "-m", "base")
	baseSHA := runTestGit(t, workRepo, "rev-parse", "HEAD")

	write("keep.txt", "second base\n")
	runTestGit(t, workRepo, "add", ".")
	runTestGit(t, workRepo, "commit", "-m", "base2")
	baseSHA2 := runTestGit(t, workRepo, "rev-parse", "HEAD")

	runTestGit(t, tmpDir, "clone", "--bare", workRepo, bareRepo)

	// Configure uploadpack so shallow fetch by exact commit SHA works over file://.
	runTestGit(t, bareRepo, "config", "uploadpack.allowAnySHA1InWant", "true")
	runTestGit(t, bareRepo, "config", "uploadpack.allowReachableSHA1InWant", "true")

	fileURL := (&url.URL{Scheme: "file", Path: filepath.ToSlash(tmpDir)}).String()
	if runtime.GOOS == "windows" {
		fileURL = "file:///" + filepath.ToSlash(tmpDir)
	}
	cfg := repoFetchConfig{
		gitBin:            gitBin,
		repoBaseURL:       fileURL,
		allowFileProtocol: true,
	}

	workRoot := filepath.Join(tmpDir, "work")
	t.Cleanup(func() { workerskills.RemoveReadOnlyTree(workRoot) })
	stableDir := filepath.Join(workRoot, "rev_overlay")
	refDir := filepath.Join(stableDir, "rev-1")
	if err := os.MkdirAll(stableDir, 0o700); err != nil {
		t.Fatalf("mkdir stableDir: %v", err)
	}
	detail := &store.ReviewDetail{
		Review: store.Review{
			ID:           "rev_overlay",
			Project:      "demo",
			RepoFullName: "acme/demo",
			BaseSHA:      baseSHA,
		},
		Revision: store.ReviewRevision{Revision: 1, BaseSHA: baseSHA},
		Files: []store.ReviewFile{
			{Path: "add.txt", ChangeType: store.FileChangeAdded, AfterContent: "brand new\n"},
			{Path: "mod.txt", ChangeType: store.FileChangeModified, AfterContent: "new mod\n"},
			{Path: "del.txt", ChangeType: store.FileChangeDeleted},
			{Path: "new.txt", OldPath: "old.txt", ChangeType: store.FileChangeRenamed, AfterContent: "renamed body\n"},
			{Path: "big.bin", ChangeType: store.FileChangeModified, OmittedReason: "too_large"},
		},
	}

	pin1 := materializeGitHubRepoOverlay(t.Context(), cfg, workRoot, stableDir, refDir, detail)
	gotDir := pin1.dir
	if gotDir == "" {
		t.Fatal("expected overlay directory path, got empty string")
	}
	if _, err := os.Stat(filepath.Join(gotDir, ".git")); !os.IsNotExist(err) {
		t.Fatalf("expected .git removed from overlay, err=%v", err)
	}
	for rel, want := range map[string]string{
		"keep.txt":        "unchanged base\n",
		"nested/info.txt": "nested base\n",
		"add.txt":         "brand new\n",
		"mod.txt":         "new mod\n",
		"new.txt":         "renamed body\n",
	} {
		raw, readErr := os.ReadFile(filepath.Join(gotDir, rel))
		if readErr != nil || string(raw) != want {
			t.Fatalf("%s = %q err=%v, want %q", rel, string(raw), readErr, want)
		}
		if runtime.GOOS != "windows" {
			info, statErr := os.Stat(filepath.Join(gotDir, rel))
			if statErr != nil || info.Mode().Perm() != 0o400 {
				t.Fatalf("%s mode = %v err=%v, want 0400", rel, info.Mode().Perm(), statErr)
			}
		}
	}
	if runtime.GOOS != "windows" {
		for _, dirRel := range []string{".", "nested"} {
			info, statErr := os.Stat(filepath.Join(gotDir, dirRel))
			if statErr != nil || info.Mode().Perm() != 0o500 {
				t.Fatalf("dir %s mode = %v err=%v, want 0500", dirRel, info.Mode().Perm(), statErr)
			}
		}
		if err := os.WriteFile(filepath.Join(gotDir, "escape.txt"), []byte("x"), 0o600); err == nil {
			t.Fatal("expected write into locked overlay root directory to fail")
		}
	}
	for _, removed := range []string{"del.txt", "old.txt", "big.bin"} {
		if _, statErr := os.Stat(filepath.Join(gotDir, removed)); !os.IsNotExist(statErr) {
			t.Fatalf("expected %s removed from overlay, err=%v", removed, statErr)
		}
	}

	// Cache hit works without repoBaseURL or GitHub tokens.
	cachedPin := materializeGitHubRepoOverlay(t.Context(), repoFetchConfig{gitBin: gitBin}, workRoot, stableDir, refDir, detail)
	if cachedPin.dir != gotDir {
		t.Fatalf("cache hit returned %q, want %q", cachedPin.dir, gotDir)
	}
	releaseRepoOverlayPin(workRoot, cachedPin, cfg.retentionLimit())

	// A different signature under the same refDir uses a distinct directory and keeps the prior leased overlay intact.
	altDetail := *detail
	altDetail.Files = slices.Clone(detail.Files)
	altDetail.Files[1].AfterContent = "alternate mod\n"
	pin2 := materializeGitHubRepoOverlay(t.Context(), cfg, workRoot, stableDir, refDir, &altDetail)
	gotDir2 := pin2.dir
	if gotDir2 == "" || gotDir2 == gotDir {
		t.Fatalf("second signature returned %q, want distinct non-empty path from %q", gotDir2, gotDir)
	}
	if raw, readErr := os.ReadFile(filepath.Join(gotDir, "mod.txt")); readErr != nil || string(raw) != "new mod\n" {
		t.Fatalf("first overlay mod.txt = %q err=%v, want %q", string(raw), readErr, "new mod\\n")
	}
	if raw, readErr := os.ReadFile(filepath.Join(gotDir2, "mod.txt")); readErr != nil || string(raw) != "alternate mod\n" {
		t.Fatalf("second overlay mod.txt = %q err=%v, want %q", string(raw), readErr, "alternate mod\\n")
	}
	releaseRepoOverlayPin(workRoot, pin1, cfg.retentionLimit())
	releaseRepoOverlayPin(workRoot, pin2, cfg.retentionLimit())

	// Two revisions with distinct Revision.BaseSHA fetch their own base commits even when Review.BaseSHA differs.
	rev2Detail := *detail
	rev2Detail.Revision.Revision = 2
	rev2Detail.Revision.BaseSHA = baseSHA2
	pinRev2 := materializeGitHubRepoOverlay(t.Context(), cfg, workRoot, stableDir, filepath.Join(stableDir, "rev-2"), &rev2Detail)
	if pinRev2.dir == "" {
		t.Fatal("expected rev-2 overlay with distinct baseSHA2")
	}
	if raw, readErr := os.ReadFile(filepath.Join(pinRev2.dir, "keep.txt")); readErr != nil || string(raw) != "second base\n" {
		t.Fatalf("rev-2 keep.txt = %q err=%v, want %q", string(raw), readErr, "second base\\n")
	}
	releaseRepoOverlayPin(workRoot, pinRev2, cfg.retentionLimit())

	// Invalid revision SHA falls back cleanly to snapshot-only mode.
	badDetail := *detail
	badDetail.Revision.Revision = 3
	badDetail.Revision.BaseSHA = strings.Repeat("f", 40)
	if fallback := materializeGitHubRepoOverlay(t.Context(), cfg, workRoot, stableDir, filepath.Join(stableDir, "rev-3"), &badDetail); fallback.dir != "" {
		t.Fatalf("expected empty fallback for missing SHA, got %q", fallback.dir)
	}

	// Empty revision SHA must not fall back to Review.BaseSHA.
	emptyRevBase := *detail
	emptyRevBase.Revision.Revision = 4
	emptyRevBase.Revision.BaseSHA = ""
	if fallback := materializeGitHubRepoOverlay(t.Context(), cfg, workRoot, stableDir, filepath.Join(stableDir, "rev-4"), &emptyRevBase); fallback.dir != "" {
		t.Fatalf("expected empty fallback when Revision.BaseSHA is empty, got %q", fallback.dir)
	}

	// Missing git falls back cleanly.
	if fallback := materializeGitHubRepoOverlay(t.Context(), repoFetchConfig{}, workRoot, stableDir, filepath.Join(stableDir, "rev-5"), detail); fallback.dir != "" {
		t.Fatalf("expected empty fallback without git, got %q", fallback.dir)
	}
}

func TestApplyReviewOverlayTwoPass(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		initial  map[string]string
		files    []store.ReviewFile
		want     map[string]string
		wantGone []string
	}{
		{
			name:    "rename_plus_replace",
			initial: map[string]string{"foo.go": "old foo\n"},
			files: []store.ReviewFile{
				{Path: "foo.go", ChangeType: store.FileChangeAdded, AfterContent: "new foo\n"},
				{Path: "foo_helpers.go", OldPath: "foo.go", ChangeType: store.FileChangeRenamed, AfterContent: "old foo\n"},
			},
			want: map[string]string{"foo.go": "new foo\n", "foo_helpers.go": "old foo\n"},
		},
		{
			name:    "swap_paths",
			initial: map[string]string{"a.go": "A\n", "b.go": "B\n"},
			files: []store.ReviewFile{
				{Path: "a.go", OldPath: "b.go", ChangeType: store.FileChangeRenamed, AfterContent: "B\n"},
				{Path: "b.go", OldPath: "a.go", ChangeType: store.FileChangeRenamed, AfterContent: "A\n"},
			},
			want: map[string]string{"a.go": "B\n", "b.go": "A\n"},
		},
		{
			name:    "chain_rename",
			initial: map[string]string{"a.go": "A\n", "b.go": "B\n"},
			files: []store.ReviewFile{
				{Path: "b.go", OldPath: "a.go", ChangeType: store.FileChangeRenamed, AfterContent: "A\n"},
				{Path: "c.go", OldPath: "b.go", ChangeType: store.FileChangeRenamed, AfterContent: "B\n"},
			},
			want:     map[string]string{"b.go": "A\n", "c.go": "B\n"},
			wantGone: []string{"a.go"},
		},
		{
			name:    "dir_to_file",
			initial: map[string]string{"config/old/settings": "nested\n"},
			files: []store.ReviewFile{
				{Path: "config", ChangeType: store.FileChangeAdded, AfterContent: "flat\n"},
				{Path: "config/old/settings", ChangeType: store.FileChangeDeleted},
			},
			want: map[string]string{"config": "flat\n"},
		},
		{
			name:    "file_to_dir",
			initial: map[string]string{"item": "file\n"},
			files: []store.ReviewFile{
				{Path: "item", ChangeType: store.FileChangeDeleted},
				{Path: "item/child.txt", ChangeType: store.FileChangeAdded, AfterContent: "child\n"},
			},
			want: map[string]string{"item/child.txt": "child\n"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			repoDir := t.TempDir()
			for rel, body := range tc.initial {
				p := filepath.Join(repoDir, filepath.FromSlash(rel))
				if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
					t.Fatalf("mkdir %s: %v", p, err)
				}
				if err := os.WriteFile(p, []byte(body), 0o400); err != nil {
					t.Fatalf("write %s: %v", p, err)
				}
			}
			if err := applyReviewOverlay(repoDir, tc.files); err != nil {
				t.Fatalf("applyReviewOverlay: %v", err)
			}
			for rel, want := range tc.want {
				got, err := os.ReadFile(filepath.Join(repoDir, filepath.FromSlash(rel)))
				if err != nil || string(got) != want {
					t.Fatalf("%s = %q err=%v, want %q", rel, string(got), err, want)
				}
			}
			for _, rel := range tc.wantGone {
				if _, err := os.Stat(filepath.Join(repoDir, filepath.FromSlash(rel))); !os.IsNotExist(err) {
					t.Fatalf("expected %s removed, err=%v", rel, err)
				}
			}
		})
	}
}

func TestRepoOverlayRetentionAndLeases(t *testing.T) {
	workRoot := t.TempDir()
	t.Cleanup(func() { workerskills.RemoveReadOnlyTree(workRoot) })

	mkOverlay := func(review, rev, name string, mod time.Time) string {
		t.Helper()
		dir := filepath.Join(workRoot, review, rev, name)
		if err := os.MkdirAll(dir, 0o700); err != nil {
			t.Fatalf("mkdir overlay: %v", err)
		}
		marker := filepath.Join(dir, repoOverlayCompleteMarker)
		if err := os.WriteFile(marker, []byte("sig\n"), 0o400); err != nil {
			t.Fatalf("write marker: %v", err)
		}
		if err := os.Chtimes(marker, mod, mod); err != nil {
			t.Fatalf("chtimes marker: %v", err)
		}
		if runtime.GOOS != "windows" {
			if err := os.Chmod(dir, 0o500); err != nil {
				t.Fatalf("chmod overlay: %v", err)
			}
		}
		return dir
	}

	t0 := time.Now().Add(-10 * time.Minute)
	dirA := mkOverlay("rev_1", "rev-1", "repo-aaaaaaaaaaaa", t0)
	dirB := mkOverlay("rev_2", "rev-1", "repo-bbbbbbbbbbbb", t0.Add(time.Minute))
	dirC := mkOverlay("rev_3", "rev-1", "repo-cccccccccccc", t0.Add(2*time.Minute))

	leaseA, err := createRepoOverlayLease(filepath.Dir(dirA), filepath.Base(dirA))
	if err != nil {
		t.Fatalf("create leaseA: %v", err)
	}
	pinA := pinnedRepoOverlay{dir: dirA, leaseFile: leaseA}

	// With maxRetained=1 and dirA leased, both unleased overlays (dirB and dirC) are pruned while dirA stays.
	releaseRepoOverlayPin(workRoot, pinnedRepoOverlay{}, 1)
	if _, statErr := os.Stat(dirA); statErr != nil {
		t.Fatalf("expected leased dirA preserved, err=%v", statErr)
	}
	for _, gone := range []string{dirB, dirC} {
		if _, statErr := os.Stat(gone); !os.IsNotExist(statErr) {
			t.Fatalf("expected excess unleased %s pruned, err=%v", gone, statErr)
		}
	}

	// Releasing pinA when a newer overlay dirD exists lets pruning remove dirA.
	dirD := mkOverlay("rev_4", "rev-1", "repo-dddddddddddd", t0.Add(3*time.Minute))
	releaseRepoOverlayPin(workRoot, pinA, 1)
	if _, statErr := os.Stat(dirA); !os.IsNotExist(statErr) {
		t.Fatalf("expected released dirA pruned, err=%v", statErr)
	}
	if _, statErr := os.Stat(dirD); statErr != nil {
		t.Fatalf("expected newest dirD retained, err=%v", statErr)
	}
}

func TestRunGitCommandCancelsChildProcessGroup(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX process-group test runs on unix")
	}
	script := filepath.Join(t.TempDir(), "hang-git.sh")
	body := "#!/bin/sh\nsleep 30 >&2 &\nsleep 30\n"
	if err := os.WriteFile(script, []byte(body), 0o700); err != nil {
		t.Fatalf("write hang-git.sh: %v", err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 100*time.Millisecond)
	defer cancel()
	start := time.Now()
	err := runGitCommand(ctx, script, t.TempDir(), workerenv.FilterGitEnv(os.Environ()))
	elapsed := time.Since(start)
	if err == nil {
		t.Fatal("expected runGitCommand error after context timeout")
	}
	if elapsed > 8*time.Second {
		t.Fatalf("runGitCommand waited %v for child holding stderr open", elapsed)
	}
}

func TestFetchBaseCommitUsesAskpassBasicAuth(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX askpass test runs on unix")
	}
	gitBin, err := exec.LookPath("git")
	if err != nil {
		t.Skip("git not installed")
	}

	secretTok := "ghp_" + strings.Repeat("a", 36)
	wantAuth := "Basic " + base64.StdEncoding.EncodeToString([]byte("x-access-token:"+secretTok))
	var sawValidAuth atomic.Bool

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != wantAuth {
			w.Header().Set("WWW-Authenticate", `Basic realm="test"`)
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		sawValidAuth.Store(true)
		w.WriteHeader(http.StatusNotFound)
	}))
	defer srv.Close()

	dstDir := t.TempDir()
	fetchErr := fetchBaseCommitToDir(t.Context(), repoFetchConfig{
		gitBin:      gitBin,
		token:       secretTok,
		repoBaseURL: srv.URL,
	}, dstDir, "acme", "demo", strings.Repeat("a", 40))
	if fetchErr == nil {
		t.Fatal("expected fetch error on 404 response")
	}
	if !sawValidAuth.Load() {
		t.Fatal("expected git to authenticate with x-access-token and askpass token")
	}
	if strings.Contains(fetchErr.Error(), secretTok) {
		t.Fatalf("fetch error leaked askpass token: %v", fetchErr)
	}
	if strings.Contains(fetchErr.Error(), "exit status 128: exit status 128") {
		t.Fatalf("fetch error duplicated exit status: %v", fetchErr)
	}
}

func TestMaterializeInstructionsAndSkillsWarnsAtExactBudgetBoundary(t *testing.T) {
	var logBuf bytes.Buffer
	prev := slog.Default()
	slog.SetDefault(slog.New(slog.NewTextHandler(&logBuf, &slog.HandlerOptions{Level: slog.LevelWarn})))
	t.Cleanup(func() { slog.SetDefault(prev) })

	stableDir := filepath.Join(t.TempDir(), "stable")
	snapshotDir := filepath.Join(stableDir, "rev-1", "review")
	global := strings.Repeat("a", workerskills.MaxAlwaysOnContextBytes)
	if _, err := workerskills.MaterializeInstructionsAndSkills(stableDir, snapshotDir, global, nil, nil); err != nil {
		t.Fatalf("MaterializeInstructionsAndSkills: %v", err)
	}
	out := logBuf.String()
	if !strings.Contains(out, "global AGENTS.md exceeds always-on context budget") || !strings.Contains(out, "bytes=32769") {
		t.Fatalf("expected budget warning with bytes=32769, got %q", out)
	}
}
