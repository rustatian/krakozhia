package grpcserver

import (
	"slices"
	"strings"
	"testing"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestGetMetaAndPrompts(t *testing.T) {
	t.Parallel()

	t.Run("unconfigured store reports metadata", func(t *testing.T) {
		t.Parallel()

		env := newGRPCTestEnv(t, server.Config{
			Version:   "0.9.1",
			PublicURL: "https://kb.example.com/",
		}, testGRPCToken)

		resp, err := env.ops.GetMeta(authedCtx(t.Context(), testGRPCToken), &pb.GetMetaRequest{})
		if err != nil {
			t.Fatalf("GetMeta: %v", err)
		}
		if resp.GetVersion() != "0.9.1" {
			t.Fatalf("version = %q, want 0.9.1", resp.GetVersion())
		}
		if resp.GetPublicUrl() != "https://kb.example.com" {
			t.Fatalf("public_url = %q, want https://kb.example.com", resp.GetPublicUrl())
		}
		if resp.GetTemporalEnabled() {
			t.Fatal("expected temporal_enabled false when AuditWorkflow is unset")
		}
		if resp.GetDatabaseStatus() != "unconfigured" {
			t.Fatalf("database_status = %q, want unconfigured", resp.GetDatabaseStatus())
		}
		if resp.GetStats() != nil {
			t.Fatalf("expected nil stats when store is unconfigured, got %+v", resp.GetStats())
		}
	})

	t.Run("prompts include categorized templates and builtin skill", func(t *testing.T) {
		t.Parallel()

		env := newGRPCTestEnv(t, server.Config{}, testGRPCToken)
		resp, err := env.ops.GetPrompts(authedCtx(t.Context(), testGRPCToken), &pb.GetPromptsRequest{})
		if err != nil {
			t.Fatalf("GetPrompts: %v", err)
		}
		if len(resp.GetTemplates()) == 0 {
			t.Fatal("expected non-empty prompt templates")
		}
		seenCategories := make(map[string]int)
		for _, tpl := range resp.GetTemplates() {
			if strings.TrimSpace(tpl.GetBodyMd()) == "" {
				t.Fatalf("template %q has empty body_md", tpl.GetId())
			}
			seenCategories[tpl.GetCategory()]++
		}
		for _, cat := range []string{"review", "review-lens"} {
			if seenCategories[cat] == 0 {
				t.Fatalf("missing category %q in templates (seen=%v)", cat, seenCategories)
			}
		}
		if len(resp.GetReviewSkills()) != 0 {
			t.Fatalf("expected empty review_skills when store is unconfigured, got %+v", resp.GetReviewSkills())
		}
		foundKrakozhia := slices.ContainsFunc(resp.GetSkills(), func(sk *pb.BuiltinInjectedSkill) bool {
			return sk.GetName() == "krakozhia" && strings.TrimSpace(sk.GetContentMd()) != ""
		})
		if !foundKrakozhia {
			t.Fatalf("expected builtin krakozhia skill in %+v", resp.GetSkills())
		}
	})
}

func TestOpsGetPromptsWithReviewSkillsIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{Store: st}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	skillFile := func(name, desc string) []store.ReviewSkillFileInput {
		return []store.ReviewSkillFileInput{
			{RelPath: "SKILL.md", Content: []byte("---\nname: " + name + "\ndescription: " + desc + "\n---\n# " + name + "\n")},
		}
	}
	if _, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:         "scoped-rust",
		Project:      new("rapira"),
		Languages:    new([]string{"rust"}),
		PathPatterns: new([]string{"crates/**"}),
		Lenses:       new([]string{"correctness-security"}),
		OverlayMD:    new("Focus on unsafe blocks."),
		Enabled:      new(true),
		Files:        skillFile("scoped-rust", "Audit Rust crates."),
	}); err != nil {
		t.Fatalf("UpsertReviewSkill scoped-rust: %v", err)
	}
	if _, err := st.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name:    "disabled-general",
		Enabled: new(false),
		Files:   skillFile("disabled-general", "Disabled rule."),
	}); err != nil {
		t.Fatalf("UpsertReviewSkill disabled-general: %v", err)
	}

	resp, err := env.ops.GetPrompts(ctx, &pb.GetPromptsRequest{})
	if err != nil {
		t.Fatalf("GetPrompts: %v", err)
	}
	if len(resp.GetReviewSkills()) != 2 {
		t.Fatalf("review_skills len = %d, want 2 (%+v)", len(resp.GetReviewSkills()), resp.GetReviewSkills())
	}

	var foundScoped, foundDisabled bool
	for _, sk := range resp.GetReviewSkills() {
		switch sk.GetName() {
		case "scoped-rust":
			foundScoped = true
			if !sk.GetEnabled() || !sk.GetHasOverlay() || sk.GetProject() != "rapira" ||
				!slices.Equal(sk.GetLanguages(), []string{"rust"}) ||
				!slices.Equal(sk.GetPathPatterns(), []string{"crates/**"}) ||
				!slices.Equal(sk.GetLenses(), []string{"correctness-security"}) ||
				sk.GetFileCount() != 1 || sk.GetTotalBytes() == 0 {
				t.Fatalf("unexpected scoped-rust summary: %+v", sk)
			}
		case "disabled-general":
			foundDisabled = true
			if sk.GetEnabled() || sk.GetHasOverlay() || sk.GetProject() != "" {
				t.Fatalf("unexpected disabled-general summary: %+v", sk)
			}
		}
	}
	if !foundScoped || !foundDisabled {
		t.Fatalf("foundScoped=%v foundDisabled=%v", foundScoped, foundDisabled)
	}
}

func TestOpsGetMetaIntegration(t *testing.T) {
	st := openGRPCTestStore(t)
	env := newGRPCTestEnv(t, server.Config{
		Store:   st,
		Version: "0.9.2",
	}, testGRPCToken)
	ctx := authedCtx(t.Context(), testGRPCToken)

	metaResp, err := env.ops.GetMeta(ctx, &pb.GetMetaRequest{})
	if err != nil {
		t.Fatalf("GetMeta: %v", err)
	}
	if metaResp.GetDatabaseStatus() != "ok" {
		t.Fatalf("database_status = %q, want ok", metaResp.GetDatabaseStatus())
	}
	if metaResp.GetStats() == nil || metaResp.GetStats().GetReviews() != 0 {
		t.Fatalf("unexpected stats: %+v", metaResp.GetStats())
	}
}
