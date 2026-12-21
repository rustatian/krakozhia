package store

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/jackc/pgx/v5"
)

// ChallengeReviewFindingInput posts a main-agent rebuttal challenge or a human follow-up question on one finding.
type ChallengeReviewFindingInput struct {
	ReviewID   string
	AuditID    string
	FindingID  int64
	Author     string
	BodyMD     string
	References []ReviewCodeReference
}

// ChallengeReviewFindingResult returns the recorded message, finding, audit, reviewer session ID,
// and any previous audit error cleared when entering rebuttal_running so callers can roll back cleanly.
type ChallengeReviewFindingResult struct {
	Audit              ReviewAudit
	Finding            ReviewFinding
	Message            ReviewFindingMessage
	NodeKey            string
	Model              string
	ReasoningEffort    string
	SessionID          string
	PreviousAuditError string
}

// RecordReviewFindingReplyInput records a reviewer's response to a rebuttal challenge or human follow-up question.
type RecordReviewFindingReplyInput struct {
	ReviewID          string
	AuditID           string
	FindingID         int64
	ReplyToMessageID  int64
	Reviewer          string
	SessionID         string
	Stance            string
	BodyMD            string
	UpdatedSeverity   string
	UpdatedLikelihood string
	References        []ReviewCodeReference
}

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

// ChallengeReviewFinding records a main-agent rebuttal (max 1 per finding) or human follow-up question.
func (s *Store) ChallengeReviewFinding(ctx context.Context, in *ChallengeReviewFindingInput) (ChallengeReviewFindingResult, error) {
	if in == nil {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: challenge input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	if reviewID == "" || in.FindingID <= 0 {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: review_id and positive finding_id are required", ErrInvalidInput)
	}
	author := strings.TrimSpace(in.Author)
	var stance string
	switch author {
	case FindingMessageAuthorMainAgent:
		stance = FindingStanceChallenge
	case FindingMessageAuthorHuman:
		stance = FindingStanceQuestion
	default:
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: author must be main_agent or human", ErrInvalidInput)
	}

	body := strings.TrimSpace(in.BodyMD)
	if author == FindingMessageAuthorMainAgent {
		body = strings.TrimSpace(normalizeEscapedNamespaces(body))
	}
	if body == "" {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: message body_md is required", ErrInvalidInput)
	}
	if err := scanLabeledSecrets("body_md", body); err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	refs, err := normalizeReviewCodeReferences(in.References)
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	refsJSON, err := marshalReviewCodeReferences(refs)
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Resolve audit_id without locking review_findings first so every transaction locks review_audits before review_findings.
	var auditID string
	err = tx.QueryRow(ctx, `
		SELECT audit_id
		FROM review_findings
		WHERE id = $1 AND review_id = $2 AND ($3 = '' OR audit_id = $3)`,
		in.FindingID, reviewID, strings.TrimSpace(in.AuditID)).Scan(&auditID)
	if errors.Is(err, pgx.ErrNoRows) {
		return ChallengeReviewFindingResult{}, ErrNotFound
	}
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}

	audit, err := scanReviewAudit(tx.QueryRow(ctx, `
		SELECT `+reviewAuditColumns+`
		FROM review_audits
		WHERE id = $1
		FOR UPDATE`, auditID))
	if errors.Is(err, pgx.ErrNoRows) {
		return ChallengeReviewFindingResult{}, ErrNotFound
	}
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	if audit.Status == AuditStatusCancelled || audit.Status == AuditStatusFailed || audit.Status == AuditStatusCompleted {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: audit %s is %s", ErrConflict, audit.ID, audit.Status)
	}
	if author == FindingMessageAuthorMainAgent && (audit.Status == AuditStatusQueued || audit.Status == AuditStatusReviewing) {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: audit %s is still running initial review", ErrConflict, audit.ID)
	}

	var finding ReviewFinding
	finding, err = scanReviewFinding(tx.QueryRow(ctx, `
		SELECT `+reviewFindColumns+`
		FROM review_findings
		WHERE id = $1 AND audit_id = $2
		FOR UPDATE`, in.FindingID, audit.ID))
	if errors.Is(err, pgx.ErrNoRows) {
		return ChallengeReviewFindingResult{}, ErrNotFound
	}
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}

	lookupNode := cmp.Or(strings.TrimSpace(finding.NodeKey), finding.Reviewer)
	var runStatus, sessionID, model, reasoningEffort string
	err = tx.QueryRow(ctx, `
		SELECT status, session_id, model, reasoning_effort
		FROM review_audit_runs
		WHERE audit_id = $1 AND node_key = $2`,
		audit.ID, lookupNode).Scan(&runStatus, &sessionID, &model, &reasoningEffort)
	if errors.Is(err, pgx.ErrNoRows) {
		return ChallengeReviewFindingResult{}, fmt.Errorf("%w: node %s has no run for audit %s", ErrConflict, lookupNode, audit.ID)
	}
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	if runStatus != AuditRunStatusCompleted {
		return ChallengeReviewFindingResult{}, fmt.Errorf(
			"%w: node %s has not completed review yet (status=%s)",
			ErrConflict, lookupNode, runStatus,
		)
	}

	var prevAuditError string
	if author == FindingMessageAuthorMainAgent {
		if finding.MainAgentRebuttals >= MaxMainAgentRebuttalsPerFinding {
			return ChallengeReviewFindingResult{}, fmt.Errorf(
				"%w: finding %d already reached the maximum of %d main-agent rebuttal round",
				ErrConflict, finding.ID, MaxMainAgentRebuttalsPerFinding,
			)
		}
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET triage_status = $2,
			    main_agent_rebuttals = main_agent_rebuttals + 1,
			    updated_at = NOW()
			WHERE id = $1`, finding.ID, FindingTriageDisputed); err != nil {
			return ChallengeReviewFindingResult{}, err
		}
		finding.TriageStatus = FindingTriageDisputed
		finding.MainAgentRebuttals++
		prevAuditError = audit.ErrorMessage
		if _, err := tx.Exec(ctx, `
			UPDATE review_audits
			SET status = $2, error_message = '', updated_at = NOW()
			WHERE id = $1`, audit.ID, AuditStatusRebuttalRunning); err != nil {
			return ChallengeReviewFindingResult{}, err
		}
		audit.Status = AuditStatusRebuttalRunning
		audit.ErrorMessage = ""
	}

	msg, err := scanReviewFindingMessage(tx.QueryRow(ctx, `
		INSERT INTO review_finding_messages (finding_id, author, reviewer, stance, body_md, references_json)
		VALUES ($1, $2, '', $3, $4, $5::jsonb)
		RETURNING `+reviewMsgColumns,
		finding.ID, author, stance, body, refsJSON))
	if err != nil {
		return ChallengeReviewFindingResult{}, err
	}

	if err := tx.Commit(ctx); err != nil {
		return ChallengeReviewFindingResult{}, err
	}
	finding.Messages = append(finding.Messages, msg)
	return ChallengeReviewFindingResult{
		Audit:              audit,
		Finding:            finding,
		Message:            msg,
		NodeKey:            lookupNode,
		Model:              model,
		ReasoningEffort:    reasoningEffort,
		SessionID:          sessionID,
		PreviousAuditError: prevAuditError,
	}, nil
}

// RevertReviewFindingChallenge rolls back a recorded main-agent rebuttal or human question if delivering the Temporal Update fails.
func (s *Store) RevertReviewFindingChallenge(ctx context.Context, reviewID, auditID string, findingID, messageID int64, author, previousAuditError string) error {
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var auditStatus string
	err = tx.QueryRow(ctx, `
		SELECT status FROM review_audits WHERE id = $1 AND review_id = $2 FOR UPDATE`,
		auditID, reviewID).Scan(&auditStatus)
	if err != nil {
		return err
	}
	if _, err := tx.Exec(ctx, `
		DELETE FROM review_finding_messages WHERE id = $1 AND finding_id = $2`,
		messageID, findingID); err != nil {
		return err
	}
	if strings.TrimSpace(author) == FindingMessageAuthorMainAgent {
		if _, err := tx.Exec(ctx, `
			UPDATE review_findings
			SET triage_status = $2,
			    main_agent_rebuttals = GREATEST(0, main_agent_rebuttals - 1),
			    updated_at = NOW()
			WHERE id = $1 AND audit_id = $3`,
			findingID, FindingTriagePending, auditID); err != nil {
			return err
		}
		if auditStatus == AuditStatusRebuttalRunning {
			var disputedCount int
			if err := tx.QueryRow(ctx, `
				SELECT count(*) FROM review_findings WHERE audit_id = $1 AND triage_status = $2`,
				auditID, FindingTriageDisputed).Scan(&disputedCount); err != nil {
				return err
			}
			if disputedCount == 0 {
				if _, err := tx.Exec(ctx, `
					UPDATE review_audits
					SET status = $2,
					    error_message = CASE WHEN $3 <> '' THEN $3 ELSE error_message END,
					    updated_at = NOW()
					WHERE id = $1`,
					auditID, AuditStatusAwaitingTriage, sanitizeAuditError(previousAuditError)); err != nil {
					return err
				}
			}
		}
	}
	return tx.Commit(ctx)
}

// RecordReviewFindingReply stores a reviewer's reply to a rebuttal or follow-up question and updates finding/audit state.
func (s *Store) RecordReviewFindingReply(ctx context.Context, in *RecordReviewFindingReplyInput) (ReviewAuditDetail, error) {
	if in == nil {
		return ReviewAuditDetail{}, fmt.Errorf("%w: reply input is required", ErrInvalidInput)
	}
	reviewID := strings.TrimSpace(in.ReviewID)
	auditID := strings.TrimSpace(in.AuditID)
	reviewer, err := NormalizeReviewerName(in.Reviewer)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	if reviewID == "" || auditID == "" || in.FindingID <= 0 {
		return ReviewAuditDetail{}, fmt.Errorf("%w: review_id, audit_id, and positive finding_id are required", ErrInvalidInput)
	}
	stance := strings.ToLower(strings.TrimSpace(cmp.Or(in.Stance, FindingStanceMaintained)))
	switch stance {
	case FindingStanceMaintained, FindingStanceRevised, FindingStanceWithdrawn, FindingStanceFailed:
	default:
		return ReviewAuditDetail{}, fmt.Errorf("%w: invalid reviewer stance %q", ErrInvalidInput, in.Stance)
	}
	var body string
	if stance == FindingStanceFailed {
		body = cmp.Or(sanitizeAuditError(in.BodyMD), "Follow-up failed.")
	} else {
		body = strings.TrimSpace(normalizeEscapedNamespaces(in.BodyMD))
		if body == "" {
			return ReviewAuditDetail{}, fmt.Errorf("%w: reply body_md is required", ErrInvalidInput)
		}
		if err := scanLabeledSecrets("body_md", body); err != nil {
			return ReviewAuditDetail{}, err
		}
	}
	refs, err := normalizeReviewCodeReferences(in.References)
	if err != nil {
		return ReviewAuditDetail{}, err
	}
	refsJSON, err := marshalReviewCodeReferences(refs)
	if err != nil {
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
	if auditStatus == AuditStatusCancelled {
		return ReviewAuditDetail{}, fmt.Errorf("%w: audit %s is cancelled", ErrConflict, auditID)
	}

	var triageStatus, humanDecision, severity, likelihood, note, findingNodeKey string
	err = tx.QueryRow(ctx, `
		SELECT triage_status, human_decision, severity, likelihood, main_agent_note, node_key
		FROM review_findings
		WHERE id = $1 AND audit_id = $2 AND review_id = $3
		FOR UPDATE`, in.FindingID, auditID, reviewID).
		Scan(&triageStatus, &humanDecision, &severity, &likelihood, &note, &findingNodeKey)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewAuditDetail{}, ErrNotFound
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}

	var (
		replyTo      *int64
		parentAuthor string
	)
	if in.ReplyToMessageID > 0 {
		err = tx.QueryRow(ctx, `
			SELECT author
			FROM review_finding_messages
			WHERE id = $1 AND finding_id = $2`,
			in.ReplyToMessageID, in.FindingID).Scan(&parentAuthor)
		if errors.Is(err, pgx.ErrNoRows) {
			return ReviewAuditDetail{}, fmt.Errorf("%w: reply_to_message_id %d not found on finding %d", ErrInvalidInput, in.ReplyToMessageID, in.FindingID)
		}
		if err != nil {
			return ReviewAuditDetail{}, err
		}
		replyTo = new(in.ReplyToMessageID)
	}
	if stance == FindingStanceFailed && (in.ReplyToMessageID <= 0 || parentAuthor != FindingMessageAuthorHuman) {
		return ReviewAuditDetail{}, fmt.Errorf("%w: failed stance requires a human question reply_to_message_id", ErrInvalidInput)
	}

	var insertedID int64
	err = tx.QueryRow(ctx, `
		INSERT INTO review_finding_messages (finding_id, reply_to_message_id, author, reviewer, stance, body_md, references_json)
		VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb)
		ON CONFLICT (finding_id, reply_to_message_id)
		WHERE author = 'reviewer' AND reply_to_message_id IS NOT NULL
		DO NOTHING
		RETURNING id`,
		in.FindingID, replyTo, FindingMessageAuthorReviewer, reviewer, stance, body, refsJSON).Scan(&insertedID)
	if errors.Is(err, pgx.ErrNoRows) {
		detail, loadErr := loadReviewAuditDetailTx(ctx, tx, auditID)
		if loadErr != nil {
			return ReviewAuditDetail{}, loadErr
		}
		if commitErr := tx.Commit(ctx); commitErr != nil {
			return ReviewAuditDetail{}, commitErr
		}
		return detail, nil
	}
	if err != nil {
		return ReviewAuditDetail{}, err
	}

	canResolveDispute := in.ReplyToMessageID == 0 || parentAuthor == FindingMessageAuthorMainAgent
	nextTriage := triageStatus
	nextNote := note
	switch stance {
	case FindingStanceWithdrawn:
		if humanDecision != FindingHumanApproved && (triageStatus != FindingTriageDisputed || canResolveDispute) {
			nextTriage = FindingTriageDismissed
		}
		if nextNote == "" {
			nextNote = fmt.Sprintf("Withdrawn by %s after re-check.", reviewer)
		}
	case FindingStanceFailed:
		// Keep triage status, severity, likelihood, and note unchanged when a follow-up fails.
	default:
		if triageStatus == FindingTriageDisputed && canResolveDispute {
			nextTriage = FindingTriagePending
		}
	}

	nextSeverity := severity
	nextLikelihood := likelihood
	if stance != FindingStanceFailed {
		if strings.TrimSpace(in.UpdatedSeverity) != "" {
			nextSeverity = normalizeFindingSeverity(in.UpdatedSeverity)
		}
		if strings.TrimSpace(in.UpdatedLikelihood) != "" {
			nextLikelihood = normalizeFindingLikelihood(in.UpdatedLikelihood)
		}
	}

	if _, err := tx.Exec(ctx, `
		UPDATE review_findings
		SET triage_status = $2,
		    severity = $3,
		    likelihood = $4,
		    main_agent_note = $5,
		    updated_at = NOW()
		WHERE id = $1`,
		in.FindingID, nextTriage, nextSeverity, nextLikelihood, nextNote); err != nil {
		return ReviewAuditDetail{}, err
	}

	if sid := strings.TrimSpace(in.SessionID); sid != "" {
		targetNode := cmp.Or(strings.TrimSpace(findingNodeKey), reviewer)
		if _, err := tx.Exec(ctx, `
			UPDATE review_audit_runs
			SET session_id = $3, updated_at = NOW()
			WHERE audit_id = $1 AND node_key = $2`,
			auditID, targetNode, sid); err != nil {
			return ReviewAuditDetail{}, err
		}
	}

	nextAuditStatus := auditStatus
	if auditStatus == AuditStatusRebuttalRunning {
		var disputedLeft int
		if err := tx.QueryRow(ctx, `
			SELECT count(*) FROM review_findings WHERE audit_id = $1 AND triage_status = $2`,
			auditID, FindingTriageDisputed).Scan(&disputedLeft); err != nil {
			return ReviewAuditDetail{}, err
		}
		if disputedLeft == 0 {
			nextAuditStatus = AuditStatusAwaitingTriage
		}
	}
	clearError := auditStatus == AuditStatusRebuttalRunning && nextAuditStatus == AuditStatusAwaitingTriage && stance != FindingStanceFailed
	if _, err := tx.Exec(ctx, `
		UPDATE review_audits
		SET status = $2,
		    error_message = CASE WHEN $3 THEN '' ELSE error_message END,
		    updated_at = NOW()
		WHERE id = $1`,
		auditID, nextAuditStatus, clearError); err != nil {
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
