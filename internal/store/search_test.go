package store

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"os"
	"strings"
	"testing"
	"time"
)

func openInternalTestStore(t *testing.T) (*Store, string) {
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
	schema := "krakozhia_int_" + hex.EncodeToString(raw[:])

	adminStore, err := Open(ctx, dsn)
	if err != nil {
		t.Fatalf("Open admin: %v", err)
	}
	if err := adminStore.Exec(ctx, fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema %s: %v", schema, err)
	}
	t.Cleanup(func() {
		cleanCtx, cleanCancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cleanCancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	s, err := OpenWithSearchPath(ctx, dsn, schema+",public")
	if err != nil {
		t.Fatalf("OpenWithSearchPath: %v", err)
	}
	t.Cleanup(s.Close)

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}
	return s, schema
}

func TestVectorHNSWIndexesAndIterativeScan(t *testing.T) {
	s, schema := openInternalTestStore(t)
	ctx := t.Context()

	wantIndexes := []string{
		"chunks_embedding_hnsw_idx",
		"notes_embedding_hnsw_idx",
		"github_items_embedding_hnsw_idx",
		"learnings_embedding_hnsw_idx",
		"resources_embedding_hnsw_idx",
	}
	for _, idxName := range wantIndexes {
		var indexDef string
		err := s.pool.QueryRow(ctx, `
			SELECT indexdef
			FROM pg_indexes
			WHERE schemaname = $1 AND indexname = $2`, schema, idxName).Scan(&indexDef)
		if err != nil {
			t.Fatalf("missing index %s: %v", idxName, err)
		}
		if !strings.Contains(strings.ToLower(indexDef), "using hnsw") {
			t.Fatalf("index %s definition %q does not use hnsw", idxName, indexDef)
		}
	}

	// Verify session-level iterative scan GUC is enabled on pooled connections.
	var iterScan string
	if err := s.pool.QueryRow(ctx, `SELECT '[1,2]'::vector IS NOT NULL`).Scan(new(bool)); err != nil {
		t.Fatalf("load vector library: %v", err)
	}
	if err := s.pool.QueryRow(ctx, `SHOW hnsw.iterative_scan`).Scan(&iterScan); err != nil {
		t.Fatalf("SHOW hnsw.iterative_scan: %v", err)
	}
	if iterScan != "relaxed_order" {
		t.Fatalf("hnsw.iterative_scan = %q, want relaxed_order", iterScan)
	}
}
