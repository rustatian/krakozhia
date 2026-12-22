package grpcserver

import (
	"context"
	"crypto/sha256"
	"math"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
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
			name: "RecordBenchmark NaN value returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project: "krakozhia",
					Suite:   "grpc",
					Metric:  "latency_us",
					Value:   math.NaN(),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "RecordBenchmark +Inf value returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project: "krakozhia",
					Suite:   "grpc",
					Metric:  "latency_us",
					Value:   math.Inf(1),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "RecordBenchmark -Inf value returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project: "krakozhia",
					Suite:   "grpc",
					Metric:  "latency_us",
					Value:   math.Inf(-1),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "RecordBenchmark NaN delta_pct returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project:  "krakozhia",
					Suite:    "grpc",
					Metric:   "latency_us",
					Value:    1.0,
					DeltaPct: new(math.NaN()),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "RecordBenchmark +Inf delta_pct returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project:  "krakozhia",
					Suite:    "grpc",
					Metric:   "latency_us",
					Value:    1.0,
					DeltaPct: new(math.Inf(1)),
				})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "RecordBenchmark -Inf delta_pct returns InvalidArgument",
			call: func(ctx context.Context, cli pb.KnowledgeServiceClient) error {
				_, err := cli.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
					Project:  "krakozhia",
					Suite:    "grpc",
					Metric:   "latency_us",
					Value:    1.0,
					DeltaPct: new(math.Inf(-1)),
				})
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
		Store: st,
		Inference: &stubInference{
			chatJSONResp: `{"id":"merged-rule","category":"engineering","project":"krakozhia","languages":["go"],"title":"Merged Rule","content":"Unified Go rule for tests."}`,
			embedFn: func(text string) []float32 {
				vec := make([]float32, 1024)
				if strings.Contains(strings.ToLower(text), "grpc") {
					vec[0] = 1
					return vec
				}
				sum := sha256.Sum256([]byte(text))
				var sq float64
				for i, b := range sum {
					v := float64(int(b)-128) + 0.5
					vec[i+1] = float32(v)
					sq += v * v
				}
				norm := float32(math.Sqrt(sq))
				for i := 1; i <= len(sum); i++ {
					vec[i] /= norm
				}
				return vec
			},
		},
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
	searchResp, err := env.kb.Search(ctx, &pb.SearchRequest{
		Query:   "grpc",
		Project: "krakozhia",
		Rerank:  true,
		Limit:   5,
	})
	if err != nil || !slices.ContainsFunc(searchResp.GetHits(), func(h *pb.SearchHit) bool {
		return h.GetDocumentId() == "krakozhia/grpc-spec"
	}) {
		t.Fatalf("Search = (%+v, %v)", searchResp, err)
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
	if _, err := env.kb.RecordBenchmark(ctx, &pb.RecordBenchmarkRequest{
		Project: "krakozhia",
		Suite:   "grpc",
		Metric:  "latency_us",
		Value:   math.NaN(),
		Unit:    "us",
	}); status.Code(err) != codes.InvalidArgument {
		t.Fatalf("RecordBenchmark NaN code = %s (%v), want InvalidArgument", status.Code(err), err)
	}
	if qBench, err := env.kb.QueryBenchmarks(ctx, &pb.QueryBenchmarksRequest{Project: "krakozhia", LatestOnly: true}); err != nil || len(qBench.GetBenchmarks()) != 1 {
		t.Fatalf("QueryBenchmarks = (%+v, %v)", qBench, err)
	}
	if cmpBench, err := env.kb.CompareBenchmarks(ctx, &pb.CompareBenchmarksRequest{Project: "krakozhia", Suite: "grpc", Metric: "latency_us"}); err != nil || len(cmpBench.GetBenchmarks()) != 1 {
		t.Fatalf("CompareBenchmarks = (%+v, %v)", cmpBench, err)
	}

	// FindRelated + ListLinks verify seeded manual link and derived benchmark->doc link.
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "note",
		SourceID:   "note-1",
		TargetKind: "doc",
		TargetID:   "krakozhia/grpc-spec",
		Relation:   "related_to",
		Source:     "manual",
	}); err != nil {
		t.Fatalf("AddRecordLink: %v", err)
	}
	linksResp, err := env.kb.ListLinks(ctx, &pb.ListLinksRequest{
		TargetKind: pb.RecordKind_RECORD_KIND_DOC,
		TargetId:   "krakozhia/grpc-spec",
	})
	if err != nil {
		t.Fatalf("ListLinks: %v", err)
	}
	if !slices.ContainsFunc(linksResp.GetLinks(), func(l *pb.RecordLink) bool {
		return l.GetSourceKind() == "note" && l.GetSourceId() == "note-1" &&
			l.GetTargetKind() == "doc" && l.GetTargetId() == "krakozhia/grpc-spec" &&
			l.GetRelation() == "related_to"
	}) {
		t.Fatalf("ListLinks missing seeded note->doc link: %+v", linksResp.GetLinks())
	}
	relResp, err := env.kb.FindRelated(ctx, &pb.FindRelatedRequest{
		Kind:  pb.RecordKind_RECORD_KIND_DOC,
		Id:    "krakozhia/grpc-spec",
		Depth: 2,
		Limit: 5,
	})
	if err != nil || relResp.GetId() != "krakozhia/grpc-spec" {
		t.Fatalf("FindRelated = (%+v, %v)", relResp, err)
	}
	wantBenchID := strconv.FormatInt(bench.GetBenchmark().GetId(), 10)
	hasManualRef := slices.ContainsFunc(relResp.GetGraphLinks(), func(g *pb.RelatedRecord) bool {
		return g.GetKind() == "note" && g.GetId() == "note-1" && g.GetRelation() == "related_to"
	})
	hasBenchEvidencedBy := slices.ContainsFunc(relResp.GetGraphLinks(), func(g *pb.RelatedRecord) bool {
		return g.GetKind() == "benchmark" && g.GetId() == wantBenchID &&
			g.GetRelation() == "evidenced_by" && g.GetDirection() == "incoming"
	})
	if !hasManualRef || !hasBenchEvidencedBy {
		t.Fatalf("FindRelated GraphLinks missing manual=%v benchmark=%v: %+v", hasManualRef, hasBenchEvidencedBy, relResp.GetGraphLinks())
	}

	syncResp, err := env.kb.SyncNotes(ctx, &pb.SyncNotesRequest{
		Notes: []*pb.SaveNoteRequest{
			{
				Id:       "note-2",
				Project:  "krakozhia",
				NoteType: "project",
				Name:     "port-layout-v2",
				Content:  "gRPC listens on :9090.\n",
			},
		},
		DeleteIds: []string{"note-1"},
	})
	if err != nil || syncResp.GetWritten() != 1 || syncResp.GetDeleted() != 1 || len(syncResp.GetErrors()) != 0 {
		t.Fatalf("SyncNotes = (%+v, %v)", syncResp, err)
	}
	if _, err := env.kb.GetNote(ctx, &pb.GetNoteRequest{Id: "note-1"}); status.Code(err) != codes.NotFound {
		t.Fatalf("GetNote deleted code = %s (%v), want NotFound", status.Code(err), err)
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

	// Blank-ID SaveLearning slug collision returns AlreadyExists and preserves the existing learning.
	slugFirst, err := env.kb.SaveLearning(ctx, &pb.SaveLearningRequest{
		Project:   "krakozhia",
		Languages: []string{"cpp"},
		Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
		Title:     "C++ build flags",
		Content:   "Keep warning flags enabled.",
		Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
	})
	if err != nil || slugFirst.GetLearning().GetId() != "c-build-flags" {
		t.Fatalf("SaveLearning auto-slug first = (%+v, %v)", slugFirst, err)
	}
	if _, err := env.kb.SaveLearning(ctx, &pb.SaveLearningRequest{
		Project:   "krakozhia",
		Languages: []string{"csharp"},
		Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
		Title:     "C# build flags",
		Content:   "Should not overwrite existing slug.",
		Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
	}); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("SaveLearning auto-slug collision code = %s (%v), want AlreadyExists", status.Code(err), err)
	}
	listSlug, err := env.kb.ListLearnings(ctx, &pb.ListLearningsRequest{Project: "krakozhia"})
	if err != nil {
		t.Fatalf("ListLearnings after collision: %v", err)
	}
	if !slices.ContainsFunc(listSlug.GetLearnings(), func(l *pb.Learning) bool {
		return l.GetId() == "c-build-flags" && l.GetTitle() == "C++ build flags" && l.GetContent() == "Keep warning flags enabled."
	}) {
		t.Fatalf("expected original c-build-flags learning preserved, got %+v", listSlug.GetLearnings())
	}

	// DraftLearningMerge and ApplyLearningMerge (collision -> AlreadyExists, merge into source -> DeletedIds).
	for _, seed := range []*pb.SaveLearningRequest{
		{
			Id:        "merge-src-1",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
			Title:     "Go rule one",
			Content:   "First Go testing rule.",
			Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		},
		{
			Id:        "merge-src-2",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
			Title:     "Go rule two",
			Content:   "Second Go testing rule.",
			Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		},
		{
			Id:        "merge-existing",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
			Title:     "Existing non-source rule",
			Content:   "Unrelated active learning.",
			Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		},
	} {
		if _, err := env.kb.SaveLearning(ctx, seed); err != nil {
			t.Fatalf("SaveLearning(%s): %v", seed.GetId(), err)
		}
	}
	draft, err := env.kb.DraftLearningMerge(ctx, &pb.DraftLearningMergeRequest{
		SourceIds: []string{"merge-src-1", "merge-src-2"},
	})
	if err != nil || draft.GetTitle() != "Merged Rule" || draft.GetContent() != "Unified Go rule for tests." || len(draft.GetSourceIds()) != 2 {
		t.Fatalf("DraftLearningMerge = (%+v, %v)", draft, err)
	}
	if _, err := env.kb.ApplyLearningMerge(ctx, &pb.ApplyLearningMergeRequest{
		SourceIds: []string{"merge-src-1", "merge-src-2"},
		Target: &pb.SaveLearningRequest{
			Id:        "merge-existing",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
			Title:     "Merged Rule",
			Content:   "Unified Go rule for tests.",
			Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		},
	}); status.Code(err) != codes.AlreadyExists {
		t.Fatalf("ApplyLearningMerge existing target code = %s (%v), want AlreadyExists", status.Code(err), err)
	}
	merged, err := env.kb.ApplyLearningMerge(ctx, &pb.ApplyLearningMergeRequest{
		SourceIds: []string{"merge-src-1", "merge-src-2"},
		Target: &pb.SaveLearningRequest{
			Id:        "merge-src-1",
			Project:   "krakozhia",
			Languages: []string{"go"},
			Category:  pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING,
			Title:     "Merged Rule",
			Content:   "Unified Go rule for tests.",
			Status:    pb.LearningStatus_LEARNING_STATUS_ACTIVE,
		},
	})
	if err != nil || merged.GetLearning().GetId() != "merge-src-1" || !slices.Equal(merged.GetDeletedIds(), []string{"merge-src-2"}) {
		t.Fatalf("ApplyLearningMerge = (%+v, %v)", merged, err)
	}
	afterMerge, err := env.kb.ListLearnings(ctx, &pb.ListLearningsRequest{Project: "krakozhia"})
	if err != nil {
		t.Fatalf("ListLearnings after merge: %v", err)
	}
	if slices.ContainsFunc(afterMerge.GetLearnings(), func(l *pb.Learning) bool {
		return l.GetId() == "merge-src-2"
	}) {
		t.Fatalf("expected merge-src-2 deleted, got %+v", afterMerge.GetLearnings())
	}

	// Resources: auto-slug, facets, get, delete, concurrent slug allocation, resource-only project facets.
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
	gotR, err := env.kb.GetResource(ctx, &pb.GetResourceRequest{Id: savedR.GetResource().GetId()})
	if err != nil || gotR.GetResource().GetId() != savedR.GetResource().GetId() ||
		gotR.GetResource().GetProject() != "krakozhia" ||
		gotR.GetResource().GetTitle() != "gRPC Go Guide" ||
		gotR.GetResource().GetUrl() != "https://grpc.io/docs/languages/go/basics/" ||
		gotR.GetResource().GetWhenToRead() != "When modifying grpcserver handlers." ||
		!slices.Equal(gotR.GetResource().GetLanguages(), []string{"go"}) ||
		!slices.Equal(gotR.GetResource().GetTopics(), []string{"grpc"}) {
		t.Fatalf("GetResource = (%+v, %v)", gotR, err)
	}
	if _, err := env.kb.DeleteResource(ctx, &pb.DeleteResourceRequest{Id: savedR.GetResource().GetId()}); err != nil {
		t.Fatalf("DeleteResource: %v", err)
	}

	urls := []string{"https://example.com/ref-a", "https://example.com/ref-b"}
	ready := make(chan struct{})
	concRes := make([]*pb.Resource, len(urls))
	concErrs := make([]error, len(urls))
	var concWG sync.WaitGroup
	for i, u := range urls {
		concWG.Go(func() {
			<-ready
			out, saveErr := env.kb.SaveResource(ctx, &pb.SaveResourceRequest{
				Project:    "krakozhia",
				Title:      "API reference",
				Url:        u,
				WhenToRead: "During gRPC API work.",
			})
			concErrs[i] = saveErr
			if out != nil {
				concRes[i] = out.GetResource()
			}
		})
	}
	close(ready)
	concWG.Wait()
	for i, saveErr := range concErrs {
		if saveErr != nil || concRes[i] == nil || concRes[i].GetId() == "" {
			t.Fatalf("concurrent SaveResource[%d] = (%+v, %v)", i, concRes[i], saveErr)
		}
	}
	if concRes[0].GetId() == concRes[1].GetId() {
		t.Fatalf("expected distinct generated resource IDs, got %q twice", concRes[0].GetId())
	}
	for i, wantURL := range urls {
		checkR, err := env.kb.GetResource(ctx, &pb.GetResourceRequest{Id: concRes[i].GetId()})
		if err != nil || checkR.GetResource().GetUrl() != wantURL {
			t.Fatalf("GetResource(concurrent %s) = (%+v, %v), want URL %q", concRes[i].GetId(), checkR, err, wantURL)
		}
	}

	resOnly, err := env.kb.SaveResource(ctx, &pb.SaveResourceRequest{
		Project:    "resources-only-proj",
		Languages:  []string{"go"},
		Topics:     []string{"ops"},
		Title:      "Standalone Ref",
		Url:        "https://example.com/standalone",
		WhenToRead: "When debugging deployment.",
	})
	if err != nil || resOnly.GetResource().GetId() == "" {
		t.Fatalf("SaveResource(resources-only-proj) = (%+v, %v)", resOnly, err)
	}
	resFacets, err := env.kb.ListResources(ctx, &pb.ListResourcesRequest{IncludeFacets: true})
	if err != nil || !slices.Contains(resFacets.GetFacets().GetProjects(), "resources-only-proj") {
		t.Fatalf("ListResources facets = (%+v, %v)", resFacets.GetFacets(), err)
	}
	learnFacets, err := env.kb.ListLearnings(ctx, &pb.ListLearningsRequest{IncludeFacets: true})
	if err != nil || !slices.Contains(learnFacets.GetFacets().GetProjects(), "resources-only-proj") {
		t.Fatalf("ListLearnings facets = (%+v, %v)", learnFacets.GetFacets(), err)
	}
	gotResOnly, err := env.kb.GetResource(ctx, &pb.GetResourceRequest{Id: resOnly.GetResource().GetId()})
	if err != nil || gotResOnly.GetResource().GetId() != resOnly.GetResource().GetId() ||
		gotResOnly.GetResource().GetProject() != "resources-only-proj" ||
		gotResOnly.GetResource().GetTitle() != "Standalone Ref" ||
		gotResOnly.GetResource().GetUrl() != "https://example.com/standalone" ||
		gotResOnly.GetResource().GetWhenToRead() != "When debugging deployment." ||
		!slices.Equal(gotResOnly.GetResource().GetLanguages(), []string{"go"}) ||
		!slices.Equal(gotResOnly.GetResource().GetTopics(), []string{"ops"}) {
		t.Fatalf("GetResource(resources-only-proj) = (%+v, %v)", gotResOnly, err)
	}

	ingestResp, err := env.kb.IngestChats(ctx, &pb.IngestChatsRequest{
		Chats: []*pb.IngestChatInput{
			{
				Id:          "chat-1",
				SourceAgent: "codex",
				ExternalId:  "ext-1",
				Project:     "krakozhia",
				Title:       "gRPC design chat",
				RawExcerpt:  "User: design gRPC server.\nAssistant: use protobuf and buf.",
			},
		},
	})
	if err != nil || ingestResp.GetQueued() != 1 || len(ingestResp.GetErrors()) != 0 {
		t.Fatalf("IngestChats = (%+v, %v)", ingestResp, err)
	}

	projectsResp, err := env.kb.ListProjects(ctx, &pb.ListProjectsRequest{})
	if err != nil || len(projectsResp.GetProjects()) == 0 ||
		projectsResp.GetStats().GetDocuments() < 1 ||
		projectsResp.GetStats().GetResources() < 3 ||
		!slices.ContainsFunc(projectsResp.GetProjects(), func(p *pb.ProjectSummary) bool {
			return p.GetProject() == "krakozhia" && p.GetDocuments() >= 1 && p.GetNotes() >= 1
		}) ||
		!slices.Contains(projectsResp.GetLearningProjects(), "krakozhia") {
		t.Fatalf("ListProjects = (%+v, %v)", projectsResp, err)
	}

	// Projects + Aliases + MergeProject + Reembed.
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

	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "old-proj",
		Name:    "legacy-spec",
		DocType: "spec",
		Title:   "Legacy Spec",
		Content: "# Legacy\n",
	}); err != nil {
		t.Fatalf("SaveDocument(old-proj): %v", err)
	}
	mergedProj, err := env.kb.MergeProject(ctx, &pb.MergeProjectRequest{From: "old-proj", To: "krakozhia"})
	if err != nil || mergedProj.GetFrom() != "old-proj" || mergedProj.GetTo() != "krakozhia" || mergedProj.GetDocumentsMoved() < 1 {
		t.Fatalf("MergeProject = (%+v, %v)", mergedProj, err)
	}
	aliasedDoc, err := env.kb.GetDocument(ctx, &pb.GetDocumentRequest{Id: "old-proj/legacy-spec"})
	if err != nil || aliasedDoc.GetDocument().GetId() != "krakozhia/legacy-spec" || aliasedDoc.GetDocument().GetProject() != "krakozhia" {
		t.Fatalf("GetDocument(old-proj/legacy-spec) = (%+v, %v)", aliasedDoc, err)
	}
	aliasedDetail, err := env.kb.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "old-proj"})
	if err != nil || aliasedDetail.GetProject() != "krakozhia" {
		t.Fatalf("GetProjectDetail(old-proj) = (%+v, %v)", aliasedDetail, err)
	}
	if _, err := env.kb.DeleteProjectAlias(ctx, &pb.DeleteProjectAliasRequest{Alias: "old-proj"}); err != nil {
		t.Fatalf("DeleteProjectAlias(old-proj): %v", err)
	}
	if _, err := env.kb.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "old-proj"}); status.Code(err) != codes.NotFound {
		t.Fatalf("GetProjectDetail(old-proj) after DeleteProjectAlias code = %s (%v), want NotFound", status.Code(err), err)
	}

	reembedResp, err := env.kb.Reembed(ctx, &pb.ReembedRequest{
		Target:    pb.ReembedTarget_REEMBED_TARGET_ALL,
		BatchSize: 50,
	})
	if err != nil || len(reembedResp.GetResults()) == 0 {
		t.Fatalf("Reembed = (%+v, %v)", reembedResp, err)
	}
	for _, r := range reembedResp.GetResults() {
		if !r.GetDone() {
			t.Fatalf("expected Reembed result Done=true, got %+v", r)
		}
	}

	if _, err := env.kb.DeleteDocument(ctx, &pb.DeleteDocumentRequest{Id: "krakozhia/grpc-spec"}); err != nil {
		t.Fatalf("DeleteDocument: %v", err)
	}
}

func TestGetProjectDetailIncludesDraftAndRecent14dPRs(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	now := time.Now().UTC().Truncate(time.Second)
	if err := st.UpsertGitHubRepoLive(ctx, store.GitHubRepo{
		FullName: "rustatian/proj14",
		Project:  "proj14",
	}); err != nil {
		t.Fatalf("UpsertGitHubRepoLive: %v", err)
	}

	items := []store.GitHubItem{
		{
			RepoFullName:    "rustatian/proj14",
			Project:         "proj14",
			Kind:            "pr",
			Number:          1,
			State:           "open",
			Title:           "Open PR",
			GitHubCreatedAt: now.Add(-48 * time.Hour),
			GitHubUpdatedAt: now.Add(-1 * time.Hour),
		},
		{
			RepoFullName:    "rustatian/proj14",
			Project:         "proj14",
			Kind:            "pr",
			Number:          2,
			State:           "draft",
			IsDraft:         true,
			Title:           "Draft PR",
			GitHubCreatedAt: now.Add(-48 * time.Hour),
			GitHubUpdatedAt: now.Add(-2 * time.Hour),
		},
		{
			RepoFullName:    "rustatian/proj14",
			Project:         "proj14",
			Kind:            "issue",
			Number:          3,
			State:           "open",
			Title:           "Open Issue",
			GitHubCreatedAt: now.Add(-48 * time.Hour),
			GitHubUpdatedAt: now.Add(-3 * time.Hour),
		},
		{
			RepoFullName:    "rustatian/proj14",
			Project:         "proj14",
			Kind:            "pr",
			Number:          4,
			State:           "merged",
			Title:           "Merged 5d ago",
			GitHubCreatedAt: now.Add(-10 * 24 * time.Hour),
			GitHubUpdatedAt: now.Add(-5 * 24 * time.Hour),
			MergedAt:        new(now.Add(-5 * 24 * time.Hour)),
		},
		{
			RepoFullName:    "rustatian/proj14",
			Project:         "proj14",
			Kind:            "pr",
			Number:          5,
			State:           "closed",
			Title:           "Closed 30d ago",
			GitHubCreatedAt: now.Add(-40 * 24 * time.Hour),
			GitHubUpdatedAt: now.Add(-30 * 24 * time.Hour),
			ClosedAt:        new(now.Add(-30 * 24 * time.Hour)),
		},
	}
	for _, it := range items {
		if _, err := st.UpsertGitHubItemFromWebhook(ctx, it, false); err != nil {
			t.Fatalf("UpsertGitHubItemFromWebhook(%s #%d): %v", it.Kind, it.Number, err)
		}
	}

	detail, err := env.kb.GetProjectDetail(ctx, &pb.GetProjectDetailRequest{Project: "proj14"})
	if err != nil {
		t.Fatalf("GetProjectDetail: %v", err)
	}
	gotIDs := make([]string, 0, len(detail.GetGithubItems()))
	for _, it := range detail.GetGithubItems() {
		gotIDs = append(gotIDs, it.GetId())
	}
	wantIncluded := []string{
		"rustatian/proj14#pr:1",
		"rustatian/proj14#pr:2",
		"rustatian/proj14#issue:3",
		"rustatian/proj14#pr:4",
	}
	for _, id := range wantIncluded {
		if !slices.Contains(gotIDs, id) {
			t.Fatalf("GetProjectDetail missing %s; got %v", id, gotIDs)
		}
	}
	if slices.Contains(gotIDs, "rustatian/proj14#pr:5") {
		t.Fatalf("GetProjectDetail should exclude closed PR updated 30d ago; got %v", gotIDs)
	}
}
