package cli_test

import (
	"bytes"
	"context"
	json "encoding/json/v2"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"sync"
	"testing"

	"google.golang.org/grpc"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/cli/hooks"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeLearningsHookServer struct {
	pb.UnimplementedKnowledgeServiceServer
	mu            sync.Mutex
	respRows      []store.Learning
	respResources []store.Resource
	onLearnings   func(*pb.ListLearningsRequest)
	onResources   func(*pb.ListResourcesRequest)
}

func (s *fakeLearningsHookServer) ListLearnings(_ context.Context, req *pb.ListLearningsRequest) (*pb.ListLearningsResponse, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.onLearnings != nil {
		s.onLearnings(req)
	}
	rows := make([]*pb.Learning, 0, len(s.respRows))
	for _, l := range s.respRows {
		rows = append(rows, &pb.Learning{
			Id:          l.ID,
			Project:     l.Project,
			Languages:   slices.Clone(l.Languages),
			Category:    learningCategoryToProto(l.Category),
			Title:       l.Title,
			Content:     l.Content,
			Evidence:    l.Evidence,
			Status:      learningStatusToProto(l.Status),
			SourceAgent: l.SourceAgent,
		})
	}
	return &pb.ListLearningsResponse{Learnings: rows}, nil
}

func (s *fakeLearningsHookServer) ListResources(_ context.Context, req *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.onResources != nil {
		s.onResources(req)
	}
	rows := make([]*pb.Resource, 0, len(s.respResources))
	for _, r := range s.respResources {
		rows = append(rows, &pb.Resource{
			Id:          r.ID,
			Project:     r.Project,
			Languages:   slices.Clone(r.Languages),
			Topics:      slices.Clone(r.Topics),
			Title:       r.Title,
			Url:         r.URL,
			WhenToRead:  r.WhenToRead,
			Notes:       r.Notes,
			SourceAgent: r.SourceAgent,
		})
	}
	return &pb.ListResourcesResponse{Resources: rows}, nil
}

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
	symlinkErr := os.Symlink(realGoRepo, symlinkRoot)
	if symlinkErr != nil && runtime.GOOS != "windows" {
		t.Fatalf("symlink repo: %v", symlinkErr)
	}

	largeNonLangRoot := t.TempDir()
	for i := range 1005 {
		if err := os.WriteFile(filepath.Join(largeNonLangRoot, fmt.Sprintf("f%04d.txt", i)), []byte("x"), 0o600); err != nil {
			t.Fatalf("write filler %d: %v", i, err)
		}
	}

	cases := []struct {
		name            string
		roots           []string
		want            []string
		requiresSymlink bool
	}{
		{
			name:  "large first root does not exhaust entry budget for second root",
			roots: []string{largeNonLangRoot, mkFiles(t, "Cargo.toml")},
			want:  []string{"rust"},
		},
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
			name:            "symlinked workspace root is traversed",
			roots:           []string{symlinkRoot},
			want:            []string{"go"},
			requiresSymlink: true,
		},
		{
			name:  "vendored minified js assets do not trigger javascript",
			roots: []string{mkFiles(t, "go.mod", "internal/webui/static/htmx.min.js")},
			want:  []string{"go"},
		},
		{
			name:  "makefile and gnumakefile detect shell",
			roots: []string{mkFiles(t, "Makefile"), mkFiles(t, "GNUmakefile")},
			want:  []string{"shell"},
		},
		{
			name:  "cmakelists detects c",
			roots: []string{mkFiles(t, "CMakeLists.txt")},
			want:  []string{"c"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if tc.requiresSymlink && symlinkErr != nil {
				t.Skipf("symlink unavailable on Windows: %v", symlinkErr)
			}
			got := hooks.DetectWorkspaceLanguages(tc.roots, homeDir)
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
	setTestHomeDir(t, home)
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

	var lastReq *pb.ListLearningsRequest
	fakeSrv := &fakeLearningsHookServer{}
	fakeSrv.onLearnings = func(req *pb.ListLearningsRequest) {
		lastReq = req
	}
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	if err := os.MkdirAll(cfgDir, 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	writeConfig := func(t *testing.T, grpcTarget string) {
		t.Helper()
		if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+grpcTarget+`","token":"secret-token"}`), 0o600); err != nil {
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
		checkReq        bool
		wantProject     string
		wantForbidProj  string
		wantIncludeGen  bool
		wantIncludeAgn  bool
		wantLanguages   []string
		wantLangsNone   bool
		wantLimit       int32
		wantExactOut    string
		wantAntigravity bool
		wantMsgContains []string
		wantOutContains []string
	}{
		{
			name:            "antigravity SessionStart injects systemMessage and passes detected languages",
			args:            []string{"learnings", "hook"},
			stdin:           `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `,"workspacePaths":[` + mustJSONQuote(t, goRepo) + `]}`,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantProject:     "krakozhia",
			wantIncludeGen:  true,
			wantIncludeAgn:  true,
			wantLanguages:   []string{"go"},
			wantLimit:       500,
			wantAntigravity: true,
			wantMsgContains: []string{"go-named-structs", "krakozhia-bump-image", "use-fish-shell", "krakozhia", "go"},
		},
		{
			name:            "antigravity SessionStart without cwd does not treat transcript logs folder as project",
			args:            []string{"learnings", "hook"},
			stdin:           `{"hookEventName":"SessionStart","transcriptPath":"/tmp/brain/conv-1/.system_generated/logs/transcript.jsonl"}`,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantForbidProj:  "logs",
			wantLangsNone:   true,
			wantLimit:       500,
			wantAntigravity: true,
			wantMsgContains: []string{"use-fish-shell"},
		},
		{
			name:            "claude SessionStart outputs plain markdown and uses languages=none when no languages detected",
			args:            []string{"learnings", "hook"},
			stdin:           `{"session_id":"s1","cwd":` + mustJSONQuote(t, docsRepo) + `}`,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantProject:     "notes-only",
			wantIncludeGen:  true,
			wantLangsNone:   true,
			wantOutContains: []string{"use-fish-shell", "notes-only"},
		},
		{
			name:            "claude SessionStart resolves cwd from transcript_path when cwd is omitted",
			args:            []string{"learnings", "hook"},
			stdin:           `{"session_id":"s2","transcript_path":` + mustJSONQuote(t, transcript) + `}`,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantProject:     "rapira",
			wantIncludeGen:  true,
			wantIncludeAgn:  true,
			wantLanguages:   []string{"rust"},
			wantOutContains: []string{"rapira"},
		},
		{
			name:            "home directory maps to project=general and languages=none",
			args:            []string{"learnings", "hook", "--format", "claude", "--dir", home},
			nilStdin:        true,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantProject:     "general",
			wantLangsNone:   true,
			wantOutContains: []string{"use-fish-shell"},
		},
		{
			name:            "dir override with explicit format works without reading stdin",
			args:            []string{"learnings", "hook", "--format", "text", "--dir", goRepo},
			nilStdin:        true,
			serverURL:       target,
			rows:            defaultLearnings,
			checkReq:        true,
			wantProject:     "krakozhia",
			wantIncludeGen:  true,
			wantIncludeAgn:  true,
			wantLanguages:   []string{"go"},
			wantOutContains: []string{"go-named-structs"},
		},
		{
			name:           "antigravity hook returns empty json object when server returns no learnings",
			args:           []string{"learnings", "hook", "--format", "antigravity", "--dir", goRepo},
			nilStdin:       true,
			serverURL:      target,
			rows:           []store.Learning{},
			checkReq:       true,
			wantProject:    "krakozhia",
			wantIncludeGen: true,
			wantIncludeAgn: true,
			wantLanguages:  []string{"go"},
			wantExactOut:   "{}",
		},
		{
			name:         "antigravity hook fails open with empty json object when server is unreachable",
			args:         []string{"learnings", "hook", "--format", "antigravity"},
			stdin:        `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, goRepo) + `}`,
			serverURL:    "grpc://127.0.0.1:1",
			wantExactOut: "{}",
		},
		{
			name:         "claude hook fails open with empty stdout when server is unreachable",
			args:         []string{"learnings", "hook", "--format", "claude"},
			stdin:        `{"session_id":"s3","cwd":` + mustJSONQuote(t, goRepo) + `}`,
			serverURL:    "grpc://127.0.0.1:1",
			wantExactOut: "",
		},
		{
			name:      "text format returns error when server is unreachable",
			args:      []string{"learnings", "hook", "--format", "text", "--dir", goRepo},
			nilStdin:  true,
			serverURL: "grpc://127.0.0.1:1",
			wantErr:   true,
		},
		{
			name:      "invalid format flag returns error",
			args:      []string{"learnings", "hook", "--format", "unknown"},
			stdin:     `{}`,
			serverURL: target,
			wantErr:   true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Setenv("KRAKOZHIA_STATE_DIR", t.TempDir())
			lastReq = nil
			fakeSrv.mu.Lock()
			fakeSrv.respRows = tc.rows
			fakeSrv.mu.Unlock()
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
			if tc.checkReq {
				if lastReq == nil {
					t.Fatal("expected ListLearnings call, got nil")
				}
				if tc.wantProject != "" && lastReq.GetProject() != tc.wantProject {
					t.Fatalf("Project = %q, want %q", lastReq.GetProject(), tc.wantProject)
				}
				if tc.wantForbidProj != "" && lastReq.GetProject() == tc.wantForbidProj {
					t.Fatalf("Project unexpectedly = %q", lastReq.GetProject())
				}
				if lastReq.GetIncludeGeneral() != tc.wantIncludeGen || lastReq.GetIncludeAgnostic() != tc.wantIncludeAgn {
					t.Fatalf("IncludeGeneral=%v IncludeAgnostic=%v, want %v/%v (req=%+v)", lastReq.GetIncludeGeneral(), lastReq.GetIncludeAgnostic(), tc.wantIncludeGen, tc.wantIncludeAgn, lastReq)
				}
				if lastReq.GetAllStatuses() || lastReq.GetStatus() != pb.LearningStatus_LEARNING_STATUS_ACTIVE {
					t.Fatalf("expected active status filter, got all=%v status=%v", lastReq.GetAllStatuses(), lastReq.GetStatus())
				}
				if lastReq.GetLanguagesNone() != tc.wantLangsNone || !slices.Equal(lastReq.GetLanguages(), tc.wantLanguages) {
					t.Fatalf("languages mismatch: none=%v langs=%v, want none=%v langs=%v", lastReq.GetLanguagesNone(), lastReq.GetLanguages(), tc.wantLangsNone, tc.wantLanguages)
				}
				if tc.wantLimit > 0 && lastReq.GetLimit() != tc.wantLimit {
					t.Fatalf("Limit = %d, want %d", lastReq.GetLimit(), tc.wantLimit)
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

	t.Run("antigravity SessionStart with transcriptPath only does not leak process cwd", func(t *testing.T) {
		t.Chdir(goRepo)
		t.Setenv("KRAKOZHIA_STATE_DIR", t.TempDir())
		lastReq = nil
		fakeSrv.mu.Lock()
		fakeSrv.respRows = defaultLearnings
		fakeSrv.mu.Unlock()
		writeConfig(t, target)

		in := `{"hookEventName":"SessionStart","transcriptPath":"/tmp/brain/conv-2/.system_generated/logs/transcript.jsonl"}`
		var out, errBuf bytes.Buffer
		if err := cli.Run([]string{"learnings", "hook"}, strings.NewReader(in), &out, &errBuf); err != nil {
			t.Fatalf("learnings hook err: %v", err)
		}
		if lastReq == nil {
			t.Fatal("expected ListLearnings call, got nil")
		}
		if lastReq.GetProject() == "krakozhia" || slices.Contains(lastReq.GetLanguages(), "go") {
			t.Fatalf("request %+v leaked process cwd instead of using general/none", lastReq)
		}
		if lastReq.GetProject() != "general" || !lastReq.GetLanguagesNone() || len(lastReq.GetLanguages()) != 0 {
			t.Fatalf("request %+v missing project=general and languages_none=true", lastReq)
		}
	})
}

func TestLearningsHookFallbackCache(t *testing.T) {
	defaultLearnings := []store.Learning{
		{
			ID:        "go-named-structs",
			Category:  "engineering",
			Languages: []string{"go"},
			Title:     "Return named structs",
			Content:   "Return a named struct instead of opaque callbacks.",
			Status:    "active",
		},
	}

	fakeSrv := &fakeLearningsHookServer{}
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	cases := []struct {
		name            string
		format          string
		seedRows        []store.Learning
		secondSeedRows  []store.Learning
		runSecondSeed   bool
		wantErr         bool
		wantAntigravity bool
		wantContains    []string
		wantExactOut    string
	}{
		{
			name:            "antigravity serves cached learnings when server becomes unreachable",
			format:          "antigravity",
			seedRows:        defaultLearnings,
			wantAntigravity: true,
			wantContains:    []string{"go-named-structs", "krakozhia"},
		},
		{
			name:         "claude serves cached learnings when server becomes unreachable",
			format:       "claude",
			seedRows:     defaultLearnings,
			wantContains: []string{"go-named-structs", "krakozhia"},
		},
		{
			name:           "empty server response clears stale cached learnings",
			format:         "antigravity",
			seedRows:       defaultLearnings,
			runSecondSeed:  true,
			secondSeedRows: []store.Learning{},
			wantExactOut:   "{}",
		},
		{
			name:     "text format still returns error when server is unreachable with warm cache",
			format:   "text",
			seedRows: defaultLearnings,
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			stateDir := t.TempDir()
			cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
			if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
				t.Fatalf("mkdir config: %v", err)
			}
			setTestHomeDir(t, home)
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)

			goRepo := filepath.Join(home, "projects", "krakozhia")
			if err := os.MkdirAll(goRepo, 0o755); err != nil {
				t.Fatalf("mkdir repo: %v", err)
			}
			if err := os.WriteFile(filepath.Join(goRepo, "go.mod"), []byte("module example\n"), 0o600); err != nil {
				t.Fatalf("write go.mod: %v", err)
			}

			writeCfg := func(grpcTarget string) {
				t.Helper()
				if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+grpcTarget+`","token":"secret-token"}`), 0o600); err != nil {
					t.Fatalf("write config: %v", err)
				}
			}

			// Warm cache against live server.
			writeCfg(target)
			fakeSrv.mu.Lock()
			fakeSrv.respRows = tc.seedRows
			fakeSrv.mu.Unlock()
			var seedOut, seedErr bytes.Buffer
			if err := cli.Run([]string{"learnings", "hook", "--format", tc.format, "--dir", goRepo}, nil, &seedOut, &seedErr); err != nil {
				t.Fatalf("seed hook: %v", err)
			}
			if tc.runSecondSeed {
				fakeSrv.mu.Lock()
				fakeSrv.respRows = tc.secondSeedRows
				fakeSrv.mu.Unlock()
				seedOut.Reset()
				if err := cli.Run([]string{"learnings", "hook", "--format", tc.format, "--dir", goRepo}, nil, &seedOut, &seedErr); err != nil {
					t.Fatalf("second seed hook: %v", err)
				}
			}

			// Simulate unreachable server.
			writeCfg("grpc://127.0.0.1:1")
			var out, errBuf bytes.Buffer
			err := cli.Run([]string{"learnings", "hook", "--format", tc.format, "--dir", goRepo}, nil, &out, &errBuf)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error, got nil (out=%q)", out.String())
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error: %v", err)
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
					t.Fatalf("unmarshal output %q: %v", out.String(), err)
				}
				if len(payload.InjectSteps) != 1 || payload.InjectSteps[0].SystemMessage == nil {
					t.Fatalf("expected 1 injected systemMessage from cache, got %+v", payload)
				}
				msg := payload.InjectSteps[0].SystemMessage.SystemMessage
				for _, want := range tc.wantContains {
					if !strings.Contains(msg, want) {
						t.Fatalf("cached systemMessage missing %q:\n%s", want, msg)
					}
				}
				return
			}
			if len(tc.wantContains) > 0 {
				for _, want := range tc.wantContains {
					if !strings.Contains(out.String(), want) {
						t.Fatalf("cached output missing %q:\n%s", want, out.String())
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

func TestLearningsHookPreInvocationCompaction(t *testing.T) {
	learnings := []store.Learning{
		{
			ID:       "use-fish-shell",
			Category: "style",
			Title:    "Use fish syntax",
			Content:  "Write pasted commands in fish syntax.",
			Status:   "active",
		},
	}

	var requests int
	fakeSrv := &fakeLearningsHookServer{
		respRows: learnings,
		onLearnings: func(_ *pb.ListLearningsRequest) {
			requests++
		},
	}
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	largePadding := strings.Repeat("x", 96*1024)
	largeUserLine := `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"` + largePadding + `"}` + "\n"
	checkpointLine := `{"step_index":1,"source":"SYSTEM","type":"CHECKPOINT","content":"# Resuming from a compaction"}` + "\n"
	checkpoint2Line := `{"step_index":3,"source":"SYSTEM","type":"CHECKPOINT","content":"# Resuming from a compaction"}` + "\n"
	injectedLine := `{"step_index":2,"source":"SYSTEM_SDK","type":"SYSTEM_MESSAGE","content":"Active krakozhia learnings loaded for project ` + "`krakozhia`" + `."}` + "\n"
	normalLine := `{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Working on it."}` + "\n"
	mentionCheckpointLine := `{"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"Explain how CHECKPOINT steps work."}` + "\n"

	cases := []struct {
		name               string
		initialContent     string
		appendAfter1       string
		rewriteAfter1      string
		appendAfter2       string
		offlineOnCall2     bool
		coldOfflineOnCall2 bool
		passDirFlag        bool
		wantInject1        bool
		wantInject2        bool
		wantInject3        bool
		wantRequests       int
	}{
		{
			name:           "no checkpoint skips injection with zero server calls",
			initialContent: normalLine,
			appendAfter1:   mentionCheckpointLine,
			wantInject1:    false,
			wantInject2:    false,
			wantRequests:   0,
		},
		{
			name:           "checkpoint after large line injects once and not again on subsequent turn",
			initialContent: largeUserLine,
			appendAfter1:   checkpointLine,
			appendAfter2:   injectedLine + normalLine,
			wantInject1:    false,
			wantInject2:    true,
			wantInject3:    false,
			wantRequests:   1,
		},
		{
			name:           "second checkpoint re-injects again",
			initialContent: normalLine + checkpointLine,
			appendAfter1:   injectedLine + checkpoint2Line,
			wantInject1:    true,
			wantInject2:    true,
			wantRequests:   2,
		},
		{
			name:           "checkpoint already followed by learnings does not re-inject",
			initialContent: checkpointLine + injectedLine + normalLine,
			wantInject1:    false,
			wantRequests:   0,
		},
		{
			name:           "partial trailing checkpoint line waits until newline completes",
			initialContent: `{"step_index":1,"source":"SYSTEM","type":"CHECKPOINT"`,
			appendAfter1:   `,"content":"# Resuming"}` + "\n",
			wantInject1:    false,
			wantInject2:    true,
			wantRequests:   1,
		},
		{
			name:           "compaction serves fallback cache when server is offline",
			initialContent: normalLine,
			appendAfter1:   checkpointLine,
			offlineOnCall2: true,
			wantInject1:    false,
			wantInject2:    true,
			wantRequests:   1, // 1 request from initial SessionStart cache warm
		},
		{
			name:               "cold offline compaction advances cursor so later turn does not retry old checkpoint",
			initialContent:     normalLine,
			appendAfter1:       checkpointLine,
			appendAfter2:       normalLine,
			coldOfflineOnCall2: true,
			wantInject1:        false,
			wantInject2:        false,
			wantInject3:        false,
			wantRequests:       0,
		},
		{
			name:           "truncated transcript resets cursor and detects new checkpoint",
			initialContent: largeUserLine,
			rewriteAfter1:  checkpointLine,
			wantInject1:    false,
			wantInject2:    true,
			wantRequests:   1,
		},
		{
			name:           "dir flag with piped antigravity PreInvocation stdin still detects checkpoint",
			initialContent: normalLine,
			appendAfter1:   checkpointLine,
			passDirFlag:    true,
			wantInject1:    false,
			wantInject2:    true,
			wantRequests:   1,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			requests = 0
			home := t.TempDir()
			stateDir := t.TempDir()
			cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
			if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
				t.Fatalf("mkdir config: %v", err)
			}
			setTestHomeDir(t, home)
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)

			repo := filepath.Join(home, "projects", "krakozhia")
			if err := os.MkdirAll(repo, 0o755); err != nil {
				t.Fatalf("mkdir repo: %v", err)
			}
			if err := os.WriteFile(filepath.Join(repo, "go.mod"), []byte("module example\n"), 0o600); err != nil {
				t.Fatalf("write go.mod: %v", err)
			}

			writeCfg := func(grpcTarget string) {
				t.Helper()
				if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+grpcTarget+`","token":"secret-token"}`), 0o600); err != nil {
					t.Fatalf("write config: %v", err)
				}
			}
			writeCfg(target)

			transcriptPath := filepath.Join(t.TempDir(), "transcript.jsonl")
			if err := os.WriteFile(transcriptPath, []byte(tc.initialContent), 0o600); err != nil {
				t.Fatalf("write transcript: %v", err)
			}

			if tc.offlineOnCall2 {
				// Seed fallback cache via SessionStart before compaction happens offline.
				var seedOut, seedErr bytes.Buffer
				seedIn := `{"hookEventName":"SessionStart","conversationId":"conv-1","cwd":` + mustJSONQuote(t, repo) + `,"transcriptPath":` + mustJSONQuote(t, transcriptPath) + `}`
				if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, strings.NewReader(seedIn), &seedOut, &seedErr); err != nil {
					t.Fatalf("seed SessionStart: %v", err)
				}
			}

			runPre := func(step int, wantInject bool) {
				t.Helper()
				args := []string{"learnings", "hook", "--format", "antigravity"}
				if tc.passDirFlag {
					args = append(args, "--dir", repo)
				}
				stdin := `{"hookEventName":"PreInvocation","conversationId":"conv-1","cwd":` + mustJSONQuote(t, repo) + `,"workspacePaths":[` + mustJSONQuote(t, repo) + `],"transcriptPath":` + mustJSONQuote(t, transcriptPath) + `}`
				var out, errBuf bytes.Buffer
				if err := cli.Run(args, strings.NewReader(stdin), &out, &errBuf); err != nil {
					t.Fatalf("PreInvocation step %d: %v", step, err)
				}
				var payload struct {
					InjectSteps []struct {
						SystemMessage *struct {
							SystemMessage string `json:"systemMessage"`
						} `json:"systemMessage"`
					} `json:"injectSteps"`
				}
				if err := json.Unmarshal(out.Bytes(), &payload); err != nil {
					t.Fatalf("step %d unmarshal %q: %v", step, out.String(), err)
				}
				gotInject := len(payload.InjectSteps) == 1 && payload.InjectSteps[0].SystemMessage != nil && strings.Contains(payload.InjectSteps[0].SystemMessage.SystemMessage, "use-fish-shell")
				if gotInject != wantInject {
					t.Fatalf("step %d injected=%v, want %v (out=%q)", step, gotInject, wantInject, out.String())
				}
			}

			appendTranscript := func(extra string) {
				t.Helper()
				f, err := os.OpenFile(transcriptPath, os.O_WRONLY|os.O_APPEND, 0o600)
				if err != nil {
					t.Fatalf("open transcript: %v", err)
				}
				if _, err := f.WriteString(extra); err != nil {
					_ = f.Close()
					t.Fatalf("append transcript: %v", err)
				}
				_ = f.Close()
			}

			runPre(1, tc.wantInject1)
			if tc.appendAfter1 != "" || tc.rewriteAfter1 != "" {
				if tc.rewriteAfter1 != "" {
					if err := os.WriteFile(transcriptPath, []byte(tc.rewriteAfter1), 0o600); err != nil {
						t.Fatalf("rewrite transcript: %v", err)
					}
				} else {
					appendTranscript(tc.appendAfter1)
				}
				if tc.offlineOnCall2 || tc.coldOfflineOnCall2 {
					writeCfg("grpc://127.0.0.1:1")
				}
				runPre(2, tc.wantInject2)
			}
			if tc.appendAfter2 != "" {
				appendTranscript(tc.appendAfter2)
				if tc.coldOfflineOnCall2 {
					writeCfg(target)
				}
				runPre(3, tc.wantInject3)
			}
			if requests != tc.wantRequests {
				t.Fatalf("server requests = %d, want %d", requests, tc.wantRequests)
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

func TestLearningsHookDeterministicIDOrder(t *testing.T) {
	home := t.TempDir()
	cfgDir := filepath.Join(home, ".config", "krakozhia")
	cfgPath := filepath.Join(cfgDir, "config.json")
	setTestHomeDir(t, home)
	t.Setenv("XDG_CONFIG_HOME", filepath.Join(home, ".config"))
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Chdir(t.TempDir())

	fakeSrv := &fakeLearningsHookServer{
		respRows: []store.Learning{
			{ID: "z-go-rule", Languages: []string{"go"}, Category: "engineering", Title: "Z Go", Content: "Z go rule.", Status: "active"},
			{ID: "a-go-rule", Languages: []string{"go"}, Category: "engineering", Title: "A Go", Content: "A go rule.", Status: "active"},
			{ID: "z-proj-rule", Project: "krakozhia", Category: "workflow", Title: "Z Proj", Content: "Z proj rule.", Status: "active"},
			{ID: "a-proj-rule", Project: "krakozhia", Category: "workflow", Title: "A Proj", Content: "A proj rule.", Status: "active"},
			{ID: "z-gen-rule", Category: "style", Title: "Z Gen", Content: "Z gen rule.", Status: "active"},
			{ID: "a-gen-rule", Category: "style", Title: "A Gen", Content: "A gen rule.", Status: "active"},
		},
		respResources: []store.Resource{
			{ID: "z-res", Title: "Z Res", URL: "https://example.com/z", WhenToRead: "When Z"},
			{ID: "a-res", Title: "A Res", URL: "https://example.com/a", WhenToRead: "When A"},
		},
	}
	target := startCLITestGRPC(t, "tok", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	if err := os.MkdirAll(cfgDir, 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+target+`","token":"tok"}`), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	repo := filepath.Join(home, "projects", "krakozhia")
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatalf("mkdir repo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(repo, "go.mod"), []byte("module example\n"), 0o600); err != nil {
		t.Fatalf("write go.mod: %v", err)
	}

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"learnings", "hook", "--format", "text", "--dir", repo}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings hook: %v", err)
	}
	got := out.String()
	for _, pair := range [][2]string{
		{"a-go-rule", "z-go-rule"},
		{"a-proj-rule", "z-proj-rule"},
		{"a-gen-rule", "z-gen-rule"},
		{"a-res", "z-res"},
	} {
		iA := strings.Index(got, pair[0])
		iZ := strings.Index(got, pair[1])
		if iA < 0 || iZ < 0 || iA > iZ {
			t.Fatalf("expected %s before %s for prompt-cache stability:\n%s", pair[0], pair[1], got)
		}
	}
}

func TestLearningsHookTracksChatID(t *testing.T) {
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, &fakeLearningsHookServer{})
	})

	cases := []struct {
		name        string
		format      string
		stdin       string
		unsetEnv    bool
		wantTracked string
	}{
		{
			name:        "session_start_prefers_root_conversation_id",
			format:      "antigravity",
			stdin:       `{"hookEventName":"SessionStart","conversationId":"sub-conv","rootConversationId":"root-conv"}`,
			wantTracked: "root-conv\n",
		},
		{
			name:        "pre_invocation_early_return_tracks_root_conversation_id",
			format:      "antigravity",
			stdin:       `{"hookEventName":"PreInvocation","conversationId":"subagent-123","rootConversationId":"root-conv"}`,
			wantTracked: "root-conv\n",
		},
		{
			name:        "fallback_to_conversation_id_without_root",
			format:      "antigravity",
			stdin:       `{"hookEventName":"SessionStart","conversationId":"conv-only"}`,
			wantTracked: "conv-only\n",
		},
		{
			name:        "fallback_to_claude_session_id",
			format:      "claude",
			stdin:       `{"session_id":"claude-sess-1"}`,
			wantTracked: "claude-sess-1\n",
		},
		{
			name:     "unset_track_env_does_not_write_file",
			format:   "antigravity",
			stdin:    `{"hookEventName":"SessionStart","rootConversationId":"root-conv"}`,
			unsetEnv: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			stateDir := t.TempDir()
			cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
			if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
				t.Fatalf("mkdir config: %v", err)
			}
			if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+target+`","token":"secret-token"}`), 0o600); err != nil {
				t.Fatalf("write config: %v", err)
			}
			setTestHomeDir(t, home)
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)

			trackPath := filepath.Join(t.TempDir(), "track.txt")
			if tc.unsetEnv {
				t.Setenv("KRAKOZHIA_TRACK_CHATS", "")
			} else {
				t.Setenv("KRAKOZHIA_TRACK_CHATS", trackPath)
			}

			var out, errBuf bytes.Buffer
			if err := cli.Run([]string{"learnings", "hook", "--format", tc.format, "--dir", home}, strings.NewReader(tc.stdin), &out, &errBuf); err != nil {
				t.Fatalf("learnings hook err = %v (stderr=%s)", err, errBuf.String())
			}

			got, readErr := os.ReadFile(trackPath)
			if tc.unsetEnv {
				if !os.IsNotExist(readErr) {
					t.Fatalf("expected no track file when unset, got err=%v content=%q", readErr, got)
				}
				return
			}
			if readErr != nil {
				t.Fatalf("read track file: %v", readErr)
			}
			if string(got) != tc.wantTracked {
				t.Fatalf("track file = %q, want %q", string(got), tc.wantTracked)
			}
		})
	}
}

func TestLearningsHookBudgetWarning(t *testing.T) {
	bigContent := strings.Repeat("x", 34<<10)
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, &fakeLearningsHookServer{
			respRows: []store.Learning{
				{ID: "big-rule", Category: "engineering", Title: "Big Rule", Content: bigContent, Status: "active"},
			},
		})
	})

	home := t.TempDir()
	stateDir := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+target+`","token":"secret-token"}`), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity", "--dir", home}, strings.NewReader(`{"hookEventName":"SessionStart"}`), &out, &errBuf); err != nil {
		t.Fatalf("learnings hook err = %v", err)
	}
	if !strings.Contains(errBuf.String(), "always-on budget") {
		t.Fatalf("expected budget warning on stderr, got %q", errBuf.String())
	}
	var payload map[string]any
	if err := json.Unmarshal(out.Bytes(), &payload); err != nil {
		t.Fatalf("stdout must remain valid JSON when budget warning fires: %v\nstdout=%q", err, out.String())
	}
}
