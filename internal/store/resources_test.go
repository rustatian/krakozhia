package store_test

import (
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestNormalizeResourceURL(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    string
		wantErr bool
	}{
		{
			name: "https url with path",
			raw:  "https://nnethercote.github.io/perf-book/benchmarking.html",
			want: "https://nnethercote.github.io/perf-book/benchmarking.html",
		},
		{
			name: "http url trimmed and scheme lowercased",
			raw:  "  HTTP://example.com/docs?v=1#bench  ",
			want: "http://example.com/docs?v=1#bench",
		},
		{
			name:    "empty url rejected",
			raw:     "   ",
			wantErr: true,
		},
		{
			name:    "javascript scheme rejected",
			raw:     "javascript:alert(1)",
			wantErr: true,
		},
		{
			name:    "file scheme rejected",
			raw:     "file:///etc/passwd",
			wantErr: true,
		},
		{
			name:    "missing scheme rejected",
			raw:     "nnethercote.github.io/perf-book/benchmarking.html",
			wantErr: true,
		},
		{
			name:    "missing host rejected",
			raw:     "https:///perf-book/benchmarking.html",
			wantErr: true,
		},
		{
			name:    "port without hostname rejected",
			raw:     "https://:8080/path",
			wantErr: true,
		},
		{
			name:    "embedded whitespace rejected",
			raw:     "https://example.com/my page",
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeResourceURL(tc.raw)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("NormalizeResourceURL(%q) = %q, want error", tc.raw, got)
				}
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("NormalizeResourceURL(%q) err = %v, want ErrInvalidInput", tc.raw, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeResourceURL(%q) unexpected err: %v", tc.raw, err)
			}
			if got != tc.want {
				t.Fatalf("NormalizeResourceURL(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestSlugifyResourceID(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name   string
		title  string
		rawURL string
		want   string
	}{
		{
			name:   "title with punctuation",
			title:  "The Rust Performance Book: Benchmarking!",
			rawURL: "https://nnethercote.github.io/perf-book/benchmarking.html",
			want:   "the-rust-performance-book-benchmarking",
		},
		{
			name:   "non-ascii title falls back to url host and path",
			title:  "Бенчмаркинг",
			rawURL: "https://nnethercote.github.io/perf-book/benchmarking.html",
			want:   "nnethercote-github-io-perf-book-benchmarking-html",
		},
		{
			name:   "long title truncated without trailing dash",
			title:  strings.Repeat("word ", 20),
			rawURL: "https://example.com",
			want:   "word-word-word-word-word-word-word-word-word-word-word-word-word",
		},
		{
			name:   "empty inputs fall back to resource",
			title:  "   ",
			rawURL: "   ",
			want:   "resource",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.SlugifyResourceID(tc.title, tc.rawURL); got != tc.want {
				t.Fatalf("SlugifyResourceID(%q, %q) = %q, want %q", tc.title, tc.rawURL, got, tc.want)
			}
		})
	}
}

func TestNormalizeResourceTopics(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		raw     string
		want    []string
		wantErr bool
	}{
		{
			name: "empty yields empty slice",
			raw:  "  ",
			want: []string{},
		},
		{
			name: "lowercase deduplicate and sort",
			raw:  " Performance, benchmarking, perf_tools, benchmarking, ",
			want: []string{"benchmarking", "perf_tools", "performance"},
		},
		{
			name:    "reserved none rejected",
			raw:     "benchmarking,none",
			wantErr: true,
		},
		{
			name:    "reserved all rejected",
			raw:     "all",
			wantErr: true,
		},
		{
			name:    "leading hyphen rejected",
			raw:     "-bench",
			wantErr: true,
		},
		{
			name:    "slash rejected",
			raw:     "rust/bench",
			wantErr: true,
		},
		{
			name:    "overlength topic rejected",
			raw:     strings.Repeat("a", 65),
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.ParseResourceTopics(tc.raw)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("ParseResourceTopics(%q) = %v, want error", tc.raw, got)
				}
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("ParseResourceTopics(%q) err = %v, want ErrInvalidInput", tc.raw, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("ParseResourceTopics(%q) unexpected err: %v", tc.raw, err)
			}
			if !slices.Equal(got, tc.want) {
				t.Fatalf("ParseResourceTopics(%q) = %v, want %v", tc.raw, got, tc.want)
			}
		})
	}
}

func TestValidateResourceInput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		in      *store.SaveResourceInput
		wantErr bool
	}{
		{
			name: "valid general language-scoped resource",
			in: &store.SaveResourceInput{
				ID:         "rust-perf-book-benchmarking",
				Languages:  []string{"rs"},
				Topics:     []string{"benchmarking", "performance"},
				Title:      "The Rust Performance Book: Benchmarking",
				URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
				WhenToRead: "Read before writing or interpreting Rust benchmarks.",
			},
		},
		{
			name: "valid project-scoped resource with general alias",
			in: &store.SaveResourceInput{
				ID:         "pg-locking",
				Project:    "general",
				Title:      "PostgreSQL Explicit Locking",
				URL:        "https://www.postgresql.org/docs/current/explicit-locking.html",
				WhenToRead: "Read before adding table or row locks in migrations.",
			},
		},
		{
			name:    "nil input rejected",
			in:      nil,
			wantErr: true,
		},
		{
			name: "missing id rejected",
			in: &store.SaveResourceInput{
				Title:      "Title",
				URL:        "https://example.com",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
		{
			name: "id with slash rejected",
			in: &store.SaveResourceInput{
				ID:         "rust/bench",
				Title:      "Title",
				URL:        "https://example.com",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
		{
			name: "missing title rejected",
			in: &store.SaveResourceInput{
				ID:         "rust-bench",
				URL:        "https://example.com",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
		{
			name: "invalid url rejected",
			in: &store.SaveResourceInput{
				ID:         "rust-bench",
				Title:      "Title",
				URL:        "ftp://example.com/file",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
		{
			name: "missing when_to_read rejected",
			in: &store.SaveResourceInput{
				ID:    "rust-bench",
				Title: "Title",
				URL:   "https://example.com",
			},
			wantErr: true,
		},
		{
			name: "invalid language rejected",
			in: &store.SaveResourceInput{
				ID:         "rust-bench",
				Languages:  []string{"all"},
				Title:      "Title",
				URL:        "https://example.com",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
		{
			name: "invalid topic rejected",
			in: &store.SaveResourceInput{
				ID:         "rust-bench",
				Topics:     []string{"bad/topic"},
				Title:      "Title",
				URL:        "https://example.com",
				WhenToRead: "Read when relevant.",
			},
			wantErr: true,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			err := store.ValidateResourceInput(tc.in)
			if tc.wantErr {
				if err == nil {
					t.Fatalf("ValidateResourceInput() = nil, want error")
				}
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("ValidateResourceInput() err = %v, want ErrInvalidInput", err)
				}
				return
			}
			if err != nil {
				t.Fatalf("ValidateResourceInput() unexpected err: %v", err)
			}
		})
	}
}

func TestResourcesCRUDAndFiltering(t *testing.T) {
	st := openTestStore(t)
	ctx := t.Context()

	if _, err := st.SetProjectAlias(ctx, "core", "rapira"); err != nil {
		t.Fatalf("SetProjectAlias: %v", err)
	}

	rustBench, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:          "rust-perf-book-benchmarking",
		Languages:   []string{"rs"},
		Topics:      []string{"Performance", "benchmarking"},
		Title:       "The Rust Performance Book: Benchmarking",
		URL:         "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead:  "Read before writing or interpreting Rust benchmarks.",
		Notes:       "Covers instruction counts, cachegrind, and noisy timing traps.",
		SourceAgent: "antigravity",
		Embedding:   unitVec(1024, 0, 1.0),
	})
	if err != nil {
		t.Fatalf("SaveResource rustBench: %v", err)
	}
	if rustBench.Project != "" {
		t.Fatalf("rustBench.Project = %q, want empty", rustBench.Project)
	}
	if !slices.Equal(rustBench.Languages, []string{"rust"}) {
		t.Fatalf("rustBench.Languages = %v, want [rust]", rustBench.Languages)
	}
	if !slices.Equal(rustBench.Topics, []string{"benchmarking", "performance"}) {
		t.Fatalf("rustBench.Topics = %v, want [benchmarking performance]", rustBench.Topics)
	}

	rapiraFFI, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "php-zts-internals",
		Project:    "core",
		Languages:  []string{"rust", "c"},
		Topics:     []string{"ffi", "zts"},
		Title:      "PHP ZTS Thread Safety Internals",
		URL:        "https://www.phpinternalsbook.com/",
		WhenToRead: "Read before changing SAPI or TSRM bindings in rapira.",
		Embedding:  unitVec(1024, 1, 1.0),
	})
	if err != nil {
		t.Fatalf("SaveResource rapiraFFI: %v", err)
	}
	if rapiraFFI.Project != "rapira" {
		t.Fatalf("rapiraFFI.Project = %q, want canonical rapira", rapiraFFI.Project)
	}

	agnosticHTTP, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "rfc-9110-http",
		Topics:     []string{"http", "rfc"},
		Title:      "RFC 9110 HTTP Semantics",
		URL:        "https://www.rfc-editor.org/rfc/rfc9110.html",
		WhenToRead: "Read before implementing HTTP headers, status codes, or caching.",
		Embedding:  unitVec(1024, 2, 1.0),
	})
	if err != nil {
		t.Fatalf("SaveResource agnosticHTTP: %v", err)
	}

	// Secret scanning must reject credentials in notes or URLs.
	_, err = st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "secret-resource",
		Title:      "Leaky",
		URL:        "https://example.com",
		WhenToRead: "Never",
		Notes:      "token ghp_1234567890abcdef1234567890abcdef1234",
	})
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("SaveResource with secret err = %v, want *secrets.FindingsError", err)
	}

	got, err := st.GetResource(ctx, "rust-perf-book-benchmarking")
	if err != nil {
		t.Fatalf("GetResource: %v", err)
	}
	if got.URL != rustBench.URL || got.WhenToRead != rustBench.WhenToRead {
		t.Fatalf("GetResource mismatch: got %+v", got)
	}

	// Filter: project alias + include general + rust + language-agnostic.
	rows, err := st.ListResources(ctx, &store.ResourceFilter{
		Project:                 "core",
		IncludeGeneral:          true,
		Languages:               []string{"rs"},
		IncludeLanguageAgnostic: true,
	})
	if err != nil {
		t.Fatalf("ListResources project+general+rust+agnostic: %v", err)
	}
	if len(rows) != 3 {
		t.Fatalf("ListResources got %d rows, want 3: %+v", len(rows), rows)
	}

	// Filter: general only + exact language (no agnostic).
	rows, err = st.ListResources(ctx, &store.ResourceFilter{
		GeneralOnly: true,
		Languages:   []string{"rust"},
	})
	if err != nil {
		t.Fatalf("ListResources general+rust: %v", err)
	}
	if len(rows) != 1 || rows[0].ID != rustBench.ID {
		t.Fatalf("ListResources general+rust = %+v, want [%s]", rows, rustBench.ID)
	}

	// Filter: language-agnostic only.
	rows, err = st.ListResources(ctx, &store.ResourceFilter{
		LanguageAgnosticOnly: true,
	})
	if err != nil {
		t.Fatalf("ListResources agnostic: %v", err)
	}
	if len(rows) != 1 || rows[0].ID != agnosticHTTP.ID {
		t.Fatalf("ListResources agnostic = %+v, want [%s]", rows, agnosticHTTP.ID)
	}

	// Filter: topic + multi-term query.
	rows, err = st.ListResources(ctx, &store.ResourceFilter{
		Topics: []string{"benchmarking"},
		Query:  "cachegrind nnethercote",
	})
	if err != nil {
		t.Fatalf("ListResources topic+query: %v", err)
	}
	if len(rows) != 1 || rows[0].ID != rustBench.ID {
		t.Fatalf("ListResources topic+query = %+v, want [%s]", rows, rustBench.ID)
	}

	langs, err := st.ListResourceLanguages(ctx)
	if err != nil {
		t.Fatalf("ListResourceLanguages: %v", err)
	}
	if !slices.Equal(langs, []string{"c", "rust"}) {
		t.Fatalf("ListResourceLanguages = %v, want [c rust]", langs)
	}

	topics, err := st.ListResourceTopics(ctx)
	if err != nil {
		t.Fatalf("ListResourceTopics: %v", err)
	}
	wantTopics := []string{"benchmarking", "ffi", "http", "performance", "rfc", "zts"}
	if !slices.Equal(topics, wantTopics) {
		t.Fatalf("ListResourceTopics = %v, want %v", topics, wantTopics)
	}

	// Upsert with unchanged searchable text preserves existing embedding even when Embedding is omitted.
	if _, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:          rustBench.ID,
		Languages:   []string{"rust"},
		Topics:      []string{"benchmarking", "performance"},
		Title:       rustBench.Title,
		URL:         rustBench.URL,
		WhenToRead:  rustBench.WhenToRead,
		Notes:       rustBench.Notes,
		SourceAgent: "cli",
	}); err != nil {
		t.Fatalf("SaveResource unchanged upsert: %v", err)
	}
	vecHits, err := st.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormVector,
		QueryVector: unitVec(1024, 0, 1.0),
		Kind:        "resource",
		Limit:       5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge vector after unchanged upsert: %v", err)
	}
	if len(vecHits) == 0 || vecHits[0].ID != rustBench.ID {
		t.Fatalf("expected preserved embedding hit for %s, got %+v", rustBench.ID, vecHits)
	}

	if err := st.DeleteResource(ctx, agnosticHTTP.ID); err != nil {
		t.Fatalf("DeleteResource: %v", err)
	}
	if _, err := st.GetResource(ctx, agnosticHTTP.ID); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("GetResource after delete err = %v, want ErrNotFound", err)
	}
	if err := st.DeleteResource(ctx, agnosticHTTP.ID); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("DeleteResource missing err = %v, want ErrNotFound", err)
	}
}

func TestResourcesSearchGraphStatsAndMergeProject(t *testing.T) {
	st := openTestStore(t)
	ctx := t.Context()

	_, err := st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "rust-perf-book-benchmarking",
		Languages:  []string{"rust"},
		Topics:     []string{"benchmarking"},
		Title:      "The Rust Performance Book: Benchmarking",
		URL:        "https://nnethercote.github.io/perf-book/benchmarking.html",
		WhenToRead: "Read before writing or interpreting Rust benchmarks.",
		Notes:      "Use cargo bench with wall-time and instruction counts.",
		Embedding:  unitVec(1024, 0, 1.0),
	})
	if err != nil {
		t.Fatalf("SaveResource general: %v", err)
	}

	_, err = st.SaveResource(ctx, &store.SaveResourceInput{
		ID:         "legacy-sapi-ref",
		Project:    "rapira-old",
		Languages:  []string{"c"},
		Topics:     []string{"sapi"},
		Title:      "Legacy SAPI Reference",
		URL:        "https://example.com/sapi",
		WhenToRead: "Read before editing SAPI callbacks.",
		Embedding:  unitVec(1024, 3, 1.0),
	})
	if err != nil {
		t.Fatalf("SaveResource project: %v", err)
	}

	// Default kind="" hybrid search surfaces curated resources with URL and description.
	hits, err := st.SearchKnowledge(ctx, store.SearchQuery{
		Form:        store.FormHybrid,
		Text:        "rust benchmarking",
		QueryVector: unitVec(1024, 0, 1.0),
		Limit:       5,
	})
	if err != nil {
		t.Fatalf("SearchKnowledge default kind: %v", err)
	}
	if len(hits) == 0 || hits[0].Kind != "resource" || hits[0].ID != "rust-perf-book-benchmarking" {
		t.Fatalf("SearchKnowledge default kind = %+v, want top resource hit", hits)
	}
	if hits[0].URL != "https://nnethercote.github.io/perf-book/benchmarking.html" {
		t.Fatalf("hit.URL = %q, want perf-book URL", hits[0].URL)
	}

	// Filtering by tag matches both topic and language.
	for _, tag := range []string{"benchmarking", "rust"} {
		tagHits, err := st.SearchKnowledge(ctx, store.SearchQuery{
			Form: store.FormText,
			Text: "benchmarking",
			Kind: "resource",
			Tag:  tag,
		})
		if err != nil {
			t.Fatalf("SearchKnowledge tag=%s: %v", tag, err)
		}
		if len(tagHits) != 1 || tagHits[0].ID != "rust-perf-book-benchmarking" {
			t.Fatalf("SearchKnowledge tag=%s = %+v, want rust-perf-book-benchmarking", tag, tagHits)
		}
	}

	// Filtering by doc type="spec" must not return curated resources.
	specHits, err := st.SearchKnowledge(ctx, store.SearchQuery{
		Form: store.FormText,
		Text: "rust benchmarking",
		Type: "spec",
	})
	if err != nil {
		t.Fatalf("SearchKnowledge type=spec: %v", err)
	}
	if len(specHits) != 0 {
		t.Fatalf("SearchKnowledge type=spec = %+v, want empty", specHits)
	}

	// Record links and FindRelated support kind="resource".
	if err := st.AddRecordLink(ctx, store.RecordLink{
		SourceKind: "resource",
		SourceID:   "rust-perf-book-benchmarking",
		TargetKind: "resource",
		TargetID:   "legacy-sapi-ref",
		Relation:   "related_to",
		Note:       "Both apply when profiling SAPI hot paths.",
	}); err != nil {
		t.Fatalf("UpsertRecordLink: %v", err)
	}
	rel, err := st.FindRelated(ctx, "resource", "rust-perf-book-benchmarking", 2, 5)
	if err != nil {
		t.Fatalf("FindRelated resource: %v", err)
	}
	if len(rel.GraphLinks) != 1 || rel.GraphLinks[0].ID != "legacy-sapi-ref" || rel.GraphLinks[0].URL != "https://example.com/sapi" {
		t.Fatalf("FindRelated GraphLinks = %+v, want legacy-sapi-ref with URL", rel.GraphLinks)
	}

	// Stats reports resources count.
	stats, err := st.Stats(ctx)
	if err != nil {
		t.Fatalf("Stats: %v", err)
	}
	if stats.Resources != 2 {
		t.Fatalf("stats.Resources = %d, want 2", stats.Resources)
	}

	// MergeProject moves project-scoped resources and leaves general resources untouched.
	mergeRes, err := st.MergeProject(ctx, "rapira-old", "rapira")
	if err != nil {
		t.Fatalf("MergeProject: %v", err)
	}
	if mergeRes.ResourcesMoved != 1 {
		t.Fatalf("mergeRes.ResourcesMoved = %d, want 1", mergeRes.ResourcesMoved)
	}
	moved, err := st.GetResource(ctx, "legacy-sapi-ref")
	if err != nil {
		t.Fatalf("GetResource after merge: %v", err)
	}
	if moved.Project != "rapira" {
		t.Fatalf("moved.Project = %q, want rapira", moved.Project)
	}
	gen, err := st.GetResource(ctx, "rust-perf-book-benchmarking")
	if err != nil {
		t.Fatalf("GetResource general after merge: %v", err)
	}
	if gen.Project != "" {
		t.Fatalf("general resource project changed to %q", gen.Project)
	}

	// Deleting a linked resource removes its record_links so FindRelated leaves no ghost references.
	if err := st.DeleteResource(ctx, "legacy-sapi-ref"); err != nil {
		t.Fatalf("DeleteResource legacy-sapi-ref: %v", err)
	}
	relAfterDelete, err := st.FindRelated(ctx, "resource", "rust-perf-book-benchmarking", 2, 5)
	if err != nil {
		t.Fatalf("FindRelated after delete: %v", err)
	}
	if len(relAfterDelete.GraphLinks) != 0 {
		t.Fatalf("FindRelated after delete GraphLinks = %+v, want empty", relAfterDelete.GraphLinks)
	}
}
