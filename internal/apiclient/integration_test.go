package apiclient_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"os"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/stats"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/grpcserver"
	"github.com/rustatian/krakozhia/internal/inference"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type stubIntegrationInference struct {
	vec []float32
}

func (s *stubIntegrationInference) unitVec() []float32 {
	if len(s.vec) == 0 {
		s.vec = make([]float32, 1024)
		s.vec[0] = 1
	}
	return s.vec
}

func (s *stubIntegrationInference) Health(context.Context) error { return nil }

func (s *stubIntegrationInference) EmbedQuery(context.Context, string) ([]float32, error) {
	return s.unitVec(), nil
}

func (s *stubIntegrationInference) EmbedDocument(context.Context, string) ([]float32, error) {
	return s.unitVec(), nil
}

func (s *stubIntegrationInference) EmbedDocuments(_ context.Context, texts []string) ([][]float32, error) {
	out := make([][]float32, len(texts))
	for i := range texts {
		out[i] = s.unitVec()
	}
	return out, nil
}

func (s *stubIntegrationInference) ChatJSON(context.Context, string, string, int) (string, error) {
	return "{}", nil
}

func (s *stubIntegrationInference) Rerank(_ context.Context, _ string, docs []string) ([]inference.RerankResult, error) {
	out := make([]inference.RerankResult, len(docs))
	for i := range docs {
		out[i] = inference.RerankResult{Index: i, Score: float64(len(docs) - i)}
	}
	return out, nil
}

type watchMethodKey struct{}

type watchReadyStatsHandler struct {
	revOnce sync.Once
	revCh   chan struct{}
	tutOnce sync.Once
	tutCh   chan struct{}
}

func newWatchReadyStatsHandler() *watchReadyStatsHandler {
	return &watchReadyStatsHandler{
		revCh: make(chan struct{}),
		tutCh: make(chan struct{}),
	}
}

func (h *watchReadyStatsHandler) TagRPC(ctx context.Context, info *stats.RPCTagInfo) context.Context {
	return context.WithValue(ctx, watchMethodKey{}, info.FullMethodName)
}

func (h *watchReadyStatsHandler) HandleRPC(ctx context.Context, st stats.RPCStats) {
	if _, ok := st.(*stats.InPayload); !ok {
		return
	}
	method, _ := ctx.Value(watchMethodKey{}).(string)
	switch method {
	case pb.ReviewService_WatchReviewEvents_FullMethodName:
		h.revOnce.Do(func() { close(h.revCh) })
	case pb.TutorialService_WatchTutorialEvents_FullMethodName:
		h.tutOnce.Do(func() { close(h.tutCh) })
	}
}

func (h *watchReadyStatsHandler) TagConn(ctx context.Context, _ *stats.ConnTagInfo) context.Context {
	return ctx
}

func (h *watchReadyStatsHandler) HandleConn(context.Context, stats.ConnStats) {}

func openIntegrationTestStore(t *testing.T) *store.Store {
	t.Helper()

	dsn := strings.TrimSpace(os.Getenv("KRAKOZHIA_TEST_DSN"))
	if dsn == "" {
		t.Skip("KRAKOZHIA_TEST_DSN not set")
	}

	var raw [6]byte
	if _, err := rand.Read(raw[:]); err != nil {
		t.Fatalf("rand schema suffix: %v", err)
	}
	schema := "krakozhia_apiclient_" + hex.EncodeToString(raw[:])

	adminStore, err := store.Open(t.Context(), dsn)
	if err != nil {
		t.Fatalf("open admin store: %v", err)
	}
	if err := adminStore.Exec(t.Context(), fmt.Sprintf("CREATE SCHEMA %s", schema)); err != nil {
		adminStore.Close()
		t.Fatalf("create schema %s: %v", schema, err)
	}
	t.Cleanup(func() {
		cleanCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 10*time.Second)
		defer cancel()
		_ = adminStore.Exec(cleanCtx, fmt.Sprintf("DROP SCHEMA IF EXISTS %s CASCADE", schema))
		adminStore.Close()
	})

	st, err := store.OpenWithSearchPath(t.Context(), dsn, schema+",public")
	if err != nil {
		t.Fatalf("open schema store %s: %v", schema, err)
	}
	t.Cleanup(st.Close)

	if err := st.Migrate(t.Context()); err != nil {
		t.Fatalf("migrate schema %s: %v", schema, err)
	}
	return st
}

func TestAPIClientPostgresRoundTrip(t *testing.T) {
	st := openIntegrationTestStore(t)

	const token = "it-secret-token"
	srv := server.New(server.Config{
		Store:     st,
		Inference: &stubIntegrationInference{},
		Token:     token,
		Version:   "test",
		PublicURL: "https://kb.test",
	})
	grpcSrv := grpcserver.New(grpcserver.Config{
		Server: srv,
		Token:  token,
	})

	var lc net.ListenConfig
	lis, err := lc.Listen(t.Context(), "tcp", "127.0.0.1:0")
	if err != nil {
		srv.Close()
		t.Fatalf("listen tcp: %v", err)
	}

	serveErr := make(chan error, 1)
	go func() {
		serveErr <- grpcSrv.Serve(lis)
	}()

	t.Cleanup(func() {
		shutCtx, cancel := context.WithTimeout(context.WithoutCancel(t.Context()), 5*time.Second)
		defer cancel()
		grpcSrv.Shutdown(shutCtx)
		srv.Close()
		_ = lis.Close()
		if err := <-serveErr; err != nil && !errors.Is(err, net.ErrClosed) {
			t.Logf("grpcSrv.Serve: %v", err)
		}
	})

	readyH := newWatchReadyStatsHandler()
	client, err := apiclient.New("grpc://"+lis.Addr().String(), token, apiclient.WithBaseURL("https://kb.test"), apiclient.WithDialOptions(grpc.WithStatsHandler(readyH)))
	if err != nil {
		t.Fatalf("apiclient.New: %v", err)
	}
	t.Cleanup(func() {
		_ = client.Close()
	})

	ctx, cancel := context.WithTimeout(t.Context(), 30*time.Second)
	defer cancel()

	// 1. Documents and search.
	docRes, err := client.SaveDocument(ctx, api.SaveDocumentRequest{
		Project:     "itproj",
		Name:        "spec",
		DocType:     "spec",
		Title:       "Integration Spec",
		Content:     "# Integration Spec\n\nPgvector gRPC transport contract.\n",
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveDocument: %v", err)
	}
	if docRes.ID != "itproj/spec" || docRes.Revision != 1 || docRes.ChunkCount == 0 {
		t.Fatalf("unexpected SaveDocument result: %+v", docRes)
	}

	gotDoc, err := client.GetDocument(ctx, "itproj/spec", 0)
	if err != nil {
		t.Fatalf("GetDocument: %v", err)
	}
	if gotDoc.Document == nil || gotDoc.Document.Title != "Integration Spec" || !strings.Contains(gotDoc.Document.ContentMD, "Pgvector gRPC transport") {
		t.Fatalf("unexpected GetDocument result: %+v", gotDoc)
	}

	searchResp, err := client.Search(ctx, api.SearchRequest{
		Form:       store.FormHybrid,
		Query:      "Pgvector gRPC transport",
		Kind:       "doc",
		Project:    "itproj",
		Limit:      5,
		DedupeDocs: true,
	})
	if err != nil {
		t.Fatalf("Search: %v", err)
	}
	if !slices.ContainsFunc(searchResp.Hits, func(h store.SearchHit) bool { return h.DocumentID == "itproj/spec" }) {
		t.Fatalf("Search hits missing itproj/spec: %+v", searchResp.Hits)
	}

	// 2. Learnings.
	savedLearning, err := client.SaveLearning(ctx, api.SaveLearningRequest{
		ID:          "it-learning",
		Project:     "itproj",
		Languages:   []string{"go"},
		Category:    "engineering",
		Title:       "Integration learning",
		Content:     "Verify gRPC client behavior against PostgreSQL.",
		Status:      store.LearningStatusActive,
		SourceAgent: "antigravity",
	})
	if err != nil {
		t.Fatalf("SaveLearning: %v", err)
	}
	if savedLearning.ID != "it-learning" {
		t.Fatalf("unexpected SaveLearning: %+v", savedLearning)
	}

	learnings, err := client.ListLearnings(ctx, apiclient.ListLearningsOptions{
		Project:         "itproj",
		IncludeGeneral:  true,
		Languages:       "go",
		IncludeAgnostic: true,
		Limit:           50,
	})
	if err != nil {
		t.Fatalf("ListLearnings: %v", err)
	}
	if !slices.ContainsFunc(learnings, func(l store.Learning) bool { return l.ID == "it-learning" }) {
		t.Fatalf("ListLearnings missing it-learning: %+v", learnings)
	}

	// 3. Notes sync and hashes.
	syncRes, err := client.SyncNotes(ctx, api.SyncNotesRequest{
		Notes: []api.SaveNoteRequest{
			{
				ID:          "-itproj/note-1",
				Project:     "itproj",
				NoteType:    "project",
				Name:        "note-1",
				Description: "Integration note",
				Content:     "Note body text.",
				SourceAgent: "claude",
			},
		},
	})
	if err != nil {
		t.Fatalf("SyncNotes: %v", err)
	}
	if syncRes.Written != 1 || len(syncRes.Errors) != 0 {
		t.Fatalf("unexpected SyncNotes result: %+v", syncRes)
	}

	noteHashes, err := client.ListNoteHashes(ctx)
	if err != nil {
		t.Fatalf("ListNoteHashes: %v", err)
	}
	if noteHashes["-itproj/note-1"] == "" {
		t.Fatalf("ListNoteHashes missing -itproj/note-1: %+v", noteHashes)
	}

	// 4. Chats ingest and hashes.
	ingestRes, err := client.IngestChats(ctx, api.IngestChatsRequest{
		Chats: []store.IngestChatInput{
			{
				ID:             "claude:chat-it-1",
				SourceAgent:    "claude",
				ExternalID:     "chat-it-1",
				Project:        "itproj",
				RawExcerpt:     "Human: check gRPC ingest\nAssistant: done",
				TranscriptHash: "hash-it-1",
			},
		},
	})
	if err != nil {
		t.Fatalf("IngestChats: %v", err)
	}
	if ingestRes.Queued != 1 || len(ingestRes.Errors) != 0 {
		t.Fatalf("unexpected IngestChats result: %+v", ingestRes)
	}

	chatHashes, err := client.ListChatHashes(ctx)
	if err != nil {
		t.Fatalf("ListChatHashes: %v", err)
	}
	if chatHashes["claude:chat-it-1"] != "hash-it-1" {
		t.Fatalf("chatHashes[claude:chat-it-1] = %q, want hash-it-1", chatHashes["claude:chat-it-1"])
	}

	// 5. Reviews and WatchReview woken by CreateComment.
	createdRev, err := client.CreateReview(ctx, &api.CreateReviewRequest{
		Project:        "itproj",
		Title:          "Integration Review",
		Branch:         "feat/it",
		BaseRef:        "main",
		SnapshotOrigin: store.SnapshotOriginCommit,
		SourceAgent:    "antigravity",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package main\n\nfunc main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if createdRev.ReviewID == "" || !strings.HasPrefix(createdRev.URL, "https://kb.test/reviews/") {
		t.Fatalf("unexpected CreateReview response: %+v", createdRev)
	}

	revDetail, err := client.GetReviewDetail(ctx, createdRev.ReviewID, 0)
	if err != nil {
		t.Fatalf("GetReviewDetail: %v", err)
	}
	if revDetail.Review.ID != createdRev.ReviewID || len(revDetail.Files) != 1 {
		t.Fatalf("unexpected GetReviewDetail: %+v", revDetail)
	}

	type reviewWatchOutcome struct {
		ev  api.ReviewEvent
		err error
	}
	revWatchCh := make(chan reviewWatchOutcome, 1)
	go func() {
		watchCtx, watchCancel := context.WithTimeout(ctx, 10*time.Second)
		defer watchCancel()
		ev, wErr := client.WatchReview(watchCtx, createdRev.ReviewID, 0, false)
		revWatchCh <- reviewWatchOutcome{ev: ev, err: wErr}
	}()

	select {
	case <-readyH.revCh:
	case <-ctx.Done():
		t.Fatalf("timed out waiting for WatchReview initial frame: %v", ctx.Err())
	}
	if _, err := srv.Reviews().CreateComment(ctx, &store.AddReviewCommentInput{
		ReviewID: createdRev.ReviewID,
		Revision: 1,
		Side:     "general",
		Body:     "Check error return.",
	}); err != nil {
		t.Fatalf("Reviews().CreateComment: %v", err)
	}

	revOut := <-revWatchCh
	if revOut.err != nil {
		t.Fatalf("WatchReview: %v", revOut.err)
	}
	if revOut.ev.Event != "comment.created" || revOut.ev.Comment == nil || revOut.ev.Comment.Body != "Check error return." || revOut.ev.AfterComment <= 0 {
		t.Fatalf("unexpected WatchReview event: %+v", revOut.ev)
	}

	// 6. Tutorials and WatchTutorial woken by CreateComment.
	createdTut, err := client.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project:     "itproj",
		Title:       "Integration Tutorial",
		SourceAgent: "antigravity",
		Manual:      true,
	})
	if err != nil {
		t.Fatalf("CreateTutorial: %v", err)
	}
	if createdTut.ID == "" {
		t.Fatalf("expected non-empty Tutorial ID: %+v", createdTut)
	}

	pushedTut, err := client.PushTutorialSteps(ctx, createdTut.ID, "", []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Step 0",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "main.go",
					ChangeType:   store.FileChangeAdded,
					Language:     "go",
					AddedLines:   3,
					AfterContent: "package main\n\nfunc main() {}\n",
				},
			},
		},
	})
	if err != nil {
		t.Fatalf("PushTutorialSteps: %v", err)
	}
	if len(pushedTut.Steps) != 1 {
		t.Fatalf("unexpected PushTutorialSteps: %+v", pushedTut)
	}

	tutDetail, err := client.GetTutorial(ctx, createdTut.ID)
	if err != nil {
		t.Fatalf("GetTutorial: %v", err)
	}
	if tutDetail.Tutorial.ID != createdTut.ID || len(tutDetail.Steps) != 1 {
		t.Fatalf("unexpected GetTutorial: %+v", tutDetail)
	}

	type tutWatchOutcome struct {
		ev  api.TutorialEvent
		err error
	}
	tutWatchCh := make(chan tutWatchOutcome, 1)
	go func() {
		watchCtx, watchCancel := context.WithTimeout(ctx, 10*time.Second)
		defer watchCancel()
		ev, wErr := client.WatchTutorial(watchCtx, createdTut.ID, 0)
		tutWatchCh <- tutWatchOutcome{ev: ev, err: wErr}
	}()

	select {
	case <-readyH.tutCh:
	case <-ctx.Done():
		t.Fatalf("timed out waiting for WatchTutorial initial frame: %v", ctx.Err())
	}
	if _, err := srv.Tutorials().CreateComment(ctx, &store.AddTutorialCommentInput{
		TutorialID: createdTut.ID,
		StepIndex:  0,
		Side:       store.TutorialCommentSideGeneral,
		Body:       "Why init here?",
	}); err != nil {
		t.Fatalf("Tutorials().CreateComment: %v", err)
	}

	tutOut := <-tutWatchCh
	if tutOut.err != nil {
		t.Fatalf("WatchTutorial: %v", tutOut.err)
	}
	if tutOut.ev.Event != "tutorial.comment.created" || tutOut.ev.Comment == nil || tutOut.ev.Comment.Body != "Why init here?" || tutOut.ev.AfterComment <= 0 {
		t.Fatalf("unexpected WatchTutorial event: %+v", tutOut.ev)
	}
}
