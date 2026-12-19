package server

import (
	"context"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

type parsedScopeFilter struct {
	project                 string
	generalOnly             bool
	includeGeneral          bool
	languages               []string
	includeLanguageAgnostic bool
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
// When in.AutoSlug is true and in.ID is blank, a unique slug is atomically allocated from title and URL.
func (s *Server) SaveResource(ctx context.Context, in *store.SaveResourceInput) (store.Resource, error) {
	if in == nil {
		return store.Resource{}, httpx.BadRequestError{Msg: "resource input is required"}
	}
	copyIn := *in
	if err := store.ValidateResourceInput(&copyIn); err != nil {
		return store.Resource{}, httpx.BadRequestError{Msg: err.Error()}
	}
	if err := store.CheckResourceSecrets(&copyIn); err != nil {
		return store.Resource{}, err
	}
	if s.inf != nil {
		langs, _ := store.NormalizeLearningLanguages(copyIn.Languages)
		topics, _ := store.NormalizeResourceTopics(copyIn.Topics)
		embedText := store.ResourceEmbedText(copyIn.Title, langs, topics, copyIn.WhenToRead, copyIn.Notes)
		if vec, err := s.inf.EmbedDocument(ctx, embedText); err == nil {
			copyIn.Embedding = vec
		}
	}
	res, err := s.store.SaveResource(ctx, &copyIn)
	if err != nil {
		return store.Resource{}, err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicResource,
		Action:          "saved",
		Project:         res.Project,
		TargetID:        res.ID,
		AffectsStats:    true,
		AffectsProjects: true,
		Activity: &eventbus.Activity{
			Topic:  eventbus.TopicResource,
			Action: "saved",
			Title:  res.Title,
			Detail: res.URL,
		},
	})
	return res, nil
}

// GetResource fetches one curated resource by ID.
func (s *Server) GetResource(ctx context.Context, id string) (store.Resource, error) {
	id = strings.TrimSpace(id)
	if id == "" {
		return store.Resource{}, httpx.BadRequestError{Msg: "id is required"}
	}
	return s.store.GetResource(ctx, id)
}

// DeleteResource deletes one curated resource and its record links.
func (s *Server) DeleteResource(ctx context.Context, id string) error {
	id = strings.TrimSpace(id)
	if id == "" {
		return httpx.BadRequestError{Msg: "id is required"}
	}
	if err := s.store.DeleteResource(ctx, id); err != nil {
		return err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicResource,
		Action:          "deleted",
		TargetID:        id,
		Deleted:         true,
		AffectsStats:    true,
		AffectsProjects: true,
	})
	return nil
}
