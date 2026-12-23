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

func TestMigrate042DropDiscussionsAndFollowups(t *testing.T) {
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
	schema := "krakozhia_mig042_" + hex.EncodeToString(raw[:])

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

	// Run full migrations, then downgrade schema back to pre-042 shape to test data normalization and constraint updates.
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("initial Migrate: %v", err)
	}
	pre042SQL := `
		DELETE FROM schema_migrations WHERE version = '042_drop_discussions_and_followups.sql';
		ALTER TABLE review_revisions ADD COLUMN reading_order JSONB NOT NULL DEFAULT '[]'::jsonb;
		ALTER TABLE review_files ADD COLUMN viewed BOOLEAN NOT NULL DEFAULT FALSE;
		ALTER TABLE review_findings ADD COLUMN main_agent_rebuttals INT NOT NULL DEFAULT 0;
		CREATE TABLE review_comments (id BIGSERIAL PRIMARY KEY);
		CREATE TABLE review_finding_messages (id BIGSERIAL PRIMARY KEY);
		ALTER TABLE review_audit_prompt_history
			ADD COLUMN finding_id BIGINT,
			ADD COLUMN message_id BIGINT REFERENCES review_finding_messages(id) ON DELETE SET NULL;
		ALTER TABLE review_audits DROP CONSTRAINT review_audits_status_check;
		ALTER TABLE review_audits ADD CONSTRAINT review_audits_status_check CHECK (status IN (
			'queued', 'reviewing', 'awaiting_triage', 'rebuttal_running', 'awaiting_human', 'fixes_approved', 'completed', 'failed', 'cancelled'
		));
		ALTER TABLE review_findings DROP CONSTRAINT review_findings_triage_status_check;
		ALTER TABLE review_findings ADD CONSTRAINT review_findings_triage_status_check CHECK (
			triage_status IN ('pending', 'confirmed', 'disputed', 'dismissed')
		);
		ALTER TABLE review_audit_prompt_history DROP CONSTRAINT review_audit_prompt_history_phase_check;
		ALTER TABLE review_audit_prompt_history ADD CONSTRAINT review_audit_prompt_history_phase_check CHECK (
			phase IN ('pass1', 'planner', 'synthesizer', 'followup')
		);
		INSERT INTO reviews (id, project, title, status) VALUES ('rev_042', 'proj', 'Legacy 042', 'open');
		INSERT INTO review_revisions (review_id, revision, status, summary_md) VALUES ('rev_042', 1, 'ready', 'sum');
		INSERT INTO review_audits (id, review_id, revision, mode, status) VALUES ('aud_042', 'rev_042', 1, 'full', 'rebuttal_running');
		INSERT INTO review_findings (audit_id, review_id, revision, reviewer, severity, title, body_md, triage_status)
			VALUES ('aud_042', 'rev_042', 1, 'agy', 'low', 'T', 'B', 'disputed');
		INSERT INTO review_audit_prompt_history (audit_id, node_key, phase, attempt, prompt_md)
			VALUES ('aud_042', 'agy:general', 'followup', 1, 'old followup'),
			       ('aud_042', 'agy:general', 'pass1', 1, 'keep pass1');
	`
	if err := s.Exec(ctx, pre042SQL); err != nil {
		t.Fatalf("seed pre-042 schema: %v", err)
	}
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate 042: %v", err)
	}
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("second Migrate 042: %v", err)
	}

	aud, err := s.GetReviewAudit(ctx, "rev_042", "aud_042")
	if err != nil {
		t.Fatalf("GetReviewAudit: %v", err)
	}
	if aud.Audit.Status != store.AuditStatusAwaitingTriage {
		t.Fatalf("migrated audit status = %q, want %q", aud.Audit.Status, store.AuditStatusAwaitingTriage)
	}
	if len(aud.Findings) != 1 || aud.Findings[0].TriageStatus != store.FindingTriagePending {
		t.Fatalf("migrated findings = %+v, want 1 pending finding", aud.Findings)
	}
	hist, err := s.ListReviewAuditPromptHistory(ctx, "rev_042", "aud_042")
	if err != nil || len(hist) != 1 || hist[0].Phase != store.ReviewAuditPromptPhasePass1 {
		t.Fatalf("migrated prompt history = %+v err=%v, want only pass1 entry", hist, err)
	}

	for _, droppedTbl := range []string{"review_comments", "review_finding_messages"} {
		if err := s.Exec(ctx, "SELECT 1 FROM "+droppedTbl+" LIMIT 0"); err == nil {
			t.Fatalf("expected table %s dropped", droppedTbl)
		}
	}
	for _, stmt := range []string{
		"SELECT reading_order FROM review_revisions LIMIT 0",
		"SELECT viewed FROM review_files LIMIT 0",
		"SELECT main_agent_rebuttals FROM review_findings LIMIT 0",
		"SELECT finding_id FROM review_audit_prompt_history LIMIT 0",
		"SELECT message_id FROM review_audit_prompt_history LIMIT 0",
	} {
		if err := s.Exec(ctx, stmt); err == nil {
			t.Fatalf("expected dropped column query to fail: %s", stmt)
		}
	}
	for _, badStmt := range []string{
		"UPDATE review_audits SET status = 'rebuttal_running' WHERE id = 'aud_042'",
		"UPDATE review_findings SET triage_status = 'disputed' WHERE audit_id = 'aud_042'",
		"INSERT INTO review_audit_prompt_history (audit_id, node_key, phase, attempt, prompt_md) VALUES ('aud_042', 'agy:general', 'followup', 2, 'bad')",
	} {
		if err := s.Exec(ctx, badStmt); err == nil {
			t.Fatalf("expected CHECK constraint rejection: %s", badStmt)
		}
	}
}
