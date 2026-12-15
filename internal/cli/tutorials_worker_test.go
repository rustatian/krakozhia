package cli

import (
	"bytes"
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestRepoMapFlagSet(t *testing.T) {
	t.Parallel()

	krakozhiaDir := filepath.Join(t.TempDir(), "krakozhia")
	rapiraDir := filepath.Join(t.TempDir(), "rapira")

	cases := []struct {
		name    string
		inputs  []string
		want    map[string]string
		wantErr string
	}{
		{
			name:   "valid_single_and_multiple_clean",
			inputs: []string{"krakozhia=" + krakozhiaDir, "rapira=" + rapiraDir + "//"},
			want: map[string]string{
				"krakozhia": krakozhiaDir,
				"rapira":    rapiraDir,
			},
		},
		{
			name:    "missing_equals",
			inputs:  []string{"krakozhia"},
			wantErr: "expected project=/abs/path",
		},
		{
			name:    "relative_path_rejected",
			inputs:  []string{"krakozhia=relative/dir"},
			wantErr: "must be an absolute path",
		},
		{
			name:    "invalid_project_rejected",
			inputs:  []string{"bad/project=/tmp/dir"},
			wantErr: "invalid --repo-map project",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var flagVal repoMapFlag
			var err error
			for _, in := range tc.inputs {
				err = flagVal.Set(in)
				if err != nil {
					break
				}
			}
			if tc.wantErr != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErr) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErr)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected err: %v", err)
			}
			if len(flagVal) != len(tc.want) {
				t.Fatalf("len = %d, want %d", len(flagVal), len(tc.want))
			}
			for k, wantV := range tc.want {
				if flagVal[k] != wantV {
					t.Fatalf("flagVal[%q] = %q, want %q", k, flagVal[k], wantV)
				}
			}
		})
	}
}

func TestValidateWorkerConfig(t *testing.T) {
	t.Parallel()

	spacedDir := filepath.Join(t.TempDir(), "Program Files", "Agent")
	if err := os.MkdirAll(spacedDir, 0o755); err != nil {
		t.Fatalf("mkdir spacedDir: %v", err)
	}
	spacedBin := filepath.Join(spacedDir, "claude.exe")
	if err := os.WriteFile(spacedBin, []byte("stub"), 0o700); err != nil {
		t.Fatalf("write stub binary: %v", err)
	}

	cases := []struct {
		name     string
		agentCmd string
		wantErr  string
	}{
		{
			name:     "accepts_executable_path_with_spaces",
			agentCmd: spacedBin,
		},
		{
			name:     "rejects_command_string_with_flags",
			agentCmd: "claude --dangerously-skip-permissions",
			wantErr:  "agent-cmd must be a single executable name or path",
		},
		{
			name:     "rejects_missing_executable",
			agentCmd: "krakozhia-missing-agent-binary",
			wantErr:  "not found",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			cfg := workerConfig{
				WorkerID:   "w-1",
				AgentCmd:   tc.agentCmd,
				Heartbeat:  time.Second,
				StaleAfter: time.Minute,
				JobTimeout: time.Minute,
			}
			err := validateWorkerConfig(&cfg)
			if tc.wantErr != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErr) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErr)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected err: %v", err)
			}
			if cfg.AgentCmd != spacedBin {
				t.Fatalf("AgentCmd = %q, want %q", cfg.AgentCmd, spacedBin)
			}
		})
	}
}

func TestSafeWriteUnderRoot(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		relPath string
		wantErr bool
	}{
		{name: "valid_root_file", relPath: "main.go"},
		{name: "valid_nested_file", relPath: "internal/pkg/store.go"},
		{name: "reject_parent_escape", relPath: "../secret.txt", wantErr: true},
		{name: "reject_nested_escape", relPath: "a/../../secret.txt", wantErr: true},
		{name: "reject_absolute_path", relPath: "/etc/passwd", wantErr: true},
		{name: "reject_backslash", relPath: `a\b.go`, wantErr: true},
		{name: "reject_nul_byte", relPath: "a\x00b.go", wantErr: true},
		{name: "reject_empty_path", relPath: "", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			root := t.TempDir()
			err := safeWriteUnderRoot(root, tc.relPath, []byte("ok"), 0o600)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error for %q, got nil", tc.relPath)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error for %q: %v", tc.relPath, err)
			}
			got, readErr := os.ReadFile(filepath.Join(root, filepath.FromSlash(tc.relPath)))
			if readErr != nil || string(got) != "ok" {
				t.Fatalf("read back = %q, %v", got, readErr)
			}
		})
	}
}

func TestBuildAgentArgs(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		agentBin   string
		repoMapDir string
		resumeID   string
		wantPrefix []string
		wantInArgs []string
		omitArgs   []string
	}{
		{
			name:       "agy_fresh_with_repo_map",
			agentBin:   "/home/valery/.local/bin/agy",
			repoMapDir: "/src/proj",
			wantPrefix: []string{"-p", "do work", "--output-format", "json", "--mode", "auto", "--add-dir", "/tmp/ref"},
			wantInArgs: []string{"/src/proj"},
			omitArgs:   []string{"-r"},
		},
		{
			name:       "agy_resume_custom_binary",
			agentBin:   "/tmp/fake-agent",
			resumeID:   "conv-99",
			wantPrefix: []string{"-p", "do work", "--output-format", "json", "--mode", "auto", "--add-dir", "/tmp/ref", "-r", "conv-99"},
		},
		{
			name:       "claude_resume",
			agentBin:   "claude",
			resumeID:   "sess-42",
			wantPrefix: []string{"-p", "do work", "--output-format", "json", "--permission-mode", "auto", "--add-dir", "/tmp/ref", "--resume", "sess-42"},
		},
		{
			name:       "claude_windows_exe",
			agentBin:   `C:\Users\dev\.local\bin\Claude.EXE`,
			wantPrefix: []string{"-p", "do work", "--output-format", "json", "--permission-mode", "auto", "--add-dir", "/tmp/ref"},
			omitArgs:   []string{"--mode"},
		},
		{
			name:       "codex_windows_cmd",
			agentBin:   `C:\npm\codex.cmd`,
			wantPrefix: []string{"exec", "--sandbox", "workspace-write", "--json", "-C", "/tmp/repo", "--add-dir", "/tmp/ref", "do work"},
			omitArgs:   []string{"--full-auto"},
		},
		{
			name:       "claude_windows_bat",
			agentBin:   `C:\tools\claude.bat`,
			wantPrefix: []string{"-p", "do work", "--output-format", "json", "--permission-mode", "auto", "--add-dir", "/tmp/ref"},
			omitArgs:   []string{"--mode"},
		},
		{
			name:       "codex_exec",
			agentBin:   "/usr/local/bin/codex",
			repoMapDir: "/tmp/local-repo",
			wantPrefix: []string{"exec", "--sandbox", "workspace-write", "--json", "-C", "/tmp/repo", "--add-dir", "/tmp/ref", "--add-dir", "/tmp/local-repo", "do work"},
			omitArgs:   []string{"--full-auto"},
		},
		{
			name:       "codex_resume",
			agentBin:   "codex",
			resumeID:   "sess-99",
			wantPrefix: []string{"exec", "resume", "--json", "sess-99", "do work"},
			omitArgs:   []string{"--full-auto", "--sandbox", "--add-dir"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			args := buildAgentArgs(tc.agentBin, "do work", "/tmp/repo", "/tmp/ref", tc.repoMapDir, tc.resumeID)
			if len(args) < len(tc.wantPrefix) {
				t.Fatalf("args = %v, shorter than prefix %v", args, tc.wantPrefix)
			}
			for i, p := range tc.wantPrefix {
				if args[i] != p {
					t.Fatalf("args[%d] = %q, want %q (all=%v)", i, args[i], p, args)
				}
			}
			for _, want := range tc.wantInArgs {
				if !slices.Contains(args, want) {
					t.Fatalf("expected %q in %v", want, args)
				}
			}
			for _, omit := range tc.omitArgs {
				if slices.Contains(args, omit) {
					t.Fatalf("did not expect %q in %v", omit, args)
				}
			}
		})
	}
}

func TestExtractConversationID(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		raw  string
		want string
	}{
		{name: "snake_case_json", raw: `{"conversation_id":"c-1"}`, want: "c-1"},
		{name: "camel_case_json", raw: `{"conversationId":"c-2"}`, want: "c-2"},
		{name: "session_id_ndjson", raw: "{\"type\":\"log\"}\n{\"session_id\":\"s-3\"}\n", want: "s-3"},
		{name: "verbose_json_array", raw: `[{"type":"system","session_id":"s-4"},{"type":"result","session_id":"s-5"}]`, want: "s-5"},
		{name: "empty_or_non_json", raw: "plain text log output", want: ""},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := extractConversationID([]byte(tc.raw)); got != tc.want {
				t.Fatalf("got %q, want %q", got, tc.want)
			}
		})
	}
}

func fakeTestSecret() string {
	return "ghp_" + strings.Repeat("a", 36)
}

func TestFormatAgentErrorRedactsSecrets(t *testing.T) {
	t.Parallel()

	sec := fakeTestSecret()
	cases := []struct {
		name   string
		output string
		want   string
		forbid string
	}{
		{
			name:   "plain_error_excerpt",
			output: "build failed on step 1",
			want:   "invalid argument: build failed on step 1",
		},
		{
			name:   "secret_bearing_output_redacted",
			output: "Bearer " + sec + " leaked",
			want:   "[output redacted: matched secret rule]",
			forbid: sec,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := formatAgentError(os.ErrInvalid, tc.output)
			if !strings.Contains(got, tc.want) {
				t.Fatalf("got %q, want %q", got, tc.want)
			}
			if tc.forbid != "" && strings.Contains(got, tc.forbid) {
				t.Fatalf("got %q contains forbidden secret", got)
			}
		})
	}
}

func TestBuildPromptsAndMaterializeSecurity(t *testing.T) {
	t.Parallel()

	qaPrompt := buildTutorialQAPrompt(
		&store.TutorialDetail{
			Tutorial: store.Tutorial{ID: "tut_1", Title: "Mini"},
		},
		&store.TutorialCommentThread{
			Root: store.TutorialComment{ID: 77, StepIndex: 1, Side: store.TutorialCommentSideGeneral, Body: "How?"},
		},
		"/tmp/ref",
		"",
	)
	if !strings.Contains(qaPrompt, `comment_id=77`) || !strings.Contains(qaPrompt, `status="addressed"`) {
		t.Fatalf("Q&A prompt missing expected MCP parameter names: %s", qaPrompt)
	}
	if strings.Contains(qaPrompt, "parent_id=") || strings.Contains(qaPrompt, "set_parent_status=") {
		t.Fatalf("Q&A prompt still references obsolete MCP parameter names: %s", qaPrompt)
	}

	standalonePrompt := buildTutorialGenerationPrompt(
		&store.Tutorial{ID: "tut_2", Project: "mini", Title: "Standalone"},
		"/tmp/ref",
		"",
		"clm_standalone",
	)
	wantRequestPath := filepath.Join("/tmp/ref", "tutorial_request.json")
	if !strings.Contains(standalonePrompt, wantRequestPath) || strings.Contains(standalonePrompt, filepath.Join("review", "manifest.md")) || !strings.Contains(standalonePrompt, `claim_token="clm_standalone"`) {
		t.Fatalf("standalone prompt unexpected: %s", standalonePrompt)
	}

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/api/v1/reviews/rev_bad" {
			w.Header().Set("Content-Type", "application/json")
			_ = json.MarshalWrite(w, server.ReviewDetailResponse{
				ReviewDetail: store.ReviewDetail{
					Review: store.Review{ID: "rev_bad", Project: "mini"},
					Files:  []store.ReviewFile{{Path: "../review.json", ChangeType: store.FileChangeAdded, AfterContent: "x"}},
				},
			})
			return
		}
		http.NotFound(w, r)
	}))
	defer srv.Close()

	w := newTutorialWorker(NewClient(srv.URL, "tok"), &workerConfig{})
	if err := w.materializeReviewReference(t.Context(), t.TempDir(), "rev_bad"); err == nil {
		t.Fatal("expected traversal path rejection, got nil")
	}
}

func TestRunWorkerLoopLifecycles(t *testing.T) {
	t.Parallel()

	t.Run("generation_success_claims_materializes_and_saves_conv_id", func(t *testing.T) {
		t.Parallel()

		revID := "rev_123"
		tutID := "tut_gen_ok"

		var mu sync.Mutex
		tutStatus := store.TutorialStatusRequested
		savedConvID := ""
		var claims atomic.Int32
		var heartbeats atomic.Int32

		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/events":
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(": connected\n\nevent: tutorial.requested\ndata: {\"event\":\"tutorial.requested\",\"tutorial_id\":\"tut_gen_ok\",\"project\":\"krakozhia\",\"status\":\"requested\"}\n\n"))
				if f, ok := w.(http.Flusher); ok {
					f.Flush()
				}
				<-r.Context().Done()
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/claim":
				claims.Add(1)
				mu.Lock()
				tutStatus = store.TutorialStatusGenerating
				mu.Unlock()
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.ClaimTutorialResponse{
					Claimed:  true,
					Tutorial: store.Tutorial{ID: tutID, Project: "krakozhia", Status: store.TutorialStatusGenerating},
				})
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/heartbeat":
				heartbeats.Add(1)
				w.WriteHeader(http.StatusNoContent)
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/"+tutID:
				mu.Lock()
				curStatus := tutStatus
				curConv := savedConvID
				mu.Unlock()
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.TutorialDetailResponse{
					TutorialDetail: store.TutorialDetail{
						Tutorial: store.Tutorial{
							ID:                   tutID,
							ReviewID:             &revID,
							Project:              "krakozhia",
							Title:                "Mini VFS",
							FocusPrompt:          "Focus on inode locking",
							Status:               curStatus,
							SourceConversationID: curConv,
						},
					},
				})
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/reviews/"+revID:
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.ReviewDetailResponse{
					ReviewDetail: store.ReviewDetail{
						Review: store.Review{ID: revID, Project: "krakozhia", Title: "Add VFS", Branch: "feat/vfs", Status: store.ReviewStatusOpen},
						Files: []store.ReviewFile{
							{Path: "pkg/vfs.go", ChangeType: store.FileChangeAdded, AfterContent: "package vfs\n", UnifiedDiff: "+package vfs\n"},
						},
					},
				})
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/status":
				var req server.UpdateTutorialStatusRequest
				if err := json.UnmarshalRead(r.Body, &req); err != nil {
					http.Error(w, err.Error(), http.StatusBadRequest)
					return
				}
				mu.Lock()
				tutStatus = req.Status
				if req.SourceConversationID != "" {
					savedConvID = req.SourceConversationID
				}
				mu.Unlock()
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, store.Tutorial{ID: tutID, Status: req.Status, SourceConversationID: savedConvID})
			default:
				http.NotFound(w, r)
			}
		}))
		defer srv.Close()

		markerFile := filepath.Join(t.TempDir(), "saw-ref.txt")
		scriptPath := writeHelperAgentScript(t, map[string]string{
			"KRK_HELPER_MODE":   "gen_ok",
			"KRK_HELPER_MARKER": markerFile,
			"KRK_HELPER_URL":    srv.URL,
			"KRK_HELPER_TUT_ID": tutID,
		})

		cfg := workerConfig{
			WorkerID:        "test-worker-1",
			AgentCmd:        scriptPath,
			Heartbeat:       20 * time.Millisecond,
			StaleAfter:      time.Minute,
			JobTimeout:      10 * time.Second,
			Once:            true,
			OnceQuietWindow: 150 * time.Millisecond,
		}
		if err := runWorkerLoop(t.Context(), NewClient(srv.URL, "tok"), &cfg); err != nil {
			t.Fatalf("runWorkerLoop: %v", err)
		}
		if claims.Load() != 1 {
			t.Fatalf("claims = %d, want 1", claims.Load())
		}
		gotRef, err := os.ReadFile(markerFile)
		if err != nil || string(gotRef) != "package vfs\n" {
			t.Fatalf("materialized review file = %q, %v", gotRef, err)
		}
		mu.Lock()
		defer mu.Unlock()
		if tutStatus != store.TutorialStatusReady || savedConvID != "conv-gen-42" {
			t.Fatalf("final status=%q conv=%q", tutStatus, savedConvID)
		}
	})

	t.Run("generation_failure_reports_redacted_failed_status", func(t *testing.T) {
		t.Parallel()

		tutID := "tut_gen_fail"
		var mu sync.Mutex
		var gotReq server.UpdateTutorialStatusRequest

		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/events":
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(": connected\n\nevent: tutorial.requested\ndata: {\"event\":\"tutorial.requested\",\"tutorial_id\":\"tut_gen_fail\",\"project\":\"krakozhia\",\"status\":\"requested\"}\n\n"))
				if f, ok := w.(http.Flusher); ok {
					f.Flush()
				}
				<-r.Context().Done()
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/claim":
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.ClaimTutorialResponse{
					Claimed:  true,
					Tutorial: store.Tutorial{ID: tutID, Project: "krakozhia", Status: store.TutorialStatusGenerating},
				})
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/"+tutID:
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.TutorialDetailResponse{
					TutorialDetail: store.TutorialDetail{
						Tutorial: store.Tutorial{ID: tutID, Project: "krakozhia", Title: "Broken", Status: store.TutorialStatusGenerating},
					},
				})
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/status":
				var req server.UpdateTutorialStatusRequest
				_ = json.UnmarshalRead(r.Body, &req)
				mu.Lock()
				gotReq = req
				mu.Unlock()
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, store.Tutorial{ID: tutID, Status: req.Status})
			default:
				http.NotFound(w, r)
			}
		}))
		defer srv.Close()

		scriptPath := writeHelperAgentScript(t, map[string]string{
			"KRK_HELPER_MODE": "gen_fail",
		})
		cfg := workerConfig{
			WorkerID:        "test-worker-2",
			AgentCmd:        scriptPath,
			Heartbeat:       time.Second,
			StaleAfter:      time.Minute,
			JobTimeout:      10 * time.Second,
			Once:            true,
			OnceQuietWindow: 150 * time.Millisecond,
		}
		if err := runWorkerLoop(t.Context(), NewClient(srv.URL, "tok"), &cfg); err != nil {
			t.Fatalf("runWorkerLoop: %v", err)
		}
		mu.Lock()
		defer mu.Unlock()
		if gotReq.Status != store.TutorialStatusFailed {
			t.Fatalf("status = %q, want failed", gotReq.Status)
		}
		if strings.Contains(gotReq.ErrorMessage, fakeTestSecret()) || !strings.Contains(gotReq.ErrorMessage, "redacted") {
			t.Fatalf("unexpected error_message: %q", gotReq.ErrorMessage)
		}
	})

	t.Run("heartbeat_conflict_cancels_agent_and_skips_late_status_write", func(t *testing.T) {
		t.Parallel()

		tutID := "tut_lease_lost"
		var gotStaleQuery atomic.Value
		var statusWrites atomic.Int32
		var hbCalls atomic.Int32

		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/events":
				gotStaleQuery.Store(r.URL.Query().Get("stale_after_seconds"))
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(": connected\n\nevent: tutorial.requested\ndata: {\"event\":\"tutorial.requested\",\"tutorial_id\":\"tut_lease_lost\",\"project\":\"krakozhia\",\"status\":\"requested\"}\n\n"))
				if f, ok := w.(http.Flusher); ok {
					f.Flush()
				}
				<-r.Context().Done()
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/claim":
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.ClaimTutorialResponse{
					Claimed: true,
					Tutorial: store.Tutorial{
						ID:         tutID,
						Project:    "krakozhia",
						Status:     store.TutorialStatusGenerating,
						ClaimToken: "clm_old_a",
					},
				})
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/"+tutID:
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.TutorialDetailResponse{
					TutorialDetail: store.TutorialDetail{
						Tutorial: store.Tutorial{
							ID:         tutID,
							Project:    "krakozhia",
							Title:      "Lease Lost",
							Status:     store.TutorialStatusGenerating,
							ClaimToken: "clm_old_a",
						},
					},
				})
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/heartbeat":
				hbCalls.Add(1)
				w.Header().Set("Content-Type", "application/json")
				w.WriteHeader(http.StatusConflict)
				_, _ = w.Write([]byte(`{"error":"lease held by worker-b"}`))
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/status":
				statusWrites.Add(1)
				w.WriteHeader(http.StatusConflict)
			default:
				http.NotFound(w, r)
			}
		}))
		defer srv.Close()

		scriptPath := writeHelperAgentScript(t, map[string]string{
			"KRK_HELPER_MODE": "gen_sleep",
		})
		cfg := workerConfig{
			WorkerID:        "worker-a",
			AgentCmd:        scriptPath,
			Heartbeat:       30 * time.Millisecond,
			StaleAfter:      90 * time.Second,
			JobTimeout:      10 * time.Second,
			Once:            true,
			OnceQuietWindow: 150 * time.Millisecond,
		}
		start := time.Now()
		if err := runWorkerLoop(t.Context(), NewClient(srv.URL, "tok"), &cfg); err != nil {
			t.Fatalf("runWorkerLoop: %v", err)
		}
		if elapsed := time.Since(start); elapsed > 3*time.Second {
			t.Fatalf("worker did not cancel agent promptly after heartbeat conflict (%v)", elapsed)
		}
		if got := gotStaleQuery.Load(); got != "90" {
			t.Fatalf("stale_after_seconds query = %v, want \"90\"", got)
		}
		if hbCalls.Load() == 0 {
			t.Fatalf("expected heartbeat attempt")
		}
		if statusWrites.Load() != 0 {
			t.Fatalf("expected 0 late status writes after losing lease, got %d", statusWrites.Load())
		}
	})

	t.Run("qa_falls_back_from_expired_resume_and_materializes_repo", func(t *testing.T) {
		t.Parallel()

		tutID := "tut_qa_fallback"
		var updatedConv atomic.Value

		srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/events":
				w.Header().Set("Content-Type", "text/event-stream")
				_, _ = w.Write([]byte(": connected\n\nevent: tutorial.comment.created\ndata: {\"event\":\"tutorial.comment.created\",\"tutorial_id\":\"tut_qa_fallback\",\"step_index\":1,\"comment\":{\"id\":7,\"tutorial_id\":\"tut_qa_fallback\",\"step_index\":1,\"file_path\":\"cmd/main.go\",\"side\":\"file\",\"start_line\":1,\"end_line\":2,\"author\":\"human\",\"body\":\"Why this error?\",\"status\":\"open\",\"created_at\":\"2026-12-11T00:00:00Z\",\"updated_at\":\"2026-12-11T00:00:00Z\"},\"next_after_comment\":7}\n\n"))
				if f, ok := w.(http.Flusher); ok {
					f.Flush()
				}
				<-r.Context().Done()
			case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/"+tutID:
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, server.TutorialDetailResponse{
					TutorialDetail: store.TutorialDetail{
						Tutorial: store.Tutorial{
							ID:                   tutID,
							Project:              "krakozhia",
							Title:                "QA Tutorial",
							Status:               store.TutorialStatusReady,
							SourceConversationID: "expired-conv",
						},
						Files: []store.TutorialFile{
							{StepIndex: 1, Path: "cmd/main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc main() {}\n"},
						},
						Comments: []store.TutorialCommentThread{
							{
								Root: store.TutorialComment{
									ID:         7,
									TutorialID: tutID,
									StepIndex:  1,
									FilePath:   "cmd/main.go",
									Side:       store.TutorialCommentSideFile,
									StartLine:  1,
									EndLine:    2,
									Author:     store.CommentAuthorHuman,
									Body:       "Why this error?",
									Status:     store.CommentStatusOpen,
								},
							},
						},
					},
				})
			case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/"+tutID+"/status":
				var req server.UpdateTutorialStatusRequest
				_ = json.UnmarshalRead(r.Body, &req)
				updatedConv.Store(req.SourceConversationID)
				w.Header().Set("Content-Type", "application/json")
				_ = json.MarshalWrite(w, store.Tutorial{ID: tutID, Status: req.Status, SourceConversationID: req.SourceConversationID})
			default:
				http.NotFound(w, r)
			}
		}))
		defer srv.Close()

		invocationsLog := filepath.Join(t.TempDir(), "invocations.log")
		repoSeenFile := filepath.Join(t.TempDir(), "repo-main.go")
		scriptPath := writeHelperAgentScript(t, map[string]string{
			"KRK_HELPER_MODE":      "qa_fallback",
			"KRK_HELPER_LOG":       invocationsLog,
			"KRK_HELPER_REPO_SEEN": repoSeenFile,
		})

		cfg := workerConfig{
			WorkerID:        "test-worker-qa",
			AgentCmd:        scriptPath,
			Heartbeat:       time.Second,
			StaleAfter:      time.Minute,
			JobTimeout:      10 * time.Second,
			Once:            true,
			OnceQuietWindow: 150 * time.Millisecond,
		}
		if err := runWorkerLoop(t.Context(), NewClient(srv.URL, "tok"), &cfg); err != nil {
			t.Fatalf("runWorkerLoop: %v", err)
		}

		logBytes, err := os.ReadFile(invocationsLog)
		if err != nil {
			t.Fatalf("read log: %v", err)
		}
		lines := strings.Split(strings.TrimSpace(string(logBytes)), "\n")
		if len(lines) != 2 {
			t.Fatalf("got %d invocations, want 2: %q", len(lines), string(logBytes))
		}
		var firstArgs, secondArgs []string
		if err := json.Unmarshal([]byte(lines[0]), &firstArgs); err != nil {
			t.Fatalf("decode first invocation: %v", err)
		}
		if err := json.Unmarshal([]byte(lines[1]), &secondArgs); err != nil {
			t.Fatalf("decode second invocation: %v", err)
		}
		if !slices.Contains(firstArgs, "-r") || !slices.Contains(firstArgs, "expired-conv") {
			t.Fatalf("first invocation missing -r expired-conv: %v", firstArgs)
		}
		if slices.Contains(secondArgs, "-r") {
			t.Fatalf("second invocation should omit -r: %v", secondArgs)
		}
		gotRepo, err := os.ReadFile(repoSeenFile)
		if err != nil || !strings.Contains(string(gotRepo), "func main()") {
			t.Fatalf("repo file = %q, %v", gotRepo, err)
		}
		if updatedConv.Load() != "fresh-conv-88" {
			t.Fatalf("updated conv = %v, want fresh-conv-88", updatedConv.Load())
		}
	})
}

func TestWorkerHelperProcess(t *testing.T) {
	mode := os.Getenv("KRK_HELPER_MODE")
	if mode == "" {
		return
	}
	idx := slices.Index(os.Args, "--")
	var agentArgs []string
	if idx >= 0 && idx+1 < len(os.Args) {
		agentArgs = os.Args[idx+1:]
	}

	switch mode {
	case "gen_ok":
		var refDir string
		for i := 0; i+1 < len(agentArgs); i++ {
			if agentArgs[i] == "--add-dir" {
				refDir = agentArgs[i+1]
				break
			}
		}
		data, err := os.ReadFile(filepath.Join(refDir, "review", "files", "pkg", "vfs.go"))
		if err != nil {
			os.Exit(3)
		}
		if err := os.WriteFile(os.Getenv("KRK_HELPER_MARKER"), data, 0o600); err != nil {
			os.Exit(4)
		}
		payload, _ := json.Marshal(server.UpdateTutorialStatusRequest{
			TutorialID: os.Getenv("KRK_HELPER_TUT_ID"),
			Status:     store.TutorialStatusReady,
		})
		req, err := http.NewRequestWithContext(t.Context(), http.MethodPost, os.Getenv("KRK_HELPER_URL")+"/api/v1/tutorials/"+os.Getenv("KRK_HELPER_TUT_ID")+"/status", bytes.NewReader(payload))
		if err != nil {
			os.Exit(5)
		}
		req.Header.Set("Authorization", "Bearer tok")
		req.Header.Set("Content-Type", "application/json")
		resp, err := (&http.Client{Timeout: 5 * time.Second}).Do(req)
		if err != nil || resp.StatusCode != http.StatusOK {
			os.Exit(6)
		}
		_ = resp.Body.Close()
		_, _ = os.Stdout.WriteString(`{"conversation_id":"conv-gen-42"}` + "\n")
		os.Exit(0)
	case "gen_fail":
		_, _ = os.Stderr.WriteString("Bearer " + fakeTestSecret() + " failed\n")
		os.Exit(2)
	case "gen_sleep":
		time.Sleep(5 * time.Second)
		os.Exit(0)
	case "qa_fallback":
		f, err := os.OpenFile(os.Getenv("KRK_HELPER_LOG"), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
		if err != nil {
			os.Exit(3)
		}
		encoded, _ := json.Marshal(agentArgs)
		_, _ = f.Write(append(encoded, '\n'))
		_ = f.Close()
		if slices.Contains(agentArgs, "-r") {
			_, _ = os.Stderr.WriteString("expired session\n")
			os.Exit(1)
		}
		data, err := os.ReadFile(filepath.Join("cmd", "main.go"))
		if err != nil {
			os.Exit(4)
		}
		if err := os.WriteFile(os.Getenv("KRK_HELPER_REPO_SEEN"), data, 0o600); err != nil {
			os.Exit(5)
		}
		_, _ = os.Stdout.WriteString(`{"conversation_id":"fresh-conv-88"}` + "\n")
		os.Exit(0)
	default:
		os.Exit(9)
	}
}

func TestClientGetReviewDetailLargeAndOverflow(t *testing.T) {
	t.Parallel()

	chunk := strings.Repeat("a", 200<<10)
	files := make([]store.ReviewFile, 24)
	for i := range files {
		files[i] = store.ReviewFile{
			Path:          filepath.Join("pkg", string(rune('a'+i))+".go"),
			ChangeType:    store.FileChangeModified,
			BeforeContent: chunk,
			AfterContent:  chunk,
		}
	}
	payload, err := json.Marshal(server.ReviewDetailResponse{
		URL: "https://kb.example.com/reviews/rev_big",
		ReviewDetail: store.ReviewDetail{
			Review: store.Review{ID: "rev_big", Project: "krakozhia", Status: store.ReviewStatusOpen, CurrentRevision: 1},
			Files:  files,
		},
	})
	if err != nil {
		t.Fatalf("marshal large review: %v", err)
	}
	if len(payload) <= 8<<20 {
		t.Fatalf("expected payload > 8 MiB, got %d bytes", len(payload))
	}

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(payload)
	}))
	t.Cleanup(srv.Close)

	client := NewClient(srv.URL, "tok")
	detail, err := client.GetReviewDetail(t.Context(), "rev_big", 0)
	if err != nil {
		t.Fatalf("GetReviewDetail(>8 MiB): %v", err)
	}
	if len(detail.Files) != 24 {
		t.Fatalf("len(detail.Files) = %d, want 24", len(detail.Files))
	}

	client.maxResponseBytes = 1024
	if _, err := client.GetReviewDetail(t.Context(), "rev_big", 0); err == nil || !strings.Contains(err.Error(), "exceeds") {
		t.Fatalf("expected explicit overflow error, got %v", err)
	}
}
