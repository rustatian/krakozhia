//go:build !windows

package tutorialworker

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func writeHelperAgentScript(t *testing.T, env map[string]string) string {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}
	var b strings.Builder
	b.WriteString("#!/bin/sh\nset -eu\n")
	for k, v := range env {
		b.WriteString("export ")
		b.WriteString(k)
		b.WriteString("=")
		b.WriteString(shellQuoteSingle(v))
		b.WriteByte('\n')
	}
	b.WriteString("exec ")
	b.WriteString(shellQuoteSingle(exe))
	b.WriteString(" -test.run=^TestWorkerHelperProcess$ -- \"$@\"\n")

	p := filepath.Join(t.TempDir(), "fake-agent")
	if err := os.WriteFile(p, []byte(b.String()), 0o700); err != nil {
		t.Fatalf("write script: %v", err)
	}
	return p
}

func shellQuoteSingle(s string) string {
	return "'" + strings.ReplaceAll(s, "'", "'\"'\"'") + "'"
}
