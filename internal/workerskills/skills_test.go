package workerskills

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

type fakeSkillFetcher struct {
	mu      sync.Mutex
	details map[string]store.ReviewSkillDetail
}

func (f *fakeSkillFetcher) GetReviewSkill(_ context.Context, name string) (store.ReviewSkillDetail, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	d, ok := f.details[name]
	if !ok {
		return store.ReviewSkillDetail{}, store.ErrNotFound
	}
	return d, nil
}

func makeTestSkill(name, body string) store.ReviewSkillDetail {
	content := []byte("---\nname: " + name + "\ndescription: " + body + "\n---\n# " + name + "\n" + body + "\n")
	sum := sha256.Sum256(content)
	files := []store.ReviewSkillFile{{
		RelPath: "SKILL.md",
		Content: content,
		SHA256:  hex.EncodeToString(sum[:]),
	}}
	hash := store.ComputeReviewSkillContentHash(files, "")
	return store.ReviewSkillDetail{
		Skill: store.ReviewSkill{
			Name:        name,
			Description: body,
			ContentHash: hash,
			Enabled:     true,
			FileCount:   len(files),
		},
		Files: files,
	}
}

func TestDefaultHostSkillRootsIgnoresHome(t *testing.T) {
	t.Setenv("HOME", t.TempDir())

	if got := DefaultHostSkillRoots(nil); len(got) != 0 {
		t.Fatalf("DefaultHostSkillRoots(nil) = %+v, want empty slice", got)
	}
	got := DefaultHostSkillRoots([]string{" /custom ", ""})
	if len(got) != 1 || got[0].Dir != "/custom" || got[0].FromUserAgents {
		t.Fatalf("DefaultHostSkillRoots([\" /custom \", \"\"]) = %+v, want single /custom root", got)
	}
}

func TestRenderHostSkillsCatalog(t *testing.T) {
	t.Parallel()

	catalog := RenderHostSkillsCatalog("/ref/KRAKOZHIA_SKILL.md", []string{"/skills"}, []HostSkillEntry{
		{Name: "use-modern-go", SkillFile: "/skills/use-modern-go/SKILL.md", Description: "Modern Go."},
	}, defaultReviewCatalogIntro)
	if !strings.Contains(catalog, defaultReviewCatalogIntro) || !strings.Contains(catalog, "`use-modern-go`") {
		t.Fatalf("unexpected catalog:\n%s", catalog)
	}
}

func TestValidateSkillDirName(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		input   string
		wantErr bool
	}{
		{name: "valid", input: "use-modern-go"},
		{name: "empty", input: "", wantErr: true},
		{name: "dot", input: ".", wantErr: true},
		{name: "dotdot", input: "..", wantErr: true},
		{name: "slash", input: "a/b", wantErr: true},
		{name: "backslash", input: `a\b`, wantErr: true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := validateSkillDirName(tc.input)
			if (err != nil) != tc.wantErr {
				t.Fatalf("validateSkillDirName(%q) err=%v, wantErr=%v", tc.input, err, tc.wantErr)
			}
		})
	}
}

func TestMaterializeDBSkillsExternalLeaseAndOrphanCleanup(t *testing.T) {
	t.Parallel()

	const leaseMaxAge = 35 * time.Minute
	workRoot := filepath.Join(t.TempDir(), "work")
	dV1 := makeTestSkill("lease-skill", "v1")
	dV2 := makeTestSkill("lease-skill", "v2")
	skillParent := filepath.Join(workRoot, SkillCacheDirName, "lease-skill")

	fetcher := &fakeSkillFetcher{details: map[string]store.ReviewSkillDetail{"lease-skill": dV1}}
	pins1, _, err := MaterializeDBSkills(t.Context(), fetcher, func(error) bool { return false }, workRoot, []store.ReviewSkill{dV1.Skill}, leaseMaxAge)
	if err != nil {
		t.Fatalf("materialize v1: %v", err)
	}
	extLease := filepath.Join(skillParent, SkillCacheLeasePrefix+dV1.Skill.ContentHash+"-external")
	if err := os.WriteFile(extLease, nil, 0o600); err != nil {
		t.Fatalf("write external lease: %v", err)
	}
	orphanTmp := filepath.Join(skillParent, SkillCacheTmpPrefix+"orphan")
	if err := os.MkdirAll(orphanTmp, 0o700); err != nil {
		t.Fatalf("mkdir orphan tmp: %v", err)
	}
	oldTime := time.Now().Add(-10 * time.Minute)
	if err := os.Chtimes(orphanTmp, oldTime, oldTime); err != nil {
		t.Fatalf("chtimes orphan tmp: %v", err)
	}

	fetcher.mu.Lock()
	fetcher.details["lease-skill"] = dV2
	fetcher.mu.Unlock()
	pins2, _, err := MaterializeDBSkills(t.Context(), fetcher, func(error) bool { return false }, workRoot, []store.ReviewSkill{dV2.Skill}, leaseMaxAge)
	if err != nil {
		t.Fatalf("materialize v2: %v", err)
	}
	t.Cleanup(func() { ReleaseDBSkillPins(pins2, leaseMaxAge) })
	ReleaseDBSkillPins(pins1, leaseMaxAge)

	if _, err := os.Stat(filepath.Join(skillParent, dV1.Skill.ContentHash)); err != nil {
		t.Fatalf("expected external lease to protect H1 dir, err=%v", err)
	}
	if _, err := os.Stat(orphanTmp); !os.IsNotExist(err) {
		t.Fatalf("expected old orphan .tmp dir removed, err=%v", err)
	}

	expired := time.Now().Add(-(leaseMaxAge + time.Minute))
	if err := os.Chtimes(extLease, expired, expired); err != nil {
		t.Fatalf("chtimes ext lease: %v", err)
	}
	skillCacheMu.Lock()
	trashDirs := stageStaleSkillTrashLocked(skillParent, dV2.Skill.ContentHash, leaseMaxAge)
	skillCacheMu.Unlock()
	for _, p := range trashDirs {
		RemoveReadOnlyTree(p)
	}
	if _, err := os.Stat(filepath.Join(skillParent, dV1.Skill.ContentHash)); !os.IsNotExist(err) {
		t.Fatalf("expected H1 removed after external lease expired, err=%v", err)
	}
	if _, err := os.Stat(extLease); !os.IsNotExist(err) {
		t.Fatalf("expected expired lease file removed, err=%v", err)
	}
}
