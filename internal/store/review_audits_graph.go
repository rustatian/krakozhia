package store

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/jackc/pgx/v5"
)

// Audit graph node kind values stored in review_audit_runs.node_kind.
const (
	AuditNodeKindGate        = "gate"
	AuditNodeKindPlanner     = "planner"
	AuditNodeKindReviewer    = "reviewer"
	AuditNodeKindSpecialist  = "specialist"
	AuditNodeKindSynthesizer = "synthesizer"

	maxAuditNodeKeyLen = 64
)

// ReviewGraphEdge defines one directed edge in a review audit execution graph.
type ReviewGraphEdge struct {
	FromNode string `json:"from_node"`
	ToNode   string `json:"to_node"`
	Label    string `json:"label,omitempty"`
	Style    string `json:"style,omitempty"`
}

// AuditGraphRunSeed describes one node row inserted or updated in review_audit_runs.
type AuditGraphRunSeed struct {
	NodeKey         string
	Reviewer        string
	NodeKind        string
	Label           string
	Status          string
	Model           string
	ReasoningEffort string
	FocusMD         string
	TargetBundles   []string
	AssignedSkills  []string
	SkipReason      string
}

// SynthesisClusterInput merges duplicate raw findings into one canonical finding and records multi-node agreement.
type SynthesisClusterInput struct {
	CanonicalFindingID int64    `json:"canonical_finding_id"`
	DuplicateIDs       []int64  `json:"duplicate_ids,omitempty"`
	FoundByNodes       []string `json:"found_by_nodes,omitempty"`
}

// SynthesisDismissalInput auto-dismisses one noisy or unrecoverable raw finding while preserving the row.
type SynthesisDismissalInput struct {
	FindingID int64  `json:"finding_id"`
	Reason    string `json:"reason"`
}

// ApplyReviewAuditSynthesisInput persists Stage 2 duplicate clusters, agreement badges, and auto-dismissals.
type ApplyReviewAuditSynthesisInput struct {
	ReviewID      string
	AuditID       string
	NodeKey       string
	SessionID     string
	SummaryMD     string
	Clusters      []SynthesisClusterInput
	Dismissals    []SynthesisDismissalInput
	FailedMessage string
}

// NormalizeAuditNodeKey validates and canonicalizes a graph node identifier (for example "agy:correctness-security").
func NormalizeAuditNodeKey(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(raw))
	if clean == "" || len(clean) > maxAuditNodeKeyLen {
		return "", fmt.Errorf("%w: invalid audit node_key %q", ErrInvalidInput, raw)
	}
	for _, r := range clean {
		ok := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == ':' || r == '-' || r == '_'
		if !ok {
			return "", fmt.Errorf("%w: invalid audit node_key %q", ErrInvalidInput, raw)
		}
	}
	return clean, nil
}

func normalizeAuditNodeKind(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(cmp.Or(raw, AuditNodeKindReviewer)))
	switch clean {
	case AuditNodeKindGate, AuditNodeKindPlanner, AuditNodeKindReviewer, AuditNodeKindSpecialist, AuditNodeKindSynthesizer:
		return clean, nil
	default:
		return "", fmt.Errorf("%w: invalid audit node_kind %q", ErrInvalidInput, raw)
	}
}

func normalizeAuditRunStatus(raw string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(cmp.Or(raw, AuditRunStatusQueued)))
	switch clean {
	case AuditRunStatusQueued, AuditRunStatusRunning, AuditRunStatusCompleted, AuditRunStatusFailed, AuditRunStatusCancelled, AuditRunStatusSkipped:
		return clean, nil
	default:
		return "", fmt.Errorf("%w: invalid run status %q", ErrInvalidInput, raw)
	}
}

func resolveNodeKeyAndReviewer(nodeKeyRaw, reviewerRaw string) (nodeKey, reviewer string, err error) {
	nk := strings.TrimSpace(nodeKeyRaw)
	rv := strings.TrimSpace(reviewerRaw)
	if nk == "" {
		if rv == "" {
			return "", "", fmt.Errorf("%w: node_key or reviewer is required", ErrInvalidInput)
		}
		rvNorm, rErr := NormalizeReviewerName(rv)
		if rErr != nil {
			return "", "", rErr
		}
		return rvNorm, rvNorm, nil
	}
	nkNorm, nErr := NormalizeAuditNodeKey(nk)
	if nErr != nil {
		return "", "", nErr
	}
	if rv == "" {
		if prefix, _, ok := strings.Cut(nkNorm, ":"); ok && prefix != "" {
			rv = prefix
		} else {
			rv = nkNorm
		}
	}
	rvNorm, rErr := NormalizeReviewerName(rv)
	if rErr != nil {
		return "", "", rErr
	}
	return nkNorm, rvNorm, nil
}

func isReviewExecutionNodeKind(kind string) bool {
	switch kind {
	case AuditNodeKindReviewer, AuditNodeKindSpecialist, "":
		return true
	default:
		return false
	}
}

func marshalGraphEdges(edges []ReviewGraphEdge) ([]byte, error) {
	if len(edges) == 0 {
		return []byte("[]"), nil
	}
	return json.Marshal(edges)
}

func decodeGraphEdges(raw []byte) ([]ReviewGraphEdge, error) {
	if len(raw) == 0 {
		return []ReviewGraphEdge{}, nil
	}
	var out []ReviewGraphEdge
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, err
	}
	if out == nil {
		return []ReviewGraphEdge{}, nil
	}
	return out, nil
}

func nonNilStrings(in []string) []string {
	if len(in) == 0 {
		return []string{}
	}
	return slices.Clone(in)
}

func upsertAuditRunSeedTx(ctx context.Context, tx pgx.Tx, auditID string, seed *AuditGraphRunSeed) error {
	nodeKey, reviewer, err := resolveNodeKeyAndReviewer(seed.NodeKey, seed.Reviewer)
	if err != nil {
		return err
	}
	nodeKind, err := normalizeAuditNodeKind(seed.NodeKind)
	if err != nil {
		return err
	}
	status, err := normalizeAuditRunStatus(seed.Status)
	if err != nil {
		return err
	}
	label := cmp.Or(strings.TrimSpace(seed.Label), nodeKey)
	_, err = tx.Exec(ctx, `
		INSERT INTO review_audit_runs (
			audit_id, reviewer, node_key, node_kind, label, status,
			model, reasoning_effort, focus_md, target_bundles, assigned_skills, skip_reason,
			started_at, finished_at
		)
		VALUES (
			$1, $2, $3, $4, $5, $6,
			$7, $8, $9, $10, $11, $12,
			CASE WHEN $6 IN ('running', 'completed', 'failed') THEN NOW() ELSE NULL END,
			CASE WHEN $6 IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE NULL END
		)
		ON CONFLICT (audit_id, node_key) DO UPDATE SET
			reviewer = EXCLUDED.reviewer,
			node_kind = EXCLUDED.node_kind,
			label = CASE WHEN EXCLUDED.label <> '' THEN EXCLUDED.label ELSE review_audit_runs.label END,
			model = CASE WHEN EXCLUDED.model <> '' THEN EXCLUDED.model ELSE review_audit_runs.model END,
			reasoning_effort = CASE WHEN EXCLUDED.reasoning_effort <> '' THEN EXCLUDED.reasoning_effort ELSE review_audit_runs.reasoning_effort END,
			focus_md = CASE WHEN EXCLUDED.focus_md <> '' THEN EXCLUDED.focus_md ELSE review_audit_runs.focus_md END,
			target_bundles = CASE WHEN cardinality(EXCLUDED.target_bundles) > 0 THEN EXCLUDED.target_bundles ELSE review_audit_runs.target_bundles END,
			assigned_skills = CASE WHEN cardinality(EXCLUDED.assigned_skills) > 0 THEN EXCLUDED.assigned_skills ELSE review_audit_runs.assigned_skills END,
			skip_reason = CASE WHEN EXCLUDED.status = 'skipped' THEN EXCLUDED.skip_reason ELSE review_audit_runs.skip_reason END,
			status = CASE WHEN review_audit_runs.status = 'queued' THEN EXCLUDED.status ELSE review_audit_runs.status END,
			started_at = CASE WHEN review_audit_runs.status = 'queued' AND EXCLUDED.status IN ('running', 'completed', 'failed') THEN COALESCE(review_audit_runs.started_at, NOW()) ELSE review_audit_runs.started_at END,
			finished_at = CASE WHEN review_audit_runs.status = 'queued' AND EXCLUDED.status IN ('completed', 'failed', 'cancelled', 'skipped') THEN NOW() ELSE review_audit_runs.finished_at END,
			updated_at = NOW()`,
		auditID, reviewer, nodeKey, nodeKind, label, status,
		strings.TrimSpace(seed.Model), strings.TrimSpace(seed.ReasoningEffort), strings.TrimSpace(seed.FocusMD),
		nonNilStrings(seed.TargetBundles), nonNilStrings(seed.AssignedSkills), sanitizeAuditError(seed.SkipReason),
	)
	return err
}

// UpsertReviewAuditGraphState updates graph edges/plan metadata and upserts graph node rows without clobbering active or completed runs.
func (s *Store) UpsertReviewAuditGraphState(
	ctx context.Context,
	reviewID string,
	auditID string,
	runs []AuditGraphRunSeed,
	edges []ReviewGraphEdge,
	planJSON []byte,
) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if auditStatus == AuditStatusCancelled {
		return loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	}

	var edgesJSON []byte
	if edges != nil {
		edgesJSON, err = marshalGraphEdges(edges)
		if err != nil {
			return ReviewAuditDetail{}, fmt.Errorf("marshal graph_edges_json: %w", err)
		}
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits
		SET graph_edges_json = CASE WHEN $2::jsonb IS NOT NULL THEN $2::jsonb ELSE graph_edges_json END,
		    plan_json = CASE WHEN $3::jsonb IS NOT NULL THEN $3::jsonb ELSE plan_json END,
		    updated_at = NOW()
		WHERE id = $1`, cleanAudit, edgesJSON, nullIfEmptyJSON(planJSON)); err != nil {
		return ReviewAuditDetail{}, err
	}
	for i := range runs {
		if err := upsertAuditRunSeedTx(ctx, tx, cleanAudit, &runs[i]); err != nil {
			return ReviewAuditDetail{}, err
		}
	}
	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

func nullIfEmptyJSON(raw []byte) []byte {
	if len(raw) == 0 {
		return nil
	}
	return raw
}

// SkipReviewAuditRun marks one graph node skipped with a short reason.
func (s *Store) SkipReviewAuditRun(ctx context.Context, reviewID, auditID, nodeKey, skipReason string) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	cleanNode, err := NormalizeAuditNodeKey(nodeKey)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if auditStatus == AuditStatusCancelled {
		return loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	}
	tag, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3,
		    stage_message = 'Skipped',
		    skip_reason = $4,
		    error_message = '',
		    finished_at = NOW(),
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		cleanAudit, cleanNode, AuditRunStatusSkipped, sanitizeAuditError(skipReason))
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if tag.RowsAffected() == 0 {
		return ReviewAuditDetail{}, ErrNotFound
	}
	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// SetReviewFindingAnchorVerifications records deterministic Go anchor verification results on raw findings.
func (s *Store) SetReviewFindingAnchorVerifications(ctx context.Context, reviewID, auditID string, verified map[int64]bool) error {
	cleanReview := strings.TrimSpace(reviewID)
	cleanAudit := strings.TrimSpace(auditID)
	if cleanReview == "" || cleanAudit == "" {
		return fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	if len(verified) == 0 {
		return nil
	}
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var exists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE)`,
		cleanAudit, cleanReview).Scan(&exists); err != nil {
		return err
	}
	if !exists {
		return ErrNotFound
	}
	for findingID, ok := range verified {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET anchor_verified = $3, updated_at = NOW()
			WHERE id = $1 AND audit_id = $2`, findingID, cleanAudit, ok); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// ApplyReviewAuditSynthesis validates and persists Stage 2 duplicate clusters, found_by_nodes agreement, and auto-dismissals.
func (s *Store) ApplyReviewAuditSynthesis(ctx context.Context, in *ApplyReviewAuditSynthesisInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: synthesis input is required", ErrInvalidInput)
	}
	cleanReview := strings.TrimSpace(in.ReviewID)
	cleanAudit := strings.TrimSpace(in.AuditID)
	nodeKey := cmp.Or(strings.TrimSpace(in.NodeKey), AuditNodeKindSynthesizer)
	cleanNode, err := NormalizeAuditNodeKey(nodeKey)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if cleanReview == "" || cleanAudit == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		cleanAudit, cleanReview).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if auditStatus == AuditStatusCancelled {
		return loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	}

	if strings.TrimSpace(in.FailedMessage) != "" {
		errMsg := sanitizeAuditError(in.FailedMessage)
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET status = $3,
			    stage_message = 'Failed',
			    session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
			    summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
			    error_message = $6,
			    started_at = COALESCE(started_at, NOW()),
			    finished_at = NOW(),
			    updated_at = NOW()
			WHERE audit_id = $1 AND node_key = $2`,
			cleanAudit, cleanNode, AuditRunStatusFailed,
			strings.TrimSpace(in.SessionID), strings.TrimSpace(normalizeEscapedNamespaces(in.SummaryMD)), errMsg); err != nil {
			return ReviewAuditDetail{}, err
		}
		detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		if err := tx.Commit(ctx); err != nil {
			return ReviewAuditDetail{}, err
		}
		return detail, nil
	}

	findings, err := listReviewFindingsTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	findingNode := make(map[int64]string, len(findings))
	findingProtected := make(map[int64]bool, len(findings))
	keptDuplicate := make(map[int64]bool)
	findingDecision := make(map[int64]string, len(findings))
	sortedIDs := make([]int64, 0, len(findings))
	for i := range findings {
		f := &findings[i]
		sortedIDs = append(sortedIDs, f.ID)
		findingNode[f.ID] = cmp.Or(f.NodeKey, f.Reviewer)
		findingDecision[f.ID] = f.HumanDecision
		if f.HumanDecision != FindingHumanPending || f.TriageStatus == FindingTriageConfirmed || f.TriageStatus == FindingTriageDisputed {
			findingProtected[f.ID] = true
			if f.DuplicateOfID != nil {
				keptDuplicate[f.ID] = true
			}
		}
	}
	slices.Sort(sortedIDs)

	// Validate all cluster and dismissal IDs up front before mutating any row.
	for _, cl := range in.Clusters {
		if _, ok := findingNode[cl.CanonicalFindingID]; !ok {
			return ReviewAuditDetail{}, fmt.Errorf("%w: canonical finding %d does not belong to audit %s", ErrInvalidInput, cl.CanonicalFindingID, cleanAudit)
		}
		for _, dupID := range cl.DuplicateIDs {
			if _, ok := findingNode[dupID]; !ok {
				return ReviewAuditDetail{}, fmt.Errorf("%w: duplicate finding %d does not belong to audit %s", ErrInvalidInput, dupID, cleanAudit)
			}
		}
	}
	for _, dis := range in.Dismissals {
		if _, ok := findingNode[dis.FindingID]; !ok {
			return ReviewAuditDetail{}, fmt.Errorf("%w: dismissed finding %d does not belong to audit %s", ErrInvalidInput, dis.FindingID, cleanAudit)
		}
	}

	// Replace prior automatic duplicate links atomically while preserving manual triage and human decisions.
	if _, err := tx.Exec(ctx, `
		UPDATE review_findings
		SET duplicate_of_id = NULL, updated_at = NOW()
		WHERE audit_id = $1
		  AND duplicate_of_id IS NOT NULL
		  AND human_decision = 'pending'
		  AND triage_status IN ('pending', 'dismissed')`, cleanAudit); err != nil {
		return ReviewAuditDetail{}, err
	}

	// Collect raw duplicate edges without clobbering earlier cluster assignments or protected findings.
	rawDupOf := make(map[int64]int64)
	clusterCanonicals := make(map[int64]struct{}, len(in.Clusters))
	for _, cl := range in.Clusters {
		if keptDuplicate[cl.CanonicalFindingID] {
			continue
		}
		clusterCanonicals[cl.CanonicalFindingID] = struct{}{}
		for _, dupID := range cl.DuplicateIDs {
			if dupID == cl.CanonicalFindingID || findingProtected[dupID] {
				continue
			}
			if _, assigned := rawDupOf[dupID]; assigned {
				continue
			}
			rawDupOf[dupID] = cl.CanonicalFindingID
		}
	}

	// Flatten chains and break any cycle deterministically into a fresh map (never mutating while ranging).
	dupOf := make(map[int64]int64, len(rawDupOf))
	for _, id := range sortedIDs {
		if _, isDup := rawDupOf[id]; !isDup {
			continue
		}
		var (
			chain []int64
			root  int64
		)
		seen := make(map[int64]int)
		cur := id
		for {
			if idx, hit := seen[cur]; hit {
				// Cycle detected: elect the smallest finding ID in the cycle as the canonical root.
				cycleRoot := cur
				for _, cid := range chain[idx:] {
					if cid < cycleRoot {
						cycleRoot = cid
					}
				}
				root = cycleRoot
				break
			}
			seen[cur] = len(chain)
			chain = append(chain, cur)
			next, ok := rawDupOf[cur]
			if !ok {
				root = cur
				break
			}
			cur = next
		}
		if id != root && !findingProtected[id] {
			dupOf[id] = root
		}
	}

	// Derive found_by_nodes strictly from stored canonical and accepted duplicate finding nodes.
	foundBy := make(map[int64][]string, len(sortedIDs))
	for _, id := range sortedIDs {
		if nk := findingNode[id]; nk != "" {
			foundBy[id] = []string{nk}
		} else {
			foundBy[id] = []string{}
		}
	}
	canonRoots := make(map[int64]struct{}, len(clusterCanonicals))
	for canonID := range clusterCanonicals {
		if _, isDup := dupOf[canonID]; !isDup {
			canonRoots[canonID] = struct{}{}
		}
	}
	for _, dupID := range sortedIDs {
		canonID, isDup := dupOf[dupID]
		if !isDup {
			continue
		}
		canonRoots[canonID] = struct{}{}
		if dupNode := findingNode[dupID]; dupNode != "" {
			foundBy[canonID] = append(foundBy[canonID], dupNode)
		}
	}
	for _, id := range sortedIDs {
		nodes := foundBy[id]
		if len(nodes) > 1 {
			slices.Sort(nodes)
			foundBy[id] = slices.Compact(nodes)
		}
	}

	for _, id := range sortedIDs {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings SET found_by_nodes = $3, updated_at = NOW()
			WHERE id = $1 AND audit_id = $2`, id, cleanAudit, foundBy[id]); err != nil {
			return ReviewAuditDetail{}, err
		}
	}
	for _, dupID := range sortedIDs {
		canonID, isDup := dupOf[dupID]
		if !isDup {
			continue
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings SET duplicate_of_id = $3, updated_at = NOW()
			WHERE id = $1 AND audit_id = $2 AND human_decision = 'pending'`, dupID, cleanAudit, canonID); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	for _, dis := range in.Dismissals {
		if _, isCanon := canonRoots[dis.FindingID]; isCanon {
			continue
		}
		if findingDecision[dis.FindingID] != FindingHumanPending {
			continue
		}
		reason := sanitizeAuditError(cmp.Or(strings.TrimSpace(dis.Reason), "auto-dismissed during synthesis"))
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET triage_status = CASE WHEN triage_status = 'pending' THEN $3 ELSE triage_status END,
			    main_agent_note = CASE WHEN main_agent_note = '' THEN $4 ELSE main_agent_note END,
			    updated_at = NOW()
			WHERE id = $1 AND audit_id = $2`,
			dis.FindingID, cleanAudit, FindingTriageDismissed, reason); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_audit_runs
		SET status = $3,
		    stage_message = 'Completed',
		    session_id = CASE WHEN $4 <> '' THEN $4 ELSE session_id END,
		    summary_md = CASE WHEN $5 <> '' THEN $5 ELSE summary_md END,
		    error_message = '',
		    started_at = COALESCE(started_at, NOW()),
		    finished_at = NOW(),
		    updated_at = NOW()
		WHERE audit_id = $1 AND node_key = $2`,
		cleanAudit, cleanNode, AuditRunStatusCompleted,
		strings.TrimSpace(in.SessionID), strings.TrimSpace(normalizeEscapedNamespaces(in.SummaryMD))); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, cleanAudit)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}
