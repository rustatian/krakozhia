package main

import (
	"encoding/json"
	"os"
	"testing"

	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
)

func TestHooksManifest(t *testing.T) {
	t.Parallel()

	rawHooks, err := os.ReadFile("hooks/hooks.json")
	if err != nil {
		t.Fatalf("read hooks.json: %v", err)
	}
	var hooks struct {
		Hooks map[string][]struct {
			Hooks []struct {
				Type    string   `json:"type"`
				Command string   `json:"command"`
				Args    []string `json:"args"`
				Timeout int      `json:"timeout"`
				Async   bool     `json:"async"`
			} `json:"hooks"`
		} `json:"hooks"`
	}
	if err := json.Unmarshal(rawHooks, &hooks); err != nil {
		t.Fatalf("unmarshal hooks.json: %v", err)
	}
	if len(hooks.Hooks["SessionStart"]) == 0 || len(hooks.Hooks["UserPromptSubmit"]) == 0 || len(hooks.Hooks["Stop"]) == 0 {
		t.Fatalf("expected SessionStart, UserPromptSubmit, and Stop hooks: %+v", hooks.Hooks)
	}
}

func TestBuildReviewAuditClientDisabled(t *testing.T) {
	t.Setenv("KRAKOZHIA_TEMPORAL_ADDRESS", "")

	auditWF, err := buildReviewAuditClient()
	if err != nil {
		t.Fatalf("buildReviewAuditClient: %v", err)
	}
	if auditWF != nil {
		t.Fatalf("expected nil auditWF when KRAKOZHIA_TEMPORAL_ADDRESS is empty, got %+v", auditWF)
	}

	var cfg server.Config
	setOptionalReviewDeps(&cfg, nil, auditWF)
	if cfg.ReviewBranchSyncer != nil {
		t.Fatalf("expected nil ReviewBranchSyncer, got %+v", cfg.ReviewBranchSyncer)
	}
	if cfg.AuditWorkflow != nil {
		t.Fatalf("expected nil AuditWorkflow interface, got %+v", cfg.AuditWorkflow)
	}

	srv := server.New(cfg)
	defer srv.Close()

	if srv.Reviews().HasAuditWorkflow() {
		t.Fatal("expected HasAuditWorkflow to be false when KRAKOZHIA_TEMPORAL_ADDRESS is empty")
	}

	var enabledCfg server.Config
	setOptionalReviewDeps(&enabledCfg, new(githubsync.BranchClient), new(reviewwf.Client))
	if enabledCfg.ReviewBranchSyncer == nil {
		t.Fatal("expected non-nil ReviewBranchSyncer when concrete client is non-nil")
	}
	if enabledCfg.AuditWorkflow == nil {
		t.Fatal("expected non-nil AuditWorkflow when concrete client is non-nil")
	}
	enabledSrv := server.New(enabledCfg)
	defer enabledSrv.Close()
	if !enabledSrv.Reviews().HasAuditWorkflow() {
		t.Fatal("expected HasAuditWorkflow to be true when concrete AuditWorkflow is non-nil")
	}
}
