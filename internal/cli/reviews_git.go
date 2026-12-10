package cli

import (
	"bytes"
	"cmp"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const maxReviewFileBytes = 256 << 10

var reviewLockfiles = map[string]struct{}{
	"Cargo.lock":        {},
	"go.sum":            {},
	"package-lock.json": {},
	"pnpm-lock.yaml":    {},
	"yarn.lock":         {},
	"bun.lock":          {},
	"bun.lockb":         {},
	"composer.lock":     {},
	"poetry.lock":       {},
	"uv.lock":           {},
	"Package.resolved":  {},
}

type gitSnapshotOptions struct {
	WorkDir     string
	Project     string
	Base        string
	Range       string
	WorkingTree bool
	Title       string
	Context     []string
}

type gitReviewSnapshot struct {
	Project string
	Title   string
	Branch  string
	BaseRef string
	BaseSHA string
	HeadSHA string
	Files   []store.ReviewFileInput
}

type gitDiffEntry struct {
	Path       string
	OldPath    string
	ChangeType string
	BeforeSHA  string
	AfterSHA   string
}

type gitNumstatEntry struct {
	Added   int
	Deleted int
	Binary  bool
}

type gitReviewRefs struct {
	BaseRef        string
	BaseSHA        string
	HeadSHA        string
	HeadContentRef string
}

func collectGitReviewSnapshot(ctx context.Context, opts *gitSnapshotOptions) (*gitReviewSnapshot, error) {
	if opts == nil {
		opts = &gitSnapshotOptions{}
	}
	if opts.Range != "" && (opts.Base != "" || opts.WorkingTree) {
		return nil, errors.New("--range cannot be combined with --base or --working-tree")
	}

	workDir := opts.WorkDir
	if workDir == "" {
		wd, err := os.Getwd()
		if err != nil {
			return nil, fmt.Errorf("get working directory: %w", err)
		}
		workDir = wd
	}

	repoRoot, err := runGitTrimmed(ctx, workDir, "rev-parse", "--show-toplevel")
	if err != nil {
		return nil, fmt.Errorf("locate git repository: %w", err)
	}
	branch, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--abbrev-ref", "HEAD")
	if err != nil {
		branch = "HEAD"
	}

	project := strings.TrimSpace(opts.Project)
	if project == "" {
		homeDir, _ := os.UserHomeDir()
		project, _ = chats.ResolveWorkspace(repoRoot, homeDir)
	}

	refs, err := resolveGitReviewRefs(ctx, repoRoot, opts)
	if err != nil {
		return nil, err
	}

	diffBase := []string{"-c", "core.quotePath=false", "diff", "--no-ext-diff", "--find-renames", "-z"}
	var revArgs []string
	if opts.WorkingTree {
		revArgs = []string{refs.BaseSHA}
	} else {
		revArgs = []string{refs.BaseSHA, refs.HeadSHA}
	}

	rawDiff, err := runGitBytes(ctx, repoRoot, slices.Concat(diffBase, []string{"--raw", "--no-abbrev"}, revArgs)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --raw: %w", err)
	}
	numstatRaw, err := runGitBytes(ctx, repoRoot, slices.Concat(diffBase, []string{"--numstat"}, revArgs)...)
	if err != nil {
		return nil, fmt.Errorf("git diff --numstat: %w", err)
	}

	entries, err := parseGitRaw(rawDiff)
	if err != nil {
		return nil, err
	}
	numstats := parseGitNumstat(numstatRaw)

	var untracked []string
	if opts.WorkingTree {
		rawUntracked, err := runGitBytes(ctx, repoRoot, "ls-files", "--others", "--exclude-standard", "-z")
		if err != nil {
			return nil, fmt.Errorf("git ls-files: %w", err)
		}
		untracked = parseGitNullList(rawUntracked)
	}

	if len(entries) == 0 && len(untracked) == 0 {
		if !opts.WorkingTree && opts.Range == "" {
			dirty, _ := runGitTrimmed(ctx, repoRoot, "status", "--porcelain")
			if dirty != "" {
				return nil, fmt.Errorf("no committed changes ahead of %s; commit changes or pass --working-tree", refs.BaseRef)
			}
		}
		return nil, fmt.Errorf("no changes found against %s", refs.BaseRef)
	}

	title := strings.TrimSpace(opts.Title)
	if title == "" {
		titleRef := cmp.Or(refs.HeadContentRef, "HEAD")
		subject, err := runGitTrimmed(ctx, repoRoot, "log", "-1", "--format=%s", titleRef)
		if err == nil && subject != "" {
			title = subject
		} else {
			title = cmp.Or(branch, "Code review")
		}
	}

	seenPaths := make(map[string]struct{}, len(entries)+len(untracked)+len(opts.Context))
	files := make([]store.ReviewFileInput, 0, len(entries)+len(untracked)+len(opts.Context))

	for _, e := range entries {
		seenPaths[e.Path] = struct{}{}
		rf, err := buildChangedReviewFile(ctx, repoRoot, refs.BaseSHA, refs.HeadContentRef, opts.WorkingTree, e, numstats[e.Path])
		if err != nil {
			return nil, err
		}
		files = append(files, rf)
	}

	for _, uPath := range untracked {
		if _, dup := seenPaths[uPath]; dup {
			continue
		}
		seenPaths[uPath] = struct{}{}
		rf, err := buildUntrackedReviewFile(ctx, repoRoot, uPath)
		if err != nil {
			return nil, err
		}
		files = append(files, rf)
	}

	contextFiles, err := collectContextReviewFiles(repoRoot, opts.Context, seenPaths)
	if err != nil {
		return nil, err
	}
	files = append(files, contextFiles...)

	if err := checkLocalSnapshotSecrets(files); err != nil {
		return nil, err
	}

	return &gitReviewSnapshot{
		Project: project,
		Title:   title,
		Branch:  branch,
		BaseRef: refs.BaseRef,
		BaseSHA: refs.BaseSHA,
		HeadSHA: refs.HeadSHA,
		Files:   files,
	}, nil
}

func resolveGitReviewRefs(ctx context.Context, repoRoot string, opts *gitSnapshotOptions) (gitReviewRefs, error) {
	if opts.Range != "" {
		left, right, ok := strings.Cut(opts.Range, "..")
		left = strings.TrimSpace(left)
		right = strings.TrimSpace(right)
		if !ok || left == "" || right == "" || strings.HasPrefix(right, ".") {
			return gitReviewRefs{}, fmt.Errorf("invalid --range %q: expected <base>..<head>", opts.Range)
		}
		baseSHA, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", left)
		if err != nil {
			return gitReviewRefs{}, fmt.Errorf("resolve range base %q: %w", left, err)
		}
		headSHA, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", right)
		if err != nil {
			return gitReviewRefs{}, fmt.Errorf("resolve range head %q: %w", right, err)
		}
		return gitReviewRefs{
			BaseRef:        left,
			BaseSHA:        baseSHA,
			HeadSHA:        headSHA,
			HeadContentRef: headSHA,
		}, nil
	}

	baseRef, err := resolveBaseBranch(ctx, repoRoot, opts.Base)
	if err != nil {
		return gitReviewRefs{}, err
	}
	headSHA, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", "HEAD")
	if err != nil {
		return gitReviewRefs{}, fmt.Errorf("resolve HEAD: %w", err)
	}
	baseSHA, err := runGitTrimmed(ctx, repoRoot, "merge-base", baseRef, "HEAD")
	if err != nil {
		return gitReviewRefs{}, fmt.Errorf("compute merge-base with %s: %w", baseRef, err)
	}
	headContentRef := headSHA
	if opts.WorkingTree {
		headContentRef = ""
	}
	return gitReviewRefs{
		BaseRef:        baseRef,
		BaseSHA:        baseSHA,
		HeadSHA:        headSHA,
		HeadContentRef: headContentRef,
	}, nil
}

func resolveBaseBranch(ctx context.Context, repoRoot, explicit string) (string, error) {
	if b := strings.TrimSpace(explicit); b != "" {
		if _, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", b); err != nil {
			return "", fmt.Errorf("resolve base branch %q: %w", b, err)
		}
		return b, nil
	}

	var candidates []string
	if originHead, err := runGitTrimmed(ctx, repoRoot, "symbolic-ref", "--short", "refs/remotes/origin/HEAD"); err == nil && originHead != "" {
		if stripped, ok := strings.CutPrefix(originHead, "origin/"); ok && stripped != "" {
			candidates = append(candidates, stripped)
		}
		candidates = append(candidates, originHead)
	}
	candidates = append(candidates, "main", "master")

	for _, cand := range candidates {
		if _, err := runGitTrimmed(ctx, repoRoot, "rev-parse", "--verify", cand); err == nil {
			return cand, nil
		}
	}
	return "", errors.New("cannot detect base branch (tried origin/HEAD, main, master); pass --base <ref>")
}

func buildChangedReviewFile(
	ctx context.Context,
	repoRoot, baseSHA, headContentRef string,
	workingTree bool,
	entry gitDiffEntry,
	stat gitNumstatEntry,
) (store.ReviewFileInput, error) {
	rf := store.ReviewFileInput{
		Path:         entry.Path,
		OldPath:      entry.OldPath,
		ChangeType:   entry.ChangeType,
		Language:     inferLanguageFromPath(entry.Path),
		AddedLines:   stat.Added,
		DeletedLines: stat.Deleted,
		BeforeSHA:    entry.BeforeSHA,
		AfterSHA:     entry.AfterSHA,
	}
	if workingTree && entry.ChangeType != store.FileChangeDeleted && rf.AfterSHA == "" {
		rf.AfterSHA = hashWorkingTreeEntry(ctx, repoRoot, entry.Path)
	}

	if isLockfile(entry.Path) {
		rf.OmittedReason = "lockfile"
		return rf, nil
	}
	if stat.Binary {
		rf.OmittedReason = "binary"
		return rf, nil
	}

	var beforeBytes []byte
	if entry.ChangeType != store.FileChangeAdded {
		oldRefPath := cmp.Or(entry.OldPath, entry.Path)
		raw, err := runGitBytes(ctx, repoRoot, "show", baseSHA+":"+oldRefPath)
		if err != nil {
			return store.ReviewFileInput{}, fmt.Errorf("read %s at %s: %w", oldRefPath, baseSHA, err)
		}
		beforeBytes = raw
	}

	var afterBytes []byte
	if entry.ChangeType != store.FileChangeDeleted {
		var raw []byte
		var omitted string
		var err error
		if workingTree {
			raw, omitted, err = readWorkingTreeEntry(repoRoot, entry.Path)
			if err != nil {
				return store.ReviewFileInput{}, err
			}
			if omitted != "" {
				rf.OmittedReason = omitted
				return rf, nil
			}
		} else {
			raw, err = runGitBytes(ctx, repoRoot, "show", headContentRef+":"+entry.Path)
			if err != nil {
				return store.ReviewFileInput{}, fmt.Errorf("read %s at %s: %w", entry.Path, headContentRef, err)
			}
		}
		afterBytes = raw
	}

	if isBinaryData(beforeBytes) || isBinaryData(afterBytes) {
		rf.OmittedReason = "binary"
		return rf, nil
	}
	if len(beforeBytes) > maxReviewFileBytes || len(afterBytes) > maxReviewFileBytes {
		rf.OmittedReason = "too_large"
		return rf, nil
	}

	diffArgs := []string{
		"-c", "core.quotePath=false",
		"-c", "diff.mnemonicPrefix=false",
		"-c", "diff.noprefix=false",
		"diff",
		"--no-ext-diff",
		"--histogram",
		"--find-renames",
		"--no-color",
	}
	if workingTree {
		diffArgs = append(diffArgs, baseSHA, "--")
	} else {
		diffArgs = append(diffArgs, baseSHA, headContentRef, "--")
	}
	if entry.ChangeType == store.FileChangeRenamed && entry.OldPath != "" && entry.OldPath != entry.Path {
		diffArgs = append(diffArgs, entry.OldPath, entry.Path)
	} else {
		diffArgs = append(diffArgs, entry.Path)
	}
	diffRaw, err := runGitBytes(ctx, repoRoot, diffArgs...)
	if err != nil {
		return store.ReviewFileInput{}, fmt.Errorf("git diff for %s: %w", entry.Path, err)
	}
	if isBinaryData(diffRaw) {
		rf.OmittedReason = "binary"
		return rf, nil
	}

	rf.BeforeContent = string(beforeBytes)
	rf.AfterContent = string(afterBytes)
	rf.UnifiedDiff = string(diffRaw)
	return rf, nil
}

func readWorkingTreeEntry(repoRoot, relPath string) (raw []byte, omittedReason string, err error) {
	fullPath := filepath.Join(repoRoot, filepath.FromSlash(relPath))
	info, err := os.Lstat(fullPath)
	if err != nil {
		return nil, "", fmt.Errorf("stat %s: %w", relPath, err)
	}
	if info.IsDir() {
		return nil, "submodule", nil
	}
	if info.Mode()&os.ModeSymlink != 0 {
		target, err := os.Readlink(fullPath)
		if err != nil {
			return nil, "", fmt.Errorf("readlink %s: %w", relPath, err)
		}
		return []byte(target), "", nil
	}
	if info.Size() > maxReviewFileBytes {
		return nil, "too_large", nil
	}
	data, err := os.ReadFile(fullPath)
	if err != nil {
		return nil, "", fmt.Errorf("read %s: %w", relPath, err)
	}
	return data, "", nil
}

func buildUntrackedReviewFile(ctx context.Context, repoRoot, relPath string) (store.ReviewFileInput, error) {
	rf := store.ReviewFileInput{
		Path:       relPath,
		ChangeType: store.FileChangeAdded,
		Language:   inferLanguageFromPath(relPath),
		AfterSHA:   hashWorkingTreeEntry(ctx, repoRoot, relPath),
	}
	if isLockfile(relPath) {
		rf.OmittedReason = "lockfile"
		return rf, nil
	}

	raw, omitted, err := readWorkingTreeEntry(repoRoot, relPath)
	if err != nil {
		return store.ReviewFileInput{}, err
	}
	if omitted != "" {
		rf.OmittedReason = omitted
		return rf, nil
	}

	if isBinaryData(raw) {
		rf.OmittedReason = "binary"
		return rf, nil
	}
	if len(raw) > maxReviewFileBytes {
		rf.OmittedReason = "too_large"
		return rf, nil
	}

	content := string(raw)
	lineCount := store.CountLines(content)
	rf.AfterContent = content
	rf.AddedLines = lineCount
	rf.UnifiedDiff = synthesizeAddedUnifiedDiff(relPath, content, lineCount)
	return rf, nil
}

func synthesizeAddedUnifiedDiff(relPath, content string, lineCount int) string {
	if lineCount == 0 {
		return ""
	}
	var b strings.Builder
	fmt.Fprintf(&b, "--- /dev/null\n+++ b/%s\n@@ -0,0 +1,%d @@\n", relPath, lineCount)
	trimmed := strings.TrimSuffix(content, "\n")
	for line := range strings.SplitSeq(trimmed, "\n") {
		b.WriteByte('+')
		b.WriteString(line)
		b.WriteByte('\n')
	}
	if !strings.HasSuffix(content, "\n") {
		b.WriteString(`\ No newline at end of file` + "\n")
	}
	return b.String()
}

func collectContextReviewFiles(repoRoot string, rawPaths []string, seen map[string]struct{}) ([]store.ReviewFileInput, error) {
	if len(rawPaths) == 0 {
		return nil, nil
	}
	cleanRepo, err := filepath.EvalSymlinks(repoRoot)
	if err != nil {
		cleanRepo = filepath.Clean(repoRoot)
	}

	var out []store.ReviewFileInput
	for _, raw := range rawPaths {
		trimmed := strings.TrimSpace(raw)
		if trimmed == "" {
			continue
		}
		if filepath.IsAbs(trimmed) || strings.ContainsRune(trimmed, '\\') {
			return nil, fmt.Errorf("context file %q must be a relative path inside the repository", raw)
		}
		joined := filepath.Join(cleanRepo, filepath.FromSlash(trimmed))
		rel, ok := relWithinRoot(cleanRepo, joined)
		if !ok {
			return nil, fmt.Errorf("context file %q escapes repository root", raw)
		}

		resolved, err := filepath.EvalSymlinks(joined)
		if err != nil {
			return nil, fmt.Errorf("context file %q: %w", raw, err)
		}
		if _, ok := relWithinRoot(cleanRepo, resolved); !ok {
			return nil, fmt.Errorf("context file %q resolves outside repository root", raw)
		}

		info, err := os.Stat(resolved)
		if err != nil {
			return nil, fmt.Errorf("context file %q: %w", raw, err)
		}
		if info.IsDir() {
			return nil, fmt.Errorf("context path %q is a directory", raw)
		}

		repoRel := filepath.ToSlash(rel)
		if _, dup := seen[repoRel]; dup {
			continue
		}
		seen[repoRel] = struct{}{}

		rf := store.ReviewFileInput{
			Path:       repoRel,
			ChangeType: store.FileChangeContext,
			Language:   inferLanguageFromPath(repoRel),
		}
		if info.Size() > maxReviewFileBytes {
			rf.OmittedReason = "too_large"
			out = append(out, rf)
			continue
		}

		rawBytes, err := os.ReadFile(resolved)
		if err != nil {
			return nil, fmt.Errorf("read context file %q: %w", raw, err)
		}
		if isBinaryData(rawBytes) {
			rf.OmittedReason = "binary"
			out = append(out, rf)
			continue
		}
		rf.AfterContent = string(rawBytes)
		out = append(out, rf)
	}
	return out, nil
}

func relWithinRoot(root, target string) (string, bool) {
	rel, err := filepath.Rel(root, target)
	if err != nil || rel == "." || rel == ".." || strings.HasPrefix(rel, ".."+string(filepath.Separator)) {
		return "", false
	}
	return rel, true
}

func checkLocalSnapshotSecrets(files []store.ReviewFileInput) error {
	for i := range files {
		f := &files[i]
		if f.OmittedReason != "" {
			continue
		}
		for _, part := range []struct {
			label string
			text  string
		}{
			{label: f.Path + " (after)", text: f.AfterContent},
			{label: f.Path + " (before)", text: f.BeforeContent},
		} {
			if part.text == "" {
				continue
			}
			findings := secrets.Scan(part.text)
			if len(findings) == 0 {
				continue
			}
			for j := range findings {
				findings[j].Rule = part.label + ":" + findings[j].Rule
			}
			return &secrets.FindingsError{Findings: findings}
		}
	}
	return nil
}

func normalizeGitBlobSHA(raw string) string {
	clean := strings.TrimSpace(raw)
	if clean == "" || strings.Trim(clean, "0") == "" {
		return ""
	}
	return clean
}

func hashWorkingTreeEntry(ctx context.Context, repoRoot, relPath string) string {
	fullPath := filepath.Join(repoRoot, filepath.FromSlash(relPath))
	info, err := os.Lstat(fullPath)
	if err != nil || info.IsDir() {
		return ""
	}
	if info.Mode()&os.ModeSymlink != 0 {
		target, err := os.Readlink(fullPath)
		if err != nil {
			return ""
		}
		var stdout bytes.Buffer
		cmd := exec.CommandContext(ctx, "git", "-C", repoRoot, "hash-object", "--stdin")
		cmd.Stdin = strings.NewReader(target)
		cmd.Stdout = &stdout
		if err := cmd.Run(); err != nil {
			return ""
		}
		return normalizeGitBlobSHA(stdout.String())
	}
	out, err := runGitTrimmed(ctx, repoRoot, "hash-object", "--", relPath)
	if err != nil {
		return ""
	}
	return normalizeGitBlobSHA(out)
}

func parseGitRaw(raw []byte) ([]gitDiffEntry, error) {
	tokens := parseGitNullList(raw)
	entries := make([]gitDiffEntry, 0, len(tokens)/2)

	for i := 0; i < len(tokens); {
		meta := tokens[i]
		i++
		if meta == "" {
			continue
		}
		trimmed, ok := strings.CutPrefix(meta, ":")
		if !ok {
			return nil, fmt.Errorf("unexpected git diff --raw metadata token %q", meta)
		}
		fields := strings.Fields(trimmed)
		if len(fields) != 5 || fields[4] == "" {
			return nil, fmt.Errorf("invalid git diff --raw metadata token %q", meta)
		}
		beforeSHA := normalizeGitBlobSHA(fields[2])
		afterSHA := normalizeGitBlobSHA(fields[3])
		status := fields[4]

		switch status[0] {
		case 'R', 'C':
			if i+1 >= len(tokens) {
				return nil, fmt.Errorf("unexpected end of git diff --raw output at %q", status)
			}
			oldPath, newPath := tokens[i], tokens[i+1]
			i += 2
			ct := store.FileChangeRenamed
			if status[0] == 'C' {
				ct = store.FileChangeAdded
			}
			entries = append(entries, gitDiffEntry{
				Path:       newPath,
				OldPath:    oldPath,
				ChangeType: ct,
				BeforeSHA:  beforeSHA,
				AfterSHA:   afterSHA,
			})
		case 'A':
			if i >= len(tokens) {
				return nil, errors.New("unexpected end of git diff --raw output after A")
			}
			entries = append(entries, gitDiffEntry{
				Path:       tokens[i],
				ChangeType: store.FileChangeAdded,
				BeforeSHA:  beforeSHA,
				AfterSHA:   afterSHA,
			})
			i++
		case 'D':
			if i >= len(tokens) {
				return nil, errors.New("unexpected end of git diff --raw output after D")
			}
			entries = append(entries, gitDiffEntry{
				Path:       tokens[i],
				ChangeType: store.FileChangeDeleted,
				BeforeSHA:  beforeSHA,
				AfterSHA:   afterSHA,
			})
			i++
		default:
			if i >= len(tokens) {
				return nil, fmt.Errorf("unexpected end of git diff --raw output after %q", status)
			}
			entries = append(entries, gitDiffEntry{
				Path:       tokens[i],
				ChangeType: store.FileChangeModified,
				BeforeSHA:  beforeSHA,
				AfterSHA:   afterSHA,
			})
			i++
		}
	}
	return entries, nil
}

func parseGitNumstat(raw []byte) map[string]gitNumstatEntry {
	tokens := parseGitNullList(raw)
	out := make(map[string]gitNumstatEntry, len(tokens))

	for i := 0; i < len(tokens); {
		tok := tokens[i]
		i++
		addedRaw, rest, ok := strings.Cut(tok, "\t")
		if !ok {
			continue
		}
		deletedRaw, filePath, ok := strings.Cut(rest, "\t")
		if !ok {
			continue
		}
		if filePath == "" {
			// In git diff --numstat -z, renames emit "<add>\t<del>\t\x00<old>\x00<new>\x00".
			if i+1 >= len(tokens) {
				break
			}
			filePath = tokens[i+1]
			i += 2
		}

		entry := gitNumstatEntry{}
		if addedRaw == "-" || deletedRaw == "-" {
			entry.Binary = true
		} else {
			entry.Added, _ = strconv.Atoi(addedRaw)
			entry.Deleted, _ = strconv.Atoi(deletedRaw)
		}
		out[filePath] = entry
	}
	return out
}

func parseGitNullList(raw []byte) []string {
	if len(raw) == 0 {
		return nil
	}
	parts := bytes.Split(bytes.TrimSuffix(raw, []byte{0}), []byte{0})
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		if len(p) == 0 && len(parts) == 1 {
			continue
		}
		out = append(out, string(p))
	}
	return out
}

func isLockfile(repoPath string) bool {
	_, ok := reviewLockfiles[path.Base(repoPath)]
	return ok
}

func isBinaryData(data []byte) bool {
	if len(data) == 0 {
		return false
	}
	return bytes.IndexByte(data, 0) >= 0 || !utf8.Valid(data)
}

func inferLanguageFromPath(repoPath string) string {
	base := strings.ToLower(path.Base(repoPath))
	if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") {
		return "docker"
	}
	switch strings.ToLower(path.Ext(base)) {
	case ".go":
		return "go"
	case ".rs":
		return "rust"
	case ".c", ".h":
		return "c"
	case ".cc", ".cpp", ".cxx", ".hpp":
		return "cpp"
	case ".php":
		return "php"
	case ".ts", ".tsx":
		return "typescript"
	case ".js", ".jsx", ".mjs", ".cjs":
		return "javascript"
	case ".sql":
		return "sql"
	case ".yaml", ".yml":
		return "yaml"
	case ".json":
		return "json"
	case ".md":
		return "markdown"
	case ".sh", ".bash", ".zsh", ".fish":
		return "shell"
	case ".toml":
		return "toml"
	case ".html", ".htm":
		return "html"
	case ".css":
		return "css"
	case ".swift":
		return "swift"
	case ".py":
		return "python"
	default:
		return ""
	}
}

func runGitTrimmed(ctx context.Context, dir string, args ...string) (string, error) {
	out, err := runGitBytes(ctx, dir, args...)
	if err != nil {
		return "", err
	}
	return strings.TrimSpace(string(out)), nil
}

func runGitBytes(ctx context.Context, dir string, args ...string) ([]byte, error) {
	var stdout, stderr bytes.Buffer
	fullArgs := append([]string{"-C", dir}, args...)
	cmd := exec.CommandContext(ctx, "git", fullArgs...)
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		msg := strings.TrimSpace(stderr.String())
		if msg == "" {
			return nil, err
		}
		return nil, fmt.Errorf("%w: %s", err, msg)
	}
	return stdout.Bytes(), nil
}
