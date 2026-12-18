package reviewworker

import (
	"context"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	"github.com/rustatian/krakozhia/internal/apiclient"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBuildReviewFileBundles(t *testing.T) {
	t.Parallel()

	oversized := make([]store.ReviewFile, 23)
	for i := range 23 {
		oversized[i] = store.ReviewFile{
			Path:         fmt.Sprintf("internal/store/file_%02d.go", 23-i),
			ChangeType:   store.FileChangeModified,
			AddedLines:   2,
			DeletedLines: 1,
		}
	}

	cases := []struct {
		name           string
		files          []store.ReviewFile
		wantBundleName []string
		wantSizes      []int
		wantAdded      []int
		wantDeleted    []int
		wantSkipped    []skippedReviewFile
	}{
		{
			name:  "empty files yields no bundles",
			files: nil,
		},
		{
			name: "groups by source package root normalizes slashes and skips context omitted and lockfiles",
			files: []store.ReviewFile{
				{Path: "README.md", ChangeType: store.FileChangeModified, AddedLines: 5, DeletedLines: 2},
				{Path: "internal/server/b.go", ChangeType: store.FileChangeAdded, AddedLines: 40},
				{Path: "internal/server/a.go", ChangeType: store.FileChangeModified, AddedLines: 10, DeletedLines: 3},
				{Path: `internal\store\win.go`, ChangeType: store.FileChangeModified, AddedLines: 8, DeletedLines: 1},
				{Path: "crates/rapira/src/lib.rs", ChangeType: store.FileChangeModified, AddedLines: 12},
				{Path: "hooks/hooks.json", ChangeType: store.FileChangeModified, AddedLines: 1},
				{Path: "go.sum", ChangeType: store.FileChangeModified, AddedLines: 120},
				{Path: "web/bun.lock", ChangeType: store.FileChangeModified, AddedLines: 300},
				{Path: "assets/logo.png", ChangeType: store.FileChangeAdded, OmittedReason: "binary"},
				{Path: "internal/store/ctx.go", ChangeType: store.FileChangeContext},
			},
			wantBundleName: []string{"crates/rapira", "hooks", "internal/server", "internal/store", "root"},
			wantSizes:      []int{1, 1, 2, 1, 1},
			wantAdded:      []int{12, 1, 50, 8, 5},
			wantDeleted:    []int{0, 0, 3, 1, 2},
			wantSkipped: []skippedReviewFile{
				{Path: "assets/logo.png", Reason: "binary"},
				{Path: "go.sum", Reason: "lockfile"},
				{Path: "internal/store/ctx.go", Reason: "context"},
				{Path: "web/bun.lock", Reason: "lockfile"},
			},
		},
		{
			name:           "splits oversized package deterministically at ten files per bundle",
			files:          oversized,
			wantBundleName: []string{"internal/store (part 1/3)", "internal/store (part 2/3)", "internal/store (part 3/3)"},
			wantSizes:      []int{10, 10, 3},
			wantAdded:      []int{20, 20, 6},
			wantDeleted:    []int{10, 10, 3},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			bundles, skipped := buildReviewFileBundles(tc.files)
			if len(bundles) != len(tc.wantBundleName) {
				t.Fatalf("len(bundles) = %d, want %d (%+v)", len(bundles), len(tc.wantBundleName), bundles)
			}
			for i, b := range bundles {
				if b.Index != i+1 || b.Name != tc.wantBundleName[i] || len(b.Files) != tc.wantSizes[i] ||
					b.AddedLines != tc.wantAdded[i] || b.DeletedLines != tc.wantDeleted[i] {
					t.Fatalf("bundle[%d] = (idx=%d name=%q len=%d +%d -%d), want (idx=%d name=%q len=%d +%d -%d)",
						i, b.Index, b.Name, len(b.Files), b.AddedLines, b.DeletedLines,
						i+1, tc.wantBundleName[i], tc.wantSizes[i], tc.wantAdded[i], tc.wantDeleted[i])
				}
				for j := 1; j < len(b.Files); j++ {
					if b.Files[j-1].Path >= b.Files[j].Path {
						t.Fatalf("bundle[%d] not sorted: %q before %q", i, b.Files[j-1].Path, b.Files[j].Path)
					}
				}
			}
			if !slices.Equal(skipped, tc.wantSkipped) {
				t.Fatalf("skipped = %+v, want %+v", skipped, tc.wantSkipped)
			}
		})
	}
}

func TestRenderReviewBundlesMD(t *testing.T) {
	t.Parallel()

	if got := renderReviewBundlesMD(nil, nil); got != "" {
		t.Fatalf("empty render = %q, want empty", got)
	}

	bundles, skipped := buildReviewFileBundles([]store.ReviewFile{
		{Path: "internal/cli/new.go", OldPath: "internal/cli/old.go", ChangeType: store.FileChangeRenamed, AddedLines: 5, DeletedLines: 2},
		{Path: "go.sum", ChangeType: store.FileChangeModified, AddedLines: 99},
	})
	md := renderReviewBundlesMD(bundles, skipped)
	for _, want := range []string{
		"# File Review Bundles",
		"Review all 1 changed file(s) across 1 logical bundle(s)",
		"## Bundle 1: internal/cli (1 file(s), +5 -2)",
		"`internal/cli/new.go` (renamed from `internal/cli/old.go`, +5 -2)",
		"## Skipped Files (Non-Diff, Omitted, or Lockfiles)",
		"`go.sum` (lockfile)",
	} {
		if !strings.Contains(md, want) {
			t.Fatalf("rendered BUNDLES.md missing %q:\n%s", want, md)
		}
	}

	onlyBundles, onlySkipped := buildReviewFileBundles([]store.ReviewFile{
		{Path: "go.sum", ChangeType: store.FileChangeModified, AddedLines: 10},
	})
	onlySkippedMD := renderReviewBundlesMD(onlyBundles, onlySkipped)
	if !strings.Contains(onlySkippedMD, "All 1 file(s) in this review are non-diff, omitted, or lockfiles.") {
		t.Fatalf("unexpected all-skipped render:\n%s", onlySkippedMD)
	}
}

type fakeBundlesReviewServer struct {
	pb.UnimplementedReviewServiceServer
}

func (*fakeBundlesReviewServer) GetReviewAuditContext(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
	if req.GetReviewId() != "rev_bundles" {
		return nil, status.Error(codes.NotFound, "not found")
	}
	return &pb.GetReviewAuditContextResponse{
		ReviewDetail: &pb.ReviewAuditDetailPayload{
			Review: &pb.Review{
				Id:      "rev_bundles",
				Project: "krakozhia",
				Title:   "Add bundler",
				Branch:  "feat/bundles",
				BaseRef: "main",
				Status:  pb.ReviewStatus_REVIEW_STATUS_OPEN,
			},
			Revision: &pb.ReviewRevision{
				ReviewId: "rev_bundles",
				Revision: 1,
			},
			Files: []*pb.ReviewFile{
				{Path: "internal/cli/a.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, AddedLines: 10, DeletedLines: 2, AfterContent: "package cli\n"},
				{Path: "internal/server/b.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AddedLines: 20, AfterContent: "package server\n"},
				{Path: "go.sum", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, AddedLines: 50},
			},
		},
	}, nil
}

func TestMaterializeReviewAuditWorkspaceBundles(t *testing.T) {
	t.Parallel()

	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen tcp: %v", err)
	}
	grpcSrv := grpc.NewServer()
	pb.RegisterReviewServiceServer(grpcSrv, &fakeBundlesReviewServer{})
	go func() {
		_ = grpcSrv.Serve(lis)
	}()

	client, err := apiclient.New("grpc://"+lis.Addr().String(), "tok")
	if err != nil {
		grpcSrv.Stop()
		_ = lis.Close()
		t.Fatalf("apiclient.New: %v", err)
	}
	t.Cleanup(func() {
		_ = client.Close()
		grpcSrv.Stop()
		_ = lis.Close()
	})

	ws, detail, err := materializeReviewAuditWorkspace(
		t.Context(),
		client,
		t.TempDir(),
		nil,
		nil,
		"rev_bundles",
		1,
		store.AuditModeFull,
		0,
	)
	if err != nil {
		t.Fatalf("materializeReviewAuditWorkspace: %v", err)
	}
	defer func() { _ = ws.Close() }()

	if ws.bundleCount != 2 {
		t.Fatalf("bundleCount = %d, want 2", ws.bundleCount)
	}
	bundlesPath := filepath.Join(ws.refDir, "review", "BUNDLES.md")
	raw, err := os.ReadFile(bundlesPath)
	if err != nil {
		t.Fatalf("read BUNDLES.md: %v", err)
	}
	for _, want := range []string{"## Bundle 1: internal/cli", "## Bundle 2: internal/server", "`go.sum` (lockfile)"} {
		if !strings.Contains(string(raw), want) {
			t.Fatalf("BUNDLES.md missing %q:\n%s", want, string(raw))
		}
	}
	if !slices.ContainsFunc(ws.injectedContext, func(item store.InjectedContextItem) bool {
		return item.Name == "BUNDLES.md" && item.Kind == "bundles" && strings.Contains(item.ContentMD, "Bundle 2: internal/server")
	}) {
		t.Fatalf("BUNDLES.md missing from injectedContext: %+v", ws.injectedContext)
	}

	prompt := buildReviewerAuditPrompt(&detail, store.AuditModeFull, 0, ws)
	if !strings.Contains(prompt, bundlesPath) || !strings.Contains(prompt, "self-reflection and verification pass") {
		t.Fatalf("prompt missing bundle path or self-reflection rule:\n%s", prompt)
	}
}
