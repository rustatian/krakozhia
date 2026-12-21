package store_test

import (
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

func TestNormalizeReviewerName(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		input   string
		want    string
		wantErr bool
	}{
		{name: "lowercase_slug", input: "agy", want: "agy"},
		{name: "uppercase_trimmed", input: "  Codex ", want: "codex"},
		{name: "hyphen_and_underscore", input: "claude_code-2", want: "claude_code-2"},
		{name: "empty", input: "   ", wantErr: true},
		{name: "slash_rejected", input: "agy/1", wantErr: true},
		{name: "space_rejected", input: "agy cli", wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeReviewerName(tc.input)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("NormalizeReviewerName(%q) err = %v, want ErrInvalidInput", tc.input, err)
				}
				return
			}
			if err != nil {
				t.Fatalf("NormalizeReviewerName(%q) unexpected err: %v", tc.input, err)
			}
			if got != tc.want {
				t.Fatalf("NormalizeReviewerName(%q) = %q, want %q", tc.input, got, tc.want)
			}
		})
	}
}

func TestStoreReviewAuditLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Agentic audit test",
		Branch:  "feat/audit",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    store.FileChangeModified,
				Language:      "go",
				AddedLines:    3,
				DeletedLines:  1,
				BeforeContent: "package main\n\nfunc run() {}\n",
				AfterContent:  "package main\n\nfunc run(x int) int {\n\treturn x + 1\n}\n",
				UnifiedDiff:   "--- a/main.go\n+++ b/main.go\n@@ -1,3 +1,5 @@\n package main\n \n-func run() {}\n+func run(x int) int {\n+\treturn x + 1\n+}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	// Draft revision cannot be audited yet.
	if _, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict for draft revision audit, got %v", err)
	}

	// Promote Revision 1 to ready without WHY notes.
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  rev.ID,
		SummaryMD: "Initial revision ready for independent review.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	// OnlyIfFirstForRevision creates once and skips duplicate auto-trigger.
	first, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:               rev.ID,
		Revision:               1,
		Mode:                   store.AuditModeFull,
		OnlyIfFirstForRevision: true,
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit(first): %v", err)
	}
	if !first.Created {
		t.Fatal("expected first audit to be created")
	}
	if len(first.Detail.Runs) != 2 || first.Detail.Runs[0].Reviewer != store.ReviewerAgy || first.Detail.Runs[1].Reviewer != store.ReviewerCodex {
		t.Fatalf("unexpected default runs: %+v", first.Detail.Runs)
	}

	dup, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:               rev.ID,
		Revision:               1,
		Mode:                   store.AuditModeFull,
		OnlyIfFirstForRevision: true,
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit(dup): %v", err)
	}
	if dup.Created {
		t.Fatal("expected OnlyIfFirstForRevision to skip second audit")
	}

	auditID := first.Detail.Audit.ID
	if err := s.SetReviewAuditWorkflowRun(ctx, auditID, first.Detail.Audit.WorkflowID, "run-123"); err != nil {
		t.Fatalf("SetReviewAuditWorkflowRun: %v", err)
	}

	// Running update transitions parent audit from queued to reviewing.
	runAgy, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID:     rev.ID,
		AuditID:      auditID,
		Reviewer:     store.ReviewerAgy,
		Status:       store.AuditRunStatusRunning,
		StageMessage: "Inspecting diff",
		SessionID:    "agy-conv-1",
	})
	if err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus: %v", err)
	}
	if runAgy.StartedAt == nil || runAgy.SessionID != "agy-conv-1" {
		t.Fatalf("unexpected agy run state: %+v", runAgy)
	}

	// Secret scanner blocks credentials in submitted findings.
	_, err = s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-conv-1",
		SummaryMD: "Found one issue",
		Findings: []store.ReviewFindingInput{
			{
				Severity: store.FindingSeverityHigh,
				Title:    "Leaked token",
				BodyMD:   "token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890",
			},
		},
	})
	if _, ok := errors.AsType[*secrets.FindingsError](err); !ok {
		t.Fatalf("expected FindingsError on secret finding, got %v", err)
	}

	// Complete agy run with one anchored finding and one out-of-range line (clamped safely).
	detail, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-conv-1",
		SummaryMD: "Checked overflow and nil paths.",
		Findings: []store.ReviewFindingInput{
			{
				Severity:       store.FindingSeverityHigh,
				Likelihood:     store.FindingLikelihoodHigh,
				Category:       store.FindingCategoryBug,
				FilePath:       "main.go",
				Side:           store.SideAfter,
				StartLine:      3,
				EndLine:        5,
				Title:          "Unchecked integer overflow",
				BodyMD:         "Adding 1 overflows at math.MaxInt.",
				TriggerMD:      "Call run(math.MaxInt).",
				SuggestedFixMD: "Guard against math.MaxInt.",
			},
			{
				Severity:  store.FindingSeverityLow,
				FilePath:  "main.go",
				Side:      store.SideAfter,
				StartLine: 999,
				EndLine:   1005,
				Title:     "Speculative note",
				BodyMD:    "Line number clamped to EOF.",
			},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy): %v", err)
	}
	if len(detail.Findings) != 2 {
		t.Fatalf("expected 2 findings, got %d", len(detail.Findings))
	}
	if !strings.Contains(detail.Findings[0].CodeSnippet, "return x + 1") {
		t.Fatalf("expected anchored snippet, got %q", detail.Findings[0].CodeSnippet)
	}
	if detail.Findings[1].StartLine != 5 || detail.Findings[1].EndLine != 5 {
		t.Fatalf("expected out-of-range lines clamped to 5..5, got %d..%d", detail.Findings[1].StartLine, detail.Findings[1].EndLine)
	}

	// Complete codex run with one overlapping finding (simulating independent agreement).
	detail, err = s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerCodex,
		SessionID: "codex-thread-1",
		SummaryMD: "Found integer wrap risk.",
		Findings: []store.ReviewFindingInput{
			{
				Severity:   store.FindingSeverityHigh,
				Likelihood: store.FindingLikelihoodMedium,
				Category:   store.FindingCategoryBug,
				FilePath:   "main.go",
				Side:       store.SideAfter,
				StartLine:  4,
				EndLine:    4,
				Title:      "Wrap on MaxInt",
				BodyMD:     "x + 1 wraps when x == MaxInt.",
			},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex): %v", err)
	}
	if len(detail.Findings) != 3 {
		t.Fatalf("expected 3 findings after codex run, got %d", len(detail.Findings))
	}

	// Finalize Pass 1 -> awaiting_triage and verify state-based wakeup replay.
	detail, err = s.FinalizeReviewAuditPass(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	if detail.Audit.Status != store.AuditStatusAwaitingTriage {
		t.Fatalf("status = %q, want awaiting_triage", detail.Audit.Status)
	}
	wakeup, err := s.GetPendingReviewAuditWakeup(ctx, rev.ID)
	if err != nil || wakeup == nil || wakeup.Event != "agent_review.ready_for_triage" {
		t.Fatalf("expected agent_review.ready_for_triage wakeup, got %+v err=%v", wakeup, err)
	}

	agyPrimaryID := detail.Findings[0].ID
	agySpeculativeID := detail.Findings[1].ID
	codexDupID := detail.Findings[2].ID

	// Main agent challenges speculative finding once; second challenge hits cap (ErrConflict).
	ch, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		FindingID: agySpeculativeID,
		Author:    store.FindingMessageAuthorMainAgent,
		BodyMD:    "Is this reachable in callers?",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(1): %v", err)
	}
	if ch.SessionID != "agy-conv-1" || ch.Audit.Status != store.AuditStatusRebuttalRunning {
		t.Fatalf("unexpected challenge result: %+v", ch)
	}
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		FindingID: agySpeculativeID,
		Author:    store.FindingMessageAuthorMainAgent,
		BodyMD:    "Second challenge must be rejected.",
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict on 2nd main-agent rebuttal, got %v", err)
	}

	// Human question rollback removes the unanswered message without altering triage state.
	humanAsk, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: agySpeculativeID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Temporary question to revert.",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(human): %v", err)
	}
	if err := s.RevertReviewFindingChallenge(ctx, rev.ID, auditID, agySpeculativeID, humanAsk.Message.ID, store.FindingMessageAuthorHuman, humanAsk.PreviousAuditError); err != nil {
		t.Fatalf("RevertReviewFindingChallenge(human): %v", err)
	}

	// Reviewer withdraws finding; duplicate reply with same ReplyToMessageID is idempotent.
	detail, err = s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        agySpeculativeID,
		ReplyToMessageID: ch.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceWithdrawn,
		BodyMD:           "Verified callers clamp inputs; withdrawing.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(first): %v", err)
	}
	detailDup, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        agySpeculativeID,
		ReplyToMessageID: ch.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceWithdrawn,
		BodyMD:           "Duplicate retry payload that must be ignored.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(duplicate): %v", err)
	}
	reviewerReplies := 0
	for _, m := range detailDup.Findings[1].Messages {
		if m.Author == store.FindingMessageAuthorReviewer && m.ReplyToMessageID == ch.Message.ID {
			reviewerReplies++
		}
	}
	if reviewerReplies != 1 {
		t.Fatalf("expected 1 idempotent reviewer reply for message %d, got %d", ch.Message.ID, reviewerReplies)
	}
	if detail.Audit.Status != store.AuditStatusAwaitingTriage {
		t.Fatalf("status after withdrawal = %q, want awaiting_triage", detail.Audit.Status)
	}
	if detail.Findings[1].TriageStatus != store.FindingTriageDismissed {
		t.Fatalf("withdrawn finding triage = %q, want dismissed", detail.Findings[1].TriageStatus)
	}

	// Duplicate validation rejects self-duplicate.
	if _, err := s.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Decisions: []store.ReviewFindingTriageDecision{
			{FindingID: agyPrimaryID, TriageStatus: store.FindingTriageConfirmed, DuplicateOfID: new(agyPrimaryID)},
		},
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for self-duplicate, got %v", err)
	}

	// Main agent submits triage deduplicating codex finding under agy primary finding.
	detail, err = s.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		SummaryMD: "Confirmed 1 real overflow bug; dismissed 1 withdrawn item.",
		Decisions: []store.ReviewFindingTriageDecision{
			{FindingID: agyPrimaryID, TriageStatus: store.FindingTriageConfirmed, Likelihood: store.FindingLikelihoodHigh, MainAgentNote: "Both agy and codex flagged MaxInt wrap."},
			{FindingID: codexDupID, TriageStatus: store.FindingTriageConfirmed, DuplicateOfID: new(agyPrimaryID), MainAgentNote: "Same root cause as primary."},
			{FindingID: agySpeculativeID, TriageStatus: store.FindingTriageDismissed, MainAgentNote: "Withdrawn by agy."},
		},
	})
	if err != nil {
		t.Fatalf("TriageReviewFindings: %v", err)
	}
	if detail.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("status after triage = %q, want awaiting_human", detail.Audit.Status)
	}
	if wakeup, err := s.GetPendingReviewAuditWakeup(ctx, rev.ID); err != nil || wakeup != nil {
		t.Fatalf("expected no wakeup during awaiting_human, got %+v err=%v", wakeup, err)
	}

	// Human can ask unlimited follow-up questions on a finding even after main-agent rebuttal cap.
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		FindingID: agySpeculativeID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Double-check external HTTP callers.",
	}); err != nil {
		t.Fatalf("human follow-up question failed: %v", err)
	}

	// Human approves both the confirmed finding AND overrides the dismissed finding.
	detail, err = s.SubmitReviewFixPlan(ctx, &store.SubmitReviewFixPlanInput{
		ReviewID:           rev.ID,
		AuditID:            auditID,
		ApprovedFindingIDs: []int64{agyPrimaryID, agySpeculativeID},
	})
	if err != nil {
		t.Fatalf("SubmitReviewFixPlan: %v", err)
	}
	if detail.Audit.Status != store.AuditStatusFixesApproved {
		t.Fatalf("status after fix plan = %q, want fixes_approved", detail.Audit.Status)
	}
	wakeup, err = s.GetPendingReviewAuditWakeup(ctx, rev.ID)
	if err != nil || wakeup == nil || wakeup.Event != "findings.fix_approved" {
		t.Fatalf("expected findings.fix_approved wakeup, got %+v err=%v", wakeup, err)
	}

	// Verify ListReviews and GetReview include audit summary and latest audit detail.
	list, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "krakozhia"})
	if err != nil || len(list) != 1 || list[0].AuditSummary == nil {
		t.Fatalf("expected AuditSummary on ListReviews, got %+v err=%v", list, err)
	}
	if list[0].AuditSummary.ApprovedFixCount != 2 || list[0].AuditSummary.ConfirmedCount != 1 {
		t.Fatalf("unexpected AuditSummary counts: %+v", list[0].AuditSummary)
	}
	fullRev, err := s.GetReview(ctx, rev.ID, 1)
	if err != nil || fullRev.LatestAudit == nil || fullRev.LatestAudit.Audit.ID != auditID {
		t.Fatalf("expected LatestAudit on GetReview, got %+v err=%v", fullRev.LatestAudit, err)
	}

	// Push Rev 2, mark findings fixed in Rev 2 -> audit completes and FixedCount updates on ListReviews.
	rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: rev.ID,
		Files: []store.ReviewFileInput{
			{
				Path:          "main.go",
				ChangeType:    store.FileChangeModified,
				BeforeContent: "package main\n\nfunc run() {}\n",
				AfterContent:  "package main\n\nfunc run(x int) int {\n\treturn x\n}\n",
				UnifiedDiff:   "--- a/main.go\n+++ b/main.go\n@@ -1,3 +1,5 @@\n package main\n \n-func run() {}\n+func run(x int) int {\n+\treturn x\n+}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("AddReviewRevision: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:      rev.ID,
		Revision:      rev2.Revision,
		SummaryMD:     "Fixed overflow.",
		StepSummaryMD: "Guarded MaxInt.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes(rev2): %v", err)
	}

	detail, err = s.MarkReviewFindingsFixed(ctx, rev.ID, []int64{agyPrimaryID, agySpeculativeID}, rev2.Revision)
	if err != nil {
		t.Fatalf("MarkReviewFindingsFixed: %v", err)
	}
	if detail.Audit.Status != store.AuditStatusCompleted {
		t.Fatalf("status after marking all approved fixed = %q, want completed", detail.Audit.Status)
	}
	listAfterFix, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "krakozhia"})
	if err != nil || len(listAfterFix) != 1 || listAfterFix[0].AuditSummary == nil || listAfterFix[0].AuditSummary.FixedCount != 2 {
		t.Fatalf("expected FixedCount=2 on ListReviews, got %+v err=%v", listAfterFix, err)
	}
}

func TestStoreReviewAuditDeltaRetryAndCompleteOnApprove(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "feat: delta retry test",
		Branch:  "feat/delta",
		BaseRef: "main",
		BaseSHA: "aaa",
		HeadSHA: "bbb",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				AfterContent: "package main\nfunc a() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,2 @@\n+package main\n+func a() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{ReviewID: rev.ID, SummaryMD: "Rev 1."}); err != nil {
		t.Fatalf("SaveReviewNotes(rev1): %v", err)
	}
	aud1, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{ReviewID: rev.ID, Revision: 1, Mode: store.AuditModeFull})
	if err != nil {
		t.Fatalf("CreateReviewAudit(rev1): %v", err)
	}
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID: rev.ID, AuditID: aud1.Detail.Audit.ID, Reviewer: store.ReviewerAgy, SessionID: "agy-conv-1", SummaryMD: "Clean.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy): %v", err)
	}
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID: rev.ID, AuditID: aud1.Detail.Audit.ID, Reviewer: store.ReviewerCodex, SessionID: "codex-thread-1", SummaryMD: "Clean.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex): %v", err)
	}
	if _, err := s.FinalizeReviewAuditPass(ctx, rev.ID, aud1.Detail.Audit.ID); err != nil {
		t.Fatalf("FinalizeReviewAuditPass(rev1): %v", err)
	}

	rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
		ReviewID: rev.ID,
		Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeModified, BeforeContent: "package main\nfunc a() {}\n", AfterContent: "package main\nfunc a() { _ = 1 }\n", UnifiedDiff: "--- a/main.go\n+++ b/main.go\n@@ -1,2 +1,2 @@\n package main\n-func a() {}\n+func a() { _ = 1 }\n"}},
	})
	if err != nil {
		t.Fatalf("AddReviewRevision: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{ReviewID: rev.ID, Revision: rev2.Revision, SummaryMD: "Rev 2.", StepSummaryMD: "Update a."}); err != nil {
		t.Fatalf("SaveReviewNotes(rev2): %v", err)
	}

	// Delta audit on Rev 2 inherits prior reviewer sessions from Rev 1.
	delta, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 2,
		Mode:     store.AuditModeDelta,
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit(delta): %v", err)
	}
	if delta.Detail.Audit.Mode != store.AuditModeDelta || delta.Detail.Audit.BaseRevision != 1 {
		t.Fatalf("unexpected delta audit metadata: %+v", delta.Detail.Audit)
	}
	if delta.PriorSessions[store.ReviewerAgy] != "agy-conv-1" || delta.PriorSessions[store.ReviewerCodex] != "codex-thread-1" {
		t.Fatalf("expected inherited prior sessions, got %+v", delta.PriorSessions)
	}

	// Reconcile timed-out codex via FinalizeReviewAuditPassWithFailures + verify retry reset + approval completion.
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   delta.Detail.Audit.ID,
		Reviewer:  store.ReviewerAgy,
		SummaryMD: "Clean delta.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(delta agy): %v", err)
	}
	deltaDetail, err := s.FinalizeReviewAuditPassWithFailures(ctx, &store.FinalizeReviewAuditInput{
		ReviewID:        rev.ID,
		AuditID:         delta.Detail.Audit.ID,
		FailedReviewers: []store.FailedReviewerRun{{Reviewer: store.ReviewerCodex, Error: "heartbeat timeout"}},
	})
	if err != nil {
		t.Fatalf("FinalizeReviewAuditPassWithFailures(delta): %v", err)
	}
	if deltaDetail.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("partial failure with 0 findings status = %q, want awaiting_human", deltaDetail.Audit.Status)
	}
	resetRes, err := s.ResetReviewAuditNodeForRetry(ctx, rev.ID, delta.Detail.Audit.ID, "", store.ReviewerCodex)
	if err != nil || resetRes.Detail.Audit.Status != store.AuditStatusReviewing || resetRes.PreviousAuditStatus != store.AuditStatusAwaitingHuman {
		t.Fatalf("ResetReviewAuditNodeForRetry = %+v err=%v", resetRes, err)
	}
	if err := s.RevertReviewAuditNodeRetry(ctx, rev.ID, delta.Detail.Audit.ID, "", store.ReviewerCodex, resetRes.PreviousAuditStatus, resetRes.PreviousRunError); err != nil {
		t.Fatalf("RevertReviewAuditNodeRetry: %v", err)
	}
	reverted, err := s.GetReviewAudit(ctx, rev.ID, delta.Detail.Audit.ID)
	if err != nil || reverted.Audit.Status != store.AuditStatusAwaitingHuman {
		t.Fatalf("after RevertReviewAuditNodeRetry status = %q err=%v, want awaiting_human", reverted.Audit.Status, err)
	}
	resetRes, err = s.ResetReviewAuditNodeForRetry(ctx, rev.ID, delta.Detail.Audit.ID, "", store.ReviewerCodex)
	if err != nil || resetRes.Detail.Audit.Status != store.AuditStatusReviewing {
		t.Fatalf("second ResetReviewAuditNodeForRetry = %+v err=%v", resetRes.Detail.Audit, err)
	}
	completed, err := s.CompleteActiveReviewAudits(ctx, rev.ID)
	if err != nil || len(completed) != 1 || completed[0].Status != store.AuditStatusCompleted {
		t.Fatalf("CompleteActiveReviewAudits = %+v err=%v", completed, err)
	}
}

func TestChallengeReviewFindingStateGuards(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Follow-up guard test",
		Branch:  "feat/guard",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package main\n\nfunc main() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,3 @@\n+package main\n+\n+func main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{ReviewID: rev.ID, SummaryMD: "Ready."}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	aud, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := aud.Detail.Audit.ID

	// Mark agy still running while codex completes Pass 1 with one finding.
	if _, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Reviewer: store.ReviewerAgy,
		Status:   store.AuditRunStatusRunning,
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus(agy): %v", err)
	}
	afterCodex, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerCodex,
		SessionID: "codex-sess-1",
		SummaryMD: "Found one issue.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityMedium, Title: "Codex finding", BodyMD: "Check nil."},
		},
	})
	if err != nil || len(afterCodex.Findings) != 1 {
		t.Fatalf("CompleteReviewAuditRun(codex) = %+v err=%v", afterCodex, err)
	}
	codexFindingID := afterCodex.Findings[0].ID

	// During reviewing: human can ask completed codex, but main_agent rebuttal is blocked until Pass 1 finishes.
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: codexFindingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Can you confirm this path?",
	}); err != nil {
		t.Fatalf("expected human question on completed codex during reviewing to succeed, got %v", err)
	}
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: codexFindingID,
		Author:    store.FindingMessageAuthorMainAgent,
		BodyMD:    "Rebuttal before Pass 1 finishes.",
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict for main_agent rebuttal during reviewing, got %v", err)
	}

	// If codex is moved back to running (e.g. during retry), human questions on codex must be rejected.
	if _, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Reviewer: store.ReviewerCodex,
		Status:   store.AuditRunStatusRunning,
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus(codex running): %v", err)
	}
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: codexFindingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Question while codex is running.",
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict when target reviewer run is running, got %v", err)
	}

	// Complete both runs, finalize, and complete audit -> asking on a completed audit must be rejected.
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerCodex,
		SessionID: "codex-sess-2",
		SummaryMD: "Done.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityMedium, Title: "Codex finding 2", BodyMD: "Check nil."},
		},
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex 2): %v", err)
	}
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-sess-1",
		SummaryMD: "Done.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy): %v", err)
	}
	fin, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	if _, err := s.CompleteActiveReviewAudits(ctx, rev.ID); err != nil {
		t.Fatalf("CompleteActiveReviewAudits: %v", err)
	}
	if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: fin.Findings[0].ID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Question after audit completed.",
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict on completed audit, got %v", err)
	}
}

func TestRecordReviewFindingReplyRebuttalGuardAndFailedStance(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Reply rebuttal guard test",
		Branch:  "feat/reply-guard",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package main\n\nfunc main() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,3 @@\n+package main\n+\n+func main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{ReviewID: rev.ID, SummaryMD: "Ready."}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	aud, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:  rev.ID,
		Revision:  1,
		Mode:      store.AuditModeFull,
		Reviewers: []string{store.ReviewerAgy},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := aud.Detail.Audit.ID
	comp, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-sess-1",
		SummaryMD: "Found one issue.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, Likelihood: store.FindingLikelihoodMedium, Title: "Guard finding", BodyMD: "Check nil."},
		},
	})
	if err != nil || len(comp.Findings) != 1 {
		t.Fatalf("CompleteReviewAuditRun = %+v err=%v", comp, err)
	}
	findingID := comp.Findings[0].ID
	if _, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID); err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}

	// Main agent challenges finding -> finding becomes disputed, audit becomes rebuttal_running.
	mainChallenge, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorMainAgent,
		BodyMD:    "Caller already validates non-nil.",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(main_agent): %v", err)
	}

	// Human asks three questions while the main-agent rebuttal is still running.
	humanAsk1, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Which caller triggers this?",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(human 1): %v", err)
	}
	humanAsk2, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Is there a retry path?",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(human 2): %v", err)
	}
	humanAsk3, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Does the caller guard this?",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(human 3): %v", err)
	}

	// Reviewer answering humanAsk1 (maintained) or humanAsk3 (withdrawn) must NOT clear disputed status or leave rebuttal_running.
	afterHumanReply, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: humanAsk1.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceMaintained,
		BodyMD:           "HTTP handler calls it directly.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(human 1): %v", err)
	}
	if afterHumanReply.Audit.Status != store.AuditStatusRebuttalRunning {
		t.Fatalf("audit status after human reply = %q, want rebuttal_running", afterHumanReply.Audit.Status)
	}
	if afterHumanReply.Findings[0].TriageStatus != store.FindingTriageDisputed {
		t.Fatalf("finding triage_status after human reply = %q, want disputed", afterHumanReply.Findings[0].TriageStatus)
	}
	afterHumanWithdraw, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: humanAsk3.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceWithdrawn,
		BodyMD:           "Withdrawn on human question while main challenge is still pending.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(human 3 withdrawn): %v", err)
	}
	if afterHumanWithdraw.Audit.Status != store.AuditStatusRebuttalRunning {
		t.Fatalf("audit status after human withdrawn reply = %q, want rebuttal_running", afterHumanWithdraw.Audit.Status)
	}
	if afterHumanWithdraw.Findings[0].TriageStatus != store.FindingTriageDisputed {
		t.Fatalf("finding triage_status after human withdrawn reply = %q, want disputed", afterHumanWithdraw.Findings[0].TriageStatus)
	}

	// Failed stance must be rejected for main_agent challenges and unlinked replies.
	if _, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: mainChallenge.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceFailed,
		BodyMD:           "Follow-up failed on main challenge.",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for failed stance on main_agent challenge, got %v", err)
	}
	if _, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: findingID,
		Reviewer:  store.ReviewerAgy,
		Stance:    store.FindingStanceFailed,
		BodyMD:    "Unlinked failed reply.",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for unlinked failed stance, got %v", err)
	}

	// Failed human follow-up records a sanitized failed reply idempotently without mutating triage/severity.
	secretErr := "Follow-up failed: token=" + "ghp_" + "ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890"
	afterFailReply, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:          rev.ID,
		AuditID:           auditID,
		FindingID:         findingID,
		ReplyToMessageID:  humanAsk2.Message.ID,
		Reviewer:          store.ReviewerAgy,
		Stance:            store.FindingStanceFailed,
		BodyMD:            secretErr,
		UpdatedSeverity:   store.FindingSeverityLow,
		UpdatedLikelihood: store.FindingLikelihoodLow,
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(failed): %v", err)
	}
	if afterFailReply.Audit.Status != store.AuditStatusRebuttalRunning {
		t.Fatalf("audit status after failed human reply = %q, want rebuttal_running", afterFailReply.Audit.Status)
	}
	if afterFailReply.Findings[0].TriageStatus != store.FindingTriageDisputed ||
		afterFailReply.Findings[0].Severity != store.FindingSeverityHigh ||
		afterFailReply.Findings[0].Likelihood != store.FindingLikelihoodMedium {
		t.Fatalf("failed reply must not mutate finding fields: %+v", afterFailReply.Findings[0])
	}
	var failMsg *store.ReviewFindingMessage
	for i := range afterFailReply.Findings[0].Messages {
		m := &afterFailReply.Findings[0].Messages[i]
		if m.ReplyToMessageID == humanAsk2.Message.ID {
			failMsg = m
		}
	}
	if failMsg == nil || failMsg.Stance != store.FindingStanceFailed || strings.Contains(failMsg.BodyMD, "ghp_") {
		t.Fatalf("expected redacted failed reply message for humanAsk2, got %+v", failMsg)
	}

	// Duplicate failed reply for the same ReplyToMessageID is idempotent.
	afterDupFail, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: humanAsk2.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceFailed,
		BodyMD:           "Follow-up failed: duplicate",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(duplicate failed): %v", err)
	}
	dupCount := 0
	for _, m := range afterDupFail.Findings[0].Messages {
		if m.Author == store.FindingMessageAuthorReviewer && m.ReplyToMessageID == humanAsk2.Message.ID {
			dupCount++
		}
	}
	if dupCount != 1 {
		t.Fatalf("expected 1 failed reply for humanAsk2, got %d", dupCount)
	}

	// Unknown reply_to_message_id on this finding returns ErrInvalidInput.
	if _, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: 999999,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceMaintained,
		BodyMD:           "Orphan reply.",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for unknown reply_to_message_id, got %v", err)
	}

	// Reviewer answering mainChallenge DOES clear disputed and moves audit back to awaiting_triage.
	afterMainReply, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID:         rev.ID,
		AuditID:          auditID,
		FindingID:        findingID,
		ReplyToMessageID: mainChallenge.Message.ID,
		Reviewer:         store.ReviewerAgy,
		Stance:           store.FindingStanceMaintained,
		BodyMD:           "Confirmed caller does not check nil on this branch.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply(main_agent): %v", err)
	}
	if afterMainReply.Audit.Status != store.AuditStatusAwaitingTriage {
		t.Fatalf("audit status after main_agent reply = %q, want awaiting_triage", afterMainReply.Audit.Status)
	}
	if afterMainReply.Findings[0].TriageStatus != store.FindingTriagePending {
		t.Fatalf("finding triage_status after main_agent reply = %q, want pending", afterMainReply.Findings[0].TriageStatus)
	}
}

func TestStoreReviewFindingCategoriesAndHumanDecision(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Categories and decision test",
		Branch:  "feat/categories",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   3,
				AfterContent: "package main\n\nfunc main() {}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,3 @@\n+package main\n+\n+func main() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{ReviewID: rev.ID, SummaryMD: "Ready."}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	aud, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:  rev.ID,
		Revision:  1,
		Mode:      store.AuditModeFull,
		Reviewers: []string{store.ReviewerAgy},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := aud.Detail.Audit.ID

	comp, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-cat-1",
		SummaryMD: "Found simplification and dead test.",
		Findings: []store.ReviewFindingInput{
			{
				Severity: store.FindingSeverityLow,
				Category: store.FindingCategorySimplification,
				Title:    "Dead helper function",
				BodyMD:   "Unused wrapper adds indirection.",
			},
			{
				Severity: store.FindingSeverityLow,
				Category: store.FindingCategoryDeadTest,
				Title:    "Trivial tautology test",
				BodyMD:   "Test only checks constant assignment.",
			},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun: %v", err)
	}
	if len(comp.Findings) != 2 {
		t.Fatalf("len(findings) = %d, want 2", len(comp.Findings))
	}
	if comp.Findings[0].Category != store.FindingCategorySimplification {
		t.Fatalf("finding[0].Category = %q, want %q", comp.Findings[0].Category, store.FindingCategorySimplification)
	}
	if comp.Findings[1].Category != store.FindingCategoryDeadTest {
		t.Fatalf("finding[1].Category = %q, want %q", comp.Findings[1].Category, store.FindingCategoryDeadTest)
	}

	if _, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID); err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	primaryID := comp.Findings[0].ID
	dupID := comp.Findings[1].ID
	if _, err := s.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Decisions: []store.ReviewFindingTriageDecision{
			{FindingID: primaryID, TriageStatus: store.FindingTriageConfirmed},
			{FindingID: dupID, TriageStatus: store.FindingTriageConfirmed, DuplicateOfID: new(primaryID)},
		},
	}); err != nil {
		t.Fatalf("TriageReviewFindings: %v", err)
	}

	// Durable per-finding fix-queue decisions persist approved -> rejected -> pending.
	for _, want := range []string{store.FindingHumanApproved, store.FindingHumanRejected, store.FindingHumanPending} {
		updated, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
			ReviewID:  rev.ID,
			AuditID:   auditID,
			FindingID: primaryID,
			Decision:  want,
		})
		if err != nil {
			t.Fatalf("SetReviewFindingHumanDecision(%s): %v", want, err)
		}
		if updated.Findings[0].HumanDecision != want {
			t.Fatalf("HumanDecision = %q, want %q", updated.Findings[0].HumanDecision, want)
		}
	}

	// Duplicate findings, invalid decisions, missing findings, and terminal audits are rejected.
	if _, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: dupID, Decision: store.FindingHumanApproved,
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for duplicate finding decision, got %v", err)
	}
	if _, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: primaryID, Decision: "maybe",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for invalid decision, got %v", err)
	}
	if _, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: 999999, Decision: store.FindingHumanApproved,
	}); !errors.Is(err, store.ErrNotFound) {
		t.Fatalf("expected ErrNotFound for unknown finding, got %v", err)
	}
	if _, err := s.CancelReviewAudit(ctx, rev.ID, auditID, "done"); err != nil {
		t.Fatalf("CancelReviewAudit: %v", err)
	}
	if _, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: primaryID, Decision: store.FindingHumanApproved,
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("expected ErrConflict on cancelled audit, got %v", err)
	}
}

func TestStoreClearAuditErrorMessageOnAdvance(t *testing.T) {
	ctx := t.Context()
	s := openTestStore(t)

	setupFailedRebuttal := func(t *testing.T, suffix string) (string, string, int64, int64) {
		t.Helper()
		rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
			Project: "audit-err-clear-" + suffix,
			Title:   "Clear stale error " + suffix,
			Branch:  "fix/err-clear-" + suffix,
			BaseRef: "main",
			Files: []store.ReviewFileInput{
				{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc main() {}\n", UnifiedDiff: "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,2 @@\n+package main\n+func main() {}\n"},
			},
		})
		if err != nil {
			t.Fatalf("CreateReview: %v", err)
		}
		if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
			ReviewID:  rev.ID,
			Revision:  1,
			SummaryMD: "Initial revision.",
		}); err != nil {
			t.Fatalf("SaveReviewNotes: %v", err)
		}
		created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
			ReviewID:  rev.ID,
			Revision:  1,
			Mode:      store.AuditModeFull,
			Reviewers: []string{store.ReviewerAgy},
		})
		if err != nil {
			t.Fatalf("CreateReviewAudit: %v", err)
		}
		auditID := created.Detail.Audit.ID
		// Add a second finding so we can verify a fresh challenge also clears a prior rebuttal error.
		comp, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
			ReviewID:  rev.ID,
			AuditID:   auditID,
			Reviewer:  store.ReviewerAgy,
			SummaryMD: "Found two issues.",
			Findings: []store.ReviewFindingInput{
				{
					Title:    "Check error",
					Severity: store.FindingSeverityLow,
					Category: store.FindingCategoryBug,
					FilePath: "main.go",
					Side:     "after",
					BodyMD:   "Handle error.",
				},
				{
					Title:    "Check second error",
					Severity: store.FindingSeverityLow,
					Category: store.FindingCategoryBug,
					FilePath: "main.go",
					Side:     "after",
					BodyMD:   "Handle second error.",
				},
			},
		})
		if err != nil {
			t.Fatalf("CompleteReviewAuditRun: %v", err)
		}
		if _, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID); err != nil {
			t.Fatalf("FinalizeReviewAuditPass: %v", err)
		}
		findingID := comp.Findings[0].ID
		secondFindingID := comp.Findings[1].ID
		if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
			ReviewID:  rev.ID,
			AuditID:   auditID,
			FindingID: findingID,
			Author:    store.FindingMessageAuthorMainAgent,
			BodyMD:    "Is this reachable?",
		}); err != nil {
			t.Fatalf("ChallengeReviewFinding: %v", err)
		}
		failed, err := s.FinalizeReviewAuditPassWithFailures(ctx, &store.FinalizeReviewAuditInput{
			ReviewID:        rev.ID,
			AuditID:         auditID,
			RebuttalFailure: "agy stream failed",
		})
		if err != nil {
			t.Fatalf("FinalizeReviewAuditPassWithFailures: %v", err)
		}
		if failed.Audit.Status != store.AuditStatusAwaitingTriage || !strings.Contains(failed.Audit.ErrorMessage, "rebuttal failed") {
			t.Fatalf("expected awaiting_triage with rebuttal error, got status=%q err=%q", failed.Audit.Status, failed.Audit.ErrorMessage)
		}
		return rev.ID, auditID, findingID, secondFindingID
	}

	cases := []struct {
		name         string
		advance      func(revID, auditID string, findingID, secondFindingID int64) (store.ReviewAuditDetail, error)
		wantStatus   string
		wantErrorSub string
	}{
		{
			name: "challenge_clears_rebuttal_error",
			advance: func(revID, auditID string, _, secondFindingID int64) (store.ReviewAuditDetail, error) {
				if _, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
					ReviewID:  revID,
					AuditID:   auditID,
					FindingID: secondFindingID,
					Author:    store.FindingMessageAuthorMainAgent,
					BodyMD:    "Check caller on second finding.",
				}); err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.GetReviewAudit(ctx, revID, auditID)
			},
			wantStatus: store.AuditStatusRebuttalRunning,
		},
		{
			name: "revert_challenge_restores_previous_rebuttal_error",
			advance: func(revID, auditID string, _, secondFindingID int64) (store.ReviewAuditDetail, error) {
				ch, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
					ReviewID:  revID,
					AuditID:   auditID,
					FindingID: secondFindingID,
					Author:    store.FindingMessageAuthorMainAgent,
					BodyMD:    "Check caller on second finding.",
				})
				if err != nil {
					return store.ReviewAuditDetail{}, err
				}
				if err := s.RevertReviewFindingChallenge(ctx, revID, auditID, secondFindingID, ch.Message.ID, store.FindingMessageAuthorMainAgent, ch.PreviousAuditError); err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.GetReviewAudit(ctx, revID, auditID)
			},
			wantStatus:   store.AuditStatusAwaitingTriage,
			wantErrorSub: "rebuttal failed: agy stream failed",
		},
		{
			name: "reply_completing_last_rebuttal_clears_error",
			advance: func(revID, auditID string, _, secondFindingID int64) (store.ReviewAuditDetail, error) {
				ch, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
					ReviewID:  revID,
					AuditID:   auditID,
					FindingID: secondFindingID,
					Author:    store.FindingMessageAuthorMainAgent,
					BodyMD:    "Check caller on second finding.",
				})
				if err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
					ReviewID:         revID,
					AuditID:          auditID,
					FindingID:        secondFindingID,
					ReplyToMessageID: ch.Message.ID,
					Reviewer:         store.ReviewerAgy,
					Stance:           store.FindingStanceMaintained,
					BodyMD:           "Confirmed reachable.",
				})
			},
			wantStatus: store.AuditStatusAwaitingTriage,
		},
		{
			name: "human_reply_in_awaiting_triage_preserves_rebuttal_error",
			advance: func(revID, auditID string, _, secondFindingID int64) (store.ReviewAuditDetail, error) {
				ask, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
					ReviewID:  revID,
					AuditID:   auditID,
					FindingID: secondFindingID,
					Author:    store.FindingMessageAuthorHuman,
					BodyMD:    "Explain this finding.",
				})
				if err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
					ReviewID:         revID,
					AuditID:          auditID,
					FindingID:        secondFindingID,
					ReplyToMessageID: ask.Message.ID,
					Reviewer:         store.ReviewerAgy,
					Stance:           store.FindingStanceMaintained,
					BodyMD:           "Here is the trace.",
				})
			},
			wantStatus:   store.AuditStatusAwaitingTriage,
			wantErrorSub: "rebuttal failed: agy stream failed",
		},
		{
			name: "triage_clears_rebuttal_error",
			advance: func(revID, auditID string, findingID, secondFindingID int64) (store.ReviewAuditDetail, error) {
				return s.TriageReviewFindings(ctx, &store.TriageReviewFindingsInput{
					ReviewID:  revID,
					AuditID:   auditID,
					SummaryMD: "Triaged.",
					Decisions: []store.ReviewFindingTriageDecision{
						{FindingID: findingID, TriageStatus: store.FindingTriageConfirmed},
						{FindingID: secondFindingID, TriageStatus: store.FindingTriageDismissed},
					},
				})
			},
			wantStatus: store.AuditStatusAwaitingHuman,
		},
		{
			name: "submit_fix_plan_clears_rebuttal_error",
			advance: func(revID, auditID string, findingID, _ int64) (store.ReviewAuditDetail, error) {
				return s.SubmitReviewFixPlan(ctx, &store.SubmitReviewFixPlanInput{
					ReviewID:           revID,
					AuditID:            auditID,
					ApprovedFindingIDs: []int64{findingID},
				})
			},
			wantStatus: store.AuditStatusFixesApproved,
		},
		{
			name: "submit_queued_fix_plan_clears_rebuttal_error",
			advance: func(revID, auditID string, findingID, _ int64) (store.ReviewAuditDetail, error) {
				if _, err := s.SetReviewFindingHumanDecision(ctx, &store.SetReviewFindingDecisionInput{
					ReviewID:  revID,
					AuditID:   auditID,
					FindingID: findingID,
					Decision:  store.FindingHumanApproved,
				}); err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.SubmitQueuedReviewFixPlan(ctx, revID, auditID)
			},
			wantStatus: store.AuditStatusFixesApproved,
		},
		{
			name: "mark_findings_fixed_completes_without_error",
			advance: func(revID, auditID string, findingID, _ int64) (store.ReviewAuditDetail, error) {
				if _, err := s.SubmitReviewFixPlan(ctx, &store.SubmitReviewFixPlanInput{
					ReviewID:           revID,
					AuditID:            auditID,
					ApprovedFindingIDs: []int64{findingID},
				}); err != nil {
					return store.ReviewAuditDetail{}, err
				}
				rev2, err := s.AddReviewRevision(ctx, &store.AddReviewRevisionInput{
					ReviewID: revID,
					Files: []store.ReviewFileInput{
						{Path: "main.go", ChangeType: store.FileChangeModified, BeforeContent: "package main\nfunc main() {}\n", AfterContent: "package main\nfunc main() { _ = 1 }\n", UnifiedDiff: "--- a/main.go\n+++ b/main.go\n@@ -1,2 +1,2 @@\n package main\n-func main() {}\n+func main() { _ = 1 }\n"},
					},
				})
				if err != nil {
					return store.ReviewAuditDetail{}, err
				}
				return s.MarkReviewFindingsFixed(ctx, revID, []int64{findingID}, rev2.Revision)
			},
			wantStatus: store.AuditStatusCompleted,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			revID, auditID, findingID, secondFindingID := setupFailedRebuttal(t, tc.name)
			got, err := tc.advance(revID, auditID, findingID, secondFindingID)
			if err != nil {
				t.Fatalf("advance: %v", err)
			}
			if got.Audit.Status != tc.wantStatus {
				t.Fatalf("status = %q, want %q", got.Audit.Status, tc.wantStatus)
			}
			if tc.wantErrorSub == "" && got.Audit.ErrorMessage != "" {
				t.Fatalf("ErrorMessage = %q, want empty", got.Audit.ErrorMessage)
			}
			if tc.wantErrorSub != "" && !strings.Contains(got.Audit.ErrorMessage, tc.wantErrorSub) {
				t.Fatalf("ErrorMessage = %q, want substring %q", got.Audit.ErrorMessage, tc.wantErrorSub)
			}
		})
	}
}

func TestReviewAuditPromptHistoryPreservesRetriesAndFollowups(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Prompt history test",
		Branch:  "feat/prompt-history",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc main() {}\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  rev.ID,
		SummaryMD: "Ready for prompt history test.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:  rev.ID,
		Revision:  1,
		Mode:      store.AuditModeFull,
		Reviewers: []string{store.ReviewerAgy},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := created.Detail.Audit.ID

	if _, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID:        rev.ID,
		AuditID:         auditID,
		Reviewer:        store.ReviewerAgy,
		Status:          store.AuditRunStatusRunning,
		PromptMD:        "pass1 attempt 1",
		InjectedContext: []store.InjectedContextItem{{Name: "use-modern-go", Kind: "skill", Description: "source=db", ContentMD: "Modern Go"}},
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus(1): %v", err)
	}
	if _, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Reviewer: store.ReviewerAgy,
		Status:   store.AuditRunStatusRunning,
		PromptMD: "pass1 attempt 2",
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus(2): %v", err)
	}
	detail, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-conv-1",
		SummaryMD: "Completed pass 1.",
		Findings: []store.ReviewFindingInput{
			{
				Severity: store.FindingSeverityMedium,
				Title:    "Sample finding",
				BodyMD:   "Verify prompt history finding linkage.",
			},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun: %v", err)
	}
	if _, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID); err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	findingID := detail.Findings[0].ID
	challenge, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		FindingID: findingID,
		Author:    store.FindingMessageAuthorMainAgent,
		BodyMD:    "Check caller reachability.",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding: %v", err)
	}
	msgID := challenge.Message.ID

	// Create a second review and audit to verify cross-audit finding/message references are rejected.
	otherRev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Other prompt history test",
		Branch:  "feat/other-prompt-history",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{Path: "other.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview(other): %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  otherRev.ID,
		SummaryMD: "Other audit ready.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes(other): %v", err)
	}
	otherCreated, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:  otherRev.ID,
		Revision:  1,
		Mode:      store.AuditModeFull,
		Reviewers: []string{store.ReviewerAgy},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit(other): %v", err)
	}
	otherAuditID := otherCreated.Detail.Audit.ID

	invalidCases := []struct {
		name string
		in   store.RecordReviewAuditPromptInput
	}{
		{name: "non_positive_finding_id", in: store.RecordReviewAuditPromptInput{ReviewID: rev.ID, AuditID: auditID, NodeKey: store.ReviewerAgy, Phase: store.ReviewAuditPromptPhaseFollowup, FindingID: new(int64(0)), PromptMD: "bad"}},
		{name: "non_positive_message_id", in: store.RecordReviewAuditPromptInput{ReviewID: rev.ID, AuditID: auditID, NodeKey: store.ReviewerAgy, Phase: store.ReviewAuditPromptPhaseFollowup, MessageID: new(int64(-1)), PromptMD: "bad"}},
		{name: "cross_audit_finding_id", in: store.RecordReviewAuditPromptInput{ReviewID: otherRev.ID, AuditID: otherAuditID, NodeKey: store.ReviewerAgy, Phase: store.ReviewAuditPromptPhaseFollowup, FindingID: new(findingID), PromptMD: "bad"}},
		{name: "cross_audit_message_id", in: store.RecordReviewAuditPromptInput{ReviewID: otherRev.ID, AuditID: otherAuditID, NodeKey: store.ReviewerAgy, Phase: store.ReviewAuditPromptPhaseFollowup, MessageID: new(msgID), PromptMD: "bad"}},
	}
	for _, tc := range invalidCases {
		if _, err := s.RecordReviewAuditPrompt(ctx, &tc.in); !errors.Is(err, store.ErrInvalidInput) {
			t.Fatalf("%s: expected ErrInvalidInput, got %v", tc.name, err)
		}
	}

	followupRes, err := s.RecordReviewAuditPrompt(ctx, &store.RecordReviewAuditPromptInput{
		ReviewID:        rev.ID,
		AuditID:         auditID,
		NodeKey:         store.ReviewerAgy,
		Phase:           store.ReviewAuditPromptPhaseFollowup,
		FindingID:       new(findingID),
		MessageID:       new(msgID),
		PromptMD:        "followup prompt 1",
		InjectedContext: []store.InjectedContextItem{{Name: "HOST_SKILLS.md", Kind: "skills_catalog", ContentMD: "# Skills"}},
	})
	if err != nil {
		t.Fatalf("RecordReviewAuditPrompt: %v", err)
	}
	if followupRes.ID <= 0 || followupRes.Attempt != 1 {
		t.Fatalf("unexpected followup result: %+v", followupRes)
	}

	runPrompts, err := s.ListReviewAuditRunPrompts(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("ListReviewAuditRunPrompts: %v", err)
	}
	if len(runPrompts) != 1 || runPrompts[0].PromptMD != "followup prompt 1" || len(runPrompts[0].InjectedContext) != 1 || runPrompts[0].InjectedContext[0].Name != "HOST_SKILLS.md" {
		t.Fatalf("expected latest run prompt snapshot to match followup, got %+v", runPrompts)
	}

	history, err := s.ListReviewAuditPromptHistory(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("ListReviewAuditPromptHistory: %v", err)
	}
	if len(history) != 3 {
		t.Fatalf("len(history) = %d, want 3: %+v", len(history), history)
	}
	if history[0].PromptMD != "pass1 attempt 1" || history[0].Attempt != 1 || len(history[0].InjectedContext) != 1 {
		t.Fatalf("history[0] = %+v", history[0])
	}
	if history[1].PromptMD != "pass1 attempt 2" || history[1].Attempt != 2 {
		t.Fatalf("history[1] = %+v", history[1])
	}
	if history[2].ID != followupRes.ID || history[2].PromptMD != "followup prompt 1" || history[2].Phase != store.ReviewAuditPromptPhaseFollowup || len(history[2].InjectedContext) != 1 ||
		history[2].FindingID == nil || *history[2].FindingID != findingID || history[2].MessageID == nil || *history[2].MessageID != msgID {
		t.Fatalf("history[2] = %+v", history[2])
	}

	// Verify ON DELETE SET NULL preserves prompt history when linked message/finding rows are removed.
	if err := s.RevertReviewFindingChallenge(ctx, rev.ID, auditID, findingID, msgID, store.FindingMessageAuthorMainAgent, ""); err != nil {
		t.Fatalf("RevertReviewFindingChallenge: %v", err)
	}
	historyAfterMsgDelete, err := s.ListReviewAuditPromptHistory(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("ListReviewAuditPromptHistory(after msg delete): %v", err)
	}
	if len(historyAfterMsgDelete) != 3 || historyAfterMsgDelete[2].MessageID != nil || historyAfterMsgDelete[2].FindingID == nil {
		t.Fatalf("expected message_id set null while keeping finding_id, got %+v", historyAfterMsgDelete[2])
	}
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-conv-2",
		SummaryMD: "Retried run without findings.",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(retry): %v", err)
	}
	historyAfterFindingDelete, err := s.ListReviewAuditPromptHistory(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("ListReviewAuditPromptHistory(after finding delete): %v", err)
	}
	if len(historyAfterFindingDelete) != 3 || historyAfterFindingDelete[2].FindingID != nil {
		t.Fatalf("expected finding_id set null after retry deleted finding, got %+v", historyAfterFindingDelete[2])
	}
}

func TestNormalizeAuditNodeKey(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name    string
		input   string
		want    string
		wantErr bool
	}{
		{name: "specialist_node", input: " AGY:Correctness-Security ", want: "agy:correctness-security"},
		{name: "underscore_and_digits", input: "codex:full_2", want: "codex:full_2"},
		{name: "empty", input: "   ", wantErr: true},
		{name: "slash_rejected", input: "agy/security", wantErr: true},
		{name: "space_rejected", input: "agy security", wantErr: true},
		{name: "too_long", input: strings.Repeat("a", 65), wantErr: true},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got, err := store.NormalizeAuditNodeKey(tc.input)
			if tc.wantErr {
				if !errors.Is(err, store.ErrInvalidInput) {
					t.Fatalf("NormalizeAuditNodeKey(%q) err = %v, want ErrInvalidInput", tc.input, err)
				}
				return
			}
			if err != nil || got != tc.want {
				t.Fatalf("NormalizeAuditNodeKey(%q) = (%q, %v), want (%q, nil)", tc.input, got, err, tc.want)
			}
		})
	}
}

func TestStoreReviewAuditGraphLifecycle(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Graph lifecycle test",
		Branch:  "feat/graph",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:         "main.go",
				ChangeType:   store.FileChangeAdded,
				Language:     "go",
				AddedLines:   4,
				AfterContent: "package main\n\nfunc run() error {\n\treturn nil\n}\n",
				UnifiedDiff:  "--- /dev/null\n+++ b/main.go\n@@ -0,0 +1,5 @@\n+package main\n+\n+func run() error {\n+\treturn nil\n+}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:  rev.ID,
		SummaryMD: "Ready for graph audit.",
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	edges := []store.ReviewGraphEdge{
		{FromNode: "gate", ToNode: "planner", Label: "plan"},
		{FromNode: "gate", ToNode: "codex:full", Label: "full"},
		{FromNode: "planner", ToNode: "agy:correctness-security", Label: "lens"},
		{FromNode: "agy:correctness-security", ToNode: "synthesizer", Label: "raw"},
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID:   rev.ID,
		Revision:   1,
		Mode:       store.AuditModeFull,
		GraphEdges: edges,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "gate", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindGate, Label: "Gate", Status: store.AuditRunStatusCompleted},
			{NodeKey: "planner", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindPlanner, Label: "Planner", Status: store.AuditRunStatusQueued, Model: "gemini-4-neon-high"},
			{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Label: "Codex Full", Status: store.AuditRunStatusQueued, Model: "gpt-6.3-astra", ReasoningEffort: "ultra"},
			{NodeKey: "synthesizer", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSynthesizer, Label: "Synthesizer", Status: store.AuditRunStatusQueued, Model: "gemini-helium-medium"},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit(graph): %v", err)
	}
	auditID := created.Detail.Audit.ID
	if len(created.Detail.Audit.GraphEdges) != 4 {
		t.Fatalf("expected 4 graph edges, got %+v", created.Detail.Audit.GraphEdges)
	}

	// Upsert specialist nodes and skip one unused lens without clobbering running codex node.
	if _, err := s.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		NodeKey:   "codex:full",
		Reviewer:  store.ReviewerCodex,
		Status:    store.AuditRunStatusRunning,
		SessionID: "codex-full-1",
	}); err != nil {
		t.Fatalf("UpdateReviewAuditRunStatus(codex:full): %v", err)
	}
	detail, err := s.UpsertReviewAuditGraphState(ctx, rev.ID, auditID, []store.AuditGraphRunSeed{
		{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Status: store.AuditRunStatusQueued},
		{
			NodeKey:         "agy:correctness-security",
			Reviewer:        store.ReviewerAgy,
			NodeKind:        store.AuditNodeKindSpecialist,
			Label:           "Correctness & Security",
			Status:          store.AuditRunStatusQueued,
			Model:           "gemini-helium-high",
			ReasoningEffort: "high",
			FocusMD:         "Check auth and error paths.",
			TargetBundles:   []string{"B1"},
			AssignedSkills:  []string{"code-security"},
		},
		{
			NodeKey:  "agy:infra-ops",
			Reviewer: store.ReviewerAgy,
			NodeKind: store.AuditNodeKindSpecialist,
			Label:    "Infra & Ops",
			Status:   store.AuditRunStatusQueued,
		},
	}, edges, []byte(`{"selected":["correctness-security"]}`))
	if err != nil {
		t.Fatalf("UpsertReviewAuditGraphState: %v", err)
	}
	if string(detail.Audit.PlanJSON) != `{"selected": ["correctness-security"]}` && !strings.Contains(string(detail.Audit.PlanJSON), "correctness-security") {
		t.Fatalf("unexpected plan_json: %s", detail.Audit.PlanJSON)
	}
	for _, r := range detail.Runs {
		if r.NodeKey == "codex:full" && r.Status != store.AuditRunStatusRunning {
			t.Fatalf("UpsertReviewAuditGraphState clobbered running codex:full status: %q", r.Status)
		}
	}

	detail, err = s.SkipReviewAuditRun(ctx, rev.ID, auditID, "agy:infra-ops", "no infra files changed")
	if err != nil {
		t.Fatalf("SkipReviewAuditRun: %v", err)
	}
	foundSkipped := false
	for _, r := range detail.Runs {
		if r.NodeKey == "agy:infra-ops" && r.Status == store.AuditRunStatusSkipped && r.SkipReason == "no infra files changed" {
			foundSkipped = true
		}
	}
	if !foundSkipped {
		t.Fatalf("expected skipped agy:infra-ops run, got %+v", detail.Runs)
	}

	// Complete codex:full and agy:correctness-security with overlapping findings plus one noisy finding.
	_, err = s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		NodeKey:   "codex:full",
		Reviewer:  store.ReviewerCodex,
		SessionID: "codex-full-1",
		SummaryMD: "Codex found error handling gap.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 4, Title: "Silent error", BodyMD: "Returns nil."},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex:full): %v", err)
	}
	detail, err = s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		NodeKey:   "agy:correctness-security",
		Reviewer:  store.ReviewerAgy,
		SessionID: "agy-sec-1",
		SummaryMD: "Specialist found matching bug and one noise item.",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "main.go", Side: store.SideAfter, StartLine: 3, EndLine: 5, Title: "Swallowed error", BodyMD: "Duplicate of codex finding."},
			{Severity: store.FindingSeverityLow, FilePath: "missing.go", Side: store.SideAfter, StartLine: 10, EndLine: 10, Title: "Noise", BodyMD: "Unanchored."},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy:correctness-security): %v", err)
	}
	if len(detail.Findings) != 3 {
		t.Fatalf("expected 3 raw findings, got %d", len(detail.Findings))
	}
	codexID := detail.Findings[0].ID
	agyDupID := detail.Findings[1].ID
	noiseID := detail.Findings[2].ID
	if detail.Findings[0].NodeKey != "codex:full" || detail.Findings[1].NodeKey != "agy:correctness-security" {
		t.Fatalf("unexpected finding node_keys: %+v", detail.Findings)
	}
	for _, r := range detail.Runs {
		if r.NodeKey == "agy:correctness-security" && r.RawFindingCount != 2 {
			t.Fatalf("expected raw_finding_count=2 on specialist, got %+v", r)
		}
	}

	// Verify anchor verification flags persist.
	if err := s.SetReviewFindingAnchorVerifications(ctx, rev.ID, auditID, map[int64]bool{
		codexID:  true,
		agyDupID: true,
		noiseID:  false,
	}); err != nil {
		t.Fatalf("SetReviewFindingAnchorVerifications: %v", err)
	}

	// Reject foreign finding ID in synthesis.
	if _, err := s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID: rev.ID,
		AuditID:  auditID,
		Clusters: []store.SynthesisClusterInput{{CanonicalFindingID: 999999}},
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("expected ErrInvalidInput for foreign finding ID, got %v", err)
	}

	// Apply valid synthesis cluster and auto-dismissal while preserving all 3 rows.
	detail, err = s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		SessionID: "synth-1",
		SummaryMD: "Merged 1 duplicate and dismissed 1 unanchored finding.",
		Clusters: []store.SynthesisClusterInput{
			{CanonicalFindingID: codexID, DuplicateIDs: []int64{agyDupID}},
		},
		Dismissals: []store.SynthesisDismissalInput{
			{FindingID: noiseID, Reason: "file missing from snapshot"},
		},
	})
	if err != nil {
		t.Fatalf("ApplyReviewAuditSynthesis: %v", err)
	}
	byID := make(map[int64]store.ReviewFinding, len(detail.Findings))
	for _, f := range detail.Findings {
		byID[f.ID] = f
	}
	if byID[codexID].AnchorVerified == nil || !*byID[codexID].AnchorVerified {
		t.Fatalf("expected codex finding anchor_verified=true, got %+v", byID[codexID].AnchorVerified)
	}
	if byID[noiseID].AnchorVerified == nil || *byID[noiseID].AnchorVerified || byID[noiseID].TriageStatus != store.FindingTriageDismissed {
		t.Fatalf("expected noise finding anchor_verified=false and dismissed, got %+v", byID[noiseID])
	}
	if byID[agyDupID].DuplicateOfID == nil || *byID[agyDupID].DuplicateOfID != codexID {
		t.Fatalf("expected agyDupID duplicate_of_id=%d, got %+v", codexID, byID[agyDupID].DuplicateOfID)
	}
	if got := strings.Join(byID[codexID].FoundByNodes, ","); got != "agy:correctness-security,codex:full" {
		t.Fatalf("found_by_nodes = %q, want agy:correctness-security,codex:full", got)
	}
	for _, r := range detail.Runs {
		if r.NodeKey == "synthesizer" && r.Status != store.AuditRunStatusCompleted {
			t.Fatalf("expected synthesizer completed, got %+v", r)
		}
	}

	// Verify ListReviews summary counts only non-skipped execution nodes (codex:full + agy:correctness-security).
	list, err := s.ListReviews(ctx, &store.ReviewFilter{Project: "krakozhia"})
	if err != nil || len(list) != 1 || list[0].AuditSummary == nil {
		t.Fatalf("ListReviews = (%+v, %v)", list, err)
	}
	if list[0].AuditSummary.TotalReviewers != 2 || list[0].AuditSummary.DoneReviewers != 2 {
		t.Fatalf("unexpected execution node summary counts: %+v", list[0].AuditSummary)
	}

	// Finalize and challenge the specialist finding -> returns specialist node_key, model, effort, and session.
	fin, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID)
	if err != nil || fin.Audit.Status != store.AuditStatusAwaitingTriage {
		t.Fatalf("FinalizeReviewAuditPass = (%+v, %v)", fin, err)
	}
	ch, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		FindingID: agyDupID,
		Author:    store.FindingMessageAuthorHuman,
		BodyMD:    "Confirm duplicate root cause.",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding(specialist): %v", err)
	}
	if ch.NodeKey != "agy:correctness-security" || ch.Model != "gemini-helium-high" || ch.ReasoningEffort != "high" || ch.SessionID != "agy-sec-1" {
		t.Fatalf("unexpected specialist challenge metadata: %+v", ch)
	}
}

func TestRecordReviewFindingReplyUpdatesOnlyFindingNodeKey(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "krakozhia",
		Title:   "Node reply session isolation",
		Branch:  "feat/reply-node",
		BaseRef: "main",
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.CreateReviewRevision(ctx, &store.CreateReviewRevisionInput{
		ReviewID: rev.ID,
		Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc main() {}\n"}},
	}); err != nil {
		t.Fatalf("CreateReviewRevision: %v", err)
	}
	if _, err := s.PromoteReviewRevision(ctx, rev.ID, 1, "sum", nil, nil, nil, nil); err != nil {
		t.Fatalf("PromoteReviewRevision: %v", err)
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "agy:correctness-security", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSpecialist, Status: store.AuditRunStatusQueued},
			{NodeKey: "agy:standards-simplification", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSpecialist, Status: store.AuditRunStatusQueued},
			{NodeKey: "synthesizer", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSynthesizer, Status: store.AuditRunStatusCompleted},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := created.Detail.Audit.ID
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		NodeKey:   "agy:correctness-security",
		Reviewer:  store.ReviewerAgy,
		SessionID: "sec-s1",
		SummaryMD: "done",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "Bug", BodyMD: "Details"},
		},
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(sec): %v", err)
	}
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID:  rev.ID,
		AuditID:   auditID,
		NodeKey:   "agy:standards-simplification",
		Reviewer:  store.ReviewerAgy,
		SessionID: "std-s1",
		SummaryMD: "clean",
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(std): %v", err)
	}
	detail, err := s.FinalizeReviewAuditPass(ctx, rev.ID, auditID)
	if err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	findingID := detail.Findings[0].ID
	ch, err := s.ChallengeReviewFinding(ctx, &store.ChallengeReviewFindingInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: findingID, Author: store.FindingMessageAuthorHuman, BodyMD: "Check again?",
	})
	if err != nil {
		t.Fatalf("ChallengeReviewFinding: %v", err)
	}
	after, err := s.RecordReviewFindingReply(ctx, &store.RecordReviewFindingReplyInput{
		ReviewID: rev.ID, AuditID: auditID, FindingID: findingID, ReplyToMessageID: ch.Message.ID,
		Reviewer: store.ReviewerAgy, SessionID: "sec-s2", Stance: store.FindingStanceMaintained, BodyMD: "Still valid.",
	})
	if err != nil {
		t.Fatalf("RecordReviewFindingReply: %v", err)
	}
	sessByNode := make(map[string]string, len(after.Runs))
	for _, r := range after.Runs {
		sessByNode[r.NodeKey] = r.SessionID
	}
	if sessByNode["agy:correctness-security"] != "sec-s2" || sessByNode["agy:standards-simplification"] != "std-s1" || sessByNode["synthesizer"] != "" {
		t.Fatalf("sibling agy sessions overwritten: %+v", sessByNode)
	}
}

func TestApplyReviewAuditSynthesisResynthesisFailureAndAgreement(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{Project: "krakozhia", Title: "Synthesis integrity", Branch: "feat/synth", BaseRef: "main"})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.CreateReviewRevision(ctx, &store.CreateReviewRevisionInput{
		ReviewID: rev.ID,
		Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc main() {}\n"}},
	}); err != nil {
		t.Fatalf("CreateReviewRevision: %v", err)
	}
	if _, err := s.PromoteReviewRevision(ctx, rev.ID, 1, "sum", nil, nil, nil, nil); err != nil {
		t.Fatalf("PromoteReviewRevision: %v", err)
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Status: store.AuditRunStatusQueued},
			{NodeKey: "agy:correctness-security", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSpecialist, Status: store.AuditRunStatusQueued},
			{NodeKey: "synthesizer", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSynthesizer, Status: store.AuditRunStatusQueued},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	auditID := created.Detail.Audit.ID
	if _, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "codex:full", Reviewer: store.ReviewerCodex, SummaryMD: "done",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "Issue A", BodyMD: "A"},
		},
	}); err != nil {
		t.Fatalf("CompleteReviewAuditRun(codex): %v", err)
	}
	d1, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "agy:correctness-security", Reviewer: store.ReviewerAgy, SummaryMD: "done",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "main.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "Issue B", BodyMD: "B"},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun(agy): %v", err)
	}
	var idA, idB int64
	for _, f := range d1.Findings {
		if f.NodeKey == "codex:full" {
			idA = f.ID
		} else {
			idB = f.ID
		}
	}

	// Pass 1 synthesis assigns B -> A and passes bogus extra FoundByNodes entry that must be ignored.
	res1, err := s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "synthesizer", SessionID: "s1",
		Clusters: []store.SynthesisClusterInput{
			{CanonicalFindingID: idA, DuplicateIDs: []int64{idB}, FoundByNodes: []string{"agy:infra-ops"}},
		},
	})
	if err != nil {
		t.Fatalf("ApplyReviewAuditSynthesis(1): %v", err)
	}
	byID := map[int64]store.ReviewFinding{}
	for _, f := range res1.Findings {
		byID[f.ID] = f
	}
	if !slices.Equal(byID[idA].FoundByNodes, []string{"agy:correctness-security", "codex:full"}) {
		t.Fatalf("found_by_nodes trusted model entry: %v", byID[idA].FoundByNodes)
	}

	// Failed synthesis must leave found_by_nodes and duplicate_of_id untouched.
	resFail, err := s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "synthesizer", FailedMessage: "synth timeout",
	})
	if err != nil {
		t.Fatalf("ApplyReviewAuditSynthesis(fail): %v", err)
	}
	byID = map[int64]store.ReviewFinding{}
	for _, f := range resFail.Findings {
		byID[f.ID] = f
	}
	if byID[idB].DuplicateOfID == nil || *byID[idB].DuplicateOfID != idA {
		t.Fatalf("failed synthesis wiped duplicate_of_id: %+v", byID[idB].DuplicateOfID)
	}
	if !slices.Equal(byID[idA].FoundByNodes, []string{"agy:correctness-security", "codex:full"}) {
		t.Fatalf("failed synthesis wiped found_by_nodes: %v", byID[idA].FoundByNodes)
	}

	// Pass 2 synthesis reverses A -> B; old B -> A link must be cleared (no 2-cycle).
	res2, err := s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "synthesizer", SessionID: "s2",
		Clusters: []store.SynthesisClusterInput{
			{CanonicalFindingID: idB, DuplicateIDs: []int64{idA}},
		},
	})
	if err != nil {
		t.Fatalf("ApplyReviewAuditSynthesis(reverse): %v", err)
	}
	byID = map[int64]store.ReviewFinding{}
	for _, f := range res2.Findings {
		byID[f.ID] = f
	}
	if byID[idB].DuplicateOfID != nil {
		t.Fatalf("stale duplicate_of_id left cycle on idB: %+v", byID[idB].DuplicateOfID)
	}
	if byID[idA].DuplicateOfID == nil || *byID[idA].DuplicateOfID != idB {
		t.Fatalf("expected idA duplicate_of_id=%d, got %+v", idB, byID[idA].DuplicateOfID)
	}

	// Repeated canonical entries merge instead of overwriting; empty clusters clear prior duplicate link.
	res3, err := s.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID: rev.ID, AuditID: auditID, NodeKey: "synthesizer", SessionID: "s3",
	})
	if err != nil {
		t.Fatalf("ApplyReviewAuditSynthesis(clear): %v", err)
	}
	for _, f := range res3.Findings {
		if f.DuplicateOfID != nil {
			t.Fatalf("expected duplicate_of_id cleared on disappearing cluster, got %+v", f)
		}
	}
}

func TestGetLatestAuditedRevisionBeforeIgnoresControlNodes(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{Project: "krakozhia", Title: "Gate base lookup", Branch: "feat/gate", BaseRef: "main"})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	for range 2 {
		if _, err := s.CreateReviewRevision(ctx, &store.CreateReviewRevisionInput{
			ReviewID: rev.ID,
			Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
		}); err != nil {
			t.Fatalf("CreateReviewRevision: %v", err)
		}
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "gate", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindGate, Status: store.AuditRunStatusCompleted},
			{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Status: store.AuditRunStatusQueued},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	if _, err := s.CancelReviewAudit(ctx, rev.ID, created.Detail.Audit.ID, "superseded"); err != nil {
		t.Fatalf("CancelReviewAudit: %v", err)
	}
	baseRev, err := s.GetLatestAuditedRevisionBefore(ctx, rev.ID, 2)
	if err != nil {
		t.Fatalf("GetLatestAuditedRevisionBefore: %v", err)
	}
	if baseRev != 0 {
		t.Fatalf("baseRev = %d, want 0 when only gate completed before cancellation", baseRev)
	}
}

func TestCompleteReviewAuditRunRawAnchorVerification(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{Project: "krakozhia", Title: "Raw anchors", Branch: "feat/anchors", BaseRef: "main"})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.CreateReviewRevision(ctx, &store.CreateReviewRevisionInput{
		ReviewID: rev.ID,
		Files: []store.ReviewFileInput{
			{Path: "added.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\nfunc a() {}\n"},
			{Path: "omitted.go", ChangeType: store.FileChangeModified, OmittedReason: "too_large"},
		},
	}); err != nil {
		t.Fatalf("CreateReviewRevision: %v", err)
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Status: store.AuditRunStatusRunning},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	detail, err := s.CompleteReviewAuditRun(ctx, &store.CompleteReviewAuditRunInput{
		ReviewID: rev.ID, AuditID: created.Detail.Audit.ID, NodeKey: "codex:full", Reviewer: store.ReviewerCodex, SummaryMD: "done",
		Findings: []store.ReviewFindingInput{
			{Severity: store.FindingSeverityHigh, FilePath: "added.go", Side: store.SideAfter, StartLine: 1, EndLine: 2, Title: "valid", BodyMD: "ok"},
			{Severity: store.FindingSeverityHigh, FilePath: "added.go", Side: store.SideAfter, StartLine: 1, EndLine: 99, Title: "oob", BodyMD: "bad"},
			{Severity: store.FindingSeverityHigh, FilePath: "added.go", Side: store.SideBefore, StartLine: 1, EndLine: 1, Title: "flipped_side", BodyMD: "bad"},
			{Severity: store.FindingSeverityHigh, FilePath: "../escape.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "bad_path", BodyMD: "bad"},
			{Severity: store.FindingSeverityHigh, FilePath: "omitted.go", Side: store.SideAfter, StartLine: 1, EndLine: 1, Title: "omitted", BodyMD: "bad"},
		},
	})
	if err != nil {
		t.Fatalf("CompleteReviewAuditRun: %v", err)
	}
	want := map[string]bool{
		"valid":        true,
		"oob":          false,
		"flipped_side": false,
		"bad_path":     false,
		"omitted":      false,
	}
	for _, f := range detail.Findings {
		if f.AnchorVerified == nil || *f.AnchorVerified != want[f.Title] {
			t.Fatalf("finding %q anchor_verified=%v, want %v", f.Title, f.AnchorVerified, want[f.Title])
		}
	}
}

func TestFinalizeReviewAuditPassKeepsReviewingWhileExecutionNodeActive(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{Project: "krakozhia", Title: "Active retry guard", Branch: "feat/retry", BaseRef: "main"})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}
	if _, err := s.CreateReviewRevision(ctx, &store.CreateReviewRevisionInput{
		ReviewID: rev.ID,
		Files:    []store.ReviewFileInput{{Path: "main.go", ChangeType: store.FileChangeAdded, AfterContent: "package main\n"}},
	}); err != nil {
		t.Fatalf("CreateReviewRevision: %v", err)
	}
	created, err := s.CreateReviewAudit(ctx, &store.CreateReviewAuditInput{
		ReviewID: rev.ID,
		Revision: 1,
		Mode:     store.AuditModeFull,
		InitialRuns: []store.AuditGraphRunSeed{
			{NodeKey: "codex:full", Reviewer: store.ReviewerCodex, NodeKind: store.AuditNodeKindReviewer, Status: store.AuditRunStatusCompleted},
			{NodeKey: "agy:correctness-security", Reviewer: store.ReviewerAgy, NodeKind: store.AuditNodeKindSpecialist, Status: store.AuditRunStatusRunning},
		},
	})
	if err != nil {
		t.Fatalf("CreateReviewAudit: %v", err)
	}
	fin, err := s.FinalizeReviewAuditPass(ctx, rev.ID, created.Detail.Audit.ID)
	if err != nil {
		t.Fatalf("FinalizeReviewAuditPass: %v", err)
	}
	if fin.Audit.Status != store.AuditStatusReviewing {
		t.Fatalf("status = %q, want reviewing while specialist is running", fin.Audit.Status)
	}
}
