//go:build unix

package reviewworker

import (
	"os/exec"
	"syscall"
	"time"
)

// configureAgentProcessGroup places the child agent in its own process group so context cancellation
// terminates any spawned subagents or child commands cleanly before SIGKILL fallback.
func configureAgentProcessGroup(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error {
		if cmd.Process == nil {
			return nil
		}
		return syscall.Kill(-cmd.Process.Pid, syscall.SIGTERM)
	}
	cmd.WaitDelay = 5 * time.Second
}
