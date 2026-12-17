//go:build windows

package reviewworker

import (
	"os/exec"
	"time"
)

func configureAgentProcessGroup(cmd *exec.Cmd) {
	cmd.WaitDelay = 5 * time.Second
}
