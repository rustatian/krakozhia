package cli_test

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/cli"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

type fakeCLIReviewServer struct {
	pb.UnimplementedReviewServiceServer
	createReview func(context.Context, *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error)
	addRevision  func(context.Context, *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error)
	listReviews  func(context.Context, *pb.ListReviewsRequest) (*pb.ListReviewsResponse, error)
	deleteReview func(context.Context, *pb.DeleteReviewRequest) (*pb.DeleteReviewResponse, error)
	watchEvents  func(*pb.WatchReviewEventsRequest, grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error
}

func (s *fakeCLIReviewServer) CreateReview(ctx context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
	if s.createReview != nil {
		return s.createReview(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeCLIReviewServer) AddReviewRevision(ctx context.Context, req *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error) {
	if s.addRevision != nil {
		return s.addRevision(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeCLIReviewServer) ListReviews(ctx context.Context, req *pb.ListReviewsRequest) (*pb.ListReviewsResponse, error) {
	if s.listReviews != nil {
		return s.listReviews(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeCLIReviewServer) DeleteReview(ctx context.Context, req *pb.DeleteReviewRequest) (*pb.DeleteReviewResponse, error) {
	if s.deleteReview != nil {
		return s.deleteReview(ctx, req)
	}
	return nil, status.Error(codes.NotFound, "not found")
}

func (s *fakeCLIReviewServer) WatchReviewEvents(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
	if s.watchEvents != nil {
		return s.watchEvents(req, stream)
	}
	return status.Error(codes.NotFound, "not found")
}

func runGitTest(t *testing.T, dir string, args ...string) string {
	t.Helper()
	cmd := exec.CommandContext(t.Context(), "git", append([]string{"-C", dir}, args...)...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("git %v failed: %v\n%s", args, err, out)
	}
	return strings.TrimSpace(string(out))
}

func writeTestRepoFile(t *testing.T, dir, rel string, content []byte) {
	t.Helper()
	full := filepath.Join(dir, filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
		t.Fatalf("mkdir %s: %v", full, err)
	}
	if err := os.WriteFile(full, content, 0o644); err != nil {
		t.Fatalf("write %s: %v", full, err)
	}
}

func setupTempGitRepo(t *testing.T) string {
	t.Helper()
	repo := filepath.Join(t.TempDir(), "sample-repo")
	if err := os.MkdirAll(repo, 0o755); err != nil {
		t.Fatalf("mkdir repo: %v", err)
	}
	runGitTest(t, repo, "init", "-b", "main")
	runGitTest(t, repo, "config", "user.name", "Test")
	runGitTest(t, repo, "config", "user.email", "test@example.com")
	runGitTest(t, repo, "config", "commit.gpgsign", "false")

	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Old() {}\n"))
	writeTestRepoFile(t, repo, "drop.go", []byte("package app\n\nfunc Drop() {}\n"))
	writeTestRepoFile(t, repo, "ref.go", []byte("package app\n\nconst Ref = 1\n"))
	writeTestRepoFile(t, repo, "move.go", []byte("package app\n\nfunc Move() int { return 1 }\n"))
	writeTestRepoFile(t, repo, "go.sum", []byte("example.com/mod v1.0.0 h1:abc\n"))
	runGitTest(t, repo, "add", ".")
	runGitTest(t, repo, "commit", "-m", "initial commit")
	return repo
}

func setupCLIConfig(t *testing.T, serverTarget string) {
	t.Helper()
	home := t.TempDir()
	cfgPath := filepath.Join(home, ".config", "krakozhia", "config.json")
	if err := os.MkdirAll(filepath.Dir(cfgPath), 0o700); err != nil {
		t.Fatalf("mkdir config: %v", err)
	}
	cfgRaw := []byte(`{"url":"https://kb.test","grpc_url":"` + serverTarget + `","token":"secret-token","source_agent":"cli-test"}`)
	if err := os.WriteFile(cfgPath, cfgRaw, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	setTestHomeDir(t, home)
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_GRPC_URL", "")
}

func TestReviewCLIPushCommittedAndContext(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "checkout", "-b", "feat/review")

	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc New() {}\n"))
	writeTestRepoFile(t, repo, "added.go", []byte("package app\n\nfunc Added() {}\n"))
	runGitTest(t, repo, "rm", "drop.go")
	runGitTest(t, repo, "mv", "move.go", "moved.go")
	writeTestRepoFile(t, repo, "bin.dat", []byte{0x00, 0x01, 0x02})
	writeTestRepoFile(t, repo, "big.txt", bytes.Repeat([]byte("x\n"), (256<<10)/2+10))
	writeTestRepoFile(t, repo, "go.sum", []byte("example.com/mod v1.1.0 h1:xyz\n"))
	writeTestRepoFile(t, repo, "web/bun.lock", []byte("{\n  \"lockfileVersion\": 1\n}\n"))
	runGitTest(t, repo, "add", ".")
	runGitTest(t, repo, "commit", "-m", "feat: add and modify files")

	var gotReq *pb.CreateReviewRequest
	gzipStats := newGzipStatsRecorder()
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			createReview: func(_ context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
				gotReq = req
				return &pb.CreateReviewResponse{
					ReviewId: "rev_11223344",
					Project:  req.GetProject(),
					Revision: 1,
					Status:   pb.ReviewStatus_REVIEW_STATUS_DRAFT,
					Url:      "https://kb.example.com/reviews/rev_11223344",
					Files: []*pb.ReviewFileManifest{
						{Path: "app.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, AddedLines: 1, DeletedLines: 1},
					},
				}, nil
			},
		})
	}, grpc.StatsHandler(gzipStats))
	setupCLIConfig(t, target)
	t.Chdir(repo)

	var stdout, stderr bytes.Buffer
	err := cli.Run([]string{"review", "push", "--context", "ref.go"}, bytes.NewReader(nil), &stdout, &stderr)
	if err != nil {
		t.Fatalf("cli.Run review push: %v", err)
	}
	if got := gzipStats.CompressionFor(pb.ReviewService_CreateReview_FullMethodName); got != "gzip" {
		t.Fatalf("CreateReview compression = %q, want gzip", got)
	}
	if gotReq.GetProject() != "sample-repo" || gotReq.GetBranch() != "feat/review" || gotReq.GetBaseRef() != "main" || gotReq.GetSnapshotOrigin() != pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT {
		t.Fatalf("unexpected metadata: project=%q branch=%q base=%q origin=%v", gotReq.GetProject(), gotReq.GetBranch(), gotReq.GetBaseRef(), gotReq.GetSnapshotOrigin())
	}

	byPath := map[string]*pb.ReviewFileInput{}
	for _, f := range gotReq.GetFiles() {
		byPath[f.GetPath()] = f
	}
	if byPath["app.go"].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED || byPath["app.go"].GetUnifiedDiff() == "" {
		t.Fatalf("unexpected app.go: %+v", byPath["app.go"])
	}
	wantAppBefore := runGitTest(t, repo, "rev-parse", "main:app.go")
	wantAppAfter := runGitTest(t, repo, "rev-parse", "HEAD:app.go")
	if byPath["app.go"].GetBeforeSha() != wantAppBefore || byPath["app.go"].GetAfterSha() != wantAppAfter || wantAppBefore == wantAppAfter {
		t.Fatalf("app.go SHAs = (%q, %q), want (%q, %q)", byPath["app.go"].GetBeforeSha(), byPath["app.go"].GetAfterSha(), wantAppBefore, wantAppAfter)
	}
	if byPath["added.go"].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_ADDED || byPath["added.go"].GetAfterContent() == "" {
		t.Fatalf("unexpected added.go: %+v", byPath["added.go"])
	}
	wantAddedAfter := runGitTest(t, repo, "rev-parse", "HEAD:added.go")
	if byPath["added.go"].GetBeforeSha() != "" || byPath["added.go"].GetAfterSha() != wantAddedAfter {
		t.Fatalf("added.go SHAs = (%q, %q), want (\"\", %q)", byPath["added.go"].GetBeforeSha(), byPath["added.go"].GetAfterSha(), wantAddedAfter)
	}
	if byPath["drop.go"].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_DELETED || byPath["drop.go"].GetBeforeContent() == "" {
		t.Fatalf("unexpected drop.go: %+v", byPath["drop.go"])
	}
	wantDropBefore := runGitTest(t, repo, "rev-parse", "main:drop.go")
	if byPath["drop.go"].GetBeforeSha() != wantDropBefore || byPath["drop.go"].GetAfterSha() != "" {
		t.Fatalf("drop.go SHAs = (%q, %q), want (%q, \"\")", byPath["drop.go"].GetBeforeSha(), byPath["drop.go"].GetAfterSha(), wantDropBefore)
	}
	if byPath["moved.go"].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED || byPath["moved.go"].GetOldPath() != "move.go" {
		t.Fatalf("unexpected moved.go: %+v", byPath["moved.go"])
	}
	wantBinAfter := runGitTest(t, repo, "rev-parse", "HEAD:bin.dat")
	if byPath["bin.dat"].GetOmittedReason() != "binary" || byPath["bin.dat"].GetAfterSha() != wantBinAfter {
		t.Fatalf("expected binary omission + after_sha for bin.dat, got %+v", byPath["bin.dat"])
	}
	wantBigAfter := runGitTest(t, repo, "rev-parse", "HEAD:big.txt")
	if byPath["big.txt"].GetOmittedReason() != "too_large" || byPath["big.txt"].GetAfterSha() != wantBigAfter {
		t.Fatalf("expected too_large omission + after_sha for big.txt, got %+v", byPath["big.txt"])
	}
	wantGoSumBefore := runGitTest(t, repo, "rev-parse", "main:go.sum")
	wantGoSumAfter := runGitTest(t, repo, "rev-parse", "HEAD:go.sum")
	if byPath["go.sum"].GetOmittedReason() != "lockfile" || byPath["go.sum"].GetBeforeSha() != wantGoSumBefore || byPath["go.sum"].GetAfterSha() != wantGoSumAfter {
		t.Fatalf("expected lockfile omission + SHAs for go.sum, got %+v", byPath["go.sum"])
	}
	wantBunLockAfter := runGitTest(t, repo, "rev-parse", "HEAD:web/bun.lock")
	if byPath["web/bun.lock"].GetOmittedReason() != "lockfile" || byPath["web/bun.lock"].GetAfterSha() != wantBunLockAfter {
		t.Fatalf("expected lockfile omission + after_sha for web/bun.lock, got %+v", byPath["web/bun.lock"])
	}
	if byPath["ref.go"].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT || !strings.Contains(byPath["ref.go"].GetAfterContent(), "const Ref = 1") {
		t.Fatalf("unexpected ref.go context: %+v", byPath["ref.go"])
	}
	if !strings.Contains(stdout.String(), "Review URL: https://kb.example.com/reviews/rev_11223344") {
		t.Fatalf("unexpected stdout:\n%s", stdout.String())
	}

	// Explicit --range <a..b> and --title work cleanly.
	stdout.Reset()
	err = cli.Run([]string{"review", "push", "--range", "main..HEAD", "--title", "Custom Range Title"}, bytes.NewReader(nil), &stdout, &stderr)
	if err != nil {
		t.Fatalf("cli.Run review push --range: %v", err)
	}
	if gotReq.GetTitle() != "Custom Range Title" || gotReq.GetBaseRef() != "main" {
		t.Fatalf("unexpected --range request: title=%q base=%q", gotReq.GetTitle(), gotReq.GetBaseRef())
	}
}

func TestReviewCLIPushModesErrorsAndManagement(t *testing.T) {
	repo := setupTempGitRepo(t)
	writeTestRepoFile(t, repo, "untracked.go", []byte("package app\n\nfunc Untracked() {}\n"))
	writeTestRepoFile(t, repo, "Cargo.lock", []byte("version = 3\n"))
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Dirty() {}\n"))

	var serverCalls atomic.Int32
	var gotRev2Req *pb.AddReviewRevisionRequest
	var deletedID string
	gzipStats := newGzipStatsRecorder()

	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			createReview: func(_ context.Context, _ *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
				serverCalls.Add(1)
				return nil, status.Error(codes.NotFound, "not found")
			},
			addRevision: func(_ context.Context, req *pb.AddReviewRevisionRequest) (*pb.AddReviewRevisionResponse, error) {
				serverCalls.Add(1)
				if req.GetReviewId() != "rev_existing" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				gotRev2Req = req
				return &pb.AddReviewRevisionResponse{
					ReviewId: "rev_existing",
					Project:  "sample-repo",
					Revision: 2,
					Status:   pb.ReviewStatus_REVIEW_STATUS_OPEN,
					Url:      "https://kb.example.com/reviews/rev_existing",
				}, nil
			},
			listReviews: func(_ context.Context, _ *pb.ListReviewsRequest) (*pb.ListReviewsResponse, error) {
				serverCalls.Add(1)
				return &pb.ListReviewsResponse{
					Reviews: []*pb.ReviewSummary{
						{
							Url: "https://kb.example.com/reviews/rev_existing",
							Review: &pb.Review{
								Id:              "rev_existing",
								Project:         "sample-repo",
								Title:           "feat: wip",
								Branch:          "main",
								Status:          pb.ReviewStatus_REVIEW_STATUS_OPEN,
								CurrentRevision: 2,
								UpdatedAt:       timestamppb.Now(),
							},
							AddedLines:       5,
							DeletedLines:     1,
							OpenCommentCount: 1,
						},
					},
				}, nil
			},
			deleteReview: func(_ context.Context, req *pb.DeleteReviewRequest) (*pb.DeleteReviewResponse, error) {
				serverCalls.Add(1)
				if req.GetReviewId() != "rev_existing" {
					return nil, status.Error(codes.NotFound, "not found")
				}
				deletedID = req.GetReviewId()
				return &pb.DeleteReviewResponse{Deleted: deletedID}, nil
			},
		})
	}, grpc.StatsHandler(gzipStats))
	setupCLIConfig(t, target)
	t.Chdir(repo)

	// 1. Without --working-tree, dirty repo with zero commits ahead tells user what to do without hitting server.
	var out, errBuf bytes.Buffer
	err := cli.Run([]string{"review", "push"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "pass --working-tree") {
		t.Fatalf("expected --working-tree hint, got %v", err)
	}
	if serverCalls.Load() != 0 {
		t.Fatalf("expected 0 server calls on dirty guard, got %d", serverCalls.Load())
	}

	// 2. Context path traversal rejected before hitting server.
	err = cli.Run([]string{"review", "push", "--working-tree", "--context", "../outside.txt"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "escapes repository root") {
		t.Fatalf("expected path traversal rejection, got %v", err)
	}

	// 3. Mutually exclusive --range and --working-tree rejected.
	err = cli.Run([]string{"review", "push", "--working-tree", "--range", "HEAD~1..HEAD"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "cannot be combined") {
		t.Fatalf("expected mutual-exclusion error, got %v", err)
	}

	// 4. Local secret scanner blocks upload before hitting server.
	writeTestRepoFile(t, repo, "leak.go", []byte("package app\nconst tok = \""+"ghp_"+"ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\"\n"))
	err = cli.Run([]string{"review", "push", "--working-tree"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "secret pattern detected") {
		t.Fatalf("expected local secret scan error, got %v", err)
	}
	if serverCalls.Load() != 0 || gzipStats.TotalCalls() != 0 {
		t.Fatalf("expected 0 server calls after secret scan rejection, got server=%d stats=%d", serverCalls.Load(), gzipStats.TotalCalls())
	}
	_ = os.Remove(filepath.Join(repo, "leak.go"))

	// 5. Working-tree push onto existing review adds revision 2 including untracked file.
	out.Reset()
	err = cli.Run([]string{"review", "push", "--working-tree", "--review", "rev_existing", "--json"}, bytes.NewReader(nil), &out, &errBuf)
	if err != nil {
		t.Fatalf("review push --working-tree --review: %v", err)
	}
	if got := gzipStats.CompressionFor(pb.ReviewService_AddReviewRevision_FullMethodName); got != "gzip" {
		t.Fatalf("AddReviewRevision compression = %q, want gzip", got)
	}
	if gotRev2Req.GetSnapshotOrigin() != pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE {
		t.Fatalf("working-tree SnapshotOrigin = %v, want %v", gotRev2Req.GetSnapshotOrigin(), pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE)
	}
	wantBaseSHA := runGitTest(t, repo, "merge-base", "main", "HEAD")
	if gotRev2Req.GetBaseSha() != wantBaseSHA {
		t.Fatalf("AddReviewRevision BaseSha = %q, want %q", gotRev2Req.GetBaseSha(), wantBaseSHA)
	}
	wantUntrackedSHA := runGitTest(t, repo, "hash-object", "--", "untracked.go")
	wantCargoSHA := runGitTest(t, repo, "hash-object", "--", "Cargo.lock")
	wantDirtyAppBefore := runGitTest(t, repo, "rev-parse", "main:app.go")
	wantDirtyAppAfter := runGitTest(t, repo, "hash-object", "--", "app.go")
	hasUntracked := slices.ContainsFunc(gotRev2Req.GetFiles(), func(f *pb.ReviewFileInput) bool {
		return f.GetPath() == "untracked.go" && f.GetChangeType() == pb.FileChangeType_FILE_CHANGE_TYPE_ADDED && f.GetAfterSha() == wantUntrackedSHA && strings.Contains(f.GetUnifiedDiff(), "+func Untracked() {}")
	})
	if !hasUntracked {
		t.Fatalf("expected untracked.go with SHA %q in working-tree upload, got %+v", wantUntrackedSHA, gotRev2Req.GetFiles())
	}
	hasCargoLock := slices.ContainsFunc(gotRev2Req.GetFiles(), func(f *pb.ReviewFileInput) bool {
		return f.GetPath() == "Cargo.lock" && f.GetOmittedReason() == "lockfile" && f.GetAfterSha() == wantCargoSHA
	})
	if !hasCargoLock {
		t.Fatalf("expected omitted Cargo.lock with after_sha %q in working-tree upload, got %+v", wantCargoSHA, gotRev2Req.GetFiles())
	}
	hasDirtyApp := slices.ContainsFunc(gotRev2Req.GetFiles(), func(f *pb.ReviewFileInput) bool {
		return f.GetPath() == "app.go" && f.GetBeforeSha() == wantDirtyAppBefore && f.GetAfterSha() == wantDirtyAppAfter
	})
	if !hasDirtyApp {
		t.Fatalf("expected dirty app.go SHAs (%q, %q) in working-tree upload, got %+v", wantDirtyAppBefore, wantDirtyAppAfter, gotRev2Req.GetFiles())
	}

	// 6. List and delete subcommands.
	out.Reset()
	if err := cli.Run([]string{"review", "list", "--project", "sample-repo"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review list: %v", err)
	}
	if !strings.Contains(out.String(), "rev_existing") || !strings.Contains(out.String(), "https://kb.example.com/reviews/rev_existing") {
		t.Fatalf("expected rev_existing and URL in list output:\n%s", out.String())
	}

	out.Reset()
	if err := cli.Run([]string{"review", "delete", "rev_existing"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review delete: %v", err)
	}
	if deletedID != "rev_existing" || !strings.Contains(out.String(), "deleted review rev_existing") {
		t.Fatalf("unexpected delete result: id=%q out=%q", deletedID, out.String())
	}
}

func TestReviewCLIIgnoresExternalDiffConfig(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "config", "diff.external", "false")
	runGitTest(t, repo, "config", "diff.mnemonicPrefix", "true")
	runGitTest(t, repo, "config", "diff.noprefix", "true")
	runGitTest(t, repo, "checkout", "-b", "feat/ext-diff")
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Updated() {}\n"))
	runGitTest(t, repo, "add", "app.go")
	runGitTest(t, repo, "commit", "-m", "feat: update app")

	var gotReq *pb.CreateReviewRequest
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			createReview: func(_ context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
				gotReq = req
				return &pb.CreateReviewResponse{
					ReviewId: "rev_ext",
					Project:  req.GetProject(),
					Revision: 1,
					Status:   pb.ReviewStatus_REVIEW_STATUS_DRAFT,
					Url:      "https://kb.example.com/reviews/rev_ext",
				}, nil
			},
		})
	})
	setupCLIConfig(t, target)
	t.Chdir(repo)

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"review", "push", "--json"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review push with diff.external configured failed: %v", err)
	}
	if len(gotReq.GetFiles()) != 1 || !strings.Contains(gotReq.GetFiles()[0].GetUnifiedDiff(), "@@ ") || !strings.Contains(gotReq.GetFiles()[0].GetUnifiedDiff(), "--- a/app.go") {
		t.Fatalf("expected standard unified diff hunk despite external diff config, got: %+v", gotReq.GetFiles())
	}
}

func TestReviewCLIWatchEventReconnectAndTimeout(t *testing.T) {
	setupCLIConfig(t, "grpc://127.0.0.1:1")

	var out, errBuf bytes.Buffer
	if err := cli.Run([]string{"review", "watch"}, bytes.NewReader(nil), &out, &errBuf); err == nil || !strings.Contains(err.Error(), "usage:") {
		t.Fatalf("expected usage error for missing id, got %v", err)
	}
	if err := cli.Run([]string{"review", "watch", "--after-comment", "-1", "rev_1"}, bytes.NewReader(nil), &out, &errBuf); err == nil {
		t.Fatal("expected error for negative --after-comment")
	}
	if err := cli.Run([]string{"review", "watch", "--timeout", "-1s", "rev_1"}, bytes.NewReader(nil), &out, &errBuf); err == nil {
		t.Fatal("expected error for negative --timeout")
	}

	// 1. Retry on Unavailable and early EOF, ignore presence/agent events, then wake on human comment.
	var attempts atomic.Int32
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			watchEvents: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
				if req.GetReviewId() != "rev_watch" || req.GetAfterComment() != 5 {
					return status.Error(codes.NotFound, "not found")
				}
				n := attempts.Add(1)
				switch n {
				case 1:
					return status.Error(codes.Unavailable, "unavailable")
				case 2:
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:       "presence",
								ReviewId:    "rev_watch",
								AgentStatus: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING,
							},
						},
					}); err != nil {
						return err
					}
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:    "comment.replied",
								ReviewId: "rev_watch",
								Comment: &pb.ReviewComment{
									Id:        8,
									ReviewId:  "rev_watch",
									Revision:  1,
									Side:      pb.CommentSide_COMMENT_SIDE_AFTER,
									StartLine: 1,
									EndLine:   1,
									Author:    pb.CommentAuthor_COMMENT_AUTHOR_AGENT,
									Body:      "ignored",
								},
							},
						},
					}); err != nil {
						return err
					}
					return nil
				default:
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:            "comment.created",
								ReviewId:         "rev_watch",
								Revision:         1,
								NextAfterComment: 9,
								Comment: &pb.ReviewComment{
									Id:        9,
									ReviewId:  "rev_watch",
									Revision:  1,
									Side:      pb.CommentSide_COMMENT_SIDE_AFTER,
									StartLine: 2,
									EndLine:   2,
									Author:    pb.CommentAuthor_COMMENT_AUTHOR_HUMAN,
									Body:      "Why this guard?",
								},
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				}
			},
		})
	})
	setupCLIConfig(t, target)

	out.Reset()
	if err := cli.Run([]string{"review", "watch", "--after-comment", "5", "--timeout", "15s", "rev_watch"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review watch failed: %v", err)
	}
	var gotEv api.ReviewEvent
	if err := json.Unmarshal(out.Bytes(), &gotEv); err != nil {
		t.Fatalf("unmarshal watch output (%s): %v", out.String(), err)
	}
	if gotEv.Event != "comment.created" || gotEv.AfterComment != 9 || gotEv.Comment == nil || gotEv.Comment.Body != "Why this guard?" {
		t.Fatalf("unexpected watch event: %+v", gotEv)
	}
	if attempts.Load() < 3 {
		t.Fatalf("expected reconnect attempts >= 3, got %d", attempts.Load())
	}

	// 2. Timeout emits structured timeout JSON with next_after_comment preserved.
	hangTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			watchEvents: func(_ *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
				if err := stream.Send(&pb.WatchReviewEventsResponse{
					Payload: &pb.WatchReviewEventsResponse_InitialState{
						InitialState: &pb.ReviewInitialState{
							ReviewId:        "rev_hang",
							ReviewStatus:    pb.ReviewStatus_REVIEW_STATUS_OPEN,
							CurrentRevision: 1,
						},
					},
				}); err != nil {
					return err
				}
				<-stream.Context().Done()
				return nil
			},
		})
	})
	setupCLIConfig(t, hangTarget)

	out.Reset()
	if err := cli.Run([]string{"review", "watch", "--after-comment", "7", "--timeout", "80ms", "rev_hang"}, bytes.NewReader(nil), &out, &errBuf); err != nil {
		t.Fatalf("review watch timeout returned error: %v", err)
	}
	var timeoutEv api.ReviewEvent
	if err := json.Unmarshal(out.Bytes(), &timeoutEv); err != nil {
		t.Fatalf("unmarshal timeout output (%s): %v", out.String(), err)
	}
	if timeoutEv.Event != "timeout" || timeoutEv.ReviewID != "rev_hang" || timeoutEv.AfterComment != 7 {
		t.Fatalf("unexpected timeout event: %+v", timeoutEv)
	}

	// 3. Non-retryable NotFound fails on first attempt without retrying.
	var notFoundCalls atomic.Int32
	nfTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			watchEvents: func(_ *pb.WatchReviewEventsRequest, _ grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
				notFoundCalls.Add(1)
				return status.Error(codes.NotFound, "not found")
			},
		})
	})
	setupCLIConfig(t, nfTarget)

	out.Reset()
	err := cli.Run([]string{"review", "watch", "--timeout", "2s", "rev_missing"}, bytes.NewReader(nil), &out, &errBuf)
	if err == nil || !strings.Contains(err.Error(), "NotFound") || notFoundCalls.Load() != 1 {
		t.Fatalf("expected immediate NotFound fail (calls=%d), got %v", notFoundCalls.Load(), err)
	}

	// 4. Non-retryable Unauthenticated fails immediately; retryable ResourceExhausted retries cleanly; >1 MiB payload and status/delete wakeups succeed.
	t.Run("non_retryable_unauthenticated", func(t *testing.T) {
		var calls atomic.Int32
		authTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(_ *pb.WatchReviewEventsRequest, _ grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					calls.Add(1)
					return status.Error(codes.Unauthenticated, "unauthorized")
				},
			})
		})
		setupCLIConfig(t, authTarget)

		var cmdOut, cmdErr bytes.Buffer
		err := cli.Run([]string{"review", "watch", "--timeout", "2s", "rev_auth"}, bytes.NewReader(nil), &cmdOut, &cmdErr)
		if err == nil || !strings.Contains(err.Error(), "Unauthenticated") || calls.Load() != 1 {
			t.Fatalf("expected immediate Unauthenticated fail (calls=%d), got %v", calls.Load(), err)
		}
	})

	t.Run("retryable_resource_exhausted_and_status_preserves_after_comment", func(t *testing.T) {
		var calls atomic.Int32
		rlTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(_ *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					if calls.Add(1) == 1 {
						return status.Error(codes.ResourceExhausted, "rate limited")
					}
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:    "review.status",
								ReviewId: "rev_429",
								Status:   store.ReviewStatusChangesRequested,
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				},
			})
		})
		setupCLIConfig(t, rlTarget)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "5s", "rev_429"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch ResourceExhausted retry failed: %v", err)
		}
		var ev api.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal status output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusChangesRequested || ev.AfterComment != 12 || calls.Load() < 2 {
			t.Fatalf("unexpected status event (calls=%d): %+v", calls.Load(), ev)
		}
	})

	t.Run("large_payload_over_1mib_and_deleted", func(t *testing.T) {
		bigBody := strings.Repeat("a", 1200<<10)
		bigTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(_ *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:            "comment.created",
								ReviewId:         "rev_big",
								Revision:         1,
								NextAfterComment: 42,
								Comment: &pb.ReviewComment{
									Id:       42,
									ReviewId: "rev_big",
									Revision: 1,
									Author:   pb.CommentAuthor_COMMENT_AUTHOR_HUMAN,
									Body:     bigBody,
								},
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				},
			})
		})
		setupCLIConfig(t, bigTarget)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--timeout", "5s", "rev_big"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch >1 MiB payload failed: %v", err)
		}
		var ev api.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal large event: %v", err)
		}
		if ev.AfterComment != 42 || ev.Comment == nil || len(ev.Comment.Body) != len(bigBody) {
			t.Fatalf("unexpected large comment body len=%v", ev.Comment)
		}

		delTarget := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(_ *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:    "review.deleted",
								ReviewId: "rev_del",
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				},
			})
		})
		setupCLIConfig(t, delTarget)

		cmdOut.Reset()
		if err := cli.Run([]string{"review", "watch", "--after-comment", "9", "--timeout", "5s", "rev_del"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch review.deleted failed: %v", err)
		}
		var delEv api.ReviewEvent
		_ = json.Unmarshal(cmdOut.Bytes(), &delEv)
		if delEv.Event != "review.deleted" || delEv.AfterComment != 9 {
			t.Fatalf("unexpected review.deleted event: %+v", delEv)
		}
	})
}

func TestReviewCLIWatchIgnoreApprovedAndZeroTimeout(t *testing.T) {
	tests := []struct {
		name               string
		args               []string
		initStatus         pb.ReviewStatus
		wantIgnoreApproved bool
		wantAfterComment   int64
		events             []*pb.ReviewEvent
		wantEvent          string
		wantStatus         string
		wantCommentBody    string
		wantOutAfter       int64
	}{
		{
			name:               "ignore_approved_skips_approved_and_wakes_on_comment",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "0", "--ignore-approved", "rev_app"},
			wantIgnoreApproved: true,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_app", Status: store.ReviewStatusApproved, NextAfterComment: 12},
				{Event: "comment.created", ReviewId: "rev_app", Revision: 1, NextAfterComment: 15, Comment: &pb.ReviewComment{Id: 15, ReviewId: "rev_app", Revision: 1, Author: pb.CommentAuthor_COMMENT_AUTHOR_HUMAN, Body: "after approve"}},
			},
			wantEvent:       "comment.created",
			wantCommentBody: "after approve",
			wantOutAfter:    15,
		},
		{
			name:               "ignore_approved_still_wakes_on_archived",
			args:               []string{"review", "watch", "--after-comment", "15", "--timeout", "0", "--ignore-approved", "rev_arch"},
			wantIgnoreApproved: true,
			wantAfterComment:   15,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_arch", Status: store.ReviewStatusArchived, NextAfterComment: 15},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusArchived,
			wantOutAfter: 15,
		},
		{
			name:               "ignore_approved_still_wakes_on_deleted",
			args:               []string{"review", "watch", "--after-comment", "15", "--timeout", "0", "--ignore-approved", "rev_del"},
			wantIgnoreApproved: true,
			wantAfterComment:   15,
			events: []*pb.ReviewEvent{
				{Event: "review.deleted", ReviewId: "rev_del", NextAfterComment: 15},
			},
			wantEvent:    "review.deleted",
			wantOutAfter: 15,
		},
		{
			name:               "default_watch_with_zero_timeout_wakes_on_approved",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "0", "rev_open"},
			wantIgnoreApproved: false,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_open", Status: store.ReviewStatusApproved, NextAfterComment: 12},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_resets_after_revision_created_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_rev2"},
			wantIgnoreApproved: true,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_rev2", Status: store.ReviewStatusApproved, NextAfterComment: 12},
				{Event: "revision.created", ReviewId: "rev_rev2", Revision: 2, Status: store.ReviewStatusOpen},
				{Event: "review.status", ReviewId: "rev_rev2", Status: store.ReviewStatusApproved, NextAfterComment: 12},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_resets_after_revision_ready_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_sync"},
			wantIgnoreApproved: true,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_sync", Revision: 1, Status: store.ReviewStatusApproved, NextAfterComment: 12},
				{Event: "revision.ready", ReviewId: "rev_sync", Revision: 2, Status: store.ReviewStatusOpen},
				{Event: "review.status", ReviewId: "rev_sync", Revision: 2, Status: store.ReviewStatusApproved, NextAfterComment: 12},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_resets_after_status_open_and_wakes_on_new_approve",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_reopen"},
			wantIgnoreApproved: true,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_reopen", Status: store.ReviewStatusApproved, NextAfterComment: 12},
				{Event: "review.status", ReviewId: "rev_reopen", Status: store.ReviewStatusOpen, NextAfterComment: 12},
				{Event: "review.status", ReviewId: "rev_reopen", Status: store.ReviewStatusApproved, NextAfterComment: 12},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
		{
			name:               "ignore_approved_cleared_by_non_approved_initial_state",
			args:               []string{"review", "watch", "--after-comment", "12", "--timeout", "2s", "--ignore-approved", "rev_hdr"},
			initStatus:         pb.ReviewStatus_REVIEW_STATUS_OPEN,
			wantIgnoreApproved: true,
			wantAfterComment:   12,
			events: []*pb.ReviewEvent{
				{Event: "review.status", ReviewId: "rev_hdr", Status: store.ReviewStatusApproved, NextAfterComment: 12},
			},
			wantEvent:    "review.status",
			wantStatus:   store.ReviewStatusApproved,
			wantOutAfter: 12,
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			var gotIgnoreApproved atomic.Bool
			var gotAfterComment atomic.Int64
			target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
				pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
					watchEvents: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
						gotIgnoreApproved.Store(req.GetIgnoreApproved())
						gotAfterComment.Store(req.GetAfterComment())
						if tc.initStatus != pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED {
							if err := stream.Send(&pb.WatchReviewEventsResponse{
								Payload: &pb.WatchReviewEventsResponse_InitialState{
									InitialState: &pb.ReviewInitialState{
										ReviewId:        req.GetReviewId(),
										ReviewStatus:    tc.initStatus,
										CurrentRevision: 1,
									},
								},
							}); err != nil {
								return err
							}
						}
						for _, ev := range tc.events {
							if err := stream.Send(&pb.WatchReviewEventsResponse{
								Payload: &pb.WatchReviewEventsResponse_Event{Event: ev},
							}); err != nil {
								return err
							}
						}
						<-stream.Context().Done()
						return nil
					},
				})
			})
			setupCLIConfig(t, target)

			var cmdOut, cmdErr bytes.Buffer
			if err := cli.Run(tc.args, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
				t.Fatalf("watch failed: %v (stderr=%s)", err, cmdErr.String())
			}
			if got := gotIgnoreApproved.Load(); got != tc.wantIgnoreApproved {
				t.Fatalf("ignore_approved = %v, want %v", got, tc.wantIgnoreApproved)
			}
			if got := gotAfterComment.Load(); got != tc.wantAfterComment {
				t.Fatalf("after_comment = %d, want %d", got, tc.wantAfterComment)
			}
			var ev api.ReviewEvent
			if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
				t.Fatalf("unmarshal output: %v", err)
			}
			if ev.Event != tc.wantEvent || ev.Status != tc.wantStatus || ev.AfterComment != tc.wantOutAfter {
				t.Fatalf("unexpected event: %+v", ev)
			}
			if tc.wantCommentBody != "" && (ev.Comment == nil || ev.Comment.Body != tc.wantCommentBody) {
				t.Fatalf("unexpected comment: %+v", ev.Comment)
			}
		})
	}

	t.Run("ignore_approved_reconnect_drops_flag_after_revision_created", func(t *testing.T) {
		var calls atomic.Int32
		var firstIgnore, secondIgnore atomic.Bool
		target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					n := calls.Add(1)
					if n == 1 {
						firstIgnore.Store(req.GetIgnoreApproved())
						if err := stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_Event{
								Event: &pb.ReviewEvent{
									Event:    "revision.created",
									ReviewId: "rev_reconn",
									Revision: 2,
									Status:   store.ReviewStatusOpen,
								},
							},
						}); err != nil {
							return err
						}
						return nil
					}
					secondIgnore.Store(req.GetIgnoreApproved())
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:            "review.status",
								ReviewId:         "rev_reconn",
								Status:           store.ReviewStatusApproved,
								NextAfterComment: 12,
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				},
			})
		})
		setupCLIConfig(t, target)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "3s", "--ignore-approved", "rev_reconn"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch reconnect failed: %v (stderr=%s)", err, cmdErr.String())
		}
		if !firstIgnore.Load() {
			t.Fatal("first ignore_approved = false, want true")
		}
		if secondIgnore.Load() {
			t.Fatal("second ignore_approved after revision.created = true, want false")
		}
		var ev api.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusApproved || ev.AfterComment != 12 {
			t.Fatalf("unexpected reconnect event: %+v", ev)
		}
	})

	t.Run("ignore_approved_reconnect_scopes_to_original_revision", func(t *testing.T) {
		var calls atomic.Int32
		var secondIgnoreRev atomic.Int32
		target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
			pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
				watchEvents: func(req *pb.WatchReviewEventsRequest, stream grpc.ServerStreamingServer[pb.WatchReviewEventsResponse]) error {
					n := calls.Add(1)
					if n == 1 {
						if err := stream.Send(&pb.WatchReviewEventsResponse{
							Payload: &pb.WatchReviewEventsResponse_InitialState{
								InitialState: &pb.ReviewInitialState{
									ReviewId:        "rev_scope",
									ReviewStatus:    pb.ReviewStatus_REVIEW_STATUS_APPROVED,
									CurrentRevision: 1,
								},
							},
						}); err != nil {
							return err
						}
						return nil
					}
					secondIgnoreRev.Store(req.GetIgnoreApprovedRevision())
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_InitialState{
							InitialState: &pb.ReviewInitialState{
								ReviewId:        "rev_scope",
								ReviewStatus:    pb.ReviewStatus_REVIEW_STATUS_APPROVED,
								CurrentRevision: 2,
							},
						},
					}); err != nil {
						return err
					}
					if err := stream.Send(&pb.WatchReviewEventsResponse{
						Payload: &pb.WatchReviewEventsResponse_Event{
							Event: &pb.ReviewEvent{
								Event:            "review.status",
								ReviewId:         "rev_scope",
								Revision:         2,
								Status:           store.ReviewStatusApproved,
								NextAfterComment: 12,
							},
						},
					}); err != nil {
						return err
					}
					<-stream.Context().Done()
					return nil
				},
			})
		})
		setupCLIConfig(t, target)

		var cmdOut, cmdErr bytes.Buffer
		if err := cli.Run([]string{"review", "watch", "--after-comment", "12", "--timeout", "3s", "--ignore-approved", "rev_scope"}, bytes.NewReader(nil), &cmdOut, &cmdErr); err != nil {
			t.Fatalf("watch scoped reconnect failed: %v (stderr=%s)", err, cmdErr.String())
		}
		if got := secondIgnoreRev.Load(); got != 1 {
			t.Fatalf("second ignore_approved_revision = %d, want 1", got)
		}
		var ev api.ReviewEvent
		if err := json.Unmarshal(cmdOut.Bytes(), &ev); err != nil {
			t.Fatalf("unmarshal output: %v", err)
		}
		if ev.Event != "review.status" || ev.Status != store.ReviewStatusApproved || ev.Revision != 2 {
			t.Fatalf("unexpected scoped reconnect event: %+v", ev)
		}
	})
}

func TestReviewPushWorkingTreeVsCleanCheckoutOrigin(t *testing.T) {
	repo := setupTempGitRepo(t)
	runGitTest(t, repo, "checkout", "-b", "feat/origin-check")
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Published() {}\n"))
	runGitTest(t, repo, "add", "app.go")
	runGitTest(t, repo, "commit", "-m", "feat: published")

	var lastReq *pb.CreateReviewRequest
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterReviewServiceServer(srv, &fakeCLIReviewServer{
			createReview: func(_ context.Context, req *pb.CreateReviewRequest) (*pb.CreateReviewResponse, error) {
				lastReq = req
				return &pb.CreateReviewResponse{
					ReviewId: "rev_origin",
					Project:  req.GetProject(),
					Revision: 1,
					Status:   pb.ReviewStatus_REVIEW_STATUS_DRAFT,
					Url:      "https://kb.example.com/reviews/rev_origin",
				}, nil
			},
		})
	})
	setupCLIConfig(t, target)
	t.Chdir(repo)

	push := func(args ...string) *pb.CreateReviewRequest {
		t.Helper()
		var out, errBuf bytes.Buffer
		if err := cli.Run(append([]string{"review", "push", "--json"}, args...), bytes.NewReader(nil), &out, &errBuf); err != nil {
			t.Fatalf("review push %v: %v (stderr=%s)", args, err, errBuf.String())
		}
		return lastReq
	}

	// 1. Clean checkout without --working-tree records snapshot_origin="commit".
	cleanReq := push()
	if cleanReq.GetSnapshotOrigin() != pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT {
		t.Fatalf("clean checkout SnapshotOrigin = %v, want %v", cleanReq.GetSnapshotOrigin(), pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT)
	}

	// 2. Tracked edit with --working-tree records snapshot_origin="working_tree" with the same HEAD SHA.
	writeTestRepoFile(t, repo, "app.go", []byte("package app\n\nfunc Dirty() {}\n"))
	dirtyReq := push("--working-tree")
	if dirtyReq.GetSnapshotOrigin() != pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE {
		t.Fatalf("tracked edit SnapshotOrigin = %v, want %v", dirtyReq.GetSnapshotOrigin(), pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE)
	}
	if dirtyReq.GetHeadSha() != cleanReq.GetHeadSha() {
		t.Fatalf("expected same HeadSHA %q, got %q", cleanReq.GetHeadSha(), dirtyReq.GetHeadSha())
	}

	// 3. Untracked file on top of clean tracked files with --working-tree also records snapshot_origin="working_tree".
	runGitTest(t, repo, "checkout", "--", "app.go")
	writeTestRepoFile(t, repo, "untracked.go", []byte("package app\n\nfunc Untracked() {}\n"))
	untrackedReq := push("--working-tree")
	if untrackedReq.GetSnapshotOrigin() != pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE {
		t.Fatalf("untracked file SnapshotOrigin = %v, want %v", untrackedReq.GetSnapshotOrigin(), pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE)
	}
}
