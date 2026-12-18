package server

import (
	"cmp"
	"context"
	"fmt"
	"net/http"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// SaveGlobalInstructions validates and stores a new global instructions revision.
func (s *Server) SaveGlobalInstructions(ctx context.Context, req api.SaveGlobalInstructionsRequest) (store.SaveGlobalInstructionsResult, error) {
	return s.saveGlobalInstructions(ctx, req)
}

func (s *Server) saveGlobalInstructions(ctx context.Context, req api.SaveGlobalInstructionsRequest) (store.SaveGlobalInstructionsResult, error) {
	in := store.SaveGlobalInstructionsInput{
		ContentMD:   req.ContentMD,
		SourceAgent: req.SourceAgent,
	}
	if err := store.ValidateGlobalInstructionsInput(in); err != nil {
		return store.SaveGlobalInstructionsResult{}, httpx.BadRequestError{Msg: err.Error()}
	}
	return s.store.SaveGlobalInstructions(ctx, in)
}

// ListLearnings queries learnings applying status and scope defaults.
func (s *Server) ListLearnings(ctx context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	return s.listLearnings(ctx, filter)
}

func (s *Server) listLearnings(ctx context.Context, filter store.LearningFilter) ([]store.Learning, error) {
	status := filter.Status.TrimSpace()
	switch status {
	case "":
		filter.Status = store.LearningStatusActive
	case "all":
		filter.Status = ""
	default:
		if err := store.ValidateLearningStatus(status); err != nil {
			return nil, httpx.BadRequestError{Msg: err.Error()}
		}
		filter.Status = status
	}
	rows, err := s.store.ListLearnings(ctx, filter)
	if err != nil {
		return nil, err
	}
	if rows == nil {
		rows = []store.Learning{}
	}
	return rows, nil
}

func (s *Server) prepareLearningWrite(ctx context.Context, in *store.SaveLearningInput) error {
	if err := store.ValidateLearningInput(*in); err != nil {
		return httpx.BadRequestError{Msg: err.Error()}
	}
	if findings := secrets.Scan(in.ID + "\n" + in.Title + "\n" + in.Content + "\n" + in.Evidence); len(findings) > 0 {
		return &secrets.FindingsError{Findings: findings}
	}
	if s.inf != nil {
		if vec, err := s.inf.EmbedDocument(ctx, store.LearningEmbedText(in.Title, in.Content)); err == nil {
			in.Embedding = vec
		}
	}
	return nil
}

// SaveLearning validates, secret-scans, embeds, deduplicates, and persists a learning.
// When autoSlug is true and in.ID is blank, a slug is derived from in.Title.
func (s *Server) SaveLearning(ctx context.Context, in store.SaveLearningInput, autoSlug bool) (api.SaveLearningResponse, error) {
	if autoSlug && strings.TrimSpace(in.ID) == "" {
		slug := store.SlugifyLearningID(in.Title)
		if slug == "" {
			return api.SaveLearningResponse{}, httpx.BadRequestError{Msg: "title has no ASCII slug characters; provide an explicit ASCII id slug"}
		}
		in.ID = slug
	}
	return s.saveLearning(ctx, in)
}

func (s *Server) saveLearning(ctx context.Context, in store.SaveLearningInput) (api.SaveLearningResponse, error) {
	in.Deduplicate = true
	if err := s.prepareLearningWrite(ctx, &in); err != nil {
		return api.SaveLearningResponse{}, err
	}
	out, err := s.store.SaveLearning(ctx, in)
	if err != nil {
		return api.SaveLearningResponse{}, err
	}
	return s.buildSaveLearningResponse(ctx, &out, in.Embedding), nil
}

func (s *Server) proposeLearning(ctx context.Context, req *mcpSaveLearningInput) (api.SaveLearningResponse, error) {
	in := store.SaveLearningInput{
		ID:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    req.Category,
		Title:       req.Title,
		Content:     req.Content,
		Evidence:    req.Evidence,
		Status:      store.LearningStatusCandidate,
		SourceAgent: req.SourceAgent,
	}
	if err := s.prepareLearningWrite(ctx, &in); err != nil {
		return api.SaveLearningResponse{}, err
	}
	if s.inf != nil && len(in.Embedding) > 0 {
		if matches, err := s.globalRules.Match(ctx, s.store, s.inf.EmbedDocuments, in.Embedding, store.LearningDedupMaxDistance, 1); err == nil && len(matches) > 0 {
			rule := matches[0]
			section := cmp.Or(rule.Section, "Global")
			return api.SaveLearningResponse{}, fmt.Errorf("%w: learning is already covered by global instructions (%s in %s, cosine_distance=%.3f): %s",
				store.ErrConflict, rule.ID, section, rule.Distance, rule.Text)
		}
	}
	out, err := s.store.ProposeLearning(ctx, &in)
	if err != nil {
		return api.SaveLearningResponse{}, err
	}
	return s.buildSaveLearningResponse(ctx, &out, in.Embedding), nil
}

func (s *Server) buildSaveLearningResponse(ctx context.Context, out *store.Learning, vec []float32) api.SaveLearningResponse {
	resp := api.SaveLearningResponse{
		Learning: *out,
		Warning:  store.LearningLengthWarning(out.Content),
	}
	similar := s.findSimilarLearningRefs(ctx, out.ID, vec)
	if len(similar) == 0 {
		return resp
	}
	resp.Similar = similar
	parts := make([]string, len(similar))
	for i, ref := range similar {
		parts[i] = fmt.Sprintf("%s (%s, dist %.2f)", ref.ID, ref.Status, ref.Distance)
	}
	overlapMsg := "Similar existing learnings found: " + strings.Join(parts, ", ") + ". Review for overlap or consolidate instead of creating near-duplicates."
	if resp.Warning == "" {
		resp.Warning = overlapMsg
	} else {
		resp.Warning += " " + overlapMsg
	}
	return resp
}

func (s *Server) findSimilarLearningRefs(ctx context.Context, selfID string, vec []float32) []store.SimilarLearningRef {
	if len(vec) == 0 {
		return nil
	}
	matches, err := s.store.FindSimilarLearnings(ctx, vec, store.LearningOverlapMaxDistance, 4)
	if err != nil || len(matches) == 0 {
		return nil
	}
	out := make([]store.SimilarLearningRef, 0, min(len(matches), 3))
	for i := range matches {
		m := &matches[i]
		if m.ID == selfID {
			continue
		}
		out = append(out, store.SimilarLearningRef{
			ID:       m.ID,
			Project:  m.Project,
			Status:   m.Status,
			Title:    m.Title,
			Distance: m.Distance,
		})
		if len(out) == 3 {
			break
		}
	}
	return out
}

// DeleteLearning removes a learning and its record links.
func (s *Server) DeleteLearning(ctx context.Context, id string) error {
	return s.deleteLearning(ctx, id)
}

func (s *Server) deleteLearning(ctx context.Context, id string) error {
	if strings.TrimSpace(id) == "" {
		return httpx.BadRequestError{Msg: "id is required"}
	}
	return s.store.DeleteLearning(ctx, id)
}

// UpdateLearningStatus validates and updates a learning's status.
func (s *Server) UpdateLearningStatus(ctx context.Context, req api.UpdateLearningStatusRequest) (store.Learning, error) {
	return s.updateLearningStatus(ctx, req)
}

func (s *Server) updateLearningStatus(ctx context.Context, req api.UpdateLearningStatusRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	status := req.Status.TrimSpace()
	if id == "" || status == "" {
		return store.Learning{}, httpx.BadRequestError{Msg: "id and status are required"}
	}
	if err := store.ValidateLearningStatus(status); err != nil {
		return store.Learning{}, httpx.BadRequestError{Msg: err.Error()}
	}
	return s.store.UpdateLearningStatus(ctx, id, status)
}

// UpdateLearningProject validates and updates a learning's assigned project.
func (s *Server) UpdateLearningProject(ctx context.Context, req api.UpdateLearningProjectRequest) (store.Learning, error) {
	return s.updateLearningProject(ctx, req)
}

func (s *Server) updateLearningProject(ctx context.Context, req api.UpdateLearningProjectRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		return store.Learning{}, httpx.BadRequestError{Msg: "id is required"}
	}
	project, err := store.NormalizeLearningProject(req.Project)
	if err != nil {
		return store.Learning{}, httpx.BadRequestError{Msg: err.Error()}
	}
	return s.store.UpdateLearningProject(ctx, id, project)
}

// UpdateLearningLanguages validates and updates a learning's language scope.
func (s *Server) UpdateLearningLanguages(ctx context.Context, req api.UpdateLearningLanguagesRequest) (store.Learning, error) {
	return s.updateLearningLanguages(ctx, req)
}

func (s *Server) updateLearningLanguages(ctx context.Context, req api.UpdateLearningLanguagesRequest) (store.Learning, error) {
	id := strings.TrimSpace(req.ID)
	if id == "" {
		return store.Learning{}, httpx.BadRequestError{Msg: "id is required"}
	}
	langs, err := store.NormalizeLearningLanguages(req.Languages)
	if err != nil {
		return store.Learning{}, httpx.BadRequestError{Msg: err.Error()}
	}
	return s.store.UpdateLearningLanguages(ctx, id, langs)
}

func (s *Server) handleGetGlobalInstructions(w http.ResponseWriter, r *http.Request) {
	rev := httpx.ParseIntQuery(r.URL.Query().Get("revision"), 0)
	gi, err := s.store.GetGlobalInstructions(r.Context(), rev)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, gi)
}

func (s *Server) handleSaveGlobalInstructions(w http.ResponseWriter, r *http.Request) {
	var req api.SaveGlobalInstructionsRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.saveGlobalInstructions(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleListLearnings(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	scope, err := parseHTTPScopeFilter(q)
	if err != nil {
		httpx.WriteError(w, httpx.BadRequestError{Msg: err.Error()})
		return
	}
	filter := store.LearningFilter{
		Category:                q.Get("category"),
		Status:                  store.LearningStatus(q.Get("status")),
		Project:                 scope.project,
		GeneralOnly:             scope.generalOnly,
		IncludeGeneral:          scope.includeGeneral,
		Languages:               scope.languages,
		LanguageAgnosticOnly:    scope.languageAgnosticOnly,
		IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
		Limit:                   httpx.ParseIntQuery(q.Get("limit"), 100),
	}
	rows, err := s.listLearnings(r.Context(), filter)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Learnings []store.Learning `json:"learnings"`
	}{Learnings: rows})
}

func (s *Server) handleSaveLearning(w http.ResponseWriter, r *http.Request) {
	var req api.SaveLearningRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	l, err := s.saveLearning(r.Context(), store.SaveLearningInput{
		ID:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Category:    req.Category,
		Title:       req.Title,
		Content:     req.Content,
		Evidence:    req.Evidence,
		Status:      req.Status,
		SourceAgent: req.SourceAgent,
		CreateOnly:  req.CreateOnly,
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningStatus(w http.ResponseWriter, r *http.Request) {
	var req api.UpdateLearningStatusRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	l, err := s.updateLearningStatus(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningProject(w http.ResponseWriter, r *http.Request) {
	var req api.UpdateLearningProjectRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	l, err := s.updateLearningProject(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, l)
}

func (s *Server) handleUpdateLearningLanguages(w http.ResponseWriter, r *http.Request) {
	var req api.UpdateLearningLanguagesRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	l, err := s.updateLearningLanguages(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, l)
}

func (s *Server) handleMergeLearnings(w http.ResponseWriter, r *http.Request) {
	var req api.MergeLearningsRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	l, err := s.store.MergeAndDeleteCandidateLearning(r.Context(), req.SourceID, req.TargetID)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, l)
}

func (s *Server) handleDeleteLearning(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if err := s.deleteLearning(r.Context(), id); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": id})
}
