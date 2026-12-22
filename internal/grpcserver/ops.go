package grpcserver

import (
	"context"
	"strings"
	"time"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type opsServer struct {
	pb.UnimplementedOpsServiceServer
	srv *server.Server
}

func probeServerMeta(ctx context.Context, srv *server.Server) *pb.GetMetaResponse {
	dbStatus, _ := srv.CheckHealth(ctx)

	var (
		temporalUIURL   string
		temporalEnabled bool
	)
	if rev := srv.Reviews(); rev != nil {
		temporalUIURL = rev.TemporalUIURL()
		temporalEnabled = rev.HasAuditWorkflow()
	}

	return &pb.GetMetaResponse{
		Version:         srv.Version(),
		PublicUrl:       srv.PublicURL(),
		TemporalUiUrl:   temporalUIURL,
		TemporalEnabled: temporalEnabled,
		DatabaseStatus:  dbStatus,
	}
}

func (s *opsServer) GetMeta(ctx context.Context, _ *pb.GetMetaRequest) (*pb.GetMetaResponse, error) {
	probeCtx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	meta := probeServerMeta(probeCtx, s.srv)
	if st := s.srv.Store(); st != nil && meta.GetDatabaseStatus() == "ok" {
		if stats, err := st.Stats(probeCtx); err == nil {
			meta.Stats = storeStatsToProto(&stats)
		}
	}
	return meta, nil
}

func (s *opsServer) GetPrompts(ctx context.Context, _ *pb.GetPromptsRequest) (*pb.GetPromptsResponse, error) {
	rawTemplates := reviewwf.BasePromptTemplates()
	templates := make([]*pb.PromptTemplate, 0, len(rawTemplates))
	for i := range rawTemplates {
		t := &rawTemplates[i]
		templates = append(templates, &pb.PromptTemplate{
			Id:          t.ID,
			Title:       t.Title,
			Description: t.Description,
			BodyMd:      t.BodyMD,
			Category:    t.Category,
		})
	}

	rawSkills := reviewwf.BuiltinInjectedSkills()
	skills := make([]*pb.BuiltinInjectedSkill, 0, len(rawSkills))
	for i := range rawSkills {
		sk := &rawSkills[i]
		skills = append(skills, &pb.BuiltinInjectedSkill{
			Name:        sk.Name,
			Description: sk.Description,
			ContentMd:   sk.ContentMD,
		})
	}

	var reviewSkills []*pb.ReviewSkillSummary
	if st := s.srv.Store(); st != nil {
		rows, err := st.ListReviewSkills(ctx, store.ReviewSkillFilter{IncludeDisabled: true})
		if err != nil {
			return nil, toGRPCError(err)
		}
		reviewSkills = make([]*pb.ReviewSkillSummary, 0, len(rows))
		for i := range rows {
			sk := &rows[i]
			reviewSkills = append(reviewSkills, &pb.ReviewSkillSummary{
				Name:         sk.Name,
				Description:  sk.Description,
				Project:      sk.Project,
				Languages:    sk.Languages,
				PathPatterns: sk.PathPatterns,
				Lenses:       sk.Lenses,
				Enabled:      sk.Enabled,
				HasOverlay:   strings.TrimSpace(sk.OverlayMD) != "",
				FileCount:    clampInt32(sk.FileCount),
				TotalBytes:   sk.TotalBytes,
			})
		}
	}

	return &pb.GetPromptsResponse{
		Templates:    templates,
		Skills:       skills,
		ReviewSkills: reviewSkills,
	}, nil
}
