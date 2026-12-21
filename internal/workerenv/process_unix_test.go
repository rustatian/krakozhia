//go:build unix

package workerenv

import (
	"bufio"
	"context"
	"errors"
	"os"
	"os/exec"
	"strconv"
	"strings"
	"syscall"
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
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		cmd := exec.CommandContext(ctx, "sh", "-c", "sleep 30 &\necho $!\nwait\n")
		ConfigureAgentProcessGroup(cmd)
		stdout, err := cmd.StdoutPipe()
		if err != nil {
			t.Fatalf("StdoutPipe: %v", err)
		}
		if err := cmd.Start(); err != nil {
			t.Fatalf("Start: %v", err)
		}
		line, err := bufio.NewReader(stdout).ReadString('\n')
		if err != nil {
			t.Fatalf("read child PID: %v", err)
		}
		childPID, err := strconv.Atoi(strings.TrimSpace(line))
		if err != nil || childPID <= 0 {
			t.Fatalf("invalid child PID %q: %v", line, err)
		}

		waitStart := time.Now()
		cancel()
		waitErr := cmd.Wait()
		elapsed := time.Since(waitStart)
		if waitErr == nil {
			t.Fatal("expected non-nil error from canceled process group")
		}
		if errors.Is(waitErr, exec.ErrWaitDelay) {
			t.Fatalf("cmd.Wait() returned exec.ErrWaitDelay (%v); process group was not terminated cleanly", waitErr)
		}
		if elapsed > 2*time.Second {
			t.Fatalf("cmd.Wait() took %v, want <= 2s", elapsed)
		}
		deadline := time.Now().Add(2 * time.Second)
		for {
			killErr := syscall.Kill(childPID, 0)
			if errors.Is(killErr, syscall.ESRCH) {
				break
			}
			if time.Now().After(deadline) {
				t.Fatalf("child PID %d still alive after cancel: kill(0) = %v", childPID, killErr)
			}
			time.Sleep(10 * time.Millisecond)
		}
	})
}
