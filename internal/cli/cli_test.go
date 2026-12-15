package cli_test

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/cli"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeServerState struct {
	hashes            map[string]string
	chatHashes        map[string]string
	ingestedChats     []server.IngestChatsRequest
	syncedBatches     []server.SyncNotesRequest
	searchRequests    []server.SearchRequest
	searchResponse    server.SearchResponse
	relatedResp       store.RelatedResult
	lastRelatedQuery  string
	savedDocs         []server.SaveDocumentRequest
	recordedBench     []store.RecordBenchmarkInput
	brief             store.ProjectBrief
	docResp           server.GetDocumentResponse
	noteResp          store.Note
	listDocs          []store.Document
	benchRows         []store.Benchmark
	ghSyncResp        githubsync.SyncSummary
	ghSyncCalls       int
	instructions      store.GlobalInstructions
	savedInstructions []server.SaveGlobalInstructionsRequest
	instructionsUnch  bool
	learnings         []store.Learning
	savedLearnings    []server.SaveLearningRequest
	statusUpdates     []server.UpdateLearningStatusRequest
	projectUpdates    []server.UpdateLearningProjectRequest
	languageUpdates   []server.UpdateLearningLanguagesRequest
	deletedLearnings  []string
	syncNotesErrs     []string
	lastLearningQuery string
}

func newTestAPIServer(t *testing.T, token string, st *fakeServerState) *httptest.Server {
	t.Helper()
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer "+token {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/search":
			var req server.SearchRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.searchRequests = append(st.searchRequests, req)
			_ = json.NewEncoder(w).Encode(st.searchResponse)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/related":
			st.lastRelatedQuery = r.URL.RawQuery
			_ = json.NewEncoder(w).Encode(st.relatedResp)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/notes/hashes":
			_ = json.NewEncoder(w).Encode(map[string]any{"hashes": st.hashes})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/notes/sync":
			var req server.SyncNotesRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.syncedBatches = append(st.syncedBatches, req)
			deleted := len(req.DeleteIDs)
			if len(st.syncNotesErrs) > 0 {
				deleted = 0
			}
			_ = json.NewEncoder(w).Encode(server.SyncNotesResponse{
				Written: len(req.Notes),
				Deleted: deleted,
				Errors:  st.syncNotesErrs,
			})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/chats/hashes":
			_ = json.NewEncoder(w).Encode(map[string]any{"hashes": st.chatHashes})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/chats/ingest":
			var req server.IngestChatsRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.ingestedChats = append(st.ingestedChats, req)
			_ = json.NewEncoder(w).Encode(server.IngestChatsResponse{
				Queued: len(req.Chats),
			})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/github/sync":
			st.ghSyncCalls++
			_ = json.NewEncoder(w).Encode(st.ghSyncResp)
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/documents":
			var req server.SaveDocumentRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.savedDocs = append(st.savedDocs, req)
			_ = json.NewEncoder(w).Encode(store.SaveDocumentResult{
				ID:         req.Project + "/" + req.Name,
				Revision:   2,
				ChunkCount: 3,
			})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/documents":
			_ = json.NewEncoder(w).Encode(map[string]any{"documents": st.listDocs})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/documents/get":
			_ = json.NewEncoder(w).Encode(st.docResp)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/notes/get":
			_ = json.NewEncoder(w).Encode(st.noteResp)
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/benchmarks":
			var in store.RecordBenchmarkInput
			if err := json.NewDecoder(r.Body).Decode(&in); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.recordedBench = append(st.recordedBench, in)
			_ = json.NewEncoder(w).Encode(store.Benchmark{
				ID:         11,
				Project:    in.Project,
				Suite:      in.Suite,
				Metric:     in.Metric,
				Value:      in.Value,
				Unit:       in.Unit,
				Status:     in.Status,
				RecordedAt: time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC),
			})
		case r.Method == http.MethodGet && (r.URL.Path == "/api/v1/benchmarks" || r.URL.Path == "/api/v1/benchmarks/compare"):
			_ = json.NewEncoder(w).Encode(map[string]any{"benchmarks": st.benchRows})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/briefs":
			_ = json.NewEncoder(w).Encode(st.brief)
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/instructions":
			_ = json.NewEncoder(w).Encode(st.instructions)
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/instructions":
			var req server.SaveGlobalInstructionsRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.savedInstructions = append(st.savedInstructions, req)
			rev := st.instructions.Revision
			if !st.instructionsUnch {
				rev++
			}
			_ = json.NewEncoder(w).Encode(store.SaveGlobalInstructionsResult{
				Revision:    rev,
				ContentHash: "abc123",
				Unchanged:   st.instructionsUnch,
			})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/learnings":
			st.lastLearningQuery = r.URL.RawQuery
			_ = json.NewEncoder(w).Encode(map[string]any{"learnings": st.learnings})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/learnings":
			var req server.SaveLearningRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.savedLearnings = append(st.savedLearnings, req)
			status := req.Status
			if status == "" {
				status = "active"
			}
			_ = json.NewEncoder(w).Encode(server.SaveLearningResponse{
				ID:          req.ID,
				Project:     req.Project,
				Languages:   req.Languages,
				Category:    strings.ToLower(req.Category),
				Title:       req.Title,
				Content:     req.Content,
				Evidence:    req.Evidence,
				Status:      status,
				SourceAgent: req.SourceAgent,
				UpdatedAt:   time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
				Warning:     store.LearningLengthWarning(req.Content),
			})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/learnings/status":
			var req server.UpdateLearningStatusRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.statusUpdates = append(st.statusUpdates, req)
			_ = json.NewEncoder(w).Encode(store.Learning{
				ID:        req.ID,
				Category:  "workflow",
				Title:     "Updated learning",
				Content:   "Content",
				Status:    req.Status,
				UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
			})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/learnings/project":
			var req server.UpdateLearningProjectRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.projectUpdates = append(st.projectUpdates, req)
			proj := req.Project
			if strings.EqualFold(proj, "general") {
				proj = ""
			}
			_ = json.NewEncoder(w).Encode(store.Learning{
				ID:        req.ID,
				Project:   proj,
				Category:  "workflow",
				Title:     "Updated learning",
				Content:   "Content",
				Status:    "active",
				UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
			})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/learnings/languages":
			var req server.UpdateLearningLanguagesRequest
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			langs, err := store.NormalizeLearningLanguages(req.Languages)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			st.languageUpdates = append(st.languageUpdates, req)
			_ = json.NewEncoder(w).Encode(store.Learning{
				ID:        req.ID,
				Languages: langs,
				Category:  "engineering",
				Title:     "Updated learning",
				Content:   "Content",
				Status:    "active",
				UpdatedAt: time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC),
			})
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/learnings":
			id := r.URL.Query().Get("id")
			st.deletedLearnings = append(st.deletedLearnings, id)
			_ = json.NewEncoder(w).Encode(map[string]string{"deleted": id})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
}

func setTestHomeDir(t *testing.T, dir string) {
	t.Helper()
	t.Setenv("HOME", dir)
	t.Setenv("USERPROFILE", dir)
}

func setupTestEnv(t *testing.T, baseURL, token string) (cfgPath, stateDir, projectsDir string) {
	t.Helper()
	tmp := t.TempDir()
	cfgPath = filepath.Join(tmp, "config.json")
	stateDir = filepath.Join(tmp, "state")
	projectsDir = filepath.Join(tmp, "projects")
	if err := os.MkdirAll(stateDir, 0o755); err != nil {
		t.Fatalf("mkdir state: %v", err)
	}
	if err := os.MkdirAll(projectsDir, 0o755); err != nil {
		t.Fatalf("mkdir projects: %v", err)
	}
	raw, _ := json.Marshal(map[string]any{
		"url":            baseURL,
		"token":          token,
		"max_distance":   0.45,
		"min_text_score": 0.10,
		"max_pointers":   3,
		"source_agent":   "claude",
	})
	if err := os.WriteFile(cfgPath, raw, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)
	t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)
	return cfgPath, stateDir, projectsDir
}

func TestConfigValidation(t *testing.T) {
	cases := []struct {
		name            string
		json            string
		envTok          string
		wantErr         bool
		wantSourceAgent string
	}{
		{
			name:            "valid config applies defaults without assuming claude source agent",
			json:            `{"token":"tok-123"}`,
			wantErr:         false,
			wantSourceAgent: "",
		},
		{
			name:            "explicit source agent is preserved",
			json:            `{"token":"tok-123","source_agent":"antigravity"}`,
			wantErr:         false,
			wantSourceAgent: "antigravity",
		},
		{
			name:    "rejects unknown field",
			json:    `{"token":"tok-123","region":"eu-central-1"}`,
			wantErr: true,
		},
		{
			name:    "requires token when env empty",
			json:    `{"url":"https://kb.lab.rustatian.me"}`,
			wantErr: true,
		},
		{
			name:    "accepts token from env",
			json:    `{"url":"https://kb.lab.rustatian.me"}`,
			envTok:  "env-tok",
			wantErr: false,
		},
		{
			name:    "trims whitespace around url and token",
			json:    `{"url":"  https://kb.lab.rustatian.me  ","token":"  tok-123  "}`,
			wantErr: false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tmp := t.TempDir()
			cfgPath := filepath.Join(tmp, "config.json")
			if err := os.WriteFile(cfgPath, []byte(tc.json), 0o600); err != nil {
				t.Fatalf("write config: %v", err)
			}
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_API_TOKEN", tc.envTok)

			cfg, err := cli.LoadConfig()
			if (err != nil) != tc.wantErr {
				t.Fatalf("LoadConfig error = %v, wantErr %v", err, tc.wantErr)
			}
			if !tc.wantErr && (cfg.URL != cli.DefaultURL || cfg.MaxDistance != cli.DefaultMaxDistance || cfg.MinTextScore != cli.DefaultMinTextScore || cfg.SourceAgent != tc.wantSourceAgent || strings.TrimSpace(cfg.Token) != cfg.Token) {
				t.Fatalf("defaults or trimming mismatch: %+v (want source_agent=%q)", cfg, tc.wantSourceAgent)
			}
		})
	}
}

func TestRecallHookBehavior(t *testing.T) {
	dPass := 0.30
	dFail := 0.80
	tPass := 0.25
	tFail := 0.01
	updated := time.Date(2026, 11, 25, 12, 0, 0, 0, time.UTC)

	st := &fakeServerState{
		searchResponse: server.SearchResponse{
			Hits: []store.SearchHit{
				{
					Kind:        "note",
					ID:          "-other/gpu",
					Project:     "-other",
					Type:        "reference",
					Title:       "GPU <Alert>",
					Description: "Check reset <script>",
					UpdatedAt:   updated,
					Distance:    &dPass,
					TextScore:   &tFail,
					Score:       0.03,
				},
				{
					Kind:        "doc",
					ID:          "krakozhia/arch#0",
					DocumentID:  "krakozhia/arch",
					Project:     "krakozhia",
					Type:        "spec",
					Title:       "Krakozhia <Spec>",
					HeadingPath: "Architecture > Storage",
					UpdatedAt:   updated,
					Distance:    &dFail,
					TextScore:   &tPass,
					Score:       0.02,
				},
				{
					Kind:      "note",
					ID:        "-other/noisy",
					Project:   "-other",
					Type:      "reference",
					Title:     "Irrelevant",
					UpdatedAt: updated,
					Distance:  &dFail,
					TextScore: &tFail,
					Score:     0.01,
				},
			},
			EmbedMs: 12,
			QueryMs: 5,
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()

	_, stateDir, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")
	noteFile := filepath.Join(projectsDir, "-other", "memory", "gpu.md")
	if err := os.MkdirAll(filepath.Dir(noteFile), 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	if err := os.WriteFile(noteFile, []byte("---\nname: gpu\ntype: reference\n---\nbody\n"), 0o600); err != nil {
		t.Fatalf("write note: %v", err)
	}

	cases := []struct {
		name           string
		input          string
		wantCalled     bool
		wantContains   []string
		wantNotContain []string
	}{
		{
			name:       "skips short prompt under 15 runes",
			input:      `{"session_id":"s1","transcript_path":"/home/valery/.claude/projects/-curr/abc.jsonl","prompt":"hello there"}`,
			wantCalled: false,
		},
		{
			name:       "skips slash command",
			input:      `{"session_id":"s1","transcript_path":"/home/valery/.claude/projects/-curr/abc.jsonl","prompt":"/compact the conversation now"}`,
			wantCalled: false,
		},
		{
			name:       "returns gated pointers, strips angle brackets, excludes irrelevant hit",
			input:      `{"session_id":"s2","transcript_path":"/home/valery/.claude/projects/-curr/abc.jsonl","prompt":"How does RX 9070 XT reset work with pgvector storage?"}`,
			wantCalled: true,
			wantContains: []string{
				"GPU Alert",
				"Check reset script",
				"File: " + noteFile,
				"Krakozhia Spec: Architecture Storage",
				"Read: krakozhia show krakozhia/arch#0",
			},
			wantNotContain: []string{
				"<Alert>",
				"<script>",
				"<Spec>",
				"Irrelevant",
			},
		},
		{
			name:       "deduplicates previously sent IDs in same session",
			input:      `{"session_id":"s2","transcript_path":"/home/valery/.claude/projects/-curr/abc.jsonl","prompt":"Check RX 9070 XT reset and pgvector again please."}`,
			wantCalled: true,
			wantNotContain: []string{
				"GPU Alert",
				"Krakozhia Spec",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			before := len(st.searchRequests)
			var out, errBuf bytes.Buffer
			err := cli.Run([]string{"recall"}, strings.NewReader(tc.input), &out, &errBuf)
			if err != nil {
				t.Fatalf("recall returned err: %v (stderr=%s)", err, errBuf.String())
			}
			gotCalled := len(st.searchRequests) > before
			if gotCalled != tc.wantCalled {
				t.Fatalf("search called = %v, want %v", gotCalled, tc.wantCalled)
			}
			gotOut := out.String()
			for _, sub := range tc.wantContains {
				if !strings.Contains(gotOut, sub) {
					t.Fatalf("stdout missing %q:\n%s", sub, gotOut)
				}
			}
			for _, sub := range tc.wantNotContain {
				if strings.Contains(gotOut, sub) {
					t.Fatalf("stdout unexpectedly contained %q:\n%s", sub, gotOut)
				}
			}
		})
	}

	logData, err := os.ReadFile(filepath.Join(stateDir, "recall.jsonl"))
	if err != nil {
		t.Fatalf("read recall.jsonl: %v", err)
	}
	if lines := strings.Split(strings.TrimSpace(string(logData)), "\n"); len(lines) != len(cases) {
		t.Fatalf("recall.jsonl lines = %d, want %d", len(lines), len(cases))
	}
}

func TestSyncDiffingAndDeletes(t *testing.T) {
	st := &fakeServerState{
		hashes: map[string]string{
			"-proj/unchanged": "",
			"-proj/deleted":   "old-hash",
			"-proj/mcp-only":  "remote-hash",
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, stateDir, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")

	unchangedBody := "---\nname: unchanged\ndescription: stays same\nmetadata:\n  type: project\n---\nbody\n"
	changedBody := "---\nname: changed\ndescription: needs upload\nmetadata:\n  type: reference\n---\nnew body\n"
	memDir := filepath.Join(projectsDir, "-proj", "memory")
	if err := os.MkdirAll(memDir, 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	if err := os.WriteFile(filepath.Join(memDir, "unchanged.md"), []byte(unchangedBody), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}
	if err := os.WriteFile(filepath.Join(memDir, "changed.md"), []byte(changedBody), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}

	// Compute real server hash for unchanged by scanning once or running hash matching.
	// Write previous manifest recording -proj/unchanged and -proj/deleted (NOT -proj/mcp-only).
	manifestRaw, _ := json.Marshal(map[string]map[string]string{
		"hashes": {
			"-proj/deleted": "old-hash",
		},
	})
	if err := os.WriteFile(filepath.Join(stateDir, "manifest.json"), manifestRaw, 0o600); err != nil {
		t.Fatalf("write manifest: %v", err)
	}

	// Put an old session file (>7d) and fresh session file to verify pruning.
	sessDir := filepath.Join(stateDir, "sessions")
	if err := os.MkdirAll(sessDir, 0o755); err != nil {
		t.Fatalf("mkdir sessions: %v", err)
	}
	oldSess := filepath.Join(sessDir, "old-sess")
	newSess := filepath.Join(sessDir, "new-sess")
	_ = os.WriteFile(oldSess, []byte("x\n"), 0o600)
	_ = os.WriteFile(newSess, []byte("x\n"), 0o600)
	oldTime := time.Now().Add(-8 * 24 * time.Hour)
	_ = os.Chtimes(oldSess, oldTime, oldTime)

	// Run sync once to upload changed + unchanged, delete -proj/deleted, keep -proj/mcp-only.
	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("sync failed: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 1 {
		t.Fatalf("syncedBatches = %d, want 1", len(st.syncedBatches))
	}
	batch := st.syncedBatches[0]
	if len(batch.Notes) != 2 {
		t.Fatalf("uploaded notes = %d, want 2", len(batch.Notes))
	}
	if len(batch.DeleteIDs) != 1 || batch.DeleteIDs[0] != "-proj/deleted" {
		t.Fatalf("deleteIDs = %v, want [-proj/deleted]", batch.DeleteIDs)
	}
	if _, err := os.Stat(oldSess); !os.IsNotExist(err) {
		t.Fatalf("expected old session file pruned")
	}
	if _, err := os.Stat(newSess); err != nil {
		t.Fatalf("expected new session file preserved: %v", err)
	}

	// Update server hashes to match synced notes, then second sync should make zero POSTs.
	for _, n := range batch.Notes {
		// Recompute via manifest saved on disk.
		_ = n
	}
	mBytes, _ := os.ReadFile(filepath.Join(stateDir, "manifest.json"))
	var savedManifest struct {
		Hashes map[string]string `json:"hashes"`
	}
	_ = json.Unmarshal(mBytes, &savedManifest)
	delete(st.hashes, "-proj/deleted")
	for k, v := range savedManifest.Hashes {
		st.hashes[k] = v
	}

	out.Reset()
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("second sync failed: %v", err)
	}
	if len(st.syncedBatches) != 1 {
		t.Fatalf("expected no upload request on clean second sync, got %d batches", len(st.syncedBatches))
	}
}

func TestSyncDefaultsSourceAgentToClaude(t *testing.T) {
	st := &fakeServerState{hashes: map[string]string{}}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()

	tmp := t.TempDir()
	cfgPath := filepath.Join(tmp, "config.json")
	stateDir := filepath.Join(tmp, "state")
	projectsDir := filepath.Join(tmp, "projects")
	if err := os.WriteFile(cfgPath, []byte(`{"url":`+mustJSONQuote(t, srv.URL)+`,"token":"secret-tok"}`), 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	memDir := filepath.Join(projectsDir, "-proj", "memory")
	if err := os.MkdirAll(memDir, 0o755); err != nil {
		t.Fatalf("mkdir memory: %v", err)
	}
	noteBody := "---\nname: mem\ndescription: desc\nmetadata:\n  type: project\n---\nbody\n"
	if err := os.WriteFile(filepath.Join(memDir, "mem.md"), []byte(noteBody), 0o600); err != nil {
		t.Fatalf("write note: %v", err)
	}
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)
	t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("sync failed: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 1 || len(st.syncedBatches[0].Notes) != 1 {
		t.Fatalf("unexpected synced batches: %+v", st.syncedBatches)
	}
	if got := st.syncedBatches[0].Notes[0].SourceAgent; got != "claude" {
		t.Fatalf("synced note SourceAgent = %q, want %q", got, "claude")
	}
}

func TestSaveShowListBenchBriefAndEval(t *testing.T) {
	dHit := 0.20
	dMiss := 0.70
	tHit := 0.30
	tMiss := 0.02
	now := time.Date(2026, 11, 28, 0, 0, 0, 0, time.UTC)

	st := &fakeServerState{
		docResp: server.GetDocumentResponse{
			Kind:     "document",
			Document: &store.Document{ID: "proj/spec", ContentMD: "# Spec\n\nBody.\n"},
		},
		noteResp: store.Note{ID: "-proj/mem", Content: "Note body."},
		listDocs: []store.Document{
			{ID: "proj/spec", DocType: "spec", Title: "My Spec", CurrentRevision: 2, UpdatedAt: now},
		},
		benchRows: []store.Benchmark{
			{ID: 1, Project: "proj", Suite: "eval", Metric: "recall", Value: 0.9, Unit: "ratio", Status: "baseline", RecordedAt: now},
		},
		brief: store.ProjectBrief{Project: "proj", BriefMD: "# proj brief\nReady."},
		searchResponse: server.SearchResponse{
			Hits: []store.SearchHit{
				{Kind: "note", ID: "-p/rel", Distance: &dHit, TextScore: &tHit, UpdatedAt: now},
				{Kind: "note", ID: "-p/other", Distance: &dMiss, TextScore: &tMiss, UpdatedAt: now},
			},
			EmbedMs: 10,
			QueryMs: 5,
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, _, _ = setupTestEnv(t, srv.URL, "secret-tok")

	docFile := filepath.Join(t.TempDir(), "doc.md")
	if err := os.WriteFile(docFile, []byte("# Design\n\nHello.\n"), 0o600); err != nil {
		t.Fatalf("write doc: %v", err)
	}

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"save", "--project", "proj", "--name", "spec", "--type", "spec", "--expected-revision", "1", docFile}, nil, &out, &errBuf); err != nil {
		t.Fatalf("save: %v", err)
	}
	if !strings.Contains(out.String(), "proj/spec") || len(st.savedDocs) != 1 || st.savedDocs[0].ExpectedRevision == nil || *st.savedDocs[0].ExpectedRevision != 1 {
		t.Fatalf("unexpected save output=%q savedDocs=%+v", out.String(), st.savedDocs)
	}

	out.Reset()
	if err := cli.Run([]string{"save", "--project", "proj", "--name", "spec", "--type", "spec", "--expected-revision", "-1", docFile}, nil, &out, &errBuf); err != nil {
		t.Fatalf("save negative expected-revision forwarding: %v", err)
	}
	if len(st.savedDocs) != 2 || st.savedDocs[1].ExpectedRevision == nil || *st.savedDocs[1].ExpectedRevision != -1 {
		t.Fatalf("expected explicit negative expected-revision to be forwarded, got savedDocs=%+v", st.savedDocs)
	}

	out.Reset()
	if err := cli.Run([]string{"show", "proj/spec"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("show doc: %v", err)
	}
	if !strings.Contains(out.String(), "# Spec") {
		t.Fatalf("show doc = %q", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"show", "--note", "-proj/mem"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("show note: %v", err)
	}
	if !strings.Contains(out.String(), "Note body.") {
		t.Fatalf("show note = %q", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"list", "--project", "proj"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("list: %v", err)
	}
	if !strings.Contains(out.String(), "My Spec") {
		t.Fatalf("list = %q", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"bench", "record", "--project", "proj", "--suite", "eval", "--metric", "recall", "--value", "0.9", "--unit", "ratio", "--status", "baseline"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("bench record: %v", err)
	}
	if len(st.recordedBench) != 1 || st.recordedBench[0].Status != "baseline" {
		t.Fatalf("recordedBench = %+v", st.recordedBench)
	}

	out.Reset()
	if err := cli.Run([]string{"bench", "compare", "--project", "proj", "--suite", "eval", "--metric", "recall"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("bench compare: %v", err)
	}
	if !strings.Contains(out.String(), "0.9") {
		t.Fatalf("bench compare = %q", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"brief", "proj"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("brief: %v", err)
	}
	if !strings.Contains(out.String(), "# proj brief") {
		t.Fatalf("brief = %q", out.String())
	}

	testset := filepath.Join(t.TempDir(), "test.jsonl")
	lines := strings.Join([]string{
		`{"prompt":"positive prompt one","project":"-p","relevant":["-p/rel"]}`,
		`{"prompt":"negative prompt one","project":"-p","relevant":[]}`,
	}, "\n") + "\n"
	if err := os.WriteFile(testset, []byte(lines), 0o600); err != nil {
		t.Fatalf("write testset: %v", err)
	}
	out.Reset()
	if err := cli.Run([]string{"eval", testset}, nil, &out, &errBuf); err != nil {
		t.Fatalf("eval: %v (%s)", err, errBuf.String())
	}
	for _, form := range []string{"text", "vector", "hybrid"} {
		if !strings.Contains(out.String(), form) {
			t.Fatalf("eval output missing %q:\n%s", form, out.String())
		}
	}

	st.relatedResp = store.RelatedResult{
		Kind: "doc",
		ID:   "proj/spec",
		GraphLinks: []store.RelatedRecord{
			{Kind: "doc", ID: "proj/spec-v2", Title: "Spec V2", Relation: "supersedes", Direction: "incoming", Depth: 1},
		},
		SemanticNeighbors: []store.RelatedRecord{
			{Kind: "note", ID: "proj/mem", Title: "Memory note", Distance: new(0.18)},
		},
	}
	out.Reset()
	if err := cli.Run([]string{"related", "--kind", "doc", "--depth", "2", "-k", "3", "proj/spec"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("related: %v (%s)", err, errBuf.String())
	}
	if !strings.Contains(out.String(), "Spec V2") || !strings.Contains(out.String(), "dist=0.180") {
		t.Fatalf("related output = %q", out.String())
	}
	if !strings.Contains(st.lastRelatedQuery, "id=proj%2Fspec") || !strings.Contains(st.lastRelatedQuery, "depth=2") {
		t.Fatalf("related query = %q", st.lastRelatedQuery)
	}
}

func TestSyncChatsCommand(t *testing.T) {
	st := &fakeServerState{
		chatHashes: map[string]string{},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()

	_, _, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")
	fakeHome := t.TempDir()
	setTestHomeDir(t, fakeHome)
	t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)
	repo := filepath.Join(fakeHome, "projects", "krakozhia")
	_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
	projDir := filepath.Join(projectsDir, "-krakozhia")
	_ = os.MkdirAll(projDir, 0o755)

	chatFile := filepath.Join(projDir, "chat-99.jsonl")
	repoJSON := mustJSONQuote(t, repo)
	raw := `{"type":"user","sessionId":"chat-99","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"Implement automatic chat transcript ingestion for all four clients."}}` + "\n" +
		`{"type":"assistant","sessionId":"chat-99","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":"Added PostgreSQL chat_sessions and async GPU distillation worker."}]}}` + "\n"
	_ = os.WriteFile(chatFile, []byte(raw), 0o600)
	oldTime := time.Now().Add(-15 * time.Minute)
	_ = os.Chtimes(chatFile, oldTime, oldTime)

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync-chats", "--agent", "claude", "--all"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("sync-chats err = %v (stderr=%s)", err, errBuf.String())
	}
	if len(st.ingestedChats) != 1 || len(st.ingestedChats[0].Chats) != 1 {
		t.Fatalf("expected 1 ingested chat, got %+v", st.ingestedChats)
	}
	if st.ingestedChats[0].Chats[0].Project != "krakozhia" {
		t.Fatalf("project = %q, want krakozhia", st.ingestedChats[0].Chats[0].Project)
	}
}

func TestSyncChatsByID(t *testing.T) {
	tests := []struct {
		name        string
		args        []string
		wantErrSub  string
		wantChatIDs []string
	}{
		{
			name:        "repeatable_id_bypasses_min_idle_and_since_window",
			args:        []string{"sync-chats", "--agent", "claude", "--id", "chat-fresh", "--id", "chat-old"},
			wantChatIDs: []string{"claude:chat-fresh", "claude:chat-old"},
		},
		{
			name:       "rejects_empty_id",
			args:       []string{"sync-chats", "--id", "   "},
			wantErrSub: "--id",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			st := &fakeServerState{
				chatHashes: map[string]string{},
			}
			srv := newTestAPIServer(t, "secret-tok", st)
			defer srv.Close()

			_, _, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")
			fakeHome := t.TempDir()
			setTestHomeDir(t, fakeHome)
			t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)
			repo := filepath.Join(fakeHome, "projects", "krakozhia")
			_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
			projDir := filepath.Join(projectsDir, "-krakozhia")
			_ = os.MkdirAll(projDir, 0o755)

			repoJSON := mustJSONQuote(t, repo)
			writeSession := func(id string, age time.Duration) {
				p := filepath.Join(projDir, id+".jsonl")
				raw := `{"type":"user","sessionId":"` + id + `","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"Implement targeted single-session chat upload for session ` + id + `."}}` + "\n" +
					`{"type":"assistant","sessionId":"` + id + `","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":"Synced targeted conversation snapshot directly without scanning unrelated chats."}]}}` + "\n"
				_ = os.WriteFile(p, []byte(raw), 0o600)
				ts := time.Now().Add(-age)
				_ = os.Chtimes(p, ts, ts)
			}
			writeSession("chat-fresh", 0)
			writeSession("chat-sibling", 0)
			writeSession("chat-old", 60*24*time.Hour)

			var out, errBuf bytes.Buffer
			err := cli.Run(tc.args, nil, &out, &errBuf)
			if tc.wantErrSub != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErrSub) {
					t.Fatalf("err = %v, want substring %q", err, tc.wantErrSub)
				}
				return
			}
			if err != nil {
				t.Fatalf("sync-chats err = %v (stderr=%s)", err, errBuf.String())
			}
			var gotIDs []string
			for _, batch := range st.ingestedChats {
				for _, ch := range batch.Chats {
					gotIDs = append(gotIDs, ch.ID)
				}
			}
			slices.Sort(gotIDs)
			if !slices.Equal(gotIDs, tc.wantChatIDs) {
				t.Fatalf("ingested IDs = %v, want %v", gotIDs, tc.wantChatIDs)
			}
		})
	}
}

func TestSyncChatsRetryFailed(t *testing.T) {
	tests := []struct {
		name            string
		args            []string
		wantIngested    int
		wantRetryFailed bool
	}{
		{
			name:         "default_skips_matching_server_hash",
			args:         []string{"sync-chats", "--agent", "claude", "--all"},
			wantIngested: 0,
		},
		{
			name:            "retry_failed_resubmits_matching_hash",
			args:            []string{"sync-chats", "--agent", "claude", "--all", "--retry-failed"},
			wantIngested:    1,
			wantRetryFailed: true,
		},
		{
			name:            "targeted_id_resubmits_matching_hash",
			args:            []string{"sync-chats", "--agent", "claude", "--id", "chat-99"},
			wantIngested:    1,
			wantRetryFailed: true,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			st := &fakeServerState{
				chatHashes: map[string]string{},
			}
			srv := newTestAPIServer(t, "secret-tok", st)
			defer srv.Close()

			_, _, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")
			fakeHome := t.TempDir()
			setTestHomeDir(t, fakeHome)
			t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)
			repo := filepath.Join(fakeHome, "projects", "krakozhia")
			_ = os.MkdirAll(filepath.Join(repo, ".git"), 0o755)
			projDir := filepath.Join(projectsDir, "-krakozhia")
			_ = os.MkdirAll(projDir, 0o755)

			chatFile := filepath.Join(projDir, "chat-99.jsonl")
			repoJSON := mustJSONQuote(t, repo)
			raw := `{"type":"user","sessionId":"chat-99","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:00:00Z","message":{"role":"user","content":"Retry exhausted distillation jobs for unchanged chat transcripts."}}` + "\n" +
				`{"type":"assistant","sessionId":"chat-99","cwd":` + repoJSON + `,"timestamp":"2026-11-27T10:01:00Z","message":{"role":"assistant","content":[{"type":"text","text":"Added retry-failed flag and store re-queue logic."}]}}` + "\n"
			_ = os.WriteFile(chatFile, []byte(raw), 0o600)
			oldTime := time.Now().Add(-15 * time.Minute)
			_ = os.Chtimes(chatFile, oldTime, oldTime)

			var seedOut, seedErr bytes.Buffer
			if err := cli.Run([]string{"sync-chats", "--agent", "claude", "--all"}, nil, &seedOut, &seedErr); err != nil {
				t.Fatalf("seed sync-chats err = %v (stderr=%s)", err, seedErr.String())
			}
			if len(st.ingestedChats) != 1 || len(st.ingestedChats[0].Chats) != 1 {
				t.Fatalf("seed expected 1 ingested chat, got %+v", st.ingestedChats)
			}
			seeded := st.ingestedChats[0].Chats[0]
			st.chatHashes[seeded.ID] = seeded.TranscriptHash
			st.ingestedChats = nil

			var out, errBuf bytes.Buffer
			if err := cli.Run(tc.args, nil, &out, &errBuf); err != nil {
				t.Fatalf("sync-chats err = %v (stderr=%s)", err, errBuf.String())
			}
			var got []store.IngestChatInput
			for _, batch := range st.ingestedChats {
				got = append(got, batch.Chats...)
			}
			if len(got) != tc.wantIngested {
				t.Fatalf("ingested chats = %d, want %d (stdout=%q)", len(got), tc.wantIngested, out.String())
			}
			if tc.wantIngested > 0 && got[0].RetryFailed != tc.wantRetryFailed {
				t.Fatalf("RetryFailed = %v, want %v", got[0].RetryFailed, tc.wantRetryFailed)
			}
		})
	}
}

func TestSyncGitHubCommand(t *testing.T) {
	st := &fakeServerState{
		ghSyncResp: githubsync.SyncSummary{
			Owners:        3,
			ReposScanned:  110,
			ItemsUpserted: 240,
			ItemsChanged:  18,
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, _, _ = setupTestEnv(t, srv.URL, "secret-tok")

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync-github"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("sync-github err = %v (stderr=%s)", err, errBuf.String())
	}
	if st.ghSyncCalls != 1 || !strings.Contains(out.String(), "owners=3 repos=110 items=240 changed=18 errors=0") {
		t.Fatalf("unexpected sync-github output = %q (calls=%d)", out.String(), st.ghSyncCalls)
	}
}

func TestInstructionsAndLearningsCommands(t *testing.T) {
	now := time.Date(2026, 11, 29, 10, 0, 0, 0, time.UTC)
	st := &fakeServerState{
		instructions: store.GlobalInstructions{
			Revision:    3,
			ContentMD:   "## Global Rules\n- Write short sentences.\n",
			ContentHash: "hash-v3",
			SourceAgent: "antigravity",
			CreatedAt:   now,
		},
		learnings: []store.Learning{
			{
				ID:        "prefer-proven-answers",
				Category:  "discussion",
				Title:     "Prefer proven answers",
				Content:   "Verify claims before answering.",
				Status:    "active",
				UpdatedAt: now,
			},
			{
				ID:        "go-named-structs",
				Languages: []string{"go"},
				Category:  "engineering",
				Title:     "Return named structs",
				Content:   "Avoid opaque callbacks.",
				Status:    "active",
				UpdatedAt: now,
			},
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, _, _ = setupTestEnv(t, srv.URL, "secret-tok")

	fakeHome := t.TempDir()
	setTestHomeDir(t, fakeHome)
	t.Setenv("KRAKOZHIA_INSTRUCTIONS_FILE", "")

	// Default instructions path resolves to ~/.gemini/AGENTS.md unless overridden by env.
	gotDefault, err := cli.DefaultInstructionsPath()
	wantDefault := filepath.Join(fakeHome, ".gemini", "AGENTS.md")
	if err != nil || gotDefault != wantDefault {
		t.Fatalf("DefaultInstructionsPath() = %q, %v; want %q", gotDefault, err, wantDefault)
	}
	overridePath := filepath.Join(fakeHome, "custom-agents.md")
	t.Setenv("KRAKOZHIA_INSTRUCTIONS_FILE", overridePath)
	gotOverride, err := cli.DefaultInstructionsPath()
	if err != nil || gotOverride != overridePath {
		t.Fatalf("DefaultInstructionsPath() override = %q, %v; want %q", gotOverride, err, overridePath)
	}
	t.Setenv("KRAKOZHIA_INSTRUCTIONS_FILE", "")

	// Push default ~/.gemini/AGENTS.md.
	if err := os.MkdirAll(filepath.Dir(wantDefault), 0o755); err != nil {
		t.Fatalf("mkdir .gemini: %v", err)
	}
	if err := os.WriteFile(wantDefault, []byte("## Rules\n- Push me.\n"), 0o644); err != nil {
		t.Fatalf("write AGENTS.md: %v", err)
	}
	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"instructions", "push"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("instructions push: %v", err)
	}
	if len(st.savedInstructions) != 1 || st.savedInstructions[0].ContentMD != "## Rules\n- Push me.\n" || !strings.Contains(out.String(), "saved instructions rev=4") {
		t.Fatalf("push got out=%q saved=%+v", out.String(), st.savedInstructions)
	}

	// Pull updates target file through symlink without breaking symlink.
	t.Run("pull_preserves_symlink", func(t *testing.T) {
		linkPath := filepath.Join(fakeHome, ".claude", "CLAUDE.md")
		if err := os.MkdirAll(filepath.Dir(linkPath), 0o755); err != nil {
			t.Fatalf("mkdir .claude: %v", err)
		}
		if err := os.Symlink(wantDefault, linkPath); err != nil {
			if runtime.GOOS == "windows" {
				t.Skipf("symlink unavailable on Windows: %v", err)
			}
			t.Fatalf("symlink CLAUDE.md: %v", err)
		}
		var subOut, subErr bytes.Buffer
		if err := cli.Run([]string{"instructions", "pull", "--file", linkPath}, nil, &subOut, &subErr); err != nil {
			t.Fatalf("instructions pull: %v", err)
		}
		info, err := os.Lstat(linkPath)
		if err != nil || info.Mode()&os.ModeSymlink == 0 {
			t.Fatalf("expected %s to remain a symlink, got mode=%v err=%v", linkPath, info.Mode(), err)
		}
		pulledBytes, err := os.ReadFile(wantDefault)
		if err != nil || string(pulledBytes) != st.instructions.ContentMD {
			t.Fatalf("pulled content = %q, want %q", string(pulledBytes), st.instructions.ContentMD)
		}
	})

	// Pull updates target file through dangling symlink without breaking symlink.
	t.Run("pull_preserves_dangling_symlink", func(t *testing.T) {
		danglingTarget := filepath.Join(fakeHome, ".gemini", "dangling-target.md")
		danglingLink := filepath.Join(fakeHome, ".codex", "AGENTS.md")
		if err := os.MkdirAll(filepath.Dir(danglingLink), 0o755); err != nil {
			t.Fatalf("mkdir .codex: %v", err)
		}
		if err := os.Symlink(danglingTarget, danglingLink); err != nil {
			if runtime.GOOS == "windows" {
				t.Skipf("symlink unavailable on Windows: %v", err)
			}
			t.Fatalf("symlink dangling AGENTS.md: %v", err)
		}
		var subOut, subErr bytes.Buffer
		if err := cli.Run([]string{"instructions", "pull", "--file", danglingLink}, nil, &subOut, &subErr); err != nil {
			t.Fatalf("instructions pull dangling: %v", err)
		}
		danglingInfo, err := os.Lstat(danglingLink)
		if err != nil || danglingInfo.Mode()&os.ModeSymlink == 0 {
			t.Fatalf("expected %s to remain a symlink", danglingLink)
		}
		danglingBytes, err := os.ReadFile(danglingTarget)
		if err != nil || string(danglingBytes) != st.instructions.ContentMD {
			t.Fatalf("dangling pulled content = %q, want %q", string(danglingBytes), st.instructions.ContentMD)
		}
	})

	// Get prints instructions markdown to stdout.
	out.Reset()
	if err := cli.Run([]string{"instructions", "get"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("instructions get: %v", err)
	}
	if out.String() != st.instructions.ContentMD {
		t.Fatalf("instructions get = %q, want %q", out.String(), st.instructions.ContentMD)
	}

	// Learnings list includes scope and content, save (with project, inline and from file), project assign, rejects conflicting flags, and delete.
	out.Reset()
	if err := cli.Run([]string{"learnings", "list", "--project", "krakozhia", "--include-general", "--languages", "go,rust", "--include-agnostic", "--category", "discussion", "--status", "all"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings list: %v", err)
	}
	if !strings.Contains(out.String(), "[general/discussion] prefer-proven-answers") || !strings.Contains(out.String(), "[general/engineering langs=go] go-named-structs") || !strings.Contains(out.String(), "Verify claims before answering.") ||
		!strings.Contains(st.lastLearningQuery, "status=all") || !strings.Contains(st.lastLearningQuery, "category=discussion") ||
		!strings.Contains(st.lastLearningQuery, "project=krakozhia") || !strings.Contains(st.lastLearningQuery, "include_general=true") ||
		!strings.Contains(st.lastLearningQuery, "languages=go%2Crust") || !strings.Contains(st.lastLearningQuery, "include_agnostic=true") {
		t.Fatalf("learnings list out=%q query=%q", out.String(), st.lastLearningQuery)
	}
	if err := cli.Run([]string{
		"learnings", "save",
		"--id", "both", "--category", "style", "--title", "Both",
		"--content", "inline", "--file", wantDefault,
	}, nil, &out, &errBuf); err == nil {
		t.Fatalf("expected error when both --content and --file are specified")
	}

	out.Reset()
	errBuf.Reset()
	if err := cli.Run([]string{
		"learnings", "save",
		"--id", "discuss-proposals",
		"--project", "krakozhia",
		"--languages", "Golang, c",
		"--category", "discussion",
		"--title", "Discuss proposals",
		"--content", "Present trade-offs before coding.",
		"--evidence", "User request",
	}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings save: %v", err)
	}
	if len(st.savedLearnings) != 1 || st.savedLearnings[0].ID != "discuss-proposals" || st.savedLearnings[0].Project != "krakozhia" ||
		!slices.Equal(st.savedLearnings[0].Languages, []string{"c", "go"}) ||
		!strings.Contains(out.String(), "saved learning discuss-proposals (krakozhia,") ||
		strings.Contains(errBuf.String(), "warning:") {
		t.Fatalf("learnings save out=%q err=%q saved=%+v", out.String(), errBuf.String(), st.savedLearnings)
	}

	out.Reset()
	errBuf.Reset()
	if err := cli.Run([]string{
		"learnings", "save",
		"--id", "long-rule",
		"--category", "workflow",
		"--title", "Long rule",
		"--content", strings.Repeat("z", store.MaxRecommendedLearningRunes+1),
	}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings save long: %v", err)
	}
	if !strings.Contains(out.String(), "saved learning long-rule (general,") ||
		!strings.Contains(errBuf.String(), "warning:") ||
		!strings.Contains(errBuf.String(), "recommended max 600") {
		t.Fatalf("learnings save long out=%q err=%q", out.String(), errBuf.String())
	}
	errBuf.Reset()

	contentFile := filepath.Join(t.TempDir(), "learning.md")
	if err := os.WriteFile(contentFile, []byte("Read content from file.\n"), 0o600); err != nil {
		t.Fatalf("write learning file: %v", err)
	}
	out.Reset()
	if err := cli.Run([]string{
		"learnings", "save",
		"--id", "from-file",
		"--category", "style",
		"--title", "From file",
		"--file", contentFile,
	}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings save --file: %v", err)
	}
	if len(st.savedLearnings) != 3 || st.savedLearnings[2].Content != "Read content from file.\n" {
		t.Fatalf("learnings save --file saved=%+v", st.savedLearnings)
	}

	out.Reset()
	if err := cli.Run([]string{"learnings", "approve", "discuss-proposals"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings approve: %v", err)
	}
	if len(st.statusUpdates) != 1 || st.statusUpdates[0].ID != "discuss-proposals" || st.statusUpdates[0].Status != "active" ||
		!strings.Contains(out.String(), "approved learning discuss-proposals (active)") {
		t.Fatalf("learnings approve out=%q updates=%+v", out.String(), st.statusUpdates)
	}

	out.Reset()
	if err := cli.Run([]string{"learnings", "reject", "from-file"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings reject: %v", err)
	}
	if len(st.statusUpdates) != 2 || st.statusUpdates[1].ID != "from-file" || st.statusUpdates[1].Status != "rejected" ||
		!strings.Contains(out.String(), "rejected learning from-file (rejected)") {
		t.Fatalf("learnings reject out=%q updates=%+v", out.String(), st.statusUpdates)
	}

	if err := cli.Run([]string{"learnings", "approve"}, nil, &out, &errBuf); err == nil {
		t.Fatalf("expected usage error when approve id is missing")
	}
	if err := cli.Run([]string{"learnings", "reject"}, nil, &out, &errBuf); err == nil {
		t.Fatalf("expected usage error when reject id is missing")
	}

	out.Reset()
	if err := cli.Run([]string{"learnings", "project", "discuss-proposals", "rapira"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings project: %v", err)
	}
	if len(st.projectUpdates) != 1 || st.projectUpdates[0].ID != "discuss-proposals" || st.projectUpdates[0].Project != "rapira" ||
		!strings.Contains(out.String(), "updated learning discuss-proposals (project=rapira)") {
		t.Fatalf("learnings project out=%q updates=%+v", out.String(), st.projectUpdates)
	}
	out.Reset()
	if err := cli.Run([]string{"learnings", "project", "discuss-proposals", "general"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings project general: %v", err)
	}
	if len(st.projectUpdates) != 2 || !strings.Contains(out.String(), "updated learning discuss-proposals (project=general)") {
		t.Fatalf("learnings project general out=%q updates=%+v", out.String(), st.projectUpdates)
	}
	if err := cli.Run([]string{"learnings", "project", "discuss-proposals"}, nil, &out, &errBuf); err == nil {
		t.Fatalf("expected usage error when project arg is missing")
	}

	out.Reset()
	if err := cli.Run([]string{"learnings", "languages", "discuss-proposals", "Golang,rs"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings languages: %v", err)
	}
	if len(st.languageUpdates) != 1 || !slices.Equal(st.languageUpdates[0].Languages, []string{"go", "rust"}) ||
		!strings.Contains(out.String(), "updated learning discuss-proposals (languages=go,rust)") {
		t.Fatalf("learnings languages out=%q updates=%+v", out.String(), st.languageUpdates)
	}
	out.Reset()
	if err := cli.Run([]string{"learnings", "languages", "discuss-proposals", "none"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings languages none: %v", err)
	}
	if len(st.languageUpdates) != 2 || len(st.languageUpdates[1].Languages) != 0 ||
		!strings.Contains(out.String(), "updated learning discuss-proposals (languages=none)") {
		t.Fatalf("learnings languages none out=%q updates=%+v", out.String(), st.languageUpdates)
	}
	if err := cli.Run([]string{"learnings", "languages", "discuss-proposals"}, nil, &out, &errBuf); err == nil {
		t.Fatalf("expected usage error when languages arg is missing")
	}

	out.Reset()
	if err := cli.Run([]string{"learnings", "delete", "discuss-proposals"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("learnings delete: %v", err)
	}
	if len(st.deletedLearnings) != 1 || st.deletedLearnings[0] != "discuss-proposals" {
		t.Fatalf("learnings delete = %v", st.deletedLearnings)
	}
}

func TestCLIProjectCommands(t *testing.T) {
	type aliasReq struct {
		Alias     string `json:"alias"`
		Canonical string `json:"canonical"`
	}
	type mergeReq struct {
		From string `json:"from"`
		To   string `json:"to"`
	}
	var (
		gotMerges  []mergeReq
		gotAliases []aliasReq
		gotDeleted []string
	)
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Header.Get("Authorization") != "Bearer test-token" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/projects/merge":
			var req mergeReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			gotMerges = append(gotMerges, req)
			_ = json.NewEncoder(w).Encode(store.MergeProjectResult{
				From:                  req.From,
				To:                    req.To,
				DocumentsMoved:        2,
				DocumentsDeduplicated: 1,
				DocumentsRenamed: []store.RenamedDocument{
					{FromID: req.From + "/design", ToID: req.To + "/design-" + req.From},
				},
				RoadmapsDropped:   1,
				NotesMoved:        3,
				BenchmarksMoved:   1,
				ChatsMoved:        4,
				GitHubReposMoved:  1,
				ProjectReposMoved: 1,
				GitHubItemsMoved:  5,
				JobsMoved:         6,
				BriefDeleted:      true,
			})
		case r.Method == http.MethodGet && r.URL.Path == "/api/v1/projects/aliases":
			_ = json.NewEncoder(w).Encode(map[string]any{
				"aliases": []store.ProjectAlias{
					{Alias: "core", Canonical: "rapira"},
					{Alias: "rapira-core", Canonical: "rapira"},
				},
			})
		case r.Method == http.MethodPost && r.URL.Path == "/api/v1/projects/aliases":
			var req aliasReq
			if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			gotAliases = append(gotAliases, req)
			_ = json.NewEncoder(w).Encode(store.ProjectAlias{
				Alias:     req.Alias,
				Canonical: req.Canonical,
			})
		case r.Method == http.MethodDelete && r.URL.Path == "/api/v1/projects/aliases":
			alias := r.URL.Query().Get("alias")
			gotDeleted = append(gotDeleted, alias)
			_ = json.NewEncoder(w).Encode(map[string]string{"deleted": alias})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer api.Close()

	setupTestEnv(t, api.URL, "test-token")

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"project", "merge", "core", "rapira"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("project merge: %v", err)
	}
	if len(gotMerges) != 1 || gotMerges[0].From != "core" || gotMerges[0].To != "rapira" {
		t.Fatalf("gotMerges = %+v", gotMerges)
	}
	if !strings.Contains(out.String(), "merged core -> rapira") ||
		!strings.Contains(out.String(), "renamed core/design -> rapira/design-core") {
		t.Fatalf("project merge output = %q", out.String())
	}

	// Leading-dash legacy Claude folder slug works without flag parsing errors.
	out.Reset()
	if err := cli.Run([]string{"project", "merge", "-home-valery-projects-rapira-core", "rapira"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("project merge leading dash: %v", err)
	}
	if len(gotMerges) != 2 || gotMerges[1].From != "-home-valery-projects-rapira-core" {
		t.Fatalf("gotMerges leading dash = %+v", gotMerges)
	}

	out.Reset()
	if err := cli.Run([]string{"project", "aliases"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("project aliases: %v", err)
	}
	if !strings.Contains(out.String(), "core -> rapira\n") || !strings.Contains(out.String(), "rapira-core -> rapira\n") {
		t.Fatalf("project aliases output = %q", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"project", "alias", "rapira-core", "rapira"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("project alias: %v", err)
	}
	if len(gotAliases) != 1 || gotAliases[0].Alias != "rapira-core" || gotAliases[0].Canonical != "rapira" ||
		!strings.Contains(out.String(), "aliased rapira-core -> rapira") {
		t.Fatalf("project alias out=%q got=%+v", out.String(), gotAliases)
	}

	out.Reset()
	if err := cli.Run([]string{"project", "unalias", "rapira-core"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("project unalias: %v", err)
	}
	if len(gotDeleted) != 1 || gotDeleted[0] != "rapira-core" || !strings.Contains(out.String(), "removed alias rapira-core") {
		t.Fatalf("project unalias out=%q got=%+v", out.String(), gotDeleted)
	}

	usageCases := []struct {
		name string
		args []string
	}{
		{name: "missing subcommand", args: []string{"project"}},
		{name: "unknown subcommand", args: []string{"project", "unknown"}},
		{name: "merge missing target", args: []string{"project", "merge", "core"}},
		{name: "alias missing canonical", args: []string{"project", "alias", "core"}},
		{name: "unalias missing alias", args: []string{"project", "unalias"}},
		{name: "aliases unexpected arg", args: []string{"project", "aliases", "extra"}},
	}
	for _, tc := range usageCases {
		t.Run("usage/"+tc.name, func(t *testing.T) {
			out.Reset()
			if err := cli.Run(tc.args, nil, &out, &errBuf); err == nil {
				t.Fatalf("cli.Run(%v) returned nil, want usage error", tc.args)
			}
		})
	}
}

func TestCLIReviewRegressions(t *testing.T) {
	st := &fakeServerState{
		hashes:        map[string]string{"-proj/gone": "old-hash"},
		syncNotesErrs: []string{"delete: db unavailable"},
		searchResponse: server.SearchResponse{
			Hits: []store.SearchHit{
				{
					Kind:      "note",
					ID:        "-other/n1",
					Project:   "-other",
					Type:      "reference",
					Title:     "Note 1",
					Distance:  new(0.20),
					UpdatedAt: time.Date(2026, 12, 1, 0, 0, 0, 0, time.UTC),
				},
			},
		},
	}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, stateDir, _ := setupTestEnv(t, srv.URL, "secret-tok")

	// 1. Failed delete in sync retains deleted ID in manifest.json and counts in skipped.
	manifestPath := filepath.Join(stateDir, "manifest.json")
	if err := os.WriteFile(manifestPath, []byte(`{"hashes":{"-proj/gone":"old-hash"}}`), 0o600); err != nil {
		t.Fatalf("write manifest: %v", err)
	}
	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("sync: %v", err)
	}
	if !strings.Contains(out.String(), "skipped=1") {
		t.Fatalf("sync output = %q, want skipped=1", out.String())
	}
	rawManifest, err := os.ReadFile(manifestPath)
	if err != nil {
		t.Fatalf("read manifest: %v", err)
	}
	if !strings.Contains(string(rawManifest), "-proj/gone") {
		t.Fatalf("manifest dropped failed delete ID: %s", rawManifest)
	}

	// 2. Traversal session_id ".." in recall does not create a session file outside sessions/.
	out.Reset()
	errBuf.Reset()
	recallIn := `{"session_id":"..","transcript_path":"/home/valery/.claude/projects/-curr/a.jsonl","prompt":"How does pgvector exact search behave under load?"}`
	if err := cli.Run([]string{"recall"}, strings.NewReader(recallIn), &out, &errBuf); err != nil {
		t.Fatalf("recall with dotdot session_id: %v", err)
	}
	if _, err := os.Stat(filepath.Join(stateDir, "sessions")); err == nil {
		t.Fatalf("recall with traversal session_id unexpectedly created sessions directory")
	}

	// 3. Flag-only subcommands reject unexpected positional arguments and malformed numeric flags.
	argCases := []struct {
		name string
		args []string
	}{
		{name: "sync rejects extra arg", args: []string{"sync", "extra"}},
		{name: "sync-github rejects extra arg", args: []string{"sync-github", "extra"}},
		{name: "list rejects extra arg", args: []string{"list", "extra"}},
		{name: "bench query rejects extra arg", args: []string{"bench", "query", "extra"}},
		{name: "bench record rejects garbage delta", args: []string{"bench", "record", "--project", "p", "--suite", "s", "--metric", "m", "--value", "1", "--unit", "ms", "--delta", "1.5abc"}},
		{name: "sync-chats rejects extra arg", args: []string{"sync-chats", "extra"}},
		{name: "sync-chats rejects negative limit", args: []string{"sync-chats", "--limit", "-1"}},
		{name: "sync-chats rejects zero since duration", args: []string{"sync-chats", "--since", "0s"}},
	}
	for _, tc := range argCases {
		t.Run(tc.name, func(t *testing.T) {
			out.Reset()
			errBuf.Reset()
			if err := cli.Run(tc.args, nil, &out, &errBuf); err == nil {
				t.Fatalf("cli.Run(%v) returned nil, want error", tc.args)
			}
		})
	}
}

func TestRecallFailsOpenOnErrors(t *testing.T) {
	validPayload := `{"session_id":"s-failopen","transcript_path":"/home/valery/.claude/projects/-curr/a.jsonl","prompt":"How does pgvector exact search behave under load?"}`

	cases := []struct {
		name         string
		configJSON   string
		stdin        string
		wantErrInLog bool
	}{
		{
			name:         "missing config fails open and logs error",
			configJSON:   "",
			stdin:        validPayload,
			wantErrInLog: true,
		},
		{
			name:         "unreachable server fails open and logs error",
			configJSON:   `{"url":"http://127.0.0.1:1","token":"secret-tok"}`,
			stdin:        validPayload,
			wantErrInLog: true,
		},
		{
			name:         "malformed hook stdin fails open and logs error",
			configJSON:   `{"url":"http://127.0.0.1:1","token":"secret-tok"}`,
			stdin:        `{not-json`,
			wantErrInLog: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tmp := t.TempDir()
			cfgPath := filepath.Join(tmp, "config.json")
			stateDir := filepath.Join(tmp, "state")
			if tc.configJSON != "" {
				if err := os.WriteFile(cfgPath, []byte(tc.configJSON), 0o600); err != nil {
					t.Fatalf("write config: %v", err)
				}
			}
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_API_TOKEN", "")
			t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)
			t.Setenv("KRAKOZHIA_PROJECTS_DIR", filepath.Join(tmp, "projects"))

			var out, errBuf bytes.Buffer
			if err := cli.Run([]string{"recall"}, strings.NewReader(tc.stdin), &out, &errBuf); err != nil {
				t.Fatalf("recall returned error %v, want fail-open nil", err)
			}
			if out.Len() != 0 {
				t.Fatalf("recall stdout = %q, want empty on fail-open", out.String())
			}
			logBytes, err := os.ReadFile(filepath.Join(stateDir, "recall.jsonl"))
			if err != nil {
				t.Fatalf("read recall.jsonl: %v", err)
			}
			var entry struct {
				Error string `json:"error"`
			}
			if err := json.Unmarshal(bytes.TrimSpace(logBytes), &entry); err != nil {
				t.Fatalf("decode recall.jsonl: %v", err)
			}
			if tc.wantErrInLog && entry.Error == "" {
				t.Fatalf("expected non-empty error in recall.jsonl, got %s", logBytes)
			}
		})
	}
}

func TestSyncIncompleteScanPreservesServerNotes(t *testing.T) {
	st := &fakeServerState{hashes: map[string]string{}}
	srv := newTestAPIServer(t, "secret-tok", st)
	defer srv.Close()
	_, stateDir, projectsDir := setupTestEnv(t, srv.URL, "secret-tok")

	memDir := filepath.Join(projectsDir, "-proj", "memory")
	if err := os.MkdirAll(memDir, 0o755); err != nil {
		t.Fatalf("mkdir memory: %v", err)
	}
	alphaPath := filepath.Join(memDir, "alpha.md")
	validAlpha := "---\nname: alpha\ndescription: valid note\nmetadata:\n  type: project\n---\nbody\n"
	if err := os.WriteFile(alphaPath, []byte(validAlpha), 0o600); err != nil {
		t.Fatalf("write valid alpha: %v", err)
	}

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("initial sync: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 1 || len(st.syncedBatches[0].Notes) != 1 {
		t.Fatalf("initial batches = %+v, want 1 note upload", st.syncedBatches)
	}
	manifestPath := filepath.Join(stateDir, "manifest.json")
	initRaw, err := os.ReadFile(manifestPath)
	if err != nil {
		t.Fatalf("read initial manifest: %v", err)
	}
	var initManifest struct {
		Hashes map[string]string `json:"hashes"`
	}
	if err := json.Unmarshal(initRaw, &initManifest); err != nil || initManifest.Hashes["-proj/alpha"] == "" {
		t.Fatalf("initial manifest hashes = %+v (err=%v), want -proj/alpha", initManifest, err)
	}
	st.hashes["-proj/alpha"] = initManifest.Hashes["-proj/alpha"]

	// 1. Malformed/unfinished frontmatter skips upload without deleting the server note or dropping its manifest entry.
	out.Reset()
	errBuf.Reset()
	if err := os.WriteFile(alphaPath, []byte("---\nname: alpha\n"), 0o600); err != nil {
		t.Fatalf("write malformed alpha: %v", err)
	}
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("malformed sync: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 1 {
		t.Fatalf("expected no delete/upsert batch on malformed frontmatter, got %d total batches", len(st.syncedBatches))
	}
	if !strings.Contains(out.String(), "skipped=1") {
		t.Fatalf("malformed sync output = %q, want skipped=1", out.String())
	}
	rawManifest, err := os.ReadFile(manifestPath)
	if err != nil || !strings.Contains(string(rawManifest), "-proj/alpha") {
		t.Fatalf("manifest after malformed scan = %q (err=%v), want -proj/alpha retained", string(rawManifest), err)
	}

	// 2. Uploading another valid note (beta) while alpha stays malformed exercises the batch-sync path cleanly without deleting alpha.
	betaPath := filepath.Join(memDir, "beta.md")
	validBeta := "---\nname: beta\ndescription: batch upload\nmetadata:\n  type: project\n---\nbody beta\n"
	if err := os.WriteFile(betaPath, []byte(validBeta), 0o600); err != nil {
		t.Fatalf("write valid beta: %v", err)
	}
	out.Reset()
	errBuf.Reset()
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("batch upload with malformed sibling: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 2 || len(st.syncedBatches[1].Notes) != 1 || st.syncedBatches[1].Notes[0].ID != "-proj/beta" || len(st.syncedBatches[1].DeleteIDs) != 0 {
		t.Fatalf("batch 2 = %+v, want single beta upload with zero DeleteIDs", st.syncedBatches)
	}
	rawManifest, err = os.ReadFile(manifestPath)
	if err != nil || !strings.Contains(string(rawManifest), "-proj/alpha") || !strings.Contains(string(rawManifest), "-proj/beta") {
		t.Fatalf("manifest after batch sync with malformed sibling = %q (err=%v), want both alpha and beta", string(rawManifest), err)
	}
	if err := os.Remove(betaPath); err != nil {
		t.Fatalf("remove beta: %v", err)
	}

	// 3. Unavailable root directory marks scan incomplete and preserves both server note and manifest.
	out.Reset()
	errBuf.Reset()
	missingRoot := filepath.Join(t.TempDir(), "unmounted")
	t.Setenv("KRAKOZHIA_PROJECTS_DIR", missingRoot)
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("missing root sync: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 2 {
		t.Fatalf("expected no delete batch when root is missing, got %d batches", len(st.syncedBatches))
	}
	rawManifest, err = os.ReadFile(manifestPath)
	if err != nil || !strings.Contains(string(rawManifest), "-proj/alpha") {
		t.Fatalf("manifest after unavailable root = %q (err=%v), want -proj/alpha retained", string(rawManifest), err)
	}

	// 4. Restoring valid root and deleting alpha.md removes it after a complete scan.
	t.Setenv("KRAKOZHIA_PROJECTS_DIR", projectsDir)
	if err := os.Remove(alphaPath); err != nil {
		t.Fatalf("remove alpha: %v", err)
	}
	out.Reset()
	errBuf.Reset()
	if err := cli.Run([]string{"sync"}, nil, &out, &errBuf); err != nil {
		t.Fatalf("intentional delete sync: %v (%s)", err, errBuf.String())
	}
	if len(st.syncedBatches) != 3 || len(st.syncedBatches[2].DeleteIDs) != 1 || st.syncedBatches[2].DeleteIDs[0] != "-proj/alpha" {
		t.Fatalf("delete batch = %+v, want [-proj/alpha]", st.syncedBatches)
	}
	rawManifest, err = os.ReadFile(manifestPath)
	if err != nil || strings.Contains(string(rawManifest), "-proj/alpha") {
		t.Fatalf("manifest after intentional delete = %q (err=%v), want -proj/alpha removed", string(rawManifest), err)
	}
}

func TestRecallGate(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name      string
		hit       store.SearchHit
		maxDist   float64
		minText   float64
		minRerank float64
		want      bool
	}{
		{
			name:      "passes vector distance floor",
			hit:       store.SearchHit{Distance: new(0.35), TextScore: new(0.10)},
			maxDist:   0.42,
			minText:   0.75,
			minRerank: 0.0,
			want:      true,
		},
		{
			name:      "passes lexical score floor",
			hit:       store.SearchHit{Distance: new(0.60), TextScore: new(0.80)},
			maxDist:   0.42,
			minText:   0.75,
			minRerank: 0.0,
			want:      true,
		},
		{
			name:      "blocks superseded document even with strong scores",
			hit:       store.SearchHit{Distance: new(0.10), TextScore: new(1.00), RerankScore: new(5.0), SupersededBy: "proj/v2"},
			maxDist:   0.42,
			minText:   0.75,
			minRerank: 0.0,
			want:      false,
		},
		{
			name:      "rerank logit rejects false positive even when distance and text passed",
			hit:       store.SearchHit{Distance: new(0.30), TextScore: new(0.85), RerankScore: new(-2.5)},
			maxDist:   0.42,
			minText:   0.75,
			minRerank: 0.0,
			want:      false,
		},
		{
			name:      "rerank logit admits relevant hit above threshold",
			hit:       store.SearchHit{Distance: new(0.55), TextScore: new(0.30), RerankScore: new(1.8)},
			maxDist:   0.42,
			minText:   0.75,
			minRerank: 0.0,
			want:      true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := cli.RecallGate(&tc.hit, tc.maxDist, tc.minText, tc.minRerank); got != tc.want {
				t.Fatalf("RecallGate() = %v, want %v", got, tc.want)
			}
		})
	}
}

func TestEvalNDCGDegradedAndRerankGate(t *testing.T) {
	now := time.Date(2026, 12, 13, 0, 0, 0, 0, time.UTC)
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/v1/search" {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		var req server.SearchRequest
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		var resp server.SearchResponse
		switch req.Query {
		case "clean positive":
			if req.Rerank {
				resp = server.SearchResponse{
					Hits: []store.SearchHit{
						{Kind: "note", ID: "-p/rel", Distance: new(0.30), TextScore: new(0.80), RerankScore: new(3.5), UpdatedAt: now},
					},
				}
			} else {
				resp = server.SearchResponse{
					Hits: []store.SearchHit{
						{Kind: "note", ID: "-p/noise", Distance: new(0.25), TextScore: new(0.85), UpdatedAt: now},
						{Kind: "note", ID: "-p/rel", Distance: new(0.30), TextScore: new(0.80), UpdatedAt: now},
					},
				}
			}
		case "clean negative":
			if req.Rerank {
				resp = server.SearchResponse{
					Hits: []store.SearchHit{
						{Kind: "note", ID: "-p/fp", Distance: new(0.30), TextScore: new(0.85), RerankScore: new(-3.0), UpdatedAt: now},
					},
				}
			} else {
				resp = server.SearchResponse{
					Hits: []store.SearchHit{
						{Kind: "note", ID: "-p/fp", Distance: new(0.30), TextScore: new(0.85), UpdatedAt: now},
					},
				}
			}
		case "degraded positive":
			resp = server.SearchResponse{
				Degraded: req.Form != store.FormText,
				Hits:     []store.SearchHit{},
			}
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(resp)
	}))
	defer srv.Close()
	setupTestEnv(t, srv.URL, "tok")

	testset := filepath.Join(t.TempDir(), "eval.jsonl")
	lines := strings.Join([]string{
		`{"prompt":"clean positive","project":"-p","relevant":["-p/rel"]}`,
		`{"prompt":"clean negative","project":"-p","relevant":[]}`,
		`{"prompt":"degraded positive","project":"-p","relevant":["-p/rel"]}`,
	}, "\n") + "\n"
	if err := os.WriteFile(testset, []byte(lines), 0o600); err != nil {
		t.Fatalf("write testset: %v", err)
	}

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"eval", "--rerank", "--min-rerank-score", "0.0", testset}, nil, &out, &errBuf); err != nil {
		t.Fatalf("eval --rerank: %v (%s)", err, errBuf.String())
	}
	got := out.String()
	if !strings.Contains(got, "ndcg@3") || !strings.Contains(got, "degraded") {
		t.Fatalf("eval output missing ndcg@3 or degraded columns:\n%s", got)
	}
	// hybrid+rerank should report 1/3 degraded, 0/1 false injections (blocked by rerank logit -3.0), and clean ndcg 1.000.
	var hybridFields, rerankFields []string
	for line := range strings.SplitSeq(got, "\n") {
		fields := strings.Fields(line)
		if len(fields) == 0 {
			continue
		}
		switch fields[0] {
		case "hybrid":
			hybridFields = fields
		case "hybrid+rerank":
			rerankFields = fields
		}
	}
	if len(hybridFields) < 7 || hybridFields[1] != "1.000" || hybridFields[2] != "0.500" || hybridFields[3] != "0.631" || hybridFields[4] != "1/1" || hybridFields[6] != "1/3" {
		t.Fatalf("unexpected hybrid summary fields: %v\nfull output:\n%s", hybridFields, got)
	}
	if len(rerankFields) < 16 || rerankFields[1] != "1.000" || rerankFields[2] != "1.000" || rerankFields[3] != "1.000" || rerankFields[4] != "0/1" || rerankFields[6] != "1/3" || rerankFields[14] != "3.500" || rerankFields[15] != "-3.000" {
		t.Fatalf("unexpected hybrid+rerank summary fields: %v\nfull output:\n%s", rerankFields, got)
	}
}
