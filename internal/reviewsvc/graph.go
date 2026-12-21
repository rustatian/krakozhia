package reviewsvc

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"path"
	"slices"
	"strings"

	"github.com/rustatian/krakozhia/internal/httpx"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
)

func toStoreGraphEdges(edges []reviewwf.GraphEdge) []store.ReviewGraphEdge {
	out := make([]store.ReviewGraphEdge, 0, len(edges))
	for i := range edges {
		out = append(out, store.ReviewGraphEdge{
			FromNode: edges[i].FromNode,
			ToNode:   edges[i].ToNode,
			Label:    edges[i].Label,
			Style:    edges[i].Style,
		})
	}
	return out
}

func auditIncludesReviewers(runs []store.ReviewAuditRun) (includeCodex, includeAgy bool) {
	for i := range runs {
		switch runs[i].NodeKey {
		case reviewwf.NodeKeyCodexFull, store.ReviewerCodex:
			includeCodex = true
		case reviewwf.NodeKeyPlanner, reviewwf.NodeKeyAgyGeneral, store.ReviewerAgy:
			includeAgy = true
		default:
			if strings.HasPrefix(runs[i].NodeKey, "agy:") {
				includeAgy = true
			}
		}
	}
	if !includeCodex && !includeAgy {
		return true, true
	}
	return includeCodex, includeAgy
}

func isDocOrConfigPath(raw string) bool {
	clean := strings.ToLower(path.Clean(strings.ReplaceAll(strings.TrimSpace(raw), "\\", "/")))
	base := path.Base(clean)
	switch base {
	case "license", "license.md", "notice", "changelog", "changelog.md", ".gitignore", ".editorconfig", ".gitattributes":
		return true
	}
	switch path.Ext(clean) {
	case ".md", ".mdx", ".txt", ".rst", ".adoc", ".svg", ".png", ".jpg", ".jpeg", ".gif", ".webp":
		return true
	}
	return false
}

func normalizeCleanPath(raw string) string {
	return path.Clean(strings.ReplaceAll(strings.TrimSpace(raw), "\\", "/"))
}

func fileChangedFromBase(cur, base *store.ReviewFile) bool {
	if cur.AfterSHA != "" || base.AfterSHA != "" {
		return cur.AfterSHA != base.AfterSHA
	}
	return cur.AfterContent != base.AfterContent || cur.UnifiedDiff != base.UnifiedDiff
}

func countLinesSimple(content string) int {
	if content == "" {
		return 0
	}
	n := strings.Count(content, "\n")
	if !strings.HasSuffix(content, "\n") {
		n++
	}
	return n
}

func countChangedLinesBetween(before, after string) int {
	beforeLines := strings.Split(before, "\n")
	afterLines := strings.Split(after, "\n")
	if len(beforeLines) > 0 && beforeLines[len(beforeLines)-1] == "" {
		beforeLines = beforeLines[:len(beforeLines)-1]
	}
	if len(afterLines) > 0 && afterLines[len(afterLines)-1] == "" {
		afterLines = afterLines[:len(afterLines)-1]
	}
	prefix := 0
	for prefix < len(beforeLines) && prefix < len(afterLines) && beforeLines[prefix] == afterLines[prefix] {
		prefix++
	}
	beforeRem := len(beforeLines) - prefix
	afterRem := len(afterLines) - prefix
	suffix := 0
	for suffix < beforeRem && suffix < afterRem &&
		beforeLines[len(beforeLines)-1-suffix] == afterLines[len(afterLines)-1-suffix] {
		suffix++
	}
	return (beforeRem - suffix) + (afterRem - suffix)
}

// PlanAuditGate runs Stage 0 deterministic diff gating, records gate completion and initial edges, and returns candidate bundles/skills.
func (s *Service) PlanAuditGate(ctx context.Context, in reviewwf.PlanAuditGateInput) (reviewwf.AuditGateResult, error) {
	if s.store == nil {
		return reviewwf.AuditGateResult{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	detail, err := s.store.GetReview(ctx, in.ReviewID, in.Revision)
	if err != nil {
		return reviewwf.AuditGateResult{}, err
	}
	auditDetail, err := s.store.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return reviewwf.AuditGateResult{}, err
	}

	var baseByPath map[string]*store.ReviewFile
	isDelta := in.Mode == reviewwf.AuditModeDelta && in.BaseRevision > 0 && in.BaseRevision != in.Revision
	if isDelta {
		baseDetail, baseErr := s.store.GetReview(ctx, in.ReviewID, in.BaseRevision)
		if baseErr == nil {
			baseByPath = make(map[string]*store.ReviewFile, len(baseDetail.Files))
			for i := range baseDetail.Files {
				f := &baseDetail.Files[i]
				baseByPath[normalizeCleanPath(f.Path)] = f
			}
		} else if !errors.Is(baseErr, store.ErrNotFound) {
			return reviewwf.AuditGateResult{}, baseErr
		}
	}

	bundles, _ := reviewwf.BuildReviewFileBundles(detail.Files)
	gateBundles := make([]reviewwf.AuditBundleSummary, 0, len(bundles))
	seenCurrent := make(map[string]struct{}, len(detail.Files))
	var (
		touchedPaths []string
		nonDocFiles  int
		changedLines int
	)
	for i := range bundles {
		bd := &bundles[i]
		filePaths := make([]string, 0, len(bd.Files))
		for j := range bd.Files {
			f := &bd.Files[j]
			clean := normalizeCleanPath(f.Path)
			seenCurrent[clean] = struct{}{}
			filePaths = append(filePaths, f.Path)
			touchedPaths = append(touchedPaths, f.Path)
			if baseByPath != nil {
				baseFile, existed := baseByPath[clean]
				if existed && !fileChangedFromBase(f, baseFile) {
					continue
				}
				if !isDocOrConfigPath(f.Path) {
					nonDocFiles++
				}
				if existed {
					changedLines += countChangedLinesBetween(baseFile.AfterContent, f.AfterContent)
				} else {
					changedLines += f.AddedLines + f.DeletedLines
				}
				continue
			}
			if !isDocOrConfigPath(f.Path) {
				nonDocFiles++
			}
			changedLines += f.AddedLines + f.DeletedLines
		}
		gateBundles = append(gateBundles, reviewwf.AuditBundleSummary{
			ID:           reviewwf.BundleID(bd.Index),
			Name:         bd.Name,
			Files:        filePaths,
			AddedLines:   bd.AddedLines,
			DeletedLines: bd.DeletedLines,
		})
	}
	if baseByPath != nil {
		for clean, baseFile := range baseByPath {
			if _, stillPresent := seenCurrent[clean]; stillPresent {
				continue
			}
			if baseFile.ChangeType == store.FileChangeContext || strings.TrimSpace(baseFile.OmittedReason) != "" || store.IsReviewLockfile(clean) {
				continue
			}
			touchedPaths = append(touchedPaths, baseFile.Path)
			if !isDocOrConfigPath(baseFile.Path) {
				nonDocFiles++
			}
			changedLines += countLinesSimple(baseFile.AfterContent)
		}
	}
	slices.Sort(touchedPaths)
	touchedPaths = slices.Compact(touchedPaths)

	langs := store.CollectReviewLanguages(detail.Files)
	skillFilter := store.ReviewSkillFilter{
		Project:        detail.Review.Project,
		IncludeGeneral: true,
		FilePaths:      touchedPaths,
	}
	switch {
	case len(touchedPaths) == 0:
		skillFilter.LanguageAgnosticOnly = true
	case len(langs) > 0:
		skillFilter.Languages = langs
		skillFilter.IncludeLanguageAgnostic = true
	default:
		skillFilter.LanguageAgnosticOnly = true
	}
	skills, err := s.store.ListReviewSkills(ctx, skillFilter)
	if err != nil {
		return reviewwf.AuditGateResult{}, err
	}
	candidates := make([]reviewwf.AuditSkillCandidate, 0, len(skills))
	for i := range skills {
		sk := &skills[i]
		candidates = append(candidates, reviewwf.AuditSkillCandidate{
			Name:         sk.Name,
			Description:  sk.Description,
			Languages:    slices.Clone(sk.Languages),
			PathPatterns: slices.Clone(sk.PathPatterns),
			Lenses:       slices.Clone(sk.Lenses),
		})
	}

	docsOnly := len(touchedPaths) > 0 && nonDocFiles == 0
	tinyDiff := nonDocFiles <= reviewwf.TinyDiffMaxNonDocFiles && changedLines <= reviewwf.TinyDiffMaxChangedLines
	gate := reviewwf.AuditGateResult{
		NonDocFiles:     nonDocFiles,
		ChangedLines:    changedLines,
		DocsOnly:        docsOnly,
		TinyDiff:        tinyDiff,
		Bundles:         gateBundles,
		CandidateSkills: candidates,
		TouchedPaths:    touchedPaths,
		Languages:       langs,
	}

	includeCodex, includeAgy := auditIncludesReviewers(auditDetail.Runs)
	runs := []store.AuditGraphRunSeed{
		{
			NodeKey:  reviewwf.NodeKeyGate,
			Reviewer: store.ReviewerAgy,
			NodeKind: store.AuditNodeKindGate,
			Label:    "Gate",
			Status:   store.AuditRunStatusCompleted,
		},
	}
	if includeAgy {
		if tinyDiff {
			runs = append(runs,
				store.AuditGraphRunSeed{
					NodeKey:         reviewwf.NodeKeyPlanner,
					Reviewer:        store.ReviewerAgy,
					NodeKind:        store.AuditNodeKindPlanner,
					Label:           "Planner",
					Status:          store.AuditRunStatusSkipped,
					Model:           reviewwf.ModelGeminiNeonHigh,
					ReasoningEffort: reviewwf.EffortHigh,
					SkipReason:      "tiny-diff fast path",
				},
				store.AuditGraphRunSeed{
					NodeKey:         reviewwf.NodeKeyAgyGeneral,
					Reviewer:        store.ReviewerAgy,
					NodeKind:        store.AuditNodeKindReviewer,
					Label:           "Agy General",
					Status:          store.AuditRunStatusQueued,
					Model:           reviewwf.ModelGeminiHeliumHigh,
					ReasoningEffort: reviewwf.EffortHigh,
				},
			)
		} else {
			runs = append(runs, store.AuditGraphRunSeed{
				NodeKey:         reviewwf.NodeKeyPlanner,
				Reviewer:        store.ReviewerAgy,
				NodeKind:        store.AuditNodeKindPlanner,
				Label:           "Planner",
				Status:          store.AuditRunStatusRunning,
				Model:           reviewwf.ModelGeminiNeonHigh,
				ReasoningEffort: reviewwf.EffortHigh,
			})
		}
	}
	edges := toStoreGraphEdges(reviewwf.BuildGraphEdges(tinyDiff, includeCodex, includeAgy, nil, nil))
	updated, err := s.store.UpsertReviewAuditGraphState(ctx, in.ReviewID, in.AuditID, runs, edges, nil)
	if err != nil {
		return reviewwf.AuditGateResult{}, err
	}
	s.publishAuditEvent(ctx, "audit.updated", updated.Audit.ReviewID, updated.Audit.Revision, updated.Audit.ID, updated.Audit.Status, 0, auditPublishOpts{
		detail:       &updated,
		detailLoaded: true,
	})
	return gate, nil
}

// ApplyAuditPlan persists the validated (or fallback) planner output, specialist lens seeds, skipped lenses, and graph edges.
func (s *Service) ApplyAuditPlan(ctx context.Context, in reviewwf.ApplyAuditPlanInput) error {
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	auditDetail, err := s.store.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return err
	}
	includeCodex, includeAgy := auditIncludesReviewers(auditDetail.Runs)

	var seeds []store.AuditGraphRunSeed
	if includeAgy {
		if in.Gate.TinyDiff {
			seeds = append(seeds, store.AuditGraphRunSeed{
				NodeKey:         reviewwf.NodeKeyAgyGeneral,
				Reviewer:        store.ReviewerAgy,
				NodeKind:        store.AuditNodeKindReviewer,
				Label:           "Agy General",
				Status:          store.AuditRunStatusQueued,
				Model:           reviewwf.ModelGeminiHeliumHigh,
				ReasoningEffort: reviewwf.EffortHigh,
			})
		} else {
			plannerStatus := store.AuditRunStatusCompleted
			skipReason := ""
			if in.PlannerError != "" || in.Plan.PlannerUsedFallback {
				skipReason = cmp.Or(strings.TrimSpace(in.PlannerError), "fallback plan used")
			}
			seeds = append(seeds, store.AuditGraphRunSeed{
				NodeKey:         reviewwf.NodeKeyPlanner,
				Reviewer:        store.ReviewerAgy,
				NodeKind:        store.AuditNodeKindPlanner,
				Label:           "Planner",
				Status:          plannerStatus,
				Model:           reviewwf.ModelGeminiNeonHigh,
				ReasoningEffort: reviewwf.EffortHigh,
				SkipReason:      skipReason,
			})
			for i := range in.Plan.Selected {
				spec := reviewwf.SpecialistNodeSpec(&in.Plan.Selected[i])
				seeds = append(seeds, store.AuditGraphRunSeed{
					NodeKey:         spec.NodeKey,
					Reviewer:        store.ReviewerAgy,
					NodeKind:        store.AuditNodeKindSpecialist,
					Label:           spec.Label,
					Status:          store.AuditRunStatusQueued,
					Model:           spec.Model,
					ReasoningEffort: spec.ReasoningEffort,
					FocusMD:         spec.FocusMD,
					TargetBundles:   slices.Clone(spec.TargetBundles),
					AssignedSkills:  slices.Clone(spec.AssignedSkills),
				})
			}
			for i := range in.Plan.Skipped {
				sk := &in.Plan.Skipped[i]
				lensSpec, _ := reviewwf.LookupSpecialistLens(sk.Lens)
				seeds = append(seeds, store.AuditGraphRunSeed{
					NodeKey:    cmp.Or(sk.NodeKey, lensSpec.NodeKey),
					Reviewer:   store.ReviewerAgy,
					NodeKind:   store.AuditNodeKindSpecialist,
					Label:      cmp.Or(lensSpec.Label, sk.Lens),
					Status:     store.AuditRunStatusSkipped,
					SkipReason: cmp.Or(strings.TrimSpace(sk.Reason), "not selected by planner"),
				})
			}
		}
	}

	planJSON, err := json.Marshal(in.Plan)
	if err != nil {
		return fmt.Errorf("marshal audit plan: %w", err)
	}
	edges := toStoreGraphEdges(reviewwf.BuildGraphEdges(in.Gate.TinyDiff, includeCodex, includeAgy, in.Plan.Selected, in.Plan.Skipped))
	updated, err := s.store.UpsertReviewAuditGraphState(ctx, in.ReviewID, in.AuditID, seeds, edges, planJSON)
	if err != nil {
		return err
	}
	if !in.Gate.TinyDiff && includeAgy {
		stage := "Planned"
		errMsg := ""
		if in.PlannerError != "" {
			stage = "Fallback plan applied"
			errMsg = in.PlannerError
		}
		if _, updErr := s.store.UpdateReviewAuditRunStatus(ctx, &store.UpdateReviewAuditRunInput{
			ReviewID:     in.ReviewID,
			AuditID:      in.AuditID,
			NodeKey:      reviewwf.NodeKeyPlanner,
			Reviewer:     store.ReviewerAgy,
			Status:       store.AuditRunStatusCompleted,
			StageMessage: stage,
			SessionID:    in.PlannerSessionID,
			ErrorMessage: errMsg,
		}); updErr != nil {
			return updErr
		}
	}
	s.publishAuditEvent(ctx, "audit.updated", updated.Audit.ReviewID, updated.Audit.Revision, updated.Audit.ID, updated.Audit.Status, 0, auditPublishOpts{})
	return nil
}

// ValidateAuditAnchors performs deterministic Go verification of finding paths, line bounds, and snippet matches.
func (s *Service) ValidateAuditAnchors(ctx context.Context, in reviewwf.ValidateAnchorsInput) (reviewwf.AnchorValidationResult, error) {
	if s.store == nil {
		return reviewwf.AnchorValidationResult{}, httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	auditDetail, err := s.store.GetReviewAudit(ctx, in.ReviewID, in.AuditID)
	if err != nil {
		return reviewwf.AnchorValidationResult{}, err
	}
	if len(auditDetail.Findings) == 0 {
		return reviewwf.AnchorValidationResult{}, nil
	}
	rev := cmp.Or(in.Revision, auditDetail.Audit.Revision)
	revDetail, err := s.store.GetReview(ctx, in.ReviewID, rev)
	if err != nil {
		return reviewwf.AnchorValidationResult{}, err
	}
	filesByPath := make(map[string]store.ReviewFile, len(revDetail.Files))
	for i := range revDetail.Files {
		f := &revDetail.Files[i]
		clean := path.Clean(strings.ReplaceAll(strings.TrimSpace(f.Path), "\\", "/"))
		filesByPath[clean] = *f
	}

	verified := make(map[int64]bool, len(auditDetail.Findings))
	var res reviewwf.AnchorValidationResult
	res.TotalFindings = len(auditDetail.Findings)
	for i := range auditDetail.Findings {
		ok := verifyFindingAnchor(&auditDetail.Findings[i], filesByPath)
		verified[auditDetail.Findings[i].ID] = ok
		if ok {
			res.VerifiedCount++
		} else {
			res.UnverifiedCount++
		}
	}
	if err := s.store.SetReviewFindingAnchorVerifications(ctx, in.ReviewID, in.AuditID, verified); err != nil {
		return reviewwf.AnchorValidationResult{}, err
	}
	return res, nil
}

func verifyFindingAnchor(f *store.ReviewFinding, filesByPath map[string]store.ReviewFile) bool {
	cleanPath := strings.TrimSpace(f.FilePath)
	if cleanPath == "" {
		return f.Side == "" || f.Side == store.SideGeneral
	}
	normPath := path.Clean(strings.ReplaceAll(cleanPath, "\\", "/"))
	file, ok := filesByPath[normPath]
	if !ok {
		return false
	}
	if f.Side == store.SideGeneral {
		return true
	}
	content := file.AfterContent
	if f.Side == store.SideBefore {
		content = file.BeforeContent
	}
	lines := strings.Split(content, "\n")
	if len(lines) > 0 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	if len(lines) == 0 {
		return false
	}
	startLine := f.StartLine
	endLine := cmp.Or(f.EndLine, startLine)
	if startLine < 1 || endLine < startLine || endLine > len(lines) {
		return false
	}
	snippet := normalizeWS(f.CodeSnippet)
	if snippet == "" {
		return true
	}
	winStart := max(0, startLine-1-2)
	winEnd := min(len(lines), endLine+2)
	window := normalizeWS(strings.Join(lines[winStart:winEnd], "\n"))
	return strings.Contains(window, snippet)
}

func normalizeWS(raw string) string {
	return strings.Join(strings.Fields(raw), " ")
}

// ApplyAuditSynthesis persists Stage 2 duplicate clusters, agreement badges, and auto-dismissals.
func (s *Service) ApplyAuditSynthesis(ctx context.Context, in reviewwf.ApplyAuditSynthesisInput) error {
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	clusters := make([]store.SynthesisClusterInput, 0, len(in.Result.Clusters))
	for i := range in.Result.Clusters {
		c := &in.Result.Clusters[i]
		clusters = append(clusters, store.SynthesisClusterInput{
			CanonicalFindingID: c.CanonicalFindingID,
			DuplicateIDs:       slices.Clone(c.DuplicateIDs),
			FoundByNodes:       slices.Clone(c.FoundByNodes),
		})
	}
	dismissals := make([]store.SynthesisDismissalInput, 0, len(in.Result.Dismissals))
	for i := range in.Result.Dismissals {
		d := &in.Result.Dismissals[i]
		dismissals = append(dismissals, store.SynthesisDismissalInput{
			FindingID: d.FindingID,
			Reason:    d.Reason,
		})
	}
	updated, err := s.store.ApplyReviewAuditSynthesis(ctx, &store.ApplyReviewAuditSynthesisInput{
		ReviewID:      in.ReviewID,
		AuditID:       in.AuditID,
		NodeKey:       reviewwf.NodeKeySynthesizer,
		SessionID:     in.Result.SessionID,
		SummaryMD:     in.Result.SummaryMD,
		Clusters:      clusters,
		Dismissals:    dismissals,
		FailedMessage: in.Result.FailedMessage,
	})
	if err != nil {
		return err
	}
	s.publishAuditEvent(ctx, "audit.updated", updated.Audit.ReviewID, updated.Audit.Revision, updated.Audit.ID, updated.Audit.Status, 0, auditPublishOpts{
		detail:       &updated,
		detailLoaded: true,
	})
	return nil
}

// SkipAuditSynthesizer marks the synthesizer node skipped when Pass 1 produced zero raw findings.
func (s *Service) SkipAuditSynthesizer(ctx context.Context, in reviewwf.SkipSynthesizerInput) error {
	if s.store == nil {
		return httpx.ServiceUnavailableError{Msg: "store unavailable"}
	}
	updated, err := s.store.SkipReviewAuditRun(ctx, in.ReviewID, in.AuditID, reviewwf.NodeKeySynthesizer, cmp.Or(strings.TrimSpace(in.Reason), "no raw findings"))
	if err != nil {
		return err
	}
	s.publishAuditEvent(ctx, "audit.updated", updated.Audit.ReviewID, updated.Audit.Revision, updated.Audit.ID, updated.Audit.Status, 0, auditPublishOpts{
		detail:       &updated,
		detailLoaded: true,
	})
	return nil
}
