package store_test

import (
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestNormalizeReviewSkillPathPatterns(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     []string
		want    []string
		wantErr bool
	}{
		{name: "empty", raw: nil, want: []string{}},
		{name: "normalizes_sorts_dedupes", raw: []string{" **/*.go ", `k8s\**`, "**/*.go"}, want: []string{"**/*.go", "k8s/**"}},
		{name: "rejects_empty_entry", raw: []string{"  "}, wantErr: true},
		{name: "rejects_absolute", raw: []string{"/etc/**"}, wantErr: true},
		{name: "rejects_parent_segment", raw: []string{"../secret.yaml"}, wantErr: true},
		{name: "rejects_dot_segment", raw: []string{"./main.go"}, wantErr: true},
		{name: "rejects_double_slash", raw: []string{"k8s//*.yaml"}, wantErr: true},
		{name: "rejects_bad_glob", raw: []string{"k8s/[unclosed.yaml"}, wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeReviewSkillPathPatterns(tc.raw)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("err = %v, want ErrInvalidInput", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeReviewSkillPathPatterns: %v", err)
			}
			if !slices.Equal(got, tc.want) {
				t.Fatalf("got %v, want %v", got, tc.want)
			}
		})
	}
}

func TestNormalizeReviewSkillLenses(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     []string
		want    []string
		wantErr bool
	}{
		{name: "empty", raw: nil, want: []string{}},
		{name: "lowercases_sorts_dedupes", raw: []string{" Codex ", "infra-ops", "codex"}, want: []string{"codex", "infra-ops"}},
		{name: "rejects_empty", raw: []string{""}, wantErr: true},
		{name: "rejects_leading_dash", raw: []string{"-ops"}, wantErr: true},
		{name: "rejects_underscore", raw: []string{"infra_ops"}, wantErr: true},
		{name: "rejects_too_long", raw: []string{strings.Repeat("a", store.MaxReviewSkillLensLen+1)}, wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeReviewSkillLenses(tc.raw)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("err = %v, want ErrInvalidInput", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeReviewSkillLenses: %v", err)
			}
			if !slices.Equal(got, tc.want) {
				t.Fatalf("got %v, want %v", got, tc.want)
			}
		})
	}
}

func TestMatchSkillPathPattern(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		pattern string
		path    string
		want    bool
	}{
		{name: "double_star_zero_dirs", pattern: "**/*.go", path: "main.go", want: true},
		{name: "double_star_nested_dirs", pattern: "**/*.go", path: "internal/store/skill_match.go", want: true},
		{name: "double_star_wrong_ext", pattern: "**/*.go", path: "internal/store/skill_match.rs", want: false},
		{name: "prefix_dir_double_star", pattern: ".github/workflows/**", path: ".github/workflows/ci.yaml", want: true},
		{name: "prefix_dir_nested", pattern: ".github/workflows/**", path: ".github/workflows/sub/ci.yaml", want: true},
		{name: "prefix_dir_miss", pattern: ".github/workflows/**", path: ".github/actions/run.yaml", want: false},
		{name: "middle_double_star_zero", pattern: "**/migrations/**", path: "migrations/038.sql", want: true},
		{name: "middle_double_star_nested", pattern: "**/migrations/**", path: "internal/store/migrations/038.sql", want: true},
		{name: "file_glob_suffix", pattern: "*Tests.swift", path: "AppTests.swift", want: true},
		{name: "nested_file_glob_suffix", pattern: "**/*Tests.swift", path: "Tests/App/AppTests.swift", want: true},
		{name: "wildcard_filename", pattern: "**/deployment*.yaml", path: "k8s/apps/deployment-api.yaml", want: true},
		{name: "trailing_double_star_matches_dir_exact", pattern: "k8s/**", path: "k8s", want: true},
		{name: "backslash_path", pattern: "**/*.go", path: `internal\store\a.go`, want: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.MatchSkillPathPattern(tc.pattern, tc.path); got != tc.want {
				t.Fatalf("MatchSkillPathPattern(%q, %q) = %v, want %v", tc.pattern, tc.path, got, tc.want)
			}
		})
	}
}

func TestReviewSkillMatchesFilter(t *testing.T) {
	t.Parallel()

	pgSkill := store.ReviewSkill{
		Name:         "postgres-best-practices",
		Languages:    []string{"go", "sql"},
		PathPatterns: []string{"**/*.sql", "**/store/**"},
		Lenses:       []string{"codex", "correctness-security"},
	}
	goSkill := store.ReviewSkill{
		Name:      "use-modern-go",
		Languages: []string{"go"},
	}
	genericSkill := store.ReviewSkill{
		Name:   "code-security",
		Lenses: []string{"codex", "correctness-security"},
	}

	cases := []struct {
		name            string
		skill           store.ReviewSkill
		filePaths       []string
		langs           []string
		includeAgnostic bool
		agnosticOnly    bool
		lens            string
		want            bool
	}{
		{name: "path_match_beats_lang_miss", skill: pgSkill, filePaths: []string{"docs/001.sql"}, langs: []string{"markdown"}, includeAgnostic: true, lens: "codex", want: true},
		{name: "path_miss_excludes_despite_lang_match", skill: pgSkill, filePaths: []string{"internal/cli/app.go"}, langs: []string{"go"}, includeAgnostic: true, lens: "codex", want: false},
		{name: "lens_mismatch_excludes", skill: pgSkill, filePaths: []string{"internal/store/db.go"}, langs: []string{"go"}, includeAgnostic: true, lens: "tests-verification", want: false},
		{name: "empty_paths_falls_back_to_langs", skill: pgSkill, langs: []string{"go"}, includeAgnostic: true, lens: "codex", want: true},
		{name: "empty_lenses_matches_any_lens", skill: goSkill, filePaths: []string{"main.go"}, langs: []string{"go"}, includeAgnostic: true, lens: "tutorial-worker", want: true},
		{name: "generic_matches_with_include_agnostic", skill: genericSkill, filePaths: []string{"main.go"}, langs: []string{"go"}, includeAgnostic: true, lens: "correctness-security", want: true},
		{name: "generic_excluded_without_include_agnostic", skill: genericSkill, filePaths: []string{"main.go"}, langs: []string{"go"}, includeAgnostic: false, lens: "correctness-security", want: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := store.ReviewSkillMatchesFilter(tc.skill, tc.filePaths, tc.langs, tc.includeAgnostic, tc.agnosticOnly, tc.lens)
			if got != tc.want {
				t.Fatalf("ReviewSkillMatchesFilter(%s) = %v, want %v", tc.skill.Name, got, tc.want)
			}
		})
	}
}
