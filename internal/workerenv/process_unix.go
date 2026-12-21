//go:build unix

package workerenv

import (
	"errors"
	"os"
	"os/exec"
	"syscall"
	"time"
)

// ConfigureAgentProcessGroup places the child process in its own process group so context cancellation
// terminates any spawned subagents or child commands cleanly before SIGKILL fallback.
func ConfigureAgentProcessGroup(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error {
		if cmd.Process == nil {
			return os.ErrProcessDone
		}
		err := syscall.Kill(-cmd.Process.Pid, syscall.SIGTERM)
		if errors.Is(err, syscall.ESRCH) {
			return os.ErrProcessDone
		}
		return err
	}
	cmd.WaitDelay = 5 * time.Second
}
