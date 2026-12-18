package server

// AskReviewFindingRequest posts a human follow-up question on a finding from the browser UI.
type AskReviewFindingRequest struct {
	BodyMD string `json:"body_md"`
}

// SubmitReviewFixPlanRequest records the human's approved fix choices for an audit.
type SubmitReviewFixPlanRequest struct {
	ApprovedFindingIDs []int64 `json:"approved_finding_ids"`
}

// SetReviewFindingDecisionRequest persists one primary finding's fix-queue decision.
type SetReviewFindingDecisionRequest struct {
	Decision string `json:"decision"`
}
