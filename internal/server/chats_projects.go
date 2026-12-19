package server

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"maps"
	"net/http"
	"slices"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/store"
)

func (s *Server) handleListChatHashes(w http.ResponseWriter, r *http.Request) {
	hashes, err := s.store.ListChatHashes(r.Context())
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Hashes map[string]string `json:"hashes"`
	}{Hashes: hashes})
}

// IngestChats submits chat transcripts and optional project-repo mappings for background learning extraction.
func (s *Server) IngestChats(ctx context.Context, req api.IngestChatsRequest) api.IngestChatsResponse {
	var res api.IngestChatsResponse
	candidateRepos := make([]string, 0, len(req.Chats)+len(req.ProjectRepos))
	for i := range req.Chats {
		ch := &req.Chats[i]
		queued, err := s.store.UpsertChatSession(ctx, *ch)
		if err != nil {
			label := cmp.Or(ch.ID, ch.SourceAgent+":"+ch.ExternalID)
			res.Errors = append(res.Errors, fmt.Sprintf("%s: %v", label, err))
			continue
		}
		if queued {
			res.Queued++
		} else {
			res.Unchanged++
		}
		if ch.RepoFullName != "" {
			candidateRepos = append(candidateRepos, ch.RepoFullName)
		}
	}
	for _, mapping := range req.ProjectRepos {
		if err := s.store.UpsertProjectRepo(ctx, mapping.Project, mapping.RepoFullName); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("repo %s->%s: %v", mapping.Project, mapping.RepoFullName, err))
			continue
		}
		candidateRepos = append(candidateRepos, mapping.RepoFullName)
	}
	s.triggerNewRepoSyncs(ctx, candidateRepos)
	if res.Queued > 0 {
		s.publishBusEvent(eventbus.Event{
			Topic:           eventbus.TopicJob,
			Action:          "enqueued",
			AffectsJobs:     true,
			WakeJobs:        true,
			AffectsStats:    true,
			AffectsProjects: true,
		})
	}
	return res
}

func (s *Server) handleIngestChats(w http.ResponseWriter, r *http.Request) {
	var req api.IngestChatsRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res := s.IngestChats(r.Context(), req)
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) triggerNewRepoSyncs(ctx context.Context, candidateRepos []string) {
	if s.ghSyncer == nil || len(candidateRepos) == 0 {
		return
	}
	seen := map[string]bool{}
	for _, rawRepo := range candidateRepos {
		owner, name, ok := store.ParseGitHubRepo(rawRepo)
		if !ok {
			continue
		}
		full := owner + "/" + name
		key := strings.ToLower(full)
		if seen[key] || !s.ghSyncer.TracksRepo(full) {
			continue
		}
		seen[key] = true
		if _, err := s.store.GetGitHubRepo(ctx, full); !errors.Is(err, store.ErrNotFound) {
			continue
		}
		s.startBackground(func(bgCtx context.Context) { //nolint:contextcheck // background GitHub sync intentionally detaches from request context and uses server lifecycle context.
			syncCtx, cancel := context.WithTimeout(bgCtx, 2*time.Minute)
			defer cancel()
			sum, err := s.ghSyncer.SyncRepo(syncCtx, full)
			if err != nil && bgCtx.Err() == nil {
				slog.Warn("chat-triggered github sync failed", "repo", full, "err", err)
				return
			}
			if len(sum.Errors) > 0 && bgCtx.Err() == nil {
				slog.Warn("chat-triggered github sync completed with errors", "repo", full, "errors", sum.Errors)
			}
		})
	}
}

// SyncGitHub runs an immediate GitHub repository sync across configured owners and repos.
func (s *Server) SyncGitHub(ctx context.Context) (githubsync.SyncSummary, error) {
	if s.ghSyncer == nil {
		return githubsync.SyncSummary{}, httpx.ServiceUnavailableError{Msg: "github sync is not configured"}
	}
	return s.ghSyncer.SyncAll(ctx)
}

func (s *Server) handleSyncGitHub(w http.ResponseWriter, r *http.Request) {
	sum, err := s.SyncGitHub(r.Context())
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, sum)
}

// ListProjectNames returns sorted distinct non-empty project slugs across chats, learnings, and resources.
func (s *Server) ListProjectNames(ctx context.Context) []string {
	if s.store == nil {
		return nil
	}
	seen := make(map[string]struct{})
	add := func(p string) {
		if p != "" {
			seen[p] = struct{}{}
		}
	}
	if summaries, err := s.store.ListProjectSummaries(ctx); err == nil {
		for i := range summaries {
			add(summaries[i].Project)
		}
	}
	if lProjects, err := s.store.ListLearningProjects(ctx); err == nil {
		for _, p := range lProjects {
			add(p)
		}
	}
	if rProjects, err := s.store.ListResourceProjects(ctx); err == nil {
		for _, p := range rProjects {
			add(p)
		}
	}
	return slices.Sorted(maps.Keys(seen))
}

func (s *Server) handleListProjectAliases(w http.ResponseWriter, r *http.Request) {
	aliases, err := s.store.ListProjectAliases(r.Context())
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Aliases []store.ProjectAlias `json:"aliases"`
	}{Aliases: aliases})
}

// SetProjectAlias binds an alias slug to a canonical project and notifies watchers.
func (s *Server) SetProjectAlias(ctx context.Context, alias, canonical string) (store.ProjectAlias, error) {
	pa, err := s.store.SetProjectAlias(ctx, alias, canonical)
	if err != nil {
		return store.ProjectAlias{}, err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicProject,
		Action:          "alias.set",
		Project:         pa.Canonical,
		TargetID:        pa.Alias,
		AffectsProjects: true,
	})
	return pa, nil
}

// DeleteProjectAlias deletes a project alias mapping and notifies watchers.
func (s *Server) DeleteProjectAlias(ctx context.Context, alias string) error {
	clean := strings.TrimSpace(alias)
	if clean == "" {
		return httpx.BadRequestError{Msg: "alias is required"}
	}
	if err := s.store.DeleteProjectAlias(ctx, clean); err != nil {
		return err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicProject,
		Action:          "alias.deleted",
		TargetID:        clean,
		Deleted:         true,
		AffectsProjects: true,
	})
	return nil
}

// MergeProject moves records from one project slug to another and notifies watchers.
func (s *Server) MergeProject(ctx context.Context, from, to string) (store.MergeProjectResult, error) {
	res, err := s.store.MergeProject(ctx, from, to)
	if err != nil {
		return store.MergeProjectResult{}, err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicProject,
		Action:          "merged",
		Project:         res.To,
		TargetID:        res.From,
		AffectsJobs:     true,
		AffectsStats:    true,
		AffectsProjects: true,
		Activity: &eventbus.Activity{
			Topic:  eventbus.TopicProject,
			Action: "merged",
			Title:  fmt.Sprintf("%s -> %s", res.From, res.To),
			Detail: "project merged",
		},
	})
	return res, nil
}

func (s *Server) handleSetProjectAlias(w http.ResponseWriter, r *http.Request) {
	var req api.SetProjectAliasRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	pa, err := s.SetProjectAlias(r.Context(), req.Alias, req.Canonical)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, pa)
}

func (s *Server) handleDeleteProjectAlias(w http.ResponseWriter, r *http.Request) {
	alias := strings.TrimSpace(r.URL.Query().Get("alias"))
	if alias == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "alias query parameter is required"})
		return
	}
	if err := s.DeleteProjectAlias(r.Context(), alias); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": alias})
}

func (s *Server) handleMergeProject(w http.ResponseWriter, r *http.Request) {
	var req api.MergeProjectRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.MergeProject(r.Context(), req.From, req.To)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}
