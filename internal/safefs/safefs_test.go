package safefs

import (
	"os"
	"path/filepath"
	"testing"
)

func TestWriteUnderRoot(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		relPath string
		wantErr bool
	}{
		{name: "valid_root_file", relPath: "main.go"},
		{name: "valid_nested_file", relPath: "internal/pkg/store.go"},
		{name: "reject_parent_escape", relPath: "../secret.txt", wantErr: true},
		{name: "reject_nested_escape", relPath: "a/../../secret.txt", wantErr: true},
		{name: "reject_absolute_path", relPath: "/etc/passwd", wantErr: true},
		{name: "reject_backslash", relPath: `a\b.go`, wantErr: true},
		{name: "reject_nul_byte", relPath: "a\x00b.go", wantErr: true},
		{name: "reject_empty_path", relPath: "", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			root := t.TempDir()
			err := WriteUnderRoot(root, tc.relPath, []byte("ok"), 0o600)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("expected error for %q, got nil", tc.relPath)
				}
				return
			}
			if err != nil {
				t.Fatalf("unexpected error for %q: %v", tc.relPath, err)
			}
			got, readErr := os.ReadFile(filepath.Join(root, filepath.FromSlash(tc.relPath)))
			if readErr != nil || string(got) != "ok" {
				t.Fatalf("read back = %q, %v", got, readErr)
			}
		})
	}
}
