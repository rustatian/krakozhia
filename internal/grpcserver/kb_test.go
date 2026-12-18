package grpcserver

import (
	"context"
	"strings"
	"testing"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
)

func TestKnowledgeServiceValidation(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		call         func(context.Context, pb.KnowledgeServiceClient) error
		wantCode     codes.Code
		wantFindings int
	}{
		{
			name: "Search empty query returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.Search(ctx, &pb.SearchRequest{Query: "   "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "Search invalid form returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.Search(ctx, &pb.SearchRequest{Query: "grpc", Form: pb.SearchForm(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "Search invalid kind returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.Search(ctx, &pb.SearchRequest{Query: "grpc", Kind: pb.RecordKind(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "FindRelated empty id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.FindRelated(ctx, &pb.FindRelatedRequest{Id: "  "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "FindRelated invalid kind returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.FindRelated(ctx, &pb.FindRelatedRequest{Id: "doc-1", Kind: pb.RecordKind(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ListLinks empty target_id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.ListLinks(ctx, &pb.ListLinksRequest{TargetId: ""})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetProjectDetail empty project returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "  "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "SaveDocument negative expected_revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.SaveDocument(ctx, &pb.SaveDocumentRequest{
					Project:          "krakozhia",
					Name:             "spec",
					DocType:          "spec",
					Content:          "# Spec\n",
					ExpectedRevision: new(int32(-1)),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "SaveDocument hash in name returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.SaveDocument(ctx, &pb.SaveDocumentRequest{
					Project: "krakozhia",
					Name:    "bad#name",
					DocType: "spec",
					Content: "# Spec\n",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "SaveDocument secret returns InvalidArgument with SecretFindingsDetail",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.SaveDocument(ctx, &pb.SaveDocumentRequest{
					Project: "krakozhia",
					Name:    "secret-doc",
					DocType: "spec",
					Content: "token = \"ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890\"\n",
				})
				return err
			},
			wantCode:     codes.InvalidArgument,
			wantFindings: 1,
		},
		{
			name: "GetDocument negative revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.GetDocument(ctx, &pb.GetDocumentRequest{Id: "krakozhia/spec", Revision: -1})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetDocument empty id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.GetDocument(ctx, &pb.GetDocumentRequest{Id: "  "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "DeleteDocument empty id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.DeleteDocument(ctx, &pb.DeleteDocumentRequest{Id: ""})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetNote empty id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.GetNote(ctx, &pb.GetNoteRequest{Id: "  "})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "QueryBenchmarks invalid status returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.QueryBenchmarks(ctx, &pb.QueryBenchmarksRequest{Status: pb.BenchmarkStatus(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "CompareBenchmarks missing metric returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.CompareBenchmarks(ctx, &pb.CompareBenchmarksRequest{Project: "krakozhia", Suite: "grpc"})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "GetGlobalInstructions negative revision returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.GetGlobalInstructions(ctx, &pb.GetGlobalInstructionsRequest{Revision: -1})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ListLearnings invalid category returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.ListLearnings(ctx, &pb.ListLearningsRequest{Category: pb.LearningCategory(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "SaveLearning non-ASCII title without id returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.SaveLearning(ctx, &pb.SaveLearningRequest{
					Project:  "general",
					Category: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
					Title:    "!!!",
					Content:  "Rule body",
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ApplyLearningMerge nil target returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.ApplyLearningMerge(ctx, &pb.ApplyLearningMergeRequest{SourceIds: []string{"a", "b"}})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ListResources invalid topic returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.ListResources(ctx, &pb.ListResourcesRequest{Topics: []string{"INVALID TOPIC!!"}})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "DeleteProjectAlias empty alias returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.DeleteProjectAlias(ctx, &pb.DeleteProjectAliasRequest{Alias: ""})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "Reembed invalid target returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.Reembed(ctx, &pb.ReembedRequest{Target: pb.ReembedTarget(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
			err := tc.call(authedCtx(t.Context(), testGRPCToken), env.kb)
			st, ok := status.FromError(err)
			if !ok {
				t.Fatalf("expected gRPC status error, got %v", err)
			}
			if st.Code() != tc.wantCode {
				t.Fatalf("code = %s (%v), want %s", st.Code(), err, tc.wantCode)
			}
			if tc.wantFindings > 0 {
				var found int
				for _, d := range st.Details() {
					if fd, ok := d.(*pb.SecretFindingsDetail); ok {
						found = len(fd.GetFindings())
					}
				}
				if found != tc.wantFindings {
					t.Fatalf("findings details count = %d, want %d", found, tc.wantFindings)
				}
			}
		})
	}
}

func TestKnowledgeServiceIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		Inference: &stubInference{},
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	// Documents + CAS conflicts + historical section read.
	docV1, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "grpc-spec",
		DocType:          "spec",
		Title:            "gRPC Spec",
		Content:          "# Intro\n\nFirst revision.\n",
		ExpectedRevision: new(int32(0)),
	})
	if err != nil || docV1.GetId() != "krakozhia/grpc-spec" || docV1.GetRevision() != 1 {
		t.Fatalf("SaveDocument v1 = (%+v, %v)", docV1, err)
	}
	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "grpc-spec",
		DocType:          "spec",
		Content:          "# Intro\n\nShould conflict.\n",
		ExpectedRevision: new(int32(0)),
	}); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("SaveDocument create conflict code = %s (%v), want AlreadyExists", status.Code(err), err)
	}
	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "grpc-spec",
		DocType:          "spec",
		Content:          "# Intro\n\nStale CAS.\n",
		ExpectedRevision: new(int32(5)),
	}); status.Code(err) != codes.FailedPrecondition {
		t.Fatalf("SaveDocument stale rev code = %s (%v), want FailedPrecondition", status.Code(err), err)
	}
	docV2, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project:          "krakozhia",
		Name:             "grpc-spec",
		DocType:          "spec",
		Title:            "gRPC Spec",
		Content:          "# Intro\n\nSecond revision.\n",
		ExpectedRevision: new(int32(1)),
	})
	if err != nil || docV2.GetRevision() != 2 {
		t.Fatalf("SaveDocument v2 = (%+v, %v)", docV2, err)
	}

	gotDoc, err := env.kb.GetDocument(ctx, &pb.GetDocumentRequest{Id: "krakozhia/grpc-spec"})
	if err != nil || gotDoc.GetKind() != "document" || gotDoc.GetDocument().GetRevision() != 2 {
		t.Fatalf("GetDocument = (%+v, %v)", gotDoc, err)
	}
	gotChunk, err := env.kb.GetDocument(ctx, &pb.GetDocumentRequest{Id: "krakozhia/grpc-spec#0", Revision: 1})
	if err != nil || gotChunk.GetKind() != "chunk" || !strings.Contains(gotChunk.GetChunk().GetContent(), "First revision") {
		t.Fatalf("GetDocument historical chunk = (%+v, %v)", gotChunk, err)
	}
	if listed, err := env.kb.ListDocuments(ctx, &pb.ListDocumentsRequest{Project: "krakozhia"}); err != nil || len(listed.GetDocuments()) != 1 {
		t.Fatalf("ListDocuments = (%+v, %v)", listed, err)
	}

	// Notes CRUD and sync.
	if _, err := env.kb.SaveNote(ctx, &pb.SaveNoteRequest{
		Id:       "note-1",
		Project:  "krakozhia",
		NoteType: "project",
		Name:     "port-layout",
		Content:  "gRPC uses :9090.\n",
	}); err != nil {
		t.Fatalf("SaveNote: %v", err)
	}
	gotNote, err := env.kb.GetNote(ctx, &pb.GetNoteRequest{Id: "note-1"})
	if err != nil || gotNote.GetNote().GetName() != "port-layout" {
		t.Fatalf("GetNote = (%+v, %v)", gotNote, err)
	}
	hashes, err := env.kb.ListNoteHashes(ctx, &pb.ListNoteHashesRequest{})
	if err != nil || hashes.GetHashes()["note-1"] == "" {
		t.Fatalf("ListNoteHashes = (%+v, %v)", hashes, err)
	}

	// Benchmarks.
	bench, err := env.kb.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
		Project:    "krakozhia",
		Suite:      "grpc",
		Metric:     "latency_us",
		Value:      42.5,
		Unit:       "us",
		Status:     pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE,
		DocumentId: new("krakozhia/grpc-spec"),
	})
	if err != nil || bench.GetBenchmark().GetStatus() != pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE {
		t.Fatalf("RecordBenchmark = (%+v, %v)", bench, err)
	}
	if qBench, err := env.kb.QueryBenchmarks(ctx, &pb.QueryBenchmarksRequest{Project: "krakozhia", LatestOnly: true}); err != nil || len(qBench.GetBenchmarks()) != 1 {
		t.Fatalf("QueryBenchmarks = (%+v, %v)", qBench, err)
	}
	if cmpBench, err := env.kb.CompareBenchmarks(ctx, &pb.CompareBenchmarksRequest{Project: "krakozhia", Suite: "grpc", Metric: "latency_us"}); err != nil || len(cmpBench.GetBenchmarks()) != 1 {
		t.Fatalf("CompareBenchmarks = (%+v, %v)", cmpBench, err)
	}

	// FindRelated + ListLinks include benchmark->doc link.
	linksResp, err := env.kb.ListLinks(ctx, &pb.ListLinksRequest{
		TargetKind: pb.RecordKind_RECORD_KIND_DOC,
		TargetId:   "krakozhia/grpc-spec",
	})
	if err != nil {
		t.Fatalf("ListLinks: %v", err)
	}
	if relResp, err := env.kb.FindRelated(ctx, &pb.FindRelatedRequest{
		Kind:  pb.RecordKind_RECORD_KIND_DOC,
		Id:    "krakozhia/grpc-spec",
		Depth: 2,
		Limit: 5,
	}); err != nil || relResp.GetId() != "krakozhia/grpc-spec" {
		t.Fatalf("FindRelated = (%+v, %v), links=%+v", relResp, err, linksResp)
	}

	// Global instructions report latest_revision even when fetching rev 1.
	if _, err := env.kb.SaveGlobalInstructions(ctx, &pb.SaveGlobalInstructionsRequest{ContentMd: "# Rules v1\n"}); err != nil {
		t.Fatalf("SaveGlobalInstructions v1: %v", err)
	}
	if _, err := env.kb.SaveGlobalInstructions(ctx, &pb.SaveGlobalInstructionsRequest{ContentMd: "# Rules v2\n"}); err != nil {
		t.Fatalf("SaveGlobalInstructions v2: %v", err)
	}
	giRev1, err := env.kb.GetGlobalInstructions(ctx, &pb.GetGlobalInstructionsRequest{Revision: 1})
	if err != nil || giRev1.GetInstructions().GetRevision() != 1 || giRev1.GetLatestRevision() != 2 {
		t.Fatalf("GetGlobalInstructions rev1 = (%+v, %v)", giRev1, err)
	}

	// Learnings: auto-slug, create_only AlreadyExists, list facets/overlaps, scope update, delete.
	savedL, err := env.kb.SaveLearning(ctx, &pb.SaveLearningRequest{
		Project:    "krakozhia",
		Languages:  []string{"go"},
		Category:   pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
		Title:      "Prefer Table Tests",
		Content:    "Write flat table-driven Go tests.",
		Status:     pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		CreateOnly: true,
	})
	if err != nil || savedL.GetLearning().GetId() != "prefer-table-tests" {
		t.Fatalf("SaveLearning = (%+v, %v)", savedL, err)
	}
	if _, err := env.kb.SaveLearning(ctx, &pb.SaveLearningRequest{
		Id:         "prefer-table-tests",
		Project:    "krakozhia",
		Languages:  []string{"go"},
		Category:   pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
		Title:      "Prefer Table Tests",
		Content:    "Duplicate create_only.",
		Status:     pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		CreateOnly: true,
	}); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("SaveLearning create_only conflict code = %s (%v), want AlreadyExists", status.Code(err), err)
	}
	listedL, err := env.kb.ListLearnings(ctx, &pb.ListLearningsRequest{
		Project:         "krakozhia",
		Q:               "Table",
		IncludeFacets:   true,
		IncludeOverlaps: true,
	})
	if err != nil || len(listedL.GetLearnings()) != 1 || listedL.GetFacets() == nil {
		t.Fatalf("ListLearnings = (%+v, %v)", listedL, err)
	}
	if updatedL, err := env.kb.UpdateLearningScope(ctx, &pb.UpdateLearningScopeRequest{
		Id:        "prefer-table-tests",
		Project:   "general",
		Languages: []string{"go", "rust"},
	}); err != nil || updatedL.GetLearning().GetProject() != "" || len(updatedL.GetLearning().GetLanguages()) != 2 {
		t.Fatalf("UpdateLearningScope = (%+v, %v)", updatedL, err)
	}
	if _, err := env.kb.DeleteLearning(ctx, &pb.DeleteLearningRequest{Id: "prefer-table-tests"}); err != nil {
		t.Fatalf("DeleteLearning: %v", err)
	}

	// Resources: auto-slug, facets, get, delete.
	savedR, err := env.kb.SaveResource(ctx, &pb.SaveResourceRequest{
		Project:    "krakozhia",
		Languages:  []string{"go"},
		Topics:     []string{"grpc"},
		Title:      "gRPC Go Guide",
		Url:        "https://grpc.io/docs/languages/go/basics/",
		WhenToRead: "When modifying grpcserver handlers.",
	})
	if err != nil || savedR.GetResource().GetId() == "" {
		t.Fatalf("SaveResource = (%+v, %v)", savedR, err)
	}
	listedR, err := env.kb.ListResources(ctx, &pb.ListResourcesRequest{Project: "krakozhia", IncludeFacets: true})
	if err != nil || len(listedR.GetResources()) != 1 || listedR.GetFacets() == nil {
		t.Fatalf("ListResources = (%+v, %v)", listedR, err)
	}
	if _, err := env.kb.GetResource(ctx, &pb.GetResourceRequest{Id: savedR.GetResource().GetId()}); err != nil {
		t.Fatalf("GetResource: %v", err)
	}
	if _, err := env.kb.DeleteResource(ctx, &pb.DeleteResourceRequest{Id: savedR.GetResource().GetId()}); err != nil {
		t.Fatalf("DeleteResource: %v", err)
	}

	// Projects + Aliases + MergeProject.
	if _, err := env.kb.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "missing-project"}); status.Code(err) != codes.NotFound {
		t.Fatalf("GetProjectDetail empty code = %s (%v), want NotFound", status.Code(err), err)
	}
	if _, err := env.kb.SetProjectAlias(ctx, &pb.SetProjectAliasRequest{Alias: "krak", Canonical: "krakozhia"}); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}
	detail, err := env.kb.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "krak"})
	if err != nil || detail.GetProject() != "krakozhia" || len(detail.GetDocuments()) != 1 {
		t.Fatalf("GetProjectDetail = (%+v, %v)", detail, err)
	}
	if _, err := env.kb.DeleteProjectAlias(ctx, &pb.DeleteProjectAliasRequest{Alias: "krak"}); err != nil {
		t.Fatalf("DeleteProjectAlias: %v", err)
	}
	if _, err := env.kb.DeleteDocument(ctx, &pb.DeleteDocumentRequest{Id: "krakozhia/grpc-spec"}); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
}
