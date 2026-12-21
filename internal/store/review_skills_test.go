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
		Name:            "rust-audit",
		Project:         new("old-proj"),
		Languages:       []string{"rs", "go"},
		UpdateLanguages: true,
		OverlayMD:       new(overlay),
		Files: []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: skillMD},
			{RelPath: "scripts/check.sh", Content: []byte("#!/bin/sh\necho ok\n"), Executable: true},
			{RelPath: "assets/icon.png", Content: png},
		},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(create): %v", err)
	}
	if created.Project != "old-proj" || !slices.Equal(created.Languages, []string{"go", "rust"}) || created.OverlayMD != overlay || created.FileCount != 3 || !created.Enabled {
		t.Fatalf("unexpected created skill: %+v", created)
	}

	// Re-syncing files without metadata flags preserves project, languages, overlay_md, and enabled.
	resynced, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name: "rust-audit",
		Files: []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: skillMD},
			{RelPath: "scripts/check.sh", Content: []byte("#!/bin/sh\necho ok\n"), Executable: true},
			{RelPath: "assets/icon.png", Content: png},
		},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(resync): %v", err)
	}
	if resynced.ContentHash != created.ContentHash || resynced.OverlayMD != overlay || resynced.Project != "old-proj" || !slices.Equal(resynced.Languages, []string{"go", "rust"}) {
		t.Fatalf("resync did not preserve metadata/hash: got %+v want %+v", resynced, created)
	}

	updated, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:      "rust-audit",
		OverlayMD: new("Check unsafe SAFETY comments."),
		Files: []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: skillMD},
		},
	})
	if err != nil {
		t.Fatalf("UpsertReviewSkill(update): %v", err)
	}
	if updated.ContentHash == created.ContentHash || updated.FileCount != 1 {
		t.Fatalf("expected updated hash and file count 1, got %+v", updated)
	}

	// Add a general language-agnostic disabled skill.
	if _, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:    "general-check",
		Enabled: new(false),
		Files:   []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("---\nname: general-check\ndescription: General checks.\n---\n")}},
	}); err != nil {
		t.Fatalf("UpsertReviewSkill(general-check): %v", err)
	}

	// Merge old-proj into new-proj and confirm project-scoped skill moves.
	if _, err := st.MergeProject(ctx, "old-proj", "new-proj"); err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	got, err := st.GetReviewSkill(ctx, "rust-audit")
	if err != nil {
		t.Fatalf("GetReviewSkill: %v", err)
	}
	if got.Skill.Project != "new-proj" || len(got.Files) != 1 || !bytes.Equal(got.Files[0].Content, skillMD) {
		t.Fatalf("unexpected GetReviewSkill result: %+v", got)
	}

	list, err := st.ListReviewSkills(ctx, store.ReviewSkillFilter{
		Project:                 "new-proj",
		IncludeGeneral:          true,
		Languages:               []string{"rust"},
		IncludeLanguageAgnostic: true,
	})
	if err != nil {
		t.Fatalf("ListReviewSkills: %v", err)
	}
	if len(list) != 1 || list[0].Name != "rust-audit" {
		t.Fatalf("unexpected filtered skills: %+v", list)
	}

	allList, err := st.ListReviewSkills(ctx, store.ReviewSkillFilter{IncludeDisabled: true})
	if err != nil {
		t.Fatalf("ListReviewSkills(all): %v", err)
	}
	if len(allList) != 2 {
		t.Fatalf("expected 2 skills including disabled, got %+v", allList)
	}

	deleted, err := st.DeleteReviewSkill(ctx, "rust-audit")
	if err != nil || !deleted {
		t.Fatalf("DeleteReviewSkill = %v, %v; want true, nil", deleted, err)
	}
	if _, err := st.GetReviewSkill(ctx, "rust-audit"); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound after delete, got %v", err)
	}
}
