package workerenv

import (
	"os"
	"runtime"
	"slices"
	"testing"
)

func TestFilterAllowlistAndOverrides(t *testing.T) {
	t.Parallel()

	sampleEnv := []string{
		"PATH=/usr/local/bin:/usr/bin",
		"HOME=/home/worker",
		"CODEX_HOME=/home/worker/.codex",
		"CLAUDE_CONFIG_DIR=/home/worker/.claude",
		"AGY_CLI_DISABLE_AUTO_UPDATE=true",
		"AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX=true",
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
		"GIT_AUTHOR_NAME=Tutorial Worker",
		"GIT_AUTHOR_EMAIL=tutorial-worker@krakozhia.local",
		"GIT_COMMITTER_NAME=Tutorial Worker",
		"GIT_COMMITTER_EMAIL=tutorial-worker@krakozhia.local",
		"ALL_PROXY=socks5://proxy:1080",
		"all_proxy=socks5://proxy-lower:1080",
		"http_proxy=http://old-proxy:8080",
		"HTTP_PROXY=http://old-upper-proxy:8080",
	}

	reviewWantHas := []string{
		"PATH=/usr/local/bin:/usr/bin",
		"HOME=/isolated/agy",
		"XDG_CONFIG_HOME=/isolated/agy/.config",
		"all_proxy=socks5://proxy-lower:1080",
		"HTTP_PROXY=http://new-proxy:8080",
	}
	reviewWantLack := []string{
		"HOME=/home/worker",
		"KRAKOZHIA_API_TOKEN=krk-tok",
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
		"GIT_AUTHOR_NAME=Tutorial Worker",
		"GIT_AUTHOR_EMAIL=tutorial-worker@krakozhia.local",
		"GIT_COMMITTER_NAME=Tutorial Worker",
		"GIT_COMMITTER_EMAIL=tutorial-worker@krakozhia.local",
		"http_proxy=http://old-proxy:8080",
		"HTTP_PROXY=http://old-upper-proxy:8080",
	}
	if runtime.GOOS != "windows" {
		reviewWantHas = append(reviewWantHas, "ALL_PROXY=socks5://proxy:1080")
	} else {
		reviewWantLack = append(reviewWantLack, "ALL_PROXY=socks5://proxy:1080")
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
				Extra: []string{
					"HOME=/isolated/agy",
					"XDG_CONFIG_HOME=/isolated/agy/.config",
					"HTTP_PROXY=http://new-proxy:8080",
				},
			},
			wantHas: append([]string{
				"CODEX_HOME=/home/worker/.codex",
				"CLAUDE_CONFIG_DIR=/home/worker/.claude",
				"AGY_CLI_DISABLE_AUTO_UPDATE=true",
				"AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX=true",
				"KRAKOZHIA_GRPC_URL=grpc://krakozhia:9091",
			}, reviewWantHas...),
			wantLack: reviewWantLack,
		},
		{
			name: "tutorial_worker_allows_build_toolchains_and_claim_token_override",
			opts: Options{
				AllowBuildToolchains: true,
				Extra:                []string{"KRAKOZHIA_TUTORIAL_CLAIM_TOKEN=claim-active"},
			},
			wantHas: []string{
				"PATH=/usr/local/bin:/usr/bin",
				"AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX=true",
				"GOPATH=/go",
				"CARGO_HOME=/cargo",
				"GIT_AUTHOR_NAME=Tutorial Worker",
				"GIT_AUTHOR_EMAIL=tutorial-worker@krakozhia.local",
				"GIT_COMMITTER_NAME=Tutorial Worker",
				"GIT_COMMITTER_EMAIL=tutorial-worker@krakozhia.local",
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
		"CLAUDE_CONFIG_DIR=/home/worker/.claude",
		"http_proxy=http://proxy-lower:8080",
		"HTTP_PROXY=http://proxy-upper:8080",
		"ALL_PROXY=socks5://proxy:1080",
	}

	got := FilterGitEnv(sampleEnv, "GIT_ASKPASS=/safe/askpass.sh")
	wantHas := []string{
		"PATH=/usr/bin",
		"HOME=/home/worker",
		"GIT_TERMINAL_PROMPT=0",
		"GIT_CONFIG_NOSYSTEM=1",
		"GIT_CONFIG_GLOBAL=" + os.DevNull,
		"GIT_ASKPASS=/safe/askpass.sh",
		"HTTP_PROXY=http://proxy-upper:8080",
		"ALL_PROXY=socks5://proxy:1080",
	}
	if runtime.GOOS != "windows" {
		wantHas = append(wantHas, "http_proxy=http://proxy-lower:8080")
	}
	wantLack := []string{
		"KRAKOZHIA_API_TOKEN=krk-secret",
		"KRAKOZHIA_WORKER_GITHUB_TOKEN=ghp_secret",
		"GIT_CONFIG_NOSYSTEM=0",
		"GIT_ASKPASS=/evil",
		"CODEX_HOME=/home/worker/.codex",
		"CLAUDE_CONFIG_DIR=/home/worker/.claude",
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
