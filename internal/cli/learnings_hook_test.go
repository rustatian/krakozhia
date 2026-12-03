package cli_test

import (
	"bytes"
	json "encoding/json/v2"
	"io"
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
	cfgDir := filepath.Join(home, ".config", "krakozhia")
	cfgPath := filepath.Join(cfgDir, "config.json")
	t.Setenv("HOME", home)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, ".config"))
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Chdir(t.TempDir())

	defaultLearnings := []store.Learning{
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

	var (
		lastQuery string
		respRows  []store.Learning
	)
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/learnings" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		lastQuery = r.URL.RawQuery
		w.Header().Set("Content-Type", "application/json")
		raw, _ := json.Marshal(map[string]any{"learnings": respRows})
		_, _ = w.Write(raw)
	}))
	defer ts.Close()

	if err := os.MkdirAll(cfgDir, 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	writeConfig := func(t *testing.T, baseURL string) {
		t.Helper()
		if err := os.WriteFile(cfgPath, []byte(`{"url":"`+baseURL+`","token":"secret-token"}`), 0o600); err != nil {
			t.Fatalf("write config: %v", err)
		}
	}

	goRepo := filepath.Join(home, "projects", "krakozhia")
	if err := os.MkdirAll(goRepo, 0o755); err != nil {
		t.Fatalf("mkdir goRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(goRepo, "go.mod"), []byte("module example\n"), 0o600); err != nil {
		t.Fatalf("write go.mod: %v", err)
	}

	rustRepo := filepath.Join(home, "projects", "rapira")
	if err := os.MkdirAll(rustRepo, 0o755); err != nil {
		t.Fatalf("mkdir rustRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(rustRepo, "Cargo.toml"), []byte("[package]\n"), 0o600); err != nil {
		t.Fatalf("write Cargo.toml: %v", err)
	}

	docsRepo := filepath.Join(home, "projects", "notes-only")
	if err := os.MkdirAll(docsRepo, 0o755); err != nil {
		t.Fatalf("mkdir docsRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(docsRepo, "README.md"), []byte("# Notes\n"), 0o600); err != nil {
		t.Fatalf("write README: %v", err)
	}

	transcript := filepath.Join(t.TempDir(), "session.jsonl")
	if err := os.WriteFile(transcript, []byte(`{"cwd":`+mustJSONQuote(t, rustRepo)+`}`+"\n"), 0o600); err != nil {
		t.Fatalf("write transcript: %v", err)
	}

	cases := []struct {
		name            string
		args            []string
		stdin           string
		nilStdin        bool
		serverURL       string
		rows            []store.Learning
		wantErr         bool
		wantQueryParts  []string
		wantExactOut    string
		wantAntigravity bool
		wantMsgContains []string
		wantOutContains []string
	}{
		{
			name:            "antigravity SessionStart injects systemMessage and passes detected languages",
			args:            []string{"learnings", "hook"},
			stdin:           `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `,"workspacePaths":[` + mustJSONQuote(t, goRepo) + `]}`,
			serverURL:       ts.URL,
			rows:            defaultLearnings,
			wantQueryParts:  []string{"project=krakozhia", "include_general=true", "languages=go", "include_agnostic=true"},
			wantAntigravity: true,
			wantMsgContains: []string{"go-named-structs", "krakozhia-bump-image", "use-fish-shell", "krakozhia", "go"},
		},
		{
			name:            "claude SessionStart outputs plain markdown and uses languages=none when no languages detected",
			args:            []string{"learnings", "hook"},
			stdin:           `{"session_id":"s1","cwd":` + mustJSONQuote(t, docsRepo) + `}`,
			serverURL:       ts.URL,
			rows:            defaultLearnings,
			wantQueryParts:  []string{"project=notes-only", "languages=none"},
			wantOutContains: []string{"use-fish-shell", "notes-only"},
		},
		{
			name:            "claude SessionStart resolves cwd from transcript_path when cwd is omitted",
			args:            []string{"learnings", "hook"},
			stdin:           `{"session_id":"s2","transcript_path":` + mustJSONQuote(t, transcript) + `}`,
			serverURL:       ts.URL,
			rows:            defaultLearnings,
			wantQueryParts:  []string{"project=rapira", "languages=rust", "include_agnostic=true"},
			wantOutContains: []string{"rapira"},
		},
		{
			name:            "home directory maps to project=general and languages=none",
			args:            []string{"learnings", "hook", "--format", "claude", "--dir", home},
			nilStdin:        true,
			serverURL:       ts.URL,
			rows:            defaultLearnings,
			wantQueryParts:  []string{"project=general", "languages=none"},
			wantOutContains: []string{"use-fish-shell"},
		},
		{
			name:            "dir override with explicit format works without reading stdin",
			args:            []string{"learnings", "hook", "--format", "text", "--dir", goRepo},
			nilStdin:        true,
			serverURL:       ts.URL,
			rows:            defaultLearnings,
			wantQueryParts:  []string{"project=krakozhia", "languages=go"},
			wantOutContains: []string{"go-named-structs"},
		},
		{
			name:           "antigravity hook returns empty json object when server returns no learnings",
			args:           []string{"learnings", "hook", "--format", "antigravity", "--dir", goRepo},
			nilStdin:       true,
			serverURL:      ts.URL,
			rows:           []store.Learning{},
			wantQueryParts: []string{"project=krakozhia", "languages=go"},
			wantExactOut:   "{}",
		},
		{
			name:         "antigravity hook fails open with empty json object when server is unreachable",
			args:         []string{"learnings", "hook", "--format", "antigravity"},
			stdin:        `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `}`,
			serverURL:    "http://127.0.0.1:1",
			wantExactOut: "{}",
		},
		{
			name:         "claude hook fails open with empty stdout when server is unreachable",
			args:         []string{"learnings", "hook", "--format", "claude"},
			stdin:        `{"session_id":"s3","cwd":` + mustJSONQuote(t, goRepo) + `}`,
			serverURL:    "http://127.0.0.1:1",
			wantExactOut: "",
		},
		{
			name:      "text format returns error when server is unreachable",
			args:      []string{"learnings", "hook", "--format", "text", "--dir", goRepo},
			nilStdin:  true,
			serverURL: "http://127.0.0.1:1",
			wantErr:   true,
		},
		{
			name:      "invalid format flag returns error",
			args:      []string{"learnings", "hook", "--format", "unknown"},
			stdin:     `{}`,
			serverURL: ts.URL,
			wantErr:   true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			lastQuery = ""
			respRows = tc.rows
			writeConfig(t, tc.serverURL)

			var stdin io.Reader
			if !tc.nilStdin {
				stdin = strings.NewReader(tc.stdin)
			}
			var out, errBuf bytes.Buffer
			err := cli.Run(tc.args, stdin, &out, &errBuf)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got nil (out=%q)", out.String())
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
			}
			for _, part := range tc.wantQueryParts {
				if !strings.Contains(lastQuery, part) {
					t.Fatalf("query %q missing %q", lastQuery, part)
				}
			}
			if tc.wantAntigravity {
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
				for _, want := range tc.wantMsgContains {
					if !strings.Contains(msg, want) {
						t.Fatalf("systemMessage missing %q:\n%s", want, msg)
					}
				}
				return
			}
			if len(tc.wantOutContains) > 0 {
				if strings.HasPrefix(strings.TrimSpace(out.String()), "{") {
					t.Fatalf("plain output should not be json, got %q", out.String())
				}
				for _, want := range tc.wantOutContains {
					if !strings.Contains(out.String(), want) {
						t.Fatalf("output missing %q:\n%s", want, out.String())
					}
				}
				return
			}
			if got := strings.TrimSpace(out.String()); got != tc.wantExactOut {
				t.Fatalf("output = %q, want %q", got, tc.wantExactOut)
			}
		})
	}
}

func mustJSONQuote(t *testing.T, s string) string {
	t.Helper()
	b, err := json.Marshal(s)
	if err != nil {
		t.Fatalf("marshal string: %v", err)
	}
	return string(b)
}
