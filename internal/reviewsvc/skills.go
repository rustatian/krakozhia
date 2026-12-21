package reviewsvc

import (
	"context"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

// ListSkills returns stored review skills matching filter.
func (s *Service) ListSkills(ctx context.Context, filter store.ReviewSkillFilter) ([]store.ReviewSkill, error) {
	if s.store == nil {
		return nil, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	return s.store.ListReviewSkills(ctx, filter)
}

// GetSkill returns one stored review skill together with all file payloads.
func (s *Service) GetSkill(ctx context.Context, name string) (store.ReviewSkillDetail, error) {
	if s.store == nil {
		return store.ReviewSkillDetail{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	return s.store.GetReviewSkill(ctx, name)
}

// UpsertSkill validates and stores one multi-file review skill.
func (s *Service) UpsertSkill(ctx context.Context, in *store.UpsertReviewSkillInput) (store.ReviewSkill, error) {
	if s.store == nil {
		return store.ReviewSkill{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	return s.store.UpsertReviewSkill(ctx, in)
}

// DeleteSkill removes one review skill and cascades to its stored files.
func (s *Service) DeleteSkill(ctx context.Context, name string) (bool, error) {
	if s.store == nil {
		return false, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	return s.store.DeleteReviewSkill(ctx, name)
}
