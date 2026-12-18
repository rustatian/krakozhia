package note_test

import (
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"runtime"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/note"
)

func TestScanDir(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name         string
		files        map[string]string
		wantIDs      []string
		wantTypes    map[string]string
		wantDescs    map[string]string
		wantUpdated  map[string]string
		wantWarnings int
	}{
		{
			name: "parses nested metadata and skips MEMORY.md",
			files: map[string]string{
				"-home-valery/memory/MEMORY.md": "# Index\nShould be skipped\n",
				"-home-valery/memory/nested-note.md": `---
name: nested-note
description: "Double quoted with \"inner\" quotes"
metadata:
  node_type: memory
  type: reference
  modified: 2026-09-21T10:56:45Z
---
Body line.
`,
				"-home-valery/memory/single-quoted.md": `---
name: single-quoted
description: 'It''s fine <tag>'
type: feedback
modified: 2026-10-05
---
Remember this.
`,
			},
			wantIDs: []string{
				"-home-valery/nested-note",
				"-home-valery/single-quoted",
			},
			wantTypes: map[string]string{
				"-home-valery/nested-note":   "reference",
				"-home-valery/single-quoted": "feedback",
			},
			wantDescs: map[string]string{
				"-home-valery/nested-note":   `Double quoted with "inner" quotes`,
				"-home-valery/single-quoted": "It's fine <tag>",
			},
			wantUpdated: map[string]string{
				"-home-valery/nested-note":   "2026-09-21",
				"-home-valery/single-quoted": "2026-10-05",
			},
			wantWarnings: 0,
		},
		{
			name: "skips missing frontmatter and invalid type with warnings",
			files: map[string]string{
				"-proj/memory/no-frontmatter.md": "Plain markdown without frontmatter.",
				"-proj/memory/bad-type.md": `---
name: bad-type
description: invalid type
type: secret_type
---
Body.
`,
				"-proj/memory/valid-fallback-mtime.md": `---
name: valid-fallback
description: uses file mtime
metadata:
  type: project
---
Details.
`,
			},
			wantIDs: []string{"-proj/valid-fallback-mtime"},
			wantTypes: map[string]string{
				"-proj/valid-fallback-mtime": "project",
			},
			wantWarnings: 2,
		},
		{
			name: "skips invalid utf-8 note while keeping discovered id and valid notes",
			files: map[string]string{
				"-proj/memory/bad-utf8.md": "---\nname: bad-utf8\ndescription: invalid utf8\ntype: project\n---\nSmart quote \xff end.\n",
				"-proj/memory/good.md":     "---\nname: good\ndescription: valid note\ntype: project\n---\nValid content.\n",
			},
			wantIDs: []string{"-proj/good"},
			wantTypes: map[string]string{
				"-proj/good": "project",
			},
			wantWarnings: 1,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			root := t.TempDir()
			for rel, body := range tc.files {
				full := filepath.Join(root, rel)
				if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
					t.Fatalf("mkdir: %v", err)
				}
				if err := os.WriteFile(full, []byte(body), 0o600); err != nil {
					t.Fatalf("write: %v", err)
				}
			}

			scan := note.ScanDir(root)
			if scan.Incomplete {
				t.Fatalf("ScanDir Incomplete = true, want false (warnings=%v)", scan.Warnings)
			}
			notes, warns := scan.Notes, scan.Warnings
			if len(warns) != tc.wantWarnings {
				t.Fatalf("warnings = %d (%v), want %d", len(warns), warns, tc.wantWarnings)
			}
			for rel := range tc.files {
				if filepath.Base(rel) == "MEMORY.md" {
					continue
				}
				slug := filepath.Dir(filepath.Dir(rel))
				stem := filepath.Base(rel)
				id := slug + "/" + stem[:len(stem)-3]
				if !scan.DiscoveredIDs[id] {
					t.Fatalf("DiscoveredIDs missing %q: %+v", id, scan.DiscoveredIDs)
				}
			}
			if len(notes) != len(tc.wantIDs) {
				t.Fatalf("len(notes) = %d, want %d", len(notes), len(tc.wantIDs))
			}
			for i, wantID := range tc.wantIDs {
				n := notes[i]
				if n.ID != wantID {
					t.Fatalf("notes[%d].ID = %q, want %q", i, n.ID, wantID)
				}
				if wt, ok := tc.wantTypes[wantID]; ok && n.NoteType != wt {
					t.Fatalf("%s type = %q, want %q", wantID, n.NoteType, wt)
				}
				if wd, ok := tc.wantDescs[wantID]; ok && n.Description != wd {
					t.Fatalf("%s desc = %q, want %q", wantID, n.Description, wd)
				}
				if wu, ok := tc.wantUpdated[wantID]; ok {
					if got := n.UpdatedAt.UTC().Format(time.DateOnly); got != wu {
						t.Fatalf("%s updated = %q, want %q", wantID, got, wu)
					}
				}
				sum := sha256.Sum256([]byte(n.Content))
				if n.ContentHash != hex.EncodeToString(sum[:]) {
					t.Fatalf("%s hash mismatch", wantID)
				}
			}
		})
	}
}

func TestScanDirIncompleteOnUnavailablePaths(t *testing.T) {
	t.Parallel()

	t.Run("missing projects root sets Incomplete", func(t *testing.T) {
		t.Parallel()
		scan := note.ScanDir(filepath.Join(t.TempDir(), "missing"))
		if !scan.Incomplete || len(scan.Warnings) == 0 {
			t.Fatalf("got Incomplete=%v warnings=%v, want Incomplete=true with warning", scan.Incomplete, scan.Warnings)
		}
	})

	t.Run("unreadable memory directory sets Incomplete", func(t *testing.T) {
		t.Parallel()
		if runtime.GOOS == "windows" {
			t.Skip("Windows chmod does not revoke directory read permissions")
		}
		if os.Geteuid() == 0 {
			t.Skip("root ignores chmod 000 directory permissions")
		}
		root := t.TempDir()
		memDir := filepath.Join(root, "-proj", "memory")
		if err := os.MkdirAll(memDir, 0o755); err != nil {
			t.Fatalf("mkdir: %v", err)
		}
		if err := os.WriteFile(filepath.Join(memDir, "n.md"), []byte("---\nname: n\ndescription: d\ntype: project\n---\nbody\n"), 0o600); err != nil {
			t.Fatalf("write: %v", err)
		}
		if err := os.Chmod(memDir, 0o000); err != nil {
			t.Fatalf("chmod: %v", err)
		}
		t.Cleanup(func() { _ = os.Chmod(memDir, 0o755) })

		scan := note.ScanDir(root)
		if !scan.Incomplete || len(scan.Warnings) == 0 {
			t.Fatalf("got Incomplete=%v warnings=%v, want Incomplete=true with warning", scan.Incomplete, scan.Warnings)
		}
	})

	t.Run("dangling memory symlink sets Incomplete", func(t *testing.T) {
		t.Parallel()
		root := t.TempDir()
		projDir := filepath.Join(root, "-proj")
		if err := os.MkdirAll(projDir, 0o755); err != nil {
			t.Fatalf("mkdir: %v", err)
		}
		if err := os.Symlink(filepath.Join(root, "unmounted-target"), filepath.Join(projDir, "memory")); err != nil {
			if runtime.GOOS == "windows" {
				t.Skipf("symlink unavailable on Windows: %v", err)
			}
			t.Fatalf("symlink: %v", err)
		}
		scan := note.ScanDir(root)
		if !scan.Incomplete || len(scan.Warnings) == 0 {
			t.Fatalf("got Incomplete=%v warnings=%v, want Incomplete=true with warning", scan.Incomplete, scan.Warnings)
		}
	})
}

func TestLocalPath(t *testing.T) {
	t.Parallel()

	projectsRoot := filepath.Join(t.TempDir(), "projects")
	pathCases := []struct {
		name    string
		project string
		noteID  string
		want    string
	}{
		{
			name:    "valid note path",
			project: "-home-valery",
			noteID:  "-home-valery/gpu-reset",
			want:    filepath.Join(projectsRoot, "-home-valery", "memory", "gpu-reset.md"),
		},
		{
			name:    "canonical project with slug-prefixed note id",
			project: "krakozhia",
			noteID:  "-home-valery-projects-krakozhia/gpu-reset",
			want:    filepath.Join(projectsRoot, "-home-valery-projects-krakozhia", "memory", "gpu-reset.md"),
		},
		{
			name:    "rejects traversal",
			project: "..",
			noteID:  "../escape",
			want:    "",
		},
		{
			name:    "rejects slash in stem",
			project: "-home-valery",
			noteID:  "-home-valery/sub/note",
			want:    "",
		},
	}

	for _, tc := range pathCases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := note.LocalPath(projectsRoot, tc.project, tc.noteID); got != tc.want {
				t.Fatalf("LocalPath = %q, want %q", got, tc.want)
			}
		})
	}
}
