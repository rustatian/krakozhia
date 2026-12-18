package clibase

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/apiclient"
)

// Root command group identifiers shared across CLI subpackages.
const (
	GroupReading = "reading"
	GroupWriting = "writing"
	GroupReviews = "reviews"
	GroupOps     = "ops"
)

// SessionRetention is the maximum age for local recall and hook session state files.
const SessionRetention = 7 * 24 * time.Hour

// Env holds the I/O streams and optional server callback shared by all CLI commands.
type Env struct {
	Stdin   io.Reader
	Stdout  io.Writer
	Stderr  io.Writer
	ServeFn func() error
}

// NewClient constructs an authenticated gRPC API client from cfg.
func NewClient(cfg Config) (*apiclient.Client, error) {
	return apiclient.New(cfg.EffectiveGRPCURL(), cfg.Token, apiclient.WithBaseURL(cfg.URL))
}

// LoadClient loads CLI config and constructs an authenticated gRPC API client.
func (e *Env) LoadClient() (*apiclient.Client, Config, error) {
	cfg, err := LoadConfig()
	if err != nil {
		return nil, Config{}, err
	}
	client, err := NewClient(cfg)
	if err != nil {
		return nil, Config{}, err
	}
	return client, cfg, nil
}

// RunCommandGroup rejects unexpected subcommand tokens or prints command help when called bare.
func RunCommandGroup(cmd *cobra.Command, args []string) error {
	if len(args) > 0 {
		return fmt.Errorf("unknown command %q for %q", args[0], cmd.CommandPath())
	}
	return cmd.Help()
}

// NoArgsUsage returns a usage error if any positional argument is provided.
func NoArgsUsage(cmd *cobra.Command, args []string) error {
	if len(args) != 0 {
		return fmt.Errorf("usage: %s", cmd.UseLine())
	}
	return nil
}

// ExactArgsUsage requires exactly n non-empty positional arguments.
func ExactArgsUsage(n int) cobra.PositionalArgs {
	return func(cmd *cobra.Command, args []string) error {
		if len(args) != n {
			return fmt.Errorf("usage: %s", cmd.UseLine())
		}
		for _, a := range args {
			if strings.TrimSpace(a) == "" {
				return fmt.Errorf("usage: %s", cmd.UseLine())
			}
		}
		return nil
	}
}

// PruneOldSessions removes regular files in dir older than maxAge.
func PruneOldSessions(dir string, maxAge time.Duration) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return
	}
	cutoff := time.Now().Add(-maxAge)
	for _, ent := range entries {
		if ent.IsDir() {
			continue
		}
		info, err := ent.Info()
		if err != nil {
			continue
		}
		if info.ModTime().Before(cutoff) {
			_ = os.Remove(filepath.Join(dir, ent.Name()))
		}
	}
}
