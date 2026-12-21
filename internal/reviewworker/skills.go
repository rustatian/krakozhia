package reviewworker

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"time"

	"google.golang.org/grpc/codes"

	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/safefs"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerskills"
)

const (
	// MaxAlwaysOnContextBytes warns when always-on AGENTS.md text approaches Codex's 32 KiB silent truncation limit.
	MaxAlwaysOnContextBytes  = workerskills.MaxAlwaysOnContextBytes
	skillCacheCompleteMarker = workerskills.SkillCacheCompleteMarker
	skillCacheDirName        = workerskills.SkillCacheDirName
	skillCacheLeasePrefix    = workerskills.SkillCacheLeasePrefix
	skillCacheTmpPrefix      = workerskills.SkillCacheTmpPrefix
	skillCacheLeaseMaxAge    = reviewActivityWorkerStopTimeout + 5*time.Minute
)

var errReviewSkillChanged = workerskills.ErrSkillChanged

type (
	pinnedSkillDir = workerskills.PinnedSkillDir
	hostSkillRoot  = workerskills.HostSkillRoot
	hostSkillEntry = workerskills.HostSkillEntry
)

func defaultHostSkillRoots(extraDirs []string) []hostSkillRoot {
	return workerskills.DefaultHostSkillRoots(extraDirs)
}

func discoverHostSkills(roots []hostSkillRoot) ([]string, []hostSkillEntry) {
	return workerskills.DiscoverHostSkills(roots)
}

func removeReadOnlyTree(dir string) {
	workerskills.RemoveReadOnlyTree(dir)
}

func chmodReadOnlyRoot(root *os.Root, rel string) {
	workerskills.ChmodReadOnlyRoot(root, rel)
}

func isAPISkillNotFound(err error) bool {
	apiErr, ok := errors.AsType[*apiclient.APIError](err)
	return ok && apiErr.Code == codes.NotFound
}

func materializeDBSkills(
	ctx context.Context,
	apiClient *apiclient.Client,
	baseRoot string,
	dbSkills []store.ReviewSkill,
) ([]pinnedSkillDir, []hostSkillEntry, error) {
	return workerskills.MaterializeDBSkills(ctx, apiClient, isAPISkillNotFound, baseRoot, dbSkills, skillCacheLeaseMaxAge)
}

func releaseDBSkillPins(pins []pinnedSkillDir) {
	workerskills.ReleaseDBSkillPins(pins, skillCacheLeaseMaxAge)
}

func mergeSkillEntries(
	dbDirs []string,
	dbEntries []hostSkillEntry,
	hostDirs []string,
	hostEntries []hostSkillEntry,
) ([]string, []hostSkillEntry) {
	return workerskills.MergeSkillEntries(dbDirs, dbEntries, hostDirs, hostEntries)
}

func renderActiveLearningsMD(project string, learnings []store.Learning) string {
	return workerskills.RenderActiveLearningsMD(project, learnings, workerskills.DefaultReviewLearningsIntro)
}

func renderPriorTriageMD(prior *store.ReviewAuditDetail) string {
	if prior == nil {
		return ""
	}
	var b strings.Builder
	fmt.Fprintf(&b, "# Prior Revision %d Audit Triage (%s)\n\n", prior.Audit.Revision, prior.Audit.ID)
	fmt.Fprintf(&b, "- Audit status: `%s`\n", prior.Audit.Status)
	if summary := strings.TrimSpace(prior.Audit.TriageSummaryMD); summary != "" {
		fmt.Fprintf(&b, "- Triage summary: %s\n", summary)
	}

	var confirmed, dismissed, other []store.ReviewFinding
	for i := range prior.Findings {
		f := prior.Findings[i]
		switch f.TriageStatus {
		case store.FindingTriageConfirmed:
			confirmed = append(confirmed, f)
		case store.FindingTriageDismissed:
			dismissed = append(dismissed, f)
		default:
			other = append(other, f)
		}
	}

	writeFindings := func(heading, guidance string, items []store.ReviewFinding) {
		if len(items) == 0 {
			return
		}
		fmt.Fprintf(&b, "\n## %s\n\n%s\n\n", heading, guidance)
		for i := range items {
			f := &items[i]
			loc := "general"
			if f.FilePath != "" {
				loc = fmt.Sprintf("%s:%d-%d", f.FilePath, f.StartLine, f.EndLine)
			}
			extra := ""
			if f.FixedInRevision > 0 {
				extra += fmt.Sprintf(" [fixed in rev %d]", f.FixedInRevision)
			}
			if f.DuplicateOfID != nil {
				extra += fmt.Sprintf(" [duplicate of #%d]", *f.DuplicateOfID)
			}
			fmt.Fprintf(&b, "- #%d [%s/%s/%s, %s] `%s` %s%s",
				f.ID, f.Severity, f.Likelihood, f.Category, f.Reviewer, loc, f.Title, extra)
			if note := strings.TrimSpace(f.MainAgentNote); note != "" {
				fmt.Fprintf(&b, " - Triage note: %s", note)
			}
			b.WriteByte('\n')
		}
	}
	writeFindings(
		"Confirmed Prior Findings",
		"Verify whether these findings were fixed completely in the new revision without regressions.",
		confirmed,
	)
	writeFindings(
		"Dismissed Prior Findings",
		"Do not re-raise these dismissed verdicts or policy decisions unless new code in this delta directly contradicts the dismissal.",
		dismissed,
	)
	writeFindings(
		"Other Prior Findings",
		"Context from prior revision findings that were pending or disputed.",
		other,
	)
	return b.String()
}

func materializeAuditKBContext(
	reviewSnapshotDir string,
	project string,
	designDocMD string,
	bundlesMD string,
	learnings []store.Learning,
	priorAudit *store.ReviewAuditDetail,
) error {
	writeOrRemove := func(name, content string) error {
		trimmed := strings.TrimSpace(content)
		if trimmed == "" {
			workerskills.RemoveReadOnlyFile(filepath.Join(reviewSnapshotDir, name))
			return nil
		}
		return safefs.WriteUnderRoot(reviewSnapshotDir, name, []byte(trimmed+"\n"), 0o400)
	}
	if err := writeOrRemove("DESIGN_DOC.md", designDocMD); err != nil {
		return err
	}
	if err := writeOrRemove("BUNDLES.md", bundlesMD); err != nil {
		return err
	}
	if err := writeOrRemove("LEARNINGS.md", renderActiveLearningsMD(project, learnings)); err != nil {
		return err
	}
	return writeOrRemove("PRIOR_TRIAGE.md", renderPriorTriageMD(priorAudit))
}

func materializeInstructionsAndSkills(
	stableReviewDir string,
	reviewSnapshotDir string,
	globalInstructions string,
	skillDirs []string,
	entries []hostSkillEntry,
) (string, error) {
	return workerskills.MaterializeInstructionsAndSkills(stableReviewDir, reviewSnapshotDir, globalInstructions, skillDirs, entries)
}
