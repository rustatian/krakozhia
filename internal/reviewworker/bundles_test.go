package reviewworker

import (
	"context"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestMaterializeReviewAuditWorkspaceBundles(t *testing.T) {
	t.Parallel()

	client := startFakeReviewWorkerClient(t, &fakeReviewWorkerServer{
		getAuditContext: func(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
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
		},
	})

	ws, detail, err := materializeReviewAuditNodeWorkspace(
		t.Context(),
		client,
		t.TempDir(),
		nil,
		nil,
		repoFetchConfig{},
		workspaceRequest{
			reviewer: store.ReviewerAgy,
			nodeKey:  store.ReviewerAgy,
			reviewID: "rev_bundles",
			revision: 1,
			mode:     store.AuditModeFull,
		},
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
	for _, want := range []string{"## Bundle 1 (B1): internal/cli", "## Bundle 2 (B2): internal/server", "`go.sum` (lockfile)"} {
		if !strings.Contains(string(raw), want) {
			t.Fatalf("BUNDLES.md missing %q:\n%s", want, string(raw))
		}
	}
	if !slices.ContainsFunc(ws.injectedContext, func(item store.InjectedContextItem) bool {
		return item.Name == "BUNDLES.md" && item.Kind == "bundles" && strings.Contains(item.ContentMD, "Bundle 2 (B2): internal/server")
	}) {
		t.Fatalf("BUNDLES.md missing from injectedContext: %+v", ws.injectedContext)
	}

	prompt := buildReviewerAuditPrompt(store.ReviewerAgy, &detail, store.AuditModeFull, 0, ws)
	if !strings.Contains(prompt, bundlesPath) || !strings.Contains(prompt, "self-reflection and verification pass") {
		t.Fatalf("prompt missing bundle path or self-reflection rule:\n%s", prompt)
	}
}
