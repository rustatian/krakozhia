package review

import (
	"context"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

type fakeSkillsSyncClient struct {
	remote  map[string]store.ReviewSkill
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

func (f *fakeSkillsSyncClient) UpsertReviewSkill(_ context.Context, in *store.UpsertReviewSkillInput) (store.ReviewSkill, error) {
	f.upserts = append(f.upserts, in)
	overlay := ""
	if in.OverlayMD != nil {
		overlay = *in.OverlayMD
	} else if prev, ok := f.remote[in.Name]; ok {
		overlay = prev.OverlayMD
	}
	sk := store.ReviewSkill{
		Name:        in.Name,
		OverlayMD:   overlay,
		ContentHash: store.ComputeReviewSkillInputHash(in.Files, overlay),
		Enabled:     true,
	}
	f.remote[in.Name] = sk
	return sk, nil
}

func (f *fakeSkillsSyncClient) DeleteReviewSkill(_ context.Context, name string) (bool, error) {
	f.deletes = append(f.deletes, name)
	_, ok := f.remote[name]
	delete(f.remote, name)
	return ok, nil
}

func TestDiscoverLocalSkillPackagesValidation(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	writeFile := func(rel, content string) {
		t.Helper()
		p := filepath.Join(root, rel)
		if err := os.MkdirAll(filepath.Dir(p), 0o700); err != nil {
			t.Fatalf("mkdir %s: %v", p, err)
		}
		if err := os.WriteFile(p, []byte(content), 0o600); err != nil {
			t.Fatalf("write %s: %v", p, err)
		}
	}

	writeFile("rust-review/SKILL.md", "---\nname: rust-review\ndescription: \"Audit Rust.\"\n---\n# Rust\n")
	writeFile("rust-review/references/guide.md", "ref")
	writeFile("rust-review/.DS_Store", "junk")
	writeFile("rust-review/.git/config", "ignore")
	writeFile("container-dir/nested/SKILL.md", "---\nname: nested\ndescription: \"Nested.\"\n---\n")
	writeFile("krakozhia/SKILL.md", "---\nname: krakozhia\ndescription: \"Bundled.\"\n---\n")
	writeFile("bad-name/SKILL.md", "---\nname: wrong\ndescription: \"Mismatch.\"\n---\n")
	writeFile("no-desc/SKILL.md", "---\nname: no-desc\n---\n")

	pkgs, single, err := discoverLocalSkillPackages(root, []string{"rust-review"})
	if err != nil {
		t.Fatalf("discoverLocalSkillPackages(rust-review): %v", err)
	}
	if single || len(pkgs) != 1 || len(pkgs[0].files) != 2 {
		t.Fatalf("unexpected package discovery: single=%v pkgs=%+v", single, pkgs)
	}

	if _, _, err := discoverLocalSkillPackages(root, []string{"bad-name"}); err == nil || !strings.Contains(err.Error(), "does not match") {
		t.Fatalf("expected name mismatch error, got %v", err)
	}
	if _, _, err := discoverLocalSkillPackages(root, []string{"no-desc"}); err == nil || !strings.Contains(err.Error(), "description") {
		t.Fatalf("expected missing description error, got %v", err)
	}
	if _, _, err := discoverLocalSkillPackages(root, []string{"container-dir"}); err == nil {
		t.Fatal("expected container-dir without top-level SKILL.md to fail when requested explicitly")
	}

	if runtime.GOOS != "windows" {
		symSingleDir := filepath.Join(t.TempDir(), "rust-review")
		if err := os.Symlink(filepath.Join(root, "rust-review"), symSingleDir); err != nil {
			t.Fatalf("symlink single skill dir: %v", err)
		}
		symPkgs, symSingle, err := discoverLocalSkillPackages(symSingleDir, nil)
		if err != nil {
			t.Fatalf("discoverLocalSkillPackages(symlink single): %v", err)
		}
		if !symSingle || len(symPkgs) != 1 || symPkgs[0].name != "rust-review" || len(symPkgs[0].files) != 2 {
			t.Fatalf("unexpected symlink single discovery: single=%v pkgs=%+v", symSingle, symPkgs)
		}

		symDir := filepath.Join(root, "sym-skill")
		writeFile("sym-skill/SKILL.md", "---\nname: sym-skill\ndescription: \"Has symlink.\"\n---\n")
		if err := os.Symlink(filepath.Join(root, "rust-review", "SKILL.md"), filepath.Join(symDir, "escape.md")); err != nil {
			t.Fatalf("symlink: %v", err)
		}
		if _, _, err := discoverLocalSkillPackages(root, []string{"sym-skill"}); err == nil || !strings.Contains(err.Error(), "symlink") {
			t.Fatalf("expected nested symlink error, got %v", err)
		}
	}
}

func TestSyncLocalSkillsHashSkipDryRunAndPrune(t *testing.T) {
	t.Parallel()

	skillFiles := []store.ReviewSkillFileInput{
		{RelPath: "SKILL.md", Content: []byte("---\nname: go-review\ndescription: \"Go.\"\n---\n")},
	}
	pkgs := []localSkillPackage{{name: "go-review", files: skillFiles}}
	client := &fakeSkillsSyncClient{remote: map[string]store.ReviewSkill{}}

	// Dry run creates nothing.
	dry, err := syncLocalSkills(t.Context(), client, pkgs, syncOptions{dryRun: true})
	if err != nil {
		t.Fatalf("sync dry-run: %v", err)
	}
	if dry.Created != 1 || len(client.upserts) != 0 {
		t.Fatalf("unexpected dry-run summary=%+v upserts=%d", dry, len(client.upserts))
	}

	// First real sync creates skill.
	first, err := syncLocalSkills(t.Context(), client, pkgs, syncOptions{overlayMD: "Check ctx.", overlaySet: true})
	if err != nil {
		t.Fatalf("first sync: %v", err)
	}
	if first.Created != 1 || len(client.upserts) != 1 {
		t.Fatalf("unexpected first sync summary=%+v upserts=%d", first, len(client.upserts))
	}

	// Second sync without --overlay preserves remote overlay and skips unchanged upload.
	second, err := syncLocalSkills(t.Context(), client, pkgs, syncOptions{})
	if err != nil {
		t.Fatalf("second sync: %v", err)
	}
	if second.Unchanged != 1 || len(client.upserts) != 1 {
		t.Fatalf("expected unchanged skip, got summary=%+v upserts=%d", second, len(client.upserts))
	}

	// Sync with explicit empty overlay clears overlay_md.
	cleared, err := syncLocalSkills(t.Context(), client, pkgs, syncOptions{overlayMD: "", overlaySet: true})
	if err != nil {
		t.Fatalf("clear overlay sync: %v", err)
	}
	if cleared.Updated != 1 || len(client.upserts) != 2 || client.upserts[1].OverlayMD == nil || *client.upserts[1].OverlayMD != "" {
		t.Fatalf("expected overlay clear update, got summary=%+v upserts=%+v", cleared, client.upserts)
	}

	// Add stale remote skill and verify prune deletes it.
	client.remote["stale-skill"] = store.ReviewSkill{Name: "stale-skill", ContentHash: strings.Repeat("a", 64)}
	pruned, err := syncLocalSkills(t.Context(), client, pkgs, syncOptions{prune: true})
	if err != nil {
		t.Fatalf("prune sync: %v", err)
	}
	if pruned.Deleted != 1 || len(client.deletes) != 1 || client.deletes[0] != "stale-skill" {
		t.Fatalf("unexpected prune result summary=%+v deletes=%v", pruned, client.deletes)
	}
}

func TestSkillsSyncPruneGuard(t *testing.T) {
	t.Parallel()

	root := t.TempDir()
	skillDir := filepath.Join(root, "go-review")
	if err := os.MkdirAll(skillDir, 0o700); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	if err := os.WriteFile(filepath.Join(skillDir, "SKILL.md"), []byte("---\nname: go-review\ndescription: \"Go.\"\n---\n"), 0o600); err != nil {
		t.Fatalf("write: %v", err)
	}

	cmd := newSkillsSyncCmd(nil)
	cmd.SetArgs([]string{"--from", root, "--only", "go-review", "--prune"})
	if err := cmd.Execute(); err == nil || !strings.Contains(err.Error(), "--prune cannot be combined") {
		t.Fatalf("expected --prune guard error, got %v", err)
	}

	singleCmd := newSkillsSyncCmd(nil)
	singleCmd.SetArgs([]string{"--from", skillDir, "--prune"})
	if err := singleCmd.Execute(); err == nil || !strings.Contains(err.Error(), "--prune cannot be combined") {
		t.Fatalf("expected single-skill --prune guard error, got %v", err)
	}
}
