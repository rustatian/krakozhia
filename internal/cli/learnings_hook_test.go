package cli_test

import (
	"bytes"
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestDetectWorkspaceLanguages(t *testing.T) {
	t.Parallel()

	mkFiles := func(t *testing.T, relPaths ...string) string {
		t.Helper()
		root := t.TempDir()
		for _, rel := range relPaths {
			full := filepath.Join(root, rel)
			if strings.HasSuffix(rel, "/") {
				if err := os.MkdirAll(full, 0o755); err != nil {
					t.Fatalf("mkdir %s: %v", rel, err)
				}
				continue
			}
			if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
				t.Fatalf("mkdir parent %s: %v", rel, err)
			}
			if err := os.WriteFile(full, []byte("x"), 0o600); err != nil {
				t.Fatalf("write %s: %v", rel, err)
			}
		}
		return root
	}

	homeDir := mkFiles(t, "go.mod", "main.go")
	realGoRepo := mkFiles(t, "go.mod", "main.go")
	symlinkRoot := filepath.Join(t.TempDir(), "linked-repo")
	if err := os.Symlink(realGoRepo, symlinkRoot); err != nil {
		t.Fatalf("symlink repo: %v", err)
	}

	cases := []struct {
		name  string
		roots []string
		want  []string
	}{
		{
			name:  "nested polyglot repository detects go swift and terraform",
			roots: []string{mkFiles(t, "backend/go.mod", "backend/cmd/api/main.go", "ios/App.xcodeproj/", "infra/main.tf")},
			want:  []string{"go", "swift", "terraform"},
		},
		{
			name:  "rust c and php repository skips vendor target third-party and hidden dirs",
			roots: []string{mkFiles(t, "Cargo.toml", "crates/sapi/wrapper.c", "composer.json", "vendor/ignored.py", "target/ignored.js", "third-party/ignored.rb", ".superpowers/ignored.ts", ".git/ignored.sh")},
			want:  []string{"c", "php", "rust"},
		},
		{
			name:  "depth limit ignores files deeper than 3 levels",
			roots: []string{mkFiles(t, "go.mod", "a/b/c/d/too_deep.py")},
			want:  []string{"go"},
		},
		{
			name:  "pure markdown repository returns no languages",
			roots: []string{mkFiles(t, "README.md", "docs/guide.md")},
			want:  []string{},
		},
		{
			name:  "home directory itself is skipped",
			roots: []string{homeDir},
			want:  []string{},
		},
		{
			name:  "multiple workspace roots merge deduplicated languages",
			roots: []string{mkFiles(t, "go.mod"), mkFiles(t, "Dockerfile", "migrations/001.sql")},
			want:  []string{"docker", "go", "sql"},
		},
		{
			name:  "symlinked workspace root is traversed",
			roots: []string{symlinkRoot},
			want:  []string{"go"},
		},
		{
			name:  "vendored minified js assets do not trigger javascript",
			roots: []string{mkFiles(t, "go.mod", "internal/webui/static/htmx.min.js")},
			want:  []string{"go"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := cli.DetectWorkspaceLanguages(tc.roots, homeDir)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("DetectWorkspaceLanguages() = %v, want %v", got, tc.want)
			}
		})
	}
}

func TestLearningsHookCommand(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)

	var lastQuery string
	learningsResp := []store.Learning{
		{
			ID:        "go-named-structs",
			Category:  "engineering",
			Languages: []string{"go"},
			Title:     "Return named structs",
			Content:   "Return a named struct instead of opaque callbacks.",
			Status:    "active",
		},
		{
			ID:       "krakozhia-bump-image",
			Project:  "krakozhia",
			Category: "workflow",
			Title:    "Bump image",
			Content:  "Update infrastructure after pushing to main.",
			Status:   "active",
		},
		{
			ID:       "use-fish-shell",
			Category: "style",
			Title:    "Use fish syntax",
			Content:  "Write pasted commands in fish syntax.",
			Status:   "active",
		},
	}

	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/learnings" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		lastQuery = r.URL.RawQuery
		w.Header().Set("Content-Type", "application/json")
		raw, _ := json.Marshal(map[string]any{"learnings": learningsResp})
		_, _ = w.Write(raw)
	}))
	defer ts.Close()

	cfgDir := filepath.Join(home, ".config", "krakozhia")
	if err := os.MkdirAll(cfgDir, 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	if err := os.WriteFile(filepath.Join(cfgDir, "config.json"), []byte(`{"url":"`+ts.URL+`","token":"secret-token"}`), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}

	goRepo := filepath.Join(home, "projects", "krakozhia")
	if err := os.MkdirAll(goRepo, 0o755); err != nil {
		t.Fatalf("mkdir goRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(goRepo, "go.mod"), []byte("module example\n"), 0o600); err != nil {
		t.Fatalf("write go.mod: %v", err)
	}

	docsRepo := filepath.Join(home, "projects", "notes-only")
	if err := os.MkdirAll(docsRepo, 0o755); err != nil {
		t.Fatalf("mkdir docsRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(docsRepo, "README.md"), []byte("# Notes\n"), 0o600); err != nil {
		t.Fatalf("write README: %v", err)
	}

	t.Run("antigravity SessionStart injects systemMessage and passes detected languages", func(t *testing.T) {
		lastQuery = ""
		stdin := strings.NewReader(`{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `,"workspacePaths":[` + mustJSONQuote(t, goRepo) + `]}`)
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook"}, stdin, &out, &errBuf); err != nil {
			t.Fatalf("learnings hook (antigravity): %v", err)
		}
		if !strings.Contains(lastQuery, "project=krakozhia") ||
			!strings.Contains(lastQuery, "include_general=true") ||
			!strings.Contains(lastQuery, "languages=go") ||
			!strings.Contains(lastQuery, "include_agnostic=true") {
			t.Fatalf("unexpected query: %q", lastQuery)
		}
		var payload struct {
			InjectSteps []struct {
				SystemMessage *struct {
					SystemMessage string `json:"systemMessage"`
				} `json:"systemMessage"`
			} `json:"injectSteps"`
		}
		if err := json.Unmarshal(out.Bytes(), &payload); err != nil {
			t.Fatalf("unmarshal antigravity output %q: %v", out.String(), err)
		}
		if len(payload.InjectSteps) != 1 || payload.InjectSteps[0].SystemMessage == nil {
			t.Fatalf("unexpected injectSteps: %+v", payload)
		}
		msg := payload.InjectSteps[0].SystemMessage.SystemMessage
		for _, want := range []string{"go-named-structs", "krakozhia-bump-image", "use-fish-shell", "krakozhia", "go"} {
			if !strings.Contains(msg, want) {
				t.Fatalf("systemMessage missing %q:\n%s", want, msg)
			}
		}
	})

	t.Run("claude SessionStart outputs plain markdown and uses languages=none when no languages detected", func(t *testing.T) {
		lastQuery = ""
		stdin := strings.NewReader(`{"session_id":"s1","cwd":` + mustJSONQuote(t, docsRepo) + `}`)
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook"}, stdin, &out, &errBuf); err != nil {
			t.Fatalf("learnings hook (claude): %v", err)
		}
		if !strings.Contains(lastQuery, "project=notes-only") || !strings.Contains(lastQuery, "languages=none") {
			t.Fatalf("unexpected query for language-less repo: %q", lastQuery)
		}
		if strings.HasPrefix(strings.TrimSpace(out.String()), "{") {
			t.Fatalf("claude output should be plain markdown, got %q", out.String())
		}
		if !strings.Contains(out.String(), "use-fish-shell") {
			t.Fatalf("claude output missing expected learning:\n%s", out.String())
		}
	})

	t.Run("claude SessionStart resolves cwd from transcript_path when cwd is omitted", func(t *testing.T) {
		lastQuery = ""
		rustRepo := filepath.Join(home, "projects", "rapira")
		if err := os.MkdirAll(rustRepo, 0o755); err != nil {
			t.Fatalf("mkdir rustRepo: %v", err)
		}
		if err := os.WriteFile(filepath.Join(rustRepo, "Cargo.toml"), []byte("[package]\n"), 0o600); err != nil {
			t.Fatalf("write Cargo.toml: %v", err)
		}
		transcript := filepath.Join(t.TempDir(), "session.jsonl")
		if err := os.WriteFile(transcript, []byte(`{"cwd":`+mustJSONQuote(t, rustRepo)+`}`+"\n"), 0o600); err != nil {
			t.Fatalf("write transcript: %v", err)
		}
		stdin := strings.NewReader(`{"session_id":"s2","transcript_path":` + mustJSONQuote(t, transcript) + `}`)
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook"}, stdin, &out, &errBuf); err != nil {
			t.Fatalf("learnings hook (transcript cwd): %v", err)
		}
		if !strings.Contains(lastQuery, "project=rapira") || !strings.Contains(lastQuery, "languages=rust") {
			t.Fatalf("unexpected query from transcript_path: %q", lastQuery)
		}
	})

	t.Run("antigravity hook fails open with empty json object when server is unreachable", func(t *testing.T) {
		if err := os.WriteFile(filepath.Join(cfgDir, "config.json"), []byte(`{"url":"http://127.0.0.1:1","token":"secret-token"}`), 0o600); err != nil {
			t.Fatalf("write unreachable config: %v", err)
		}
		stdin := strings.NewReader(`{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `}`)
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, stdin, &out, &errBuf); err != nil {
			t.Fatalf("expected fail-open exit nil, got %v", err)
		}
		if strings.TrimSpace(out.String()) != "{}" {
			t.Fatalf("fail-open output = %q, want {}", out.String())
		}
	})

	t.Run("invalid format flag returns error", func(t *testing.T) {
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook", "--format", "unknown"}, strings.NewReader(`{}`), &out, &errBuf); err == nil {
			t.Fatalf("expected error for invalid --format")
		}
	})
}

func mustJSONQuote(t *testing.T, s string) string {
	t.Helper()
	b, err := json.Marshal(s)
	if err != nil {
		t.Fatalf("marshal string: %v", err)
	}
	return string(b)
}
