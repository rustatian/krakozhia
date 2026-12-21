package review

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

type skillsSyncSummary struct {
	Created   int      `json:"created"`
	Updated   int      `json:"updated"`
	Unchanged int      `json:"unchanged"`
	Deleted   int      `json:"deleted"`
	DryRun    bool     `json:"dry_run,omitzero"`
	Skills    []string `json:"skills"`
}

type localSkillPackage struct {
	name  string
	files []store.ReviewSkillFileInput
}

// NewSkillsCmd builds the "skills" CLI command group for managing DB-backed review skills.
func NewSkillsCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "skills",
		GroupID: clibase.GroupWriting,
		Short:   "Sync and manage database-backed code review skills",
		Long: `Upload, list, inspect, and delete multi-file review skills stored in PostgreSQL (review_skills and review_skill_files).
Synced skills validate SKILL.md YAML frontmatter, preserve per-skill overlay_md and scope metadata across file syncs, and materialize into review workers via a content-hash cache.`,
		Example: `  krakozhia skills sync rust-review unsafe-checker code-security
  krakozhia skills list --project krakozhia --include-general --languages go --include-agnostic
  krakozhia skills show rust-review
  krakozhia skills delete rust-review`,
		RunE: clibase.RunCommandGroup,
	}

	cmd.AddCommand(
		newSkillsSyncCmd(env),
		newSkillsListCmd(env),
		newSkillsShowCmd(env),
		newSkillsDeleteCmd(env),
	)
	return cmd
}

func defaultSkillsSourceDir() (string, error) {
	home, err := os.UserHomeDir()
	if err != nil || strings.TrimSpace(home) == "" {
		return "", errors.New("could not resolve home directory; pass --from")
	}
	return filepath.Join(home, ".agents", "skills"), nil
}

func newSkillsSyncCmd(env *clibase.Env) *cobra.Command {
	var (
		fromDir         string
		onlyRaw         string
		project         string
		languagesRaw    string
		pathPatternsRaw []string
		lensesRaw       []string
		overlayPath     string
		enabled         bool
		prune           bool
		dryRun          bool
		jsonOut         bool
	)

	cmd := &cobra.Command{
		Use:   "sync [skill-names...]",
		Short: "Validate and upload review skills from local directories",
		Long: `Scan a local skills root (or a single skill directory containing SKILL.md), validate each SKILL.md frontmatter locally, reject nested symlinks, and upsert changed skills into krakozhia.
Existing project, languages, path_patterns, lenses, overlay_md, and enabled values are preserved unless the matching flag is explicitly set.`,
		Example: `  krakozhia skills sync --only rust-review,use-modern-go --dry-run
  krakozhia skills sync --from ~/.agents/skills/rust-review --languages rust --overlay rust-overlay.md`,
		RunE: func(c *cobra.Command, args []string) error {
			onlyChanged := c.Flags().Changed("only")
			requested, explicitSelection, err := parseRequestedSkillNames(args, onlyRaw, onlyChanged)
			if err != nil {
				return err
			}

			projectSet := c.Flags().Changed("project")
			langsSet := c.Flags().Changed("languages")
			pathsSet := c.Flags().Changed("path-pattern")
			lensesSet := c.Flags().Changed("lens")
			overlaySet := c.Flags().Changed("overlay")
			enabledSet := c.Flags().Changed("enabled")
			if prune && (explicitSelection || projectSet || langsSet || pathsSet || lensesSet || overlaySet || enabledSet) {
				return errors.New("--prune requires an unscoped full root sync and cannot be combined with skill names, --only, --project, --languages, --path-pattern, --lens, --overlay, or --enabled")
			}

			srcDir := strings.TrimSpace(fromDir)
			if srcDir == "" {
				srcDir, err = defaultSkillsSourceDir()
				if err != nil {
					return err
				}
			}
			pkgs, singleSkillMode, err := discoverLocalSkillPackages(srcDir, requested)
			if err != nil {
				return err
			}
			if prune && (singleSkillMode || len(pkgs) == 0) {
				return errors.New("--prune requires a skills root directory containing at least 1 local skill")
			}

			var meta store.UpsertReviewSkillInput
			if projectSet {
				normProject, normErr := store.NormalizeLearningProject(project)
				if normErr != nil {
					return normErr
				}
				meta.Project = new(normProject)
			}
			if langsSet {
				normLangs, parseErr := store.ParseLearningLanguages(languagesRaw)
				if parseErr != nil {
					return parseErr
				}
				meta.Languages = &normLangs
			}
			if pathsSet {
				parsedPaths, parseErr := parseSkillScopeFlag(pathPatternsRaw, "--path-pattern")
				if parseErr != nil {
					return parseErr
				}
				normPaths, normErr := store.NormalizeReviewSkillPathPatterns(parsedPaths)
				if normErr != nil {
					return normErr
				}
				meta.PathPatterns = &normPaths
			}
			if lensesSet {
				parsedLenses, parseErr := parseSkillScopeFlag(lensesRaw, "--lens")
				if parseErr != nil {
					return parseErr
				}
				normLenses, normErr := store.NormalizeReviewSkillLenses(parsedLenses)
				if normErr != nil {
					return normErr
				}
				meta.Lenses = &normLenses
			}
			if overlaySet {
				if len(pkgs) != 1 {
					return fmt.Errorf("--overlay requires exactly 1 selected skill (matched %d)", len(pkgs))
				}
				overlayMD := ""
				if trimmedOverlayPath := strings.TrimSpace(overlayPath); trimmedOverlayPath != "" {
					rawOverlay, readErr := os.ReadFile(trimmedOverlayPath)
					if readErr != nil {
						return fmt.Errorf("read --overlay: %w", readErr)
					}
					overlayMD = strings.TrimSpace(string(rawOverlay))
					if len(overlayMD) > store.MaxReviewSkillOverlayBytes {
						return fmt.Errorf("overlay exceeds %d bytes", store.MaxReviewSkillOverlayBytes)
					}
				}
				meta.OverlayMD = new(overlayMD)
			}
			if enabledSet {
				meta.Enabled = new(enabled)
			}

			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()

			summary, err := syncLocalSkills(c.Context(), client, pkgs, syncOptions{
				meta:   meta,
				prune:  prune,
				dryRun: dryRun,
			})
			if err != nil {
				return err
			}
			if jsonOut {
				return writeJSON(env.Stdout, summary)
			}
			prefix := ""
			if dryRun {
				prefix = "[dry-run] "
			}
			_, _ = fmt.Fprintf(env.Stdout, "%sskills sync complete: created=%d updated=%d unchanged=%d deleted=%d\n",
				prefix, summary.Created, summary.Updated, summary.Unchanged, summary.Deleted)
			return nil
		},
	}

	cmd.Flags().StringVar(&fromDir, "from", "", "Skills root directory or single skill directory (default ~/.agents/skills)")
	cmd.Flags().StringVar(&onlyRaw, "only", "", "Comma-separated subset of skill names to sync")
	cmd.Flags().StringVar(&project, "project", "", "Optional project scope (empty or general means all projects)")
	cmd.Flags().StringVar(&languagesRaw, "languages", "", "Optional comma-separated language scopes (empty clears languages when set)")
	cmd.Flags().StringArrayVar(&pathPatternsRaw, "path-pattern", nil, "Optional repeatable **-aware glob pattern or comma-separated list (single empty value clears path_patterns)")
	cmd.Flags().StringArrayVar(&lensesRaw, "lens", nil, "Optional repeatable specialist lens name or comma-separated list (single empty value clears lenses)")
	cmd.Flags().StringVar(&overlayPath, "overlay", "", "Optional Markdown file stored as overlay_md (empty clears overlay_md; allowed only when syncing 1 skill)")
	cmd.Flags().BoolVar(&enabled, "enabled", true, "Set whether synced skills are enabled")
	cmd.Flags().BoolVar(&prune, "prune", false, "Delete remote skills absent from --from (full root sync only)")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "Validate and report planned changes without writing to the server")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print sync summary as JSON")
	return cmd
}

func parseSkillScopeFlag(raw []string, flagName string) ([]string, error) {
	if len(raw) == 1 && strings.TrimSpace(raw[0]) == "" {
		return []string{}, nil
	}
	out := make([]string, 0, len(raw))
	for _, entry := range raw {
		parts := store.ParseReviewSkillStringList(entry)
		if len(parts) == 0 {
			return nil, fmt.Errorf("%s cannot mix empty values with scope entries", flagName)
		}
		out = append(out, parts...)
	}
	return out, nil
}

type skillsSyncClient interface {
	ListReviewSkills(ctx context.Context, filter store.ReviewSkillFilter) ([]store.ReviewSkill, error)
	ListProjectAliases(ctx context.Context) ([]store.ProjectAlias, error)
	UpsertReviewSkill(ctx context.Context, in *store.UpsertReviewSkillInput) (store.ReviewSkill, error)
	DeleteReviewSkill(ctx context.Context, name string) (bool, error)
}

type syncOptions struct {
	meta   store.UpsertReviewSkillInput
	prune  bool
	dryRun bool
}

func resolveProjectAliasWithClient(ctx context.Context, client skillsSyncClient, raw string) (string, error) {
	if raw == "" {
		return "", nil
	}
	aliases, err := client.ListProjectAliases(ctx)
	if err != nil {
		return "", fmt.Errorf("list project aliases: %w", err)
	}
	for i := range aliases {
		if aliases[i].Alias == raw {
			return aliases[i].Canonical, nil
		}
	}
	return raw, nil
}

func syncLocalSkills(ctx context.Context, client skillsSyncClient, pkgs []localSkillPackage, opts syncOptions) (skillsSyncSummary, error) {
	wantProject := ""
	if opts.meta.Project != nil {
		var err error
		wantProject, err = resolveProjectAliasWithClient(ctx, client, *opts.meta.Project)
		if err != nil {
			return skillsSyncSummary{}, err
		}
	}
	existingList, err := client.ListReviewSkills(ctx, store.ReviewSkillFilter{IncludeDisabled: true})
	if err != nil {
		return skillsSyncSummary{}, err
	}
	existingByName := make(map[string]store.ReviewSkill, len(existingList))
	for i := range existingList {
		existingByName[existingList[i].Name] = existingList[i]
	}

	summary := skillsSyncSummary{
		DryRun: opts.dryRun,
		Skills: make([]string, 0, len(pkgs)),
	}
	localNames := make(map[string]struct{}, len(pkgs))
	for i := range pkgs {
		pkg := &pkgs[i]
		localNames[pkg.name] = struct{}{}
		summary.Skills = append(summary.Skills, pkg.name)

		existing, exists := existingByName[pkg.name]
		effectiveOverlay := ""
		if opts.meta.OverlayMD != nil {
			effectiveOverlay = *opts.meta.OverlayMD
		} else if exists {
			effectiveOverlay = existing.OverlayMD
		}
		metaChanged := exists && ((opts.meta.Project != nil && wantProject != existing.Project) ||
			(opts.meta.Languages != nil && !slices.Equal(*opts.meta.Languages, existing.Languages)) ||
			(opts.meta.PathPatterns != nil && !slices.Equal(*opts.meta.PathPatterns, existing.PathPatterns)) ||
			(opts.meta.Lenses != nil && !slices.Equal(*opts.meta.Lenses, existing.Lenses)) ||
			(opts.meta.Enabled != nil && *opts.meta.Enabled != existing.Enabled))
		localHash := store.ComputeReviewSkillInputHash(pkg.files, effectiveOverlay)
		if exists && localHash == existing.ContentHash && !metaChanged {
			summary.Unchanged++
			continue
		}

		if exists {
			summary.Updated++
		} else {
			summary.Created++
		}
		if opts.dryRun {
			continue
		}

		in := opts.meta
		in.Name = pkg.name
		in.Files = pkg.files
		if _, err := client.UpsertReviewSkill(ctx, &in); err != nil {
			return skillsSyncSummary{}, fmt.Errorf("sync skill %q: %w", pkg.name, err)
		}
	}

	if opts.prune {
		for i := range existingList {
			remote := &existingList[i]
			if _, keep := localNames[remote.Name]; keep {
				continue
			}
			summary.Deleted++
			if opts.dryRun {
				continue
			}
			if _, err := client.DeleteReviewSkill(ctx, remote.Name); err != nil {
				return skillsSyncSummary{}, fmt.Errorf("prune skill %q: %w", remote.Name, err)
			}
		}
	}
	return summary, nil
}

func parseRequestedSkillNames(args []string, onlyRaw string, onlyChanged bool) ([]string, bool, error) {
	seen := make(map[string]struct{})
	var out []string
	add := func(raw string) error {
		trimmed := strings.TrimSpace(raw)
		if trimmed == "" {
			return nil
		}
		norm, err := store.NormalizeReviewSkillName(trimmed)
		if err != nil {
			return err
		}
		if _, dup := seen[norm]; dup {
			return nil
		}
		seen[norm] = struct{}{}
		out = append(out, norm)
		return nil
	}
	for _, arg := range args {
		if err := add(arg); err != nil {
			return nil, true, err
		}
	}
	for item := range strings.SplitSeq(onlyRaw, ",") {
		if err := add(item); err != nil {
			return nil, true, err
		}
	}
	explicit := len(args) > 0 || onlyChanged
	if explicit && len(out) == 0 {
		return nil, true, errors.New("skill selection cannot be empty; omit --only and positional arguments to sync all skills")
	}
	slices.Sort(out)
	return out, explicit, nil
}

func discoverLocalSkillPackages(rawFrom string, requested []string) ([]localSkillPackage, bool, error) {
	absFrom, err := filepath.Abs(rawFrom)
	if err != nil {
		return nil, false, err
	}
	info, err := os.Stat(absFrom)
	if err != nil || !info.IsDir() {
		return nil, false, fmt.Errorf("skills path %q is not a readable directory", rawFrom)
	}

	singleSkillFile := filepath.Join(absFrom, store.ReviewSkillMainFile)
	skillInfo, skillStatErr := os.Stat(singleSkillFile)
	switch {
	case skillStatErr == nil:
		if skillInfo.IsDir() {
			return nil, false, fmt.Errorf("%s at %q is a directory, want regular file", store.ReviewSkillMainFile, singleSkillFile)
		}
		name, err := store.NormalizeReviewSkillName(filepath.Base(absFrom))
		if err != nil {
			return nil, false, err
		}
		if len(requested) > 0 && (len(requested) != 1 || requested[0] != name) {
			return nil, false, fmt.Errorf("single skill directory %q does not match requested skills %v", name, requested)
		}
		walkDir, err := filepath.EvalSymlinks(absFrom)
		if err != nil {
			return nil, false, fmt.Errorf("resolve skill directory %q: %w", absFrom, err)
		}
		pkg, err := loadLocalSkillPackage(name, walkDir)
		if err != nil {
			return nil, false, err
		}
		return []localSkillPackage{pkg}, true, nil
	case errors.Is(skillStatErr, os.ErrNotExist):
	default:
		return nil, false, fmt.Errorf("stat %s: %w", singleSkillFile, skillStatErr)
	}

	entries, err := os.ReadDir(absFrom)
	if err != nil {
		return nil, false, err
	}
	foundDirs := make(map[string]string, len(entries))
	for _, de := range entries {
		dirName := de.Name()
		if strings.HasPrefix(dirName, ".") || strings.EqualFold(dirName, "krakozhia") {
			continue
		}
		entryPath := filepath.Join(absFrom, dirName)
		linfo, lerr := os.Lstat(entryPath)
		if lerr != nil {
			return nil, false, fmt.Errorf("lstat %q: %w", entryPath, lerr)
		}
		resolved := entryPath
		if linfo.Mode()&os.ModeSymlink != 0 {
			resolved, err = filepath.EvalSymlinks(entryPath)
			if err != nil {
				return nil, false, fmt.Errorf("resolve skill symlink %q: %w", entryPath, err)
			}
		}
		entryInfo, statErr := os.Stat(resolved)
		if statErr != nil {
			return nil, false, fmt.Errorf("stat skill directory %q: %w", resolved, statErr)
		}
		if !entryInfo.IsDir() {
			continue
		}
		entrySkillFile := filepath.Join(resolved, store.ReviewSkillMainFile)
		entrySkillInfo, entrySkillErr := os.Stat(entrySkillFile)
		if errors.Is(entrySkillErr, os.ErrNotExist) {
			continue
		}
		if entrySkillErr != nil {
			return nil, false, fmt.Errorf("stat %s: %w", entrySkillFile, entrySkillErr)
		}
		if entrySkillInfo.IsDir() {
			return nil, false, fmt.Errorf("%s at %q is a directory, want regular file", store.ReviewSkillMainFile, entrySkillFile)
		}
		norm, normErr := store.NormalizeReviewSkillName(dirName)
		if normErr != nil {
			return nil, false, fmt.Errorf("invalid skill directory %q: %w", dirName, normErr)
		}
		if prev, dup := foundDirs[norm]; dup {
			return nil, false, fmt.Errorf("duplicate skill name %q: %q collides with %q", norm, resolved, prev)
		}
		foundDirs[norm] = resolved
	}

	names := requested
	if len(names) == 0 {
		names = slices.Sorted(maps.Keys(foundDirs))
	}
	pkgs := make([]localSkillPackage, 0, len(names))
	for _, name := range names {
		dir, ok := foundDirs[name]
		if !ok {
			return nil, false, fmt.Errorf("skill %q with %s not found under %s", name, store.ReviewSkillMainFile, absFrom)
		}
		pkg, err := loadLocalSkillPackage(name, dir)
		if err != nil {
			return nil, false, err
		}
		pkgs = append(pkgs, pkg)
	}
	return pkgs, false, nil
}

func loadLocalSkillPackage(name, skillDir string) (localSkillPackage, error) {
	var (
		files      []store.ReviewSkillFileInput
		totalBytes int64
		skillMD    []byte
		hasSkillMD bool
	)
	err := filepath.WalkDir(skillDir, func(path string, d fs.DirEntry, walkErr error) error {
		if walkErr != nil {
			return walkErr
		}
		if path == skillDir {
			return nil
		}
		relFS, err := filepath.Rel(skillDir, path)
		if err != nil {
			return err
		}
		relSlash := filepath.ToSlash(relFS)
		base := d.Name()
		if d.IsDir() {
			if base == ".git" || relSlash == ".github" {
				return filepath.SkipDir
			}
			return nil
		}
		if d.Type()&os.ModeSymlink != 0 {
			return fmt.Errorf("skill %q contains nested symlink %q", name, relSlash)
		}
		if !d.Type().IsRegular() {
			return fmt.Errorf("skill %q contains non-regular file %q", name, relSlash)
		}
		if base == ".DS_Store" || base == "Thumbs.db" || relSlash == "CHANGELOG.md" {
			return nil
		}
		switch strings.ToLower(filepath.Ext(base)) {
		case ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico":
			return nil
		}
		info, err := d.Info()
		if err != nil {
			return err
		}
		if info.Size() > store.MaxReviewSkillFileBytes {
			return fmt.Errorf("skill %q file %q exceeds %d bytes", name, relSlash, store.MaxReviewSkillFileBytes)
		}
		totalBytes += info.Size()
		if totalBytes > store.MaxReviewSkillTotalBytes {
			return fmt.Errorf("skill %q exceeds total size limit of %d bytes", name, store.MaxReviewSkillTotalBytes)
		}
		if len(files) >= store.MaxReviewSkillFiles {
			return fmt.Errorf("skill %q exceeds maximum of %d files", name, store.MaxReviewSkillFiles)
		}
		data, err := os.ReadFile(path) //nolint:gosec // path is discovered under the operator-supplied skill directory with nested symlinks rejected.
		if err != nil {
			return err
		}
		if relSlash == store.ReviewSkillMainFile {
			skillMD = data
			hasSkillMD = true
		}
		files = append(files, store.ReviewSkillFileInput{
			RelPath:    relSlash,
			Content:    data,
			Executable: info.Mode()&0o111 != 0,
		})
		return nil
	})
	if err != nil {
		return localSkillPackage{}, err
	}
	if !hasSkillMD {
		return localSkillPackage{}, fmt.Errorf("skill %q missing %s", name, store.ReviewSkillMainFile)
	}
	if _, err := store.ValidateSkillFrontmatter(name, skillMD); err != nil {
		return localSkillPackage{}, err
	}
	return localSkillPackage{name: name, files: files}, nil
}

func newSkillsListCmd(env *clibase.Env) *cobra.Command {
	var (
		project         string
		includeGeneral  bool
		languagesRaw    string
		lens            string
		includeAgnostic bool
		includeDisabled bool
		jsonOut         bool
	)
	cmd := &cobra.Command{
		Use:   "list",
		Short: "List database-backed review skills",
		Args:  clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			var (
				langs        []string
				agnosticOnly bool
				err          error
			)
			if strings.EqualFold(strings.TrimSpace(languagesRaw), "none") {
				agnosticOnly = true
			} else {
				langs, err = store.ParseLearningLanguages(languagesRaw)
				if err != nil {
					return err
				}
			}
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()

			skills, err := client.ListReviewSkills(c.Context(), store.ReviewSkillFilter{
				Project:                 strings.TrimSpace(project),
				IncludeGeneral:          includeGeneral,
				Languages:               langs,
				IncludeLanguageAgnostic: includeAgnostic,
				LanguageAgnosticOnly:    agnosticOnly,
				Lens:                    strings.TrimSpace(lens),
				IncludeDisabled:         includeDisabled,
			})
			if err != nil {
				return err
			}
			if jsonOut {
				return writeJSON(env.Stdout, skills)
			}
			if len(skills) == 0 {
				_, _ = fmt.Fprintln(env.Stdout, "no review skills found")
				return nil
			}
			for i := range skills {
				sk := &skills[i]
				scope := cmp.Or(sk.Project, "general")
				langLabel := "any"
				if len(sk.Languages) > 0 {
					langLabel = strings.Join(sk.Languages, ",")
				}
				state := "enabled"
				if !sk.Enabled {
					state = "disabled"
				}
				var extra string
				if len(sk.PathPatterns) > 0 {
					extra += "\tpaths=" + strings.Join(sk.PathPatterns, ",")
				}
				if len(sk.Lenses) > 0 {
					extra += "\tlenses=" + strings.Join(sk.Lenses, ",")
				}
				_, _ = fmt.Fprintf(env.Stdout, "%s\t%s\tproject=%s\tlangs=%s%s\tfiles=%d\thash=%s\n",
					sk.Name, state, scope, langLabel, extra, sk.FileCount, sk.ContentHash[:min(12, len(sk.ContentHash))])
			}
			return nil
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter by project")
	cmd.Flags().BoolVar(&includeGeneral, "include-general", false, "Include general skills alongside --project")
	cmd.Flags().StringVar(&languagesRaw, "languages", "", "Filter by comma-separated languages (or none for language-agnostic skills)")
	cmd.Flags().StringVar(&lens, "lens", "", "Filter by specialist lens name")
	cmd.Flags().BoolVar(&includeAgnostic, "include-agnostic", false, "Include language-agnostic skills alongside --languages")
	cmd.Flags().BoolVar(&includeDisabled, "include-disabled", false, "Include disabled skills")
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print skills as JSON")
	return cmd
}

func newSkillsShowCmd(env *clibase.Env) *cobra.Command {
	var jsonOut bool
	cmd := &cobra.Command{
		Use:   "show <name>",
		Short: "Show metadata and files for one review skill",
		Args:  clibase.ExactArgsUsage(1),
		RunE: func(c *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()

			detail, err := client.GetReviewSkill(c.Context(), args[0])
			if err != nil {
				return err
			}
			if jsonOut {
				return writeJSON(env.Stdout, detail)
			}
			sk := &detail.Skill
			_, _ = fmt.Fprintf(env.Stdout, "name: %s\ndescription: %s\nproject: %s\nlanguages: %s\npath_patterns: %s\nlenses: %s\nenabled: %t\ncontent_hash: %s\nfiles: %d (%d bytes)\n",
				sk.Name, sk.Description, cmp.Or(sk.Project, "general"), cmp.Or(strings.Join(sk.Languages, ","), "any"),
				cmp.Or(strings.Join(sk.PathPatterns, ","), "any"), cmp.Or(strings.Join(sk.Lenses, ","), "any"),
				sk.Enabled, sk.ContentHash, sk.FileCount, sk.TotalBytes)
			if sk.OverlayMD != "" {
				_, _ = fmt.Fprintf(env.Stdout, "\n--- overlay_md ---\n%s\n", sk.OverlayMD)
			}
			_, _ = fmt.Fprintln(env.Stdout, "\n--- files ---")
			for i := range detail.Files {
				f := &detail.Files[i]
				execTag := ""
				if f.Executable {
					execTag = " (exec)"
				}
				_, _ = fmt.Fprintf(env.Stdout, "  %s%s (%d bytes, sha256=%s)\n", f.RelPath, execTag, len(f.Content), f.SHA256[:min(12, len(f.SHA256))])
			}
			return nil
		},
	}
	cmd.Flags().BoolVar(&jsonOut, "json", false, "Print full skill detail as JSON")
	return cmd
}

func newSkillsDeleteCmd(env *clibase.Env) *cobra.Command {
	return &cobra.Command{
		Use:   "delete <name>",
		Short: "Delete one database-backed review skill",
		Args:  clibase.ExactArgsUsage(1),
		RunE: func(c *cobra.Command, args []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()

			deleted, err := client.DeleteReviewSkill(c.Context(), args[0])
			if err != nil {
				return err
			}
			if !deleted {
				_, _ = fmt.Fprintf(env.Stdout, "review skill %q not found\n", args[0])
				return nil
			}
			_, _ = fmt.Fprintf(env.Stdout, "deleted review skill %q\n", args[0])
			return nil
		},
	}
}

func writeJSON(w io.Writer, v any) error {
	raw, err := json.Marshal(v, json.Deterministic(true))
	if err != nil {
		return err
	}
	_, err = fmt.Fprintf(w, "%s\n", raw)
	return err
}
