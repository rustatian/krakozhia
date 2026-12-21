package reviewwf

import (
	"cmp"
	"errors"
	"path"
	"slices"
	"strings"
)

// Fixed graph node keys, specialist lens slugs, model identifiers, and gate thresholds.
const (
	NodeKeyGate        = "gate"
	NodeKeyPlanner     = "planner"
	NodeKeyCodexFull   = "codex:full"
	NodeKeyAgyGeneral  = "agy:general"
	NodeKeySynthesizer = "synthesizer"

	LensCorrectnessSecurity     = "correctness-security"
	LensStandardsSimplification = "standards-simplification"
	LensTestsVerification       = "tests-verification"
	LensPerformanceSystems      = "performance-systems"
	LensInfraOps                = "infra-ops"

	ModelGeminiNeonHigh     = "gemini-4-neon-high"
	ModelGeminiHeliumHigh   = "gemini-helium-high"
	ModelGeminiHeliumMedium = "gemini-helium-medium"
	ModelCodexAstra         = "gpt-6.3-astra"

	EffortUltra  = "ultra"
	EffortHigh   = "high"
	EffortMedium = "medium"

	CodexProfileUltra = "krakozhia-ultra"

	TinyDiffMaxNonDocFiles    = 2
	TinyDiffMaxChangedLines   = 60
	MaxActiveSpecialistLenses = 4
	MaxFocusBulletsPerLens    = 6
)

// GraphEdge represents one directed edge in the review audit execution graph.
type GraphEdge struct {
	FromNode string `json:"from_node"`
	ToNode   string `json:"to_node"`
	Label    string `json:"label,omitempty"`
	Style    string `json:"style,omitempty"`
}

// SpecialistLensSpec defines one fixed specialist lens and its default model routing.
type SpecialistLensSpec struct {
	Lens           string
	NodeKey        string
	Label          string
	DefaultModel   string
	DefaultEffort  string
	FocusRules     string
	DefaultTrigger string
}

var specialistLensCatalog = []SpecialistLensSpec{
	{
		Lens:           LensCorrectnessSecurity,
		NodeKey:        "agy:" + LensCorrectnessSecurity,
		Label:          "Correctness & Security",
		DefaultModel:   ModelGeminiHeliumHigh,
		DefaultEffort:  EffortHigh,
		FocusRules:     "Focus strictly on logic bugs, concurrency races, state and data safety, authentication and secret handling, injection, unsafe/FFI soundness, and Kubernetes Pod Security Standards.",
		DefaultTrigger: "Active on code or security-relevant infra diffs.",
	},
	{
		Lens:           LensStandardsSimplification,
		NodeKey:        "agy:" + LensStandardsSimplification,
		Label:          "Standards & Simplification",
		DefaultModel:   ModelGeminiHeliumMedium,
		DefaultEffort:  EffortMedium,
		FocusRules:     "Focus strictly on Go/Rust/Swift idioms, dead code, unused helpers, unnecessary wrappers, overengineering, net-less-code simplification, and compliance with active krakozhia learnings.",
		DefaultTrigger: "Active on non-trivial code diffs.",
	},
	{
		Lens:           LensTestsVerification,
		NodeKey:        "agy:" + LensTestsVerification,
		Label:          "Tests & Verification",
		DefaultModel:   ModelGeminiHeliumMedium,
		DefaultEffort:  EffortMedium,
		FocusRules:     "Focus strictly on dead tests, trivial smoke tests, tautological or mock-only tests, missing edge cases, race/flaky/Windows traps, and accuracy of documented commands and claims.",
		DefaultTrigger: "Active when test files or behavior-changing code changes.",
	},
	{
		Lens:           LensPerformanceSystems,
		NodeKey:        "agy:" + LensPerformanceSystems,
		Label:          "Performance & Systems",
		DefaultModel:   ModelGeminiHeliumHigh,
		DefaultEffort:  EffortHigh,
		FocusRules:     "Focus strictly on C/Rust hot paths, CPU cache layout, locking and allocation overhead, unbounded loops or buffers, and SQL query plans or index usage.",
		DefaultTrigger: "Conditional on C/Rust/SQL hot-path or store changes.",
	},
	{
		Lens:           LensInfraOps,
		NodeKey:        "agy:" + LensInfraOps,
		Label:          "Infra & Ops",
		DefaultModel:   ModelGeminiHeliumMedium,
		DefaultEffort:  EffortMedium,
		FocusRules:     "Focus strictly on Kubernetes manifests, Helm charts, ArgoCD/GitOps config, Talos configs, GitHub Actions workflows, PromQL alerts, and Dockerfiles.",
		DefaultTrigger: "Conditional on infra, CI, or Dockerfile changes.",
	},
}

// SpecialistLensCatalog returns a copy of the fixed specialist lens catalog.
func SpecialistLensCatalog() []SpecialistLensSpec {
	return slices.Clone(specialistLensCatalog)
}

// LookupSpecialistLens resolves a specialist lens specification by lens slug or node key.
func LookupSpecialistLens(raw string) (SpecialistLensSpec, bool) {
	clean := strings.ToLower(strings.TrimSpace(raw))
	clean = strings.TrimPrefix(clean, "agy:")
	for _, spec := range specialistLensCatalog {
		if spec.Lens == clean {
			return spec, true
		}
	}
	return SpecialistLensSpec{}, false
}

// LensSlugForNodeKey returns the skill-scoping lens slug for a graph node key.
func LensSlugForNodeKey(nodeKey string) string {
	clean := strings.ToLower(strings.TrimSpace(nodeKey))
	switch {
	case clean == NodeKeyCodexFull || clean == string(ReviewerCodex) || strings.HasPrefix(clean, "codex:"):
		return string(ReviewerCodex)
	case strings.HasPrefix(clean, "agy:"):
		lens := strings.TrimPrefix(clean, "agy:")
		if lens == "general" {
			return ""
		}
		return lens
	default:
		return ""
	}
}

// NodeQueueReviewer returns the Temporal reviewer task queue target for one node key.
func NodeQueueReviewer(nodeKey string, fallback Reviewer) Reviewer {
	clean := strings.ToLower(strings.TrimSpace(nodeKey))
	switch {
	case clean == string(ReviewerCodex) || strings.HasPrefix(clean, "codex:"):
		return ReviewerCodex
	case clean == string(ReviewerAgy) || strings.HasPrefix(clean, "agy:") || clean == NodeKeyPlanner || clean == NodeKeySynthesizer:
		return ReviewerAgy
	case fallback != "":
		return fallback
	default:
		return ReviewerAgy
	}
}

// EffortForModel returns the canonical reasoning effort label for a known model ID.
func EffortForModel(model string) string {
	switch strings.ToLower(strings.TrimSpace(model)) {
	case ModelCodexAstra:
		return EffortUltra
	case ModelGeminiNeonHigh, ModelGeminiHeliumHigh:
		return EffortHigh
	case ModelGeminiHeliumMedium:
		return EffortMedium
	default:
		return ""
	}
}

// AllowedSpecialistModel reports whether model is permitted for specialist lens nodes.
func AllowedSpecialistModel(model string) bool {
	switch strings.ToLower(strings.TrimSpace(model)) {
	case ModelGeminiHeliumHigh, ModelGeminiHeliumMedium:
		return true
	default:
		return false
	}
}

// AuditBundleSummary carries compact deterministic bundle metadata for the Planner and Temporal history.
type AuditBundleSummary struct {
	ID           string   `json:"id"`
	Name         string   `json:"name"`
	Files        []string `json:"files"`
	AddedLines   int      `json:"added_lines,omitzero"`
	DeletedLines int      `json:"deleted_lines,omitzero"`
}

// AuditSkillCandidate carries compact metadata for one candidate DB review skill eligible for this audit.
type AuditSkillCandidate struct {
	Name         string   `json:"name"`
	Description  string   `json:"description,omitempty"`
	Languages    []string `json:"languages,omitempty"`
	PathPatterns []string `json:"path_patterns,omitempty"`
	Lenses       []string `json:"lenses,omitempty"`
}

// AuditGateResult holds Stage 0 deterministic diff classification and candidate routing inputs.
type AuditGateResult struct {
	NonDocFiles     int                   `json:"non_doc_files,omitzero"`
	ChangedLines    int                   `json:"changed_lines,omitzero"`
	DocsOnly        bool                  `json:"docs_only,omitzero"`
	TinyDiff        bool                  `json:"tiny_diff,omitzero"`
	Bundles         []AuditBundleSummary  `json:"bundles,omitempty"`
	CandidateSkills []AuditSkillCandidate `json:"candidate_skills,omitempty"`
	TouchedPaths    []string              `json:"touched_paths,omitempty"`
	Languages       []string              `json:"languages,omitempty"`
}

// PlannedLens describes one specialist lens selected by the Planner or deterministic fallback.
type PlannedLens struct {
	Lens            string   `json:"lens"`
	NodeKey         string   `json:"node_key"`
	Model           string   `json:"model"`
	ReasoningEffort string   `json:"reasoning_effort,omitempty"`
	FocusBullets    []string `json:"focus_bullets,omitempty"`
	TargetBundles   []string `json:"target_bundles,omitempty"`
	AssignedSkills  []string `json:"assigned_skills,omitempty"`
}

// SkippedLens records one catalog specialist lens omitted from this audit and why.
type SkippedLens struct {
	Lens    string `json:"lens"`
	NodeKey string `json:"node_key"`
	Reason  string `json:"reason"`
}

// AuditPlan holds the validated execution plan produced by the Planner or deterministic fallback.
type AuditPlan struct {
	TinyDiff            bool          `json:"tiny_diff,omitzero"`
	PlannerUsedFallback bool          `json:"planner_used_fallback,omitzero"`
	Summary             string        `json:"summary,omitempty"`
	Selected            []PlannedLens `json:"selected,omitempty"`
	Skipped             []SkippedLens `json:"skipped,omitempty"`
}

// NodeSpec stores immutable execution settings for one review or specialist node across retries and Continue-As-New.
type NodeSpec struct {
	NodeKey         string   `json:"node_key"`
	Reviewer        Reviewer `json:"reviewer"`
	Lens            string   `json:"lens,omitempty"`
	Label           string   `json:"label"`
	Model           string   `json:"model,omitempty"`
	ReasoningEffort string   `json:"reasoning_effort,omitempty"`
	FocusMD         string   `json:"focus_md,omitempty"`
	TargetBundles   []string `json:"target_bundles,omitempty"`
	AssignedSkills  []string `json:"assigned_skills,omitempty"`
	EnableSubagents bool     `json:"enable_subagents,omitzero"`
	CodexProfile    string   `json:"codex_profile,omitempty"`
}

// AnchorValidationResult summarizes deterministic Stage 2 anchor checks persisted on raw findings.
type AnchorValidationResult struct {
	TotalFindings   int `json:"total_findings,omitzero"`
	VerifiedCount   int `json:"verified_count,omitzero"`
	UnverifiedCount int `json:"unverified_count,omitzero"`
}

// SynthesisCluster groups duplicate raw findings under one canonical finding ID.
type SynthesisCluster struct {
	CanonicalFindingID int64    `json:"canonical_finding_id"`
	DuplicateIDs       []int64  `json:"duplicate_ids,omitempty"`
	FoundByNodes       []string `json:"found_by_nodes,omitempty"`
}

// SynthesisDismissal marks one raw finding auto-dismissed with a short reason while preserving the row.
type SynthesisDismissal struct {
	FindingID int64  `json:"finding_id"`
	Reason    string `json:"reason"`
}

// SynthesizeAuditResult carries Stage 2 synthesis decisions persisted by the workflow callback activity.
type SynthesizeAuditResult struct {
	SessionID     string               `json:"session_id,omitempty"`
	SummaryMD     string               `json:"summary_md,omitempty"`
	Clusters      []SynthesisCluster   `json:"clusters,omitempty"`
	Dismissals    []SynthesisDismissal `json:"dismissals,omitempty"`
	FailedMessage string               `json:"failed_message,omitempty"`
}

// ValidateAuditPlan sanitizes a Planner response against the fixed lens catalog, models, bundles, and candidate skills.
func ValidateAuditPlan(raw *AuditPlan, gate *AuditGateResult) (AuditPlan, error) {
	if raw == nil {
		return AuditPlan{}, errors.New("audit plan is nil")
	}
	validBundles := make(map[string]struct{})
	skillLenses := make(map[string][]string)
	docsOnly := false
	if gate != nil {
		docsOnly = gate.DocsOnly
		for i := range gate.Bundles {
			validBundles[gate.Bundles[i].ID] = struct{}{}
		}
		for i := range gate.CandidateSkills {
			sk := &gate.CandidateSkills[i]
			skillLenses[sk.Name] = sk.Lenses
		}
	}

	skipReasons := make(map[string]string, len(raw.Skipped))
	for _, sk := range raw.Skipped {
		if spec, ok := LookupSpecialistLens(cmp.Or(sk.Lens, sk.NodeKey)); ok {
			if reason := strings.TrimSpace(sk.Reason); reason != "" {
				skipReasons[spec.Lens] = reason
			}
		}
	}

	selectedMap := make(map[string]PlannedLens, len(raw.Selected))
	selected := make([]PlannedLens, 0, min(len(raw.Selected), MaxActiveSpecialistLenses))
	for i := range raw.Selected {
		item := &raw.Selected[i]
		spec, ok := LookupSpecialistLens(cmp.Or(item.Lens, item.NodeKey))
		if !ok {
			continue
		}
		if _, dup := selectedMap[spec.Lens]; dup {
			continue
		}
		if docsOnly && (spec.Lens == LensTestsVerification || spec.Lens == LensPerformanceSystems) {
			skipReasons[spec.Lens] = "skipped on docs/config-only diff"
			continue
		}
		if len(selected) >= MaxActiveSpecialistLenses {
			skipReasons[spec.Lens] = "capped at 4 active specialist lenses"
			continue
		}
		model := strings.ToLower(strings.TrimSpace(item.Model))
		if !AllowedSpecialistModel(model) {
			model = spec.DefaultModel
		}
		bullets := cleanStringsLimit(item.FocusBullets, MaxFocusBulletsPerLens)
		bundles := filterValidBundles(item.TargetBundles, validBundles)
		skills := filterValidLensSkills(item.AssignedSkills, spec.Lens, skillLenses)
		planned := PlannedLens{
			Lens:            spec.Lens,
			NodeKey:         spec.NodeKey,
			Model:           model,
			ReasoningEffort: EffortForModel(model),
			FocusBullets:    bullets,
			TargetBundles:   bundles,
			AssignedSkills:  skills,
		}
		selectedMap[spec.Lens] = planned
		selected = append(selected, planned)
	}
	if len(selected) == 0 {
		return AuditPlan{}, errors.New("audit plan selected zero valid specialist lenses")
	}

	skipped := make([]SkippedLens, 0, len(specialistLensCatalog)-len(selected))
	for _, spec := range specialistLensCatalog {
		if _, active := selectedMap[spec.Lens]; active {
			continue
		}
		reason := cmp.Or(skipReasons[spec.Lens], "not selected by planner")
		skipped = append(skipped, SkippedLens{
			Lens:    spec.Lens,
			NodeKey: spec.NodeKey,
			Reason:  reason,
		})
	}
	return AuditPlan{
		Summary:  strings.TrimSpace(raw.Summary),
		Selected: selected,
		Skipped:  skipped,
	}, nil
}

// BuildDeterministicFallbackPlan derives a safe rule-based specialist plan from file paths and languages.
func BuildDeterministicFallbackPlan(gate *AuditGateResult, reason string) AuditPlan {
	var (
		paths     []string
		languages []string
		bundles   []string
		skills    []AuditSkillCandidate
		docsOnly  bool
		tinyDiff  bool
	)
	if gate != nil {
		paths = gate.TouchedPaths
		languages = gate.Languages
		skills = gate.CandidateSkills
		docsOnly = gate.DocsOnly
		tinyDiff = gate.TinyDiff
		bundles = make([]string, 0, len(gate.Bundles))
		for i := range gate.Bundles {
			bundles = append(bundles, gate.Bundles[i].ID)
		}
	}
	if tinyDiff {
		return AuditPlan{
			TinyDiff:            true,
			PlannerUsedFallback: reason != "",
			Summary:             cmp.Or(strings.TrimSpace(reason), "Tiny-diff fast path"),
		}
	}

	hasInfra := slices.ContainsFunc(paths, isInfraPath)
	hasPerf := slices.ContainsFunc(paths, isPerfSystemsPath) || slices.ContainsFunc(languages, func(l string) bool {
		switch strings.ToLower(strings.TrimSpace(l)) {
		case "c", "cpp", "rust", "sql":
			return true
		default:
			return false
		}
	})

	want := make([]string, 0, MaxActiveSpecialistLenses)
	if docsOnly {
		want = append(want, LensStandardsSimplification)
		if hasInfra {
			want = append(want, LensInfraOps)
		}
	} else {
		want = append(want, LensCorrectnessSecurity, LensStandardsSimplification)
		if hasInfra {
			want = append(want, LensInfraOps)
		}
		if hasPerf && len(want) < MaxActiveSpecialistLenses {
			want = append(want, LensPerformanceSystems)
		}
		if len(want) < MaxActiveSpecialistLenses {
			want = append(want, LensTestsVerification)
		}
	}

	wantSet := make(map[string]struct{}, len(want))
	selected := make([]PlannedLens, 0, len(want))
	for _, lens := range want {
		spec, ok := LookupSpecialistLens(lens)
		if !ok {
			continue
		}
		wantSet[lens] = struct{}{}
		selected = append(selected, PlannedLens{
			Lens:            spec.Lens,
			NodeKey:         spec.NodeKey,
			Model:           spec.DefaultModel,
			ReasoningEffort: spec.DefaultEffort,
			TargetBundles:   slices.Clone(bundles),
			AssignedSkills:  defaultSkillsForLens(skills, spec.Lens),
		})
	}
	skipped := make([]SkippedLens, 0, len(specialistLensCatalog)-len(selected))
	for _, spec := range specialistLensCatalog {
		if _, active := wantSet[spec.Lens]; active {
			continue
		}
		skipped = append(skipped, SkippedLens{
			Lens:    spec.Lens,
			NodeKey: spec.NodeKey,
			Reason:  fallbackSkipReason(spec.Lens, docsOnly, hasInfra, hasPerf),
		})
	}
	summary := "Deterministic fallback plan"
	if clean := strings.TrimSpace(reason); clean != "" {
		summary = "Deterministic fallback plan: " + clean
	}
	return AuditPlan{
		PlannerUsedFallback: true,
		Summary:             summary,
		Selected:            selected,
		Skipped:             skipped,
	}
}

func fallbackSkipReason(lens string, docsOnly, hasInfra, hasPerf bool) string {
	switch lens {
	case LensTestsVerification:
		if docsOnly {
			return "skipped on docs/config-only diff"
		}
		return "capped at 4 active specialist lenses"
	case LensPerformanceSystems:
		if docsOnly {
			return "skipped on docs/config-only diff"
		}
		if !hasPerf {
			return "no C/Rust/SQL or store files changed"
		}
		return "capped at 4 active specialist lenses"
	case LensInfraOps:
		if !hasInfra {
			return "no infra, CI, or Dockerfile files changed"
		}
		return "capped at 4 active specialist lenses"
	case LensCorrectnessSecurity:
		if docsOnly {
			return "docs/config-only diff"
		}
		return "not selected"
	default:
		return "not selected"
	}
}

// BuildGraphEdges returns deterministic directed edges for the active review audit graph.
func BuildGraphEdges(tinyDiff, includeCodex, includeAgy bool, selected []PlannedLens, skipped []SkippedLens) []GraphEdge {
	if tinyDiff {
		var edges []GraphEdge
		if includeCodex {
			edges = append(edges,
				GraphEdge{FromNode: NodeKeyGate, ToNode: NodeKeyCodexFull, Label: "full"},
				GraphEdge{FromNode: NodeKeyCodexFull, ToNode: NodeKeySynthesizer, Label: "raw"},
			)
		}
		if includeAgy {
			edges = append(edges,
				GraphEdge{FromNode: NodeKeyGate, ToNode: NodeKeyAgyGeneral, Label: "tiny diff"},
				GraphEdge{FromNode: NodeKeyAgyGeneral, ToNode: NodeKeySynthesizer, Label: "raw"},
			)
		}
		return edges
	}
	var edges []GraphEdge
	if includeAgy {
		edges = append(edges, GraphEdge{FromNode: NodeKeyGate, ToNode: NodeKeyPlanner, Label: "plan"})
	}
	if includeCodex {
		edges = append(edges, GraphEdge{FromNode: NodeKeyGate, ToNode: NodeKeyCodexFull, Label: "full"})
	}
	if includeAgy {
		for i := range selected {
			nk := selected[i].NodeKey
			edges = append(edges,
				GraphEdge{FromNode: NodeKeyPlanner, ToNode: nk, Label: "lens"},
				GraphEdge{FromNode: nk, ToNode: NodeKeySynthesizer, Label: "raw"},
			)
		}
		for i := range skipped {
			edges = append(edges, GraphEdge{
				FromNode: NodeKeyPlanner,
				ToNode:   skipped[i].NodeKey,
				Label:    "skipped",
				Style:    "dashed",
			})
		}
	}
	if includeCodex {
		edges = append(edges, GraphEdge{FromNode: NodeKeyCodexFull, ToNode: NodeKeySynthesizer, Label: "raw"})
	}
	return edges
}

// CodexFullNodeSpec returns the immutable NodeSpec for the independent Codex ultra reviewer node.
func CodexFullNodeSpec() NodeSpec {
	return NodeSpec{
		NodeKey:         NodeKeyCodexFull,
		Reviewer:        ReviewerCodex,
		Lens:            string(ReviewerCodex),
		Label:           "Codex Full",
		Model:           ModelCodexAstra,
		ReasoningEffort: EffortUltra,
		EnableSubagents: true,
		CodexProfile:    CodexProfileUltra,
	}
}

// AgyGeneralNodeSpec returns the immutable NodeSpec for the tiny-diff fast path agy reviewer node.
func AgyGeneralNodeSpec() NodeSpec {
	return NodeSpec{
		NodeKey:         NodeKeyAgyGeneral,
		Reviewer:        ReviewerAgy,
		Label:           "Agy General",
		Model:           ModelGeminiHeliumHigh,
		ReasoningEffort: EffortHigh,
	}
}

// SpecialistNodeSpec converts one validated PlannedLens into an executable NodeSpec.
func SpecialistNodeSpec(pl *PlannedLens) NodeSpec {
	spec, _ := LookupSpecialistLens(pl.Lens)
	model := cmp.Or(pl.Model, spec.DefaultModel, ModelGeminiHeliumMedium)
	return NodeSpec{
		NodeKey:         cmp.Or(pl.NodeKey, spec.NodeKey, "agy:"+pl.Lens),
		Reviewer:        ReviewerAgy,
		Lens:            pl.Lens,
		Label:           cmp.Or(spec.Label, pl.Lens),
		Model:           model,
		ReasoningEffort: cmp.Or(pl.ReasoningEffort, EffortForModel(model)),
		FocusMD:         FormatFocusMD(pl.FocusBullets),
		TargetBundles:   slices.Clone(pl.TargetBundles),
		AssignedSkills:  slices.Clone(pl.AssignedSkills),
	}
}

// FormatFocusMD formats planner risk focus bullets as a Markdown bullet list.
func FormatFocusMD(bullets []string) string {
	cleaned := cleanStringsLimit(bullets, MaxFocusBulletsPerLens)
	if len(cleaned) == 0 {
		return ""
	}
	var b strings.Builder
	for i, item := range cleaned {
		if i > 0 {
			b.WriteByte('\n')
		}
		b.WriteString("- ")
		b.WriteString(item)
	}
	return b.String()
}

func cleanStringsLimit(in []string, limit int) []string {
	if len(in) == 0 {
		return nil
	}
	out := make([]string, 0, min(len(in), limit))
	for _, raw := range in {
		trimmed := strings.TrimSpace(raw)
		if trimmed == "" {
			continue
		}
		out = append(out, trimmed)
		if limit > 0 && len(out) >= limit {
			break
		}
	}
	return out
}

func filterValidBundles(requested []string, valid map[string]struct{}) []string {
	if len(requested) == 0 || len(valid) == 0 {
		return nil
	}
	out := make([]string, 0, len(requested))
	seen := make(map[string]struct{}, len(requested))
	for _, raw := range requested {
		id := strings.ToUpper(strings.TrimSpace(raw))
		if _, ok := valid[id]; !ok {
			continue
		}
		if _, dup := seen[id]; dup {
			continue
		}
		seen[id] = struct{}{}
		out = append(out, id)
	}
	slices.Sort(out)
	return out
}

func filterValidLensSkills(requested []string, lens string, skillLenses map[string][]string) []string {
	if len(requested) == 0 || len(skillLenses) == 0 {
		return nil
	}
	out := make([]string, 0, len(requested))
	seen := make(map[string]struct{}, len(requested))
	for _, raw := range requested {
		name := strings.TrimSpace(raw)
		allowedLenses, ok := skillLenses[name]
		if !ok {
			continue
		}
		if len(allowedLenses) > 0 && !slices.Contains(allowedLenses, lens) {
			continue
		}
		if _, dup := seen[name]; dup {
			continue
		}
		seen[name] = struct{}{}
		out = append(out, name)
	}
	slices.Sort(out)
	return out
}

func defaultSkillsForLens(candidates []AuditSkillCandidate, lens string) []string {
	var out []string
	for i := range candidates {
		sk := &candidates[i]
		if len(sk.Lenses) == 0 || slices.Contains(sk.Lenses, lens) {
			out = append(out, sk.Name)
		}
	}
	slices.Sort(out)
	return slices.Compact(out)
}

func isInfraPath(raw string) bool {
	p := strings.ToLower(path.Clean(strings.ReplaceAll(strings.TrimSpace(raw), "\\", "/")))
	base := path.Base(p)
	if base == "dockerfile" || strings.HasPrefix(base, "dockerfile.") || base == "chart.yaml" || base == "kustomization.yaml" || strings.HasPrefix(base, "talconfig") {
		return true
	}
	return strings.HasPrefix(p, "k8s/") ||
		strings.HasPrefix(p, "deploy/") ||
		strings.HasPrefix(p, "helm/") ||
		strings.HasPrefix(p, ".github/workflows/") ||
		strings.Contains(p, "/templates/") ||
		strings.Contains(p, "/talos/") ||
		strings.Contains(p, "prometheus") ||
		strings.Contains(p, "grafana")
}

func isPerfSystemsPath(raw string) bool {
	p := strings.ToLower(path.Clean(strings.ReplaceAll(strings.TrimSpace(raw), "\\", "/")))
	switch path.Ext(p) {
	case ".c", ".h", ".cc", ".cpp", ".rs", ".sql":
		return true
	}
	return strings.HasPrefix(p, "store/") ||
		strings.Contains(p, "/store/") ||
		strings.HasPrefix(p, "migrations/") ||
		strings.Contains(p, "/migrations/")
}
