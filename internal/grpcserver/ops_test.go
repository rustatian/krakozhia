package grpcserver

import (
	"context"
	"errors"
	"io"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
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
		if resp.GetDatabaseStatus() != "unconfigured" {
			t.Fatalf("database_status = %q, want unconfigured", resp.GetDatabaseStatus())
		}
		if resp.GetStats() != nil {
			t.Fatalf("expected nil stats when store is unconfigured, got %+v", resp.GetStats())
		}
	})

	t.Run("prompts include base templates and builtin skill", func(t *testing.T) {
		t.Parallel()

		env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
		resp, err := env.ops.GetPrompts(authedCtx(t.Context(), testGRPCToken), &pb.GetPromptsRequest{})
		if err != nil {
			t.Fatalf("GetPrompts: %v", err)
		}
		if len(resp.GetTemplates()) == 0 {
			t.Fatal("expected non-empty prompt templates")
		}
		foundKrakozhia := false
		for _, sk := range resp.GetSkills() {
			if sk.GetName() == "krakozhia" && strings.TrimSpace(sk.GetContentMd()) != "" {
				foundKrakozhia = true
				break
			}
		}
		if !foundKrakozhia {
			t.Fatalf("expected builtin krakozhia skill in %+v", resp.GetSkills())
		}
	})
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
