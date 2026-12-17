package clibase

import (
	"fmt"
	"maps"
	"path/filepath"
	"slices"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

// RepoMapFlag implements pflag.Value for repeatable project=/abs/path repository mappings.
type RepoMapFlag map[string]string

func (m *RepoMapFlag) String() string {
	if m == nil || len(*m) == 0 {
		return ""
	}
	parts := make([]string, 0, len(*m))
	for _, k := range slices.Sorted(maps.Keys(*m)) {
		parts = append(parts, k+"="+(*m)[k])
	}
	return strings.Join(parts, ",")
}

func (m *RepoMapFlag) Set(raw string) error {
	projectPart, pathPart, ok := strings.Cut(raw, "=")
	if !ok {
		return fmt.Errorf("invalid --repo-map %q: expected project=/abs/path", raw)
	}
	project, err := store.ValidateProjectName(projectPart)
	if err != nil {
		return fmt.Errorf("invalid --repo-map project %q: %w", projectPart, err)
	}
	cleanPath := filepath.Clean(strings.TrimSpace(pathPart))
	if cleanPath == "" || !filepath.IsAbs(cleanPath) {
		return fmt.Errorf("invalid --repo-map path %q: must be an absolute path", pathPart)
	}
	if *m == nil {
		*m = map[string]string{}
	}
	(*m)[project] = cleanPath
	return nil
}

func (m *RepoMapFlag) Type() string {
	return "project=/abs/path"
}
