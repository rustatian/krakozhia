//go:build windows

package tutorialworker

import (
	json "encoding/json/v2"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"testing"
)

// Compile a small native executable so multi-line prompts pass through CommandLineToArgvW without cmd.exe quoting issues.
const helperAgentShimSource = `package main

import (
	json "encoding/json/v2"
	"errors"
	"os"
	"os/exec"
	"time"
)

type shimConfig struct {
	Exe string            ` + "`json:\"exe\"`" + `
	Env map[string]string ` + "`json:\"env\"`" + `
}

func main() {
	self, err := os.Executable()
	if err != nil {
		os.Exit(11)
	}
	raw, err := os.ReadFile(self + ".env.json")
	if err != nil {
		os.Exit(12)
	}
	var cfg shimConfig
	if err := json.Unmarshal(raw, &cfg); err != nil {
		os.Exit(13)
	}
	// Handle sleep-only modes directly so terminating fake-agent.exe releases pipes and the working directory immediately.
	switch cfg.Env["KRK_HELPER_MODE"] {
	case "gen_sleep":
		time.Sleep(5 * time.Second)
		os.Exit(0)
	case "qa_wait_for_cancel":
		if marker := cfg.Env["KRK_HELPER_STARTED"]; marker != "" {
			_ = os.WriteFile(marker, []byte("started"), 0o600)
		}
		time.Sleep(10 * time.Second)
		os.Exit(0)
	}
	args := append([]string{"-test.run=^TestWorkerHelperProcess$", "--"}, os.Args[1:]...)
	cmd := exec.Command(cfg.Exe, args...)
	cmd.Env = os.Environ()
	for k, v := range cfg.Env {
		cmd.Env = append(cmd.Env, k+"="+v)
	}
	cmd.Stdin = os.Stdin
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err := cmd.Run(); err != nil {
		if exitErr, ok := errors.AsType[*exec.ExitError](err); ok {
			os.Exit(exitErr.ExitCode())
		}
		os.Exit(14)
	}
}
`

var buildHelperAgentShim = sync.OnceValues(func() ([]byte, error) {
	buildDir, err := os.MkdirTemp("", "krakozhia-helper-shim-*")
	if err != nil {
		return nil, err
	}
	defer func() { _ = os.RemoveAll(buildDir) }()

	if err := os.WriteFile(filepath.Join(buildDir, "go.mod"), []byte("module helper\n\ngo 1.27\n"), 0o600); err != nil {
		return nil, err
	}
	srcPath := filepath.Join(buildDir, "main.go")
	if err := os.WriteFile(srcPath, []byte(helperAgentShimSource), 0o600); err != nil {
		return nil, err
	}
	outPath := filepath.Join(buildDir, "fake-agent.exe")
	cmd := exec.Command("go", "build", "-o", outPath, srcPath)
	cmd.Dir = buildDir
	cmd.Env = append(os.Environ(), "CGO_ENABLED=0", "GOWORK=off", "GOFLAGS=")
	if out, err := cmd.CombinedOutput(); err != nil {
		return nil, fmt.Errorf("build helper agent shim: %w\n%s", err, out)
	}
	return os.ReadFile(outPath)
})

func writeHelperAgentScript(t *testing.T, env map[string]string) string {
	t.Helper()
	exe, err := os.Executable()
	if err != nil {
		t.Fatalf("os.Executable: %v", err)
	}
	shimBytes, err := buildHelperAgentShim()
	if err != nil {
		t.Fatalf("%v", err)
	}
	p := filepath.Join(t.TempDir(), "fake-agent.exe")
	if err := os.WriteFile(p, shimBytes, 0o700); err != nil {
		t.Fatalf("write helper executable: %v", err)
	}
	cfgBytes, err := json.Marshal(struct {
		Exe string            `json:"exe"`
		Env map[string]string `json:"env"`
	}{
		Exe: exe,
		Env: env,
	})
	if err != nil {
		t.Fatalf("marshal helper config: %v", err)
	}
	if err := os.WriteFile(p+".env.json", cfgBytes, 0o600); err != nil {
		t.Fatalf("write helper config: %v", err)
	}
	return p
}
