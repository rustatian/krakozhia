package cli_test

import (
	"bytes"
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/cli"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeResourcesKnowledgeServer struct {
	pb.UnimplementedKnowledgeServiceServer
	sample      *pb.Resource
	savedReq    *pb.SaveResourceRequest
	lastListReq *pb.ListResourcesRequest
	deletedID   string
	now         time.Time
}

func (s *fakeResourcesKnowledgeServer) SaveResource(_ context.Context, req *pb.SaveResourceRequest) (*pb.SaveResourceResponse, error) {
	s.savedReq = req
	return &pb.SaveResourceResponse{Resource: s.sample}, nil
}

func (s *fakeResourcesKnowledgeServer) ListResources(_ context.Context, req *pb.ListResourcesRequest) (*pb.ListResourcesResponse, error) {
	s.lastListReq = req
	return &pb.ListResourcesResponse{Resources: []*pb.Resource{s.sample}}, nil
}

func (s *fakeResourcesKnowledgeServer) GetResource(_ context.Context, _ *pb.GetResourceRequest) (*pb.GetResourceResponse, error) {
	return &pb.GetResourceResponse{Resource: s.sample}, nil
}

func (s *fakeResourcesKnowledgeServer) DeleteResource(_ context.Context, req *pb.DeleteResourceRequest) (*pb.DeleteResourceResponse, error) {
	s.deletedID = req.GetId()
	return &pb.DeleteResourceResponse{Deleted: req.GetId()}, nil
}

func (s *fakeResourcesKnowledgeServer) Search(_ context.Context, _ *pb.SearchRequest) (*pb.SearchResponse, error) {
	return &pb.SearchResponse{
		Hits: []*pb.SearchHit{
			{
				Kind:        "resource",
				Id:          s.sample.GetId(),
				Type:        "resource",
				Title:       s.sample.GetTitle(),
				HeadingPath: "rust | benchmarking performance",
				Description: s.sample.GetWhenToRead(),
				Snippet:     s.sample.GetWhenToRead(),
				Url:         s.sample.GetUrl(),
				UpdatedAt:   timestamppb.New(s.now),
			},
		},
	}, nil
}

func TestResourcesCLICommandsAndSearchFormatting(t *testing.T) {
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)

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
	fakeSrv := &fakeResourcesKnowledgeServer{
		now: now,
		sample: &pb.Resource{
			Id:         sample.ID,
			Languages:  slices.Clone(sample.Languages),
			Topics:     slices.Clone(sample.Topics),
			Title:      sample.Title,
			Url:        sample.URL,
			WhenToRead: sample.WhenToRead,
			Notes:      sample.Notes,
			UpdatedAt:  timestamppb.New(now),
		},
	}

	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+target+`","token":"secret-token","source_agent":"antigravity"}`), 0o600); err != nil {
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
	if fakeSrv.savedReq.GetId() != sample.ID || !slices.Equal(fakeSrv.savedReq.GetLanguages(), []string{"rust"}) ||
		len(fakeSrv.savedReq.GetTopics()) != 2 || fakeSrv.savedReq.GetNotes() != sample.Notes || fakeSrv.savedReq.GetSourceAgent() != "antigravity" {
		t.Fatalf("savedReq = %+v", fakeSrv.savedReq)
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
	if fakeSrv.lastListReq.GetProject() != "rapira" || !fakeSrv.lastListReq.GetIncludeGeneral() ||
		!slices.Equal(fakeSrv.lastListReq.GetLanguages(), []string{"rust"}) || !fakeSrv.lastListReq.GetIncludeAgnostic() ||
		!slices.Equal(fakeSrv.lastListReq.GetTopics(), []string{"benchmarking"}) || fakeSrv.lastListReq.GetQ() != "cachegrind" ||
		fakeSrv.lastListReq.GetLimit() != 25 {
		t.Fatalf("list req = %+v", fakeSrv.lastListReq)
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
	if fakeSrv.deletedID != sample.ID || !strings.Contains(stdout.String(), "deleted resource "+sample.ID) {
		t.Fatalf("delete id=%q out=%q", fakeSrv.deletedID, stdout.String())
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

	var lastResReq *pb.ListResourcesRequest
	fakeSrv := &fakeLearningsHookServer{
		onResources: func(req *pb.ListResourcesRequest) {
			lastResReq = req
		},
	}
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, fakeSrv)
	})

	writeCfg := func(grpcTarget string) {
		t.Helper()
		if err := os.WriteFile(cfgPath, []byte(`{"url":"https://kb.test","grpc_url":"`+grpcTarget+`","token":"secret-token"}`), 0o600); err != nil {
			t.Fatalf("write config: %v", err)
		}
	}
	writeCfg(target)

	sampleRes := store.Resource{
		ID:         "rust-perf-book-benchmarking",
		Languages:  []string{"rust"},
		Topics:     []string{"benchmarking"},
		Title:      "The Rust Performance Book: Benchmarking",
		URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead: "Read before writing or interpreting Rust benchmarks.",
	}

	// Case 1: resources only (zero learnings) still emits SessionStart systemMessage and caches output.
	fakeSrv.mu.Lock()
	fakeSrv.respRows = nil
	fakeSrv.respResources = []store.Resource{sampleRes}
	fakeSrv.mu.Unlock()

	stdin := `{"hookEventName":"SessionStart","cwd":` + mustJSONQuote(t, rustRepo) + `,"workspacePaths":[` + mustJSONQuote(t, rustRepo) + `]}`
	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, strings.NewReader(stdin), &out, &errBuf); err != nil {
		t.Fatalf("hook resources-only: %v", err)
	}
	fakeSrv.mu.Lock()
	gotResReq := lastResReq
	fakeSrv.mu.Unlock()
	if gotResReq.GetProject() != "rapira" || !gotResReq.GetIncludeGeneral() ||
		!slices.Equal(gotResReq.GetLanguages(), []string{"rust"}) || !gotResReq.GetIncludeAgnostic() ||
		gotResReq.GetLimit() != 30 {
		t.Fatalf("resources req = %+v", gotResReq)
	}
	if !strings.Contains(out.String(), "### Curated Reading Resources") ||
		!strings.Contains(out.String(), sampleRes.URL) ||
		!strings.Contains(out.String(), "Active krakozhia learnings loaded") {
		t.Fatalf("resources-only hook output = %q", out.String())
	}

	// Case 2: server goes offline and hook serves cached curated resources cleanly.
	writeCfg("grpc://127.0.0.1:1")
	out.Reset()
	if err := cli.Run([]string{"learnings", "hook", "--format", "antigravity"}, strings.NewReader(stdin), &out, &errBuf); err != nil {
		t.Fatalf("hook offline cache: %v", err)
	}
	if !strings.Contains(out.String(), sampleRes.URL) {
		t.Fatalf("offline cached hook output missing resource URL: %q", out.String())
	}
}
