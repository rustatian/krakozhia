package reviewwf

import (
	"strings"
	"testing"
)

func TestBasePromptTemplatesUseSharedBuildersAndRules(t *testing.T) {
	t.Parallel()

	templates := BasePromptTemplates()
	if len(templates) != 3 {
		t.Fatalf("len(BasePromptTemplates()) = %d, want 3", len(templates))
	}
	wantByID := map[string][]string{
		"full-audit": {
			"get_resources",
			"database-backed review skills",
			"HOST_SKILLS.md",
			"Host skill directories (read-only):",
			"## Global Instructions (from krakozhia)",
		},
		"delta-audit": {
			"get_resources",
			"database-backed review skills",
			"PRIOR_TRIAGE.md",
			"Host skill directories (read-only):",
			"Previous revision <base_revision> snapshot (read-only):",
		},
		"finding-followup": {
			"Read-only snapshot:",
			"Global instructions (AGENTS.md):",
			"Linked design document",
			"Active krakozhia learnings",
			"Prior revision triage verdicts:",
			"Krakozhia skill:",
			"Available host skills catalog",
			"Host skill directories (read-only):",
			"## Global Instructions (from krakozhia)",
		},
	}
	for _, tpl := range templates {
		if tpl.Category != "review" {
			t.Fatalf("template %q category = %q, want review", tpl.ID, tpl.Category)
		}
		wants, ok := wantByID[tpl.ID]
		if !ok {
			t.Fatalf("unexpected template ID %q", tpl.ID)
		}
		for _, want := range wants {
			if !strings.Contains(tpl.BodyMD, want) {
				t.Fatalf("template %q missing %q:\n%s", tpl.ID, want, tpl.BodyMD)
			}
		}
	}
}
