// Package clibase provides shared configuration, environment, formatting, and Cobra helpers for CLI subpackages.
package clibase

import (
	"cmp"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/rustatian/krakozhia/internal/apiclient"
)

// DefaultURL is the default server URL when omitted from client config.
const DefaultURL = "https://kb.lab.rustatian.me"

// Config configures the krakozhia CLI gRPC client.
type Config struct {
	URL         string `json:"url"`
	GRPCURL     string `json:"grpc_url"`
	Token       string `json:"token"`
	SourceAgent string `json:"source_agent"`
}

// EffectiveGRPCURL returns the configured gRPC target URL, falling back to URL.
func (c Config) EffectiveGRPCURL() string {
	return cmp.Or(strings.TrimSpace(c.GRPCURL), strings.TrimSpace(c.URL))
}

func configPath() (string, error) {
	if p := os.Getenv("KRAKOZHIA_CONFIG"); p != "" {
		return p, nil
	}
	dir, err := os.UserConfigDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(dir, "krakozhia", "config.json"), nil
}

// LoadConfig reads ~/.config/krakozhia/config.json, ignores legacy unknown keys, applies defaults, and validates fields.
func LoadConfig() (Config, error) {
	cfg := Config{URL: DefaultURL}
	path, err := configPath()
	if err != nil {
		return Config{}, err
	}

	raw, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) && strings.TrimSpace(os.Getenv("KRAKOZHIA_API_TOKEN")) != "" {
			cfg.URL = strings.TrimSpace(cfg.URL)
			cfg.GRPCURL = strings.TrimSpace(os.Getenv("KRAKOZHIA_GRPC_URL"))
			cfg.Token = strings.TrimSpace(os.Getenv("KRAKOZHIA_API_TOKEN"))
			return cfg, validateConfig(cfg)
		}
		return Config{}, fmt.Errorf("read config %s: %w", path, err)
	}

	if err := json.Unmarshal(raw, &cfg); err != nil {
		return Config{}, fmt.Errorf("decode config %s: %w", path, err)
	}
	cfg.URL = strings.TrimSpace(cfg.URL)
	cfg.GRPCURL = cmp.Or(strings.TrimSpace(os.Getenv("KRAKOZHIA_GRPC_URL")), strings.TrimSpace(cfg.GRPCURL))
	cfg.Token = cmp.Or(strings.TrimSpace(cfg.Token), strings.TrimSpace(os.Getenv("KRAKOZHIA_API_TOKEN")))
	if err := validateConfig(cfg); err != nil {
		return Config{}, err
	}
	return cfg, nil
}

func validateConfig(cfg Config) error {
	if cfg.GRPCURL == "" {
		if cfg.URL == "" {
			return errors.New("config url or grpc_url is required")
		}
		if err := apiclient.ValidateGRPCURL(cfg.URL); err != nil {
			return fmt.Errorf("config url: %w", err)
		}
	} else {
		if err := apiclient.ValidateGRPCURL(cfg.GRPCURL); err != nil {
			return fmt.Errorf("config grpc_url: %w", err)
		}
		if cfg.URL != "" {
			if err := apiclient.ValidateBaseURL(cfg.URL); err != nil {
				return fmt.Errorf("config url: %w", err)
			}
		}
	}
	if cfg.Token == "" {
		return errors.New("config token or KRAKOZHIA_API_TOKEN is required")
	}
	return nil
}

// StateDir returns the local CLI state directory (~/.local/state/krakozhia).
func StateDir() (string, error) {
	if p := os.Getenv("KRAKOZHIA_STATE_DIR"); p != "" {
		return p, nil
	}
	if p := os.Getenv("XDG_STATE_HOME"); p != "" {
		return filepath.Join(p, "krakozhia"), nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".local", "state", "krakozhia"), nil
}
