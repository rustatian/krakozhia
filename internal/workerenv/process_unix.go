//go:build unix

package workerenv

import (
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
			return nil
		}
		return syscall.Kill(-cmd.Process.Pid, syscall.SIGTERM)
	}
	cmd.WaitDelay = 5 * time.Second
}
