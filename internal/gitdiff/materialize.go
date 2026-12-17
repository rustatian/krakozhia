package gitdiff

import (
	json "encoding/json/v2"
	"fmt"
	"os"
	"strings"

	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
)

// MaxMaterializedFileSize caps per-file content materialized into worker workspaces.
const MaxMaterializedFileSize = 2 << 20

// WriteReviewSnapshotDir materializes a review revision's files, diffs, metadata, and manifest under root.
func WriteReviewSnapshotDir(root string, rev *store.ReviewDetail, mode os.FileMode, includeWhyNotes bool) error {
	if err := os.MkdirAll(root, 0o700); err != nil {
		return err
	}
	type reviewFileSummary struct {
		Path          string `json:"path"`
		OldPath       string `json:"old_path,omitempty"`
		ChangeType    string `json:"change_type"`
		Language      string `json:"language,omitempty"`
		AddedLines    int    `json:"added_lines"`
		DeletedLines  int    `json:"deleted_lines"`
		OmittedReason string `json:"omitted_reason,omitempty"`
	}
	fileSummaries := make([]reviewFileSummary, 0, len(rev.Files))
	var manifest strings.Builder
	fmt.Fprintf(&manifest, "# Review: %s (%s)\n\n", rev.Review.Title, rev.Review.ID)
	fmt.Fprintf(&manifest, "- Project: `%s`\n- Branch: `%s` -> `%s`\n- Revision: %d\n- Status: `%s`\n\n## Files\n\n",
		rev.Review.Project, rev.Review.Branch, rev.Review.BaseRef, rev.Revision.Revision, rev.Review.Status)

	for i := range rev.Files {
		f := &rev.Files[i]
		cleanPath, err := store.ValidateRelativePath(f.Path)
		if err != nil {
			return err
		}
		fileSummaries = append(fileSummaries, reviewFileSummary{
			Path:          cleanPath,
			OldPath:       f.OldPath,
			ChangeType:    f.ChangeType,
			Language:      f.Language,
			AddedLines:    f.AddedLines,
			DeletedLines:  f.DeletedLines,
			OmittedReason: f.OmittedReason,
		})
		fmt.Fprintf(&manifest, "- `%s` (%s, +%d -%d)\n", cleanPath, f.ChangeType, f.AddedLines, f.DeletedLines)

		if f.ChangeType != store.FileChangeDeleted && f.AfterContent != "" && len(f.AfterContent) <= MaxMaterializedFileSize {
			if err := safefs.WriteUnderRoot(root, "files/"+cleanPath, []byte(f.AfterContent), mode); err != nil {
				return err
			}
		}
		if f.BeforeContent != "" && len(f.BeforeContent) <= MaxMaterializedFileSize {
			if err := safefs.WriteUnderRoot(root, "before/"+cleanPath, []byte(f.BeforeContent), mode); err != nil {
				return err
			}
		}
		if f.UnifiedDiff != "" && len(f.UnifiedDiff) <= MaxMaterializedFileSize {
			if err := safefs.WriteUnderRoot(root, "diffs/"+cleanPath+".patch", []byte(f.UnifiedDiff), mode); err != nil {
				return err
			}
		}
	}

	var whyNotes []store.ReviewWhyNote
	if includeWhyNotes {
		whyNotes = rev.WhyNotes
	}
	metaBytes, err := json.Marshal(struct {
		Review   store.Review                `json:"review"`
		Revision store.ReviewRevision        `json:"revision"`
		Files    []reviewFileSummary         `json:"files"`
		WhyNotes []store.ReviewWhyNote       `json:"why_notes,omitempty"`
		Comments []store.ReviewCommentThread `json:"comments"`
	}{
		Review:   rev.Review,
		Revision: rev.Revision,
		Files:    fileSummaries,
		WhyNotes: whyNotes,
		Comments: rev.Comments,
	})
	if err != nil {
		return err
	}
	if err := safefs.WriteUnderRoot(root, "review.json", metaBytes, mode); err != nil {
		return err
	}
	return safefs.WriteUnderRoot(root, "manifest.md", []byte(manifest.String()), mode)
}
