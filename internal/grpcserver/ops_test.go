package grpcserver

import (
	"context"
	"errors"
	"io"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestGetMetaAndPrompts(t *testing.T) {
	t.Parallel()

	t.Run("unconfigured store and healthy stub inference", func(t *testing.T) {
		t.Parallel()

		env := newGRPCTestEnv(t, server.Config{
			Version:   "0.9.1",
			PublicURL: "https://kb.example.com/",
			Inference: &stubInference{},
		}, testGRPCToken)

		resp, err := env.ops.GetMeta(authedCtx(t.Context(), testGRPCToken), &pb.GetMetaRequest{})
		if err != nil {
			t.Fatalf("GetMeta: %v", err)
		}
		if resp.GetVersion() != "0.9.1" {
			t.Fatalf("version = %q, want 0.9.1", resp.GetVersion())
		}
		if resp.GetPublicUrl() != "https://kb.example.com" {
			t.Fatalf("public_url = %q, want https://kb.example.com", resp.GetPublicUrl())
		}
		if !resp.GetInferenceEnabled() {
			t.Fatal("expected inference_enabled true")
		}
		if resp.GetTemporalEnabled() {
			t.Fatal("expected temporal_enabled false when AuditWorkflow is unset")
		}
		if resp.GetDatabaseStatus() != "unconfigured" {
			t.Fatalf("database_status = %q, want unconfigured", resp.GetDatabaseStatus())
		}
		if resp.GetStats() != nil {
			t.Fatalf("expected nil stats when store is unconfigured, got %+v", resp.GetStats())
		}
	})

	t.Run("prompts include categorized templates and builtin skill", func(t *testing.T) {
		t.Parallel()

		env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
		resp, err := env.ops.GetPrompts(authedCtx(t.Context(), testGRPCToken), &pb.GetPromptsRequest{})
		if err != nil {
			t.Fatalf("GetPrompts: %v", err)
		}
		if len(resp.GetTemplates()) == 0 {
			t.Fatal("expected non-empty prompt templates")
		}
		seenCategories := make(map[string]int)
		for _, tpl := range resp.GetTemplates() {
			if strings.TrimSpace(tpl.GetBodyMd()) == "" {
				t.Fatalf("template %q has empty body_md", tpl.GetId())
			}
			seenCategories[tpl.GetCategory()]++
		}
		for _, cat := range []string{"review", "tutorial", "enrichment", "merge"} {
			if seenCategories[cat] == 0 {
				t.Fatalf("missing category %q in templates (seen=%v)", cat, seenCategories)
			}
		}
		if len(resp.GetReviewSkills()) != 0 {
			t.Fatalf("expected empty review_skills when store is unconfigured, got %+v", resp.GetReviewSkills())
		}
		foundKrakozhia := slices.ContainsFunc(resp.GetSkills(), func(sk *pb.BuiltinInjectedSkill) bool {
			return sk.GetName() == "krakozhia" && strings.TrimSpace(sk.GetContentMd()) != ""
		})
		if !foundKrakozhia {
			t.Fatalf("expected builtin krakozhia skill in %+v", resp.GetSkills())
		}
	})
}

func TestOpsGetPromptsWithReviewSkillsIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	skillFile := func(name, desc string) []store.ReviewSkillFileInput {
		return []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: []byte("---\nname: " + name + "\ndescription: " + desc + "\n---\n# " + name + "\n")},
		}
	}
	if _, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:         "scoped-rust",
		Project:      new("rapira"),
		Languages:    new([]string{"rust"}),
		PathPatterns: new([]string{"crates/**"}),
		Lenses:       new([]string{"correctness-security"}),
		OverlayMD:    new("Focus on unsafe blocks."),
		Enabled:      new(true),
		Files:        skillFile("scoped-rust", "Audit Rust crates."),
	}); err != nil {
		t.Fatalf("UpsertReviewSkill scoped-rust: %v", err)
	}
	if _, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:    "disabled-general",
		Enabled: new(false),
		Files:   skillFile("disabled-general", "Disabled rule."),
	}); err != nil {
		t.Fatalf("UpsertReviewSkill disabled-general: %v", err)
	}

	resp, err := env.ops.GetPrompts(ctx, &pb.GetPromptsRequest{})
	if err != nil {
		t.Fatalf("GetPrompts: %v", err)
	}
	if len(resp.GetReviewSkills()) != 2 {
		t.Fatalf("review_skills len = %d, want 2 (%+v)", len(resp.GetReviewSkills()), resp.GetReviewSkills())
	}

	var foundScoped, foundDisabled bool
	for _, sk := range resp.GetReviewSkills() {
		switch sk.GetName() {
		case "scoped-rust":
			foundScoped = true
			if !sk.GetEnabled() || !sk.GetHasOverlay() || sk.GetProject() != "rapira" ||
				!slices.Equal(sk.GetLanguages(), []string{"rust"}) ||
				!slices.Equal(sk.GetPathPatterns(), []string{"crates/**"}) ||
				!slices.Equal(sk.GetLenses(), []string{"correctness-security"}) ||
				sk.GetFileCount() != 1 || sk.GetTotalBytes() == 0 {
				t.Fatalf("unexpected scoped-rust summary: %+v", sk)
			}
		case "disabled-general":
			foundDisabled = true
			if sk.GetEnabled() || sk.GetHasOverlay() || sk.GetProject() != "" {
				t.Fatalf("unexpected disabled-general summary: %+v", sk)
			}
		}
	}
	if !foundScoped || !foundDisabled {
		t.Fatalf("foundScoped=%v foundDisabled=%v", foundScoped, foundDisabled)
	}
}

func TestOpsJobsValidation(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		call     func(context.Context, pb.OpsServiceClient) error
		wantCode codes.Code
	}{
		{
			name: "ListJobs invalid status returns InvalidArgument",
			call: func(ctx context.Context, cli pb.OpsServiceClient) error {
				_, err := cli.ListJobs(ctx, &pb.ListJobsRequest{Status: pb.JobStatus(99)})
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "ListJobs without store returns Unavailable",
			call: func(ctx context.Context, cli pb.OpsServiceClient) error {
				_, err := cli.ListJobs(ctx, &pb.ListJobsRequest{Status: pb.JobStatus_JOB_STATUS_PENDING})
				return err
			},
			wantCode: codes.Unavailable,
		},
		{
			name: "WatchJobs invalid status returns InvalidArgument",
			call: func(ctx context.Context, cli pb.OpsServiceClient) error {
				st, err := cli.WatchJobs(ctx, &pb.WatchJobsRequest{Status: pb.JobStatus(99)})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchJobs negative poll interval returns InvalidArgument",
			call: func(ctx context.Context, cli pb.OpsServiceClient) error {
				st, err := cli.WatchJobs(ctx, &pb.WatchJobsRequest{PollIntervalSeconds: -1})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.InvalidArgument,
		},
		{
			name: "WatchJobs without store returns Unavailable",
			call: func(ctx context.Context, cli pb.OpsServiceClient) error {
				st, err := cli.WatchJobs(ctx, &pb.WatchJobsRequest{})
				if err != nil {
					return err
				}
				_, err = st.Recv()
				return err
			},
			wantCode: codes.Unavailable,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()

			env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
			err := tc.call(authedCtx(t.Context(), testGRPCToken), env.ops)
			if gotCode := status.Code(err); gotCode != tc.wantCode {
				t.Fatalf("code = %s (%v), want %s", gotCode, err, tc.wantCode)
			}
		})
	}
}

func TestOpsJobsIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:     st,
		Inference: &stubInference{},
		Version:   "0.9.2",
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	metaResp, err := env.ops.GetMeta(ctx, &pb.GetMetaRequest{})
	if err != nil {
		t.Fatalf("GetMeta: %v", err)
	}
	if metaResp.GetDatabaseStatus() != "ok" || metaResp.GetInferenceStatus() != "ok" {
		t.Fatalf("unexpected health statuses: db=%q inf=%q", metaResp.GetDatabaseStatus(), metaResp.GetInferenceStatus())
	}

	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "ops-spec-1",
		DocType: "spec",
		Content: "# Ops Spec 1\n\nInitial content.\n",
	}); err != nil {
		t.Fatalf("SaveDocument 1: %v", err)
	}

	listResp, err := env.ops.ListJobs(ctx, &pb.ListJobsRequest{
		Project: "krakozhia",
		Status:  pb.JobStatus_JOB_STATUS_PENDING,
		Limit:   10,
	})
	if err != nil {
		t.Fatalf("ListJobs: %v", err)
	}
	if len(listResp.GetJobs()) == 0 || listResp.GetCountsByStatus()["pending"] == 0 {
		t.Fatalf("expected pending jobs and counts, got %+v", listResp)
	}

	watchCtx, cancelWatch := context.WithTimeout(ctx, 10*time.Second)
	defer cancelWatch()

	stream, err := env.ops.WatchJobs(watchCtx, &pb.WatchJobsRequest{
		Project:             "krakozhia",
		PollIntervalSeconds: 1,
	})
	if err != nil {
		t.Fatalf("WatchJobs: %v", err)
	}
	first, err := stream.Recv()
	if err != nil {
		t.Fatalf("WatchJobs initial Recv: %v", err)
	}
	initialCount := len(first.GetJobs())
	if initialCount == 0 {
		t.Fatalf("expected initial job snapshot, got %+v", first)
	}

	// Enqueue a second enrichment job and assert WatchJobs streams the changed snapshot.
	if _, err := env.kb.SaveDocument(ctx, &pb.SaveDocumentRequest{
		Project: "krakozhia",
		Name:    "ops-spec-2",
		DocType: "spec",
		Content: "# Ops Spec 2\n\nSecond job.\n",
	}); err != nil {
		t.Fatalf("SaveDocument 2: %v", err)
	}

	second, err := stream.Recv()
	if err != nil {
		t.Fatalf("WatchJobs update Recv: %v", err)
	}
	if len(second.GetJobs()) <= initialCount {
		t.Fatalf("expected updated job count > %d, got %d", initialCount, len(second.GetJobs()))
	}

	// Shutdown closes WatchJobs streams immediately without waiting for poll timeout.
	shutCtx, shutCancel := context.WithTimeout(context.WithoutCancel(ctx), 3*time.Second)
	defer shutCancel()
	env.grpcSrv.Shutdown(shutCtx)

	_, err = stream.Recv()
	if err == nil {
		t.Fatal("expected stream Recv to terminate after Shutdown")
	}
	if !errors.Is(err, io.EOF) && status.Code(err) != codes.Canceled && status.Code(err) != codes.Unavailable {
		t.Fatalf("unexpected error after Shutdown: %v", err)
	}
}

func TestJobsWatchEqual(t *testing.T) {
	t.Parallel()

	ts1 := timestamppb.New(time.Date(2026, 12, 18, 12, 0, 0, 0, time.UTC))
	ts2 := timestamppb.New(ts1.AsTime().Add(3 * time.Second))
	baseJob := &pb.EnrichmentJob{
		Id:        1,
		Project:   "alpha",
		TargetId:  "alpha/doc-1",
		Status:    pb.JobStatus_JOB_STATUS_PENDING,
		Attempts:  1,
		UpdatedAt: ts1,
	}

	cases := []struct {
		name string
		a    *pb.WatchJobsResponse
		b    *pb.WatchJobsResponse
		want bool
	}{
		{
			name: "identical jobs ignore SampledAt",
			a: &pb.WatchJobsResponse{
				Jobs:           []*pb.EnrichmentJob{baseJob},
				CountsByStatus: map[string]int64{"pending": 1},
				SampledAt:      ts1,
			},
			b: &pb.WatchJobsResponse{
				Jobs: []*pb.EnrichmentJob{{
					Id:        1,
					Project:   "alpha",
					TargetId:  "alpha/doc-1",
					Status:    pb.JobStatus_JOB_STATUS_PENDING,
					Attempts:  1,
					UpdatedAt: ts1,
				}},
				CountsByStatus: map[string]int64{"pending": 1},
				SampledAt:      ts2,
			},
			want: true,
		},
		{
			name: "Project change with identical UpdatedAt returns false",
			a: &pb.WatchJobsResponse{
				Jobs:           []*pb.EnrichmentJob{baseJob},
				CountsByStatus: map[string]int64{"pending": 1},
			},
			b: &pb.WatchJobsResponse{
				Jobs: []*pb.EnrichmentJob{{
					Id:        1,
					Project:   "beta",
					TargetId:  "alpha/doc-1",
					Status:    pb.JobStatus_JOB_STATUS_PENDING,
					Attempts:  1,
					UpdatedAt: ts1,
				}},
				CountsByStatus: map[string]int64{"pending": 1},
			},
			want: false,
		},
		{
			name: "TargetId change with identical UpdatedAt returns false",
			a: &pb.WatchJobsResponse{
				Jobs:           []*pb.EnrichmentJob{baseJob},
				CountsByStatus: map[string]int64{"pending": 1},
			},
			b: &pb.WatchJobsResponse{
				Jobs: []*pb.EnrichmentJob{{
					Id:        1,
					Project:   "alpha",
					TargetId:  "beta/doc-1",
					Status:    pb.JobStatus_JOB_STATUS_PENDING,
					Attempts:  1,
					UpdatedAt: ts1,
				}},
				CountsByStatus: map[string]int64{"pending": 1},
			},
			want: false,
		},
		{
			name: "CountsByStatus change returns false",
			a: &pb.WatchJobsResponse{
				Jobs:           []*pb.EnrichmentJob{baseJob},
				CountsByStatus: map[string]int64{"pending": 1},
			},
			b: &pb.WatchJobsResponse{
				Jobs:           []*pb.EnrichmentJob{baseJob},
				CountsByStatus: map[string]int64{"running": 1},
			},
			want: false,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := jobsWatchEqual(tc.a, tc.b); got != tc.want {
				t.Fatalf("jobsWatchEqual() = %v, want %v", got, tc.want)
			}
		})
	}
}
