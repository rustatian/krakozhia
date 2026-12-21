package store_test

import (
	"bytes"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestNormalizeReviewSkillName(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    string
		wantErr bool
	}{
		{name: "simple_slug", raw: "  Rust-Review  ", want: "rust-review"},
		{name: "allows_dot_and_underscore", raw: "go_1.27-guide", want: "go_1.27-guide"},
		{name: "empty_rejected", raw: "  ", wantErr: true},
		{name: "reserved_krakozhia_rejected", raw: "krakozhia", wantErr: true},
		{name: "leading_dash_rejected", raw: "-skill", wantErr: true},
		{name: "slash_rejected", raw: "foo/bar", wantErr: true},
		{name: "too_long_rejected", raw: strings.Repeat("a", store.MaxReviewSkillNameLen+1), wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeReviewSkillName(tc.raw)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("NormalizeReviewSkillName(%q) err = %v, want ErrInvalidInput", tc.raw, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeReviewSkillName(%q): %v", tc.raw, err)
			}
			if got != tc.want {
				t.Fatalf("NormalizeReviewSkillName(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestValidateSkillFrontmatter(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		expected string
		raw      string
		wantDesc string
		wantErr  bool
	}{
		{
			name:     "quoted_description_with_escaped_quotes",
			expected: "code-review",
			raw:      "---\nname: code-review\ndescription: \"Review changes since X, even \\\"quick\\\" diffs.\"\n---\n# Body\n",
			wantDesc: `Review changes since X, even "quick" diffs.`,
		},
		{
			name:     "folded_multiline_with_extra_fields",
			expected: "rust-best-practices",
			raw:      "\xef\xbb\xbf---\r\nname: rust-best-practices\r\ndescription: >\r\n  Guide for idiomatic\r\n  Rust code.\r\nlicense: MIT\r\nmetadata:\r\n  author: team\r\nallowed-tools: [\"Read\", \"Grep\"]\r\n---\r\n# Body\r\n",
			wantDesc: "Guide for idiomatic Rust code.",
		},
		{
			name:     "strip_chomped_multiline",
			expected: "rapira-release",
			raw:      "---\nname: rapira-release\ndescription: >-\n  Prepares releases.\n---\n",
			wantDesc: "Prepares releases.",
		},
		{
			name:     "literal_multiline_block",
			expected: "firecrawl",
			raw:      "---\nname: firecrawl\ndescription: |\n  Search web\n  and scrape.\n---\n",
			wantDesc: "Search web and scrape.",
		},
		{
			name:     "missing_frontmatter_rejected",
			expected: "sample",
			raw:      "# Sample\nNo header here.\n",
			wantErr:  true,
		},
		{
			name:     "missing_closing_delimiter_rejected",
			expected: "sample",
			raw:      "---\nname: sample\ndescription: Unclosed.\n",
			wantErr:  true,
		},
		{
			name:     "name_mismatch_rejected",
			expected: "expected-name",
			raw:      "---\nname: other-name\ndescription: Valid.\n---\n",
			wantErr:  true,
		},
		{
			name:     "empty_description_rejected",
			expected: "sample",
			raw:      "---\nname: sample\ndescription: \"   \"\n---\n",
			wantErr:  true,
		},
		{
			name:     "missing_description_rejected",
			expected: "sample",
			raw:      "---\nname: sample\n---\n",
			wantErr:  true,
		},
		{
			name:     "malformed_yaml_rejected",
			expected: "sample",
			raw:      "---\nname: [unterminated\ndescription: broken\n---\n",
			wantErr:  true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			fm, err := store.ValidateSkillFrontmatter(tc.expected, []byte(tc.raw))
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("ValidateSkillFrontmatter err = %v, want ErrInvalidInput", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("ValidateSkillFrontmatter: %v", err)
			}
			if fm.Name != tc.expected || fm.Description != tc.wantDesc {
				t.Fatalf("frontmatter = %+v, want name=%q desc=%q", fm, tc.expected, tc.wantDesc)
			}
		})
	}
}

func TestComputeReviewSkillContentHash(t *testing.T) {
	t.Parallel()

	f1 := store.ReviewSkillFileInput{RelPath: "SKILL.md", Content: []byte("a")}
	f2 := store.ReviewSkillFileInput{RelPath: "scripts/run.sh", Content: []byte("#!/bin/sh\n"), Executable: true}

	hA := store.ComputeReviewSkillInputHash([]store.ReviewSkillFileInput{f1, f2}, "overlay")
	hB := store.ComputeReviewSkillInputHash([]store.ReviewSkillFileInput{f2, f1}, "  overlay  ")
	if hA != hB {
		t.Fatalf("expected order-independent trimmed hash match, got %s vs %s", hA, hB)
	}
	storedFiles := []store.ReviewSkillFile{
		{RelPath: f1.RelPath, Content: f1.Content, Executable: f1.Executable, SHA256: store.SHA256Hex(f1.Content)},
		{RelPath: f2.RelPath, Content: f2.Content, Executable: f2.Executable, SHA256: store.SHA256Hex(f2.Content)},
	}
	if hStored := store.ComputeReviewSkillContentHash(storedFiles, "overlay"); hStored != hA {
		t.Fatalf("ComputeReviewSkillContentHash = %s, want parity with input hash %s", hStored, hA)
	}
	if hExec := store.ComputeReviewSkillInputHash([]store.ReviewSkillFileInput{f1, {RelPath: f2.RelPath, Content: f2.Content, Executable: false}}, "overlay"); hExec == hA {
		t.Fatal("expected executable flag change to alter content hash")
	}
	if hOverlay := store.ComputeReviewSkillInputHash([]store.ReviewSkillFileInput{f1, f2}, "other"); hOverlay == hA {
		t.Fatal("expected overlay change to alter content hash")
	}
	if hContent := store.ComputeReviewSkillInputHash([]store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("b")}, f2}, "overlay"); hContent == hA {
		t.Fatal("expected file content change to alter content hash")
	}
}

func TestReviewSkillsCRUDScopingAndOverlayPreservation(t *testing.T) {
	st := openTestStore(t)
	ctx := t.Context()

	overlay := "Focus on concurrency."
	png := []byte{0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a}
	skillMD := []byte("---\nname: rust-audit\ndescription: \"Audit Rust crates.\"\n---\n# Rust Audit\n")

	created, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:         "rust-audit",
		Project:      new("old-proj"),
		Languages:    new([]string{"rs", "go"}),
		PathPatterns: new([]string{"**/*.rs", "crates/**"}),
		Lenses:       new([]string{"codex", "correctness-security"}),
		OverlayMD:    new(overlay),
		Files: []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: skillMD},
			{RelPath: "scripts/check.sh", Content: []byte("#!/bin/sh\necho ok\n"), Executable: true},
			{RelPath: "scripts/nil.py", Content: nil},
			{RelPath: "scripts/empty.py", Content: []byte{}},
			{RelPath: "assets/icon.png", Content: png},
		},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(create): %v", err)
	}
	if created.Project != "old-proj" ||
		!slices.Equal(created.Languages, []string{"go", "rust"}) ||
		!slices.Equal(created.PathPatterns, []string{"**/*.rs", "crates/**"}) ||
		!slices.Equal(created.Lenses, []string{"codex", "correctness-security"}) ||
		created.OverlayMD != overlay || created.FileCount != 5 || !created.Enabled {
		t.Fatalf("unexpected created skill: %+v", created)
	}

	// Re-syncing files without metadata flags preserves project, languages, path_patterns, lenses, overlay_md, and enabled.
	resynced, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name: "rust-audit",
		Files: []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: skillMD},
			{RelPath: "scripts/check.sh", Content: []byte("#!/bin/sh\necho ok\n"), Executable: true},
			{RelPath: "scripts/nil.py", Content: nil},
			{RelPath: "scripts/empty.py", Content: []byte{}},
			{RelPath: "assets/icon.png", Content: png},
		},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(resync): %v", err)
	}
	if resynced.ContentHash != created.ContentHash ||
		resynced.OverlayMD != overlay ||
		resynced.Project != "old-proj" ||
		!slices.Equal(resynced.Languages, []string{"go", "rust"}) ||
		!slices.Equal(resynced.PathPatterns, []string{"**/*.rs", "crates/**"}) ||
		!slices.Equal(resynced.Lenses, []string{"codex", "correctness-security"}) {
		t.Fatalf("resync did not preserve metadata/hash: got %+v want %+v", resynced, created)
	}

	// Merge old-proj into new-proj and confirm project-scoped skill moves and 0-byte files survive as non-nil [].
	if _, err := st.MergeProject(ctx, "old-proj", "new-proj"); err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	got, err := st.GetReviewSkill(ctx, "rust-audit")
	if err != nil {
		t.Fatalf("GetReviewSkill: %v", err)
	}
	if got.Skill.Project != "new-proj" || len(got.Files) != 5 {
		t.Fatalf("unexpected GetReviewSkill result: %+v", got)
	}
	wantOrder := []string{"SKILL.md", "assets/icon.png", "scripts/check.sh", "scripts/empty.py", "scripts/nil.py"}
	gotOrder := make([]string, len(got.Files))
	for i := range got.Files {
		gotOrder[i] = got.Files[i].RelPath
		if got.Files[i].RelPath == "SKILL.md" && !bytes.Equal(got.Files[i].Content, skillMD) {
			t.Fatalf("SKILL.md content mismatch: got %q want %q", got.Files[i].Content, skillMD)
		}
		if (got.Files[i].RelPath == "scripts/empty.py" || got.Files[i].RelPath == "scripts/nil.py") && (got.Files[i].Content == nil || len(got.Files[i].Content) != 0) {
			t.Fatalf("expected non-nil empty bytes for %s, got %#v", got.Files[i].RelPath, got.Files[i].Content)
		}
	}
	if !slices.Equal(gotOrder, wantOrder) {
		t.Fatalf("file order = %v, want COLLATE C order %v", gotOrder, wantOrder)
	}

	// Verify clearing project, languages, path_patterns, lenses, and overlay_md works via explicit empty pointers.
	cleared, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:         "rust-audit",
		Project:      new(""),
		Languages:    new([]string{}),
		PathPatterns: new([]string{}),
		Lenses:       new([]string{}),
		OverlayMD:    new(""),
		Files:        []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: skillMD}},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(clear): %v", err)
	}
	if cleared.Project != "" || len(cleared.Languages) != 0 || len(cleared.PathPatterns) != 0 || len(cleared.Lenses) != 0 || cleared.OverlayMD != "" || cleared.ContentHash == created.ContentHash || cleared.FileCount != 1 {
		t.Fatalf("expected cleared metadata and updated hash, got %+v", cleared)
	}

	// Seed enabled/disabled skills across projects, languages, path patterns, and lenses for flat filter matrix.
	seedSkills := []store.UpsertReviewSkillInput{
		{Name: "proj-rust", Project: new("new-proj"), Languages: new([]string{"rust"}), PathPatterns: new([]string{"crates/**"}), Lenses: new([]string{"correctness-security"}), Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: proj-rust\ndescription: Proj Rust.\n---\n")}}},
		{Name: "proj-any", Project: new("new-proj"), Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: proj-any\ndescription: Proj Any.\n---\n")}}},
		{Name: "gen-go", Languages: new([]string{"go"}), Lenses: new([]string{"tutorial-worker"}), Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: gen-go\ndescription: Gen Go.\n---\n")}}},
		{Name: "gen-ci", Languages: new([]string{"yaml"}), PathPatterns: new([]string{".github/workflows/**"}), Lenses: new([]string{"infra-ops"}), Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: gen-ci\ndescription: Gen CI.\n---\n")}}},
		{Name: "gen-disabled", Enabled: new(false), Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: gen-disabled\ndescription: Disabled.\n---\n")}}},
	}
	for i := range seedSkills {
		if _, err := st.UpsertReviewSkill(ctx, &seedSkills[i]); err != nil {
			t.Fatalf("UpsertReviewSkill(%s): %v", seedSkills[i].Name, err)
		}
	}
	if _, err := st.SetProjectAlias(ctx, "alias-proj", "new-proj"); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}

	filterCases := []struct {
		name   string
		filter store.ReviewSkillFilter
		want   []string
	}{
		{name: "enabled_all", filter: store.ReviewSkillFilter{}, want: []string{"gen-ci", "gen-go", "proj-any", "proj-rust", "rust-audit"}},
		{name: "general_only", filter: store.ReviewSkillFilter{Project: "general"}, want: []string{"gen-ci", "gen-go", "rust-audit"}},
		{name: "project_only_via_alias", filter: store.ReviewSkillFilter{Project: "alias-proj"}, want: []string{"proj-any", "proj-rust"}},
		{name: "project_and_general_rust_or_agnostic", filter: store.ReviewSkillFilter{Project: "new-proj", IncludeGeneral: true, Languages: []string{"rust"}, IncludeLanguageAgnostic: true}, want: []string{"proj-any", "proj-rust", "rust-audit"}},
		{name: "language_go_only", filter: store.ReviewSkillFilter{Languages: []string{"go"}}, want: []string{"gen-go"}},
		{name: "language_agnostic_only", filter: store.ReviewSkillFilter{LanguageAgnosticOnly: true}, want: []string{"proj-any", "rust-audit"}},
		{name: "path_beats_lang_miss_for_ci", filter: store.ReviewSkillFilter{Languages: []string{"markdown"}, FilePaths: []string{".github/workflows/ci.yaml"}}, want: []string{"gen-ci"}},
		{name: "path_miss_excludes_yaml_ci", filter: store.ReviewSkillFilter{Languages: []string{"yaml"}, FilePaths: []string{"k8s/app.yaml"}}, want: []string{}},
		{name: "empty_paths_matching_lang_includes_ci", filter: store.ReviewSkillFilter{Languages: []string{"yaml"}, IncludeLanguageAgnostic: true}, want: []string{"gen-ci", "proj-any", "rust-audit"}},
		{name: "empty_paths_nonmatching_lang_excludes_ci", filter: store.ReviewSkillFilter{Languages: []string{"go"}, IncludeLanguageAgnostic: true}, want: []string{"gen-go", "proj-any", "rust-audit"}},
		{name: "path_and_matching_lens", filter: store.ReviewSkillFilter{Languages: []string{"markdown"}, FilePaths: []string{".github/workflows/ci.yaml"}, Lens: "infra-ops"}, want: []string{"gen-ci"}},
		{name: "path_and_mismatching_lens", filter: store.ReviewSkillFilter{Languages: []string{"markdown"}, FilePaths: []string{".github/workflows/ci.yaml"}, Lens: "codex"}, want: []string{}},
		{name: "lens_filters_matching_or_unrestricted", filter: store.ReviewSkillFilter{Lens: "tutorial-worker"}, want: []string{"gen-go", "proj-any", "rust-audit"}},
		{name: "include_disabled", filter: store.ReviewSkillFilter{IncludeDisabled: true}, want: []string{"gen-ci", "gen-disabled", "gen-go", "proj-any", "proj-rust", "rust-audit"}},
	}
	for _, tc := range filterCases {
		t.Run(tc.name, func(t *testing.T) {
			list, err := st.ListReviewSkills(ctx, tc.filter)
			if err != nil {
				t.Fatalf("ListReviewSkills: %v", err)
			}
			gotNames := make([]string, len(list))
			for i := range list {
				gotNames[i] = list[i].Name
			}
			if !slices.Equal(gotNames, tc.want) {
				t.Fatalf("ListReviewSkills(%+v) = %v, want %v", tc.filter, gotNames, tc.want)
			}
		})
	}

	deleted, err := st.DeleteReviewSkill(ctx, "rust-audit")
	if err != nil || !deleted {
		t.Fatalf("DeleteReviewSkill = %v, %v; want true, nil", deleted, err)
	}
	deletedAgain, err := st.DeleteReviewSkill(ctx, "rust-audit")
	if err != nil || deletedAgain {
		t.Fatalf("DeleteReviewSkill(missing) = %v, %v; want false, nil", deletedAgain, err)
	}
	if _, err := st.GetReviewSkill(ctx, "rust-audit"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound after delete, got %v", err)
	}
}
