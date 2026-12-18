package cli_test

import (
	"bytes"
	"context"
	"strings"
	"testing"

	"google.golang.org/grpc"

	"github.com/rustatian/krakozhia/internal/cli"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
)

type fakeAdminKnowledgeServer struct {
	pb.UnimplementedKnowledgeServiceServer
	seen *[]*pb.ReembedRequest
}

func (s *fakeAdminKnowledgeServer) Reembed(_ context.Context, req *pb.ReembedRequest) (*pb.ReembedResponse, error) {
	*s.seen = append(*s.seen, req)
	if req.GetTarget() == pb.ReembedTarget_REEMBED_TARGET_CHUNKS && req.GetAfterId() == "" {
		return &pb.ReembedResponse{
			Results: []*pb.ReembedTableResult{{
				Target:      pb.ReembedTarget_REEMBED_TARGET_CHUNKS,
				Processed:   1,
				Updated:     1,
				NextAfterId: "doc/a#0",
				Done:        false,
			}},
		}, nil
	}
	return &pb.ReembedResponse{
		Results: []*pb.ReembedTableResult{{
			Target:    req.GetTarget(),
			Processed: 1,
			Updated:   1,
			Done:      true,
		}},
		GlobalRulesReset: true,
	}, nil
}

func TestAdminReembedCLI(t *testing.T) {
	var seen []*pb.ReembedRequest
	target := startCLITestGRPC(t, "secret-token", func(srv *grpc.Server) {
		pb.RegisterKnowledgeServiceServer(srv, &fakeAdminKnowledgeServer{seen: &seen})
	})
	setupTestEnv(t, target, "secret-token")

	var stdout, stderr bytes.Buffer
	if err := cli.Run([]string{"admin", "reembed", "--batch-size", "1"}, strings.NewReader(""), &stdout, &stderr); err != nil {
		t.Fatalf("admin reembed error = %v, stderr=%q", err, stderr.String())
	}
	if len(seen) != 6 {
		t.Fatalf("expected 6 paginated requests (2 for chunks + 1 each for 4 tables), got %d: %+v", len(seen), seen)
	}
	if seen[0].GetTarget() != pb.ReembedTarget_REEMBED_TARGET_CHUNKS || seen[1].GetAfterId() != "doc/a#0" {
		t.Fatalf("chunks pagination = %+v", seen[:2])
	}
	if !strings.Contains(stdout.String(), "chunks: processed=2 updated=2") ||
		!strings.Contains(stdout.String(), "resources: processed=1 updated=1") {
		t.Fatalf("unexpected stdout:\n%s", stdout.String())
	}

	// Single-target resume with --after works; --after without --target and unknown --target fail before RPC.
	cases := []struct {
		name    string
		args    []string
		wantErr bool
	}{
		{name: "single target with cursor", args: []string{"admin", "reembed", "--target", "chunks", "--after", "doc/a#0"}},
		{name: "after without target fails", args: []string{"admin", "reembed", "--after", "doc/a#0"}, wantErr: true},
		{name: "unknown target fails", args: []string{"admin", "reembed", "--target", "invalid"}, wantErr: true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var out, errBuf bytes.Buffer
			err := cli.Run(tc.args, strings.NewReader(""), &out, &errBuf)
			if (err != nil) != tc.wantErr {
				t.Fatalf("cli.Run(%v) err = %v, wantErr=%v", tc.args, err, tc.wantErr)
			}
		})
	}
}
