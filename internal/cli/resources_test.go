package cli_test

import (
	"bytes"
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestResourcesCLICommandsAndSearchFormatting(t *testing.T) {
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)

	var (
		savedReq      server.SaveResourceRequest
		lastListQuery string
		deletedID     string
	)
	now := time.Date(2026, 12, 5, 10, 0, 0, 0, time.UTC)
	sample := store.Resource{
		ID:         "rust-perf-book-benchmarking",
		Languages:  []string{"rust"},
		Topics:     []string{"benchmarking", "performance"},
		Title:      "The Rust Performance Book: Benchmarking",
		URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead: "Read before writing or interpreting Rust benchmarks.",
		Notes:      "Check instruction counts and cachegrind.",
		UpdatedAt:  now,
	}

	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer secret-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/resources":
			if err := json.UnmarshalRead(r.Body, &savedReq); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			out, _ := json.Marshal(sample)
			_, _ = w.Write(out)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/resources":
			lastListQuery = r.URL.RawQuery
			out, _ := json.Marshal(map[string]any{"resources": []store.Resource{sample}})
			_, _ = w.Write(out)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/resources/get":
			out, _ := json.Marshal(sample)
			_, _ = w.Write(out)
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/resources":
			deletedID = r.URL.Query().Get("id")
			out, _ := json.Marshal(map[string]string{"deleted": deletedID})
			_, _ = w.Write(out)
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/search":
			out, _ := json.Marshal(server.SearchResponse{
				Hits: []store.SearchHit{
					{
						Kind:        "resource",
						ID:          sample.ID,
						Type:        "resource",
						Title:       sample.Title,
						HeadingPath: "rust | benchmarking performance",
						Description: sample.WhenToRead,
						Snippet:     sample.WhenToRead,
						URL:         sample.URL,
						UpdatedAt:   now,
					},
				},
			})
			_, _ = w.Write(out)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer ts.Close()

	if err := os.WriteFile(cfgPath, []byte(`{"url":"`+ts.URL+`","token":"secret-token","source_agent":"antigravity"}`), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}

	notesFile := filepath.Join(t.TempDir(), "notes.txt")
	if err := os.WriteFile(notesFile, []byte("Check instruction counts and cachegrind."), 0o600); err != nil {
		t.Fatalf("write notes file: %v", err)
	}

	var stdout, stderr bytes.Buffer
	err := cli.Run([]string{
		"resources", "save",
		"--id", "rust-perf-book-benchmarking",
		"--languages", "rs",
		"--topics", "Performance,benchmarking",
		"--title", sample.Title,
		"--url", sample.URL,
		"--when", sample.WhenToRead,
		"--notes-file", notesFile,
	}, nil, &stdout, &stderr)
	if err != nil {
		t.Fatalf("resources save: %v", err)
	}
	if savedReq.ID != sample.ID || len(savedReq.Languages) != 1 || savedReq.Languages[0] != "rust" ||
		len(savedReq.Topics) != 2 || savedReq.Notes != sample.Notes || savedReq.SourceAgent != "antigravity" {
		t.Fatalf("savedReq = %+v", savedReq)
	}
	if !strings.Contains(stdout.String(), "saved resource rust-perf-book-benchmarking (general)") {
		t.Fatalf("save output = %q", stdout.String())
	}

	stdout.Reset()
	err = cli.Run([]string{
		"resources", "list",
		"--project", "rapira",
		"--include-general",
		"--languages", "rust",
		"--include-agnostic",
		"--topics", "benchmarking",
		"--q", "cachegrind",
		"-k", "25",
	}, nil, &stdout, &stderr)
	if err != nil {
		t.Fatalf("resources list: %v", err)
	}
	for _, want := range []string{"project=rapira", "include_general=true", "languages=rust", "include_agnostic=true", "topics=benchmarking", "q=cachegrind", "limit=25"} {
		if !strings.Contains(lastListQuery, want) {
			t.Fatalf("list query = %q, missing %q", lastListQuery, want)
		}
	}
	if !strings.Contains(stdout.String(), sample.URL) || !strings.Contains(stdout.String(), sample.WhenToRead) {
		t.Fatalf("list output = %q", stdout.String())
	}

	stdout.Reset()
	if err := cli.Run([]string{"resources", "get", sample.ID}, nil, &stdout, &stderr); err != nil {
		t.Fatalf("resources get: %v", err)
	}
	if !strings.Contains(stdout.String(), "URL: "+sample.URL) || !strings.Contains(stdout.String(), "Notes: "+sample.Notes) {
		t.Fatalf("get output = %q", stdout.String())
	}

	stdout.Reset()
	if err := cli.Run([]string{"search", "--kind", "resource", "rust benchmarking"}, nil, &stdout, &stderr); err != nil {
		t.Fatalf("search --kind resource: %v", err)
	}
	if !strings.Contains(stdout.String(), "resource rust-perf-book-benchmarking") || !strings.Contains(stdout.String(), "URL: "+sample.URL) {
		t.Fatalf("search output = %q", stdout.String())
	}

	stdout.Reset()
	if err := cli.Run([]string{"resources", "delete", sample.ID}, nil, &stdout, &stderr); err != nil {
		t.Fatalf("resources delete: %v", err)
	}
	if deletedID != sample.ID || !strings.Contains(stdout.String(), "deleted resource "+sample.ID) {
		t.Fatalf("delete id=%q out=%q", deletedID, stdout.String())
	}

	// Invalid topic flag is rejected before hitting the server.
	if err := cli.Run([]string{"resources", "save", "--id", "x", "--title", "X", "--url", "https://example.com", "--when", "y", "--topics", "all"}, nil, &stdout, &stderr); err == nil {
		t.Fatal("expected error for reserved topic 'all'")
	}
	// Passing both --notes and --notes-file is rejected locally.
	if err := cli.Run([]string{"resources", "save", "--id", "x", "--title", "X", "--url", "https://example.com", "--when", "y", "--notes", "inline", "--notes-file", notesFile}, nil, &stdout, &stderr); err == nil {
		t.Fatal("expected error when both --notes and --notes-file are provided")
	}
}

func TestLearningsHookInjectsCuratedResourcesAndCachesOffline(t *testing.T) {
	home := t.TempDir()
	stateDir := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)

	rustRepo := filepath.Join(home, "projects", "rapira")
	if err := os.MkdirAll(rustRepo, 0o755); err != nil {
		t.Fatalf("mkdir rustRepo: %v", err)
	}
	if err := os.WriteFile(filepath.Join(rustRepo, "Cargo.toml"), []byte("[package]\n"), 0o600); err != nil {
		t.Fatalf("write Cargo.toml: %v", err)
	}

	var (
		mu             sync.Mutex
		respLearnings  []store.Learning
		respResources  []store.Resource
		resourcesQuery string
	)
	ts := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		mu.Lock()
		defer mu.Unlock()
		switch r.URL.Path {
		case "/api/v1/learnings":
			raw, _ := json.Marshal(map[string]any{"learnings": respLearnings})
			_, _ = w.Write(raw)
		case "/api/v1/resources":
			resourcesQuery = r.URL.RawQuery
			raw, _ := json.Marshal(map[string]any{"resources": respResources})
			_, _ = w.Write(raw)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer ts.Close()

	writeCfg := func(baseURL string) {
		t.Helper()
		if err := os.WriteFile(cfgPath, []byte(`{"url":"`+baseURL+`","token":"secret-token"}`), 0o600); err != nil {
			t.Fatalf("write config: %v", err)
		}
	}
	writeCfg(ts.URL)

	sampleRes := store.Resource{
		ID:         "rust-perf-book-benchmarking",
		Languages:  []string{"rust"},
		Topics:     []string{"benchmarking"},
		Title:      "The Rust Performance Book: Benchmarking",
		URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead: "Read before writing or interpreting Rust benchmarks.",
	}

	// Case 1: resources only (zero learnings) still emits SessionStart systemMessage and caches output.
	mu.Lock()
	respLearnings = nil
	respResources = []store.Resource{sampleRes}
	mu.Unlock()

	stdin := `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, rustRepo) + `,"workspacePaths":[` + mustJSONQuote(t, rustRepo) + `]}`
	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, strings.NewReader(stdin), &out, &errBuf); err != nil {
		t.Fatalf("hook resources-only: %v", err)
	}
	mu.Lock()
	gotResQuery := resourcesQuery
	mu.Unlock()
	for _, want := range []string{"project=rapira", "include_general=true", "languages=rust", "include_agnostic=true", "limit=30"} {
		if !strings.Contains(gotResQuery, want) {
			t.Fatalf("resources query = %q, missing %q", gotResQuery, want)
		}
	}
	if !strings.Contains(out.String(), "### Curated Reading Resources") ||
		!strings.Contains(out.String(), sampleRes.URL) ||
		!strings.Contains(out.String(), "Active krakozhia learnings loaded") {
		t.Fatalf("resources-only hook output = %q", out.String())
	}

	// Case 2: server goes offline and hook serves cached curated resources cleanly.
	writeCfg("http://127.0.0.1:1")
	out.Reset()
	if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, strings.NewReader(stdin), &out, &errBuf); err != nil {
		t.Fatalf("hook offline cache: %v", err)
	}
	if !strings.Contains(out.String(), sampleRes.URL) {
		t.Fatalf("offline cached hook output missing resource URL: %q", out.String())
	}
}
