package store

import (
	"path"
	"slices"
	"strings"
)

// CollectReviewFilePaths returns sorted unique non-skipped review file paths suitable for skill path matching.
func CollectReviewFilePaths(files []ReviewFile) []string {
	out := make([]string, 0, len(files))
	for i := range files {
		f := &files[i]
		if f.ChangeType == FileChangeContext || strings.TrimSpace(f.OmittedReason) != "" || IsReviewLockfile(f.Path) {
			continue
		}
		if p := strings.TrimSpace(f.Path); p != "" {
			out = append(out, p)
		}
	}
	slices.Sort(out)
	return slices.Compact(out)
}

// CollectReviewLanguages returns sorted unique normalized language slugs detected from review files.
func CollectReviewLanguages(files []ReviewFile) []string {
	var langs []string
	addToken := func(raw string) {
		norm, err := NormalizeLearningLanguage(raw)
		if err != nil {
			return
		}
		langs = append(langs, norm)
	}
	for i := range files {
		f := &files[i]
		if f.Language != "" {
			addToken(f.Language)
			continue
		}
		base := strings.ToLower(path.Base(f.Path))
		if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") {
			addToken("docker")
			continue
		}
		if ext := strings.TrimPrefix(strings.ToLower(path.Ext(base)), "."); ext != "" {
			addToken(ext)
		}
	}
	slices.Sort(langs)
	return slices.Compact(langs)
}
