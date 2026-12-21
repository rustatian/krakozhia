package reviewwf

import (
	"cmp"
	"fmt"
	"maps"
	"path"
	"slices"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

// MaxFilesPerReviewBundle caps how many changed files are grouped into one review bundle.
const MaxFilesPerReviewBundle = 10

// ReviewFileBundle groups related changed files into one deterministic review bundle.
type ReviewFileBundle struct {
	Index        int
	Name         string
	Files        []store.ReviewFile
	AddedLines   int
	DeletedLines int
}

// SkippedReviewFile records a file excluded from bundling and the reason.
type SkippedReviewFile struct {
	Path   string
	Reason string
}

// BundleID returns the canonical short bundle identifier (for example "B1").
func BundleID(index int) string {
	return "B" + strconv.Itoa(index)
}

// BuildReviewFileBundles partitions reviewable changed files into deterministic logical bundles
// of at most MaxFilesPerReviewBundle files so Gate and workers share identical bundle IDs.
func BuildReviewFileBundles(files []store.ReviewFile) ([]ReviewFileBundle, []SkippedReviewFile) {
	grouped := make(map[string][]store.ReviewFile)
	var skipped []SkippedReviewFile
	for i := range files {
		f := files[i]
		clean := path.Clean(strings.ReplaceAll(strings.TrimSpace(f.Path), "\\", "/"))
		f.Path = clean

		if reason := skipBundleReason(&f); reason != "" {
			skipped = append(skipped, SkippedReviewFile{Path: clean, Reason: reason})
			continue
		}
		key := bundleGroupKey(clean)
		grouped[key] = append(grouped[key], f)
	}

	slices.SortFunc(skipped, func(a, b SkippedReviewFile) int {
		return cmp.Compare(a.Path, b.Path)
	})

	keys := slices.Sorted(maps.Keys(grouped))
	var bundles []ReviewFileBundle
	for _, key := range keys {
		groupFiles := grouped[key]
		slices.SortFunc(groupFiles, func(a, b store.ReviewFile) int {
			return cmp.Compare(a.Path, b.Path)
		})

		totalParts := (len(groupFiles) + MaxFilesPerReviewBundle - 1) / MaxFilesPerReviewBundle
		for part := range totalParts {
			start := part * MaxFilesPerReviewBundle
			end := min(start+MaxFilesPerReviewBundle, len(groupFiles))
			chunkFiles := groupFiles[start:end]

			name := key
			if totalParts > 1 {
				name = fmt.Sprintf("%s (part %d/%d)", key, part+1, totalParts)
			}
			var added, deleted int
			for j := range chunkFiles {
				added += chunkFiles[j].AddedLines
				deleted += chunkFiles[j].DeletedLines
			}
			bundles = append(bundles, ReviewFileBundle{
				Index:        len(bundles) + 1,
				Name:         name,
				Files:        chunkFiles,
				AddedLines:   added,
				DeletedLines: deleted,
			})
		}
	}
	return bundles, skipped
}

func skipBundleReason(f *store.ReviewFile) string {
	if f.ChangeType == store.FileChangeContext {
		return "context"
	}
	if reason := strings.TrimSpace(f.OmittedReason); reason != "" {
		return reason
	}
	if store.IsReviewLockfile(f.Path) {
		return "lockfile"
	}
	return ""
}

func bundleGroupKey(cleanPath string) string {
	parts := strings.Split(cleanPath, "/")
	if len(parts) <= 1 {
		return "root"
	}
	switch parts[0] {
	case "internal", "pkg", "cmd", "crates", "packages", "apps", "services", "libs", "modules", "web", "deploy", "docs":
		if len(parts) >= 3 {
			return parts[0] + "/" + parts[1]
		}
	}
	return parts[0]
}

// RenderReviewBundlesMD renders deterministic bundles and skipped files as BUNDLES.md.
func RenderReviewBundlesMD(bundles []ReviewFileBundle, skipped []SkippedReviewFile) string {
	if len(bundles) == 0 && len(skipped) == 0 {
		return ""
	}
	totalFiles := 0
	for i := range bundles {
		totalFiles += len(bundles[i].Files)
	}

	var b strings.Builder
	b.WriteString("# File Review Bundles\n\n")
	if len(bundles) == 0 {
		fmt.Fprintf(&b, "All %d file(s) in this review are non-diff, omitted, or lockfiles.\n", len(skipped))
	} else {
		fmt.Fprintf(&b, "Review all %d changed file(s) across %d logical bundle(s) (maximum %d files per bundle). Do not skip any bundle.\n",
			totalFiles, len(bundles), MaxFilesPerReviewBundle)
	}

	for i := range bundles {
		bd := &bundles[i]
		fmt.Fprintf(&b, "\n## Bundle %d (%s): %s (%d file(s), +%d -%d)\n\n",
			bd.Index, BundleID(bd.Index), bd.Name, len(bd.Files), bd.AddedLines, bd.DeletedLines)
		for j := range bd.Files {
			f := &bd.Files[j]
			if f.OldPath != "" && f.OldPath != f.Path {
				fmt.Fprintf(&b, "- `%s` (%s from `%s`, +%d -%d)\n", f.Path, f.ChangeType, f.OldPath, f.AddedLines, f.DeletedLines)
				continue
			}
			fmt.Fprintf(&b, "- `%s` (%s, +%d -%d)\n", f.Path, f.ChangeType, f.AddedLines, f.DeletedLines)
		}
	}

	if len(skipped) > 0 {
		b.WriteString("\n## Skipped Files (Non-Diff, Omitted, or Lockfiles)\n\n")
		for _, s := range skipped {
			fmt.Fprintf(&b, "- `%s` (%s)\n", s.Path, s.Reason)
		}
	}
	return b.String()
}
