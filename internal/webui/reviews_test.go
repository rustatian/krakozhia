package webui

import (
	"bytes"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestMarshalSafeScriptJSONEscapesClosingScriptTag(t *testing.T) {
	raw := marshalSafeScriptJSON(struct {
		Title string `json:"title"`
	}{
		Title: "</script><script>alert(1)</script>",
	})
	if strings.Contains(strings.ToLower(raw), "</script>") {
		t.Fatalf("unsafe script tag in json: %s", raw)
	}
	if !strings.Contains(raw, `\u003c/script\u003e`) {
		t.Fatalf("expected escaped script tag, got: %s", raw)
	}
}

func TestBuildCompareFilesMeta(t *testing.T) {
	base := []store.ReviewFileMeta{
		{Path: "keep.go", AfterSHA: "aaa", ChangeType: store.FileChangeModified},
		{Path: "change.go", AfterSHA: "bbb", ChangeType: store.FileChangeModified},
		{Path: "remove.go", AfterSHA: "ccc", ChangeType: store.FileChangeModified},
	}
	head := []store.ReviewFileMeta{
		{Path: "keep.go", AfterSHA: "aaa", ChangeType: store.FileChangeModified},
		{Path: "change.go", AfterSHA: "bbb2", ChangeType: store.FileChangeModified},
		{Path: "add.go", AfterSHA: "ddd", ChangeType: store.FileChangeAdded},
	}

	got := buildCompareFilesMeta(base, head)
	if len(got) != 3 {
		t.Fatalf("len(got) = %d, want 3 (%+v)", len(got), got)
	}
	want := map[string]string{
		"add.go":    store.FileChangeAdded,
		"change.go": store.FileChangeModified,
		"remove.go": store.FileChangeDeleted,
	}
	for _, f := range got {
		if want[f.Path] != f.ChangeType {
			t.Errorf("file %s: got change_type=%q, want %q", f.Path, f.ChangeType, want[f.Path])
		}
	}
}

func TestApproveDisabledReason(t *testing.T) {
	readyRev := store.ReviewRevision{Status: store.RevisionStatusReady}
	draftRev := store.ReviewRevision{Status: store.RevisionStatusDraft}
	openRev := store.Review{Status: store.ReviewStatusOpen}
	openThread := []store.ReviewCommentThread{{Root: store.ReviewComment{Status: store.CommentStatusOpen}}}
	runningAudit := &store.ReviewAuditDetail{Audit: store.ReviewAudit{Status: store.AuditStatusReviewing}}
	humanAudit := &store.ReviewAuditDetail{Audit: store.ReviewAudit{Status: store.AuditStatusAwaitingHuman}}

	cases := []struct {
		name     string
		review   store.Review
		rev      store.ReviewRevision
		threads  []store.ReviewCommentThread
		audit    *store.ReviewAuditDetail
		wantOpen bool
	}{
		{name: "ready and clean", review: openRev, rev: readyRev, audit: humanAudit, wantOpen: true},
		{name: "draft revision blocked", review: openRev, rev: draftRev, wantOpen: false},
		{name: "open comment blocked", review: openRev, rev: readyRev, threads: openThread, wantOpen: false},
		{name: "running audit blocked", review: openRev, rev: readyRev, audit: runningAudit, wantOpen: false},
		{name: "archived review blocked", review: store.Review{Status: store.ReviewStatusArchived}, rev: readyRev, wantOpen: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			reason := approveDisabledReason(tc.review, tc.rev, tc.threads, tc.audit)
			if tc.wantOpen && reason != "" {
				t.Fatalf("unexpected block reason: %q", reason)
			}
			if !tc.wantOpen && reason == "" {
				t.Fatalf("expected non-empty block reason")
			}
		})
	}
}

func TestReviewFixQueueBarRendersOnlyWhenActionable(t *testing.T) {
	page := store.ReviewPageData{
		Review: store.Review{ID: "rev_1", Status: store.ReviewStatusOpen},
		LatestAudit: &store.ReviewAuditDetail{
			Audit: store.ReviewAudit{ID: "aud_1", Status: store.AuditStatusAwaitingHuman},
			Findings: []store.ReviewFinding{
				{ID: 1, TriageStatus: store.FindingTriageConfirmed, HumanDecision: store.FindingHumanApproved},
				{ID: 2, TriageStatus: store.FindingTriageDismissed},
			},
		},
	}
	var buf bytes.Buffer
	if err := ReviewFixQueueBar(page).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render fix queue bar: %v", err)
	}
	out := buf.String()
	if !strings.Contains(out, "1 queued") || !strings.Contains(out, "Approve fix queue (1)") {
		t.Fatalf("unexpected fix bar output:\n%s", out)
	}

	// Approved review must hide the fix queue bar actions.
	page.Review.Status = store.ReviewStatusApproved
	buf.Reset()
	if err := ReviewFixQueueBar(page).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render approved fix queue bar: %v", err)
	}
	if strings.Contains(buf.String(), "Approve fix queue") {
		t.Fatalf("approved review must not show fix queue controls:\n%s", buf.String())
	}
}

func TestReviewWorkbenchJSONScriptIsValidJSON(t *testing.T) {
	data := ReviewWorkbenchViewData{
		Page: store.ReviewPageData{
			Review: store.Review{ID: "rev_json", Project: "demo", Title: "Check </script>"},
		},
		Config: reviewConfigDTO{
			ReviewID: "rev_json",
			Revision: 1,
		},
	}
	var buf bytes.Buffer
	if err := ReviewWorkbenchPage(PageMeta{Title: "Check"}, data).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render workbench: %v", err)
	}
	out := buf.String()
	if strings.Contains(out, "@templ.Raw") {
		t.Fatalf("rendered workbench contains literal @templ.Raw")
	}
	if !strings.Contains(out, `<script id="review-workbench-config" type="application/json">{"review_id":"rev_json"`) {
		t.Fatalf("missing valid JSON script tag in rendered workbench")
	}
}
