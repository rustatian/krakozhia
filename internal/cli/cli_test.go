package cli_test

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
)

func setTestHomeDir(t *testing.T, dir string) {
	t.Helper()
	t.Setenv("HOME", dir)
	t.Setenv("USERPROFILE", dir)
}

func setupTestEnv(t *testing.T, serverTarget string) (cfgPath, stateDir, projectsDir string) {
	t.Helper()
	tmp := t.TempDir()
	cfgPath = filepath.Join(tmp, "config.json")
	stateDir = filepath.Join(tmp, "state")
	projectsDir = filepath.Join(tmp, "projects")
	if err := os.MkdirAll(stateDir, 0o755); err != nil {
		t.Fatalf("mkdir state: %v", err)
	}
	if err := os.MkdirAll(projectsDir, 0o755); err != nil {
		t.Fatalf("mkdir projects: %v", err)
	}
	raw, _ := json.Marshal(clibase.Config{
		URL:         "https://kb.test",
		GRPCURL:     serverTarget,
		SourceAgent: "claude",
	})
	if err := os.WriteFile(cfgPath, raw, 0o600); err != nil {
		t.Fatalf("write config: %v", err)
	}
	t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
	t.Setenv("KRAKOZHIA_GRPC_URL", "")
	t.Setenv("KRAKOZHIA_STATE_DIR", stateDir)
	return cfgPath, stateDir, projectsDir
}

func TestConfigValidation(t *testing.T) {
	if clibase.DefaultURL != "http://127.0.0.1:8080" || clibase.DefaultGRPCURL != "grpc://127.0.0.1:9090" {
		t.Fatalf("defaults = (%q, %q), want (http://127.0.0.1:8080, grpc://127.0.0.1:9090)", clibase.DefaultURL, clibase.DefaultGRPCURL)
	}

	cases := []struct {
		name                 string
		json                 string
		missingFile          bool
		envGRPCURL           string
		wantErr              bool
		wantErrSubstr        string
		wantSourceAgent      string
		wantURL              string
		wantEmptyURL         bool
		wantGRPCURL          string
		wantEffectiveGRPCURL string
	}{
		{
			name:                 "missing config file and empty env use localhost defaults",
			missingFile:          true,
			wantURL:              "http://127.0.0.1:8080",
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:                 "legacy token key is ignored and defaults apply",
			json:                 `{"token":"old"}`,
			wantURL:              "http://127.0.0.1:8080",
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:                 "empty object applies localhost defaults without assuming source agent",
			json:                 `{}`,
			wantSourceAgent:      "",
			wantGRPCURL:          clibase.DefaultGRPCURL,
			wantEffectiveGRPCURL: clibase.DefaultGRPCURL,
		},
		{
			name:                 "explicit source agent is preserved",
			json:                 `{"source_agent":"antigravity"}`,
			wantSourceAgent:      "antigravity",
			wantGRPCURL:          clibase.DefaultGRPCURL,
			wantEffectiveGRPCURL: clibase.DefaultGRPCURL,
		},
		{
			name:                 "ignores unknown legacy field",
			json:                 `{"token":"old","region":"eu-central-1"}`,
			wantGRPCURL:          clibase.DefaultGRPCURL,
			wantEffectiveGRPCURL: clibase.DefaultGRPCURL,
		},
		{
			name:                 "trims whitespace around url",
			json:                 `{"url":"  https://kb.lab.rustatian.me  "}`,
			wantURL:              "https://kb.lab.rustatian.me",
			wantEffectiveGRPCURL: "https://kb.lab.rustatian.me",
		},
		{
			name:                 "default http url without grpc_url defaults grpc target to localhost 9090",
			json:                 `{"url":"http://127.0.0.1:8080/"}`,
			wantURL:              "http://127.0.0.1:8080/",
			wantGRPCURL:          clibase.DefaultGRPCURL,
			wantEffectiveGRPCURL: clibase.DefaultGRPCURL,
		},
		{
			name:                 "trims whitespace around grpc_url with grpc scheme",
			json:                 `{"grpc_url":"  grpc://127.0.0.1:9090  "}`,
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:                 "accepts grpcs url",
			json:                 `{"grpc_url":"grpcs://kb.lab.rustatian.me"}`,
			wantGRPCURL:          "grpcs://kb.lab.rustatian.me",
			wantEffectiveGRPCURL: "grpcs://kb.lab.rustatian.me",
		},
		{
			name:                 "accepts host port grpc target",
			json:                 `{"grpc_url":"127.0.0.1:9090"}`,
			wantGRPCURL:          "127.0.0.1:9090",
			wantEffectiveGRPCURL: "127.0.0.1:9090",
		},
		{
			name:    "rejects unsupported grpc_url scheme",
			json:    `{"grpc_url":"ftp://kb.lab.rustatian.me"}`,
			wantErr: true,
		},
		{
			name:    "rejects grpc_url with path",
			json:    `{"grpc_url":"grpc://kb.lab.rustatian.me/api"}`,
			wantErr: true,
		},
		{
			name:    "rejects grpc_url without port",
			json:    `{"grpc_url":"localhost"}`,
			wantErr: true,
		},
		{
			name:                 "allows empty url when grpc_url is set",
			json:                 `{"url":"","grpc_url":"grpc://127.0.0.1:9090"}`,
			wantEmptyURL:         true,
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:    "rejects empty url when grpc_url is unset",
			json:    `{"url":""}`,
			wantErr: true,
		},
		{
			name:          "rejects malformed url when grpc_url is set",
			json:          `{"url":"https://","grpc_url":"grpc://127.0.0.1:9090"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects userinfo in url when grpc_url is set",
			json:          `{"url":"https://user:secret@kb.example","grpc_url":"grpc://127.0.0.1:9090"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects typoed scheme in url when grpc_url is set",
			json:          `{"url":"htps://kb.example","grpc_url":"grpc://127.0.0.1:9090"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects invalid port in url when grpc_url is set",
			json:          `{"url":"http://127.0.0.1:99999","grpc_url":"grpc://127.0.0.1:9090"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "labels url-only validation errors under config url",
			json:          `{"url":"bad-url"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "labels grpc_url validation errors under config grpc_url",
			json:          `{"grpc_url":"bad-url"}`,
			wantErr:       true,
			wantErrSubstr: "config grpc_url:",
		},
		{
			name:                 "accepts grpc url in legacy url field when grpc_url is unset",
			json:                 `{"url":"grpc://127.0.0.1:9999"}`,
			wantURL:              "grpc://127.0.0.1:9999",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9999",
		},
		{
			name:                 "env KRAKOZHIA_GRPC_URL overrides file grpc_url",
			json:                 `{"grpc_url":"grpc://127.0.0.1:9090"}`,
			envGRPCURL:           "grpcs://override.example.com:9443",
			wantGRPCURL:          "grpcs://override.example.com:9443",
			wantEffectiveGRPCURL: "grpcs://override.example.com:9443",
		},
		{
			name:                 "KRAKOZHIA_GRPC_URL works without config file",
			missingFile:          true,
			envGRPCURL:           "grpc://127.0.0.1:9091",
			wantGRPCURL:          "grpc://127.0.0.1:9091",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9091",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			tmp := t.TempDir()
			cfgPath := filepath.Join(tmp, "config.json")
			if !tc.missingFile {
				if err := os.WriteFile(cfgPath, []byte(tc.json), 0o600); err != nil {
					t.Fatalf("write config: %v", err)
				}
			}
			t.Setenv("KRAKOZHIA_CONFIG", cfgPath)
			t.Setenv("KRAKOZHIA_GRPC_URL", tc.envGRPCURL)

			cfg, err := clibase.LoadConfig()
			if (err != nil) != tc.wantErr {
				t.Fatalf("LoadConfig error = %v, wantErr %v", err, tc.wantErr)
			}
			if tc.wantErrSubstr != "" && (err == nil || !strings.Contains(err.Error(), tc.wantErrSubstr)) {
				t.Fatalf("LoadConfig error = %v, want substring %q", err, tc.wantErrSubstr)
			}
			if tc.wantErr {
				return
			}
			wantURL := tc.wantURL
			if !tc.wantEmptyURL && wantURL == "" {
				wantURL = clibase.DefaultURL
			}
			wantEffective := tc.wantEffectiveGRPCURL
			if wantEffective == "" {
				wantEffective = wantURL
			}
			if cfg.URL != wantURL || cfg.GRPCURL != tc.wantGRPCURL || cfg.EffectiveGRPCURL() != wantEffective ||
				cfg.SourceAgent != tc.wantSourceAgent {
				t.Fatalf("defaults or trimming mismatch: %+v (want source_agent=%q url=%q grpc_url=%q effective=%q)", cfg, tc.wantSourceAgent, wantURL, tc.wantGRPCURL, wantEffective)
			}
		})
	}
}
