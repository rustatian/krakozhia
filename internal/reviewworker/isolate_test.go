package reviewworker

import (
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func mustWriteFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatalf("mkdir %s: %v", path, err)
	}
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatalf("write %s: %v", path, err)
	}
}

func TestPrepareIsolatedReviewerEnv(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX symlink isolation test")
	}
	t.Parallel()

	cases := []struct {
		name           string
		reviewer       string
		hostFiles      map[string]string
		wantLinks      []string
		wantAbsent     []string
		wantEmptyDirs  []string
		wantEnvKeys    []string
		wantProfileSet bool
		wantErr        bool
	}{
		{
			name:     "agy_isolates_home_and_links_only_oauth_token",
			reviewer: store.ReviewerAgy,
			hostFiles: map[string]string{
				"AGENTS.md":                                       "host agents",
				".gemini/config/rules/rule.md":                    "host rule",
				".gemini/config/plugins/p/plugin.json":            "{}",
				".gemini/config/hooks.json":                       "{}",
				".gemini/config/skills.json":                      "{}",
				".gemini/config/mcp_config.json":                  "{}",
				".agents/skills/host-skill/SKILL.md":              "host skill",
				".gemini/antigravity-cli/antigravity-oauth-token": "agy-tok",
			},
			wantLinks: []string{
				".gemini/antigravity-cli/antigravity-oauth-token",
			},
			wantAbsent: []string{
				"AGENTS.md",
				".gemini/config/rules",
				".gemini/config/plugins",
				".gemini/config/hooks.json",
				".gemini/config/skills.json",
				".gemini/config/mcp_config.json",
				".agents/skills",
			},
			wantEmptyDirs: []string{
				".gemini/config",
			},
			wantEnvKeys:    []string{"HOME=", "XDG_CONFIG_HOME="},
			wantProfileSet: false,
		},
		{
			name:     "agy_missing_host_token_creates_no_broken_link",
			reviewer: store.ReviewerAgy,
			hostFiles: map[string]string{
				"AGENTS.md": "host agents",
			},
			wantAbsent: []string{
				"AGENTS.md",
				".gemini/antigravity-cli/antigravity-oauth-token",
			},
			wantEmptyDirs: []string{
				".gemini/config",
			},
			wantEnvKeys:    []string{"HOME=", "XDG_CONFIG_HOME="},
			wantProfileSet: false,
		},
		{
			name:     "codex_isolates_home_with_auth_and_lock",
			reviewer: store.ReviewerCodex,
			hostFiles: map[string]string{
				"AGENTS.md":                         "host agents",
				".codex/config.toml":                "model = \"bad\"",
				".codex/hooks.json":                 "{}",
				".codex/plugins/p/plugin.json":      "{}",
				".codex/skills/host-skill/SKILL.md": "host skill",
				".codex/sessions/host-s1.json":      "{}",
				".codex/auth.json":                  "codex-auth",
				".codex/auth.json.lock":             "",
			},
			wantLinks: []string{
				".codex/auth.json",
				".codex/auth.json.lock",
			},
			wantAbsent: []string{
				"AGENTS.md",
				".codex/config.toml",
				".codex/hooks.json",
				".codex/plugins",
				".codex/skills",
				".codex/sessions/host-s1.json",
			},
			wantEmptyDirs: []string{
				".codex/sessions",
			},
			wantEnvKeys:    []string{"HOME=", "CODEX_HOME="},
			wantProfileSet: true,
		},
		{
			name:     "codex_without_lock_links_only_auth_json",
			reviewer: store.ReviewerCodex,
			hostFiles: map[string]string{
				".codex/auth.json": "codex-auth",
			},
			wantLinks: []string{
				".codex/auth.json",
			},
			wantAbsent: []string{
				".codex/auth.json.lock",
			},
			wantEmptyDirs: []string{
				".codex/sessions",
			},
			wantEnvKeys:    []string{"HOME=", "CODEX_HOME="},
			wantProfileSet: true,
		},
		{
			name:     "unsupported_reviewer_rejected",
			reviewer: "unknown",
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			workRoot := filepath.Join(t.TempDir(), "work")
			hostHome := filepath.Join(t.TempDir(), "host-home")
			for rel, content := range tc.hostFiles {
				mustWriteFile(t, filepath.Join(hostHome, filepath.FromSlash(rel)), content)
			}

			iso, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer)
			if tc.wantErr {
				if err == nil {
					t.Fatal("expected error, got nil")
				}
				return
			}
			if err != nil {
				t.Fatalf("PrepareIsolatedReviewerEnv: %v", err)
			}

			isoHome := filepath.Join(workRoot, "_isolated_home", tc.reviewer)
			for _, rel := range tc.wantLinks {
				linkPath := filepath.Join(isoHome, filepath.FromSlash(rel))
				wantTarget := filepath.Join(hostHome, filepath.FromSlash(rel))
				gotTarget, err := os.Readlink(linkPath)
				if err != nil {
					t.Fatalf("Readlink(%s): %v", linkPath, err)
				}
				if gotTarget != wantTarget {
					t.Fatalf("symlink %s -> %q, want %q", rel, gotTarget, wantTarget)
				}
			}
			for _, rel := range tc.wantAbsent {
				p := filepath.Join(isoHome, filepath.FromSlash(rel))
				if _, err := os.Lstat(p); !os.IsNotExist(err) {
					t.Fatalf("expected %s absent, err=%v", rel, err)
				}
			}
			for _, rel := range tc.wantEmptyDirs {
				dir := filepath.Join(isoHome, filepath.FromSlash(rel))
				entries, err := os.ReadDir(dir)
				if err != nil {
					t.Fatalf("ReadDir(%s): %v", rel, err)
				}
				if len(entries) != 0 {
					t.Fatalf("expected %s empty, got %d entries", rel, len(entries))
				}
			}

			wantHomeEntry := "HOME=" + isoHome
			if !slices.Contains(iso.Env, wantHomeEntry) {
				t.Fatalf("Env %v missing %q", iso.Env, wantHomeEntry)
			}
			for _, prefix := range tc.wantEnvKeys {
				if !slices.ContainsFunc(iso.Env, func(e string) bool {
					return len(e) > len(prefix) && e[:len(prefix)] == prefix
				}) {
					t.Fatalf("Env %v missing key prefix %q", iso.Env, prefix)
				}
			}
			if tc.reviewer == store.ReviewerAgy {
				wantXDG := "XDG_CONFIG_HOME=" + filepath.Join(isoHome, ".config")
				if !slices.Contains(iso.Env, wantXDG) {
					t.Fatalf("Env %v missing %q", iso.Env, wantXDG)
				}
			}
			if tc.wantProfileSet {
				wantProfileDir := filepath.Join(isoHome, ".codex")
				if got := iso.CodexProfileDir(); got != wantProfileDir {
					t.Fatalf("CodexProfileDir() = %q, want %q", got, wantProfileDir)
				}
				wantCodexEnv := "CODEX_HOME=" + wantProfileDir
				if !slices.Contains(iso.Env, wantCodexEnv) {
					t.Fatalf("Env %v missing %q", iso.Env, wantCodexEnv)
				}
			} else if got := iso.CodexProfileDir(); got != "" {
				t.Fatalf("CodexProfileDir() = %q, want empty", got)
			}
		})
	}
}

func TestIsolatedReviewerAuthSyncBackAndRestore(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX symlink isolation test")
	}
	t.Parallel()

	cases := []struct {
		name     string
		reviewer string
		authRel  string
	}{
		{
			name:     "codex_auth_json_rotation",
			reviewer: store.ReviewerCodex,
			authRel:  ".codex/auth.json",
		},
		{
			name:     "agy_oauth_token_rotation",
			reviewer: store.ReviewerAgy,
			authRel:  ".gemini/antigravity-cli/antigravity-oauth-token",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			workRoot := filepath.Join(t.TempDir(), "work")
			hostHome := filepath.Join(t.TempDir(), "host-home")
			hostAuth := filepath.Join(hostHome, filepath.FromSlash(tc.authRel))
			mustWriteFile(t, hostAuth, "initial-token")

			iso, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer)
			if err != nil {
				t.Fatalf("PrepareIsolatedReviewerEnv: %v", err)
			}

			isoAuth := filepath.Join(workRoot, "_isolated_home", tc.reviewer, filepath.FromSlash(tc.authRel))

			// Simulate CLI atomic rename replacing the symlink with a regular file.
			tmpFile := isoAuth + ".tmp"
			if err := os.WriteFile(tmpFile, []byte("refreshed-token"), 0o600); err != nil {
				t.Fatalf("write tmp refreshed auth: %v", err)
			}
			if err := os.Rename(tmpFile, isoAuth); err != nil {
				t.Fatalf("rename refreshed auth over symlink: %v", err)
			}

			if err := iso.SyncBackAuth(); err != nil {
				t.Fatalf("SyncBackAuth: %v", err)
			}

			gotHost, err := os.ReadFile(hostAuth)
			if err != nil {
				t.Fatalf("read host auth: %v", err)
			}
			if string(gotHost) != "refreshed-token" {
				t.Fatalf("host auth = %q, want %q", string(gotHost), "refreshed-token")
			}
			hostInfo, err := os.Stat(hostAuth)
			if err != nil {
				t.Fatalf("stat host auth: %v", err)
			}
			if hostInfo.Mode().Perm() != 0o600 {
				t.Fatalf("host auth mode = %o, want 0600", hostInfo.Mode().Perm())
			}
			gotTarget, err := os.Readlink(isoAuth)
			if err != nil {
				t.Fatalf("expected isolated auth restored as symlink, err=%v", err)
			}
			if gotTarget != hostAuth {
				t.Fatalf("restored symlink = %q, want %q", gotTarget, hostAuth)
			}

			// Remove isolated symlink and confirm PrepareIsolatedReviewerEnv restores it.
			if err := os.Remove(isoAuth); err != nil {
				t.Fatalf("remove isolated auth symlink: %v", err)
			}
			if _, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer); err != nil {
				t.Fatalf("re-prepare isolated env: %v", err)
			}
			gotTarget, err = os.Readlink(isoAuth)
			if err != nil || gotTarget != hostAuth {
				t.Fatalf("re-prepare symlink = %q (err=%v), want %q", gotTarget, err, hostAuth)
			}
		})
	}
}

func TestIsolatedReviewerPrepareSyncsRegularAuthFile(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX symlink isolation test")
	}
	t.Parallel()

	cases := []struct {
		name        string
		reviewer    string
		authRel     string
		hostContent string
		isoContent  string
		staleIso    bool
		useSyncBack bool
		wantHost    string
	}{
		{
			name:        "prepare_syncs_refreshed_codex_auth",
			reviewer:    store.ReviewerCodex,
			authRel:     ".codex/auth.json",
			hostContent: "initial-token",
			isoContent:  "rotated-before-prepare",
			wantHost:    "rotated-before-prepare",
		},
		{
			name:        "prepare_syncs_refreshed_agy_token",
			reviewer:    store.ReviewerAgy,
			authRel:     ".gemini/antigravity-cli/antigravity-oauth-token",
			hostContent: "initial-token",
			isoContent:  "rotated-before-prepare",
			wantHost:    "rotated-before-prepare",
		},
		{
			name:        "prepare_preserves_newer_host_auth_over_stale_regular_file",
			reviewer:    store.ReviewerCodex,
			authRel:     ".codex/auth.json",
			hostContent: "newer-host-token",
			isoContent:  "stale-token",
			staleIso:    true,
			wantHost:    "newer-host-token",
		},
		{
			name:        "sync_back_preserves_newer_host_auth_over_stale_regular_file",
			reviewer:    store.ReviewerCodex,
			authRel:     ".codex/auth.json",
			hostContent: "newer-host-token",
			isoContent:  "stale-token",
			staleIso:    true,
			useSyncBack: true,
			wantHost:    "newer-host-token",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			workRoot := filepath.Join(t.TempDir(), "work")
			hostHome := filepath.Join(t.TempDir(), "host-home")
			hostAuth := filepath.Join(hostHome, filepath.FromSlash(tc.authRel))
			mustWriteFile(t, hostAuth, tc.hostContent)

			iso, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer)
			if err != nil {
				t.Fatalf("PrepareIsolatedReviewerEnv: %v", err)
			}

			isoAuth := filepath.Join(workRoot, "_isolated_home", tc.reviewer, filepath.FromSlash(tc.authRel))
			tmpFile := isoAuth + ".tmp"
			if err := os.WriteFile(tmpFile, []byte(tc.isoContent), 0o600); err != nil {
				t.Fatalf("write tmp auth: %v", err)
			}
			if err := os.Rename(tmpFile, isoAuth); err != nil {
				t.Fatalf("rename auth over symlink: %v", err)
			}

			hostInfo, err := os.Stat(hostAuth)
			if err != nil {
				t.Fatalf("stat host auth: %v", err)
			}
			isoMtime := hostInfo.ModTime().Add(10 * time.Second)
			if tc.staleIso {
				isoMtime = hostInfo.ModTime().Add(-time.Minute)
			}
			if err := os.Chtimes(isoAuth, isoMtime, isoMtime); err != nil {
				t.Fatalf("chtimes isolated auth: %v", err)
			}

			if tc.useSyncBack {
				if err := iso.SyncBackAuth(); err != nil {
					t.Fatalf("SyncBackAuth: %v", err)
				}
			} else {
				if _, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer); err != nil {
					t.Fatalf("second PrepareIsolatedReviewerEnv: %v", err)
				}
			}

			gotHost, err := os.ReadFile(hostAuth)
			if err != nil {
				t.Fatalf("read host auth: %v", err)
			}
			if string(gotHost) != tc.wantHost {
				t.Fatalf("host auth = %q, want %q", string(gotHost), tc.wantHost)
			}
			afterInfo, err := os.Stat(hostAuth)
			if err != nil {
				t.Fatalf("stat host auth after sync: %v", err)
			}
			if afterInfo.Mode().Perm() != 0o600 {
				t.Fatalf("host auth mode = %o, want 0600", afterInfo.Mode().Perm())
			}
			gotTarget, err := os.Readlink(isoAuth)
			if err != nil || gotTarget != hostAuth {
				t.Fatalf("restored symlink = %q (err=%v), want %q", gotTarget, err, hostAuth)
			}
		})
	}
}

func TestIsolatedReviewerLockAndEmptyRegularFile(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX symlink isolation test")
	}
	t.Parallel()

	t.Run("lock_file_preserves_host_inode_on_sync_back_and_prepare", func(t *testing.T) {
		t.Parallel()
		workRoot := filepath.Join(t.TempDir(), "work")
		hostHome := filepath.Join(t.TempDir(), "host-home")
		hostLock := filepath.Join(hostHome, ".codex", "auth.json.lock")
		mustWriteFile(t, filepath.Join(hostHome, ".codex", "auth.json"), "codex-auth")
		mustWriteFile(t, hostLock, "")

		beforeInfo, err := os.Stat(hostLock)
		if err != nil {
			t.Fatalf("stat host lock before: %v", err)
		}

		iso, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, store.ReviewerCodex)
		if err != nil {
			t.Fatalf("PrepareIsolatedReviewerEnv: %v", err)
		}
		isoLock := filepath.Join(workRoot, "_isolated_home", store.ReviewerCodex, ".codex", "auth.json.lock")

		for _, mode := range []string{"sync_back", "prepare"} {
			tmpLock := isoLock + ".tmp"
			if err := os.WriteFile(tmpLock, []byte("lock-data"), 0o600); err != nil {
				t.Fatalf("%s write tmp lock: %v", mode, err)
			}
			if err := os.Rename(tmpLock, isoLock); err != nil {
				t.Fatalf("%s rename lock over symlink: %v", mode, err)
			}
			if mode == "sync_back" {
				if err := iso.SyncBackAuth(); err != nil {
					t.Fatalf("SyncBackAuth: %v", err)
				}
			} else {
				if _, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, store.ReviewerCodex); err != nil {
					t.Fatalf("re-prepare: %v", err)
				}
			}

			afterInfo, err := os.Stat(hostLock)
			if err != nil {
				t.Fatalf("%s stat host lock after: %v", mode, err)
			}
			if !os.SameFile(beforeInfo, afterInfo) {
				t.Fatalf("%s replaced host lock inode", mode)
			}
			gotTarget, err := os.Readlink(isoLock)
			if err != nil || gotTarget != hostLock {
				t.Fatalf("%s restored lock symlink = %q (err=%v), want %q", mode, gotTarget, err, hostLock)
			}
		}
	})

	t.Run("prepare_restores_symlink_over_empty_regular_auth_file", func(t *testing.T) {
		t.Parallel()
		for _, tc := range []struct {
			name     string
			reviewer string
			authRel  string
		}{
			{
				name:     "codex_auth_json",
				reviewer: store.ReviewerCodex,
				authRel:  ".codex/auth.json",
			},
			{
				name:     "agy_oauth_token",
				reviewer: store.ReviewerAgy,
				authRel:  ".gemini/antigravity-cli/antigravity-oauth-token",
			},
		} {
			t.Run(tc.name, func(t *testing.T) {
				t.Parallel()
				workRoot := filepath.Join(t.TempDir(), "work")
				hostHome := filepath.Join(t.TempDir(), "host-home")
				hostAuth := filepath.Join(hostHome, filepath.FromSlash(tc.authRel))
				mustWriteFile(t, hostAuth, "valid-host-auth")

				if _, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer); err != nil {
					t.Fatalf("initial PrepareIsolatedReviewerEnv: %v", err)
				}
				isoAuth := filepath.Join(workRoot, "_isolated_home", tc.reviewer, filepath.FromSlash(tc.authRel))
				if err := os.Remove(isoAuth); err != nil {
					t.Fatalf("remove iso symlink: %v", err)
				}
				if err := os.WriteFile(isoAuth, nil, 0o600); err != nil {
					t.Fatalf("write empty regular file: %v", err)
				}

				if _, err := PrepareIsolatedReviewerEnv(workRoot, hostHome, tc.reviewer); err != nil {
					t.Fatalf("PrepareIsolatedReviewerEnv with empty regular file: %v", err)
				}
				gotHost, err := os.ReadFile(hostAuth)
				if err != nil {
					t.Fatalf("read host auth: %v", err)
				}
				if string(gotHost) != "valid-host-auth" {
					t.Fatalf("host auth = %q, want %q", string(gotHost), "valid-host-auth")
				}
				gotTarget, err := os.Readlink(isoAuth)
				if err != nil || gotTarget != hostAuth {
					t.Fatalf("restored symlink = %q (err=%v), want %q", gotTarget, err, hostAuth)
				}
			})
		}
	})
}

func TestResolveLocalRepoDir(t *testing.T) {
	t.Parallel()

	base := t.TempDir()
	mappedDir := filepath.Join(base, "mapped-krakozhia")
	root1 := filepath.Join(base, "root1")
	root2 := filepath.Join(base, "root2")
	root1Repo := filepath.Join(root1, "krakozhia")
	root2Repo := filepath.Join(root2, "rapira")
	notADir := filepath.Join(root1, "plain-file")
	escapeTarget := filepath.Join(base, "escape")

	for _, dir := range []string{mappedDir, root1Repo, root2Repo, escapeTarget} {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			t.Fatalf("mkdir %s: %v", dir, err)
		}
	}
	if err := os.WriteFile(notADir, []byte("x"), 0o600); err != nil {
		t.Fatalf("write plain file: %v", err)
	}

	repoMap := map[string]string{
		"krakozhia": mappedDir,
		"stale":     filepath.Join(base, "does-not-exist"),
		"../escape": escapeTarget,
	}
	repoRoots := []string{root1, root2}

	cases := []struct {
		name    string
		project string
		want    string
	}{
		{name: "prefers_repo_map", project: "krakozhia", want: mappedDir},
		{name: "falls_back_to_second_repo_root", project: "rapira", want: root2Repo},
		{name: "missing_returns_empty", project: "missing", want: ""},
		{name: "missing_repo_map_without_root_match_returns_empty", project: "stale", want: ""},
		{name: "ignores_regular_file", project: "plain-file", want: ""},
		{name: "rejects_dotdot_traversal", project: "../escape", want: ""},
		{name: "rejects_embedded_dotdot", project: "a..b", want: ""},
		{name: "rejects_forward_slash", project: "org/repo", want: ""},
		{name: "rejects_backslash", project: `org\repo`, want: ""},
		{name: "rejects_dot", project: ".", want: ""},
		{name: "rejects_empty", project: "", want: ""},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := resolveLocalRepoDir(tc.project, repoMap, repoRoots); got != tc.want {
				t.Fatalf("resolveLocalRepoDir(%q) = %q, want %q", tc.project, got, tc.want)
			}
		})
	}

	// Verify repo_map missing falls through to matching repo-root directory.
	staleFallbackRoot := filepath.Join(base, "stale-root")
	staleFallbackRepo := filepath.Join(staleFallbackRoot, "stale")
	if err := os.MkdirAll(staleFallbackRepo, 0o700); err != nil {
		t.Fatalf("mkdir stale fallback: %v", err)
	}
	if got := resolveLocalRepoDir("stale", repoMap, []string{staleFallbackRoot}); got != staleFallbackRepo {
		t.Fatalf("resolveLocalRepoDir(stale fallback) = %q, want %q", got, staleFallbackRepo)
	}
}
