package store_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"os"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func openTestStore(t *testing.T) *store.Store {
	t.Helper()
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_test_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema %s: %v", schema, err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	s, err := store.OpenWithSearchPath(ctx, dsn, schema)
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	// Verify second Migrate call is idempotent.
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("second Migrate: %v", err)
	}
	return s
}

func TestMigrateFromLegacyV40ToReviewsOnly(t *testing.T) {
	dsn := os.Getenv("KRAKOZHIA_TEST_DSN")
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN is not set")
	}

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand: %v", err)
	}
	schema := "krakozhia_mig_" + hex.EncodeToString(raw[:])

	admin, err := store.Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := admin.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		admin.Close()
		t.Fatalf("create schema: %v", err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.WithoutCancel(t.Context()), 15*time.Second)
		defer cleanCancel()
		_ = admin.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		admin.Close()
	})

	s, err := store.OpenWithSearchPath(ctx, dsn, schema)
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	// Simulate a legacy v40 database with non-review tables and reviews.design_doc_id.
	legacyDDL := `
		CREATE TABLE schema_migrations (version TEXT PRIMARY KEY, applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW());
		INSERT INTO schema_migrations (version) VALUES ('040_github_webhooks_live.sql');
		CREATE TABLE documents (id TEXT PRIMARY KEY, title TEXT NOT NULL);
		CREATE TABLE notes (id TEXT PRIMARY KEY);
		CREATE TABLE benchmarks (id BIGSERIAL PRIMARY KEY);
		CREATE TABLE learnings (id TEXT PRIMARY KEY);
		CREATE TABLE resources (id TEXT PRIMARY KEY);
		CREATE TABLE tutorials (id TEXT PRIMARY KEY);
		CREATE TABLE github_repos (full_name TEXT PRIMARY KEY);
		CREATE TABLE project_aliases (alias TEXT PRIMARY KEY, canonical TEXT NOT NULL);
		CREATE TABLE review_why_notes (id BIGSERIAL PRIMARY KEY);
		CREATE TABLE reviews (
			id TEXT PRIMARY KEY,
			project TEXT NOT NULL,
			repo_full_name TEXT NOT NULL DEFAULT '',
			title TEXT NOT NULL,
			branch TEXT NOT NULL DEFAULT '',
			base_ref TEXT NOT NULL DEFAULT '',
			base_sha TEXT NOT NULL DEFAULT '',
			design_doc_id TEXT REFERENCES documents(id) ON DELETE SET NULL,
			status TEXT NOT NULL DEFAULT 'draft',
			current_revision INT NOT NULL DEFAULT 1,
			created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
			updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
		);
		INSERT INTO documents (id, title) VALUES ('proj/spec', 'Legacy Spec');
		INSERT INTO reviews (id, project, title, design_doc_id, status) VALUES ('rev_legacy', 'proj', 'Legacy review', 'proj/spec', 'open');
		CREATE INDEX reviews_design_doc_idx ON reviews (design_doc_id) WHERE design_doc_id IS NOT NULL;
	`
	if err := s.Exec(ctx, legacyDDL); err != nil {
		t.Fatalf("seed legacy schema: %v", err)
	}
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate legacy DB: %v", err)
	}
	// Idempotent second run.
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("second Migrate legacy DB: %v", err)
	}

	got, err := s.GetReviewSummary(ctx, "rev_legacy")
	if err != nil {
		t.Fatalf("GetReviewSummary after migrate: %v", err)
	}
	if got.ID != "rev_legacy" || got.Project != "proj" || got.DesignDocMD != "" || got.Status != store.ReviewStatusOpen {
		t.Fatalf("unexpected migrated review: %+v", got)
	}

	// Ensure legacy tables were dropped.
	for _, tbl := range []string{"documents", "notes", "benchmarks", "learnings", "resources", "tutorials", "github_repos", "project_aliases", "review_why_notes"} {
		if err := s.Exec(ctx, "SELECT 1 FROM "+tbl+" LIMIT 0"); err == nil {
			t.Fatalf("expected legacy table %s to be dropped", tbl)
		}
	}
	// Ensure design_doc_id column was dropped and design_doc_md exists.
	if err := s.Exec(ctx, "SELECT design_doc_id FROM reviews LIMIT 0"); err == nil {
		t.Fatal("expected reviews.design_doc_id to be dropped")
	}
	if err := s.Exec(ctx, "SELECT design_doc_md FROM reviews LIMIT 0"); err != nil {
		t.Fatalf("expected reviews.design_doc_md to exist: %v", err)
	}
	// Ensure Stats works after migration.
	st, err := s.Stats(ctx)
	if err != nil {
		t.Fatalf("Stats: %v", err)
	}
	if st.Reviews != 1 {
		t.Fatalf("Stats().Reviews = %d, want 1", st.Reviews)
	}
}
