package reviewwf

import (
	"context"
	"slices"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	commonpb "go.temporal.io/api/common/v1"
	enumspb "go.temporal.io/api/enums/v1"
	historypb "go.temporal.io/api/history/v1"
	taskqueuepb "go.temporal.io/api/taskqueue/v1"
	"go.temporal.io/sdk/activity"
	"go.temporal.io/sdk/converter"
	"go.temporal.io/sdk/temporal"
	"go.temporal.io/sdk/testsuite"
	"go.temporal.io/sdk/worker"
)

func TestValidateAuditPlanAndDeterministicFallback(t *testing.T) {
	t.Parallel()

	gate := &AuditGateResult{
		NonDocFiles:  6,
		ChangedLines: 240,
		Bundles: []AuditBundleSummary{
			{ID: "B1", Name: "internal/store", Files: []string{"internal/store/a.go"}},
			{ID: "B2", Name: "k8s", Files: []string{"k8s/deploy.yaml"}},
		},
		CandidateSkills: []AuditSkillCandidate{
			{Name: "code-security", Lenses: []string{LensCorrectnessSecurity, "codex"}},
			{Name: "use-modern-go", Lenses: []string{LensStandardsSimplification, "codex"}},
			{Name: "kubernetes-skill", Lenses: []string{LensInfraOps, LensCorrectnessSecurity, "codex"}},
		},
		TouchedPaths: []string{"internal/store/a.go", "k8s/deploy.yaml"},
		Languages:    []string{"go", "yaml"},
	}

	raw := &AuditPlan{
		Summary: "Check store and k8s changes",
		Selected: []PlannedLens{
			{
				Lens:           LensCorrectnessSecurity,
				Model:          "gpt-6.3-astra", // overridden to fixed specialist model helium-xhigh
				FocusBullets:   []string{"Check SQL injection", "Check PSS", "b3", "b4", "b5", "b6", "b7"},
				TargetBundles:  []string{"b1", "B99", "B1"},
				AssignedSkills: []string{"code-security", "use-modern-go", "nonexistent"},
			},
			{
				Lens:           "invented-lens",
				Model:          ModelGeminiHeliumXHigh,
				TargetBundles:  []string{"B1"},
				AssignedSkills: []string{"code-security"},
			},
			{
				Lens:  LensCorrectnessSecurity, // duplicate
				Model: ModelGeminiHeliumXHigh,
			},
			{
				Lens:           LensInfraOps,
				Model:          ModelGeminiHeliumMedium,
				TargetBundles:  []string{"B2"},
				AssignedSkills: []string{"kubernetes-skill"},
			},
		},
		Skipped: []SkippedLens{
			{Lens: LensTestsVerification, Reason: "no test files touched"},
		},
	}

	got, err := ValidateAuditPlan(raw, gate)
	if err != nil {
		t.Fatalf("ValidateAuditPlan: %v", err)
	}
	if len(got.Selected) != 2 {
		t.Fatalf("expected 2 selected lenses, got %+v", got.Selected)
	}
	sec := got.Selected[0]
	if sec.Model != ModelGeminiHeliumXHigh || sec.ReasoningEffort != EffortXHigh {
		t.Fatalf("unexpected sanitized model/effort: %+v", sec)
	}
	infra := got.Selected[1]
	if infra.Model != ModelGeminiHeliumXHigh || infra.ReasoningEffort != EffortXHigh {
		t.Fatalf("unexpected infra model/effort: %+v", infra)
	}
	if len(sec.FocusBullets) != MaxFocusBulletsPerLens {
		t.Fatalf("expected %d focus bullets, got %d", MaxFocusBulletsPerLens, len(sec.FocusBullets))
	}
	if !slices.Equal(sec.TargetBundles, []string{"B1"}) {
		t.Fatalf("TargetBundles = %v, want [B1]", sec.TargetBundles)
	}
	if !slices.Equal(sec.AssignedSkills, []string{"code-security"}) {
		t.Fatalf("AssignedSkills = %v, want [code-security]", sec.AssignedSkills)
	}
	if len(got.Skipped) != 3 {
		t.Fatalf("expected 3 skipped lenses, got %+v", got.Skipped)
	}
	secSpec := SpecialistNodeSpec(&sec)
	if secSpec.NodeKey != "agy:correctness-security" ||
		secSpec.Reviewer != ReviewerAgy ||
		secSpec.Lens != LensCorrectnessSecurity ||
		secSpec.Label != "Correctness & Security" ||
		secSpec.Model != ModelGeminiHeliumXHigh ||
		secSpec.ReasoningEffort != EffortXHigh ||
		secSpec.FocusMD != FormatFocusMD(sec.FocusBullets) ||
		!slices.Equal(secSpec.TargetBundles, []string{"B1"}) ||
		!slices.Equal(secSpec.AssignedSkills, []string{"code-security"}) {
		t.Fatalf("unexpected SpecialistNodeSpec(sec): %+v", secSpec)
	}

	// Docs-only gate rejects tests-verification and performance-systems.
	docsGate := &AuditGateResult{DocsOnly: true, TouchedPaths: []string{"README.md"}}
	if _, err := ValidateAuditPlan(&AuditPlan{
		Selected: []PlannedLens{{Lens: LensTestsVerification}, {Lens: LensPerformanceSystems}},
	}, docsGate); err == nil {
		t.Fatal("expected error when docs-only plan only selects disallowed lenses")
	}

	fb := BuildDeterministicFallbackPlan(gate, "planner timeout")
	if !fb.PlannerUsedFallback || len(fb.Selected) != 4 {
		t.Fatalf("unexpected fallback plan: %+v", fb)
	}
	for i := range fb.Selected {
		spec := SpecialistNodeSpec(&fb.Selected[i])
		if spec.NodeKey == "" || spec.Label == "" || spec.Model != ModelGeminiHeliumXHigh || spec.ReasoningEffort != EffortXHigh {
			t.Fatalf("unexpected fallback SpecialistNodeSpec(%d): %+v", i, spec)
		}
	}
	edges := BuildGraphEdges(false, true, true, fb.Selected, fb.Skipped)
	if len(edges) == 0 {
		t.Fatal("expected non-empty graph edges")
	}
	codexOnlyEdges := BuildGraphEdges(false, true, false, nil, nil)
	for _, e := range codexOnlyEdges {
		if e.FromNode == NodeKeyPlanner || e.ToNode == NodeKeyPlanner || e.ToNode == NodeKeyAgyGeneral {
			t.Fatalf("unexpected agy edge in codex-only graph: %+v", e)
		}
	}
	if !isPerfSystemsPath("store/review.go") || !isPerfSystemsPath("migrations/001.sql") {
		t.Fatal("expected top-level store/ and migrations/ paths to match isPerfSystemsPath")
	}
}

func TestLensSlugAndQueueRouting(t *testing.T) {
	t.Parallel()

	cases := []struct {
		nodeKey  string
		wantLens string
		wantQ    Reviewer
	}{
		{nodeKey: NodeKeyCodexFull, wantLens: "codex", wantQ: ReviewerCodex},
		{nodeKey: "agy:correctness-security", wantLens: LensCorrectnessSecurity, wantQ: ReviewerAgy},
		{nodeKey: NodeKeyAgyGeneral, wantLens: "", wantQ: ReviewerAgy},
		{nodeKey: NodeKeyPlanner, wantLens: "", wantQ: ReviewerAgy},
		{nodeKey: NodeKeySynthesizer, wantLens: "", wantQ: ReviewerAgy},
	}
	for _, tc := range cases {
		if got := LensSlugForNodeKey(tc.nodeKey); got != tc.wantLens {
			t.Fatalf("LensSlugForNodeKey(%q) = %q, want %q", tc.nodeKey, got, tc.wantLens)
		}
		if got := NodeQueueReviewer(tc.nodeKey, ""); got != tc.wantQ {
			t.Fatalf("NodeQueueReviewer(%q) = %q, want %q", tc.nodeKey, got, tc.wantQ)
		}
	}
}

func TestReviewAuditWorkflowStandardGraphAndSynthesizer(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu             sync.Mutex
		ranNodes       []string
		ranInputs      = make(map[string]ReviewerTaskInput)
		synthCalled    bool
		skipCalled     bool
		appliedPlan    ApplyAuditPlanInput
		appliedSynth   ApplyAuditSynthesisInput
		followupInputs []FollowupTaskInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{
			NonDocFiles:  5,
			ChangedLines: 200,
			Bundles:      []AuditBundleSummary{{ID: "B1", Name: "internal/store", Files: []string{"internal/store/a.go"}}},
			TouchedPaths: []string{"internal/store/a.go"},
			Languages:    []string{"go"},
		}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})

	env.RegisterActivityWithOptions(func(_ context.Context, in PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		if in.Model != ModelGeminiNeonHigh {
			return PlanAuditTaskResult{}, temporal.NewNonRetryableApplicationError("wrong planner model", ErrTypeInvalidInput, nil)
		}
		return PlanAuditTaskResult{
			SessionID: "planner-sess-1",
			Plan: AuditPlan{
				Selected: []PlannedLens{
					{Lens: LensCorrectnessSecurity, TargetBundles: []string{"B1"}},
					{Lens: LensStandardsSimplification, TargetBundles: []string{"B1"}},
				},
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in ApplyAuditPlanInput) error {
		mu.Lock()
		appliedPlan = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranNodes = append(ranNodes, in.NodeKey)
		ranInputs[in.NodeKey] = in
		mu.Unlock()
		return ReviewerTaskResult{
			Reviewer:  in.Reviewer,
			NodeKey:   in.NodeKey,
			SessionID: in.NodeKey + "-sess",
		}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 2, VerifiedCount: 2}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})

	env.RegisterActivityWithOptions(func(_ context.Context, _ SynthesizeAuditTaskInput) (SynthesizeAuditResult, error) {
		mu.Lock()
		synthCalled = true
		mu.Unlock()
		return SynthesizeAuditResult{
			SessionID: "synth-sess",
			SummaryMD: "Clustered duplicate.",
			Clusters:  []SynthesisCluster{{CanonicalFindingID: 1, DuplicateIDs: []int64{2}}},
		}, nil
	}, activity.RegisterOptions{Name: ActivitySynthesizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in ApplyAuditSynthesisInput) error {
		mu.Lock()
		appliedSynth = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditSynthesis})

	env.RegisterActivityWithOptions(func(_ context.Context, _ SkipSynthesizerInput) error {
		mu.Lock()
		skipCalled = true
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})

	env.RegisterActivityWithOptions(func(_ context.Context, in FollowupTaskInput) (FollowupTaskResult, error) {
		mu.Lock()
		followupInputs = append(followupInputs, in)
		mu.Unlock()
		return FollowupTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: in.SessionID}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewerFollowup})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ CancelAuditInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityCancelAudit})

	followCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateFollowupRequest, "followup-sec", followCB, FollowupRequest{
			FindingID: 10,
			Reviewer:  ReviewerAgy,
			NodeKey:   "agy:correctness-security",
			Author:    FollowupAuthorHuman,
			MessageID: 20,
		})
	}, time.Second)
	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "approved"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_graph1",
		ReviewID:    "rev_graph1",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.NodeSessions["agy:correctness-security"] != "agy:correctness-security-sess" ||
		out.NodeSessions["agy:standards-simplification"] != "agy:standards-simplification-sess" ||
		out.NodeSessions[NodeKeyCodexFull] != "codex:full-sess" {
		t.Fatalf("unexpected NodeSessions: %+v", out.NodeSessions)
	}
	if acc, rejErr, comp, compErr := followCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("followup update failed: acc=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	mu.Lock()
	defer mu.Unlock()
	if !synthCalled || skipCalled || len(appliedSynth.Result.Clusters) != 1 {
		t.Fatalf("synthCalled=%v skipCalled=%v appliedSynth=%+v", synthCalled, skipCalled, appliedSynth)
	}
	if len(appliedPlan.Plan.Selected) != 2 || appliedPlan.PlannerSessionID != "planner-sess-1" {
		t.Fatalf("unexpected appliedPlan: %+v", appliedPlan)
	}
	if len(ranNodes) != 3 {
		t.Fatalf("expected 3 executed reviewer nodes, got %v", ranNodes)
	}
	wantInputs := []struct {
		nodeKey string
		lens    string
		model   string
		effort  string
	}{
		{nodeKey: "agy:correctness-security", lens: LensCorrectnessSecurity, model: ModelGeminiHeliumXHigh, effort: EffortXHigh},
		{nodeKey: "agy:standards-simplification", lens: LensStandardsSimplification, model: ModelGeminiHeliumXHigh, effort: EffortXHigh},
		{nodeKey: NodeKeyCodexFull, lens: string(ReviewerCodex), model: ModelCodexAstra, effort: EffortUltra},
	}
	for _, want := range wantInputs {
		in, ok := ranInputs[want.nodeKey]
		if !ok {
			t.Fatalf("missing ReviewerTaskInput for %s in %+v", want.nodeKey, ranInputs)
		}
		if in.Lens != want.lens || in.Model != want.model || in.ReasoningEffort != want.effort {
			t.Fatalf("%s input = {lens:%q model:%q effort:%q}, want {lens:%q model:%q effort:%q}",
				want.nodeKey, in.Lens, in.Model, in.ReasoningEffort, want.lens, want.model, want.effort)
		}
	}
	if len(followupInputs) != 1 || followupInputs[0].SessionID != "agy:correctness-security-sess" || followupInputs[0].Lens != LensCorrectnessSecurity {
		t.Fatalf("followup did not resume specialist session: %+v", followupInputs)
	}
}

func TestReviewAuditWorkflowTinyDiffSkipsPlannerAndEmptySynthesizer(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu            sync.Mutex
		plannerCalled bool
		synthCalled   bool
		skipReason    string
		ranNodes      []string
		agyInput      ReviewerTaskInput
	)

	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{NonDocFiles: 1, ChangedLines: 12, TinyDiff: true}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})

	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		mu.Lock()
		plannerCalled = true
		mu.Unlock()
		return PlanAuditTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranNodes = append(ranNodes, in.NodeKey)
		if in.NodeKey == NodeKeyAgyGeneral {
			agyInput = in
		}
		mu.Unlock()
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: in.NodeKey + "-s"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 0}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})

	env.RegisterActivityWithOptions(func(_ context.Context, _ SynthesizeAuditTaskInput) (SynthesizeAuditResult, error) {
		mu.Lock()
		synthCalled = true
		mu.Unlock()
		return SynthesizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivitySynthesizeAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in SkipSynthesizerInput) error {
		mu.Lock()
		skipReason = in.Reason
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_tiny",
		ReviewID:    "rev_tiny",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if plannerCalled || synthCalled || skipReason != "no raw findings" {
		t.Fatalf("plannerCalled=%v synthCalled=%v skipReason=%q", plannerCalled, synthCalled, skipReason)
	}
	slices.Sort(ranNodes)
	if !slices.Equal(ranNodes, []string{NodeKeyAgyGeneral, NodeKeyCodexFull}) {
		t.Fatalf("ranNodes = %v, want [agy:general codex:full]", ranNodes)
	}
	if agyInput.Model != ModelGeminiHeliumXHigh || agyInput.ReasoningEffort != EffortXHigh {
		t.Fatalf("agy:general input model=%q effort=%q, want %q/%q", agyInput.Model, agyInput.ReasoningEffort, ModelGeminiHeliumXHigh, EffortXHigh)
	}
}

func TestReviewAuditWorkflowPlannerFailureUsesFallback(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu          sync.Mutex
		appliedPlan ApplyAuditPlanInput
		ranNodes    []string
	)

	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{
			NonDocFiles:  4,
			ChangedLines: 120,
			TouchedPaths: []string{"main.go"},
			Languages:    []string{"go"},
		}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})

	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		return PlanAuditTaskResult{}, temporal.NewNonRetryableApplicationError("planner quota exhausted", ErrTypeInvalidInput, nil)
	}, activity.RegisterOptions{Name: ActivityPlanAudit})

	env.RegisterActivityWithOptions(func(_ context.Context, in ApplyAuditPlanInput) error {
		mu.Lock()
		appliedPlan = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})

	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranNodes = append(ranNodes, in.NodeKey)
		mu.Unlock()
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: in.NodeKey + "-s"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 0}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})

	env.RegisterActivityWithOptions(func(_ context.Context, _ SkipSynthesizerInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})

	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_fb",
		ReviewID:    "rev_fb",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if !appliedPlan.Plan.PlannerUsedFallback || len(appliedPlan.Plan.Selected) == 0 || appliedPlan.PlannerError == "" {
		t.Fatalf("expected deterministic fallback applied, got %+v", appliedPlan)
	}
	if len(ranNodes) != 1+len(appliedPlan.Plan.Selected) {
		t.Fatalf("ranNodes = %v, want codex:full + %d specialists", ranNodes, len(appliedPlan.Plan.Selected))
	}
}

func TestReviewAuditWorkflowCodexOnlySkipsPlanner(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu            sync.Mutex
		plannerCalled bool
		appliedPlan   ApplyAuditPlanInput
		ranNodes      []string
	)
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{NonDocFiles: 4, ChangedLines: 120, TouchedPaths: []string{"main.go"}}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		mu.Lock()
		plannerCalled = true
		mu.Unlock()
		return PlanAuditTaskResult{}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, in ApplyAuditPlanInput) error {
		mu.Lock()
		appliedPlan = in
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		ranNodes = append(ranNodes, in.NodeKey)
		mu.Unlock()
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: "codex-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 0}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SkipSynthesizerInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_codex_only",
		ReviewID:    "rev_codex_only",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerCodex},
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if plannerCalled || len(appliedPlan.Plan.Selected) != 0 || !slices.Equal(ranNodes, []string{NodeKeyCodexFull}) {
		t.Fatalf("plannerCalled=%v selected=%+v ranNodes=%v", plannerCalled, appliedPlan.Plan.Selected, ranNodes)
	}
	if out.NodeStatus[NodeKeySynthesizer] != ReviewerStatusSkipped {
		t.Fatalf("synthesizer status = %q, want skipped", out.NodeStatus[NodeKeySynthesizer])
	}
}

func TestReviewAuditWorkflowSpecialistAndSynthesizerRetry(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()

	var (
		mu            sync.Mutex
		secAttempts   int
		synthAttempts int
		retryModels   []string
	)
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{NonDocFiles: 4, ChangedLines: 100, TouchedPaths: []string{"main.go"}}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		return PlanAuditTaskResult{
			SessionID: "planner-1",
			Plan: AuditPlan{
				Selected: []PlannedLens{{Lens: LensCorrectnessSecurity, Model: ModelGeminiHeliumXHigh}},
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.NodeKey == "agy:correctness-security" {
			mu.Lock()
			secAttempts++
			attempt := secAttempts
			retryModels = append(retryModels, in.Model)
			mu.Unlock()
			if attempt == 1 {
				return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("boom", ErrTypeAuthExpired, nil)
			}
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: in.NodeKey + "-ok"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 1, VerifiedCount: 1}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SynthesizeAuditTaskInput) (SynthesizeAuditResult, error) {
		mu.Lock()
		synthAttempts++
		attempt := synthAttempts
		mu.Unlock()
		if attempt <= 2 {
			return SynthesizeAuditResult{}, temporal.NewNonRetryableApplicationError("synth boom", ErrTypeInvalidInput, nil)
		}
		return SynthesizeAuditResult{SessionID: "synth-ok", SummaryMD: "OK"}, nil
	}, activity.RegisterOptions{Name: ActivitySynthesizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditSynthesisInput) error {
		return nil
	}, activity.RegisterOptions{Name: ActivityApplyAuditSynthesis})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	retrySecCB := &testUpdateCallbacks{}
	retrySynthCB := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-sec", retrySecCB, RetryReviewerRequest{NodeKey: "agy:correctness-security"})
	}, time.Second)
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-synth", retrySynthCB, RetryReviewerRequest{NodeKey: NodeKeySynthesizer})
	}, 2*time.Second)
	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 3*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_retry_nodes",
		ReviewID:    "rev_retry_nodes",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if acc, rejErr, comp, compErr := retrySecCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("retrySecCB failed: acc=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	if acc, rejErr, comp, compErr := retrySynthCB.snapshot(); !acc || rejErr != nil || !comp || compErr != nil {
		t.Fatalf("retrySynthCB failed: acc=%v rej=%v comp=%v compErr=%v", acc, rejErr, comp, compErr)
	}
	if out.NodeStatus["agy:correctness-security"] != ReviewerStatusCompleted || out.NodeStatus[NodeKeySynthesizer] != ReviewerStatusCompleted {
		t.Fatalf("unexpected node statuses: %+v", out.NodeStatus)
	}
	mu.Lock()
	defer mu.Unlock()
	if secAttempts != 2 || synthAttempts != 3 || !slices.Equal(retryModels, []string{ModelGeminiHeliumXHigh, ModelGeminiHeliumXHigh}) {
		t.Fatalf("secAttempts=%d synthAttempts=%d retryModels=%v", secAttempts, synthAttempts, retryModels)
	}
}

func TestTinyDiffPlanAndCodexOnlyWithFindingsAndTimeouts(t *testing.T) {
	t.Parallel()

	gate := &AuditGateResult{TinyDiff: true, NonDocFiles: 1, ChangedLines: 10}
	plan := BuildDeterministicFallbackPlan(gate, "Tiny-diff fast path")
	if plan.PlannerUsedFallback {
		t.Fatalf("expected PlannerUsedFallback=false for tiny-diff fast path, got %+v", plan)
	}
	edges := BuildGraphEdges(false, true, false, nil, nil)
	for _, e := range edges {
		if e.ToNode == NodeKeySynthesizer {
			t.Fatalf("codex-only edges must not route to synthesizer: %+v", edges)
		}
	}

	r := &auditWorkflowRunner{queuePrefix: ReviewerTaskQueuePrefix}
	if opts := r.plannerActivityOptions(); opts.ScheduleToCloseTimeout <= 0 {
		t.Fatalf("planner ScheduleToCloseTimeout = %v, want > 0", opts.ScheduleToCloseTimeout)
	}
	if opts := r.synthesizerActivityOptions(); opts.ScheduleToCloseTimeout <= 0 {
		t.Fatalf("synthesizer ScheduleToCloseTimeout = %v, want > 0", opts.ScheduleToCloseTimeout)
	}

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	var (
		mu         sync.Mutex
		skipReason string
		synthRan   bool
	)
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{NonDocFiles: 3, ChangedLines: 80, TouchedPaths: []string{"main.go"}}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error { return nil }, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: "codex-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 2, VerifiedCount: 2}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, in SkipSynthesizerInput) error {
		mu.Lock()
		skipReason = in.Reason
		mu.Unlock()
		return nil
	}, activity.RegisterOptions{Name: ActivitySkipSynthesizer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SynthesizeAuditTaskInput) (SynthesizeAuditResult, error) {
		mu.Lock()
		synthRan = true
		mu.Unlock()
		return SynthesizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivitySynthesizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_cx_findings",
		ReviewID:    "rev_cx_findings",
		Revision:    1,
		Mode:        AuditModeFull,
		Reviewers:   []Reviewer{ReviewerCodex},
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if synthRan || skipReason != "codex-only audit" {
		t.Fatalf("synthRan=%v skipReason=%q, want false / codex-only audit", synthRan, skipReason)
	}
}

func TestConcurrentNodeRetriesSerializeSynthesis(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	var (
		mu          sync.Mutex
		attempts    = map[string]int{}
		synthCalls  int
		finalFailed []FailedReviewerError
	)
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{NonDocFiles: 4, ChangedLines: 100, TouchedPaths: []string{"main.go"}}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditTaskInput) (PlanAuditTaskResult, error) {
		return PlanAuditTaskResult{
			Plan: AuditPlan{
				Selected: []PlannedLens{
					{Lens: LensCorrectnessSecurity, Model: ModelGeminiHeliumXHigh},
					{Lens: LensStandardsSimplification, Model: ModelGeminiHeliumXHigh},
				},
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error { return nil }, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		mu.Lock()
		attempts[in.NodeKey]++
		n := attempts[in.NodeKey]
		mu.Unlock()
		if n == 1 && strings.HasPrefix(in.NodeKey, "agy:") {
			return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("fail once", ErrTypeAuthExpired, nil)
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: in.NodeKey + "-s"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 1, VerifiedCount: 1}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SynthesizeAuditTaskInput) (SynthesizeAuditResult, error) {
		mu.Lock()
		synthCalls++
		mu.Unlock()
		return SynthesizeAuditResult{SessionID: "synth-s", SummaryMD: "OK"}, nil
	}, activity.RegisterOptions{Name: ActivitySynthesizeAudit})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditSynthesisInput) error { return nil }, activity.RegisterOptions{Name: ActivityApplyAuditSynthesis})
	env.RegisterActivityWithOptions(func(_ context.Context, in FinalizeAuditInput) (FinalizeAuditResult, error) {
		mu.Lock()
		finalFailed = slices.Clone(in.FailedReviewers)
		mu.Unlock()
		return FinalizeAuditResult{}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})

	retrySec := &testUpdateCallbacks{}
	retryStd := &testUpdateCallbacks{}
	rejectCompleted := &testUpdateCallbacks{}
	env.RegisterDelayedCallback(func() {
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-sec", retrySec, RetryReviewerRequest{NodeKey: "agy:correctness-security"})
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-std", retryStd, RetryReviewerRequest{NodeKey: "agy:standards-simplification"})
		env.UpdateWorkflow(UpdateRetryReviewer, "retry-codex-done", rejectCompleted, RetryReviewerRequest{NodeKey: NodeKeyCodexFull})
	}, time.Second)
	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, 2*time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_conc_retry",
		ReviewID:    "rev_conc_retry",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	if acc, rejErr, _, _ := rejectCompleted.snapshot(); acc || rejErr == nil {
		t.Fatalf("expected completed node retry rejected, accepted=%v err=%v", acc, rejErr)
	}
	mu.Lock()
	defer mu.Unlock()
	if synthCalls != 2 {
		t.Fatalf("synthCalls = %d, want 2 (1 initial + 1 serialized after both retries)", synthCalls)
	}
	if len(finalFailed) != 0 {
		t.Fatalf("expected zero failed reviewers after concurrent retries, got %+v", finalFailed)
	}
}

func TestReviewAuditWorkflowReplayStandardGraphSkippedSynthesizer(t *testing.T) {
	t.Parallel()

	dc := converter.GetDefaultDataConverter()
	mustPayloads := func(vals ...any) *commonpb.Payloads {
		p, err := dc.ToPayloads(vals...)
		if err != nil {
			t.Fatalf("ToPayloads: %v", err)
		}
		return p
	}
	wfQueue := &taskqueuepb.TaskQueue{Name: DefaultWorkflowTaskQueue, Kind: enumspb.TASK_QUEUE_KIND_NORMAL}
	agyQueue := &taskqueuepb.TaskQueue{Name: ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerAgy), Kind: enumspb.TASK_QUEUE_KIND_NORMAL}
	codexQueue := &taskqueuepb.TaskQueue{Name: ReviewerTaskQueue(ReviewerTaskQueuePrefix, ReviewerCodex), Kind: enumspb.TASK_QUEUE_KIND_NORMAL}

	var events []*historypb.HistoryEvent
	nextID := int64(1)
	add := func(ev *historypb.HistoryEvent) int64 {
		id := nextID
		nextID++
		ev.EventId = id
		events = append(events, ev)
		return id
	}
	addTask := func(commands func(wtcID int64)) {
		sched := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_SCHEDULED,
			Attributes: &historypb.HistoryEvent_WorkflowTaskScheduledEventAttributes{
				WorkflowTaskScheduledEventAttributes: &historypb.WorkflowTaskScheduledEventAttributes{TaskQueue: wfQueue},
			},
		})
		start := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_STARTED,
			Attributes: &historypb.HistoryEvent_WorkflowTaskStartedEventAttributes{
				WorkflowTaskStartedEventAttributes: &historypb.WorkflowTaskStartedEventAttributes{ScheduledEventId: sched},
			},
		})
		comp := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_WORKFLOW_TASK_COMPLETED,
			Attributes: &historypb.HistoryEvent_WorkflowTaskCompletedEventAttributes{
				WorkflowTaskCompletedEventAttributes: &historypb.WorkflowTaskCompletedEventAttributes{ScheduledEventId: sched, StartedEventId: start},
			},
		})
		commands(comp)
	}
	addActivityResult := func(actType string, q *taskqueuepb.TaskQueue, wtCompletedID int64, input any, result any) {
		schedID := nextID
		sched := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
			Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
				ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
					ActivityId:                   strconv.FormatInt(schedID, 10),
					ActivityType:                 &commonpb.ActivityType{Name: actType},
					TaskQueue:                    q,
					Input:                        mustPayloads(input),
					WorkflowTaskCompletedEventId: wtCompletedID,
				},
			},
		})
		start := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
			Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
				ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: sched},
			},
		})
		add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
			Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
				ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
					ScheduledEventId: sched,
					StartedEventId:   start,
					Result:           mustPayloads(result),
				},
			},
		})
	}
	scheduleActivity := func(actType string, q *taskqueuepb.TaskQueue, wtCompletedID int64, input any) int64 {
		schedID := nextID
		return add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_SCHEDULED,
			Attributes: &historypb.HistoryEvent_ActivityTaskScheduledEventAttributes{
				ActivityTaskScheduledEventAttributes: &historypb.ActivityTaskScheduledEventAttributes{
					ActivityId:                   strconv.FormatInt(schedID, 10),
					ActivityType:                 &commonpb.ActivityType{Name: actType},
					TaskQueue:                    q,
					Input:                        mustPayloads(input),
					WorkflowTaskCompletedEventId: wtCompletedID,
				},
			},
		})
	}
	completeActivity := func(sched int64, result any) {
		start := add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_STARTED,
			Attributes: &historypb.HistoryEvent_ActivityTaskStartedEventAttributes{
				ActivityTaskStartedEventAttributes: &historypb.ActivityTaskStartedEventAttributes{ScheduledEventId: sched},
			},
		})
		add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_ACTIVITY_TASK_COMPLETED,
			Attributes: &historypb.HistoryEvent_ActivityTaskCompletedEventAttributes{
				ActivityTaskCompletedEventAttributes: &historypb.ActivityTaskCompletedEventAttributes{
					ScheduledEventId: sched,
					StartedEventId:   start,
					Result:           mustPayloads(result),
				},
			},
		})
	}

	in := ReviewAuditInput{
		AuditID:     "aud_replay_graph",
		ReviewID:    "rev_replay_graph",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	}
	gateRes := AuditGateResult{NonDocFiles: 4, ChangedLines: 100, TouchedPaths: []string{"main.go"}}
	planRes := PlanAuditTaskResult{
		SessionID: "planner-1",
		Plan: AuditPlan{
			Selected: []PlannedLens{{Lens: LensCorrectnessSecurity, Model: ModelGeminiHeliumXHigh}},
		},
	}

	add(&historypb.HistoryEvent{
		EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_STARTED,
		Attributes: &historypb.HistoryEvent_WorkflowExecutionStartedEventAttributes{
			WorkflowExecutionStartedEventAttributes: &historypb.WorkflowExecutionStartedEventAttributes{
				WorkflowType: &commonpb.WorkflowType{Name: "ReviewAuditWorkflow"},
				TaskQueue:    wfQueue,
				Input:        mustPayloads(in),
			},
		},
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivityPlanAuditGate, wfQueue, wtc, PlanAuditGateInput{ReviewID: in.ReviewID, AuditID: in.AuditID, Revision: 1, Mode: AuditModeFull}, gateRes)
	})
	addTask(func(wtc int64) {
		codexSched := scheduleActivity(ActivityRunReviewer, codexQueue, wtc, ReviewerTaskInput{AuditID: in.AuditID, ReviewID: in.ReviewID, Revision: 1, Mode: AuditModeFull, Reviewer: ReviewerCodex, NodeKey: NodeKeyCodexFull})
		planSched := scheduleActivity(ActivityPlanAudit, agyQueue, wtc, PlanAuditTaskInput{ReviewID: in.ReviewID, AuditID: in.AuditID, Revision: 1, Mode: AuditModeFull, Model: ModelGeminiNeonHigh, ReasoningEffort: EffortHigh, Gate: gateRes})
		completeActivity(codexSched, ReviewerTaskResult{Reviewer: ReviewerCodex, NodeKey: NodeKeyCodexFull, SessionID: "cx-1"})
		completeActivity(planSched, planRes)
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivityApplyAuditPlan, wfQueue, wtc, ApplyAuditPlanInput{}, struct{}{})
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivityRunReviewer, agyQueue, wtc, ReviewerTaskInput{}, ReviewerTaskResult{Reviewer: ReviewerAgy, NodeKey: "agy:correctness-security", SessionID: "sec-1"})
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivityValidateAnchors, wfQueue, wtc, ValidateAnchorsInput{}, AnchorValidationResult{TotalFindings: 0})
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivitySkipSynthesizer, wfQueue, wtc, SkipSynthesizerInput{}, struct{}{})
	})
	addTask(func(wtc int64) {
		addActivityResult(ActivityFinalizeAudit, wfQueue, wtc, FinalizeAuditInput{}, FinalizeAuditResult{})
	})
	var timerID string
	addTask(func(wtc int64) {
		timerID = strconv.FormatInt(nextID, 10)
		add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_TIMER_STARTED,
			Attributes: &historypb.HistoryEvent_TimerStartedEventAttributes{
				TimerStartedEventAttributes: &historypb.TimerStartedEventAttributes{
					TimerId:                      timerID,
					WorkflowTaskCompletedEventId: wtc,
				},
			},
		})
	})
	add(&historypb.HistoryEvent{
		EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_SIGNALED,
		Attributes: &historypb.HistoryEvent_WorkflowExecutionSignaledEventAttributes{
			WorkflowExecutionSignaledEventAttributes: &historypb.WorkflowExecutionSignaledEventAttributes{
				SignalName: SignalCompleteAudit,
				Input:      mustPayloads(CompleteAuditSignal{Reason: "done"}),
			},
		},
	})
	addTask(func(wtc int64) {
		add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_TIMER_CANCELED,
			Attributes: &historypb.HistoryEvent_TimerCanceledEventAttributes{
				TimerCanceledEventAttributes: &historypb.TimerCanceledEventAttributes{
					TimerId:                      timerID,
					WorkflowTaskCompletedEventId: wtc,
				},
			},
		})
		add(&historypb.HistoryEvent{
			EventType: enumspb.EVENT_TYPE_WORKFLOW_EXECUTION_COMPLETED,
			Attributes: &historypb.HistoryEvent_WorkflowExecutionCompletedEventAttributes{
				WorkflowExecutionCompletedEventAttributes: &historypb.WorkflowExecutionCompletedEventAttributes{
					WorkflowTaskCompletedEventId: wtc,
				},
			},
		})
	})

	replayer := worker.NewWorkflowReplayer()
	replayer.RegisterWorkflow(ReviewAuditWorkflow)
	if err := replayer.ReplayWorkflowHistory(nil, &historypb.History{Events: events}); err != nil {
		t.Fatalf("ReplayWorkflowHistory failed: %v", err)
	}
}

func TestFailedAgyGeneralStaysFailedWithoutCompletedNodeSession(t *testing.T) {
	t.Parallel()

	var suite testsuite.WorkflowTestSuite
	env := suite.NewTestWorkflowEnvironment()
	env.RegisterActivityWithOptions(func(_ context.Context, _ PlanAuditGateInput) (AuditGateResult, error) {
		return AuditGateResult{TinyDiff: true, NonDocFiles: 1, ChangedLines: 10}, nil
	}, activity.RegisterOptions{Name: ActivityPlanAuditGate})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ApplyAuditPlanInput) error { return nil }, activity.RegisterOptions{Name: ActivityApplyAuditPlan})
	env.RegisterActivityWithOptions(func(_ context.Context, in ReviewerTaskInput) (ReviewerTaskResult, error) {
		if in.NodeKey == NodeKeyAgyGeneral {
			return ReviewerTaskResult{}, temporal.NewNonRetryableApplicationError("agy boom", ErrTypeAuthExpired, nil)
		}
		return ReviewerTaskResult{Reviewer: in.Reviewer, NodeKey: in.NodeKey, SessionID: "cx-s1"}, nil
	}, activity.RegisterOptions{Name: ActivityRunReviewer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ ValidateAnchorsInput) (AnchorValidationResult, error) {
		return AnchorValidationResult{TotalFindings: 0}, nil
	}, activity.RegisterOptions{Name: ActivityValidateAnchors})
	env.RegisterActivityWithOptions(func(_ context.Context, _ SkipSynthesizerInput) error { return nil }, activity.RegisterOptions{Name: ActivitySkipSynthesizer})
	env.RegisterActivityWithOptions(func(_ context.Context, _ FinalizeAuditInput) (FinalizeAuditResult, error) {
		return FinalizeAuditResult{
			CompletedNodeSessions: map[string]string{
				NodeKeyCodexFull: "cx-s1",
				NodeKeyGate:      "",
			},
		}, nil
	}, activity.RegisterOptions{Name: ActivityFinalizeAudit})
	env.RegisterDelayedCallback(func() {
		env.SignalWorkflow(SignalCompleteAudit, CompleteAuditSignal{Reason: "done"})
	}, time.Second)

	env.ExecuteWorkflow(ReviewAuditWorkflow, ReviewAuditInput{
		AuditID:     "aud_tiny_fail",
		ReviewID:    "rev_tiny_fail",
		Revision:    1,
		Mode:        AuditModeFull,
		IdleTimeout: time.Hour,
	})
	if err := env.GetWorkflowError(); err != nil {
		t.Fatalf("workflow error: %v", err)
	}
	var out AuditWorkflowState
	if err := env.GetWorkflowResult(&out); err != nil {
		t.Fatalf("GetWorkflowResult: %v", err)
	}
	if out.NodeStatus[NodeKeyAgyGeneral] != ReviewerStatusFailed {
		t.Fatalf("agy:general status = %q, want failed", out.NodeStatus[NodeKeyAgyGeneral])
	}
	if out.NodeSessions[NodeKeyAgyGeneral] != "" {
		t.Fatalf("agy:general session = %q, want empty", out.NodeSessions[NodeKeyAgyGeneral])
	}
}
