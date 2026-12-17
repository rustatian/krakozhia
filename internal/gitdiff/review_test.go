package gitdiff

import (
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestParseGitRaw(t *testing.T) {
	t.Parallel()

	const (
		sha1 = "1111111111111111111111111111111111111111"
		sha2 = "2222222222222222222222222222222222222222"
		zero = "0000000000000000000000000000000000000000"
	)

	t.Run("valid_entries", func(t *testing.T) {
		t.Parallel()

		raw := strings.Join([]string{
			":100644 100644 " + sha1 + " " + sha2 + " M", "a.go",
			":000000 100644 " + zero + " " + sha2 + " A", "added.go",
			":100644 000000 " + sha1 + " " + zero + " D", "drop.go",
			":100644 100644 " + sha1 + " " + sha2 + " R100", "old.go", "new.go",
			":100644 100644 " + sha1 + " " + sha2 + " C090", "src.go", "copy.go",
			":100644 100644 " + sha1 + " " + zero + " M", "dirty.lock",
		}, "\x00") + "\x00"

		got, err := parseGitRaw([]byte(raw))
		if err != nil {
			t.Fatalf("parseGitRaw: %v", err)
		}

		want := []gitDiffEntry{
			{Path: "a.go", ChangeType: store.FileChangeModified, BeforeSHA: sha1, AfterSHA: sha2},
			{Path: "added.go", ChangeType: store.FileChangeAdded, BeforeSHA: "", AfterSHA: sha2},
			{Path: "drop.go", ChangeType: store.FileChangeDeleted, BeforeSHA: sha1, AfterSHA: ""},
			{Path: "new.go", OldPath: "old.go", ChangeType: store.FileChangeRenamed, BeforeSHA: sha1, AfterSHA: sha2},
			{Path: "copy.go", OldPath: "src.go", ChangeType: store.FileChangeAdded, BeforeSHA: sha1, AfterSHA: sha2},
			{Path: "dirty.lock", ChangeType: store.FileChangeModified, BeforeSHA: sha1, AfterSHA: ""},
		}
		if !slices.Equal(got, want) {
			t.Fatalf("parseGitRaw mismatch:\ngot:  %+v\nwant: %+v", got, want)
		}
	})

	errCases := []struct {
		name string
		raw  string
	}{
		{name: "missing_colon_prefix", raw: "M\x00a.go\x00"},
		{name: "too_few_metadata_fields", raw: ":100644 100644 " + sha1 + " M\x00a.go\x00"},
		{name: "truncated_after_modify", raw: ":100644 100644 " + sha1 + " " + sha2 + " M\x00"},
		{name: "truncated_after_rename", raw: ":100644 100644 " + sha1 + " " + sha2 + " R100\x00old.go\x00"},
	}

	for _, tc := range errCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if _, err := parseGitRaw([]byte(tc.raw)); err == nil {
				t.Fatalf("expected error for %s, got nil", tc.name)
			}
		})
	}
}
