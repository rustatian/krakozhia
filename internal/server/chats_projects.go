package server

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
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

func (s *Server) handleIngestChats(w http.ResponseWriter, r *http.Request) {
	var req api.IngestChatsRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	var res api.IngestChatsResponse
	candidateRepos := make([]string, 0, len(req.Chats)+len(req.ProjectRepos))
	for i := range req.Chats {
		ch := &req.Chats[i]
		queued, err := s.store.UpsertChatSession(r.Context(), *ch)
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
		if err := s.store.UpsertProjectRepo(r.Context(), mapping.Project, mapping.RepoFullName); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("repo %s->%s: %v", mapping.Project, mapping.RepoFullName, err))
			continue
		}
		candidateRepos = append(candidateRepos, mapping.RepoFullName)
	}
	s.triggerNewRepoSyncs(r.Context(), candidateRepos)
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

func (s *Server) handleSyncGitHub(w http.ResponseWriter, r *http.Request) {
	if s.ghSyncer == nil {
		httpx.WriteError(w, httpx.ServiceUnavailableError{Msg: "github sync is not configured"})
		return
	}
	sum, err := s.ghSyncer.SyncAll(r.Context())
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, sum)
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

func (s *Server) handleSetProjectAlias(w http.ResponseWriter, r *http.Request) {
	var req api.SetProjectAliasRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	pa, err := s.store.SetProjectAlias(r.Context(), req.Alias, req.Canonical)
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
	if err := s.store.DeleteProjectAlias(r.Context(), alias); err != nil {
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
	res, err := s.store.MergeProject(r.Context(), req.From, req.To)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}
