package review

import (
	"testing"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
)

func TestReviewWorkerWorkflowFlag(t *testing.T) {
	t.Parallel()

	cmd := newReviewWorkerCmd(&clibase.Env{})
	flag := cmd.Flags().Lookup("workflow-worker")
	if flag == nil {
		t.Fatal("expected --workflow-worker flag to be registered")
	}
	if flag.DefValue != "true" {
		t.Fatalf("workflow-worker default = %q, want %q", flag.DefValue, "true")
	}
	if err := cmd.Flags().Parse([]string{"--workflow-worker=false"}); err != nil {
		t.Fatalf("parse --workflow-worker=false: %v", err)
	}
	if flag.Value.String() != "false" {
		t.Fatalf("workflow-worker value after parse = %q, want %q", flag.Value.String(), "false")
	}
}
