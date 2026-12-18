package server

import (
	"cmp"
	"context"
	"fmt"
	"math"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	minRerankPoolSize     = 25
	rerankPoolMultiplier  = 3
	maxRerankPassageRunes = 2000
)

// SearchKnowledge executes hybrid, vector, or lexical search across indexed knowledge records.
func (s *Server) SearchKnowledge(ctx context.Context, req api.SearchRequest) (api.SearchResponse, error) {
	return s.searchKnowledge(ctx, req)
}

func (s *Server) searchKnowledge(ctx context.Context, req api.SearchRequest) (api.SearchResponse, error) {
	if strings.TrimSpace(req.Query) == "" {
		return api.SearchResponse{}, httpx.BadRequestError{Msg: "query is required"}
	}
	requestedForm := cmp.Or(strings.ToLower(strings.TrimSpace(req.Form)), store.FormHybrid)
	switch requestedForm {
	case store.FormHybrid, store.FormVector, store.FormText:
	default:
		return api.SearchResponse{}, httpx.BadRequestError{Msg: fmt.Sprintf("invalid search form %q", req.Form)}
	}
	limit := req.Limit
	if limit <= 0 {
		limit = 10
	}

	emb, err := s.embedSearchQuery(ctx, requestedForm, req.Query)
	if err != nil {
		return api.SearchResponse{}, err
	}
	form := emb.form
	degraded := emb.degraded

	willRerank := req.Rerank && s.inf != nil
	searchLimit := limit
	if willRerank {
		searchLimit = max(limit*rerankPoolMultiplier, minRerankPoolSize)
	}

	start := time.Now()
	hits, err := s.store.SearchKnowledge(ctx, store.SearchQuery{
		Form:               form,
		Text:               req.Query,
		QueryVector:        emb.vec,
		Kind:               req.Kind,
		Project:            req.Project,
		ExcludeNoteProject: req.ExcludeNoteProject,
		Type:               req.Type,
		Tag:                req.Tag,
		State:              req.State,
		Limit:              searchLimit,
		DedupeDocs:         req.DedupeDocs && !willRerank,
	})
	queryMs := msSince(start)
	if err != nil {
		return api.SearchResponse{}, err
	}

	var rerankMs float64
	if willRerank && len(hits) > 0 {
		passages := make([]string, len(hits))
		for i := range hits {
			passages[i] = buildRerankPassage(&hits[i])
		}
		rStart := time.Now()
		ranked, err := s.inf.Rerank(ctx, req.Query, passages)
		rerankMs = msSince(rStart)
		if err != nil {
			degraded = true
		} else {
			hits = applyRerankScores(hits, ranked, strings.TrimSpace(req.State) == "", time.Now().UTC())
		}
	}
	if req.DedupeDocs && willRerank {
		hits = store.DedupeDocHits(hits)
	}
	if len(hits) > limit {
		hits = hits[:limit]
	}
	if hits == nil {
		hits = []store.SearchHit{}
	}
	if s.metrics != nil {
		s.metrics.incSearch(requestedForm, degraded)
	}
	return api.SearchResponse{
		Hits:     hits,
		EmbedMs:  emb.embedMs,
		QueryMs:  queryMs,
		RerankMs: rerankMs,
		Degraded: degraded,
	}, nil
}

type embeddedSearchQuery struct {
	form     string
	vec      []float32
	embedMs  float64
	degraded bool
}

func (s *Server) embedSearchQuery(ctx context.Context, form, query string) (embeddedSearchQuery, error) {
	if form == store.FormText {
		return embeddedSearchQuery{form: form}, nil
	}
	if s.inf == nil {
		if form == store.FormVector {
			return embeddedSearchQuery{}, httpx.ServiceUnavailableError{Msg: "embed query: inference client is not configured"}
		}
		return embeddedSearchQuery{form: store.FormText, degraded: true}, nil
	}
	start := time.Now()
	vec, err := s.inf.EmbedQuery(ctx, query)
	embedMs := msSince(start)
	if err != nil {
		if form == store.FormVector {
			return embeddedSearchQuery{}, httpx.ServiceUnavailableError{Msg: fmt.Sprintf("embed query: %v", err)}
		}
		return embeddedSearchQuery{form: store.FormText, embedMs: embedMs, degraded: true}, nil
	}
	return embeddedSearchQuery{form: form, vec: vec, embedMs: embedMs}, nil
}

func buildRerankPassage(h *store.SearchHit) string {
	var parts []string
	if header := strings.TrimSpace(h.Title + " " + h.HeadingPath); header != "" {
		parts = append(parts, header)
	}
	if snippet := strings.TrimSpace(h.Snippet); snippet != "" {
		parts = append(parts, snippet)
	}
	joined := strings.Join(parts, "\n")
	runes := 0
	for i := range joined {
		if runes == maxRerankPassageRunes {
			return joined[:i]
		}
		runes++
	}
	return joined
}

func applyRerankScores(hits []store.SearchHit, ranked []inference.RerankResult, applyClosedPenalty bool, now time.Time) []store.SearchHit {
	type scoredEntry struct {
		idx           int
		adjustedLogit float64
		rerankScore   float64
	}
	scored := make([]scoredEntry, 0, len(hits))
	seen := make([]bool, len(hits))
	for _, item := range ranked {
		if item.Index < 0 || item.Index >= len(hits) || seen[item.Index] {
			continue
		}
		seen[item.Index] = true
		h := &hits[item.Index]
		prior := store.ComputeRecencyWeight(h.UpdatedAt, now)
		if h.Kind == "doc" && h.SupersededBy != "" {
			if h.SupersededConfirmed {
				prior *= store.SupersededPenalty
			} else {
				prior *= store.PossibleSupersededPenalty
			}
		}
		if applyClosedPenalty && h.Kind == "github" && store.IsClosedGitHubState(h.State) {
			prior *= store.ClosedGitHubPenalty
		}
		if h.GraphBoosted && h.SupersededBy == "" {
			prior *= store.GraphLinkBoost
		}
		scored = append(scored, scoredEntry{
			idx:           item.Index,
			adjustedLogit: item.Score + math.Log(prior),
			rerankScore:   item.Score,
		})
	}
	if len(scored) == 0 {
		return hits
	}
	slices.SortFunc(scored, func(a, b scoredEntry) int {
		return cmp.Or(
			cmp.Compare(b.adjustedLogit, a.adjustedLogit),
			cmp.Compare(b.rerankScore, a.rerankScore),
			strings.Compare(hits[a.idx].ID, hits[b.idx].ID),
		)
	})
	reordered := make([]store.SearchHit, len(scored))
	for i, s := range scored {
		h := hits[s.idx]
		h.RerankScore = new(s.rerankScore)
		h.Score = sigmoid(s.adjustedLogit)
		reordered[i] = h
	}
	return reordered
}

func sigmoid(x float64) float64 {
	if x >= 0 {
		return 1.0 / (1.0 + math.Exp(-x))
	}
	e := math.Exp(x)
	return e / (1.0 + e)
}

func (s *Server) handleSearch(w http.ResponseWriter, r *http.Request) {
	var req api.SearchRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.searchKnowledge(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleFindRelated(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	kind := cmp.Or(strings.TrimSpace(q.Get("kind")), "doc")
	id := strings.TrimSpace(q.Get("id"))
	depth := httpx.ParseIntQuery(q.Get("depth"), 2)
	limit := httpx.ParseIntQuery(q.Get("limit"), 5)
	res, err := s.store.FindRelated(r.Context(), kind, id, depth, limit)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}
