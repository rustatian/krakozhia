package reviewwf

import (
	"strings"
	"testing"
)

func TestBasePromptTemplatesUseSharedBuildersAndRules(t *testing.T) {
	t.Parallel()

	templates := BasePromptTemplates()
	if len(templates) != 10 {
		t.Fatalf("len(BasePromptTemplates()) = %d, want 10", len(templates))
	}
	wantByID := map[string]struct {
		category string
		markers  []string
	}{
		"full-audit": {
			category: "review",
			markers:  []string{"DESIGN_DOC.md", "database-backed review skills", "HOST_SKILLS.md", "Host skill directories (read-only):"},
		},
		"delta-audit": {
			category: "review",
			markers:  []string{"DESIGN_DOC.md", "database-backed review skills", "PRIOR_TRIAGE.md", "Host skill directories (read-only):", "Previous revision <base_revision> snapshot (read-only):"},
		},
		"finding-followup": {
			category: "review",
			markers:  []string{"Read-only snapshot:", "Design document:", "Prior revision triage verdicts:", "Krakozhia skill:", "Available host skills catalog", "Host skill directories (read-only):"},
		},
		"review-planner": {
			category: "review",
			markers:  []string{"Stage 0 Gate Summary", "Fixed Specialist Lens Catalog", "Candidate Review Skills", "Planner Rules:"},
		},
		"review-synthesizer": {
			category: "review",
			markers:  []string{"Raw findings JSON (read-only):", "Synthesizer Rules:"},
		},
		"lens-correctness-security": {
			category: "review-lens",
			markers:  []string{"Specialist Lens Scope", "Target Bundles:", "Assigned Skills:", "Planner Risk Focus", "Specialist Rules:"},
		},
		"lens-standards-simplification": {
			category: "review-lens",
			markers:  []string{"Specialist Lens Scope", "Specialist Rules:"},
		},
		"lens-tests-verification": {
			category: "review-lens",
			markers:  []string{"Specialist Lens Scope", "Specialist Rules:"},
		},
		"lens-performance-systems": {
			category: "review-lens",
			markers:  []string{"Specialist Lens Scope", "Specialist Rules:"},
		},
		"lens-infra-ops": {
			category: "review-lens",
			markers:  []string{"Specialist Lens Scope", "Specialist Rules:"},
		},
	}
	for _, tpl := range templates {
		want, ok := wantByID[tpl.ID]
		if !ok {
			t.Fatalf("unexpected template ID %q", tpl.ID)
		}
		if tpl.Category != want.category {
			t.Fatalf("template %q category = %q, want %q", tpl.ID, tpl.Category, want.category)
		}
		for _, marker := range want.markers {
			if !strings.Contains(tpl.BodyMD, marker) {
				t.Fatalf("template %q missing %q:\n%s", tpl.ID, marker, tpl.BodyMD)
			}
		}
	}
}

func TestBuildSynthesizerPromptIncludesRawFindingsPath(t *testing.T) {
	t.Parallel()

	prompt := BuildSynthesizerPrompt(&SynthesizerPromptInput{
		Audit: AuditPromptInput{
			ReviewID:            "rev_1",
			Title:               "Test",
			Revision:            1,
			Project:             "krakozhia",
			Branch:              "feat/a",
			BaseRef:             "main",
			SnapshotDir:         "/tmp/snap",
			KrakozhiaSkillPath:  "/tmp/skill.md",
			HostSkillsPath:      "/tmp/HOST_SKILLS.md",
			HostSkillCountLabel: "1",
		},
		RawFindingCount: 3,
		RawFindingsPath: "/tmp/RAW_FINDINGS.json",
	})
	if !strings.Contains(prompt, "- Raw findings JSON (read-only): /tmp/RAW_FINDINGS.json") {
		t.Fatalf("expected raw findings path in prompt:\n%s", prompt)
	}
}
