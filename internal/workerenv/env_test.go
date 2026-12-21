package workerenv

import (
	"os"
	"slices"
	"testing"
)

func TestFilterAllowlistAndOverrides(t *testing.T) {
	t.Parallel()

	sampleEnv := []string{
		"PATH=/usr/local/bin:/usr/bin",
		"HOME=/home/worker",
		"CODEX_HOME=/home/worker/.codex",
		"AGY_CLI_DISABLE_AUTO_UPDATE=true",
		"KRAKOZHIA_API_TOKEN=krk-tok",
		"KRAKOZHIA_GRPC_URL=grpc://krakozhia:9091",
		"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_worker",
		"KRAKOZHIA_WORKER_GITHUB_TOKENS=org=ghp_org",
		"KRAKOZHIA_GITHUB_TOKEN=ghp_srv",
		"KRAKOZHIA_GITHUB_TOKENS=org=ghp_srv_org",
		"KRAKOZHIA_DB_DSN=postgres://secret",
		"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-parent",
		"GITHUB_TOKEN=ghp_host",
		"GH_TOKEN=ghp_cli",
		"AWS_SECRET_ACCESS_KEY=aws-secret",
		"GOOGLE_APPLICATION_CREDENTIALS=/creds.json",
		"OPENAI_API_KEY=sk-openai",
		"ANTHROPIC_API_KEY=sk-ant",
		"GEMINI_API_KEY=AIza-secret",
		"SLACK_BOT_TOKEN=xoxb-secret",
		"TEMPORAL_ADDRESS=temporal:7233",
		"GOPATH=/go",
		"CARGO_HOME=/cargo",
		"http_proxy=http://old-proxy:8080",
	}

	cases := []struct {
		name     string
		opts     Options
		wantHas  []string
		wantLack []string
	}{
		{
			name: "review_worker_minimal_allowlist",
			opts: Options{
				Extra: []string{"HTTP_PROXY=http://new-proxy:8080"},
			},
			wantHas: []string{
				"PATH=/usr/local/bin:/usr/bin",
				"HOME=/home/worker",
				"CODEX_HOME=/home/worker/.codex",
				"AGY_CLI_DISABLE_AUTO_UPDATE=true",
				"KRAKOZHIA_API_TOKEN=krk-tok",
				"KRAKOZHIA_GRPC_URL=grpc://krakozhia:9091",
				"HTTP_PROXY=http://new-proxy:8080",
			},
			wantLack: []string{
				"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_worker",
				"KRAKOZHIA_WORKER_GITHUB_TOKENS=org=ghp_org",
				"KRAKOZHIA_GITHUB_TOKEN=ghp_srv",
				"KRAKOZHIA_GITHUB_TOKENS=org=ghp_srv_org",
				"KRAKOZHIA_DB_DSN=postgres://secret",
				"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-parent",
				"GITHUB_TOKEN=ghp_host",
				"GH_TOKEN=ghp_cli",
				"AWS_SECRET_ACCESS_KEY=aws-secret",
				"GOOGLE_APPLICATION_CREDENTIALS=/creds.json",
				"OPENAI_API_KEY=sk-openai",
				"ANTHROPIC_API_KEY=sk-ant",
				"GEMINI_API_KEY=AIza-secret",
				"SLACK_BOT_TOKEN=xoxb-secret",
				"TEMPORAL_ADDRESS=temporal:7233",
				"GOPATH=/go",
				"CARGO_HOME=/cargo",
				"http_proxy=http://old-proxy:8080",
			},
		},
		{
			name: "tutorial_worker_allows_build_toolchains_and_claim_token_override",
			opts: Options{
				AllowBuildToolchains: true,
				Extra:                []string{"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-active"},
			},
			wantHas: []string{
				"PATH=/usr/local/bin:/usr/bin",
				"GOPATH=/go",
				"CARGO_HOME=/cargo",
				"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-active",
			},
			wantLack: []string{
				"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-parent",
				"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_worker",
				"GITHUB_TOKEN=ghp_host",
				"AWS_SECRET_ACCESS_KEY=aws-secret",
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := Filter(sampleEnv, tc.opts)
			for _, w := range tc.wantHas {
				if !slices.Contains(got, w) {
					t.Errorf("Filter missing %q in %v", w, got)
				}
			}
			for _, bad := range tc.wantLack {
				if slices.Contains(got, bad) {
					t.Errorf("Filter leaked %q in %v", bad, got)
				}
			}
		})
	}
}

func TestFilterGitEnv(t *testing.T) {
	t.Parallel()

	sampleEnv := []string{
		"PATH=/usr/bin",
		"HOME=/home/worker",
		"KRAKOZHIA_API_TOKEN=krk-secret",
		"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_secret",
		"GIT_CONFIG_NOSYSTEM=0",
		"GIT_ASKPASS=/evil",
		"CODEX_HOME=/home/worker/.codex",
	}

	got := FilterGitEnv(sampleEnv, "GIT_ASKPASS=/safe/askpass.sh")
	wantHas := []string{
		"PATH=/usr/bin",
		"HOME=/home/worker",
		"GIT_TERMINAL_PROMPT=0",
		"GIT_CONFIG_NOSYSTEM=1",
		"GIT_CONFIG_GLOBAL=" + os.DevNull,
		"GIT_ASKPASS=/safe/askpass.sh",
	}
	wantLack := []string{
		"KRAKOZHIA_API_TOKEN=krk-secret",
		"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_secret",
		"GIT_CONFIG_NOSYSTEM=0",
		"GIT_ASKPASS=/evil",
		"CODEX_HOME=/home/worker/.codex",
	}
	for _, w := range wantHas {
		if !slices.Contains(got, w) {
			t.Errorf("FilterGitEnv missing %q in %v", w, got)
		}
	}
	for _, bad := range wantLack {
		if slices.Contains(got, bad) {
			t.Errorf("FilterGitEnv leaked %q in %v", bad, got)
		}
	}
}
