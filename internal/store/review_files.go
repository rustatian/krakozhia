package store

import (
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

func appendReviewFileLanguage(langs []string, filePath, language, changeType, omittedReason string) []string {
	if changeType == FileChangeContext || strings.TrimSpace(omittedReason) != "" || IsReviewLockfile(filePath) {
		return langs
	}
	raw := strings.TrimSpace(language)
	if raw == "" {
		raw = InferReviewLanguage(filePath)
	}
	if raw == "" {
		return langs
	}
	norm, err := NormalizeLanguage(raw)
	if err != nil {
		return langs
	}
	return append(langs, norm)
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
		langs = appendReviewFileLanguage(langs, f.Path, f.Language, f.ChangeType, f.OmittedReason)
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
		langs = appendReviewFileLanguage(langs, f.Path, f.Language, f.ChangeType, f.OmittedReason)
	}
	slices.Sort(langs)
	return slices.Compact(langs)
}
