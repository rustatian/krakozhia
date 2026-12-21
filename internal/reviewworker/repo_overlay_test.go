package reviewworker

import (
	"bytes"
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

	"github.com/rustatian/krakozhia/internal/store"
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
	cmd.Env = append(os.Environ(),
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
	write("mod.txt", "old mod\n")
	write("del.txt", "remove me\n")
	write("old.txt", "rename source\n")
	write("big.bin", "stale base large file\n")
	runTestGit(t, workRepo, "add", ".")
	runTestGit(t, workRepo, "commit", "-m", "base")
	baseSHA := runTestGit(t, workRepo, "rev-parse", "HEAD")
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

	stableDir := filepath.Join(tmpDir, "work", "rev_overlay")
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

	gotDir := materializeGitHubRepoOverlay(t.Context(), cfg, stableDir, refDir, detail)
	if gotDir == "" {
		t.Fatal("expected overlay directory path, got empty string")
	}
	if _, err := os.Stat(filepath.Join(gotDir, ".git")); !os.IsNotExist(err) {
		t.Fatalf("expected .git removed from overlay, err=%v", err)
	}
	for rel, want := range map[string]string{
		"keep.txt": "unchanged base\n",
		"add.txt":  "brand new\n",
		"mod.txt":  "new mod\n",
		"new.txt":  "renamed body\n",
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
	for _, removed := range []string{"del.txt", "old.txt", "big.bin"} {
		if _, statErr := os.Stat(filepath.Join(gotDir, removed)); !os.IsNotExist(statErr) {
			t.Fatalf("expected %s removed from overlay, err=%v", removed, statErr)
		}
	}

	// Cache hit works without repoBaseURL or GitHub tokens.
	cachedDir := materializeGitHubRepoOverlay(t.Context(), repoFetchConfig{gitBin: gitBin}, stableDir, refDir, detail)
	if cachedDir != gotDir {
		t.Fatalf("cache hit returned %q, want %q", cachedDir, gotDir)
	}

	// A different signature under the same refDir uses a distinct directory and keeps the prior overlay intact.
	altDetail := *detail
	altDetail.Files = slices.Clone(detail.Files)
	altDetail.Files[1].AfterContent = "alternate mod\n"
	gotDir2 := materializeGitHubRepoOverlay(t.Context(), cfg, stableDir, refDir, &altDetail)
	if gotDir2 == "" || gotDir2 == gotDir {
		t.Fatalf("second signature returned %q, want distinct non-empty path from %q", gotDir2, gotDir)
	}
	if raw, readErr := os.ReadFile(filepath.Join(gotDir, "mod.txt")); readErr != nil || string(raw) != "new mod\n" {
		t.Fatalf("first overlay mod.txt = %q err=%v, want %q", string(raw), readErr, "new mod\\n")
	}
	if raw, readErr := os.ReadFile(filepath.Join(gotDir2, "mod.txt")); readErr != nil || string(raw) != "alternate mod\n" {
		t.Fatalf("second overlay mod.txt = %q err=%v, want %q", string(raw), readErr, "alternate mod\\n")
	}

	// Invalid revision SHA falls back cleanly to snapshot-only mode.
	badDetail := *detail
	badDetail.Revision.Revision = 2
	badDetail.Revision.BaseSHA = strings.Repeat("f", 40)
	if fallback := materializeGitHubRepoOverlay(t.Context(), cfg, stableDir, filepath.Join(stableDir, "rev-2"), &badDetail); fallback != "" {
		t.Fatalf("expected empty fallback for missing SHA, got %q", fallback)
	}

	// Empty revision SHA must not fall back to Review.BaseSHA.
	emptyRevBase := *detail
	emptyRevBase.Revision.Revision = 4
	emptyRevBase.Revision.BaseSHA = ""
	if fallback := materializeGitHubRepoOverlay(t.Context(), cfg, stableDir, filepath.Join(stableDir, "rev-4"), &emptyRevBase); fallback != "" {
		t.Fatalf("expected empty fallback when Revision.BaseSHA is empty, got %q", fallback)
	}

	// Missing git falls back cleanly.
	if fallback := materializeGitHubRepoOverlay(t.Context(), repoFetchConfig{}, stableDir, filepath.Join(stableDir, "rev-3"), detail); fallback != "" {
		t.Fatalf("expected empty fallback without git, got %q", fallback)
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
	global := strings.Repeat("a", MaxAlwaysOnContextBytes)
	if err := materializeInstructionsAndSkills(stableDir, snapshotDir, global, nil, nil); err != nil {
		t.Fatalf("materializeInstructionsAndSkills: %v", err)
	}
	out := logBuf.String()
	if !strings.Contains(out, "global AGENTS.md exceeds always-on context budget") || !strings.Contains(out, "bytes=32769") {
		t.Fatalf("expected budget warning with bytes=32769, got %q", out)
	}
}
