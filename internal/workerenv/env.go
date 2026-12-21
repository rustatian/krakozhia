// Package workerenv filters environment variables passed to external agent and git subprocesses.
package workerenv

import (
	"os"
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
	"NO_PROXY":                    {},
	"KRAKOZHIA_CONFIG":            {},
	"KRAKOZHIA_GRPC_URL":          {},
	"KRAKOZHIA_URL":               {},
	"KRAKOZHIA_API_TOKEN":         {},
	"KRAKOZHIA_STATE_DIR":         {},
	"AGY_CLI_DISABLE_AUTO_UPDATE": {},
	"ANTIGRAVITY_HOME":            {},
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
	"DEVELOPER_DIR":   {},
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
	indexByUpperKey := make(map[string]int, len(extra)+16)

	appendEntry := func(entry string, force bool) {
		key, _, ok := strings.Cut(entry, "=")
		if !ok || key == "" {
			return
		}
		upper := strings.ToUpper(key)
		if !force && !allow(upper) {
			return
		}
		if idx, exists := indexByUpperKey[upper]; exists {
			out[idx] = entry
			return
		}
		indexByUpperKey[upper] = len(out)
		out = append(out, entry)
	}

	for _, entry := range environ {
		appendEntry(entry, false)
	}
	for _, entry := range extra {
		appendEntry(entry, true)
	}
	return out
}
