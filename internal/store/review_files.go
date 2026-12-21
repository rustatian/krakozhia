package store

import (
	"path"
	"slices"
	"strings"
)

func appendReviewFilePath(out []string, filePath, changeType, omittedReason string) []string {
	if changeType == FileChangeContext || strings.TrimSpace(omittedReason) != "" || IsReviewLockfile(filePath) {
		return out
	}
	if p := strings.TrimSpace(filePath); p != "" {
		return append(out, p)
	}
	return out
}

func appendReviewFileLanguage(langs []string, filePath, language string) []string {
	addToken := func(raw string) {
		norm, err := NormalizeLearningLanguage(raw)
		if err != nil {
			return
		}
		langs = append(langs, norm)
	}
	if language != "" {
		addToken(language)
		return langs
	}
	base := strings.ToLower(path.Base(filePath))
	if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") {
		addToken("docker")
		return langs
	}
	if ext := strings.TrimPrefix(strings.ToLower(path.Ext(base)), "."); ext != "" {
		addToken(ext)
	}
	return langs
}

// CollectReviewFilePaths returns sorted unique non-skipped review file paths suitable for skill path matching.
func CollectReviewFilePaths(files []ReviewFile) []string {
	out := make([]string, 0, len(files))
	for i := range files {
		f := &files[i]
		out = appendReviewFilePath(out, f.Path, f.ChangeType, f.OmittedReason)
	}
	slices.Sort(out)
	return slices.Compact(out)
}

// CollectReviewLanguages returns sorted unique normalized language slugs detected from review files.
func CollectReviewLanguages(files []ReviewFile) []string {
	var langs []string
	for i := range files {
		f := &files[i]
		langs = appendReviewFileLanguage(langs, f.Path, f.Language)
	}
	slices.Sort(langs)
	return slices.Compact(langs)
}

// CollectReviewFileMetaPaths returns sorted unique non-skipped review file paths from metadata-only rows.
func CollectReviewFileMetaPaths(files []ReviewFileMeta) []string {
	out := make([]string, 0, len(files))
	for i := range files {
		f := &files[i]
		out = appendReviewFilePath(out, f.Path, f.ChangeType, f.OmittedReason)
	}
	slices.Sort(out)
	return slices.Compact(out)
}

// CollectReviewFileMetaLanguages returns sorted unique normalized language slugs from metadata-only rows.
func CollectReviewFileMetaLanguages(files []ReviewFileMeta) []string {
	var langs []string
	for i := range files {
		f := &files[i]
		langs = appendReviewFileLanguage(langs, f.Path, f.Language)
	}
	slices.Sort(langs)
	return slices.Compact(langs)
}
