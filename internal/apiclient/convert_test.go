package apiclient

import (
	"context"
	"errors"
	"math"
	"reflect"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/protobuf/types/known/timestamppb"

	"github.com/rustatian/krakozhia/internal/api"
	pb "github.com/rustatian/krakozhia/internal/gen/krakozhia/v1"
	"github.com/rustatian/krakozhia/internal/store"
)

func assertInvalidArgumentErr(t *testing.T, err error, wantSubstr string) {
	t.Helper()
	apiErr, ok := errors.AsType[*APIError](err)
	if !ok {
		t.Fatalf("error = %T (%v), want *APIError", err, err)
	}
	if apiErr.Code != codes.InvalidArgument {
		t.Fatalf("APIError.Code = %s, want %s (err=%v)", apiErr.Code, codes.InvalidArgument, err)
	}
	if wantSubstr != "" && !strings.Contains(apiErr.Message, wantSubstr) {
		t.Fatalf("APIError.Message = %q, want substring %q", apiErr.Message, wantSubstr)
	}
}

func TestConvertTimeAndClampHelpers(t *testing.T) {
	clampCases := []struct {
		name string
		in   int
		want int32
	}{
		{name: "min_int_clamps", in: math.MinInt, want: math.MinInt32},
		{name: "min_int32_exact", in: math.MinInt32, want: math.MinInt32},
		{name: "negative", in: -42, want: -42},
		{name: "zero", in: 0, want: 0},
		{name: "positive", in: 42, want: 42},
		{name: "max_int32_exact", in: math.MaxInt32, want: math.MaxInt32},
		{name: "max_int_clamps", in: math.MaxInt, want: math.MaxInt32},
	}
	for _, tc := range clampCases {
		t.Run("clamp/"+tc.name, func(t *testing.T) {
			if got := clampInt32(tc.in); got != tc.want {
				t.Fatalf("clampInt32(%d) = %d, want %d", tc.in, got, tc.want)
			}
		})
	}

	sample := time.Date(2026, time.December, 18, 12, 34, 56, 789000000, time.FixedZone("UTC+2", 2*3600))
	if got := toTimestampPtr(nil); got != nil {
		t.Fatalf("toTimestampPtr(nil) = %v, want nil", got)
	}
	ts := toTimestampPtr(&sample)
	if ts == nil || !ts.AsTime().Equal(sample) {
		t.Fatalf("toTimestampPtr(%v) = %v", sample, ts)
	}

	if got := fromTimestamp(nil); !got.IsZero() {
		t.Fatalf("fromTimestamp(nil) = %v, want zero", got)
	}
	if got := fromTimestamp(ts); !got.Equal(sample) || got.Location() != time.UTC {
		t.Fatalf("fromTimestamp(ts) = %v (loc=%v), want UTC %v", got, got.Location(), sample.UTC())
	}

	if got := fromTimestampPtr(nil); got != nil {
		t.Fatalf("fromTimestampPtr(nil) = %v, want nil", got)
	}
	if got := fromTimestampPtr(ts); got == nil || !got.Equal(sample) || got.Location() != time.UTC {
		t.Fatalf("fromTimestampPtr(ts) = %v, want UTC %v", got, sample.UTC())
	}
}

func TestConvertCommonEnums(t *testing.T) {
	authorCases := []struct {
		name string
		in   pb.CommentAuthor
		want string
	}{
		{name: "unspecified", in: pb.CommentAuthor_COMMENT_AUTHOR_UNSPECIFIED, want: ""},
		{name: "human", in: pb.CommentAuthor_COMMENT_AUTHOR_HUMAN, want: store.CommentAuthorHuman},
		{name: "agent", in: pb.CommentAuthor_COMMENT_AUTHOR_AGENT, want: store.CommentAuthorAgent},
	}
	for _, tc := range authorCases {
		t.Run("author/"+tc.name, func(t *testing.T) {
			if got := commentAuthorFromProto(tc.in); got != tc.want {
				t.Fatalf("commentAuthorFromProto(%v) = %q, want %q", tc.in, got, tc.want)
			}
		})
	}

	commentStatusCases := []struct {
		name string
		in   pb.CommentStatus
		want string
	}{
		{name: "unspecified", in: pb.CommentStatus_COMMENT_STATUS_UNSPECIFIED, want: ""},
		{name: "open", in: pb.CommentStatus_COMMENT_STATUS_OPEN, want: store.CommentStatusOpen},
		{name: "addressed", in: pb.CommentStatus_COMMENT_STATUS_ADDRESSED, want: store.CommentStatusAddressed},
		{name: "resolved", in: pb.CommentStatus_COMMENT_STATUS_RESOLVED, want: store.CommentStatusResolved},
	}
	for _, tc := range commentStatusCases {
		t.Run("comment_status/"+tc.name, func(t *testing.T) {
			if got := commentStatusFromProto(tc.in); got != tc.want {
				t.Fatalf("commentStatusFromProto(%v) = %q, want %q", tc.in, got, tc.want)
			}
		})
	}

	sideCases := []struct {
		name    string
		raw     string
		proto   pb.CommentSide
		str     string
		wantErr bool
	}{
		{name: "empty", raw: "", proto: pb.CommentSide_COMMENT_SIDE_UNSPECIFIED, str: ""},
		{name: "whitespace_only", raw: "  \t ", proto: pb.CommentSide_COMMENT_SIDE_UNSPECIFIED, str: ""},
		{name: "after", raw: store.SideAfter, proto: pb.CommentSide_COMMENT_SIDE_AFTER, str: store.SideAfter},
		{name: "after_mixed_case", raw: "  AFTER \t", proto: pb.CommentSide_COMMENT_SIDE_AFTER, str: store.SideAfter},
		{name: "before_mixed_case", raw: " BeFoRe ", proto: pb.CommentSide_COMMENT_SIDE_BEFORE, str: store.SideBefore},
		{name: "file_mixed_case", raw: "\tFile ", proto: pb.CommentSide_COMMENT_SIDE_FILE, str: store.SideFile},
		{name: "general_mixed_case", raw: " General", proto: pb.CommentSide_COMMENT_SIDE_GENERAL, str: store.SideGeneral},
		{name: "invalid", raw: "sideways", wantErr: true},
	}
	for _, tc := range sideCases {
		t.Run("side/"+tc.name, func(t *testing.T) {
			gotProto, err := commentSideToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid comment side")
				return
			}
			if err != nil {
				t.Fatalf("commentSideToProto(%q): %v", tc.raw, err)
			}
			if gotProto != tc.proto {
				t.Fatalf("commentSideToProto(%q) = %v, want %v", tc.raw, gotProto, tc.proto)
			}
			if gotStr := commentSideFromProto(tc.proto); gotStr != tc.str {
				t.Fatalf("commentSideFromProto(%v) = %q, want %q", tc.proto, gotStr, tc.str)
			}
		})
	}

	changeTypeCases := []struct {
		name    string
		raw     string
		proto   pb.FileChangeType
		str     string
		wantErr bool
	}{
		{name: "empty", raw: "", proto: pb.FileChangeType_FILE_CHANGE_TYPE_UNSPECIFIED, str: ""},
		{name: "added_trimmed_upper", raw: "  Added\t", proto: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, str: store.FileChangeAdded},
		{name: "modified_mixed", raw: " MoDiFiEd ", proto: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, str: store.FileChangeModified},
		{name: "deleted_upper", raw: "DELETED", proto: pb.FileChangeType_FILE_CHANGE_TYPE_DELETED, str: store.FileChangeDeleted},
		{name: "renamed_padded", raw: " renamed ", proto: pb.FileChangeType_FILE_CHANGE_TYPE_RENAMED, str: store.FileChangeRenamed},
		{name: "context_mixed", raw: "Context", proto: pb.FileChangeType_FILE_CHANGE_TYPE_CONTEXT, str: store.FileChangeContext},
		{name: "invalid", raw: "copied", wantErr: true},
	}
	for _, tc := range changeTypeCases {
		t.Run("change_type/"+tc.name, func(t *testing.T) {
			gotProto, err := fileChangeTypeToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid file change_type")
				return
			}
			if err != nil {
				t.Fatalf("fileChangeTypeToProto(%q): %v", tc.raw, err)
			}
			if gotProto != tc.proto {
				t.Fatalf("fileChangeTypeToProto(%q) = %v, want %v", tc.raw, gotProto, tc.proto)
			}
			if gotStr := fileChangeTypeFromProto(tc.proto); gotStr != tc.str {
				t.Fatalf("fileChangeTypeFromProto(%v) = %q, want %q", tc.proto, gotStr, tc.str)
			}
		})
	}
}

func TestConvertKBEnums(t *testing.T) {
	searchFormCases := []struct {
		raw     string
		want    pb.SearchForm
		wantErr bool
	}{
		{raw: "", want: pb.SearchForm_SEARCH_FORM_UNSPECIFIED},
		{raw: " " + store.FormText + " ", want: pb.SearchForm_SEARCH_FORM_TEXT},
		{raw: "VECTOR", want: pb.SearchForm_SEARCH_FORM_VECTOR},
		{raw: store.FormHybrid, want: pb.SearchForm_SEARCH_FORM_HYBRID},
		{raw: "semantic", wantErr: true},
	}
	for _, tc := range searchFormCases {
		t.Run("search_form/"+tc.raw, func(t *testing.T) {
			got, err := searchFormToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid search form")
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("searchFormToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.want)
			}
		})
	}

	kindCases := []struct {
		raw     string
		want    pb.RecordKind
		wantErr bool
	}{
		{raw: "", want: pb.RecordKind_RECORD_KIND_UNSPECIFIED},
		{raw: " DOC ", want: pb.RecordKind_RECORD_KIND_DOC},
		{raw: "note", want: pb.RecordKind_RECORD_KIND_NOTE},
		{raw: "GitHub", want: pb.RecordKind_RECORD_KIND_GITHUB},
		{raw: "learning", want: pb.RecordKind_RECORD_KIND_LEARNING},
		{raw: "resource", want: pb.RecordKind_RECORD_KIND_RESOURCE},
		{raw: "tutorial", wantErr: true},
	}
	for _, tc := range kindCases {
		t.Run("record_kind/"+tc.raw, func(t *testing.T) {
			got, err := recordKindToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid record kind")
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("recordKindToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.want)
			}
		})
	}

	benchCases := []struct {
		raw     string
		proto   pb.BenchmarkStatus
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.BenchmarkStatus_BENCHMARK_STATUS_UNSPECIFIED, str: ""},
		{raw: "BASELINE", proto: pb.BenchmarkStatus_BENCHMARK_STATUS_BASELINE, str: "baseline"},
		{raw: " kept ", proto: pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT, str: "kept"},
		{raw: "reverted", proto: pb.BenchmarkStatus_BENCHMARK_STATUS_REVERTED, str: "reverted"},
		{raw: "info", proto: pb.BenchmarkStatus_BENCHMARK_STATUS_INFO, str: "info"},
		{raw: "bogus", wantErr: true},
	}
	for _, tc := range benchCases {
		t.Run("benchmark_status/"+tc.raw, func(t *testing.T) {
			got, err := benchmarkStatusToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid benchmark status")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("benchmarkStatusToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := benchmarkStatusFromProto(got); back != tc.str {
				t.Fatalf("benchmarkStatusFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	categoryCases := []struct {
		raw     string
		proto   pb.LearningCategory
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.LearningCategory_LEARNING_CATEGORY_UNSPECIFIED, str: ""},
		{raw: "style", proto: pb.LearningCategory_LEARNING_CATEGORY_STYLE, str: "style"},
		{raw: "DISCUSSION", proto: pb.LearningCategory_LEARNING_CATEGORY_DISCUSSION, str: "discussion"},
		{raw: " workflow ", proto: pb.LearningCategory_LEARNING_CATEGORY_WORKFLOW, str: "workflow"},
		{raw: "engineering", proto: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING, str: "engineering"},
		{raw: "communication", proto: pb.LearningCategory_LEARNING_CATEGORY_COMMUNICATION, str: "communication"},
		{raw: "unknown", wantErr: true},
	}
	for _, tc := range categoryCases {
		t.Run("learning_category/"+tc.raw, func(t *testing.T) {
			got, err := learningCategoryToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid learning category")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("learningCategoryToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := learningCategoryFromProto(got); back != tc.str {
				t.Fatalf("learningCategoryFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	learningStatusCases := []struct {
		raw     store.LearningStatus
		proto   pb.LearningStatus
		back    store.LearningStatus
		wantErr bool
	}{
		{raw: "", proto: pb.LearningStatus_LEARNING_STATUS_UNSPECIFIED, back: ""},
		{raw: store.LearningStatusActive, proto: pb.LearningStatus_LEARNING_STATUS_ACTIVE, back: store.LearningStatusActive},
		{raw: " CANDIDATE ", proto: pb.LearningStatus_LEARNING_STATUS_CANDIDATE, back: store.LearningStatusCandidate},
		{raw: store.LearningStatusPromoted, proto: pb.LearningStatus_LEARNING_STATUS_PROMOTED, back: store.LearningStatusPromoted},
		{raw: store.LearningStatusArchived, proto: pb.LearningStatus_LEARNING_STATUS_ARCHIVED, back: store.LearningStatusArchived},
		{raw: store.LearningStatusRejected, proto: pb.LearningStatus_LEARNING_STATUS_REJECTED, back: store.LearningStatusRejected},
		{raw: "stale", wantErr: true},
	}
	for _, tc := range learningStatusCases {
		t.Run("learning_status/"+string(tc.raw), func(t *testing.T) {
			got, err := learningStatusToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid learning status")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("learningStatusToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := learningStatusFromProto(got); back != tc.back {
				t.Fatalf("learningStatusFromProto(%v) = %q, want %q", got, back, tc.back)
			}
		})
	}

	reembedCases := []struct {
		raw     api.ReembedTarget
		proto   pb.ReembedTarget
		back    api.ReembedTarget
		wantErr bool
	}{
		{raw: "", proto: pb.ReembedTarget_REEMBED_TARGET_ALL, back: ""},
		{raw: " all ", proto: pb.ReembedTarget_REEMBED_TARGET_ALL, back: ""},
		{raw: api.ReembedTargetChunks, proto: pb.ReembedTarget_REEMBED_TARGET_CHUNKS, back: api.ReembedTargetChunks},
		{raw: api.ReembedTargetNotes, proto: pb.ReembedTarget_REEMBED_TARGET_NOTES, back: api.ReembedTargetNotes},
		{raw: api.ReembedTargetGitHub, proto: pb.ReembedTarget_REEMBED_TARGET_GITHUB, back: api.ReembedTargetGitHub},
		{raw: api.ReembedTargetLearnings, proto: pb.ReembedTarget_REEMBED_TARGET_LEARNINGS, back: api.ReembedTargetLearnings},
		{raw: api.ReembedTargetResources, proto: pb.ReembedTarget_REEMBED_TARGET_RESOURCES, back: api.ReembedTargetResources},
		{raw: "docs", wantErr: true},
	}
	for _, tc := range reembedCases {
		t.Run("reembed_target/"+string(tc.raw), func(t *testing.T) {
			got, err := reembedTargetToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid reembed target")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("reembedTargetToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := reembedTargetFromProto(got); back != tc.back {
				t.Fatalf("reembedTargetFromProto(%v) = %q, want %q", got, back, tc.back)
			}
		})
	}
	if back := reembedTargetFromProto(pb.ReembedTarget_REEMBED_TARGET_UNSPECIFIED); back != "" {
		t.Fatalf("reembedTargetFromProto(UNSPECIFIED) = %q, want empty", back)
	}
}

func TestConvertReviewEnums(t *testing.T) {
	reviewFilterCases := []struct {
		raw       string
		wantProto pb.ReviewStatus
		wantAll   bool
		wantStr   string
		wantErr   bool
	}{
		{raw: "", wantProto: pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, wantAll: false, wantStr: ""},
		{raw: "all", wantProto: pb.ReviewStatus_REVIEW_STATUS_UNSPECIFIED, wantAll: true, wantStr: ""},
		{raw: store.ReviewStatusDraft, wantProto: pb.ReviewStatus_REVIEW_STATUS_DRAFT, wantAll: false, wantStr: store.ReviewStatusDraft},
		{raw: " OPEN ", wantProto: pb.ReviewStatus_REVIEW_STATUS_OPEN, wantAll: false, wantStr: store.ReviewStatusOpen},
		{raw: store.ReviewStatusChangesRequested, wantProto: pb.ReviewStatus_REVIEW_STATUS_CHANGES_REQUESTED, wantAll: false, wantStr: store.ReviewStatusChangesRequested},
		{raw: store.ReviewStatusApproved, wantProto: pb.ReviewStatus_REVIEW_STATUS_APPROVED, wantAll: false, wantStr: store.ReviewStatusApproved},
		{raw: store.ReviewStatusArchived, wantProto: pb.ReviewStatus_REVIEW_STATUS_ARCHIVED, wantAll: false, wantStr: store.ReviewStatusArchived},
		{raw: "merged", wantErr: true},
	}
	for _, tc := range reviewFilterCases {
		t.Run("review_status/"+tc.raw, func(t *testing.T) {
			gotProto, allStatuses, err := reviewStatusFilterToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid review status")
				return
			}
			if err != nil || gotProto != tc.wantProto || allStatuses != tc.wantAll {
				t.Fatalf("reviewStatusFilterToProto(%q) = (%v, %v, %v), want (%v, %v, nil)", tc.raw, gotProto, allStatuses, err, tc.wantProto, tc.wantAll)
			}
			if gotStr := reviewStatusFromProto(gotProto); gotStr != tc.wantStr {
				t.Fatalf("reviewStatusFromProto(%v) = %q, want %q", gotProto, gotStr, tc.wantStr)
			}
		})
	}

	revStatusCases := []struct {
		proto pb.RevisionStatus
		want  string
	}{
		{proto: pb.RevisionStatus_REVISION_STATUS_UNSPECIFIED, want: ""},
		{proto: pb.RevisionStatus_REVISION_STATUS_DRAFT, want: store.RevisionStatusDraft},
		{proto: pb.RevisionStatus_REVISION_STATUS_READY, want: store.RevisionStatusReady},
	}
	for _, tc := range revStatusCases {
		t.Run("revision_status/"+tc.want, func(t *testing.T) {
			if got := revisionStatusFromProto(tc.proto); got != tc.want {
				t.Fatalf("revisionStatusFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	snapshotCases := []struct {
		raw     string
		proto   pb.SnapshotOrigin
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_UNSPECIFIED, str: ""},
		{raw: " COMMIT ", proto: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT, str: store.SnapshotOriginCommit},
		{raw: store.SnapshotOriginWorkingTree, proto: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_WORKING_TREE, str: store.SnapshotOriginWorkingTree},
		{raw: "patch", wantErr: true},
	}
	for _, tc := range snapshotCases {
		t.Run("snapshot_origin/"+tc.raw, func(t *testing.T) {
			gotProto, err := snapshotOriginToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid snapshot origin")
				return
			}
			if err != nil || gotProto != tc.proto {
				t.Fatalf("snapshotOriginToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, gotProto, err, tc.proto)
			}
			if back := snapshotOriginFromProto(gotProto); back != tc.str {
				t.Fatalf("snapshotOriginFromProto(%v) = %q, want %q", gotProto, back, tc.str)
			}
		})
	}

	presenceCases := []struct {
		proto pb.AgentPresenceStatus
		want  string
	}{
		{proto: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_UNSPECIFIED, want: ""},
		{proto: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING, want: api.AgentStatusListening},
		{proto: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_REPLYING, want: api.AgentStatusReplying},
		{proto: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_OFFLINE, want: api.AgentStatusOffline},
	}
	for _, tc := range presenceCases {
		t.Run("agent_presence/"+tc.want, func(t *testing.T) {
			if got := agentPresenceFromProto(tc.proto); got != tc.want {
				t.Fatalf("agentPresenceFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}
}

func TestConvertAuditEnums(t *testing.T) {
	auditModeCases := []struct {
		raw     string
		proto   pb.AuditMode
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.AuditMode_AUDIT_MODE_UNSPECIFIED, str: ""},
		{raw: " FULL ", proto: pb.AuditMode_AUDIT_MODE_FULL, str: store.AuditModeFull},
		{raw: store.AuditModeDelta, proto: pb.AuditMode_AUDIT_MODE_DELTA, str: store.AuditModeDelta},
		{raw: "fast", wantErr: true},
	}
	for _, tc := range auditModeCases {
		t.Run("audit_mode/"+tc.raw, func(t *testing.T) {
			got, err := auditModeToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid audit mode")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("auditModeToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := auditModeFromProto(got); back != tc.str {
				t.Fatalf("auditModeFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	auditStatusCases := []struct {
		proto pb.AuditStatus
		want  string
	}{
		{proto: pb.AuditStatus_AUDIT_STATUS_UNSPECIFIED, want: ""},
		{proto: pb.AuditStatus_AUDIT_STATUS_QUEUED, want: store.AuditStatusQueued},
		{proto: pb.AuditStatus_AUDIT_STATUS_REVIEWING, want: store.AuditStatusReviewing},
		{proto: pb.AuditStatus_AUDIT_STATUS_AWAITING_TRIAGE, want: store.AuditStatusAwaitingTriage},
		{proto: pb.AuditStatus_AUDIT_STATUS_REBUTTAL_RUNNING, want: store.AuditStatusRebuttalRunning},
		{proto: pb.AuditStatus_AUDIT_STATUS_AWAITING_HUMAN, want: store.AuditStatusAwaitingHuman},
		{proto: pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED, want: store.AuditStatusFixesApproved},
		{proto: pb.AuditStatus_AUDIT_STATUS_COMPLETED, want: store.AuditStatusCompleted},
		{proto: pb.AuditStatus_AUDIT_STATUS_FAILED, want: store.AuditStatusFailed},
		{proto: pb.AuditStatus_AUDIT_STATUS_CANCELLED, want: store.AuditStatusCancelled},
	}
	for _, tc := range auditStatusCases {
		t.Run("audit_status/"+tc.want, func(t *testing.T) {
			if got := auditStatusFromProto(tc.proto); got != tc.want {
				t.Fatalf("auditStatusFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	auditRunCases := []struct {
		raw     string
		proto   pb.AuditRunStatus
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_UNSPECIFIED, str: ""},
		{raw: store.AuditRunStatusQueued, proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_QUEUED, str: store.AuditRunStatusQueued},
		{raw: " RUNNING ", proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING, str: store.AuditRunStatusRunning},
		{raw: store.AuditRunStatusCompleted, proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED, str: store.AuditRunStatusCompleted},
		{raw: store.AuditRunStatusFailed, proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_FAILED, str: store.AuditRunStatusFailed},
		{raw: store.AuditRunStatusCancelled, proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_CANCELLED, str: store.AuditRunStatusCancelled},
		{raw: store.AuditRunStatusSkipped, proto: pb.AuditRunStatus_AUDIT_RUN_STATUS_SKIPPED, str: store.AuditRunStatusSkipped},
		{raw: "paused", wantErr: true},
	}
	for _, tc := range auditRunCases {
		t.Run("audit_run_status/"+tc.raw, func(t *testing.T) {
			got, err := auditRunStatusToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid audit run status")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("auditRunStatusToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := auditRunStatusFromProto(got); back != tc.str {
				t.Fatalf("auditRunStatusFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	sevCases := []struct {
		raw     string
		proto   pb.FindingSeverity
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.FindingSeverity_FINDING_SEVERITY_UNSPECIFIED, str: ""},
		{raw: "CRITICAL", proto: pb.FindingSeverity_FINDING_SEVERITY_CRITICAL, str: store.FindingSeverityCritical},
		{raw: store.FindingSeverityHigh, proto: pb.FindingSeverity_FINDING_SEVERITY_HIGH, str: store.FindingSeverityHigh},
		{raw: store.FindingSeverityMedium, proto: pb.FindingSeverity_FINDING_SEVERITY_MEDIUM, str: store.FindingSeverityMedium},
		{raw: store.FindingSeverityLow, proto: pb.FindingSeverity_FINDING_SEVERITY_LOW, str: store.FindingSeverityLow},
		{raw: "blocker", wantErr: true},
	}
	for _, tc := range sevCases {
		t.Run("finding_severity/"+tc.raw, func(t *testing.T) {
			got, err := findingSeverityToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid finding severity")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("findingSeverityToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := findingSeverityFromProto(got); back != tc.str {
				t.Fatalf("findingSeverityFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	likCases := []struct {
		raw     string
		proto   pb.FindingLikelihood
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.FindingLikelihood_FINDING_LIKELIHOOD_UNSPECIFIED, str: ""},
		{raw: " HIGH ", proto: pb.FindingLikelihood_FINDING_LIKELIHOOD_HIGH, str: store.FindingLikelihoodHigh},
		{raw: store.FindingLikelihoodMedium, proto: pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM, str: store.FindingLikelihoodMedium},
		{raw: store.FindingLikelihoodLow, proto: pb.FindingLikelihood_FINDING_LIKELIHOOD_LOW, str: store.FindingLikelihoodLow},
		{raw: "certain", wantErr: true},
	}
	for _, tc := range likCases {
		t.Run("finding_likelihood/"+tc.raw, func(t *testing.T) {
			got, err := findingLikelihoodToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid finding likelihood")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("findingLikelihoodToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := findingLikelihoodFromProto(got); back != tc.str {
				t.Fatalf("findingLikelihoodFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	catCases := []struct {
		raw     string
		proto   pb.FindingCategory
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.FindingCategory_FINDING_CATEGORY_UNSPECIFIED, str: ""},
		{raw: store.FindingCategoryBug, proto: pb.FindingCategory_FINDING_CATEGORY_BUG, str: store.FindingCategoryBug},
		{raw: store.FindingCategorySecurity, proto: pb.FindingCategory_FINDING_CATEGORY_SECURITY, str: store.FindingCategorySecurity},
		{raw: store.FindingCategoryConcurrency, proto: pb.FindingCategory_FINDING_CATEGORY_CONCURRENCY, str: store.FindingCategoryConcurrency},
		{raw: " DATA_LOSS ", proto: pb.FindingCategory_FINDING_CATEGORY_DATA_LOSS, str: store.FindingCategoryDataLoss},
		{raw: store.FindingCategoryStandards, proto: pb.FindingCategory_FINDING_CATEGORY_STANDARDS, str: store.FindingCategoryStandards},
		{raw: store.FindingCategorySpec, proto: pb.FindingCategory_FINDING_CATEGORY_SPEC, str: store.FindingCategorySpec},
		{raw: store.FindingCategoryTest, proto: pb.FindingCategory_FINDING_CATEGORY_TEST, str: store.FindingCategoryTest},
		{raw: store.FindingCategoryPerformance, proto: pb.FindingCategory_FINDING_CATEGORY_PERFORMANCE, str: store.FindingCategoryPerformance},
		{raw: store.FindingCategorySimplification, proto: pb.FindingCategory_FINDING_CATEGORY_SIMPLIFICATION, str: store.FindingCategorySimplification},
		{raw: store.FindingCategoryDeadTest, proto: pb.FindingCategory_FINDING_CATEGORY_DEAD_TEST, str: store.FindingCategoryDeadTest},
		{raw: store.FindingCategoryOther, proto: pb.FindingCategory_FINDING_CATEGORY_OTHER, str: store.FindingCategoryOther},
		{raw: "style", wantErr: true},
	}
	for _, tc := range catCases {
		t.Run("finding_category/"+tc.raw, func(t *testing.T) {
			got, err := findingCategoryToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid finding category")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("findingCategoryToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := findingCategoryFromProto(got); back != tc.str {
				t.Fatalf("findingCategoryFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	stanceCases := []struct {
		raw     string
		proto   pb.FindingStance
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.FindingStance_FINDING_STANCE_UNSPECIFIED, str: ""},
		{raw: " CHALLENGE ", proto: pb.FindingStance_FINDING_STANCE_CHALLENGE, str: store.FindingStanceChallenge},
		{raw: store.FindingStanceQuestion, proto: pb.FindingStance_FINDING_STANCE_QUESTION, str: store.FindingStanceQuestion},
		{raw: store.FindingStanceMaintained, proto: pb.FindingStance_FINDING_STANCE_MAINTAINED, str: store.FindingStanceMaintained},
		{raw: store.FindingStanceRevised, proto: pb.FindingStance_FINDING_STANCE_REVISED, str: store.FindingStanceRevised},
		{raw: store.FindingStanceWithdrawn, proto: pb.FindingStance_FINDING_STANCE_WITHDRAWN, str: store.FindingStanceWithdrawn},
		{raw: store.FindingStanceFailed, proto: pb.FindingStance_FINDING_STANCE_FAILED, str: store.FindingStanceFailed},
		{raw: "defer", wantErr: true},
	}
	for _, tc := range stanceCases {
		t.Run("finding_stance/"+tc.raw, func(t *testing.T) {
			got, err := findingStanceToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid finding stance")
				return
			}
			if err != nil || got != tc.proto {
				t.Fatalf("findingStanceToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, got, err, tc.proto)
			}
			if back := findingStanceFromProto(got); back != tc.str {
				t.Fatalf("findingStanceFromProto(%v) = %q, want %q", got, back, tc.str)
			}
		})
	}

	triageCases := []struct {
		proto pb.FindingTriageStatus
		want  string
	}{
		{proto: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_UNSPECIFIED, want: ""},
		{proto: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_PENDING, want: store.FindingTriagePending},
		{proto: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_CONFIRMED, want: store.FindingTriageConfirmed},
		{proto: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISPUTED, want: store.FindingTriageDisputed},
		{proto: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_DISMISSED, want: store.FindingTriageDismissed},
	}
	for _, tc := range triageCases {
		t.Run("triage/"+tc.want, func(t *testing.T) {
			if got := findingTriageStatusFromProto(tc.proto); got != tc.want {
				t.Fatalf("findingTriageStatusFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	decisionCases := []struct {
		proto pb.FindingFixDecision
		want  string
	}{
		{proto: pb.FindingFixDecision_FINDING_FIX_DECISION_UNSPECIFIED, want: ""},
		{proto: pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING, want: store.FindingHumanPending},
		{proto: pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED, want: store.FindingHumanApproved},
		{proto: pb.FindingFixDecision_FINDING_FIX_DECISION_REJECTED, want: store.FindingHumanRejected},
	}
	for _, tc := range decisionCases {
		t.Run("fix_decision/"+tc.want, func(t *testing.T) {
			if got := findingFixDecisionFromProto(tc.proto); got != tc.want {
				t.Fatalf("findingFixDecisionFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	msgAuthorCases := []struct {
		proto pb.FindingMessageAuthor
		want  string
	}{
		{proto: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_UNSPECIFIED, want: ""},
		{proto: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, want: store.FindingMessageAuthorMainAgent},
		{proto: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_HUMAN, want: store.FindingMessageAuthorHuman},
		{proto: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_REVIEWER, want: store.FindingMessageAuthorReviewer},
	}
	for _, tc := range msgAuthorCases {
		t.Run("finding_author/"+tc.want, func(t *testing.T) {
			if got := findingMessageAuthorFromProto(tc.proto); got != tc.want {
				t.Fatalf("findingMessageAuthorFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}
}

func TestConvertTutorialEnums(t *testing.T) {
	statusCases := []struct {
		raw     string
		proto   pb.TutorialStatus
		wantAll bool
		str     string
		wantErr bool
	}{
		{raw: "", proto: pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, wantAll: false, str: ""},
		{raw: "ALL", proto: pb.TutorialStatus_TUTORIAL_STATUS_UNSPECIFIED, wantAll: true, str: ""},
		{raw: store.TutorialStatusRequested, proto: pb.TutorialStatus_TUTORIAL_STATUS_REQUESTED, wantAll: false, str: store.TutorialStatusRequested},
		{raw: " GENERATING ", proto: pb.TutorialStatus_TUTORIAL_STATUS_GENERATING, wantAll: false, str: store.TutorialStatusGenerating},
		{raw: store.TutorialStatusReady, proto: pb.TutorialStatus_TUTORIAL_STATUS_READY, wantAll: false, str: store.TutorialStatusReady},
		{raw: store.TutorialStatusFailed, proto: pb.TutorialStatus_TUTORIAL_STATUS_FAILED, wantAll: false, str: store.TutorialStatusFailed},
		{raw: store.TutorialStatusCancelled, proto: pb.TutorialStatus_TUTORIAL_STATUS_CANCELLED, wantAll: false, str: store.TutorialStatusCancelled},
		{raw: "archived", wantErr: true},
	}
	for _, tc := range statusCases {
		t.Run("status/"+tc.raw, func(t *testing.T) {
			if tc.raw != "ALL" {
				gotProto, err := tutorialStatusToProto(tc.raw)
				if tc.wantErr {
					assertInvalidArgumentErr(t, err, "invalid tutorial status")
				} else if err != nil || gotProto != tc.proto {
					t.Fatalf("tutorialStatusToProto(%q) = (%v, %v), want (%v, nil)", tc.raw, gotProto, err, tc.proto)
				}
			}
			gotFilter, allStatuses, err := tutorialStatusFilterToProto(tc.raw)
			if tc.wantErr {
				assertInvalidArgumentErr(t, err, "invalid tutorial status")
				return
			}
			if err != nil || gotFilter != tc.proto || allStatuses != tc.wantAll {
				t.Fatalf("tutorialStatusFilterToProto(%q) = (%v, %v, %v), want (%v, %v, nil)", tc.raw, gotFilter, allStatuses, err, tc.proto, tc.wantAll)
			}
			if gotStr := tutorialStatusFromProto(gotFilter); gotStr != tc.str {
				t.Fatalf("tutorialStatusFromProto(%v) = %q, want %q", gotFilter, gotStr, tc.str)
			}
		})
	}

	noteCatCases := []struct {
		proto pb.TutorialNoteCategory
		want  string
	}{
		{proto: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_UNSPECIFIED, want: ""},
		{proto: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_WHY, want: store.TutorialNoteCategoryWhy},
		{proto: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_INVARIANT, want: store.TutorialNoteCategoryInvariant},
		{proto: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_GOTCHA, want: store.TutorialNoteCategoryGotcha},
		{proto: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_SKIP_RISK, want: store.TutorialNoteCategorySkipRisk},
	}
	for _, tc := range noteCatCases {
		t.Run("note_category/"+tc.want, func(t *testing.T) {
			if got := tutorialNoteCategoryFromProto(tc.proto); got != tc.want {
				t.Fatalf("tutorialNoteCategoryFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	visualCases := []struct {
		proto pb.TutorialVisualKind
		want  string
	}{
		{proto: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_UNSPECIFIED, want: ""},
		{proto: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_DIAGRAM, want: store.TutorialVisualKindDiagram},
		{proto: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_COMPARISON, want: store.TutorialVisualKindComparison},
		{proto: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_EXPLORER, want: store.TutorialVisualKindExplorer},
	}
	for _, tc := range visualCases {
		t.Run("visual_kind/"+tc.want, func(t *testing.T) {
			if got := tutorialVisualKindFromProto(tc.proto); got != tc.want {
				t.Fatalf("tutorialVisualKindFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	explorerCases := []struct {
		proto pb.TutorialExplorerMode
		want  string
	}{
		{proto: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_UNSPECIFIED, want: ""},
		{proto: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_LAYOUT, want: store.TutorialExplorerModeLayout},
		{proto: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_MATRIX, want: store.TutorialExplorerModeMatrix},
		{proto: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_PRESETS, want: store.TutorialExplorerModePresets},
	}
	for _, tc := range explorerCases {
		t.Run("explorer_mode/"+tc.want, func(t *testing.T) {
			if got := tutorialExplorerModeFromProto(tc.proto); got != tc.want {
				t.Fatalf("tutorialExplorerModeFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	calloutCases := []struct {
		proto pb.TutorialCalloutKind
		want  string
	}{
		{proto: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_UNSPECIFIED, want: ""},
		{proto: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_BREAKS_IF_SKIPPED, want: store.TutorialCalloutKindBreaksIfSkipped},
		{proto: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_INVARIANT, want: store.TutorialCalloutKindInvariant},
		{proto: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_GOTCHA, want: store.TutorialCalloutKindGotcha},
		{proto: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_TIP, want: store.TutorialCalloutKindTip},
	}
	for _, tc := range calloutCases {
		t.Run("callout_kind/"+tc.want, func(t *testing.T) {
			if got := tutorialCalloutKindFromProto(tc.proto); got != tc.want {
				t.Fatalf("tutorialCalloutKindFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}

	workerCases := []struct {
		proto pb.WorkerPresenceStatus
		want  string
	}{
		{proto: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_UNSPECIFIED, want: ""},
		{proto: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE, want: api.WorkerStatusOnline},
		{proto: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_REPLYING, want: api.WorkerStatusReplying},
		{proto: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_OFFLINE, want: api.WorkerStatusOffline},
	}
	for _, tc := range workerCases {
		t.Run("worker_presence/"+tc.want, func(t *testing.T) {
			if got := workerPresenceFromProto(tc.proto); got != tc.want {
				t.Fatalf("workerPresenceFromProto(%v) = %q, want %q", tc.proto, got, tc.want)
			}
		})
	}
}

func TestConvertKBAndCommonStructs(t *testing.T) {
	ts := time.Date(2026, time.December, 18, 10, 0, 0, 0, time.UTC)
	tsPB := timestamppb.New(ts)

	if reviewDiagramFromProto(nil) != nil {
		t.Fatal("reviewDiagramFromProto(nil) != nil")
	}
	if documentFromProto(nil) != nil {
		t.Fatal("documentFromProto(nil) != nil")
	}
	if chunkFromProto(nil) != nil {
		t.Fatal("chunkFromProto(nil) != nil")
	}
	if globalInstructionsFromProto(nil) != nil {
		t.Fatal("globalInstructionsFromProto(nil) != nil")
	}
	if codeReferencesToProto(nil) != nil {
		t.Fatal("codeReferencesToProto(nil) != nil")
	}
	if codeReferencesFromProto(nil) != nil {
		t.Fatal("codeReferencesFromProto(nil) != nil")
	}
	if similarRefsFromProto(nil) != nil {
		t.Fatal("similarRefsFromProto(nil) != nil")
	}

	refs := []store.ReviewCodeReference{{
		FilePath: "internal/apiclient/client.go", Symbol: "parseBaseURL", StartLine: 153, EndLine: 179, Snippet: "u, err := url.Parse(trimmed)",
	}}
	pbRefs := codeReferencesToProto(refs)
	if gotRefs := codeReferencesFromProto(pbRefs); !reflect.DeepEqual(gotRefs, refs) {
		t.Fatalf("codeReferences round-trip mismatch: got %+v, want %+v", gotRefs, refs)
	}

	diagram := reviewDiagramFromProto(&pb.ReviewDiagram{
		Title:     "gRPC Transport",
		Subtitle:  "Phase 2",
		Direction: "LR",
		Groups:    []*pb.ReviewDiagramGroup{{Id: "cli", Title: "CLI", Tone: "teal"}},
		Nodes: []*pb.ReviewDiagramNode{{
			Id: "client", Group: "cli", Label: "Client", Detail: "gRPC", Role: "client", References: pbRefs,
		}},
		Edges: []*pb.ReviewDiagramEdge{{From: "client", To: "server", Label: "h2c", Style: "solid"}},
	})
	if diagram == nil || diagram.Title != "gRPC Transport" || len(diagram.Groups) != 1 || len(diagram.Nodes) != 1 ||
		len(diagram.Nodes[0].References) != 1 || len(diagram.Edges) != 1 {
		t.Fatalf("reviewDiagramFromProto mismatch: %+v", diagram)
	}

	hit := searchHitFromProto(&pb.SearchHit{
		Kind: "doc", Id: "krakozhia/plan", DocumentId: "krakozhia/plan", Project: "krakozhia",
		Type: "plan", State: "active", Title: "Plan", HeadingPath: "H1 > H2",
		Description: "Plan desc", Snippet: "Plan snip", Url: "/docs/krakozhia/plan", SupersededBy: "krakozhia/plan-v2",
		Related:     []*pb.RelatedRef{{Kind: "note", Id: "n1", Relation: "supports", Direction: "out", Title: "Note 1", Note: "ctx"}},
		UpdatedAt:   tsPB,
		Distance:    new(0.15),
		TextScore:   new(0.85),
		RerankScore: new(0.92),
		Score:       0.90,
	})
	if hit.ID != "krakozhia/plan" || hit.URL != "/docs/krakozhia/plan" || len(hit.Related) != 1 ||
		hit.Distance == nil || *hit.Distance != 0.15 || hit.RerankScore == nil || *hit.RerankScore != 0.92 ||
		!hit.UpdatedAt.Equal(ts) {
		t.Fatalf("searchHitFromProto mismatch: %+v", hit)
	}

	rel := relatedRecordFromProto(&pb.RelatedRecord{
		Kind: "learning", Id: "l1", Project: "krakozhia", Type: "engineering", State: "active",
		Title: "L1", Relation: "references", Direction: "in", Depth: 2, Note: "ctx",
		Distance: new(0.22), Url: "/learnings/l1",
	})
	if rel.ID != "l1" || rel.Depth != 2 || rel.Distance == nil || *rel.Distance != 0.22 {
		t.Fatalf("relatedRecordFromProto mismatch: %+v", rel)
	}

	doc := documentFromProto(&pb.Document{
		Id: "krakozhia/spec", Project: "krakozhia", Name: "spec", DocType: "spec", Title: "Spec",
		Summary: "Summary", Tags: []string{"go", "grpc"}, CurrentRevision: 3, Revision: 2,
		ContentMd: "# Spec", SourceAgent: "codex", CreatedAt: tsPB, UpdatedAt: tsPB,
	})
	if doc == nil || doc.CurrentRevision != 3 || doc.Revision != 2 || len(doc.Tags) != 2 || !doc.CreatedAt.Equal(ts) {
		t.Fatalf("documentFromProto mismatch: %+v", doc)
	}

	ch := chunkFromProto(&pb.Chunk{
		Id: "c1", DocumentId: "krakozhia/spec", SectionIndex: 4, HeadingPath: "Intro", Content: "Body", UpdatedAt: tsPB,
	})
	if ch == nil || ch.SectionIndex != 4 || ch.DocumentID != "krakozhia/spec" {
		t.Fatalf("chunkFromProto mismatch: %+v", ch)
	}

	note := noteFromProto(&pb.Note{
		Id: "krakozhia/n1", Project: "krakozhia", NoteType: "decision", Name: "n1",
		Description: "D", Summary: "S", Tags: []string{"a"}, Content: "C", ContentHash: "h1",
		SourceAgent: "agy", UpdatedAt: tsPB,
	})
	if note.ID != "krakozhia/n1" || note.ContentHash != "h1" || !note.UpdatedAt.Equal(ts) {
		t.Fatalf("noteFromProto mismatch: %+v", note)
	}

	pbNoteReq := saveNoteRequestToProto(&api.SaveNoteRequest{
		ID: "krakozhia/n1", Project: "krakozhia", NoteType: "fact", Name: "n1",
		Description: "D", Content: "C", SourceAgent: "agy", UpdatedAt: &ts,
	})
	if pbNoteReq.GetId() != "krakozhia/n1" || !pbNoteReq.GetUpdatedAt().AsTime().Equal(ts) {
		t.Fatalf("saveNoteRequestToProto mismatch: %+v", pbNoteReq)
	}

	bench := benchmarkFromProto(&pb.Benchmark{
		Id: 11, Project: "krakozhia", Suite: "grpc", Metric: "ns/op", Value: 123.5, Unit: "ns",
		BaselineId: new(int64(10)), DeltaPct: new(-12.5), GitCommit: "bda0079", Branch: "main",
		Environment: "mac-m3", Status: pb.BenchmarkStatus_BENCHMARK_STATUS_KEPT, Notes: "faster",
		DocumentId: new("krakozhia/spec"), SourceAgent: "agy", RecordedAt: tsPB,
	})
	if bench.ID != 11 || bench.Status != "kept" || bench.BaselineID == nil || *bench.BaselineID != 10 ||
		bench.DeltaPct == nil || *bench.DeltaPct != -12.5 || bench.DocumentID == nil || *bench.DocumentID != "krakozhia/spec" {
		t.Fatalf("benchmarkFromProto mismatch: %+v", bench)
	}

	gi := globalInstructionsFromProto(&pb.GlobalInstructions{
		Revision: 7, ContentMd: "# Rules", ContentHash: "abc", SourceAgent: "human", CreatedAt: tsPB,
	})
	if gi == nil || gi.Revision != 7 || gi.ContentMD != "# Rules" {
		t.Fatalf("globalInstructionsFromProto mismatch: %+v", gi)
	}

	lrn := learningFromProto(&pb.Learning{
		Id: "lrn_1", Project: "krakozhia", Languages: []string{"go"},
		Category: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING, Title: "L", Content: "C", Evidence: "E",
		Status: pb.LearningStatus_LEARNING_STATUS_PROMOTED, SourceAgent: "agy", CreatedAt: tsPB, UpdatedAt: tsPB,
	})
	if lrn.ID != "lrn_1" || lrn.Category != "engineering" || lrn.Status != store.LearningStatusPromoted {
		t.Fatalf("learningFromProto mismatch: %+v", lrn)
	}

	sim := similarRefsFromProto([]*pb.SimilarLearningRef{{
		Id: "lrn_2", Project: "krakozhia", Status: pb.LearningStatus_LEARNING_STATUS_ACTIVE, Title: "Sim", Distance: 0.11,
	}})
	if len(sim) != 1 || sim[0].Status != store.LearningStatusActive || sim[0].Distance != 0.11 {
		t.Fatalf("similarRefsFromProto mismatch: %+v", sim)
	}

	res := resourceFromProto(&pb.Resource{
		Id: "res_1", Project: "krakozhia", Languages: []string{"go"}, Topics: []string{"grpc"},
		Title: "gRPC", Url: "https://grpc.io", WhenToRead: "now", Notes: "good",
		SourceAgent: "human", CreatedAt: tsPB, UpdatedAt: tsPB,
	})
	if res.ID != "res_1" || res.URL != "https://grpc.io" || len(res.Topics) != 1 {
		t.Fatalf("resourceFromProto mismatch: %+v", res)
	}
}

func TestConvertReviewAndAuditStructs(t *testing.T) {
	ts := time.Date(2026, time.December, 18, 11, 0, 0, 0, time.UTC)
	tsPB := timestamppb.New(ts)
	resolve := func(raw string) string {
		if strings.HasPrefix(raw, "/") {
			return "https://kb.example" + raw
		}
		return raw
	}

	if reviewCommentFromProto(nil) != nil {
		t.Fatal("reviewCommentFromProto(nil) != nil")
	}
	if reviewAuditSummaryFromProto(nil) != nil {
		t.Fatal("reviewAuditSummaryFromProto(nil) != nil")
	}
	if reviewAuditDetailFromProto(nil) != nil {
		t.Fatal("reviewAuditDetailFromProto(nil) != nil")
	}
	if reviewAuditDetailPayloadFromProto(resolve, nil) != nil {
		t.Fatal("reviewAuditDetailPayloadFromProto(nil) != nil")
	}
	if injectedContextItemsToProto(nil) != nil {
		t.Fatal("injectedContextItemsToProto(nil) != nil")
	}

	fileInputs, err := reviewFileInputsToProto([]store.ReviewFileInput{{
		Path: "a.go", OldPath: "old.go", ChangeType: " Modified ", Language: "go",
		AddedLines: 5, DeletedLines: 2, BeforeContent: "old", AfterContent: "new",
		BeforeSHA: "111", AfterSHA: "222", UnifiedDiff: "@@", OmittedReason: "",
	}})
	if err != nil || len(fileInputs) != 1 || fileInputs[0].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED {
		t.Fatalf("reviewFileInputsToProto = (%+v, %v)", fileInputs, err)
	}
	if _, badErr := reviewFileInputsToProto([]store.ReviewFileInput{{Path: "a.go", ChangeType: "copied"}}); badErr == nil {
		t.Fatal("expected error for invalid file change_type in reviewFileInputsToProto")
	} else {
		assertInvalidArgumentErr(t, badErr, "invalid file change_type")
	}

	manifests := reviewFileManifestsFromProto([]*pb.ReviewFileManifest{{
		Id: 1, Path: "a.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, AddedLines: 3,
		Hunks: []*pb.DiffHunk{{File: "a.go", Side: pb.CommentSide_COMMENT_SIDE_AFTER, OldStart: 1, OldLines: 0, NewStart: 1, NewLines: 3, StartLine: 1, EndLine: 3}},
	}})
	if len(manifests) != 1 || manifests[0].ChangeType != store.FileChangeAdded || len(manifests[0].Hunks) != 1 ||
		manifests[0].Hunks[0].Side != store.SideAfter {
		t.Fatalf("reviewFileManifestsFromProto mismatch: %+v", manifests)
	}

	pbAuditSummary := &pb.ReviewAuditSummary{
		AuditId: "aud_1", Revision: 2, Status: pb.AuditStatus_AUDIT_STATUS_FIXES_APPROVED,
		TotalReviewers: 2, DoneReviewers: 2, FailedReviewers: 0, TotalFindings: 3,
		ConfirmedCount: 2, DismissedCount: 1, ApprovedFixCount: 2, FixedCount: 1,
	}
	pbAudit := &pb.ReviewAudit{
		Id: "aud_1", ReviewId: "rev_1", Revision: 2, Mode: pb.AuditMode_AUDIT_MODE_DELTA, BaseRevision: 1,
		WorkflowId: "wf_1", WorkflowRunId: "run_1", Status: pb.AuditStatus_AUDIT_STATUS_COMPLETED,
		TriageSummaryMd: "ok", CreatedAt: tsPB, UpdatedAt: tsPB,
	}
	pbRun := &pb.ReviewAuditRun{
		Id: 9, AuditId: "aud_1", Reviewer: "codex", Status: pb.AuditRunStatus_AUDIT_RUN_STATUS_COMPLETED,
		StageMessage: "done", SessionId: "ses_1", SummaryMd: "summary", HasPrompt: true,
		StartedAt: tsPB, FinishedAt: tsPB, UpdatedAt: tsPB,
	}
	pbFinding := &pb.ReviewFinding{
		Id: 380, AuditId: "aud_1", ReviewId: "rev_1", Revision: 2, Reviewer: "agy",
		DuplicateOfId: new(int64(379)), Severity: pb.FindingSeverity_FINDING_SEVERITY_MEDIUM,
		Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM, Category: pb.FindingCategory_FINDING_CATEGORY_BUG,
		FilePath: "internal/apiclient/client.go", Side: pb.CommentSide_COMMENT_SIDE_AFTER,
		StartLine: 153, EndLine: 179, CodeSnippet: "u.Port()", Title: "Port check",
		BodyMd: "body", TriggerMd: "trigger", SuggestedFixMd: "fix",
		TriageStatus: pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_CONFIRMED, MainAgentNote: "confirmed",
		MainAgentRebuttals: 1, HumanDecision: pb.FindingFixDecision_FINDING_FIX_DECISION_APPROVED,
		FixedInRevision: 2,
		Messages: []*pb.ReviewFindingMessage{{
			Id: 1, FindingId: 380, ReplyToMessageId: 0,
			Author: pb.FindingMessageAuthor_FINDING_MESSAGE_AUTHOR_MAIN_AGENT, Reviewer: "agy",
			Stance: pb.FindingStance_FINDING_STANCE_REVISED, BodyMd: "ack", CreatedAt: tsPB,
		}},
		CreatedAt: tsPB, UpdatedAt: tsPB,
	}
	pbAuditDetail := &pb.ReviewAuditDetail{
		Audit: pbAudit, Runs: []*pb.ReviewAuditRun{pbRun}, Findings: []*pb.ReviewFinding{pbFinding}, WorkflowUrl: "https://temporal/wf_1",
	}

	auditResp := reviewAuditDetailResponseFromProto(pbAuditDetail)
	if auditResp.WorkflowURL != "https://temporal/wf_1" || auditResp.Audit.Mode != store.AuditModeDelta ||
		len(auditResp.Runs) != 1 || auditResp.Runs[0].StartedAt == nil || !auditResp.Runs[0].HasPrompt ||
		len(auditResp.Findings) != 1 || auditResp.Findings[0].DuplicateOfID == nil || *auditResp.Findings[0].DuplicateOfID != 379 ||
		auditResp.Findings[0].HumanDecision != store.FindingHumanApproved || len(auditResp.Findings[0].Messages) != 1 ||
		auditResp.Findings[0].Messages[0].Stance != store.FindingStanceRevised {
		t.Fatalf("reviewAuditDetailResponseFromProto mismatch: %+v", auditResp)
	}

	pbRev := &pb.Review{
		Id: "rev_1", Project: "krakozhia", RepoFullName: "rustatian/krakozhia", Title: "Title",
		Branch: "feat/x", BaseRef: "main", BaseSha: "89e1e31", DesignDocId: "krakozhia/plan",
		Status: pb.ReviewStatus_REVIEW_STATUS_OPEN, CurrentRevision: 2, CreatedAt: tsPB, UpdatedAt: tsPB,
	}
	pbRevision := &pb.ReviewRevision{
		ReviewId: "rev_1", Revision: 2, BaseSha: "base001", HeadSha: "bda0079", SummaryMd: "sum", StepSummaryMd: "step",
		Tests:        []*pb.ReviewTestEntry{{Command: "go test ./...", Scope: "unit", Passed: true, Summary: "ok"}},
		ReadingOrder: []string{"client.go"}, SnapshotOrigin: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT,
		Status: pb.RevisionStatus_REVISION_STATUS_READY, SourceAgent: "agy", CreatedAt: tsPB,
	}
	pbComment := &pb.ReviewComment{
		Id: 50, ReviewId: "rev_1", Revision: 2, ParentId: new(int64(49)), FilePath: "client.go",
		Side: pb.CommentSide_COMMENT_SIDE_AFTER, StartLine: 10, EndLine: 12, CodeSnippet: "x",
		Author: pb.CommentAuthor_COMMENT_AUTHOR_HUMAN, Body: "fix", Status: pb.CommentStatus_COMMENT_STATUS_OPEN,
		CreatedAt: tsPB, UpdatedAt: tsPB,
	}
	pbWhyNote := &pb.ReviewWhyNote{
		Id: 7, ReviewId: "rev_1", Revision: 2, FilePath: "client.go", Side: pb.CommentSide_COMMENT_SIDE_AFTER,
		StartLine: 1, EndLine: 5, OrderIndex: 0, Category: "design", BodyMd: "why", CreatedAt: tsPB,
	}

	summary := reviewSummaryFromProto(resolve, &pb.ReviewSummary{
		Review: pbRev, FileCount: 5, AddedLines: 100, DeletedLines: 20, OpenCommentCount: 1,
		LatestRevisionStatus: pb.RevisionStatus_REVISION_STATUS_READY, Url: "/reviews/rev_1", AuditSummary: pbAuditSummary,
	})
	if summary.URL != "https://kb.example/reviews/rev_1" || summary.ID != "rev_1" ||
		summary.AuditSummary == nil || summary.AuditSummary.ApprovedFixCount != 2 {
		t.Fatalf("reviewSummaryFromProto mismatch: %+v", summary)
	}

	detail := reviewDetailResponseFromProto(resolve, &pb.GetReviewResponse{
		Url: "/reviews/rev_1", AuditWorkflowUrl: "https://temporal/wf_1", Review: pbRev,
		Revisions:   []*pb.ReviewRevisionInfo{{Revision: 2, HeadSha: "bda0079", StepSummaryMd: "s", Status: pb.RevisionStatus_REVISION_STATUS_READY, SourceAgent: "agy", CreatedAt: tsPB}},
		Revision:    pbRevision,
		Files:       []*pb.ReviewFile{{Id: 1, ReviewId: "rev_1", Revision: 2, Path: "client.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, Language: "go", Viewed: true}},
		WhyNotes:    []*pb.ReviewWhyNote{pbWhyNote},
		Comments:    []*pb.ReviewCommentThread{{Root: pbComment, Replies: []*pb.ReviewComment{pbComment}, NearbyWhyNotes: []*pb.ReviewWhyNote{pbWhyNote}}},
		LatestAudit: pbAuditDetail,
	})
	if detail.URL != "https://kb.example/reviews/rev_1" || detail.Review.DesignDocID != "krakozhia/plan" ||
		len(detail.Files) != 1 || !detail.Files[0].Viewed || len(detail.Comments) != 1 || detail.Comments[0].Root.ParentID == nil ||
		len(detail.Comments[0].NearbyWhyNotes) != 1 || detail.LatestAudit == nil {
		t.Fatalf("reviewDetailResponseFromProto mismatch: %+v", detail)
	}

	payload := reviewAuditDetailPayloadFromProto(resolve, &pb.ReviewAuditDetailPayload{
		Url: "/reviews/rev_1", AuditWorkflowUrl: "https://temporal/wf_1", Review: pbRev,
		Revision: pbRevision, Files: []*pb.ReviewFile{{Id: 2, ReviewId: "rev_1", Revision: 2, Path: "b.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED}}, LatestAudit: pbAuditDetail,
	})
	if payload == nil || payload.URL != "https://kb.example/reviews/rev_1" || payload.Revision.BaseSHA != "base001" || payload.Revision.SnapshotOrigin != store.SnapshotOriginCommit || len(payload.Files) != 1 {
		t.Fatalf("reviewAuditDetailPayloadFromProto mismatch: %+v", payload)
	}

	ev := reviewEventFromProto(&pb.ReviewEvent{
		Event: "comment.added", ReviewId: "rev_1", Revision: 2, Status: "open",
		AuditId: "aud_1", AuditStatus: "fixes_approved", FindingId: 380, Comment: pbComment,
		FileId: 1, Viewed: new(true), AgentStatus: pb.AgentPresenceStatus_AGENT_PRESENCE_STATUS_LISTENING,
		Watchers: 2, ReplyingCommentId: 50, NextAfterComment: 51,
	})
	if ev.ReviewID != "rev_1" || ev.AgentStatus != api.AgentStatusListening || ev.Viewed == nil || !*ev.Viewed || ev.AfterComment != 51 {
		t.Fatalf("reviewEventFromProto mismatch: %+v", ev)
	}

	ctxItems := injectedContextItemsToProto([]store.InjectedContextItem{{
		Name: "learnings", Kind: "rule", Description: "go rules", ContentMD: "# Go",
	}})
	if len(ctxItems) != 1 || ctxItems[0].GetContentMd() != "# Go" {
		t.Fatalf("injectedContextItemsToProto mismatch: %+v", ctxItems)
	}
}

func TestConvertTutorialStructs(t *testing.T) {
	ts := time.Date(2026, time.December, 18, 13, 0, 0, 0, time.UTC)
	tsPB := timestamppb.New(ts)
	resolve := func(raw string) string {
		if strings.HasPrefix(raw, "/") {
			return "https://kb.example" + raw
		}
		return raw
	}

	if tutorialCommentFromProto(nil) != nil {
		t.Fatal("tutorialCommentFromProto(nil) != nil")
	}

	pbTut := &pb.Tutorial{
		Id: "tut_1", ReviewId: new("rev_1"), Project: "krakozhia", Title: "Walkthrough", Subtitle: "gRPC",
		Language: "en", FocusPrompt: "focus", Status: pb.TutorialStatus_TUTORIAL_STATUS_READY,
		StatusMessage: "ready", OverviewMd: "# Overview",
		Scope: &pb.TutorialScope{
			Included: []*pb.TutorialScopeItem{{Title: "apiclient", Summary: "gRPC client", Files: []string{"client.go"}}},
			Omitted:  []*pb.TutorialOmittedItem{{Title: "gen", Reason: "generated", ReviewFilePath: "kb.pb.go", ReviewStartLine: 1, ReviewEndLine: 10, Snippet: "pkg"}},
		},
		Sources: []*pb.TutorialSourceGroup{{
			Group: "Docs", Links: []*pb.TutorialSourceLink{{Title: "Plan", Url: "https://kb.example/plan", Note: "ref"}},
		}},
		SourceAgent: "agy", SourceConversationId: "conv_1", WorkerId: "worker_1", ClaimToken: "claim_1",
		HeartbeatAt: tsPB, CreatedAt: tsPB, UpdatedAt: tsPB,
	}

	tut := tutorialFromProto(pbTut)
	if tut.ID != "tut_1" || tut.ReviewID == nil || *tut.ReviewID != "rev_1" || tut.Status != store.TutorialStatusReady ||
		len(tut.Scope.Included) != 1 || len(tut.Scope.Omitted) != 1 || len(tut.Sources) != 1 || tut.HeartbeatAt == nil {
		t.Fatalf("tutorialFromProto mismatch: %+v", tut)
	}

	tutSum := tutorialSummaryFromProto(resolve, &pb.TutorialSummary{
		Tutorial: pbTut, StepCount: 4, CompletedStepCount: 2, OpenCommentCount: 1, Url: "/tutorials/tut_1",
	})
	if tutSum.URL != "https://kb.example/tutorials/tut_1" || tutSum.StepCount != 4 || tutSum.CompletedStepCount != 2 {
		t.Fatalf("tutorialSummaryFromProto mismatch: %+v", tutSum)
	}

	pbStep := &pb.TutorialStep{
		Id: 10, TutorialId: "tut_1", StepIndex: 1, Title: "Dial", SummaryMd: "summary", CommitSha: "bda0079", Completed: true,
		Visuals: []*pb.TutorialVisual{{
			Kind: pb.TutorialVisualKind_TUTORIAL_VISUAL_KIND_EXPLORER, Title: "Explorer",
			Cards: []*pb.TutorialComparisonCard{{Title: "Before", Tone: "amber", Summary: "HTTP", Points: []string{"SSE"}}},
			Explorer: &pb.TutorialExplorer{
				Mode: pb.TutorialExplorerMode_TUTORIAL_EXPLORER_MODE_LAYOUT, Prompt: "pick",
				Items: []*pb.TutorialExplorerItem{{Id: "i1", Label: "Client", Meta: "go", Tone: "teal", DetailMd: "md", Steps: []string{"1", "2"}}},
			},
		}},
		Sections: []*pb.TutorialSection{{
			Id: "s1", Title: "Section", FilePath: "client.go", StartLine: 1, EndLine: 20,
			IntroMd: "intro", AfterMd: "after", HintMd: "hint", Command: "go test ./...",
			Callouts: []*pb.TutorialCallout{{Kind: pb.TutorialCalloutKind_TUTORIAL_CALLOUT_KIND_INVARIANT, Title: "Inv", BodyMd: "body"}},
		}},
		Checks:    []*pb.TutorialCheck{{Command: "go test ./...", Passed: true, OutputExcerpt: "ok"}},
		CreatedAt: tsPB,
	}
	step := tutorialStepFromProto(pbStep)
	if step.StepIndex != 1 || !step.Completed || len(step.Visuals) != 1 ||
		step.Visuals[0].Kind != store.TutorialVisualKindExplorer ||
		step.Visuals[0].Explorer.Mode != store.TutorialExplorerModeLayout ||
		len(step.Sections) != 1 || step.Sections[0].Callouts[0].Kind != store.TutorialCalloutKindInvariant ||
		len(step.Checks) != 1 || !step.Checks[0].Passed {
		t.Fatalf("tutorialStepFromProto mismatch: %+v", step)
	}

	evCommentStatus := tutorialEventFromProto(&pb.TutorialEvent{
		Event: "comment.status", TutorialId: "tut_1", Status: pb.TutorialStatus_TUTORIAL_STATUS_READY,
		CommentStatus: pb.CommentStatus_COMMENT_STATUS_RESOLVED, StepIndex: new(int32(1)), Completed: new(true),
		WorkerStatus: pb.WorkerPresenceStatus_WORKER_PRESENCE_STATUS_ONLINE, Workers: 1, ReplyingCommentId: 3, NextAfterComment: 9,
	})
	if evCommentStatus.Status != store.CommentStatusResolved || evCommentStatus.WorkerStatus != api.WorkerStatusOnline ||
		evCommentStatus.StepIndex == nil || *evCommentStatus.StepIndex != 1 || evCommentStatus.AfterComment != 9 {
		t.Fatalf("tutorialEventFromProto(comment.status) mismatch: %+v", evCommentStatus)
	}

	evRegular := tutorialEventFromProto(&pb.TutorialEvent{
		Event: "tutorial.status", TutorialId: "tut_1", Status: pb.TutorialStatus_TUTORIAL_STATUS_GENERATING,
	})
	if evRegular.Status != store.TutorialStatusGenerating {
		t.Fatalf("tutorialEventFromProto(tutorial.status) mismatch: %+v", evRegular)
	}

	uploads, err := tutorialStepUploadsToProto([]store.TutorialStepUploadInput{{
		StepIndex: 1, Title: "Step 1", CommitSHA: "abc",
		Files: []store.TutorialStepFileInput{{Path: "client.go", ChangeType: " modified ", Language: "go", AddedLines: 4, DeletedLines: 1}},
	}})
	if err != nil || len(uploads) != 1 || uploads[0].Files[0].GetChangeType() != pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED {
		t.Fatalf("tutorialStepUploadsToProto = (%+v, %v)", uploads, err)
	}
	if _, badErr := tutorialStepUploadsToProto([]store.TutorialStepUploadInput{{
		StepIndex: 1, Files: []store.TutorialStepFileInput{{Path: "client.go", ChangeType: "invalid"}},
	}}); badErr == nil {
		t.Fatal("expected invalid change_type error from tutorialStepUploadsToProto")
	} else {
		assertInvalidArgumentErr(t, badErr, "invalid file change_type")
	}

	stepManifests := tutorialStepManifestsFromProto([]*pb.TutorialStepManifest{{
		StepIndex: 1, Title: "Step 1", CommitSha: "abc",
		Files: []*pb.TutorialFileManifest{{Path: "client.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_ADDED, Language: "go", LineCount: 10, AddedLines: 10}},
	}})
	tutFiles := tutorialFilesFromProto([]*pb.TutorialFile{{
		Id: 1, TutorialId: "tut_1", StepIndex: 1, Path: "client.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED, Language: "go", AddedLines: 4,
	}})
	tutNotes := tutorialNotesFromProto([]*pb.TutorialNote{{
		Id: 2, TutorialId: "tut_1", StepIndex: 1, FilePath: "client.go", StartLine: 1, EndLine: 5,
		Category: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_GOTCHA, BodyMd: "watch out", CreatedAt: tsPB,
	}})
	pbTutComment := &pb.TutorialComment{
		Id: 3, TutorialId: "tut_1", StepIndex: 1, ParentId: new(int64(2)), FilePath: "client.go",
		Side: pb.CommentSide_COMMENT_SIDE_AFTER, StartLine: 2, EndLine: 2,
		Author: pb.CommentAuthor_COMMENT_AUTHOR_AGENT, Body: "reply", Status: pb.CommentStatus_COMMENT_STATUS_ADDRESSED,
		CreatedAt: tsPB, UpdatedAt: tsPB,
	}
	tutThreads := tutorialCommentThreadsFromProto([]*pb.TutorialCommentThread{{
		Root: pbTutComment, Replies: []*pb.TutorialComment{pbTutComment},
	}})
	tutDetail := tutorialDetailResponseFromProto(resolve, &pb.GetTutorialResponse{
		Url: "/tutorials/tut_1", Tutorial: pbTut, Steps: []*pb.TutorialStep{pbStep},
		Files:    []*pb.TutorialFile{{Id: 1, TutorialId: "tut_1", StepIndex: 1, Path: "client.go", ChangeType: pb.FileChangeType_FILE_CHANGE_TYPE_MODIFIED}},
		Notes:    []*pb.TutorialNote{{Id: 2, TutorialId: "tut_1", StepIndex: 1, Category: pb.TutorialNoteCategory_TUTORIAL_NOTE_CATEGORY_WHY, CreatedAt: tsPB}},
		Comments: []*pb.TutorialCommentThread{{Root: pbTutComment}},
	})
	if len(stepManifests) != 1 || stepManifests[0].Files[0].LineCount != 10 ||
		len(tutFiles) != 1 || tutFiles[0].ChangeType != store.FileChangeModified ||
		len(tutNotes) != 1 || tutNotes[0].Category != store.TutorialNoteCategoryGotcha ||
		len(tutThreads) != 1 || tutThreads[0].Root.ParentID == nil || *tutThreads[0].Root.ParentID != 2 ||
		tutDetail.URL != "https://kb.example/tutorials/tut_1" || len(tutDetail.Steps) != 1 {
		t.Fatalf("tutorial detail conversion mismatch: detail=%+v", tutDetail)
	}
}

type fakeAuditServiceServer struct {
	pb.UnimplementedReviewServiceServer
	calls atomic.Int32

	lastCtxReq      atomic.Pointer[pb.GetReviewAuditContextRequest]
	lastStartReq    atomic.Pointer[pb.StartReviewAuditRequest]
	lastGetReq      atomic.Pointer[pb.GetReviewAuditRequest]
	lastPromptReq   atomic.Pointer[pb.RecordReviewAuditPromptRequest]
	lastListSkReq   atomic.Pointer[pb.ListReviewSkillsRequest]
	lastUpsertSkReq atomic.Pointer[pb.UpsertReviewSkillRequest]
	lastStatusReq   atomic.Pointer[pb.UpdateReviewAuditRunStatusRequest]
	lastCompleteReq atomic.Pointer[pb.CompleteReviewAuditRunRequest]
	lastFailReq     atomic.Pointer[pb.FailReviewAuditRunRequest]
	lastFinalizeReq atomic.Pointer[pb.FinalizeReviewAuditRequest]
	lastCancelReq   atomic.Pointer[pb.CancelReviewAuditRequest]
	lastReplyReq    atomic.Pointer[pb.ReplyReviewFindingRequest]

	delayGet time.Duration
}

func (f *fakeAuditServiceServer) sampleDetail() *pb.ReviewAuditDetail {
	now := timestamppb.New(time.Date(2026, time.December, 18, 15, 0, 0, 0, time.UTC))
	return &pb.ReviewAuditDetail{
		WorkflowUrl: "https://temporal/wf_1",
		Audit: &pb.ReviewAudit{
			Id: "aud_1", ReviewId: "rev_1", Revision: 2, Mode: pb.AuditMode_AUDIT_MODE_FULL,
			Status: pb.AuditStatus_AUDIT_STATUS_REVIEWING, CreatedAt: now, UpdatedAt: now,
		},
		Runs: []*pb.ReviewAuditRun{{
			Id: 1, AuditId: "aud_1", Reviewer: "codex", Status: pb.AuditRunStatus_AUDIT_RUN_STATUS_RUNNING, UpdatedAt: now,
		}},
		Findings: []*pb.ReviewFinding{{
			Id: 12, AuditId: "aud_1", ReviewId: "rev_1", Revision: 2, Reviewer: "codex",
			Severity: pb.FindingSeverity_FINDING_SEVERITY_HIGH, Likelihood: pb.FindingLikelihood_FINDING_LIKELIHOOD_MEDIUM,
			Category: pb.FindingCategory_FINDING_CATEGORY_BUG, Side: pb.CommentSide_COMMENT_SIDE_AFTER,
			TriageStatus:  pb.FindingTriageStatus_FINDING_TRIAGE_STATUS_PENDING,
			HumanDecision: pb.FindingFixDecision_FINDING_FIX_DECISION_PENDING,
			Title:         "Bug", CreatedAt: now, UpdatedAt: now,
		}},
	}
}

func (f *fakeAuditServiceServer) RecordReviewAuditPrompt(_ context.Context, req *pb.RecordReviewAuditPromptRequest) (*pb.RecordReviewAuditPromptResponse, error) {
	f.calls.Add(1)
	f.lastPromptReq.Store(req)
	return &pb.RecordReviewAuditPromptResponse{Id: 42, Attempt: 2}, nil
}

func (f *fakeAuditServiceServer) ListReviewSkills(_ context.Context, req *pb.ListReviewSkillsRequest) (*pb.ListReviewSkillsResponse, error) {
	f.calls.Add(1)
	f.lastListSkReq.Store(req)
	now := timestamppb.New(time.Date(2026, time.December, 18, 15, 0, 0, 0, time.UTC))
	return &pb.ListReviewSkillsResponse{
		Skills: []*pb.ReviewSkill{{
			Name: "go-audit", Languages: []string{"go"}, PathPatterns: []string{"**/*.go"}, Lenses: []string{"codex"},
			Enabled: true, CreatedAt: now, UpdatedAt: now,
		}},
	}, nil
}

func (f *fakeAuditServiceServer) UpsertReviewSkill(_ context.Context, req *pb.UpsertReviewSkillRequest) (*pb.UpsertReviewSkillResponse, error) {
	f.calls.Add(1)
	f.lastUpsertSkReq.Store(req)
	now := timestamppb.New(time.Date(2026, time.December, 18, 15, 0, 0, 0, time.UTC))
	return &pb.UpsertReviewSkillResponse{
		Skill: &pb.ReviewSkill{
			Name: req.GetName(), PathPatterns: req.GetPathPatterns().GetValues(), Lenses: req.GetLenses().GetValues(),
			Enabled: true, CreatedAt: now, UpdatedAt: now,
		},
	}, nil
}

func (f *fakeAuditServiceServer) GetReviewAuditContext(_ context.Context, req *pb.GetReviewAuditContextRequest) (*pb.GetReviewAuditContextResponse, error) {
	f.calls.Add(1)
	f.lastCtxReq.Store(req)
	now := timestamppb.New(time.Date(2026, time.December, 18, 15, 0, 0, 0, time.UTC))
	return &pb.GetReviewAuditContextResponse{
		ReviewDetail: &pb.ReviewAuditDetailPayload{
			Url: "/reviews/rev_1",
			Review: &pb.Review{
				Id: req.GetReviewId(), Project: "krakozhia", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN, CurrentRevision: req.GetRevision(), CreatedAt: now, UpdatedAt: now,
			},
			Revision: &pb.ReviewRevision{
				ReviewId: req.GetReviewId(), Revision: req.GetRevision(), SnapshotOrigin: pb.SnapshotOrigin_SNAPSHOT_ORIGIN_COMMIT, Status: pb.RevisionStatus_REVISION_STATUS_READY, CreatedAt: now,
			},
		},
		BaseDetail: &pb.ReviewAuditDetailPayload{
			Url: "/reviews/rev_1",
			Review: &pb.Review{
				Id: req.GetReviewId(), Project: "krakozhia", Status: pb.ReviewStatus_REVIEW_STATUS_OPEN, CurrentRevision: req.GetBaseRevision(), CreatedAt: now, UpdatedAt: now,
			},
		},
		DesignDoc:          &pb.Document{Id: "krakozhia/plan", Project: "krakozhia", Title: "Plan", CreatedAt: now, UpdatedAt: now},
		GlobalInstructions: &pb.GlobalInstructions{Revision: 4, ContentMd: "# Global", CreatedAt: now},
		Learnings: []*pb.Learning{{
			Id: "lrn_1", Project: "krakozhia", Category: pb.LearningCategory_LEARNING_CATEGORY_ENGINEERING, Status: pb.LearningStatus_LEARNING_STATUS_ACTIVE, CreatedAt: now, UpdatedAt: now,
		}},
		PriorAudit: f.sampleDetail(),
	}, nil
}

func (f *fakeAuditServiceServer) StartReviewAudit(_ context.Context, req *pb.StartReviewAuditRequest) (*pb.StartReviewAuditResponse, error) {
	f.calls.Add(1)
	f.lastStartReq.Store(req)
	return &pb.StartReviewAuditResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) GetReviewAudit(ctx context.Context, req *pb.GetReviewAuditRequest) (*pb.GetReviewAuditResponse, error) {
	f.calls.Add(1)
	f.lastGetReq.Store(req)
	if f.delayGet > 0 {
		select {
		case <-time.After(f.delayGet):
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return &pb.GetReviewAuditResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) UpdateReviewAuditRunStatus(_ context.Context, req *pb.UpdateReviewAuditRunStatusRequest) (*pb.UpdateReviewAuditRunStatusResponse, error) {
	f.calls.Add(1)
	f.lastStatusReq.Store(req)
	now := timestamppb.New(time.Date(2026, time.December, 18, 15, 0, 0, 0, time.UTC))
	return &pb.UpdateReviewAuditRunStatusResponse{Run: &pb.ReviewAuditRun{
		Id: 1, AuditId: req.GetAuditId(), Reviewer: req.GetReviewer(), Status: req.GetStatus(),
		StageMessage: req.GetStageMessage(), SessionId: req.GetSessionId(), ErrorMessage: req.GetErrorMessage(),
		HasPrompt: req.GetPromptMd() != "", UpdatedAt: now,
	}}, nil
}

func (f *fakeAuditServiceServer) CompleteReviewAuditRun(_ context.Context, req *pb.CompleteReviewAuditRunRequest) (*pb.CompleteReviewAuditRunResponse, error) {
	f.calls.Add(1)
	f.lastCompleteReq.Store(req)
	return &pb.CompleteReviewAuditRunResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) FailReviewAuditRun(_ context.Context, req *pb.FailReviewAuditRunRequest) (*pb.FailReviewAuditRunResponse, error) {
	f.calls.Add(1)
	f.lastFailReq.Store(req)
	return &pb.FailReviewAuditRunResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) FinalizeReviewAudit(_ context.Context, req *pb.FinalizeReviewAuditRequest) (*pb.FinalizeReviewAuditResponse, error) {
	f.calls.Add(1)
	f.lastFinalizeReq.Store(req)
	return &pb.FinalizeReviewAuditResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) CancelReviewAudit(_ context.Context, req *pb.CancelReviewAuditRequest) (*pb.CancelReviewAuditResponse, error) {
	f.calls.Add(1)
	f.lastCancelReq.Store(req)
	return &pb.CancelReviewAuditResponse{Audit: f.sampleDetail()}, nil
}

func (f *fakeAuditServiceServer) ReplyReviewFinding(_ context.Context, req *pb.ReplyReviewFindingRequest) (*pb.ReplyReviewFindingResponse, error) {
	f.calls.Add(1)
	f.lastReplyReq.Store(req)
	return &pb.ReplyReviewFindingResponse{Audit: f.sampleDetail()}, nil
}

func TestClientSetTimeout(t *testing.T) {
	srv := &fakeAuditServiceServer{delayGet: 45 * time.Millisecond}
	lis := startFakeGRPCServer(t, func(gs *grpc.Server) {
		pb.RegisterReviewServiceServer(gs, srv)
	})
	c, err := New("passthrough:///bufnet", "tok", WithDialOptions(newBufconnDialer(lis)))
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = c.Close() }()

	c.SetTimeout(15 * time.Millisecond)
	if _, err := c.GetReviewAudit(t.Context(), "rev_1", "aud_1"); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatalf("short SetTimeout error = %v, want DeadlineExceeded", err)
	}

	c.SetTimeout(0)
	got, err := c.GetReviewAudit(t.Context(), "rev_1", "aud_1")
	if err != nil {
		t.Fatalf("SetTimeout(0) GetReviewAudit: %v", err)
	}
	if got.Audit.ID != "aud_1" {
		t.Fatalf("got Audit.ID = %q, want aud_1", got.Audit.ID)
	}
}

func TestAuditRPCsAndValidation(t *testing.T) {
	srv := &fakeAuditServiceServer{}
	lis := startFakeGRPCServer(t, func(gs *grpc.Server) {
		pb.RegisterReviewServiceServer(gs, srv)
	})
	c, err := New("passthrough:///bufnet", "tok", WithBaseURL("https://kb.example"), WithDialOptions(newBufconnDialer(lis)))
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	defer func() { _ = c.Close() }()

	ctx := t.Context()

	auditCtx, err := c.GetReviewAuditContext(ctx, " rev_1 ", 2, 1, " codex ", false)
	if err != nil {
		t.Fatalf("GetReviewAuditContext: %v", err)
	}
	if auditCtx.ReviewDetail.URL != "https://kb.example/reviews/rev_1" || auditCtx.BaseDetail == nil ||
		auditCtx.DesignDoc == nil || auditCtx.GlobalInstructions == nil || len(auditCtx.Learnings) != 1 || auditCtx.PriorAudit == nil ||
		srv.lastCtxReq.Load().GetReviewId() != "rev_1" || srv.lastCtxReq.Load().GetRevision() != 2 || srv.lastCtxReq.Load().GetBaseRevision() != 1 ||
		srv.lastCtxReq.Load().GetLens() != "codex" {
		t.Fatalf("GetReviewAuditContext mismatch: resp=%+v req=%+v", auditCtx, srv.lastCtxReq.Load())
	}

	promptRes, err := c.RecordReviewAuditPrompt(ctx, &store.RecordReviewAuditPromptInput{
		ReviewID: " rev_1 ", AuditID: " aud_1 ", NodeKey: " codex ", Phase: store.ReviewAuditPromptPhaseFollowup,
		FindingID: new(int64(12)), MessageID: new(int64(5)), PromptMD: "followup prompt",
		InjectedContext: []store.InjectedContextItem{{Name: "HOST_SKILLS.md", Kind: "skills_catalog", ContentMD: "# Skills"}},
	})
	if err != nil || promptRes.ID != 42 || promptRes.Attempt != 2 ||
		srv.lastPromptReq.Load().GetPhase() != pb.ReviewAuditPromptPhase_REVIEW_AUDIT_PROMPT_PHASE_FOLLOWUP ||
		srv.lastPromptReq.Load().GetFindingId() != 12 || srv.lastPromptReq.Load().GetMessageId() != 5 ||
		len(srv.lastPromptReq.Load().GetInjectedContext()) != 1 {
		t.Fatalf("RecordReviewAuditPrompt = (%+v, %v), req=%+v", promptRes, err, srv.lastPromptReq.Load())
	}

	skills, err := c.ListReviewSkills(ctx, store.ReviewSkillFilter{FilePaths: []string{"main.go"}, Lens: "codex"})
	if err != nil || len(skills) != 1 || !slices.Equal(skills[0].PathPatterns, []string{"**/*.go"}) || !slices.Equal(skills[0].Lenses, []string{"codex"}) ||
		!slices.Equal(srv.lastListSkReq.Load().GetFilePaths(), []string{"main.go"}) || srv.lastListSkReq.Load().GetLens() != "codex" {
		t.Fatalf("ListReviewSkills = (%+v, %v), req=%+v", skills, err, srv.lastListSkReq.Load())
	}

	upsertedSkill, err := c.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name: "go-audit", PathPatterns: new([]string{"**/*.go"}), Lenses: new([]string{"codex"}),
		Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("# Skill")}},
	})
	if err != nil || !slices.Equal(upsertedSkill.PathPatterns, []string{"**/*.go"}) || !slices.Equal(upsertedSkill.Lenses, []string{"codex"}) ||
		srv.lastUpsertSkReq.Load().GetPathPatterns() == nil || srv.lastUpsertSkReq.Load().GetLenses() == nil {
		t.Fatalf("UpsertReviewSkill = (%+v, %v), req=%+v", upsertedSkill, err, srv.lastUpsertSkReq.Load())
	}
	if _, err := c.UpsertReviewSkill(ctx, &store.UpsertReviewSkillInput{
		Name: "go-audit", PathPatterns: new([]string{}), Lenses: new([]string{}),
		Files: []store.ReviewSkillFileInput{{RelPath: "SKILL.md", Content: []byte("# Skill")}},
	}); err != nil || srv.lastUpsertSkReq.Load().GetPathPatterns() == nil || len(srv.lastUpsertSkReq.Load().GetPathPatterns().GetValues()) != 0 ||
		srv.lastUpsertSkReq.Load().GetLenses() == nil || len(srv.lastUpsertSkReq.Load().GetLenses().GetValues()) != 0 {
		t.Fatalf("UpsertReviewSkill(clear) err=%v req=%+v", err, srv.lastUpsertSkReq.Load())
	}

	startResp, err := c.StartReviewAudit(ctx, " rev_1 ", &api.StartReviewAuditRequest{
		Revision: 2, Mode: " FULL ", BaseRevision: 1, Reviewers: []string{"agy", "codex"},
	})
	if err != nil {
		t.Fatalf("StartReviewAudit: %v", err)
	}
	if startResp.WorkflowURL != "https://temporal/wf_1" || srv.lastStartReq.Load().GetMode() != pb.AuditMode_AUDIT_MODE_FULL || len(srv.lastStartReq.Load().GetReviewers()) != 2 {
		t.Fatalf("StartReviewAudit mismatch: resp=%+v req=%+v", startResp, srv.lastStartReq.Load())
	}

	getResp, err := c.GetReviewAudit(ctx, " rev_1 ", " aud_1 ")
	if err != nil || getResp.Audit.ID != "aud_1" || srv.lastGetReq.Load().GetAuditId() != "aud_1" {
		t.Fatalf("GetReviewAudit = (%+v, %v), req=%+v", getResp, err, srv.lastGetReq.Load())
	}

	runResp, err := c.UpdateReviewAuditRunStatus(ctx, " rev_1 ", " aud_1 ", " codex ", &api.UpdateReviewAuditRunRequest{
		Status: " RUNNING ", StageMessage: "auditing", SessionID: "ses_1", PromptMD: "prompt",
		InjectedContext: []store.InjectedContextItem{{Name: "l1", Kind: "rule", ContentMD: "content"}},
	})
	if err != nil || runResp.Status != store.AuditRunStatusRunning || !runResp.HasPrompt || len(srv.lastStatusReq.Load().GetInjectedContext()) != 1 {
		t.Fatalf("UpdateReviewAuditRunStatus = (%+v, %v), req=%+v", runResp, err, srv.lastStatusReq.Load())
	}

	completeResp, err := c.CompleteReviewAuditRun(ctx, " rev_1 ", " aud_1 ", " codex ", &api.CompleteReviewAuditRunRequest{
		SessionID: "ses_1", SummaryMD: "done",
		Findings: []store.ReviewFindingInput{{
			Severity: " HIGH ", Likelihood: " medium ", Category: " bug ", FilePath: "client.go", Side: " after ",
			StartLine: 10, EndLine: 20, Title: "Issue", BodyMD: "Body",
			References: []store.ReviewCodeReference{{FilePath: "client.go", StartLine: 10, EndLine: 20}},
		}},
	})
	if err != nil || len(completeResp.Findings) != 1 || len(srv.lastCompleteReq.Load().GetFindings()) != 1 ||
		srv.lastCompleteReq.Load().GetFindings()[0].GetSide() != pb.CommentSide_COMMENT_SIDE_AFTER {
		t.Fatalf("CompleteReviewAuditRun = (%+v, %v), req=%+v", completeResp, err, srv.lastCompleteReq.Load())
	}

	failResp, err := c.FailReviewAuditRun(ctx, " rev_1 ", " aud_1 ", " agy ", &api.FailReviewAuditRunRequest{
		SessionID: "ses_2", ErrorMessage: "boom",
	})
	if err != nil || failResp.Audit.ID != "aud_1" || srv.lastFailReq.Load().GetErrorMessage() != "boom" {
		t.Fatalf("FailReviewAuditRun = (%+v, %v), req=%+v", failResp, err, srv.lastFailReq.Load())
	}

	finalizeResp, err := c.FinalizeReviewAudit(ctx, " rev_1 ", " aud_1 ", &api.FinalizeReviewAuditRequest{
		FailedReviewers: []store.FailedReviewerRun{{Reviewer: "agy", Error: "timeout"}}, RebuttalFailure: "partial",
	})
	if err != nil || finalizeResp.Audit.ID != "aud_1" || len(srv.lastFinalizeReq.Load().GetFailedReviewers()) != 1 || srv.lastFinalizeReq.Load().GetRebuttalFailure() != "partial" {
		t.Fatalf("FinalizeReviewAudit = (%+v, %v), req=%+v", finalizeResp, err, srv.lastFinalizeReq.Load())
	}

	cancelResp, err := c.CancelReviewAudit(ctx, " rev_1 ", " aud_1 ", "  superseded by push  ")
	if err != nil || cancelResp.Audit.ID != "aud_1" || srv.lastCancelReq.Load().GetReason() != "superseded by push" {
		t.Fatalf("CancelReviewAudit = (%+v, %v), req=%+v", cancelResp, err, srv.lastCancelReq.Load())
	}

	replyResp, err := c.ReplyReviewFinding(ctx, " rev_1 ", " aud_1 ", 12, &api.ReplyReviewFindingRequest{
		ReplyToMessageID: 5, Reviewer: "codex", SessionID: "ses_1", Stance: " maintained ",
		BodyMD: "still triggers", UpdatedSeverity: " critical ", UpdatedLikelihood: " high ",
		References: []store.ReviewCodeReference{{FilePath: "client.go", StartLine: 15, EndLine: 16}},
	})
	if err != nil || replyResp.Audit.ID != "aud_1" || srv.lastReplyReq.Load().GetFindingId() != 12 ||
		srv.lastReplyReq.Load().GetStance() != pb.FindingStance_FINDING_STANCE_MAINTAINED ||
		srv.lastReplyReq.Load().GetUpdatedSeverity() != pb.FindingSeverity_FINDING_SEVERITY_CRITICAL {
		t.Fatalf("ReplyReviewFinding = (%+v, %v), req=%+v", replyResp, err, srv.lastReplyReq.Load())
	}

	callsBeforeInvalid := srv.calls.Load()
	invalidCases := []struct {
		name       string
		wantSubstr string
		call       func() error
	}{
		{name: "context_blank_review", wantSubstr: "review id is required", call: func() error { _, err := c.GetReviewAuditContext(ctx, "  ", 1, 0, "", false); return err }},
		{name: "prompt_nil_input", wantSubstr: "prompt input is required", call: func() error { _, err := c.RecordReviewAuditPrompt(ctx, nil); return err }},
		{name: "prompt_bad_phase", wantSubstr: "unsupported prompt phase", call: func() error {
			_, err := c.RecordReviewAuditPrompt(ctx, &store.RecordReviewAuditPromptInput{ReviewID: "rev_1", AuditID: "aud_1", NodeKey: "codex", Phase: "unknown", PromptMD: "p"})
			return err
		}},
		{name: "start_blank_review", wantSubstr: "review id is required", call: func() error { _, err := c.StartReviewAudit(ctx, "", &api.StartReviewAuditRequest{}); return err }},
		{name: "start_bad_mode", wantSubstr: "invalid audit mode", call: func() error {
			_, err := c.StartReviewAudit(ctx, "rev_1", &api.StartReviewAuditRequest{Mode: "quick"})
			return err
		}},
		{name: "get_blank_audit", wantSubstr: "review id and audit id are required", call: func() error { _, err := c.GetReviewAudit(ctx, "rev_1", " "); return err }},
		{name: "status_blank_reviewer", wantSubstr: "review id, audit id, and reviewer are required", call: func() error {
			_, err := c.UpdateReviewAuditRunStatus(ctx, "rev_1", "aud_1", "", &api.UpdateReviewAuditRunRequest{})
			return err
		}},
		{name: "status_bad_status", wantSubstr: "invalid audit run status", call: func() error {
			_, err := c.UpdateReviewAuditRunStatus(ctx, "rev_1", "aud_1", "codex", &api.UpdateReviewAuditRunRequest{Status: "paused"})
			return err
		}},
		{name: "complete_blank_audit", wantSubstr: "review id, audit id, and reviewer are required", call: func() error {
			_, err := c.CompleteReviewAuditRun(ctx, "rev_1", "", "codex", &api.CompleteReviewAuditRunRequest{})
			return err
		}},
		{name: "complete_bad_severity", wantSubstr: "invalid finding severity", call: func() error {
			_, err := c.CompleteReviewAuditRun(ctx, "rev_1", "aud_1", "codex", &api.CompleteReviewAuditRunRequest{
				Findings: []store.ReviewFindingInput{{Severity: "urgent"}},
			})
			return err
		}},
		{name: "complete_bad_side", wantSubstr: "invalid comment side", call: func() error {
			_, err := c.CompleteReviewAuditRun(ctx, "rev_1", "aud_1", "codex", &api.CompleteReviewAuditRunRequest{
				Findings: []store.ReviewFindingInput{{Side: "middle"}},
			})
			return err
		}},
		{name: "fail_blank_reviewer", wantSubstr: "review id, audit id, and reviewer are required", call: func() error {
			_, err := c.FailReviewAuditRun(ctx, "rev_1", "aud_1", "  ", &api.FailReviewAuditRunRequest{})
			return err
		}},
		{name: "finalize_blank_audit", wantSubstr: "review id and audit id are required", call: func() error {
			_, err := c.FinalizeReviewAudit(ctx, "rev_1", "", &api.FinalizeReviewAuditRequest{})
			return err
		}},
		{name: "cancel_blank_review", wantSubstr: "review id and audit id are required", call: func() error {
			_, err := c.CancelReviewAudit(ctx, "", "aud_1", "reason")
			return err
		}},
		{name: "reply_non_positive_finding", wantSubstr: "positive finding id", call: func() error {
			_, err := c.ReplyReviewFinding(ctx, "rev_1", "aud_1", 0, &api.ReplyReviewFindingRequest{})
			return err
		}},
		{name: "reply_bad_stance", wantSubstr: "invalid finding stance", call: func() error {
			_, err := c.ReplyReviewFinding(ctx, "rev_1", "aud_1", 12, &api.ReplyReviewFindingRequest{Stance: "maybe"})
			return err
		}},
	}
	for _, tc := range invalidCases {
		t.Run("invalid/"+tc.name, func(t *testing.T) {
			assertInvalidArgumentErr(t, tc.call(), tc.wantSubstr)
		})
	}
	if srv.calls.Load() != callsBeforeInvalid {
		t.Fatalf("client-side validation leaked %d RPC calls to server", srv.calls.Load()-callsBeforeInvalid)
	}
}
