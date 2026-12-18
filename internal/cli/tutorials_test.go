package cli_test

import (
	"bytes"
	"context"
	json "encoding/json/v2"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/cli"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/secrets"
)

func runGitTestCmd(t *testing.T, dir string, args ...string) {
	t.Helper()
	cmd := exec.Command("git", append([]string{"-C", dir}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v: %v\n%s", args, err, out)
	}
}

func setupCLITestConfig(t *testing.T, serverTarget string) {
	t.Helper()
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	cfgBody, _ := json.Marshal(map[string]any{
		"url":          "https://kb.test",
		"grpc_url":     serverTarget,
		"token":        "test-token",
		"source_agent": "antigravity",
	})
	if err := os.WriteFile(cfgPath, cfgBody, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_GRPC_URL", "")
}

type fakeCLITutorialServer struct {
	pb.UnimplementedTutorialServiceServer
	mu          sync.Mutex
	createdReq  *pb.CreateTutorialRequest
	pushedSteps []*pb.TutorialStepUploadInput
	deletedID   string
}

func (s *fakeCLITutorialServer) CreateTutorial(_ context.Context, req *pb.CreateTutorialRequest) (*pb.CreateTutorialResponse, error) {
	s.mu.Lock()
	s.createdReq = req
	s.mu.Unlock()
	return &pb.CreateTutorialResponse{
		Tutorial: &pb.TutorialSummary{
			Url: "https://kb.test/tutorials/tut_111",
			Tutorial: &pb.Tutorial{
				Id:      "tut_111",
				Project: "mini",
				Title:   "Mini Tutorial",
				Status:  pb.TutorialStatus_TUTORIAL_STATUS_GENERATING,
			},
		},
	}, nil
}

func (s *fakeCLITutorialServer) PushTutorialSteps(_ context.Context, req *pb.PushTutorialStepsRequest) (*pb.PushTutorialStepsResponse, error) {
	if req.GetTutorialId() != "tut_111" {
		return nil, status.Error(codes.NotFound, "not found")
	}
	s.mu.Lock()
	s.pushedSteps = req.GetSteps()
	s.mu.Unlock()
	return &pb.PushTutorialStepsResponse{
		TutorialId: "tut_111",
		Url:        "https://kb.test/tutorials/tut_111",
		Steps: []*pb.TutorialStepManifest{
			{
				StepIndex: 0,
				Title:     "Step 0: Initialize module",
				Files: []*pb.TutorialFileManifest{
					{Path: "go.mod", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, LineCount: 3, AddedLines: 3},
				},
			},
			{
				StepIndex: 1,
				Title:     "Step 1: Add entrypoint",
				Files: []*pb.TutorialFileManifest{
					{Path: "main.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, LineCount: 5, AddedLines: 5},
				},
			},
		},
	}, nil
}

func (s *fakeCLITutorialServer) ListTutorials(_ context.Context, _ *pb.ListTutorialsRequest) (*pb.ListTutorialsResponse, error) {
	return &pb.ListTutorialsResponse{
		Tutorials: []*pb.TutorialSummary{
			{
				Url: "https://kb.test/tutorials/tut_111",
				Tutorial: &pb.Tutorial{
					Id:      "tut_111",
					Project: "mini",
					Title:   "Mini Tutorial",
					Status:  pb.TutorialStatus_TUTORIAL_STATUS_READY,
				},
				StepCount:          2,
				CompletedStepCount: 1,
				OpenCommentCount:   0,
			},
		},
	}, nil
}

func (s *fakeCLITutorialServer) WatchTutorialEvents(req *pb.WatchTutorialEventsRequest, stream grpc.ServerStreamingServer[pb.WatchTutorialEventsResponse]) error {
	if req.GetTutorialId() != "tut_111" {
		return status.Error(codes.NotFound, "not found")
	}
	if req.GetRole() != pb.StreamRole_STREAM_ROLE_WATCHER {
		return status.Error(codes.InvalidArgument, "unexpected stream role")
	}
	if err := stream.Send(&pb.WatchTutorialEventsResponse{
		Payload: &pb.WatchTutorialEventsResponse_Event{
			Event: &pb.TutorialEvent{
				Event:      "tutorial.comment.created",
				TutorialId: "tut_111",
				StepIndex:  new(int32(1)),
				Comment: &pb.TutorialComment{
					Id:         7,
					TutorialId: "tut_111",
					StepIndex:  1,
					Author:     pb.CommentAuthor_COMMENT_AUTHOR_HUMAN,
					Body:       "Why println?",
					Status:     pb.CommentStatus_COMMENT_STATUS_OPEN,
				},
				NextAfterComment: 7,
			},
		},
	}); err != nil {
		return err
	}
	<-stream.Context().Done()
	return nil
}

func (s *fakeCLITutorialServer) DeleteTutorial(_ context.Context, req *pb.DeleteTutorialRequest) (*pb.DeleteTutorialResponse, error) {
	s.mu.Lock()
	s.deletedID = req.GetTutorialId()
	s.mu.Unlock()
	return &pb.DeleteTutorialResponse{Deleted: "tut_111"}, nil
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
	fakeSrv := &fakeCLITutorialServer{}
	gzipStats := newGzipStatsRecorder()
	target := startCLITestGRPC(t, "test-token", func(srv *grpc.Server) {
		pb.RegisterTutorialServiceServer(srv, fakeSrv)
	}, grpc.StatsHandler(gzipStats))
	setupCLITestConfig(t, target)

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
	var pushResp api.PushTutorialStepsResponse
	if err := json.Unmarshal(out.Bytes(), &pushResp); err != nil {
		t.Fatalf("unmarshal push JSON: %v\nout=%s", err, out.String())
	}
	if pushResp.TutorialID != "tut_111" || len(pushResp.Steps) != 2 {
		t.Fatalf("unexpected pushResp: %+v", pushResp)
	}

	if got := gzipStats.CompressionFor(pb.TutorialService_PushTutorialSteps_FullMethodName); got != "gzip" {
		t.Fatalf("PushTutorialSteps compression = %q, want gzip", got)
	}
	fakeSrv.mu.Lock()
	if !fakeSrv.createdReq.GetManual() || len(fakeSrv.pushedSteps) != 2 || len(fakeSrv.pushedSteps[0].GetFiles()) != 1 || fakeSrv.pushedSteps[0].GetFiles()[0].GetPath() != "go.mod" {
		fakeSrv.mu.Unlock()
		t.Fatalf("unexpected server payload: created=%+v steps=%+v", fakeSrv.createdReq, fakeSrv.pushedSteps)
	}
	fakeSrv.mu.Unlock()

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
	var ev api.TutorialEvent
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
	fakeSrv.mu.Lock()
	gotDeleted := fakeSrv.deletedID
	fakeSrv.mu.Unlock()
	if gotDeleted != "tut_111" {
		t.Fatalf("deletedID = %q, want tut_111", gotDeleted)
	}
}
