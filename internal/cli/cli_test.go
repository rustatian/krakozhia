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

func setupTestEnv(t *testing.T, serverTarget, token string) (cfgPath, stateDir, projectsDir string) {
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
		Token:       token,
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
	cases := []struct {
		name                 string
		json                 string
		missingFile          bool
		envTok               string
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
			name:            "valid config applies defaults without assuming claude source agent",
			json:            `{"token":"tok-123"}`,
			wantErr:         false,
			wantSourceAgent: "",
		},
		{
			name:            "explicit source agent is preserved",
			json:            `{"token":"tok-123","source_agent":"antigravity"}`,
			wantErr:         false,
			wantSourceAgent: "antigravity",
		},
		{
			name:    "ignores unknown legacy field",
			json:    `{"token":"tok-123","region":"eu-central-1"}`,
			wantErr: false,
		},
		{
			name:    "requires token when env empty",
			json:    `{"url":"https://kb.lab.rustatian.me"}`,
			wantErr: true,
		},
		{
			name:    "accepts token from env",
			json:    `{"url":"https://kb.lab.rustatian.me"}`,
			envTok:  "env-tok",
			wantErr: false,
		},
		{
			name:    "trims whitespace around url and token",
			json:    `{"url":"  https://kb.lab.rustatian.me  ","token":"  tok-123  "}`,
			wantErr: false,
		},
		{
			name:                 "trims whitespace around grpc_url with grpc scheme",
			json:                 `{"grpc_url":"  grpc://127.0.0.1:9090  ","token":"tok-123"}`,
			wantErr:              false,
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:                 "accepts grpcs url",
			json:                 `{"grpc_url":"grpcs://kb.lab.rustatian.me","token":"tok-123"}`,
			wantErr:              false,
			wantGRPCURL:          "grpcs://kb.lab.rustatian.me",
			wantEffectiveGRPCURL: "grpcs://kb.lab.rustatian.me",
		},
		{
			name:                 "accepts host port grpc target",
			json:                 `{"grpc_url":"127.0.0.1:9090","token":"tok-123"}`,
			wantErr:              false,
			wantGRPCURL:          "127.0.0.1:9090",
			wantEffectiveGRPCURL: "127.0.0.1:9090",
		},
		{
			name:    "rejects unsupported grpc_url scheme",
			json:    `{"grpc_url":"ftp://kb.lab.rustatian.me","token":"tok-123"}`,
			wantErr: true,
		},
		{
			name:    "rejects grpc_url with path",
			json:    `{"grpc_url":"grpc://kb.lab.rustatian.me/api","token":"tok-123"}`,
			wantErr: true,
		},
		{
			name:    "rejects grpc_url without port",
			json:    `{"grpc_url":"localhost","token":"tok-123"}`,
			wantErr: true,
		},
		{
			name:                 "allows empty url when grpc_url is set",
			json:                 `{"url":"","grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:              false,
			wantEmptyURL:         true,
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:    "rejects empty url when grpc_url is unset",
			json:    `{"url":"","token":"tok-123"}`,
			wantErr: true,
		},
		{
			name:          "rejects malformed url when grpc_url is set",
			json:          `{"url":"https://","grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects userinfo in url when grpc_url is set",
			json:          `{"url":"https://user:secret@kb.example","grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects typoed scheme in url when grpc_url is set",
			json:          `{"url":"htps://kb.example","grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "rejects invalid port in url when grpc_url is set",
			json:          `{"url":"http://127.0.0.1:99999","grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "labels url-only validation errors under config url",
			json:          `{"url":"bad-url","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config url:",
		},
		{
			name:          "labels grpc_url validation errors under config grpc_url",
			json:          `{"grpc_url":"bad-url","token":"tok-123"}`,
			wantErr:       true,
			wantErrSubstr: "config grpc_url:",
		},
		{
			name:                 "accepts grpc url in legacy url field when grpc_url is unset",
			json:                 `{"url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			wantErr:              false,
			wantURL:              "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
		},
		{
			name:                 "env KRAKOZHIA_GRPC_URL overrides file grpc_url",
			json:                 `{"grpc_url":"grpc://127.0.0.1:9090","token":"tok-123"}`,
			envGRPCURL:           "grpcs://override.example.com:9443",
			wantErr:              false,
			wantGRPCURL:          "grpcs://override.example.com:9443",
			wantEffectiveGRPCURL: "grpcs://override.example.com:9443",
		},
		{
			name:                 "env token and KRAKOZHIA_GRPC_URL work without config file",
			missingFile:          true,
			envTok:               "env-tok",
			envGRPCURL:           "grpc://127.0.0.1:9090",
			wantErr:              false,
			wantGRPCURL:          "grpc://127.0.0.1:9090",
			wantEffectiveGRPCURL: "grpc://127.0.0.1:9090",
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
			t.Setenv("KRAKOZHIA_API_TOKEN", tc.envTok)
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
				cfg.SourceAgent != tc.wantSourceAgent || strings.TrimSpace(cfg.Token) != cfg.Token {
				t.Fatalf("defaults or trimming mismatch: %+v (want source_agent=%q url=%q grpc_url=%q effective=%q)", cfg, tc.wantSourceAgent, wantURL, tc.wantGRPCURL, wantEffective)
			}
		})
	}
}
