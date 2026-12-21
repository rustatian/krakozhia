package review

import (
	"context"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

type fakeSkillsSyncClient struct {
	remote  map[string]store.ReviewSkill
	aliases []store.ProjectAlias
	upserts []*store.UpsertReviewSkillInput
	deletes []string
}

func (f *fakeSkillsSyncClient) ListReviewSkills(context.Context, store.ReviewSkillFilter) ([]store.ReviewSkill, error) {
	out := make([]store.ReviewSkill, 0, len(f.remote))
	for _, sk := range f.remote {
		out = append(out, sk)
	}
	return out, nil
}

func (f *fakeSkillsSyncClient) ListProjectAliases(context.Context) ([]store.ProjectAlias, error) {
	return slices.Clone(f.aliases), nil
}

func (f *fakeSkillsSyncClient) UpsertReviewSkill(_ context.Context, in *store.UpsertReviewSkillInput) (store.ReviewSkill, error) {
	cp := *in
	f.upserts = append(f.upserts, &cp)
	prev, exists := f.remote[in.Name]
	sk := store.ReviewSkill{
		Name:      in.Name,
		Languages: []string{},
		Enabled:   true,
	}
	if exists {
		sk = prev
	}
	if in.Project != nil {
		proj := *in.Project
		for i := range f.aliases {
			if f.aliases[i].Alias == proj {
				proj = f.aliases[i].Canonical
				break
			}
		}
		sk.Project = proj
	}
	if in.Languages != nil {
		sk.Languages = slices.Clone(*in.Languages)
		if sk.Languages == nil {
			sk.Languages = []string{}
		}
	}
	if in.PathPatterns != nil {
		sk.PathPatterns = slices.Clone(*in.PathPatterns)
		if sk.PathPatterns == nil {
			sk.PathPatterns = []string{}
		}
	}
	if in.Lenses != nil {
		sk.Lenses = slices.Clone(*in.Lenses)
		if sk.Lenses == nil {
			sk.Lenses = []string{}
		}
	}
	if in.OverlayMD != nil {
		sk.OverlayMD = *in.OverlayMD
	}
	if in.Enabled != nil {
		sk.Enabled = *in.Enabled
	}
	sk.ContentHash = store.ComputeReviewSkillInputHash(in.Files, sk.OverlayMD)
	f.remote[in.Name] = sk
	return sk, nil
}

func (f *fakeSkillsSyncClient) DeleteReviewSkill(_ context.Context, name string) (bool, error) {
	f.deletes = append(f.deletes, name)
	_, ok := f.remote[name]
	delete(f.remote, name)
	return ok, nil
}

func writeTestSkillFile(t *testing.T, root, rel, content string, mode os.FileMode) string {
	t.Helper()
	p := filepath.Join(root, filepath.FromSlash(rel))
	if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
		t.Fatalf("mkdir %s: %v", p, err)
	}
	if err := os.WriteFile(p, []byte(content), mode); err != nil {
		t.Fatalf("write %s: %v", p, err)
	}
	return p
}

func TestDiscoverLocalSkillPackagesValidation(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	writeTestSkillFile(t, root, "rust-review/SKILL.md", "---\nname: rust-review\ndescription: \"Audit Rust.\"\n---\n# Rust\n", 0o600)
	writeTestSkillFile(t, root, "rust-review/scripts/check.sh", "#!/bin/sh\n", 0o700)
	writeTestSkillFile(t, root, "rust-review/.DS_Store", "junk", 0o600)
	writeTestSkillFile(t, root, "rust-review/.git/config", "ignore", 0o600)
	writeTestSkillFile(t, root, "container-dir/nested/SKILL.md", "---\nname: nested\ndescription: \"Nested.\"\n---\n", 0o600)
	writeTestSkillFile(t, root, "krakozhia/SKILL.md", "---\nname: krakozhia\ndescription: \"Bundled.\"\n---\n", 0o600)

	cleanRoot := t.TempDir()
	writeTestSkillFile(t, cleanRoot, "rust-review/SKILL.md", "---\nname: rust-review\ndescription: \"Audit Rust.\"\n---\n# Rust\n", 0o600)
	writeTestSkillFile(t, cleanRoot, "rust-review/scripts/check.sh", "#!/bin/sh\n", 0o700)
	writeTestSkillFile(t, cleanRoot, "container-dir/nested/SKILL.md", "---\nname: nested\ndescription: \"Nested.\"\n---\n", 0o600)
	writeTestSkillFile(t, cleanRoot, "krakozhia/SKILL.md", "---\nname: krakozhia\ndescription: \"Bundled.\"\n---\n", 0o600)

	badNameRoot := t.TempDir()
	writeTestSkillFile(t, badNameRoot, "bad-name/SKILL.md", "---\nname: wrong\ndescription: \"Mismatch.\"\n---\n", 0o600)

	invalidDirRoot := t.TempDir()
	writeTestSkillFile(t, invalidDirRoot, "bad dir/SKILL.md", "---\nname: bad\ndescription: \"Invalid dir.\"\n---\n", 0o600)

	noDescRoot := t.TempDir()
	writeTestSkillFile(t, noDescRoot, "no-desc/SKILL.md", "---\nname: no-desc\n---\n", 0o600)

	cases := []struct {
		name       string
		from       string
		requested  []string
		wantSingle bool
		wantNames  []string
		wantErrSub string
	}{
		{name: "full_root_skips_krakozhia_and_container", from: cleanRoot, wantNames: []string{"rust-review"}},
		{name: "single_requested_skill", from: root, requested: []string{"rust-review"}, wantNames: []string{"rust-review"}},
		{name: "single_dir_mode", from: filepath.Join(root, "rust-review"), wantSingle: true, wantNames: []string{"rust-review"}},
		{name: "single_dir_rejects_extra_requested_name", from: filepath.Join(root, "rust-review"), requested: []string{"rust-review", "other"}, wantErrSub: "does not match requested skills"},
		{name: "frontmatter_name_mismatch", from: badNameRoot, requested: []string{"bad-name"}, wantErrSub: "does not match"},
		{name: "invalid_dir_name_with_skill_md", from: invalidDirRoot, wantErrSub: "invalid skill directory"},
		{name: "missing_description", from: noDescRoot, requested: []string{"no-desc"}, wantErrSub: "description"},
		{name: "container_dir_explicit_request", from: root, requested: []string{"container-dir"}, wantErrSub: "not found"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			pkgs, single, err := discoverLocalSkillPackages(tc.from, tc.requested)
			if tc.wantErrSub != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErrSub) {
					t.Fatalf("error = %v, want substring %q", err, tc.wantErrSub)
				}
				return
			}
			if err != nil {
				t.Fatalf("discoverLocalSkillPackages: %v", err)
			}
			if single != tc.wantSingle {
				t.Fatalf("single = %v, want %v", single, tc.wantSingle)
			}
			gotNames := make([]string, len(pkgs))
			for i := range pkgs {
				gotNames[i] = pkgs[i].name
			}
			if !slices.Equal(gotNames, tc.wantNames) {
				t.Fatalf("names = %v, want %v", gotNames, tc.wantNames)
			}
		})
	}

	if runtime.GOOS != "windows" {
		t.Run("executable_bit_propagated", func(t *testing.T) {
			t.Parallel()
			pkgs, _, err := discoverLocalSkillPackages(root, []string{"rust-review"})
			if err != nil || len(pkgs) != 1 || len(pkgs[0].files) != 2 {
				t.Fatalf("discoverLocalSkillPackages = (%+v, %v)", pkgs, err)
			}
			foundExec := false
			for i := range pkgs[0].files {
				if pkgs[0].files[i].RelPath == "scripts/check.sh" && pkgs[0].files[i].Executable {
					foundExec = true
				}
			}
			if !foundExec {
				t.Fatalf("expected scripts/check.sh executable=true, got %+v", pkgs[0].files)
			}
		})

		t.Run("single_skill_symlink_root", func(t *testing.T) {
			t.Parallel()
			symSingleDir := filepath.Join(t.TempDir(), "rust-review")
			if err := os.Symlink(filepath.Join(root, "rust-review"), symSingleDir); err != nil {
				t.Fatalf("symlink: %v", err)
			}
			pkgs, single, err := discoverLocalSkillPackages(symSingleDir, nil)
			if err != nil || !single || len(pkgs) != 1 || pkgs[0].name != "rust-review" || len(pkgs[0].files) != 2 {
				t.Fatalf("unexpected symlink discovery: single=%v pkgs=%+v err=%v", single, pkgs, err)
			}
		})

		t.Run("broken_symlink_fails_discovery", func(t *testing.T) {
			t.Parallel()
			brokenRoot := t.TempDir()
			if err := os.Symlink(filepath.Join(brokenRoot, "missing-target"), filepath.Join(brokenRoot, "dangling")); err != nil {
				t.Fatalf("symlink: %v", err)
			}
			if _, _, err := discoverLocalSkillPackages(brokenRoot, nil); err == nil || !strings.Contains(err.Error(), "resolve skill symlink") {
				t.Fatalf("expected broken symlink error, got %v", err)
			}
		})

		t.Run("nested_symlink_rejected", func(t *testing.T) {
			t.Parallel()
			symRoot := t.TempDir()
			writeTestSkillFile(t, symRoot, "sym-skill/SKILL.md", "---\nname: sym-skill\ndescription: \"Has symlink.\"\n---\n", 0o600)
			if err := os.Symlink(filepath.Join(root, "rust-review", "SKILL.md"), filepath.Join(symRoot, "sym-skill", "escape.md")); err != nil {
				t.Fatalf("symlink: %v", err)
			}
			if _, _, err := discoverLocalSkillPackages(symRoot, []string{"sym-skill"}); err == nil || !strings.Contains(err.Error(), "symlink") {
				t.Fatalf("expected nested symlink error, got %v", err)
			}
		})

		t.Run("case_collision_rejected", func(t *testing.T) {
			t.Parallel()
			colRoot := t.TempDir()
			writeTestSkillFile(t, colRoot, "go-review/SKILL.md", "---\nname: go-review\ndescription: Lower.\n---\n", 0o600)
			upperDir := filepath.Join(colRoot, "Go-Review")
			if err := os.Mkdir(upperDir, 0o700); err != nil {
				if os.IsExist(err) {
					t.Skip("temp filesystem is case-insensitive")
				}
				t.Fatalf("mkdir Go-Review: %v", err)
			}
			writeTestSkillFile(t, colRoot, "Go-Review/SKILL.md", "---\nname: go-review\ndescription: Upper.\n---\n", 0o600)
			if _, _, err := discoverLocalSkillPackages(colRoot, nil); err == nil || !strings.Contains(err.Error(), "duplicate skill name") {
				t.Fatalf("expected case collision error, got %v", err)
			}
		})
	}
}

func TestSyncLocalSkillsBehaviorTable(t *testing.T) {
	t.Parallel()

	skillFiles := []store.ReviewSkillFileInput{
		{RelPath: "SKILL.md", Content: []byte("---\nname: go-review\ndescription: \"Go.\"\n---\n")},
	}
	pkgs := []localSkillPackage{{name: "go-review", files: skillFiles}}
	goLangs := []string{"go"}
	emptyLangs := []string{}
	baseHash := store.ComputeReviewSkillInputHash(skillFiles, "Check ctx.")

	cases := []struct {
		name          string
		remote        map[string]store.ReviewSkill
		aliases       []store.ProjectAlias
		opts          syncOptions
		wantCreated   int
		wantUpdated   int
		wantUnchanged int
		wantDeleted   int
		wantUpserts   int
		wantDeletes   []string
		checkFn       func(*testing.T, *fakeSkillsSyncClient)
	}{
		{
			name:        "dry_run_creates_nothing",
			remote:      map[string]store.ReviewSkill{},
			opts:        syncOptions{dryRun: true},
			wantCreated: 1,
		},
		{
			name:        "initial_create_sets_metadata",
			remote:      map[string]store.ReviewSkill{},
			opts:        syncOptions{meta: store.UpsertReviewSkillInput{Project: new("rapira"), Languages: &goLangs, OverlayMD: new("Check ctx."), Enabled: new(false)}},
			wantCreated: 1,
			wantUpserts: 1,
			checkFn: func(t *testing.T, c *fakeSkillsSyncClient) {
				t.Helper()
				got := c.remote["go-review"]
				if got.Project != "rapira" || !slices.Equal(got.Languages, []string{"go"}) || got.OverlayMD != "Check ctx." || got.Enabled {
					t.Fatalf("unexpected created metadata: %+v", got)
				}
			},
		},
		{
			name: "omitted_metadata_preserves_and_skips_unchanged",
			remote: map[string]store.ReviewSkill{
				"go-review": {Name: "go-review", Project: "rapira", Languages: []string{"go"}, OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: false},
			},
			opts:          syncOptions{},
			wantUnchanged: 1,
		},
		{
			name: "project_alias_matches_canonical_as_unchanged",
			remote: map[string]store.ReviewSkill{
				"go-review": {Name: "go-review", Project: "rapira", Languages: []string{"go"}, OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: true},
			},
			aliases:       []store.ProjectAlias{{Alias: "core", Canonical: "rapira"}},
			opts:          syncOptions{meta: store.UpsertReviewSkillInput{Project: new("core")}},
			wantUnchanged: 1,
		},
		{
			name: "metadata_only_change_updates_skill",
			remote: map[string]store.ReviewSkill{
				"go-review": {Name: "go-review", Project: "rapira", Languages: []string{"go"}, OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: true},
			},
			opts:        syncOptions{meta: store.UpsertReviewSkillInput{Enabled: new(false)}},
			wantUpdated: 1,
			wantUpserts: 1,
		},
		{
			name: "path_patterns_and_lenses_change_updates_skill",
			remote: map[string]store.ReviewSkill{
				"go-review": {Name: "go-review", Project: "rapira", Languages: []string{"go"}, PathPatterns: []string{"**/*.go"}, Lenses: []string{"codex"}, OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: true},
			},
			opts:        syncOptions{meta: store.UpsertReviewSkillInput{PathPatterns: new([]string{"cmd/**"}), Lenses: new([]string{"infra-ops"})}},
			wantUpdated: 1,
			wantUpserts: 1,
			checkFn: func(t *testing.T, c *fakeSkillsSyncClient) {
				t.Helper()
				got := c.remote["go-review"]
				if !slices.Equal(got.PathPatterns, []string{"cmd/**"}) || !slices.Equal(got.Lenses, []string{"infra-ops"}) {
					t.Fatalf("unexpected updated scoping metadata: %+v", got)
				}
			},
		},
		{
			name: "explicit_empty_metadata_clears_fields",
			remote: map[string]store.ReviewSkill{
				"go-review": {Name: "go-review", Project: "rapira", Languages: []string{"go"}, PathPatterns: []string{"**/*.go"}, Lenses: []string{"codex"}, OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: true},
			},
			opts:        syncOptions{meta: store.UpsertReviewSkillInput{Project: new(""), Languages: &emptyLangs, PathPatterns: new([]string{}), Lenses: new([]string{}), OverlayMD: new("")}},
			wantUpdated: 1,
			wantUpserts: 1,
			checkFn: func(t *testing.T, c *fakeSkillsSyncClient) {
				t.Helper()
				got := c.remote["go-review"]
				if got.Project != "" || len(got.Languages) != 0 || len(got.PathPatterns) != 0 || len(got.Lenses) != 0 || got.OverlayMD != "" {
					t.Fatalf("expected cleared metadata, got %+v", got)
				}
			},
		},
		{
			name: "prune_deletes_stale_remote_skill",
			remote: map[string]store.ReviewSkill{
				"go-review":   {Name: "go-review", OverlayMD: "Check ctx.", ContentHash: baseHash, Enabled: true},
				"stale-skill": {Name: "stale-skill", ContentHash: strings.Repeat("a", 64), Enabled: true},
			},
			opts:          syncOptions{prune: true},
			wantUnchanged: 1,
			wantDeleted:   1,
			wantDeletes:   []string{"stale-skill"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			client := &fakeSkillsSyncClient{remote: tc.remote, aliases: tc.aliases}
			got, err := syncLocalSkills(t.Context(), client, pkgs, tc.opts)
			if err != nil {
				t.Fatalf("syncLocalSkills: %v", err)
			}
			if got.Created != tc.wantCreated || got.Updated != tc.wantUpdated || got.Unchanged != tc.wantUnchanged || got.Deleted != tc.wantDeleted {
				t.Fatalf("summary = %+v, want created=%d updated=%d unchanged=%d deleted=%d",
					got, tc.wantCreated, tc.wantUpdated, tc.wantUnchanged, tc.wantDeleted)
			}
			if len(client.upserts) != tc.wantUpserts {
				t.Fatalf("upserts = %d, want %d", len(client.upserts), tc.wantUpserts)
			}
			if !slices.Equal(client.deletes, tc.wantDeletes) {
				t.Fatalf("deletes = %v, want %v", client.deletes, tc.wantDeletes)
			}
			if tc.checkFn != nil {
				tc.checkFn(t, client)
			}
		})
	}
}

func TestSkillsSyncSelectionAndPruneGuards(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	skillDir := filepath.Join(root, "go-review")
	writeTestSkillFile(t, root, "go-review/SKILL.md", "---\nname: go-review\ndescription: \"Go.\"\n---\n", 0o600)
	emptyRoot := t.TempDir()

	cases := []struct {
		name       string
		args       []string
		wantErrSub string
	}{
		{name: "empty_only_rejected", args: []string{"--from", root, "--only", ""}, wantErrSub: "selection cannot be empty"},
		{name: "whitespace_only_rejected", args: []string{"--from", root, "--only", " , , "}, wantErrSub: "selection cannot be empty"},
		{name: "prune_with_only", args: []string{"--from", root, "--only", "go-review", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_positional_arg", args: []string{"--from", root, "--prune", "go-review"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_project", args: []string{"--from", root, "--project", "rapira", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_languages", args: []string{"--from", root, "--languages", "go", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_path_pattern", args: []string{"--from", root, "--path-pattern", "**/*.go", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_lens", args: []string{"--from", root, "--lens", "codex", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "mixed_empty_path_pattern_rejected", args: []string{"--from", root, "--path-pattern", "**/*.go", "--path-pattern", ""}, wantErrSub: "cannot mix empty values"},
		{name: "mixed_empty_lens_rejected", args: []string{"--from", root, "--lens", "codex", "--lens", " "}, wantErrSub: "cannot mix empty values"},
		{name: "prune_with_overlay", args: []string{"--from", root, "--overlay", "", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_enabled", args: []string{"--from", root, "--enabled=false", "--prune"}, wantErrSub: "--prune requires an unscoped full root sync"},
		{name: "prune_with_single_skill_dir", args: []string{"--from", skillDir, "--prune"}, wantErrSub: "at least 1 local skill"},
		{name: "prune_with_empty_root", args: []string{"--from", emptyRoot, "--prune"}, wantErrSub: "at least 1 local skill"},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			cmd := newSkillsSyncCmd(nil)
			cmd.SetOut(io.Discard)
			cmd.SetErr(io.Discard)
			cmd.SetArgs(tc.args)
			if err := cmd.Execute(); err == nil || !strings.Contains(err.Error(), tc.wantErrSub) {
				t.Fatalf("args=%v error = %v, want substring %q", tc.args, err, tc.wantErrSub)
			}
		})
	}
}

func TestLoadLocalSkillPackageSkipsRepoNoiseAndImages(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	writeTestSkillFile(t, root, "k8s/SKILL.md", "---\nname: k8s\ndescription: \"K8s skill.\"\n---\n", 0o600)
	writeTestSkillFile(t, root, "k8s/references/pods.md", "# Pods\n", 0o600)
	writeTestSkillFile(t, root, "k8s/CHANGELOG.md", "# Changelog\n", 0o600)
	writeTestSkillFile(t, root, "k8s/nested/CHANGELOG.md", "# Keep nested changelog\n", 0o600)
	writeTestSkillFile(t, root, "k8s/.github/workflows/test.yaml", "name: test\n", 0o600)
	writeTestSkillFile(t, root, "k8s/examples/.github/workflows/sample.yaml", "name: sample\n", 0o600)
	writeTestSkillFile(t, root, "k8s/assets/banner.PNG", "png-bytes", 0o600)
	writeTestSkillFile(t, root, "k8s/assets/logo.webp", "webp-bytes", 0o600)
	writeTestSkillFile(t, root, "k8s/assets/template.yaml", "kind: ConfigMap\n", 0o600)

	pkg, err := loadLocalSkillPackage("k8s", filepath.Join(root, "k8s"))
	if err != nil {
		t.Fatalf("loadLocalSkillPackage: %v", err)
	}
	gotPaths := make([]string, len(pkg.files))
	for i := range pkg.files {
		gotPaths[i] = pkg.files[i].RelPath
	}
	slices.Sort(gotPaths)
	wantPaths := []string{"SKILL.md", "assets/template.yaml", "examples/.github/workflows/sample.yaml", "nested/CHANGELOG.md", "references/pods.md"}
	if !slices.Equal(gotPaths, wantPaths) {
		t.Fatalf("got files %v, want %v", gotPaths, wantPaths)
	}
}

func TestParseSkillScopeFlag(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name       string
		raw        []string
		want       []string
		wantErrSub string
	}{
		{name: "single_empty_clears", raw: []string{""}, want: []string{}},
		{name: "single_whitespace_clears", raw: []string{"  "}, want: []string{}},
		{name: "repeated_values", raw: []string{"**/*.go", "internal/store/**"}, want: []string{"**/*.go", "internal/store/**"}},
		{name: "comma_and_repeated_values", raw: []string{"**/*.go, **/*.sql", "k8s/**"}, want: []string{"**/*.go", "**/*.sql", "k8s/**"}},
		{name: "mixed_empty_rejected", raw: []string{"**/*.go", ""}, wantErrSub: "cannot mix empty values"},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := parseSkillScopeFlag(tc.raw, "--path-pattern")
			if tc.wantErrSub != "" {
				if err == nil || !strings.Contains(err.Error(), tc.wantErrSub) {
					t.Fatalf("parseSkillScopeFlag(%v) err=%v, want %q", tc.raw, err, tc.wantErrSub)
				}
				return
			}
			if err != nil || !slices.Equal(got, tc.want) {
				t.Fatalf("parseSkillScopeFlag(%v) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.want)
			}
		})
	}
}
