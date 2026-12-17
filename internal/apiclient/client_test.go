package apiclient

import (
	json "encoding/json/v2"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestClientGetReviewDetailLargeAndOverflow(t *testing.T) {
	t.Parallel()

	chunk := strings.Repeat("a", 200<<10)
	files := make([]store.ReviewFile, 24)
	for i := range files {
		files[i] = store.ReviewFile{
			Path:          filepath.Join("pkg", string(rune('a'+i))+".go"),
			ChangeType:    store.FileChangeModified,
			BeforeContent: chunk,
			AfterContent:  chunk,
		}
	}
	payload, err := json.Marshal(server.ReviewDetailResponse{
		URL:    "https://kb.example.com/reviews/rev_big",
		Review: store.Review{ID: "rev_big", Project: "krakozhia", Status: store.ReviewStatusOpen, CurrentRevision: 1},
		Files:  files,
	})
	if err != nil {
		t.Fatalf("marshal large review: %v", err)
	}
	if len(payload) <= 8<<20 {
		t.Fatalf("expected payload > 8 MiB, got %d bytes", len(payload))
	}

	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write(payload)
	}))
	t.Cleanup(srv.Close)

	client := New(srv.URL, "tok")
	detail, err := client.GetReviewDetail(t.Context(), "rev_big", 0)
	if err != nil {
		t.Fatalf("GetReviewDetail(>8 MiB): %v", err)
	}
	if len(detail.Files) != 24 {
		t.Fatalf("len(detail.Files) = %d, want 24", len(detail.Files))
	}

	client.maxResponseBytes = 1024
	if _, err := client.GetReviewDetail(t.Context(), "rev_big", 0); err == nil || !strings.Contains(err.Error(), "exceeds") {
		t.Fatalf("expected explicit overflow error, got %v", err)
	}
}
