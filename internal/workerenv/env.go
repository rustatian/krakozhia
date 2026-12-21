// Package workerenv filters environment variables passed to external agent and git subprocesses.
package workerenv

import (
	"os"
	"runtime"
	"slices"
	"strings"
)

// Options configures allowlist filtering for external agent CLI subprocesses.
type Options struct {
	AllowBuildToolchains bool
	Extra                []string
}

var baseAllowedEnvKeys = map[string]struct{}{
	"PATH":                        {},
	"HOME":                        {},
	"USER":                        {},
	"LOGNAME":                     {},
	"SHELL":                       {},
	"TERM":                        {},
	"COLORTERM":                   {},
	"TMPDIR":                      {},
	"TMP":                         {},
	"TEMP":                        {},
	"LANG":                        {},
	"LC_ALL":                      {},
	"LC_CTYPE":                    {},
	"LC_COLLATE":                  {},
	"LC_MESSAGES":                 {},
	"TZ":                          {},
	"NO_COLOR":                    {},
	"CI":                          {},
	"SYSTEMROOT":                  {},
	"WINDIR":                      {},
	"COMSPEC":                     {},
	"PATHEXT":                     {},
	"USERPROFILE":                 {},
	"HOMEDRIVE":                   {},
	"HOMEPATH":                    {},
	"APPDATA":                     {},
	"LOCALAPPDATA":                {},
	"PROGRAMDATA":                 {},
	"PROGRAMFILES":                {},
	"PROGRAMFILES(X86)":           {},
	"COMMONPROGRAMFILES":          {},
	"NUMBER_OF_PROCESSORS":        {},
	"PROCESSOR_ARCHITECTURE":      {},
	"OS":                          {},
	"COMPUTERNAME":                {},
	"XDG_CONFIG_HOME":             {},
	"XDG_CACHE_HOME":              {},
	"XDG_DATA_HOME":               {},
	"XDG_STATE_HOME":              {},
	"XDG_RUNTIME_DIR":             {},
	"SSL_CERT_FILE":               {},
	"SSL_CERT_DIR":                {},
	"CURL_CA_BUNDLE":              {},
	"NODE_EXTRA_CA_CERTS":         {},
	"HTTP_PROXY":                  {},
	"HTTPS_PROXY":                 {},
	"ALL_PROXY":                   {},
	"NO_PROXY":                    {},
	"KRAKOZHIA_CONFIG":            {},
	"KRAKOZHIA_GRPC_URL":          {},
	"KRAKOZHIA_URL":               {},
	"KRAKOZHIA_API_TOKEN":         {},
	"KRAKOZHIA_STATE_DIR":         {},
	"AGY_CLI_DISABLE_AUTO_UPDATE":                 {},
	"AGY_CLI_ALLOW_AUTO_AGENT_MODE_WITHOUT_SANDBOX": {},
	"ANTIGRAVITY_HOME":                            {},
	"CLAUDE_CONFIG_DIR":           {},
	"CODEX_HOME":                  {},
}

var buildToolchainAllowedEnvKeys = map[string]struct{}{
	"GOPATH":          {},
	"GOMODCACHE":      {},
	"GOCACHE":         {},
	"GOROOT":          {},
	"GOTOOLCHAIN":     {},
	"CARGO_HOME":      {},
	"RUSTUP_HOME":     {},
	"RUSTC":           {},
	"CC":              {},
	"CXX":             {},
	"PKG_CONFIG_PATH": {},
	"SDKROOT":         {},
	"DEVELOPER_DIR":       {},
	"GIT_AUTHOR_NAME":     {},
	"GIT_AUTHOR_EMAIL":    {},
	"GIT_COMMITTER_NAME":  {},
	"GIT_COMMITTER_EMAIL": {},
}

var gitAllowedEnvKeys = map[string]struct{}{
	"PATH":           {},
	"HOME":           {},
	"TMPDIR":         {},
	"TMP":            {},
	"TEMP":           {},
	"USERPROFILE":    {},
	"SYSTEMROOT":     {},
	"WINDIR":         {},
	"COMSPEC":        {},
	"SSL_CERT_FILE":  {},
	"SSL_CERT_DIR":   {},
	"CURL_CA_BUNDLE": {},
	"HTTP_PROXY":     {},
	"HTTPS_PROXY":    {},
	"ALL_PROXY":      {},
	"NO_PROXY":       {},
}

// Filter returns a deduplicated environment slice containing only allowlisted agent variables plus opts.Extra.
func Filter(environ []string, opts Options) []string {
	allow := func(upperKey string) bool {
		if _, ok := baseAllowedEnvKeys[upperKey]; ok {
			return true
		}
		if opts.AllowBuildToolchains {
			_, ok := buildToolchainAllowedEnvKeys[upperKey]
			return ok
		}
		return false
	}
	return filterEntries(environ, allow, opts.Extra)
}

// FilterGitEnv returns a minimal environment slice for read-only git subprocesses with prompts and global configs disabled.
func FilterGitEnv(environ []string, extra ...string) []string {
	allow := func(upperKey string) bool {
		_, ok := gitAllowedEnvKeys[upperKey]
		return ok
	}
	overrides := make([]string, 0, len(extra)+3)
	overrides = append(overrides,
		"GIT_TERMINAL_PROMPT=0",
		"GIT_CONFIG_NOSYSTEM=1",
		"GIT_CONFIG_GLOBAL="+os.DevNull,
	)
	overrides = append(overrides, extra...)
	return filterEntries(environ, allow, overrides)
}

func filterEntries(environ []string, allow func(upperKey string) bool, extra []string) []string {
	out := make([]string, 0, len(extra)+16)
	indexByKey := make(map[string]int, len(extra)+16)
	caseInsensitive := runtime.GOOS == "windows"

	for _, entry := range environ {
		key, _, ok := strings.Cut(entry, "=")
		if !ok || key == "" {
			continue
		}
		upper := strings.ToUpper(key)
		if !allow(upper) {
			continue
		}
		dedupKey := key
		if caseInsensitive {
			dedupKey = upper
		}
		if idx, exists := indexByKey[dedupKey]; exists {
			out[idx] = entry
			continue
		}
		indexByKey[dedupKey] = len(out)
		out = append(out, entry)
	}

	for _, entry := range extra {
		key, _, ok := strings.Cut(entry, "=")
		if !ok || key == "" {
			continue
		}
		out = slices.DeleteFunc(out, func(existing string) bool {
			k, _, _ := strings.Cut(existing, "=")
			return strings.EqualFold(k, key)
		})
		out = append(out, entry)
	}
	return out
}
