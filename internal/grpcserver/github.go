package grpcserver

import (
	"context"
	"strings"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/eventbus"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

type githubServer struct {
	pb.UnimplementedGitHubServiceServer
	srv  *server.Server
	done <-chan struct{}
}

func (s *githubServer) store() (*store.Store, error) {
	if s.srv == nil || s.srv.Store() == nil {
		return nil, status.Error(codes.Unavailable, "store is not configured")
	}
	return s.srv.Store(), nil
}

func (s *githubServer) ListGitHubRepos(ctx context.Context, req *pb.ListGitHubReposRequest) (*pb.ListGitHubReposResponse, error) {
	st, err := s.store()
	if err != nil {
		return nil, err
	}
	repos, err := st.ListGitHubRepos(ctx, store.GitHubRepoFilter{
		Owner:           req.GetOwner(),
		Project:         req.GetProject(),
		IncludeArchived: req.GetIncludeArchived(),
		Query:           req.GetQuery(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.GitHubRepo, 0, len(repos))
	for i := range repos {
		out = append(out, githubRepoToProto(&repos[i]))
	}
	return &pb.ListGitHubReposResponse{Repos: out}, nil
}

func (s *githubServer) ListGitHubItems(ctx context.Context, req *pb.ListGitHubItemsRequest) (*pb.ListGitHubItemsResponse, error) {
	if req.GetLimit() < 0 {
		return nil, status.Error(codes.InvalidArgument, "limit must be non-negative")
	}
	st, err := s.store()
	if err != nil {
		return nil, err
	}
	items, nextCursor, err := st.ListGitHubItemsPage(ctx, store.GitHubItemFilter{
		Owner:        req.GetOwner(),
		RepoFullName: req.GetRepoFullName(),
		Project:      req.GetProject(),
		Kind:         req.GetKind(),
		State:        req.GetState(),
		Query:        req.GetQuery(),
		Limit:        int(req.GetLimit()),
		Cursor:       req.GetCursor(),
	})
	if err != nil {
		return nil, toGRPCError(err)
	}
	out := make([]*pb.GitHubItem, 0, len(items))
	for i := range items {
		out = append(out, githubItemToProto(&items[i]))
	}
	return &pb.ListGitHubItemsResponse{
		Items:      out,
		NextCursor: nextCursor,
	}, nil
}

func (s *githubServer) GetGitHubItem(ctx context.Context, req *pb.GetGitHubItemRequest) (*pb.GetGitHubItemResponse, error) {
	id := strings.TrimSpace(req.GetId())
	if id == "" {
		return nil, status.Error(codes.InvalidArgument, "id is required")
	}
	st, err := s.store()
	if err != nil {
		return nil, err
	}
	detail, err := st.GetGitHubItemDetail(ctx, id)
	if err != nil {
		return nil, toGRPCError(err)
	}
	comments := make([]*pb.GitHubComment, 0, len(detail.Comments))
	for i := range detail.Comments {
		comments = append(comments, githubCommentToProto(&detail.Comments[i]))
	}
	checkRuns := make([]*pb.GitHubCheckRun, 0, len(detail.CheckRuns))
	for i := range detail.CheckRuns {
		checkRuns = append(checkRuns, githubCheckRunToProto(&detail.CheckRuns[i]))
	}
	return &pb.GetGitHubItemResponse{
		Item:      githubItemToProto(&detail.Item),
		Repo:      githubRepoToProto(&detail.Repo),
		Comments:  comments,
		CheckRuns: checkRuns,
	}, nil
}

type githubEventFilter struct {
	owner        string
	repoFullName string
	itemID       string
}

type parsedGitHubEventTarget struct {
	owner        string
	repoFullName string
	itemID       string
}

func parseGitHubEventTarget(targetID string) parsedGitHubEventTarget {
	target := strings.TrimSpace(targetID)
	if target == "" || strings.HasPrefix(target, "installation:") {
		return parsedGitHubEventTarget{}
	}
	repoPart, suffix, hasHash := strings.Cut(target, "#")
	owner, name, ok := store.ParseGitHubRepo(repoPart)
	if !ok {
		return parsedGitHubEventTarget{}
	}
	parsed := parsedGitHubEventTarget{
		owner:        owner,
		repoFullName: owner + "/" + name,
	}
	if hasHash {
		kind, num, hasColon := strings.Cut(suffix, ":")
		if hasColon && num != "" {
			switch kind {
			case "issue", "pr", "discussion":
				parsed.itemID = target
			}
		}
	}
	return parsed
}

func githubEventKindFromAction(action string, deleted bool) pb.GitHubEventKind {
	switch action {
	case "repo.updated":
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_REPO_UPDATED
	case "item.upserted":
		if deleted {
			return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_ITEM_DELETED
		}
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_ITEM_UPDATED
	case "item.deleted":
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_ITEM_DELETED
	case "comment.upserted", "comment.updated":
		if deleted {
			return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_COMMENT_DELETED
		}
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_COMMENT_UPDATED
	case "comment.deleted":
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_COMMENT_DELETED
	case "checks.updated":
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CHECKS_UPDATED
	case "reconciled":
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_RECONCILED
	default:
		return pb.GitHubEventKind_GIT_HUB_EVENT_KIND_UNSPECIFIED
	}
}

func matchesGitHubFilter(filter githubEventFilter, kind pb.GitHubEventKind, target parsedGitHubEventTarget) bool {
	if kind == pb.GitHubEventKind_GIT_HUB_EVENT_KIND_RECONCILED {
		return true
	}
	if filter.itemID != "" && target.itemID != filter.itemID {
		return false
	}
	if filter.repoFullName != "" && !strings.EqualFold(target.repoFullName, filter.repoFullName) {
		return false
	}
	if filter.owner != "" && !strings.EqualFold(target.owner, filter.owner) {
		return false
	}
	return true
}

func githubEventToProto(ev *eventbus.Event, filter githubEventFilter) *pb.WatchGitHubEventsResponse {
	if ev == nil || ev.Topic != eventbus.TopicGitHub {
		return nil
	}
	kind := githubEventKindFromAction(ev.Action, ev.Deleted)
	if kind == pb.GitHubEventKind_GIT_HUB_EVENT_KIND_UNSPECIFIED {
		return nil
	}
	target := parseGitHubEventTarget(ev.TargetID)
	if !matchesGitHubFilter(filter, kind, target) {
		return nil
	}
	return &pb.WatchGitHubEventsResponse{
		Event: &pb.GitHubEvent{
			Seq:          ev.Seq,
			Kind:         kind,
			Action:       ev.Action,
			Project:      ev.Project,
			Owner:        target.owner,
			RepoFullName: target.repoFullName,
			ItemId:       target.itemID,
			TargetId:     ev.TargetID,
			Deleted:      ev.Deleted,
			OccurredAt:   toTimestamp(ev.OccurredAt),
		},
	}
}

func drainSubClosed(sub *eventbus.Subscription) bool {
	for {
		select {
		case _, ok := <-sub.Events():
			if !ok {
				return true
			}
		default:
			return false
		}
	}
}

func sendGitHubResync(
	stream grpc.ServerStreamingServer[pb.WatchGitHubEventsResponse],
	bus *eventbus.Bus,
	sub *eventbus.Subscription,
) (closed bool, err error) {
	if drainSubClosed(sub) {
		return true, nil
	}
	// Reset overflow again if additional events dropped during drain.
	sub.TakeOverflow()
	err = stream.Send(&pb.WatchGitHubEventsResponse{
		Event: &pb.GitHubEvent{
			Seq:        bus.Seq(),
			Kind:       pb.GitHubEventKind_GIT_HUB_EVENT_KIND_RESYNC_REQUIRED,
			Action:     "resync_required",
			OccurredAt: timestamppb.Now(),
		},
	})
	return false, err
}

func (s *githubServer) WatchGitHubEvents(
	req *pb.WatchGitHubEventsRequest,
	stream grpc.ServerStreamingServer[pb.WatchGitHubEventsResponse],
) error {
	if _, err := s.store(); err != nil {
		return err
	}
	filter := githubEventFilter{
		owner:        strings.TrimSpace(req.GetOwner()),
		repoFullName: strings.TrimSpace(req.GetRepoFullName()),
		itemID:       strings.TrimSpace(req.GetItemId()),
	}

	bus := s.srv.EventBus()
	sub := bus.Subscribe()
	defer sub.Close()

	if err := stream.Send(&pb.WatchGitHubEventsResponse{
		Event: &pb.GitHubEvent{
			Seq:        bus.Seq(),
			Kind:       pb.GitHubEventKind_GIT_HUB_EVENT_KIND_CONNECTED,
			Action:     "connected",
			OccurredAt: timestamppb.Now(),
		},
	}); err != nil {
		return err
	}

	ctx := stream.Context()
	for {
		select {
		case <-ctx.Done():
			return nil
		case <-s.done:
			return nil
		case ev, ok := <-sub.Events():
			if !ok {
				return nil
			}
			if sub.TakeOverflow() {
				closed, err := sendGitHubResync(stream, bus, sub)
				if closed || err != nil {
					return err
				}
				continue
			}
			if msg := githubEventToProto(&ev, filter); msg != nil {
				if err := stream.Send(msg); err != nil {
					return err
				}
			}
			if sub.TakeOverflow() {
				closed, err := sendGitHubResync(stream, bus, sub)
				if closed || err != nil {
					return err
				}
			}
		}
	}
}
