package store

import (
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/jackc/pgx/v5"
)

// ReviewFindingTriageDecision records the main agent's verdict for one finding during triage.
type ReviewFindingTriageDecision struct {
	FindingID     int64  `json:"finding_id"`
	TriageStatus  string `json:"triage_status"`
	Likelihood    string `json:"likelihood,omitempty"`
	DuplicateOfID *int64 `json:"duplicate_of_id,omitempty"`
	MainAgentNote string `json:"main_agent_note,omitempty"`
}

// TriageReviewFindingsInput submits the main implementing agent's triage summary and per-finding verdicts.
type TriageReviewFindingsInput struct {
	ReviewID  string
	AuditID   string
	SummaryMD string
	Decisions []ReviewFindingTriageDecision
}

// SubmitReviewFixPlanInput records the human's approved fix selections for an audit.
type SubmitReviewFixPlanInput struct {
	ReviewID           string
	AuditID            string
	ApprovedFindingIDs []int64
}

// SetReviewFindingDecisionInput updates one primary finding's human fix-queue decision.
type SetReviewFindingDecisionInput struct {
	ReviewID  string
	AuditID   string
	FindingID int64
	Decision  string
}

// TriageReviewFindings saves the main agent's per-finding verdicts and advances the audit to awaiting_human.
func (s *Store) TriageReviewFindings(ctx context.Context, in *TriageReviewFindingsInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: triage input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	if reviewID == "" || auditID == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}
	summaryMD := strings.TrimSpace(normalizeEscapedNamespaces(in.SummaryMD))
	if err := scanLabeledSecrets("triage_summary_md", summaryMD); err != nil {
		return ReviewAuditDetail{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	switch auditStatus {
	case AuditStatusCancelled, AuditStatusFailed, AuditStatusFixesApproved, AuditStatusCompleted:
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot triage audit in %s status", ErrConflict, auditStatus)
	}

	validIDs, err := loadAuditFindingIDSetTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}

	// Validate every decision and duplicate pointer before mutating rows.
	dupTargets := make(map[int64]int64, len(in.Decisions))
	for i := range in.Decisions {
		d := &in.Decisions[i]
		if _, ok := validIDs[d.FindingID]; !ok {
			return ReviewAuditDetail{}, fmt.Errorf("%w: finding %d does not belong to audit %s", ErrInvalidInput, d.FindingID, auditID)
		}
		switch strings.ToLower(strings.TrimSpace(d.TriageStatus)) {
		case FindingTriageConfirmed, FindingTriageDismissed:
		default:
			return ReviewAuditDetail{}, fmt.Errorf("%w: finding %d triage_status must be confirmed or dismissed", ErrInvalidInput, d.FindingID)
		}
		note := strings.TrimSpace(normalizeEscapedNamespaces(d.MainAgentNote))
		if err := scanLabeledSecrets("main_agent_note", note); err != nil {
			return ReviewAuditDetail{}, err
		}
		if d.DuplicateOfID != nil {
			target := *d.DuplicateOfID
			if target == d.FindingID {
				return ReviewAuditDetail{}, fmt.Errorf("%w: finding %d cannot duplicate itself", ErrInvalidInput, d.FindingID)
			}
			if _, ok := validIDs[target]; !ok {
				return ReviewAuditDetail{}, fmt.Errorf("%w: duplicate_of_id %d does not belong to audit %s", ErrInvalidInput, target, auditID)
			}
			dupTargets[d.FindingID] = target
		}
	}
	for id, target := range dupTargets {
		if _, nested := dupTargets[target]; nested {
			return ReviewAuditDetail{}, fmt.Errorf("%w: finding %d duplicate_of_id %d cannot chain to another duplicate", ErrInvalidInput, id, target)
		}
	}

	for i := range in.Decisions {
		d := &in.Decisions[i]
		cleanStatus := strings.ToLower(strings.TrimSpace(d.TriageStatus))
		note := strings.TrimSpace(normalizeEscapedNamespaces(d.MainAgentNote))
		var cleanLikelihood string
		if strings.TrimSpace(d.Likelihood) != "" {
			cleanLikelihood = normalizeFindingLikelihood(d.Likelihood)
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET triage_status = $2,
			    likelihood = CASE WHEN $3 <> '' THEN $3 ELSE likelihood END,
			    duplicate_of_id = $4,
			    main_agent_note = $5,
			    updated_at = NOW()
			WHERE id = $1 AND audit_id = $6`,
			d.FindingID, cleanStatus, cleanLikelihood, d.DuplicateOfID, note, auditID); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_audits
		SET status = $2,
		    error_message = '',
		    triage_summary_md = CASE WHEN $3 <> '' THEN $3 ELSE triage_summary_md END,
		    updated_at = NOW()
		WHERE id = $1`,
		auditID, AuditStatusAwaitingHuman, summaryMD); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// SetReviewFindingHumanDecision persists a single primary finding's fix-queue decision (pending, approved, or rejected).
func (s *Store) SetReviewFindingHumanDecision(ctx context.Context, in *SetReviewFindingDecisionInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: decision input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	if reviewID == "" || auditID == "" || in.FindingID <= 0 {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id, audit_id, and positive finding_id are required", ErrInvalidInput)
	}
	decision := strings.ToLower(strings.TrimSpace(in.Decision))
	switch decision {
	case FindingHumanPending, FindingHumanApproved, FindingHumanRejected:
	default:
		return ReviewAuditDetail{}, fmt.Errorf("%w: decision must be pending, approved, or rejected", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if IsTerminalAuditStatus(auditStatus) || auditStatus == AuditStatusFixesApproved {
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot update finding decision on %s audit", ErrConflict, auditStatus)
	}

	var duplicateOfID *int64
	err = tx.QueryRow(ctx, `
		SELECT duplicate_of_id
		FROM review_findings
		WHERE id = $1 AND audit_id = $2 AND review_id = $3
		FOR UPDATE`, in.FindingID, auditID, reviewID).Scan(&duplicateOfID)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if duplicateOfID != nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot set fix-queue decision on duplicate finding %d", ErrInvalidInput, in.FindingID)
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_findings
		SET human_decision = $2,
		    fixed_in_revision = CASE WHEN $2 = $3 THEN 0 ELSE fixed_in_revision END,
		    updated_at = NOW()
		WHERE id = $1`, in.FindingID, decision, FindingHumanApproved); err != nil {
		return ReviewAuditDetail{}, err
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits SET updated_at = NOW() WHERE id = $1`, auditID); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// SubmitReviewFixPlan saves the human's approved and rejected fix choices and advances the audit.
func (s *Store) SubmitReviewFixPlan(ctx context.Context, in *SubmitReviewFixPlanInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: fix plan input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	if reviewID == "" || auditID == "" {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id and audit_id are required", ErrInvalidInput)
	}

	approvedSet := make(map[int64]struct{}, len(in.ApprovedFindingIDs))
	approvedIDs := make([]int64, 0, len(in.ApprovedFindingIDs))
	for _, id := range in.ApprovedFindingIDs {
		if id <= 0 {
			return ReviewAuditDetail{}, fmt.Errorf("%w: finding IDs must be positive", ErrInvalidInput)
		}
		if _, dup := approvedSet[id]; !dup {
			approvedSet[id] = struct{}{}
			approvedIDs = append(approvedIDs, id)
		}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if IsTerminalAuditStatus(auditStatus) || auditStatus == AuditStatusFixesApproved {
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot submit fix plan for %s audit", ErrConflict, auditStatus)
	}

	validIDs, err := loadAuditFindingIDSetTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	for _, id := range approvedIDs {
		if _, ok := validIDs[id]; !ok {
			return ReviewAuditDetail{}, fmt.Errorf("%w: finding %d does not belong to audit %s", ErrInvalidInput, id, auditID)
		}
	}

	if len(approvedIDs) > 0 {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET human_decision = $2, fixed_in_revision = 0, updated_at = NOW()
			WHERE audit_id = $1 AND id = ANY($3)`,
			auditID, FindingHumanApproved, approvedIDs); err != nil {
			return ReviewAuditDetail{}, err
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET human_decision = $2, updated_at = NOW()
			WHERE audit_id = $1 AND NOT (id = ANY($3)) AND duplicate_of_id IS NULL`,
			auditID, FindingHumanRejected, approvedIDs); err != nil {
			return ReviewAuditDetail{}, err
		}
	} else {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET human_decision = $2, updated_at = NOW()
			WHERE audit_id = $1 AND duplicate_of_id IS NULL`,
			auditID, FindingHumanRejected); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	nextStatus := AuditStatusCompleted
	if len(approvedIDs) > 0 {
		nextStatus = AuditStatusFixesApproved
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits SET status = $2, error_message = '', updated_at = NOW() WHERE id = $1`,
		auditID, nextStatus); err != nil {
		return ReviewAuditDetail{}, err
	}

	detail, err := loadReviewAuditDetailTx(ctx, tx, auditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// StageConfirmedReviewFindings marks all non-duplicate, unfixed confirmed findings as approved in the fix queue
// without advancing audit status or dispatching fixes to the main agent.
func (s *Store) StageConfirmedReviewFindings(ctx context.Context, reviewID, auditID string) (ReviewAuditDetail, error) {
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
	if IsTerminalAuditStatus(auditStatus) || auditStatus == AuditStatusFixesApproved {
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot stage findings for %s audit", ErrConflict, auditStatus)
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_findings
		SET human_decision = $2, updated_at = NOW()
		WHERE audit_id = $1
		  AND review_id = $3
		  AND duplicate_of_id IS NULL
		  AND fixed_in_revision = 0
		  AND triage_status = $4`,
		cleanAudit, FindingHumanApproved, cleanReview, FindingTriageConfirmed); err != nil {
		return ReviewAuditDetail{}, err
	}
	if _, err := tx.Exec(ctx, `UPDATE review_audits SET updated_at = NOW() WHERE id = $1`, cleanAudit); err != nil {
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

// SubmitQueuedReviewFixPlan atomically snapshots currently queued (human_decision='approved') findings
// inside a FOR UPDATE transaction and advances the audit to fixes_approved or completed.
func (s *Store) SubmitQueuedReviewFixPlan(ctx context.Context, reviewID, auditID string) (ReviewAuditDetail, error) {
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
	if IsTerminalAuditStatus(auditStatus) || auditStatus == AuditStatusFixesApproved {
		return ReviewAuditDetail{}, fmt.Errorf("%w: cannot submit fix plan for %s audit", ErrConflict, auditStatus)
	}

	rows, err := tx.Query(ctx, `
		SELECT id FROM review_findings
		WHERE audit_id = $1 AND review_id = $2
		  AND duplicate_of_id IS NULL
		  AND fixed_in_revision = 0
		  AND human_decision = $3
		ORDER BY id ASC`, cleanAudit, cleanReview, FindingHumanApproved)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	var approvedIDs []int64
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			rows.Close()
			return ReviewAuditDetail{}, err
		}
		approvedIDs = append(approvedIDs, id)
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return ReviewAuditDetail{}, err
	}

	if len(approvedIDs) > 0 {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET human_decision = $2, updated_at = NOW()
			WHERE audit_id = $1 AND NOT (id = ANY($3)) AND duplicate_of_id IS NULL`,
			cleanAudit, FindingHumanRejected, approvedIDs); err != nil {
			return ReviewAuditDetail{}, err
		}
	} else {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET human_decision = $2, updated_at = NOW()
			WHERE audit_id = $1 AND duplicate_of_id IS NULL`,
			cleanAudit, FindingHumanRejected); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	nextStatus := AuditStatusCompleted
	if len(approvedIDs) > 0 {
		nextStatus = AuditStatusFixesApproved
	}
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits SET status = $2, error_message = '', updated_at = NOW() WHERE id = $1`,
		cleanAudit, nextStatus); err != nil {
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

// MarkReviewFindingsFixed links fixed findings to the pushed revision and completes fully resolved audits.
func (s *Store) MarkReviewFindingsFixed(ctx context.Context, reviewID string, findingIDs []int64, fixedInRevision int) (ReviewAuditDetail, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" || len(findingIDs) == 0 || fixedInRevision <= 0 {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id, finding_ids, and positive fixed_in_revision are required", ErrInvalidInput)
	}
	uniqueIDs := slices.Clone(findingIDs)
	slices.Sort(uniqueIDs)
	uniqueIDs = slices.Compact(uniqueIDs)
	if uniqueIDs[0] <= 0 {
		return ReviewAuditDetail{}, fmt.Errorf("%w: finding_ids must be positive", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var revExists bool
	if err := tx.QueryRow(ctx, `
		SELECT EXISTS (SELECT 1 FROM review_revisions WHERE review_id = $1 AND revision = $2)`,
		cleanReview, fixedInRevision).Scan(&revExists); err != nil {
		return ReviewAuditDetail{}, err
	}
	if !revExists {
		return ReviewAuditDetail{}, fmt.Errorf("%w: revision %d not found on review %s", ErrNotFound, fixedInRevision, cleanReview)
	}

	// Lock target audits in deterministic ID order before modifying review_findings to prevent deadlocks.
	auditRows, err := tx.Query(ctx, `
		SELECT DISTINCT audit_id
		FROM review_findings
		WHERE review_id = $1 AND id = ANY($2)
		ORDER BY audit_id`, cleanReview, uniqueIDs)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	auditIDs := make([]string, 0)
	for auditRows.Next() {
		var aid string
		if err := auditRows.Scan(&aid); err != nil {
			auditRows.Close()
			return ReviewAuditDetail{}, err
		}
		auditIDs = append(auditIDs, aid)
	}
	if err := auditRows.Err(); err != nil {
		auditRows.Close()
		return ReviewAuditDetail{}, err
	}
	auditRows.Close()
	if len(auditIDs) == 0 {
		return ReviewAuditDetail{}, fmt.Errorf("%w: one or more finding_ids were not found on review %s", ErrNotFound, cleanReview)
	}

	lockRows, err := tx.Query(ctx, `
		SELECT id FROM review_audits WHERE id = ANY($1) ORDER BY id FOR UPDATE`, auditIDs)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	for lockRows.Next() {
	}
	if err := lockRows.Err(); err != nil {
		lockRows.Close()
		return ReviewAuditDetail{}, err
	}
	lockRows.Close()

	tag, err := tx.Exec(ctx, `
		UPDATE review_findings
		SET fixed_in_revision = $3, updated_at = NOW()
		WHERE review_id = $1 AND id = ANY($2)`, cleanReview, uniqueIDs, fixedInRevision)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if int(tag.RowsAffected()) != len(uniqueIDs) {
		return ReviewAuditDetail{}, fmt.Errorf("%w: one or more finding_ids were not found on review %s", ErrNotFound, cleanReview)
	}

	for _, aid := range auditIDs {
		var remaining int
		if err := tx.QueryRow(ctx, `
			SELECT count(*)
			FROM review_findings
			WHERE audit_id = $1 AND human_decision = $2 AND fixed_in_revision = 0`,
			aid, FindingHumanApproved).Scan(&remaining); err != nil {
			return ReviewAuditDetail{}, err
		}
		if remaining == 0 {
			if _, err := tx.Exec(ctx, `
				UPDATE review_audits
				SET status = $2, error_message = '', updated_at = NOW()
				WHERE id = $1 AND status = $3`,
				aid, AuditStatusCompleted, AuditStatusFixesApproved); err != nil {
				return ReviewAuditDetail{}, err
			}
		}
	}

	lastAuditID := auditIDs[len(auditIDs)-1]

	detail, err := loadReviewAuditDetailTx(ctx, tx, lastAuditID)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewAuditDetail{}, err
	}
	return detail, nil
}

// GetPendingReviewAuditWakeup returns the actionable audit state that should wake a connecting review watcher.
func (s *Store) GetPendingReviewAuditWakeup(ctx context.Context, reviewID string) (*ReviewAuditWakeup, error) {
	cleanReview := strings.TrimSpace(reviewID)
	if cleanReview == "" {
		return nil, fmt.Errorf("%w: review_id is required", ErrInvalidInput)
	}

	var auditID, status string
	var revision int
	var unfixedApproved int
	err := s.pool.QueryRow(ctx, `
		WITH latest_ready AS (
			SELECT revision
			FROM review_revisions
			WHERE review_id = $1 AND status = $2
			ORDER BY revision DESC
			LIMIT 1
		),
		latest_audit AS (
			SELECT a.id, a.revision, a.status
			FROM review_audits a
			JOIN latest_ready lr ON lr.revision = a.revision
			WHERE a.review_id = $1
			ORDER BY a.created_at DESC, a.id DESC
			LIMIT 1
		)
		SELECT la.id, la.revision, la.status,
		       (SELECT count(*)
		        FROM review_findings f
		        WHERE f.audit_id = la.id AND f.human_decision = $3 AND f.fixed_in_revision = 0)
		FROM latest_audit la`,
		cleanReview, RevisionStatusReady, FindingHumanApproved).
		Scan(&auditID, &revision, &status, &unfixedApproved)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}

	switch status {
	case AuditStatusAwaitingTriage:
		return &ReviewAuditWakeup{
			Event:       "agent_review.ready_for_triage",
			AuditID:     auditID,
			Revision:    revision,
			AuditStatus: status,
		}, nil
	case AuditStatusFixesApproved:
		if unfixedApproved > 0 {
			return &ReviewAuditWakeup{
				Event:       "findings.fix_approved",
				AuditID:     auditID,
				Revision:    revision,
				AuditStatus: status,
			}, nil
		}
	}
	return nil, nil
}

func loadAuditFindingIDSetTx(ctx context.Context, q rowsQuerier, auditID string) (map[int64]struct{}, error) {
	rows, err := q.Query(ctx, `SELECT id FROM review_findings WHERE audit_id = $1`, auditID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	ids := map[int64]struct{}{}
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		ids[id] = struct{}{}
	}
	return ids, rows.Err()
}
