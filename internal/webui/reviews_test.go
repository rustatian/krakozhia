package webui

import (
	"bytes"
	"encoding/json"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/reviewsvc"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestBuildCompareFilesMeta(t *testing.T) {
	t.Parallel()

	base := []store.ReviewFileMeta{
		{Path: "keep.go", AfterSHA: "aaa", ChangeType: store.FileChangeModified, AddedLines: 5},
		{Path: "change.go", AfterSHA: "bbb", ChangeType: store.FileChangeModified, AddedLines: 3},
		{Path: "reverted_mod.go", AfterSHA: "ccc", ChangeType: store.FileChangeModified, AddedLines: 4},
		{Path: "reverted_add.go", AfterSHA: "ddd", ChangeType: store.FileChangeAdded, AddedLines: 10},
		{Path: "reverted_del.go", AfterSHA: "", ChangeType: store.FileChangeDeleted, DeletedLines: 8},
		{Path: "no_sha.go", AfterSHA: "", ChangeType: store.FileChangeModified},
		{Path: "deleted_in_head.go", AfterSHA: "eee", ChangeType: store.FileChangeModified},
		{Path: "readded.go", AfterSHA: "", ChangeType: store.FileChangeDeleted},
	}
	head := []store.ReviewFileMeta{
		{Path: "keep.go", AfterSHA: "aaa", ChangeType: store.FileChangeModified, AddedLines: 5},
		{Path: "change.go", AfterSHA: "bbb2", ChangeType: store.FileChangeModified, AddedLines: 9},
		{Path: "no_sha.go", AfterSHA: "", ChangeType: store.FileChangeModified},
		{Path: "deleted_in_head.go", AfterSHA: "", ChangeType: store.FileChangeDeleted},
		{Path: "readded.go", AfterSHA: "fff", ChangeType: store.FileChangeAdded},
		{Path: "head_only_mod.go", AfterSHA: "ggg", ChangeType: store.FileChangeModified, AddedLines: 7},
		{Path: "head_only_add.go", AfterSHA: "hhh", ChangeType: store.FileChangeAdded, AddedLines: 12},
	}

	got := reviewsvc.BuildCompareFilesMeta(base, head)
	want := map[string]string{
		"change.go":          store.FileChangeModified,
		"deleted_in_head.go": store.FileChangeDeleted,
		"head_only_add.go":   store.FileChangeAdded,
		"head_only_mod.go":   store.FileChangeModified,
		"no_sha.go":          store.FileChangeModified,
		"readded.go":         store.FileChangeAdded,
		"reverted_add.go":    store.FileChangeDeleted,
		"reverted_del.go":    store.FileChangeAdded,
		"reverted_mod.go":    store.FileChangeModified,
	}
	if len(got) != len(want) {
		t.Fatalf("len(got) = %d, want %d (%+v)", len(got), len(want), got)
	}
	for _, f := range got {
		if want[f.Path] != f.ChangeType {
			t.Errorf("file %s: change_type = %q, want %q", f.Path, f.ChangeType, want[f.Path])
		}
		if f.AddedLines != 0 || f.DeletedLines != 0 {
			t.Errorf("file %s: compare line counts should be cleared until computed, got +%d/-%d", f.Path, f.AddedLines, f.DeletedLines)
		}
	}
}

func TestApproveDisabledReason(t *testing.T) {
	t.Parallel()

	readyRev := store.ReviewRevision{Revision: 2, Status: store.RevisionStatusReady}
	oldReadyRev := store.ReviewRevision{Revision: 1, Status: store.RevisionStatusReady}
	draftRev := store.ReviewRevision{Revision: 2, Status: store.RevisionStatusDraft}
	openRev := store.Review{Status: store.ReviewStatusOpen, CurrentRevision: 2}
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
		{name: "latest ready and clean", review: openRev, rev: readyRev, audit: humanAudit, wantOpen: true},
		{name: "historical ready revision blocked", review: openRev, rev: oldReadyRev, audit: humanAudit, wantOpen: false},
		{name: "draft revision blocked", review: openRev, rev: draftRev, wantOpen: false},
		{name: "open comment blocked", review: openRev, rev: readyRev, threads: openThread, wantOpen: false},
		{name: "running audit blocked", review: openRev, rev: readyRev, audit: runningAudit, wantOpen: false},
		{name: "archived review blocked", review: store.Review{Status: store.ReviewStatusArchived, CurrentRevision: 2}, rev: readyRev, wantOpen: false},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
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

func TestReviewFixQueueBarPermissions(t *testing.T) {
	t.Parallel()

	basePage := func(reviewStatus, auditStatus string) store.ReviewPageData {
		return store.ReviewPageData{
			Review:   store.Review{ID: "rev_1", Status: reviewStatus, CurrentRevision: 1},
			Revision: store.ReviewRevision{Revision: 1, Status: store.RevisionStatusReady},
			LatestAudit: &store.ReviewAuditDetail{
				Audit: store.ReviewAudit{ID: "aud_1", Status: auditStatus},
				Findings: []store.ReviewFinding{
					{ID: 1, TriageStatus: store.FindingTriageConfirmed, HumanDecision: store.FindingHumanApproved},
					{ID: 2, TriageStatus: store.FindingTriageDismissed},
				},
			},
		}
	}

	cases := []struct {
		name        string
		page        store.ReviewPageData
		agentOnline bool
		wantText    string
		forbidText  string
	}{
		{
			name:        "awaiting_human shows stage and approve controls",
			page:        basePage(store.ReviewStatusOpen, store.AuditStatusAwaitingHuman),
			agentOnline: true,
			wantText:    "Approve fix queue (1)",
		},
		{
			name:        "awaiting_triage with agent online blocks fix queue controls",
			page:        basePage(store.ReviewStatusOpen, store.AuditStatusAwaitingTriage),
			agentOnline: true,
			forbidText:  "Approve fix queue",
		},
		{
			name:        "awaiting_triage with agent offline enables fallback controls",
			page:        basePage(store.ReviewStatusOpen, store.AuditStatusAwaitingTriage),
			agentOnline: false,
			wantText:    "Stage all confirmed",
		},
		{
			name:        "fixes_approved renders read-only dispatched banner",
			page:        basePage(store.ReviewStatusOpen, store.AuditStatusFixesApproved),
			agentOnline: true,
			wantText:    "Fix queue dispatched",
			forbidText:  "Approve fix queue",
		},
		{
			name:        "approved review hides fix queue controls",
			page:        basePage(store.ReviewStatusApproved, store.AuditStatusAwaitingHuman),
			agentOnline: true,
			forbidText:  "Approve fix queue",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			var buf bytes.Buffer
			if err := ReviewFixQueueBar(tc.page, 0, tc.agentOnline).Render(t.Context(), &buf); err != nil {
				t.Fatalf("render fix queue bar: %v", err)
			}
			out := buf.String()
			if tc.wantText != "" && !strings.Contains(out, tc.wantText) {
				t.Fatalf("expected %q in output:\n%s", tc.wantText, out)
			}
			if tc.forbidText != "" && strings.Contains(out, tc.forbidText) {
				t.Fatalf("unexpected %q in output:\n%s", tc.forbidText, out)
			}
		})
	}
}

func TestReviewWorkbenchJSONScriptRoundTripsClosingScriptTag(t *testing.T) {
	t.Parallel()

	const evilPath = `src/</script><script>alert(1)</script>.go`
	data := ReviewWorkbenchViewData{
		Page: store.ReviewPageData{
			Review:   store.Review{ID: "rev_json", Project: "demo", Title: "Check JSON escaping", CurrentRevision: 1},
			Revision: store.ReviewRevision{Revision: 1, Status: store.RevisionStatusReady},
		},
		Config: reviewConfigDTO{
			ReviewID:       "rev_json",
			Revision:       1,
			RevisionStatus: store.RevisionStatusReady,
			Files: []reviewFileIndexDTO{
				{ID: 7, Path: evilPath, ChangeType: store.FileChangeModified},
			},
			Annotations: []annotationDescriptorDTO{
				{ID: "f1", Kind: "finding", FilePath: evilPath, Side: store.SideAfter, Line: 3, HTML: "<div></script></div>"},
			},
		},
	}
	var buf bytes.Buffer
	if err := ReviewWorkbenchPage(PageMeta{Title: "Check"}, data).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render workbench: %v", err)
	}
	out := buf.String()
	const openTag = `<script id="review-workbench-config" type="application/json">`
	_, rest, ok := strings.Cut(out, openTag)
	if !ok {
		t.Fatalf("missing %s in rendered output", openTag)
	}
	rawJSON, _, ok := strings.Cut(rest, "</script>")
	if !ok {
		t.Fatalf("missing closing </script> after config JSON")
	}
	if strings.Contains(strings.ToLower(rawJSON), "</script>") {
		t.Fatalf("unescaped closing script tag inside JSON payload: %s", rawJSON)
	}
	var decoded reviewConfigDTO
	if err := json.Unmarshal([]byte(rawJSON), &decoded); err != nil {
		t.Fatalf("json.Unmarshal workbench config: %v (raw=%s)", err, rawJSON)
	}
	if decoded.ReviewID != "rev_json" || len(decoded.Files) != 1 || decoded.Files[0].Path != evilPath {
		t.Fatalf("round-trip mismatch: got %+v", decoded)
	}
	if len(decoded.Annotations) != 1 || decoded.Annotations[0].HTML != "<div></script></div>" {
		t.Fatalf("annotation round-trip mismatch: got %+v", decoded.Annotations)
	}
}

func TestLearningsPageHasNoNestedForms(t *testing.T) {
	t.Parallel()

	data := LearningsPageData{
		Projects: []string{"krakozhia"},
		Learnings: []store.Learning{
			{ID: "l1", Title: "Rule One", Content: "Body 1", Status: store.LearningStatusActive, Project: "krakozhia"},
			{ID: "l2", Title: "Rule Two", Content: "Body 2", Status: store.LearningStatusCandidate, Project: "untracked-proj"},
			{ID: "l3", Title: "Rule Three", Content: "Body 3", Status: store.LearningStatusPromoted},
		},
	}
	var buf bytes.Buffer
	if err := LearningsPage(PageMeta{Title: "Learnings"}, data).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render LearningsPage: %v", err)
	}
	out := buf.String()
	mergeIdx := strings.Index(out, `id="learnings-merge-form"`)
	if mergeIdx < 0 {
		t.Fatalf("missing #learnings-merge-form")
	}
	mergeClose := strings.Index(out[mergeIdx:], "</form>")
	if mergeClose < 0 {
		t.Fatalf("missing closing tag for #learnings-merge-form")
	}
	mergeBody := out[mergeIdx : mergeIdx+mergeClose]
	if strings.Contains(mergeBody, "<form") {
		t.Fatalf("#learnings-merge-form must not contain nested <form> elements:\n%s", mergeBody)
	}
	if !strings.Contains(out, `form="learnings-merge-form"`) {
		t.Fatalf("expected checkboxes bound via form=\"learnings-merge-form\"")
	}
	if !strings.Contains(out, `class="floating-merge-bar"`) || !strings.Contains(out, `data-merge-max="6"`) {
		t.Fatalf("expected sticky floating merge bar on learnings page:\n%s", out)
	}
	if !strings.Contains(out, `<option value="untracked-proj" selected>untracked-proj</option>`) {
		t.Fatalf("expected learning's own project option preserved in scope selector")
	}
}

func TestAuditPromptsPartialRendersPromptAndInjectedContext(t *testing.T) {
	t.Parallel()

	runs := []store.ReviewAuditRunPrompt{
		{
			Reviewer: store.ReviewerAgy,
			Status:   store.AuditRunStatusCompleted,
			PromptMD: "Perform an independent review.",
			InjectedContext: []store.InjectedContextItem{
				{Name: "AGENTS.md", Kind: "instructions", Description: "Global AGENTS.md (r2)", ContentMD: "Use STE."},
				{Name: "krakozhia", Kind: "skill", Description: "Bundled skill", ContentMD: "# Krakozhia"},
			},
		},
		{
			Reviewer: store.ReviewerCodex,
			Status:   store.AuditRunStatusCompleted,
		},
	}
	var buf bytes.Buffer
	if err := AuditPromptsPartial("aud_prompt_1", runs).Render(t.Context(), &buf); err != nil {
		t.Fatalf("render AuditPromptsPartial: %v", err)
	}
	out := buf.String()
	for _, want := range []string{"aud_prompt_1", "Perform an independent review.", "AGENTS.md", "krakozhia", "Prompt snapshot was not recorded for this run"} {
		if !strings.Contains(out, want) {
			t.Fatalf("AuditPromptsPartial missing %q:\n%s", want, out)
		}
	}
}

func TestCommandSearchUsesDocKindAndNonNULAttributes(t *testing.T) {
	t.Parallel()

	var dlgBuf bytes.Buffer
	if err := CommandSearchDialog().Render(t.Context(), &dlgBuf); err != nil {
		t.Fatalf("render CommandSearchDialog: %v", err)
	}
	if !strings.Contains(dlgBuf.String(), `data-cmd-kind="doc"`) {
		t.Fatalf("Docs tab must use data-cmd-kind=\"doc\"")
	}
	if strings.Contains(dlgBuf.String(), `data-cmd-kind="document"`) {
		t.Fatalf("Docs tab must not use legacy kind \"document\"")
	}

	var resBuf bytes.Buffer
	hits := []store.SearchHit{
		{ID: "doc-1#0", DocumentID: "doc-1", Kind: "doc", Title: "Architecture", Project: "krakozhia"},
		{ID: "doc-2#3", Kind: "doc", Title: "Fallback Chunk", Project: "krakozhia"},
	}
	if err := SearchResultsPartial("arch", "doc", hits, "").Render(t.Context(), &resBuf); err != nil {
		t.Fatalf("render SearchResultsPartial: %v", err)
	}
	resHTML := resBuf.String()
	if strings.ContainsRune(resHTML, '\x00') {
		t.Fatalf("SearchResultsPartial must not emit NUL bytes in HTML attributes")
	}
	if !strings.Contains(resHTML, `data-result-kind="doc"`) || !strings.Contains(resHTML, `data-result-query="arch"`) {
		t.Fatalf("missing separate data-result-kind / data-result-query attributes:\n%s", resHTML)
	}
	if !strings.Contains(resHTML, `href="/documents/doc-1"`) || !strings.Contains(resHTML, `href="/documents/doc-2"`) {
		t.Fatalf("doc search hits must link to /documents/{id}:\n%s", resHTML)
	}
}
