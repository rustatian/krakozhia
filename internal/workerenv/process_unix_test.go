//go:build unix

package workerenv

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"testing"
	"time"
)

func TestConfigureAgentProcessGroup(t *testing.T) {
	t.Parallel()

	t.Run("nil_process_returns_err_process_done", func(t *testing.T) {
		t.Parallel()
		cmd := exec.CommandContext(t.Context(), "true")
		ConfigureAgentProcessGroup(cmd)
		if err := cmd.Cancel(); !errors.Is(err, os.ErrProcessDone) {
			t.Fatalf("Cancel() = %v, want os.ErrProcessDone", err)
		}
	})

	t.Run("exited_process_maps_esrch_to_err_process_done", func(t *testing.T) {
		t.Parallel()
		cmd := exec.CommandContext(t.Context(), "true")
		ConfigureAgentProcessGroup(cmd)
		if err := cmd.Start(); err != nil {
			t.Fatalf("Start: %v", err)
		}
		if err := cmd.Wait(); err != nil {
			t.Fatalf("Wait: %v", err)
		}
		if err := cmd.Cancel(); !errors.Is(err, os.ErrProcessDone) {
			t.Fatalf("Cancel() after exit = %v, want os.ErrProcessDone", err)
		}
	})

	t.Run("cancel_terminates_running_process_group", func(t *testing.T) {
		t.Parallel()
		ctx, cancel := context.WithTimeout(t.Context(), 150*time.Millisecond)
		defer cancel()
		cmd := exec.CommandContext(ctx, "sleep", "10")
		ConfigureAgentProcessGroup(cmd)
		if err := cmd.Run(); err == nil {
			t.Fatal("expected non-nil error from canceled sleep")
		}
	})
}
