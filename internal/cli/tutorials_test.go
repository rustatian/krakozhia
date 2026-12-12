package cli_test

import (
	"bytes"
	"compress/gzip"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func runGitTestCmd(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
}

func setupCLITestConfig(t *testing.T, serverURL string) {
	t.Helper()
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	cfgBody, _ := json.Marshal(map[string]any{
		"url":          serverURL,
		"token":        "test-token",
		"source_agent": "antigravity",
	})
	if err := os.WriteFile(cfgPath, cfgBody, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
}

func initTempTutorialGitRepo(t *testing.T, withSecret bool) string {
	t.Helper()
	repo := t.TempDir()
	runGitTestCmd(t, repo, "init", "-b", "main")
	runGitTestCmd(t, repo, "config", "user.name", "Tester")
	runGitTestCmd(t, repo, "config", "user.email", "tester@example.com")
	runGitTestCmd(t, repo, "config", "commit.gpgsign", "false")

	// Commit 0: project init + lockfile (should be skipped).
	if err := os.WriteFile(filepath.Join(repo, "go.mod"), []byte("module example.com/mini\n\ngo 1.27\n"), 0o644); err != nil {
		t.Fatalf("write go.mod: %v", err)
	}
	if err := os.WriteFile(filepath.Join(repo, "go.sum"), []byte("example.com/dep v1.0.0 h1:abc\n"), 0o644); err != nil {
		t.Fatalf("write go.sum: %v", err)
	}
	runGitTestCmd(t, repo, "add", ".")
	runGitTestCmd(t, repo, "commit", "-m", "Step 0: Initialize module")

	// Commit 1: add main.go (or secret).
	mainSrc := "package main\n\nfunc main() {\n\tprintln(\"ok\")\n}\n"
	if withSecret {
		mainSrc = "package main\n\nconst tok = \"ghp_" + strings.Repeat("a", 36) + "\"\n"
	}
	if err := os.WriteFile(filepath.Join(repo, "main.go"), []byte(mainSrc), 0o644); err != nil {
		t.Fatalf("write main.go: %v", err)
	}
	runGitTestCmd(t, repo, "add", "main.go")
	runGitTestCmd(t, repo, "commit", "-m", "Step 1: Add entrypoint")
	return repo
}

func TestTutorialCLIPushListWatchDelete(t *testing.T) {
	var (
		mu          sync.Mutex
		pushedSteps []store.TutorialStepUploadInput
		createdReq  store.CreateTutorialInput
		deletedID   string
	)

	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials":
			raw, _ := io.ReadAll(r.Body)
			mu.Lock()
			_ = json.Unmarshal(raw, &createdReq)
			mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"url":"https://kb.test/tutorials/tut_111","id":"tut_111","project":"mini","title":"Mini Tutorial","status":"generating"}`))
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/tutorials/tut_111/steps":
			var rd io.Reader = r.Body
			if r.Header.Get("Content-Encoding") == "gzip" {
				gz, err := gzip.NewReader(r.Body)
				if err != nil {
					http.Error(w, err.Error(), http.StatusBadRequest)
					return
				}
				defer func() { _ = gz.Close() }()
				rd = gz
			}
			raw, _ := io.ReadAll(rd)
			var req server.PushTutorialStepsRequest
			_ = json.Unmarshal(raw, &req)
			mu.Lock()
			pushedSteps = req.Steps
			mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"tutorial_id":"tut_111","url":"https://kb.test/tutorials/tut_111","steps":[{"step_index":0,"title":"Step 0: Initialize module","files":[{"path":"go.mod","change_type":"added","line_count":3,"added_lines":3}]},{"step_index":1,"title":"Step 1: Add entrypoint","files":[{"path":"main.go","change_type":"added","line_count":5,"added_lines":5}]}]}`))
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials":
			w.Header().Set("Content-Type", "application/json")
			_, _ = w.Write([]byte(`{"tutorials":[{"url":"https://kb.test/tutorials/tut_111","id":"tut_111","project":"mini","title":"Mini Tutorial","status":"ready","step_count":2,"completed_step_count":1,"open_comment_count":0}]}`))
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/tutorials/tut_111/events":
			w.Header().Set("Content-Type", "text/event-stream")
			_, _ = fmt.Fprint(w, ": connected\n\n")
			_, _ = fmt.Fprint(w, "event: tutorial.comment.created\ndata: {\"event\":\"tutorial.comment.created\",\"tutorial_id\":\"tut_111\",\"step_index\":1,\"comment\":{\"id\":7,\"tutorial_id\":\"tut_111\",\"step_index\":1,\"author\":\"human\",\"body\":\"Why println?\",\"status\":\"open\"},\"next_after_comment\":7}\n\n")
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/tutorials/tut_111":
			mu.Lock()
			deletedID = "tut_111"
			mu.Unlock()
			_, _ = w.Write([]byte(`{"deleted":"tut_111"}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(ts.Close)
	setupCLITestConfig(t, ts.URL)

	// 1. Secret scan must reject before hitting the server.
	secretRepo := initTempTutorialGitRepo(t, true)
	var out, errBuf bytes.Buffer
	err := cli.Run([]string{"tutorial", "push", "--repo", secretRepo, "--project", "mini"}, nil, &out, &errBuf)
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("expected secret FindingsError, got %v", err)
	}

	// 2. Clean push creates standalone tutorial and uploads sequential commits without go.sum.
	cleanRepo := initTempTutorialGitRepo(t, false)
	out.Reset()
	err = cli.Run([]string{"tutorial", "push", "--repo", cleanRepo, "--project", "mini", "--title", "Mini Tutorial", "--json"}, nil, &out, &errBuf)
	if err != nil {
		t.Fatalf("tutorial push failed: %v", err)
	}
	var pushResp server.PushTutorialStepsResponse
	if err := json.Unmarshal(out.Bytes(), &pushResp); err != nil {
		t.Fatalf("unmarshal push JSON: %v\nout=%s", err, out.String())
	}
	if pushResp.TutorialID != "tut_111" || len(pushResp.Steps) != 2 {
		t.Fatalf("unexpected pushResp: %+v", pushResp)
	}

	mu.Lock()
	if !createdReq.Manual || len(pushedSteps) != 2 || len(pushedSteps[0].Files) != 1 || pushedSteps[0].Files[0].Path != "go.mod" {
		mu.Unlock()
		t.Fatalf("unexpected server payload: created=%+v steps=%+v", createdReq, pushedSteps)
	}
	mu.Unlock()

	// 3. List tutorials.
	out.Reset()
	if err := cli.Run([]string{"tutorial", "list", "--project", "mini"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("tutorial list failed: %v", err)
	}
	if !strings.Contains(out.String(), "tut_111") || !strings.Contains(out.String(), "steps=1/2") {
		t.Fatalf("unexpected list output: %s", out.String())
	}

	// 4. Watch single tutorial returns actionable question JSON.
	out.Reset()
	if err := cli.Run([]string{"tutorial", "watch", "--timeout", "5s", "tut_111"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("tutorial watch failed: %v", err)
	}
	var ev server.TutorialEvent
	if err := json.Unmarshal(out.Bytes(), &ev); err != nil {
		t.Fatalf("unmarshal watch event: %v\nout=%s", err, out.String())
	}
	if ev.Event != "tutorial.comment.created" || ev.Comment == nil || ev.Comment.ID != 7 {
		t.Fatalf("unexpected watch event: %+v", ev)
	}

	// 5. Delete tutorial.
	out.Reset()
	if err := cli.Run([]string{"tutorial", "delete", "tut_111"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("tutorial delete failed: %v", err)
	}
	mu.Lock()
	gotDeleted := deletedID
	mu.Unlock()
	if gotDeleted != "tut_111" {
		t.Fatalf("deletedID = %q, want tut_111", gotDeleted)
	}
}
