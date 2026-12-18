package apiclient

import (
	"context"
	"maps"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/store"
)

// Search runs a hybrid, vector, or text knowledge search query.
func (c *Client) Search(ctx context.Context, req api.SearchRequest) (api.SearchResponse, error) {
	form, err := searchFormToProto(req.Form)
	if err != nil {
		return api.SearchResponse{}, err
	}
	kind, err := recordKindToProto(req.Kind)
	if err != nil {
		return api.SearchResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.Search(callCtx, &pb.SearchRequest{
		Form:               form,
		Query:              req.Query,
		Kind:               kind,
		Project:            req.Project,
		ExcludeNoteProject: req.ExcludeNoteProject,
		Type:               req.Type,
		Tag:                req.Tag,
		State:              req.State,
		Limit:              clampInt32(req.Limit),
		DedupeDocs:         req.DedupeDocs,
		Rerank:             req.Rerank,
	})
	if err != nil {
		return api.SearchResponse{}, wrapGRPCError(callCtx, err)
	}
	hits := make([]store.SearchHit, 0, len(resp.GetHits()))
	for _, h := range resp.GetHits() {
		hit := searchHitFromProto(h)
		hit.URL = c.resolveURL(hit.URL)
		hits = append(hits, hit)
	}
	return api.SearchResponse{
		Hits:     hits,
		EmbedMs:  resp.GetEmbedMs(),
		QueryMs:  resp.GetQueryMs(),
		RerankMs: resp.GetRerankMs(),
		Degraded: resp.GetDegraded(),
	}, nil
}

// FindRelated traverses multi-hop graph links and semantic neighbors for a record.
func (c *Client) FindRelated(ctx context.Context, kind, id string, depth, limit int) (store.RelatedResult, error) {
	pbKind, err := recordKindToProto(kind)
	if err != nil {
		return store.RelatedResult{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.FindRelated(callCtx, &pb.FindRelatedRequest{
		Kind:  pbKind,
		Id:    id,
		Depth: clampInt32(depth),
		Limit: clampInt32(limit),
	})
	if err != nil {
		return store.RelatedResult{}, wrapGRPCError(callCtx, err)
	}
	links := make([]store.RelatedRecord, 0, len(resp.GetGraphLinks()))
	for _, rec := range resp.GetGraphLinks() {
		r := relatedRecordFromProto(rec)
		r.URL = c.resolveURL(r.URL)
		links = append(links, r)
	}
	neighbors := make([]store.RelatedRecord, 0, len(resp.GetSemanticNeighbors()))
	for _, rec := range resp.GetSemanticNeighbors() {
		r := relatedRecordFromProto(rec)
		r.URL = c.resolveURL(r.URL)
		neighbors = append(neighbors, r)
	}
	return store.RelatedResult{
		Kind:              resp.GetKind(),
		ID:                resp.GetId(),
		GraphLinks:        links,
		SemanticNeighbors: neighbors,
	}, nil
}

// SaveDocument secret-scans and saves a Markdown document revision.
func (c *Client) SaveDocument(ctx context.Context, req api.SaveDocumentRequest) (store.SaveDocumentResult, error) {
	var expRev *int32
	if req.ExpectedRevision != nil {
		expRev = new(clampInt32(*req.ExpectedRevision))
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SaveDocument(callCtx, &pb.SaveDocumentRequest{
		Project:          req.Project,
		Name:             req.Name,
		DocType:          req.DocType,
		Title:            req.Title,
		Content:          req.Content,
		SourceAgent:      req.SourceAgent,
		ExpectedRevision: expRev,
	})
	if err != nil {
		return store.SaveDocumentResult{}, wrapGRPCError(callCtx, err)
	}
	return store.SaveDocumentResult{
		ID:         resp.GetId(),
		Revision:   int(resp.GetRevision()),
		ChunkCount: int(resp.GetChunkCount()),
		Unchanged:  resp.GetUnchanged(),
	}, nil
}

// ListDocuments returns stored documents filtered by project and document type.
func (c *Client) ListDocuments(ctx context.Context, project, docType string, limit int) ([]store.Document, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListDocuments(callCtx, &pb.ListDocumentsRequest{
		Project: project,
		DocType: docType,
		Limit:   clampInt32(limit),
	})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	out := make([]store.Document, 0, len(resp.GetDocuments()))
	for _, d := range resp.GetDocuments() {
		if doc := documentFromProto(d); doc != nil {
			out = append(out, *doc)
		}
	}
	return out, nil
}

// GetDocument fetches a full document or a single section chunk.
func (c *Client) GetDocument(ctx context.Context, id string, revision int) (api.GetDocumentResponse, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.GetDocument(callCtx, &pb.GetDocumentRequest{
		Id:       id,
		Revision: clampInt32(revision),
	})
	if err != nil {
		return api.GetDocumentResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.GetDocumentResponse{
		Kind:     resp.GetKind(),
		Document: documentFromProto(resp.GetDocument()),
		Chunk:    chunkFromProto(resp.GetChunk()),
	}, nil
}

// GetNote fetches a memory note by ID.
func (c *Client) GetNote(ctx context.Context, id string) (store.Note, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.GetNote(callCtx, &pb.GetNoteRequest{Id: id})
	if err != nil {
		return store.Note{}, wrapGRPCError(callCtx, err)
	}
	return noteFromProto(resp.GetNote()), nil
}

// ListNoteHashes returns a map of note ID to content hash stored on the server.
func (c *Client) ListNoteHashes(ctx context.Context) (map[string]string, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListNoteHashes(callCtx, &pb.ListNoteHashesRequest{})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	if hashes := resp.GetHashes(); hashes != nil {
		return maps.Clone(hashes), nil
	}
	return map[string]string{}, nil
}

// SyncNotes uploads updated notes and deletes removed notes in one batch.
func (c *Client) SyncNotes(ctx context.Context, req api.SyncNotesRequest) (api.SyncNotesResponse, error) {
	notes := make([]*pb.SaveNoteRequest, 0, len(req.Notes))
	for i := range req.Notes {
		notes = append(notes, saveNoteRequestToProto(&req.Notes[i]))
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SyncNotes(callCtx, &pb.SyncNotesRequest{
		Notes:     notes,
		DeleteIds: req.DeleteIDs,
	})
	if err != nil {
		return api.SyncNotesResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.SyncNotesResponse{
		Written: int(resp.GetWritten()),
		Deleted: int(resp.GetDeleted()),
		Errors:  resp.GetErrors(),
	}, nil
}

// ListChatHashes returns a map of chat ID to transcript hash stored on the server.
func (c *Client) ListChatHashes(ctx context.Context) (map[string]string, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.ListChatHashes(callCtx, &pb.ListChatHashesRequest{})
	if err != nil {
		return nil, wrapGRPCError(callCtx, err)
	}
	if hashes := resp.GetHashes(); hashes != nil {
		return maps.Clone(hashes), nil
	}
	return map[string]string{}, nil
}

// IngestChats uploads redacted chat transcripts and project repository mappings.
func (c *Client) IngestChats(ctx context.Context, req api.IngestChatsRequest) (api.IngestChatsResponse, error) {
	chats := make([]*pb.IngestChatInput, 0, len(req.Chats))
	for i := range req.Chats {
		ch := &req.Chats[i]
		chats = append(chats, &pb.IngestChatInput{
			Id:             ch.ID,
			SourceAgent:    ch.SourceAgent,
			ExternalId:     ch.ExternalID,
			Project:        ch.Project,
			WorkspacePath:  ch.WorkspacePath,
			RepoFullName:   ch.RepoFullName,
			Title:          ch.Title,
			TranscriptHash: ch.TranscriptHash,
			RawExcerpt:     ch.RawExcerpt,
			StartedAt:      toTimestampPtr(ch.StartedAt),
			UpdatedAt:      toTimestampPtr(ch.UpdatedAt),
			RetryFailed:    ch.RetryFailed,
		})
	}
	repos := make([]*pb.ProjectRepoInput, 0, len(req.ProjectRepos))
	for i := range req.ProjectRepos {
		r := &req.ProjectRepos[i]
		repos = append(repos, &pb.ProjectRepoInput{
			Project:      r.Project,
			RepoFullName: r.RepoFullName,
		})
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.IngestChats(callCtx, &pb.IngestChatsRequest{
		Chats:        chats,
		ProjectRepos: repos,
	})
	if err != nil {
		return api.IngestChatsResponse{}, wrapGRPCError(callCtx, err)
	}
	return api.IngestChatsResponse{
		Queued:    int(resp.GetQueued()),
		Unchanged: int(resp.GetUnchanged()),
		Errors:    resp.GetErrors(),
	}, nil
}

// SyncGitHub triggers a synchronous GitHub sync pass on the server.
func (c *Client) SyncGitHub(ctx context.Context) (githubsync.SyncSummary, error) {
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.SyncGitHub(callCtx, &pb.SyncGitHubRequest{})
	if err != nil {
		return githubsync.SyncSummary{}, wrapGRPCError(callCtx, err)
	}
	return githubsync.SyncSummary{
		Owners:        int(resp.GetOwners()),
		ReposScanned:  int(resp.GetReposScanned()),
		ItemsUpserted: int(resp.GetItemsUpserted()),
		ItemsChanged:  int(resp.GetItemsChanged()),
		Errors:        resp.GetErrors(),
	}, nil
}

// Reembed recomputes vector embeddings for a paginated batch of rows.
func (c *Client) Reembed(ctx context.Context, req api.ReembedRequest) (api.ReembedResponse, error) {
	target, err := reembedTargetToProto(req.Target)
	if err != nil {
		return api.ReembedResponse{}, err
	}
	callCtx, cancel := c.unaryCtx(ctx)
	defer cancel()

	resp, err := c.kb.Reembed(callCtx, &pb.ReembedRequest{
		Target:    target,
		AfterId:   req.AfterID,
		BatchSize: clampInt32(req.BatchSize),
	})
	if err != nil {
		return api.ReembedResponse{}, wrapGRPCError(callCtx, err)
	}
	results := make([]api.ReembedTableResult, 0, len(resp.GetResults()))
	for _, r := range resp.GetResults() {
		if r == nil {
			continue
		}
		results = append(results, api.ReembedTableResult{
			Target:      reembedTargetFromProto(r.GetTarget()),
			Processed:   int(r.GetProcessed()),
			Updated:     int(r.GetUpdated()),
			NextAfterID: r.GetNextAfterId(),
			Done:        r.GetDone(),
		})
	}
	return api.ReembedResponse{
		Results:          results,
		GlobalRulesReset: resp.GetGlobalRulesReset(),
	}, nil
}
