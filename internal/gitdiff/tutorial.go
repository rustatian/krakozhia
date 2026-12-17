package gitdiff

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const maxTutorialPushCommits = 50

// TutorialOptions configures git commit snapshot collection for a tutorial repository.
type TutorialOptions struct {
	RepoDir  string
	Project  string
	Title    string
	Subtitle string
	Language string
	Range    string
}

// TutorialSnapshot holds ordered commit steps ready to upload to the tutorial API.
type TutorialSnapshot struct {
	Project string
	Title   string
	Steps   []store.TutorialStepUploadInput
}

// CollectTutorialSnapshot scans commits in a tutorial git repository and returns secret-checked step snapshots.
func CollectTutorialSnapshot(ctx context.Context, opts *TutorialOptions) (*TutorialSnapshot, error) {
	if opts == nil {
		opts = &TutorialOptions{}
	}
	workDir := cmp.Or(strings.TrimSpace(opts.RepoDir), ".")
	absWork, err := filepath.Abs(workDir)
	if err != nil {
		return nil, fmt.Errorf("resolve repo path: %w", err)
	}
	repoRoot, err := runGitTrimmed(ctx, absWork, "rev-parse", "--show-toplevel")
	if err != nil {
		return nil, fmt.Errorf("locate tutorial git repository: %w", err)
	}

	project := strings.TrimSpace(opts.Project)
	if project == "" {
		homeDir, _ := os.UserHomeDir()
		project, _ = chats.ResolveWorkspace(repoRoot, homeDir)
	}

	revRange := strings.TrimSpace(opts.Range)
	var baseParent string
	revListSpec := "HEAD"
	if revRange != "" {
		left, right, ok := strings.Cut(revRange, "..")
		left = strings.TrimSpace(left)
		right = strings.TrimSpace(right)
		if !ok || left == "" || right == "" || strings.HasPrefix(right, ".") {
			return nil, fmt.Errorf("invalid --range %q: expected <base>..<head>", revRange)
		}
		baseSHA, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", left)
		if err != nil {
			return nil, fmt.Errorf("resolve range base %q: %w", left, err)
		}
		baseParent = baseSHA
		revListSpec = revRange
	} else {
		emptyTree, err := runGitTrimmed(ctx, repoRoot, "hash-object", "-t", "tree", os.DevNull)
		if err != nil {
			return nil, fmt.Errorf("compute git empty tree hash: %w", err)
		}
		baseParent = emptyTree
	}

	revOut, err := runGitTrimmed(ctx, repoRoot, "rev-list", "--reverse", revListSpec)
	if err != nil {
		return nil, fmt.Errorf("list commits: %w", err)
	}
	var commits []string
	for line := range strings.SplitSeq(revOut, "\n") {
		if sha := strings.TrimSpace(line); sha != "" {
			commits = append(commits, sha)
		}
	}
	if len(commits) == 0 {
		return nil, errors.New("no commits found in tutorial repository")
	}
	if len(commits) > maxTutorialPushCommits {
		return nil, fmt.Errorf("tutorial repository has %d commits, exceeding limit of %d", len(commits), maxTutorialPushCommits)
	}

	steps := make([]store.TutorialStepUploadInput, 0, len(commits))
	prevRef := baseParent
	for i, sha := range commits {
		subject, err := runGitTrimmed(ctx, repoRoot, "log", "-1", "--format=%s", sha)
		if err != nil {
			subject = fmt.Sprintf("Step %d", i)
		}
		files, err := collectCommitDiffFiles(ctx, repoRoot, prevRef, sha)
		if err != nil {
			return nil, fmt.Errorf("step %d (%s): %w", i, sha, err)
		}
		steps = append(steps, store.TutorialStepUploadInput{
			StepIndex: i,
			Title:     cmp.Or(subject, fmt.Sprintf("Step %d", i)),
			CommitSHA: sha,
			Files:     files,
		})
		prevRef = sha
	}

	if err := checkTutorialSnapshotSecrets(steps); err != nil {
		return nil, err
	}

	title := strings.TrimSpace(opts.Title)
	if title == "" {
		title = filepath.Base(repoRoot)
	}

	return &TutorialSnapshot{
		Project: project,
		Title:   title,
		Steps:   steps,
	}, nil
}

func collectCommitDiffFiles(ctx context.Context, repoRoot, fromRef, toRef string) ([]store.TutorialStepFileInput, error) {
	diffBase := []string{"-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-renames", "-z"}
	rawDiff, err := runGitBytes(ctx, repoRoot, append(diffBase, "--raw", "--no-abbrev", fromRef, toRef)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --raw: %w", err)
	}
	numstatRaw, err := runGitBytes(ctx, repoRoot, append(diffBase, "--numstat", fromRef, toRef)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --numstat: %w", err)
	}

	entries, err := parseGitRaw(rawDiff)
	if err != nil {
		return nil, err
	}
	numstats := parseGitNumstat(numstatRaw)

	files := make([]store.TutorialStepFileInput, 0, len(entries))
	for _, entry := range entries {
		if store.IsReviewLockfile(entry.Path) {
			continue
		}
		stat := numstats[entry.Path]
		if stat.Binary {
			continue
		}

		var beforeBytes, afterBytes []byte
		if entry.ChangeType != store.FileChangeAdded {
			beforeBytes, err = runGitBytes(ctx, repoRoot, "show", fromRef+":"+entry.Path)
			if err != nil {
				return nil, fmt.Errorf("read %s at %s: %w", entry.Path, fromRef, err)
			}
		}
		if entry.ChangeType != store.FileChangeDeleted {
			afterBytes, err = runGitBytes(ctx, repoRoot, "show", toRef+":"+entry.Path)
			if err != nil {
				return nil, fmt.Errorf("read %s at %s: %w", entry.Path, toRef, err)
			}
		}
		if store.IsBinaryReviewData(beforeBytes) || store.IsBinaryReviewData(afterBytes) {
			continue
		}
		if len(beforeBytes) > store.MaxReviewFileBytes || len(afterBytes) > store.MaxReviewFileBytes {
			continue
		}

		diffRaw, err := runGitBytes(ctx, repoRoot,
			"-c", "core.quotePath=false",
			"-c", "diff.mnemonicPrefix=false",
			"-c", "diff.noprefix=false",
			"diff", "--no-ext-diff", "--no-renames", "--histogram", "--no-color",
			fromRef, toRef, "--", entry.Path)
		if err != nil {
			return nil, fmt.Errorf("git diff for %s: %w", entry.Path, err)
		}
		if store.IsBinaryReviewData(diffRaw) {
			continue
		}

		files = append(files, store.TutorialStepFileInput{
			Path:          entry.Path,
			ChangeType:    entry.ChangeType,
			Language:      store.InferReviewLanguage(entry.Path),
			AddedLines:    stat.Added,
			DeletedLines:  stat.Deleted,
			BeforeContent: string(beforeBytes),
			AfterContent:  string(afterBytes),
			UnifiedDiff:   string(diffRaw),
		})
	}
	return files, nil
}

func checkTutorialSnapshotSecrets(steps []store.TutorialStepUploadInput) error {
	var all []secrets.Finding
	for _, st := range steps {
		for _, f := range st.Files {
			for _, part := range []struct {
				side string
				text string
			}{
				{side: "after", text: f.AfterContent},
				{side: "before", text: f.BeforeContent},
				{side: "diff", text: f.UnifiedDiff},
			} {
				for _, hit := range secrets.Scan(part.text) {
					hit.Rule = fmt.Sprintf("step %d %s (%s):%s", st.StepIndex, f.Path, part.side, hit.Rule)
					all = append(all, hit)
				}
			}
		}
	}
	if len(all) > 0 {
		return &secrets.FindingsError{Findings: all}
	}
	return nil
}
