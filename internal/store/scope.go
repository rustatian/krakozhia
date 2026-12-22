package store

import (
	"fmt"
	"iter"
	"maps"
	"slices"
	"strings"
)

const maxLanguageLen = 32

var languageAliases = map[string]string{
	"golang":     "go",
	"rs":         "rust",
	"c++":        "cpp",
	"cxx":        "cpp",
	"cc":         "cpp",
	"c#":         "csharp",
	"cs":         "csharp",
	"ts":         "typescript",
	"tsx":        "typescript",
	"js":         "javascript",
	"jsx":        "javascript",
	"mjs":        "javascript",
	"cjs":        "javascript",
	"py":         "python",
	"tf":         "terraform",
	"hcl":        "terraform",
	"sh":         "shell",
	"bash":       "shell",
	"zsh":        "shell",
	"fish":       "shell",
	"dockerfile": "docker",
	"k8s":        "kubernetes",
	"yml":        "yaml",
	"rb":         "ruby",
	"kt":         "kotlin",
	"md":         "markdown",
}

// ValidateProjectName trims and validates a project name.
func ValidateProjectName(name string) (string, error) {
	p := strings.TrimSpace(name)
	if p == "" {
		return "", fmt.Errorf("%w: project name is required", ErrInvalidInput)
	}
	if strings.ContainsAny(p, "/# \t\r\n") {
		return "", fmt.Errorf("%w: project name %q cannot contain '/', '#', or whitespace", ErrInvalidInput, p)
	}
	return p, nil
}

// NormalizeLanguage validates and canonicalizes a single language token.
func NormalizeLanguage(raw string) (string, error) {
	lang := strings.ToLower(strings.TrimSpace(raw))
	if lang == "" {
		return "", fmt.Errorf("%w: language cannot be empty", ErrInvalidInput)
	}
	if canonical, ok := languageAliases[lang]; ok {
		lang = canonical
	}
	if lang == "none" || lang == "all" {
		return "", fmt.Errorf("%w: reserved language keyword %q", ErrInvalidInput, raw)
	}
	if len(lang) > maxLanguageLen {
		return "", fmt.Errorf("%w: language %q exceeds %d characters", ErrInvalidInput, raw, maxLanguageLen)
	}
	for i, r := range lang {
		isAlnum := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9')
		if i == 0 && !isAlnum {
			return "", fmt.Errorf("%w: invalid language %q", ErrInvalidInput, raw)
		}
		if !isAlnum && r != '-' && r != '_' {
			return "", fmt.Errorf("%w: invalid language %q", ErrInvalidInput, raw)
		}
	}
	return lang, nil
}

// NormalizeLanguages validates, canonicalizes, deduplicates, and sorts a list of language tokens.
// Blank entries are ignored. It always returns a non-nil slice.
func NormalizeLanguages(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	return normalizeLanguageSeq(slices.Values(raw))
}

func normalizeLanguageSeq(seq iter.Seq[string]) ([]string, error) {
	seen := make(map[string]struct{})
	for item := range seq {
		if strings.TrimSpace(item) == "" {
			continue
		}
		lang, err := NormalizeLanguage(item)
		if err != nil {
			return nil, err
		}
		seen[lang] = struct{}{}
	}
	if len(seen) == 0 {
		return []string{}, nil
	}
	return slices.Sorted(maps.Keys(seen)), nil
}

// NormalizeProject validates an optional project scope.
// Empty input or "general" normalizes to "" (applies to all projects).
func NormalizeProject(raw string) (string, error) {
	p := strings.TrimSpace(raw)
	if p == "" || strings.EqualFold(p, "general") {
		return "", nil
	}
	return ValidateProjectName(p)
}

// ParseLanguages parses a comma-separated list of language tokens.
func ParseLanguages(raw string) ([]string, error) {
	if strings.TrimSpace(raw) == "" {
		return []string{}, nil
	}
	return normalizeLanguageSeq(strings.SplitSeq(raw, ","))
}
