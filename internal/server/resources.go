package server

import (
	"context"
	"net/http"
	"net/url"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

type parsedScopeFilter struct {
	project                 string
	generalOnly             bool
	includeGeneral          bool
	languages               []string
	languageAgnosticOnly    bool
	includeLanguageAgnostic bool
}

func parseHTTPScopeFilter(q url.Values) (parsedScopeFilter, error) {
	var scope parsedScopeFilter
	rawProject := strings.TrimSpace(q.Get("project"))
	switch {
	case rawProject == "" || strings.EqualFold(rawProject, "all"):
	case strings.EqualFold(rawProject, "general"):
		scope.generalOnly = true
	default:
		scope.project = rawProject
		inc := strings.TrimSpace(q.Get("include_general"))
		scope.includeGeneral = strings.EqualFold(inc, "true") || inc == "1"
	}

	rawLanguages := strings.TrimSpace(q.Get("languages"))
	switch {
	case rawLanguages == "" || strings.EqualFold(rawLanguages, "all"):
	case strings.EqualFold(rawLanguages, "none"):
		scope.languageAgnosticOnly = true
	default:
		langs, err := store.ParseLearningLanguages(rawLanguages)
		if err != nil {
			return parsedScopeFilter{}, err
		}
		scope.languages = langs
		inc := strings.TrimSpace(q.Get("include_agnostic"))
		scope.includeLanguageAgnostic = strings.EqualFold(inc, "true") || inc == "1"
	}
	return scope, nil
}

func buildMCPScopeFilter(project string, languages []string) (parsedScopeFilter, error) {
	var scope parsedScopeFilter
	p := strings.TrimSpace(project)
	switch {
	case p == "" || strings.EqualFold(p, "general"):
		scope.generalOnly = true
	case strings.EqualFold(p, "all"):
	default:
		scope.project = p
		scope.includeGeneral = true
	}
	if len(languages) > 0 {
		langs, err := store.NormalizeLearningLanguages(languages)
		if err != nil {
			return parsedScopeFilter{}, err
		}
		if len(langs) > 0 {
			scope.languages = langs
			scope.includeLanguageAgnostic = true
		}
	}
	return scope, nil
}

// ListResources queries curated resources using the given filter.
func (s *Server) ListResources(ctx context.Context, filter *store.ResourceFilter) ([]store.Resource, error) {
	return s.listResources(ctx, filter)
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

func resourceInputFromAPI(req *api.SaveResourceRequest) store.SaveResourceInput {
	return store.SaveResourceInput{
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
}

// SaveResource validates, secret-scans, embeds, and persists a curated resource.
// When autoSlug is true and in.ID is blank, a unique slug is generated from title and URL.
func (s *Server) SaveResource(ctx context.Context, in *store.SaveResourceInput, autoSlug bool) (store.Resource, error) {
	if in == nil {
		return store.Resource{}, httpx.BadRequestError{Msg: "resource input is required"}
	}
	copyIn := *in
	if autoSlug && strings.TrimSpace(copyIn.ID) == "" {
		normURL, err := store.NormalizeResourceURL(strings.TrimSpace(copyIn.URL))
		if err != nil {
			return store.Resource{}, httpx.BadRequestError{Msg: err.Error()}
		}
		picked, err := s.pickUniqueResourceID(ctx, store.SlugifyResourceID(strings.TrimSpace(copyIn.Title), normURL), normURL)
		if err != nil {
			return store.Resource{}, err
		}
		copyIn.ID = picked
	}
	return s.saveResource(ctx, &copyIn)
}

func (s *Server) saveResource(ctx context.Context, in *store.SaveResourceInput) (store.Resource, error) {
	if err := store.ValidateResourceInput(in); err != nil {
		return store.Resource{}, httpx.BadRequestError{Msg: err.Error()}
	}
	if err := store.CheckResourceSecrets(in); err != nil {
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
	return s.store.SaveResource(ctx, in)
}

// GetResource fetches one curated resource by ID.
func (s *Server) GetResource(ctx context.Context, id string) (store.Resource, error) {
	return s.getResource(ctx, id)
}

func (s *Server) getResource(ctx context.Context, id string) (store.Resource, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return store.Resource{}, httpx.BadRequestError{Msg: "id is required"}
	}
	return s.store.GetResource(ctx, id)
}

// DeleteResource deletes one curated resource and its record links.
func (s *Server) DeleteResource(ctx context.Context, id string) error {
	return s.deleteResource(ctx, id)
}

func (s *Server) deleteResource(ctx context.Context, id string) error {
	id = strings.TrimSpace(id)
	if id == "" {
		return httpx.BadRequestError{Msg: "id is required"}
	}
	return s.store.DeleteResource(ctx, id)
}

func (s *Server) handleListResources(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	scope, err := parseHTTPScopeFilter(q)
	if err != nil {
		httpx.WriteError(w, httpx.BadRequestError{Msg: err.Error()})
		return
	}
	filter := store.ResourceFilter{
		Project:                 scope.project,
		GeneralOnly:             scope.generalOnly,
		IncludeGeneral:          scope.includeGeneral,
		Languages:               scope.languages,
		LanguageAgnosticOnly:    scope.languageAgnosticOnly,
		IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
		Query:                   strings.TrimSpace(q.Get("q")),
		Limit:                   httpx.ParseIntQuery(q.Get("limit"), 100),
	}
	if rawTopics := strings.TrimSpace(q.Get("topics")); rawTopics != "" && !strings.EqualFold(rawTopics, "all") {
		topics, err := store.ParseResourceTopics(rawTopics)
		if err != nil {
			httpx.WriteError(w, httpx.BadRequestError{Msg: err.Error()})
			return
		}
		filter.Topics = topics
	}

	rows, err := s.listResources(r.Context(), &filter)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Resources []store.Resource `json:"resources"`
	}{Resources: rows})
}

func (s *Server) handleGetResource(w http.ResponseWriter, r *http.Request) {
	res, err := s.getResource(r.Context(), r.URL.Query().Get("id"))
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleSaveResource(w http.ResponseWriter, r *http.Request) {
	var req api.SaveResourceRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	in := resourceInputFromAPI(&req)
	res, err := s.saveResource(r.Context(), &in)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleDeleteResource(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if err := s.deleteResource(r.Context(), id); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": id})
}
