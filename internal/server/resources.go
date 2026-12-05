package server

import (
	"context"
	"net/http"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

// SaveResourceRequest specifies a curated reading resource upsert payload.
type SaveResourceRequest struct {
	ID          string   `json:"id"`
	Project     string   `json:"project,omitempty"`
	Languages   []string `json:"languages,omitempty"`
	Topics      []string `json:"topics,omitempty"`
	Title       string   `json:"title"`
	URL         string   `json:"url"`
	WhenToRead  string   `json:"when_to_read"`
	Notes       string   `json:"notes,omitempty"`
	SourceAgent string   `json:"source_agent,omitempty"`
}

func (s *Server) listResources(ctx context.Context, filter *store.ResourceFilter) ([]store.Resource, error) {
	rows, err := s.store.ListResources(ctx, filter)
	if err != nil {
		return nil, err
	}
	if rows == nil {
		rows = []store.Resource{}
	}
	return rows, nil
}

func (s *Server) saveResource(ctx context.Context, req *SaveResourceRequest) (store.Resource, error) {
	if req == nil {
		return store.Resource{}, badRequestError{msg: "resource request is required"}
	}
	in := store.SaveResourceInput{
		ID:          req.ID,
		Project:     req.Project,
		Languages:   req.Languages,
		Topics:      req.Topics,
		Title:       req.Title,
		URL:         req.URL,
		WhenToRead:  req.WhenToRead,
		Notes:       req.Notes,
		SourceAgent: req.SourceAgent,
	}
	if err := store.ValidateResourceInput(&in); err != nil {
		return store.Resource{}, badRequestError{msg: err.Error()}
	}
	if err := store.CheckResourceSecrets(&in); err != nil {
		return store.Resource{}, err
	}
	if s.inf != nil {
		langs, _ := store.NormalizeLearningLanguages(in.Languages)
		topics, _ := store.NormalizeResourceTopics(in.Topics)
		embedText := store.ResourceEmbedText(in.Title, langs, topics, in.WhenToRead, in.Notes)
		if vec, err := s.inf.EmbedDocument(ctx, embedText); err == nil {
			in.Embedding = vec
		}
	}
	return s.store.SaveResource(ctx, &in)
}

func (s *Server) getResource(ctx context.Context, id string) (store.Resource, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return store.Resource{}, badRequestError{msg: "id is required"}
	}
	return s.store.GetResource(ctx, id)
}

func (s *Server) deleteResource(ctx context.Context, id string) error {
	id = strings.TrimSpace(id)
	if id == "" {
		return badRequestError{msg: "id is required"}
	}
	return s.store.DeleteResource(ctx, id)
}

func (s *Server) handleListResources(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	filter := store.ResourceFilter{
		Query: strings.TrimSpace(q.Get("q")),
		Limit: parseIntQuery(q.Get("limit"), 100),
	}
	rawProject := strings.TrimSpace(q.Get("project"))
	switch {
	case rawProject == "" || strings.EqualFold(rawProject, "all"):
	case strings.EqualFold(rawProject, "general"):
		filter.GeneralOnly = true
	default:
		filter.Project = rawProject
		inc := strings.TrimSpace(q.Get("include_general"))
		filter.IncludeGeneral = strings.EqualFold(inc, "true") || inc == "1"
	}

	rawLanguages := strings.TrimSpace(q.Get("languages"))
	switch {
	case rawLanguages == "" || strings.EqualFold(rawLanguages, "all"):
	case strings.EqualFold(rawLanguages, "none"):
		filter.LanguageAgnosticOnly = true
	default:
		langs, err := store.ParseLearningLanguages(rawLanguages)
		if err != nil {
			writeError(w, badRequestError{msg: err.Error()})
			return
		}
		filter.Languages = langs
		inc := strings.TrimSpace(q.Get("include_agnostic"))
		filter.IncludeLanguageAgnostic = strings.EqualFold(inc, "true") || inc == "1"
	}

	if rawTopics := strings.TrimSpace(q.Get("topics")); rawTopics != "" && !strings.EqualFold(rawTopics, "all") {
		topics, err := store.ParseResourceTopics(rawTopics)
		if err != nil {
			writeError(w, badRequestError{msg: err.Error()})
			return
		}
		filter.Topics = topics
	}

	rows, err := s.listResources(r.Context(), &filter)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"resources": rows})
}

func (s *Server) handleGetResource(w http.ResponseWriter, r *http.Request) {
	res, err := s.getResource(r.Context(), r.URL.Query().Get("id"))
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleSaveResource(w http.ResponseWriter, r *http.Request) {
	var req SaveResourceRequest
	if err := decodeJSON(r.Body, &req); err != nil {
		writeError(w, err)
		return
	}
	res, err := s.saveResource(r.Context(), &req)
	if err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, res)
}

func (s *Server) handleDeleteResource(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if err := s.deleteResource(r.Context(), id); err != nil {
		writeError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]string{"deleted": id})
}
