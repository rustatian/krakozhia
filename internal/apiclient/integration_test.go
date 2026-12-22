package apiclient_test

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"os"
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
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type watchMethodKey struct{}

type watchReadyStatsHandler struct {
	revOnce sync.Once
	revCh   chan struct{}
}

func newWatchReadyStatsHandler() *watchReadyStatsHandler {
	return &watchReadyStatsHandler{
		revCh: make(chan struct{}),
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
	if method == pb.ReviewService_WatchReviewEvents_FullMethodName {
		h.revOnce.Do(func() { close(h.revCh) })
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

	// Reviews and WatchReview woken by CreateComment.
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
}
