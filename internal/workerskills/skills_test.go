package workerskills

import (
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestRenderHelpersAcceptCustomIntros(t *testing.T) {
	t.Parallel()

	catalog := RenderHostSkillsCatalog("/ref/KRAKOZHIA_SKILL.md", []string{"/skills"}, []HostSkillEntry{
		{Name: "use-modern-go", SkillFile: "/skills/use-modern-go/SKILL.md", Description: "Modern Go."},
	}, DefaultTutorialCatalogIntro)
	if !strings.Contains(catalog, DefaultTutorialCatalogIntro) || !strings.Contains(catalog, "`use-modern-go`") {
		t.Fatalf("unexpected catalog:\n%s", catalog)
	}

	learnings := RenderActiveLearningsMD("krakozhia", []store.Learning{
		{ID: "rule-1", Category: "engineering", Title: "Rule", Content: "Follow it."},
	}, DefaultTutorialLearningsIntro)
	if !strings.Contains(learnings, DefaultTutorialLearningsIntro) || !strings.Contains(learnings, "`rule-1`") {
		t.Fatalf("unexpected learnings:\n%s", learnings)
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
			_, err := ValidateSkillDirName(tc.input)
			if (err != nil) != tc.wantErr {
				t.Fatalf("ValidateSkillDirName(%q) err=%v, wantErr=%v", tc.input, err, tc.wantErr)
			}
		})
	}
}
