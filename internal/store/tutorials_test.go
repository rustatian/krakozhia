package store_test

import (
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestTutorialLifecycleAndComments(t *testing.T) {
	s := openTestStore(t)
	ctx := t.Context()

	rev, err := s.CreateReview(ctx, &store.CreateReviewInput{
		Project: "rapira",
		Title:   "Add in-memory VFS",
		Branch:  "feat/app-vfs",
		BaseRef: "main",
		Files: []store.ReviewFileInput{
			{
				Path:         "crates/vfs.rs",
				ChangeType:   store.FileChangeAdded,
				Language:     "rust",
				AddedLines:   4,
				AfterContent: "pub fn lookup() {}\npub fn open() {}\npub fn stat() {}\npub fn read() {}\n",
			},
		},
	})
	if err != nil {
		t.Fatalf("CreateReview: %v", err)
	}

	// Review is still draft until notes are saved; requesting tutorial must fail with ErrConflict.
	if _, err := s.RequestTutorialFromReview(ctx, rev.ID, "focus on lookup"); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("RequestTutorialFromReview before ready: got %v, want ErrConflict", err)
	}

	if _, err := s.SaveReviewNotes(ctx, &store.SaveReviewNotesInput{
		ReviewID:     rev.ID,
		SummaryMD:    "VFS summary",
		ReadingOrder: []string{"crates/vfs.rs"},
		WhyNotes: []store.ReviewWhyNoteInput{
			{FilePath: "crates/vfs.rs", Side: store.SideAfter, StartLine: 1, EndLine: 4, Category: "architecture", BodyMD: "Core VFS entrypoints."},
		},
	}); err != nil {
		t.Fatalf("SaveReviewNotes: %v", err)
	}

	tut, err := s.RequestTutorialFromReview(ctx, rev.ID, "focus on lookup fast path")
	if err != nil {
		t.Fatalf("RequestTutorialFromReview: %v", err)
	}
	if tut.Status != store.TutorialStatusRequested {
		t.Fatalf("status = %q, want %q", tut.Status, store.TutorialStatusRequested)
	}

	// Claim and verify second worker cannot steal live lease.
	claimedTut, claimed, err := s.ClaimTutorial(ctx, tut.ID, "worker-a", 5*time.Minute)
	if err != nil || !claimed || claimedTut.WorkerID != "worker-a" {
		t.Fatalf("ClaimTutorial worker-a: tut=%+v claimed=%v err=%v", claimedTut, claimed, err)
	}
	if _, secondClaimed, err := s.ClaimTutorial(ctx, tut.ID, "worker-b", 5*time.Minute); err != nil || secondClaimed {
		t.Fatalf("second ClaimTutorial: claimed=%v err=%v", secondClaimed, err)
	}

	if err := s.HeartbeatTutorial(ctx, tut.ID, "worker-a", claimedTut.ClaimToken, "building steps", "conv_123"); err != nil {
		t.Fatalf("HeartbeatTutorial: %v", err)
	}
	if err := s.HeartbeatTutorial(ctx, tut.ID, "worker-b", claimedTut.ClaimToken, "wrong worker", ""); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("HeartbeatTutorial wrong worker: got %v, want ErrConflict", err)
	}

	manifests, err := s.ReplaceTutorialSteps(ctx, tut.ID, claimedTut.ClaimToken, []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Project setup",
			CommitSHA: "aaa111",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "Cargo.toml",
					ChangeType:   store.FileChangeAdded,
					Language:     "toml",
					AddedLines:   2,
					AfterContent: "[package]\nname = \"mini-vfs\"\n",
				},
			},
		},
		{
			StepIndex: 1,
			Title:     "VFS lookup",
			CommitSHA: "bbb222",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "src/vfs.rs",
					ChangeType:   store.FileChangeAdded,
					Language:     "rust",
					AddedLines:   3,
					AfterContent: "pub fn lookup(path: &str) -> bool {\n    path.starts_with(\"/app\")\n}\n",
					UnifiedDiff:  "@@ -0,0 +1,3 @@\n+pub fn lookup(path: &str) -> bool {\n+    path.starts_with(\"/app\")\n+}\n",
				},
			},
		},
	})
	if err != nil {
		t.Fatalf("ReplaceTutorialSteps: %v", err)
	}
	if len(manifests) != 2 || manifests[1].Files[0].LineCount != 3 {
		t.Fatalf("unexpected manifests: %+v", manifests)
	}

	res, err := s.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: tut.ID,
		ClaimToken: claimedTut.ClaimToken,
		Title:      "Build Mini VFS",
		Subtitle:   "Standalone /app VFS",
		Language:   "rust",
		OverviewMD: "Implements a small in-memory VFS.",
		Scope: &store.TutorialScope{
			Included: []store.TutorialScopeItem{
				{Title: "Lookup", Summary: "Fast prefix lookup", Files: []string{"src/vfs.rs"}},
			},
			Omitted: []store.TutorialOmittedItem{
				{Title: "OPcache hooks", Reason: "Production C ABI hooks", ReviewFilePath: "crates/vfs.rs", ReviewStartLine: 1, ReviewEndLine: 2, Snippet: "pub fn lookup() {}"},
			},
		},
		Sources: []store.TutorialSourceGroup{
			{
				Group: "Rust",
				Links: []store.TutorialSourceLink{{Title: "OnceLock", URL: "https://doc.rust-lang.org/std/sync/struct.OnceLock.html"}},
			},
		},
		Steps: []store.SaveTutorialNotesStepInput{
			{
				StepIndex: 0,
				Title:     "Step 0: Init",
				SummaryMD: "Create manifest.",
				Visuals: []store.TutorialVisual{
					{
						Kind:  store.TutorialVisualKindComparison,
						Title: "Packaging tradeoffs",
						Cards: []store.TutorialComparisonCard{
							{Title: "In-memory", Tone: "green", Summary: "Zero disk writes", Points: []string{"Fast startup"}},
						},
					},
				},
				Sections: []store.TutorialSection{
					{ID: "0.1", Title: "Cargo.toml", FilePath: "Cargo.toml", StartLine: 1, EndLine: 2, IntroMD: "Init crate.", Command: "cargo check"},
				},
				Checks: []store.TutorialCheck{{Command: "cargo check", Passed: true, OutputExcerpt: "Finished"}},
			},
			{
				StepIndex: 1,
				Title:     "Step 1: Lookup",
				SummaryMD: "Resolve /app prefix.",
				Sections: []store.TutorialSection{
					{
						ID:        "1.1",
						Title:     "Prefix check",
						FilePath:  "src/vfs.rs",
						StartLine: 1,
						EndLine:   3,
						AfterMD:   "Only handles `/app`.",
						HintMD:    "Use `starts_with`.",
						Callouts:  []store.TutorialCallout{{Kind: store.TutorialCalloutKindBreaksIfSkipped, Title: "Host leak", BodyMD: "Reads host disk."}},
					},
				},
			},
		},
		Notes: []store.TutorialNoteInput{
			{StepIndex: 1, FilePath: "src/vfs.rs", StartLine: 2, EndLine: 2, Category: store.TutorialNoteCategoryInvariant, BodyMD: "Mount prefix must match."},
		},
	})
	if err != nil {
		t.Fatalf("SaveTutorialNotes: %v", err)
	}
	if res.Status != store.TutorialStatusReady || res.StepCount != 2 || res.SectionCount != 2 || res.NoteCount != 1 {
		t.Fatalf("unexpected SaveTutorialNotesResult: %+v", res)
	}

	// Step completion toggle and lazy step file retrieval (must include unified_diff).
	stepFiles, stepStatus, err := s.GetTutorialStepFiles(ctx, tut.ID, 1)
	if err != nil || stepStatus != store.TutorialStatusReady || len(stepFiles) != 1 || stepFiles[0].UnifiedDiff == "" {
		t.Fatalf("GetTutorialStepFiles = (len=%d, status=%q, err=%v)", len(stepFiles), stepStatus, err)
	}
	step1, err := s.SetTutorialStepCompleted(ctx, tut.ID, 1, true)
	if err != nil || !step1.Completed {
		t.Fatalf("SetTutorialStepCompleted: step=%+v err=%v", step1, err)
	}

	// Inline file question + agent reply + resolve.
	q, err := s.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID: tut.ID,
		StepIndex:  1,
		FilePath:   "src/vfs.rs",
		Side:       store.TutorialCommentSideFile,
		StartLine:  1,
		EndLine:    2,
		Author:     store.CommentAuthorHuman,
		Body:       "Why check /app here?",
	})
	if err != nil {
		t.Fatalf("AddTutorialComment: %v", err)
	}
	if q.CodeSnippet == "" || q.Status != store.CommentStatusOpen {
		t.Fatalf("unexpected root question: %+v", q)
	}

	openAfter, err := s.ListOpenHumanTutorialCommentsAfter(ctx, 0)
	if err != nil || len(openAfter) != 1 || openAfter[0].ID != q.ID {
		t.Fatalf("ListOpenHumanTutorialCommentsAfter: %+v, err=%v", openAfter, err)
	}

	reply, err := s.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID: tut.ID,
		ParentID:   &q.ID,
		Author:     store.CommentAuthorAgent,
		Body:       "It isolates host paths.",
		References: []store.ReviewCodeReference{{FilePath: "crates/vfs.rs", Symbol: "lookup", StartLine: 1, Snippet: "pub fn lookup() {}"}},
	})
	if err != nil {
		t.Fatalf("AddTutorialComment reply: %v", err)
	}
	// Nested reply beyond 1 level must fail.
	if _, err := s.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
		TutorialID: tut.ID,
		ParentID:   &reply.ID,
		Author:     store.CommentAuthorHuman,
		Body:       "Nested",
	}); !errors.Is(err, store.ErrInvalidInput) {
		t.Fatalf("nested reply: got %v, want ErrInvalidInput", err)
	}

	if _, err := s.UpdateTutorialCommentStatus(ctx, tut.ID, q.ID, store.CommentStatusResolved); err != nil {
		t.Fatalf("UpdateTutorialCommentStatus: %v", err)
	}

	// Deleted lines on modified and deleted files must preserve side and quote before_content.
	sideTut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "krakozhia",
		Title:   "Comment Sides",
	})
	if err != nil {
		t.Fatalf("CreateTutorial sideTut: %v", err)
	}
	if _, err := s.ReplaceTutorialSteps(ctx, sideTut.ID, "", []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Remove dead code",
			CommitSHA: "ccc333",
			Files: []store.TutorialStepFileInput{
				{
					Path:          "main.go",
					ChangeType:    store.FileChangeModified,
					Language:      "go",
					BeforeContent: "func run() {}\nfunc cleanup() {}\nfunc tail() {}\n",
					AfterContent:  "func cleanup() {}\n",
				},
				{
					Path:          "legacy.go",
					ChangeType:    store.FileChangeDeleted,
					Language:      "go",
					BeforeContent: "package legacy\n",
				},
			},
		},
	}); err != nil {
		t.Fatalf("ReplaceTutorialSteps sideTut: %v", err)
	}
	sideCases := []struct {
		name      string
		filePath  string
		side      string
		startLine int
		endLine   int
		wantQuote string
	}{
		{
			name:      "removed_first_line_on_modified_file",
			filePath:  "main.go",
			side:      store.TutorialCommentSideBefore,
			startLine: 1,
			endLine:   1,
			wantQuote: "func run() {}",
		},
		{
			name:      "removed_last_line_past_after_bounds",
			filePath:  "main.go",
			side:      store.TutorialCommentSideBefore,
			startLine: 3,
			endLine:   3,
			wantQuote: "func tail() {}",
		},
		{
			name:      "after_side_on_modified_file",
			filePath:  "main.go",
			side:      store.TutorialCommentSideAfter,
			startLine: 1,
			endLine:   1,
			wantQuote: "func cleanup() {}",
		},
		{
			name:      "deleted_file_before_side",
			filePath:  "legacy.go",
			side:      store.TutorialCommentSideBefore,
			startLine: 1,
			endLine:   1,
			wantQuote: "package legacy",
		},
	}
	for _, tc := range sideCases {
		t.Run(tc.name, func(t *testing.T) {
			got, err := s.AddTutorialComment(ctx, &store.AddTutorialCommentInput{
				TutorialID: sideTut.ID,
				StepIndex:  0,
				FilePath:   tc.filePath,
				Side:       tc.side,
				StartLine:  tc.startLine,
				EndLine:    tc.endLine,
				Author:     store.CommentAuthorHuman,
				Body:       "Question on " + tc.name,
			})
			if err != nil {
				t.Fatalf("AddTutorialComment(%s): %v", tc.name, err)
			}
			if got.Side != tc.side || strings.TrimSpace(got.CodeSnippet) != tc.wantQuote {
				t.Fatalf("got side=%q snippet=%q, want side=%q snippet=%q", got.Side, got.CodeSnippet, tc.side, tc.wantQuote)
			}
		})
	}

	detail, err := s.GetTutorial(ctx, tut.ID)
	if err != nil {
		t.Fatalf("GetTutorial: %v", err)
	}
	if detail.Tutorial.SourceConversationID != "conv_123" || len(detail.Steps) != 2 || len(detail.Files) != 2 || len(detail.Notes) != 1 || len(detail.Comments) != 1 {
		t.Fatalf("unexpected detail: %+v", detail)
	}
	if len(detail.Comments[0].Replies) != 1 || detail.Comments[0].Root.Status != store.CommentStatusResolved {
		t.Fatalf("unexpected comment thread: %+v", detail.Comments[0])
	}

	// Retry is forbidden on ready tutorial; cancel is forbidden on ready tutorial.
	if _, err := s.RetryTutorial(ctx, tut.ID); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("RetryTutorial on ready: got %v, want ErrConflict", err)
	}
	if _, err := s.CancelTutorial(ctx, tut.ID); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("CancelTutorial on ready: got %v, want ErrConflict", err)
	}

	// Repeating an identical step upload on a ready tutorial must be a no-op preserving notes, sections, and completion.
	origSteps := []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Project setup",
			CommitSHA: "aaa111",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "Cargo.toml",
					ChangeType:   store.FileChangeAdded,
					Language:     "toml",
					AddedLines:   2,
					AfterContent: "[package]\nname = \"mini-vfs\"\n",
				},
			},
		},
		{
			StepIndex: 1,
			Title:     "VFS lookup",
			CommitSHA: "bbb222",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "src/vfs.rs",
					ChangeType:   store.FileChangeAdded,
					Language:     "rust",
					AddedLines:   3,
					AfterContent: "pub fn lookup(path: &str) -> bool {\n    path.starts_with(\"/app\")\n}\n",
					UnifiedDiff:  "@@ -0,0 +1,3 @@\n+pub fn lookup(path: &str) -> bool {\n+    path.starts_with(\"/app\")\n+}\n",
				},
			},
		},
	}
	retryManifests, err := s.ReplaceTutorialSteps(ctx, tut.ID, claimedTut.ClaimToken, origSteps)
	if err != nil {
		t.Fatalf("identical ReplaceTutorialSteps retry: %v", err)
	}
	if len(retryManifests) != 2 {
		t.Fatalf("retry manifests count = %d, want 2", len(retryManifests))
	}
	afterRetry, err := s.GetTutorial(ctx, tut.ID)
	if err != nil {
		t.Fatalf("GetTutorial after identical retry: %v", err)
	}
	if !afterRetry.Steps[1].Completed || len(afterRetry.Notes) != 1 || len(afterRetry.Steps[0].Sections) == 0 {
		t.Fatalf("identical retry erased progress or notes: steps=%+v notes=%d", afterRetry.Steps, len(afterRetry.Notes))
	}

	// Replacing a ready tutorial with changed steps must be rejected with ErrConflict without erasing state.
	changedSteps := []store.TutorialStepUploadInput{
		{
			StepIndex: 0,
			Title:     "Changed step",
			CommitSHA: "ddd444",
			Files: []store.TutorialStepFileInput{
				{
					Path:         "Cargo.toml",
					ChangeType:   store.FileChangeAdded,
					Language:     "toml",
					AddedLines:   2,
					AfterContent: "[package]\nname = \"changed\"\n",
				},
			},
		},
	}
	if _, err := s.ReplaceTutorialSteps(ctx, tut.ID, claimedTut.ClaimToken, changedSteps); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("changed ReplaceTutorialSteps on ready: got %v, want ErrConflict", err)
	}
	afterRejected, err := s.GetTutorial(ctx, tut.ID)
	if err != nil {
		t.Fatalf("GetTutorial after rejected replace: %v", err)
	}
	if !afterRejected.Steps[1].Completed || len(afterRejected.Notes) != 1 || len(afterRejected.Steps) != 2 {
		t.Fatalf("rejected replace mutated ready tutorial: steps=%+v notes=%d", afterRejected.Steps, len(afterRejected.Notes))
	}

	// Standalone tutorial -> fail -> retry -> cancel -> delete.
	standalone, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "rapira",
		Title:   "Standalone test",
	})
	if err != nil {
		t.Fatalf("CreateTutorial standalone: %v", err)
	}
	standaloneClaim, ok, err := s.ClaimTutorial(ctx, standalone.ID, "worker-a", time.Minute)
	if err != nil || !ok {
		t.Fatalf("ClaimTutorial standalone: ok=%v err=%v", ok, err)
	}
	if _, err := s.UpdateTutorialStatus(ctx, &store.UpdateTutorialStatusInput{
		TutorialID:    standalone.ID,
		Status:        store.TutorialStatusFailed,
		StatusMessage: "failed",
		ErrorMessage:  "compile error",
		ClaimToken:    standaloneClaim.ClaimToken,
	}); err != nil {
		t.Fatalf("UpdateTutorialStatus failed: %v", err)
	}
	retried, err := s.RetryTutorial(ctx, standalone.ID)
	if err != nil || retried.Status != store.TutorialStatusRequested || retried.ErrorMessage != "" {
		t.Fatalf("RetryTutorial: %+v err=%v", retried, err)
	}
	cancelled, err := s.CancelTutorial(ctx, standalone.ID)
	if err != nil || cancelled.Status != store.TutorialStatusCancelled {
		t.Fatalf("CancelTutorial: %+v err=%v", cancelled, err)
	}
	if err := s.DeleteTutorial(ctx, standalone.ID); err != nil {
		t.Fatalf("DeleteTutorial: %v", err)
	}

	// Mark generating tutorial stale and verify worker B takeover + claim token fencing.
	staleTut, err := s.CreateTutorial(ctx, &store.CreateTutorialInput{
		Project: "krakozhia",
		Title:   "Lease Takeover",
	})
	if err != nil {
		t.Fatalf("CreateTutorial staleTut: %v", err)
	}
	claimA, ok, err := s.ClaimTutorial(ctx, staleTut.ID, "worker-a", time.Minute)
	if err != nil || !ok || claimA.ClaimToken == "" {
		t.Fatalf("ClaimTutorial A: tut=%+v ok=%v err=%v", claimA, ok, err)
	}
	if err := s.Exec(ctx, `UPDATE tutorials SET heartbeat_at = NOW() - INTERVAL '90 seconds' WHERE id = $1`, staleTut.ID); err != nil {
		t.Fatalf("age heartbeat_at: %v", err)
	}
	pending5m, err := s.ListPendingTutorials(ctx, 5*time.Minute)
	if err != nil {
		t.Fatalf("ListPendingTutorials 5m: %v", err)
	}
	if slices.ContainsFunc(pending5m, func(p store.Tutorial) bool { return p.ID == staleTut.ID }) {
		t.Fatalf("90s-old lease should not appear under 5m stale threshold")
	}
	pending60s, err := s.ListPendingTutorials(ctx, time.Minute)
	if err != nil {
		t.Fatalf("ListPendingTutorials 60s: %v", err)
	}
	if !slices.ContainsFunc(pending60s, func(p store.Tutorial) bool { return p.ID == staleTut.ID }) {
		t.Fatalf("expected 90s-old lease under 60s stale threshold, got %+v", pending60s)
	}

	claimB, ok, err := s.ClaimTutorial(ctx, staleTut.ID, "worker-b", time.Minute)
	if err != nil || !ok || claimB.ClaimToken == "" || claimB.ClaimToken == claimA.ClaimToken {
		t.Fatalf("ClaimTutorial B takeover: tut=%+v ok=%v err=%v (tokenA=%q)", claimB, ok, err, claimA.ClaimToken)
	}
	if err := s.HeartbeatTutorial(ctx, staleTut.ID, "worker-a", claimA.ClaimToken, "late hb", ""); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale HeartbeatTutorial A: got %v, want ErrConflict", err)
	}
	if err := s.HeartbeatTutorial(ctx, staleTut.ID, "worker-b", "", "empty token hb", ""); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("empty-token HeartbeatTutorial B: got %v, want ErrConflict", err)
	}
	if _, err := s.UpdateTutorialStatus(ctx, &store.UpdateTutorialStatusInput{
		TutorialID:           staleTut.ID,
		Status:               store.TutorialStatusFailed,
		ErrorMessage:         "late failure from A",
		SourceConversationID: "conv-a",
		ClaimToken:           claimA.ClaimToken,
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale UpdateTutorialStatus A: got %v, want ErrConflict", err)
	}
	if _, err := s.UpdateTutorialStatus(ctx, &store.UpdateTutorialStatusInput{
		TutorialID:   staleTut.ID,
		Status:       store.TutorialStatusFailed,
		ErrorMessage: "empty token failure",
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("empty-token UpdateTutorialStatus: got %v, want ErrConflict", err)
	}
	if _, err := s.ReplaceTutorialSteps(ctx, staleTut.ID, claimA.ClaimToken, []store.TutorialStepUploadInput{
		{StepIndex: 0, Title: "Stale step", Files: []store.TutorialStepFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}}},
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale ReplaceTutorialSteps A: got %v, want ErrConflict", err)
	}
	if _, err := s.ReplaceTutorialSteps(ctx, staleTut.ID, "", []store.TutorialStepUploadInput{
		{StepIndex: 0, Title: "Empty token step", Files: []store.TutorialStepFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}}},
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("empty-token ReplaceTutorialSteps: got %v, want ErrConflict", err)
	}
	if _, err := s.ReplaceTutorialSteps(ctx, staleTut.ID, claimB.ClaimToken, []store.TutorialStepUploadInput{
		{StepIndex: 0, Title: "Worker B step", Files: []store.TutorialStepFileInput{{Path: "a.go", ChangeType: store.FileChangeAdded, AfterContent: "package a\n"}}},
	}); err != nil {
		t.Fatalf("worker B ReplaceTutorialSteps: %v", err)
	}
	if _, err := s.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: staleTut.ID,
		ClaimToken: claimA.ClaimToken,
		OverviewMD: "Stale publish from A",
		Steps:      []store.SaveTutorialNotesStepInput{{StepIndex: 0, Title: "Step 0"}},
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("stale SaveTutorialNotes A: got %v, want ErrConflict", err)
	}
	if _, err := s.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: staleTut.ID,
		OverviewMD: "Empty-token publish",
		Steps:      []store.SaveTutorialNotesStepInput{{StepIndex: 0, Title: "Step 0"}},
	}); !errors.Is(err, store.ErrConflict) {
		t.Fatalf("empty-token SaveTutorialNotes: got %v, want ErrConflict", err)
	}
	afterStale, err := s.GetTutorial(ctx, staleTut.ID)
	if err != nil {
		t.Fatalf("GetTutorial after stale writes: %v", err)
	}
	if afterStale.Tutorial.Status != store.TutorialStatusGenerating || afterStale.Tutorial.WorkerID != "worker-b" || afterStale.Tutorial.SourceConversationID != "" {
		t.Fatalf("stale worker A mutated tutorial owned by B: %+v", afterStale.Tutorial)
	}
	if _, err := s.SaveTutorialNotes(ctx, &store.SaveTutorialNotesInput{
		TutorialID: staleTut.ID,
		ClaimToken: claimB.ClaimToken,
		OverviewMD: "Winning publish from B",
		Steps:      []store.SaveTutorialNotesStepInput{{StepIndex: 0, Title: "Step 0"}},
	}); err != nil {
		t.Fatalf("worker B SaveTutorialNotes: %v", err)
	}
}
