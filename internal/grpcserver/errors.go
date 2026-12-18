package grpcserver

import (
	"context"
	"errors"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"

	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/githubsync"
	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func toGRPCError(err error) error {
	return toGRPCErrorWithConflict(err, codes.FailedPrecondition)
}

func toGRPCErrorWithConflict(err error, conflictCode codes.Code) error {
	if err == nil {
		return nil
	}
	if _, ok := status.FromError(err); ok {
		return err
	}
	if fe, ok := errors.AsType[*secrets.FindingsError](err); ok {
		findings := make([]*pb.SecretFinding, 0, len(fe.Findings))
		for _, f := range fe.Findings {
			findings = append(findings, &pb.SecretFinding{
				Line: clampInt32(f.Line),
				Rule: f.Rule,
			})
		}
		st := status.New(codes.InvalidArgument, fe.Error())
		if detailed, detErr := st.WithDetails(&pb.SecretFindingsDetail{Findings: findings}); detErr == nil {
			return detailed.Err()
		}
		return st.Err()
	}
	if _, ok := errors.AsType[*store.LearningConflictError](err); ok {
		return status.Error(codes.AlreadyExists, err.Error())
	}
	if bErr, ok := errors.AsType[*githubsync.BranchSyncError](err); ok {
		return status.Error(codeFromHTTPStatus(bErr.HTTPStatus()), err.Error())
	}
	if _, ok := errors.AsType[httpx.BadRequestError](err); ok {
		return status.Error(codes.InvalidArgument, err.Error())
	}
	if _, ok := errors.AsType[httpx.PayloadTooLargeError](err); ok {
		return status.Error(codes.ResourceExhausted, err.Error())
	}
	if _, ok := errors.AsType[httpx.ServiceUnavailableError](err); ok {
		return status.Error(codes.Unavailable, err.Error())
	}
	switch {
	case errors.Is(err, context.Canceled):
		return status.Error(codes.Canceled, err.Error())
	case errors.Is(err, context.DeadlineExceeded):
		return status.Error(codes.DeadlineExceeded, err.Error())
	case errors.Is(err, store.ErrInvalidInput):
		return status.Error(codes.InvalidArgument, err.Error())
	case errors.Is(err, store.ErrNotFound):
		return status.Error(codes.NotFound, err.Error())
	case errors.Is(err, store.ErrConflict):
		return status.Error(conflictCode, err.Error())
	default:
		return status.Error(codes.Internal, err.Error())
	}
}

func codeFromHTTPStatus(code int) codes.Code {
	switch code {
	case 400, 422:
		return codes.InvalidArgument
	case 401:
		return codes.Unauthenticated
	case 403:
		return codes.PermissionDenied
	case 404:
		return codes.NotFound
	case 409:
		return codes.FailedPrecondition
	case 413:
		return codes.ResourceExhausted
	case 502, 503:
		return codes.Unavailable
	default:
		return codes.Internal
	}
}
