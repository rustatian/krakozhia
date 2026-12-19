package server

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/chunk"
	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

// SaveDocument validates, secret-scans, chunks, embeds, and persists a document revision.
func (s *Server) SaveDocument(ctx context.Context, req api.SaveDocumentRequest) (store.SaveDocumentResult, error) {
	project, err := store.ValidateProjectName(req.Project)
	if err != nil {
		return store.SaveDocumentResult{}, httpx.BadRequestError{Msg: err.Error()}
	}
	name := strings.TrimSpace(req.Name)
	docType := strings.TrimSpace(req.DocType)
	if name == "" || docType == "" {
		return store.SaveDocumentResult{}, httpx.BadRequestError{Msg: "project, name, and doc_type are required"}
	}
	if strings.Contains(name, "#") {
		return store.SaveDocumentResult{}, httpx.BadRequestError{Msg: "document name cannot contain #"}
	}
	if strings.TrimSpace(req.Content) == "" {
		return store.SaveDocumentResult{}, httpx.BadRequestError{Msg: "content is required"}
	}
	if findings := secrets.Scan(req.Title + "\n" + name + "\n" + req.Content); len(findings) > 0 {
		return store.SaveDocumentResult{}, &secrets.FindingsError{Findings: findings}
	}
	title := cmp.Or(strings.TrimSpace(req.Title), chunk.Title(req.Content), name)

	sections := chunk.Split(req.Content, title)
	chunkInputs := make([]store.ChunkInput, len(sections))
	texts := make([]string, len(sections))
	for i, sec := range sections {
		chunkInputs[i] = store.ChunkInput{Section: sec}
		texts[i] = sec.EmbedText()
	}

	skipEmbed := false
	if state, err := s.store.GetDocumentWriteState(ctx, project, name, req.Content); err == nil {
		if req.ExpectedRevision != nil && *req.ExpectedRevision != state.CurrentRevision {
			skipEmbed = true
		} else if state.Exists && state.ContentMatch && state.ChunkCount > 0 && state.MissingEmbeddings == 0 {
			skipEmbed = true
		}
	}
	if !skipEmbed && s.inf != nil && len(texts) > 0 {
		if vecs, err := s.inf.EmbedDocuments(ctx, texts); err == nil && len(vecs) == len(sections) {
			for i, vec := range vecs {
				chunkInputs[i].Embedding = vec
			}
		}
	}
	res, err := s.store.SaveDocument(ctx, store.SaveDocumentInput{
		Project:          project,
		Name:             name,
		DocType:          docType,
		Title:            title,
		Content:          req.Content,
		SourceAgent:      req.SourceAgent,
		ExpectedRevision: req.ExpectedRevision,
		Chunks:           chunkInputs,
	})
	if err != nil {
		return store.SaveDocumentResult{}, err
	}
	if !res.Unchanged {
		publishedProject, _, _ := strings.Cut(res.ID, "/")
		s.publishBusEvent(eventbus.Event{
			Topic:           eventbus.TopicDocument,
			Action:          "saved",
			Project:         cmp.Or(publishedProject, project),
			TargetID:        res.ID,
			AffectsJobs:     true,
			WakeJobs:        true,
			AffectsStats:    true,
			AffectsProjects: true,
			Activity: &eventbus.Activity{
				Topic:  eventbus.TopicDocument,
				Action: docType,
				Title:  title,
				Detail: fmt.Sprintf("rev %d · %s", res.Revision, docType),
			},
		})
	}
	return res, nil
}

// DeleteDocument removes a document, its revisions/chunks, record_links, and pending jobs, then notifies watchers.
func (s *Server) DeleteDocument(ctx context.Context, id string) error {
	trimmed := strings.TrimSpace(id)
	if trimmed == "" {
		return httpx.BadRequestError{Msg: "id is required"}
	}
	deletedID, err := s.store.DeleteDocument(ctx, trimmed)
	if err != nil {
		return err
	}
	project, _, _ := strings.Cut(deletedID, "/")
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicDocument,
		Action:          "deleted",
		Project:         project,
		TargetID:        deletedID,
		Deleted:         true,
		AffectsJobs:     true,
		AffectsStats:    true,
		AffectsProjects: true,
		Activity: &eventbus.Activity{
			Topic:  eventbus.TopicDocument,
			Action: "deleted",
			Title:  deletedID,
		},
	})
	return nil
}

// GetDocument loads either a full document revision or one chunk section by ID.
func (s *Server) GetDocument(ctx context.Context, id string, revision int) (api.GetDocumentResponse, error) {
	if strings.TrimSpace(id) == "" {
		return api.GetDocumentResponse{}, httpx.BadRequestError{Msg: "id is required"}
	}
	if docID, rawIdx, hasSection := strings.Cut(id, "#"); hasSection {
		if revision <= 0 {
			ch, err := s.store.GetChunk(ctx, id)
			if err != nil {
				return api.GetDocumentResponse{}, err
			}
			return api.GetDocumentResponse{Kind: "chunk", Chunk: &ch}, nil
		}
		secIdx, err := strconv.Atoi(strings.TrimSpace(rawIdx))
		if err != nil || secIdx < 0 {
			return api.GetDocumentResponse{}, store.ErrNotFound
		}
		doc, err := s.store.GetDocument(ctx, docID, revision)
		if err != nil {
			return api.GetDocumentResponse{}, err
		}
		if doc.Revision == doc.CurrentRevision {
			ch, err := s.store.GetChunkForRevision(ctx, fmt.Sprintf("%s#%d", doc.ID, secIdx), doc.Revision)
			if err == nil {
				return api.GetDocumentResponse{Kind: "chunk", Chunk: &ch}, nil
			}
			if !errors.Is(err, store.ErrNotFound) {
				return api.GetDocumentResponse{}, err
			}
		}
		sections := chunk.Split(doc.ContentMD, doc.Title)
		if secIdx >= len(sections) {
			return api.GetDocumentResponse{}, store.ErrNotFound
		}
		sec := sections[secIdx]
		return api.GetDocumentResponse{
			Kind: "chunk",
			Chunk: &store.Chunk{
				ID:           fmt.Sprintf("%s#%d", doc.ID, sec.Index),
				DocumentID:   doc.ID,
				SectionIndex: sec.Index,
				HeadingPath:  sec.HeadingPath,
				Content:      sec.Content,
				UpdatedAt:    doc.UpdatedAt,
			},
		}, nil
	}
	doc, err := s.store.GetDocument(ctx, id, revision)
	if err != nil {
		return api.GetDocumentResponse{}, err
	}
	return api.GetDocumentResponse{Kind: "document", Document: &doc}, nil
}

func (s *Server) saveNote(ctx context.Context, req api.SaveNoteRequest) (string, error) {
	if strings.TrimSpace(req.ID) == "" || strings.TrimSpace(req.Project) == "" ||
		strings.TrimSpace(req.NoteType) == "" || strings.TrimSpace(req.Name) == "" {
		return "", httpx.BadRequestError{Msg: "id, project, note_type, and name are required"}
	}
	if findings := secrets.Scan(req.ID + "\n" + req.Name + "\n" + req.Description + "\n" + req.Content); len(findings) > 0 {
		return "", &secrets.FindingsError{Findings: findings}
	}
	var vec []float32
	if s.inf != nil {
		embedText := store.NoteEmbedText(req.Name, req.Description, "", nil, req.Content)
		if emb, err := s.inf.EmbedDocument(ctx, embedText); err == nil {
			vec = emb
		}
	}
	if err := s.store.UpsertNote(ctx, store.UpsertNoteInput{
		ID:          req.ID,
		Project:     req.Project,
		NoteType:    req.NoteType,
		Name:        req.Name,
		Description: req.Description,
		Content:     req.Content,
		SourceAgent: req.SourceAgent,
		UpdatedAt:   req.UpdatedAt,
		Embedding:   vec,
	}); err != nil {
		return "", err
	}
	canonicalProject, err := s.store.ResolveProjectAlias(ctx, req.Project)
	if err != nil {
		canonicalProject = strings.TrimSpace(req.Project)
	}
	return canonicalProject, nil
}

// SaveNote validates, secret-scans, embeds, and upserts one memory note.
func (s *Server) SaveNote(ctx context.Context, req api.SaveNoteRequest) error {
	project, err := s.saveNote(ctx, req)
	if err != nil {
		return err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicNote,
		Action:          "saved",
		Project:         project,
		TargetID:        req.ID,
		AffectsJobs:     true,
		WakeJobs:        true,
		AffectsStats:    true,
		AffectsProjects: true,
		Activity: &eventbus.Activity{
			Topic:  eventbus.TopicNote,
			Action: "saved",
			Title:  cmp.Or(strings.TrimSpace(req.Name), req.ID),
			Detail: req.NoteType,
		},
	})
	return nil
}

// SyncNotes upserts and deletes notes in a single batch and returns per-item errors.
func (s *Server) SyncNotes(ctx context.Context, req api.SyncNotesRequest) api.SyncNotesResponse {
	var res api.SyncNotesResponse
	for _, n := range req.Notes {
		if _, err := s.saveNote(ctx, n); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("%s: %v", n.ID, err))
			continue
		}
		res.Written++
	}
	if res.Written > 0 {
		s.publishBusEvent(eventbus.Event{
			Topic:           eventbus.TopicNote,
			Action:          "synced",
			AffectsJobs:     true,
			WakeJobs:        true,
			AffectsStats:    true,
			AffectsProjects: true,
			Activity: &eventbus.Activity{
				Topic:  eventbus.TopicNote,
				Action: "synced",
				Title:  noteCountTitle(res.Written, "synced"),
			},
		})
	}
	if len(req.DeleteIDs) > 0 {
		if err := s.store.DeleteNotes(ctx, req.DeleteIDs); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("delete: %v", err))
		} else {
			res.Deleted = len(req.DeleteIDs)
			s.publishBusEvent(eventbus.Event{
				Topic:           eventbus.TopicNote,
				Action:          "deleted",
				Deleted:         true,
				AffectsJobs:     true,
				AffectsStats:    true,
				AffectsProjects: true,
				Activity: &eventbus.Activity{
					Topic:  eventbus.TopicNote,
					Action: "deleted",
					Title:  noteCountTitle(res.Deleted, "deleted"),
				},
			})
		}
	}
	return res
}

func noteCountTitle(count int, verb string) string {
	if count == 1 {
		return fmt.Sprintf("1 note %s", verb)
	}
	return fmt.Sprintf("%d notes %s", count, verb)
}

// RecordBenchmark validates and persists one structured benchmark measurement.
func (s *Server) RecordBenchmark(ctx context.Context, in store.RecordBenchmarkInput) (store.Benchmark, error) {
	if err := store.ValidateBenchmarkInput(in); err != nil {
		return store.Benchmark{}, httpx.BadRequestError{Msg: err.Error()}
	}
	out, err := s.store.RecordBenchmark(ctx, in)
	if err != nil {
		return store.Benchmark{}, err
	}
	s.publishBusEvent(eventbus.Event{
		Topic:           eventbus.TopicBenchmark,
		Action:          out.Status,
		Project:         out.Project,
		TargetID:        strconv.FormatInt(out.ID, 10),
		AffectsStats:    true,
		AffectsProjects: true,
		Activity: &eventbus.Activity{
			Topic:  eventbus.TopicBenchmark,
			Action: cmp.Or(out.Status, "recorded"),
			Title:  fmt.Sprintf("%s / %s", out.Suite, out.Metric),
			Detail: fmt.Sprintf("%g %s", out.Value, out.Unit),
		},
	})
	return out, nil
}

func (s *Server) handleSaveDocument(w http.ResponseWriter, r *http.Request) {
	var req api.SaveDocumentRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	res, err := s.SaveDocument(r.Context(), req)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleListDocuments(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	limit := httpx.ParseIntQuery(q.Get("limit"), 50)
	docs, err := s.store.ListDocuments(r.Context(), q.Get("project"), q.Get("type"), limit)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	if docs == nil {
		docs = []store.Document{}
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Documents []store.Document `json:"documents"`
	}{Documents: docs})
}

func (s *Server) handleGetDocument(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rev := httpx.ParseIntQuery(q.Get("revision"), 0)
	res, err := s.GetDocument(r.Context(), q.Get("id"), rev)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, res)
}

func (s *Server) handleDeleteDocument(w http.ResponseWriter, r *http.Request) {
	id := strings.TrimSpace(r.URL.Query().Get("id"))
	if id == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "id is required"})
		return
	}
	if err := s.DeleteDocument(r.Context(), id); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"deleted": id})
}

func (s *Server) handleListNoteHashes(w http.ResponseWriter, r *http.Request) {
	hashes, err := s.store.ListNoteHashes(r.Context())
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, struct {
		Hashes map[string]string `json:"hashes"`
	}{Hashes: hashes})
}

func (s *Server) handleSaveNote(w http.ResponseWriter, r *http.Request) {
	var req api.SaveNoteRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	if err := s.SaveNote(r.Context(), req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]string{"id": req.ID})
}

func (s *Server) handleSyncNotes(w http.ResponseWriter, r *http.Request) {
	var req api.SyncNotesRequest
	if err := httpx.DecodeJSON(w, r, &req); err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, s.SyncNotes(r.Context(), req))
}

func (s *Server) handleGetNote(w http.ResponseWriter, r *http.Request) {
	id := r.URL.Query().Get("id")
	if strings.TrimSpace(id) == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "id is required"})
		return
	}
	n, err := s.store.GetNote(r.Context(), id)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, n)
}

func (s *Server) handleRecordBenchmark(w http.ResponseWriter, r *http.Request) {
	var in store.RecordBenchmarkInput
	if err := httpx.DecodeJSON(w, r, &in); err != nil {
		httpx.WriteError(w, err)
		return
	}
	b, err := s.RecordBenchmark(r.Context(), in)
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, b)
}

func (s *Server) handleQueryBenchmarks(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	rows, err := s.store.QueryBenchmarks(r.Context(), store.BenchmarkFilter{
		Project:    q.Get("project"),
		Suite:      q.Get("suite"),
		Metric:     q.Get("metric"),
		Branch:     q.Get("branch"),
		GitCommit:  q.Get("commit"),
		Status:     q.Get("status"),
		LatestOnly: q.Get("latest") == "true",
		Limit:      httpx.ParseIntQuery(q.Get("limit"), 50),
	})
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, api.BenchmarksResponse{Benchmarks: rows})
}

func (s *Server) handleCompareBenchmarks(w http.ResponseWriter, r *http.Request) {
	q := r.URL.Query()
	project := strings.TrimSpace(q.Get("project"))
	suite := strings.TrimSpace(q.Get("suite"))
	metric := strings.TrimSpace(q.Get("metric"))
	if project == "" || suite == "" || metric == "" {
		httpx.WriteError(w, httpx.BadRequestError{Msg: "project, suite, and metric are required"})
		return
	}
	rows, err := s.store.CompareBenchmarks(r.Context(), project, suite, metric, httpx.ParseIntQuery(q.Get("limit"), 50))
	if err != nil {
		httpx.WriteError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, api.BenchmarksResponse{Benchmarks: rows})
}
