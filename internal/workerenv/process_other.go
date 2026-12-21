//go:build !unix

package workerenv

import (
	"os/exec"
	"time"
)

// ConfigureAgentProcessGroup sets a shutdown wait delay for non-Unix child subprocesses.
func ConfigureAgentProcessGroup(cmd *exec.Cmd) {
	cmd.WaitDelay = 5 * time.Second
}
