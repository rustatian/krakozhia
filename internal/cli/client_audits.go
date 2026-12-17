package cli

import (
	"context"
	"fmt"
	"net/http"
	"net/url"
	"strconv"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

// GetReviewAuditContext calls GET /api/v1/reviews/{id}/audit-context to load review snapshots,
// global instructions, project brief, active learnings, and prior revision triage verdicts.
func (c *Client) GetReviewAuditContext(ctx context.Context, reviewID string, revision, baseRevision int) (server.ReviewAuditContextResponse, error) {
	var res server.ReviewAuditContextResponse
	q := url.Values{}
	if revision > 0 {
		q.Set("revision", strconv.Itoa(revision))
	}
	if baseRevision > 0 {
		q.Set("base_revision", strconv.Itoa(baseRevision))
	}
	path := "/api/v1/reviews/" + url.PathEscape(reviewID) + "/audit-context"
	if encoded := q.Encode(); encoded != "" {
		path += "?" + encoded
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &res)
	return res, err
}

// StartReviewAudit calls POST /api/v1/reviews/{id}/audits to launch a multi-agent review workflow.
func (c *Client) StartReviewAudit(ctx context.Context, reviewID string, req *server.StartReviewAuditRequest) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := "/api/v1/reviews/" + url.PathEscape(reviewID) + "/audits"
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}

// GetReviewAudit calls GET /api/v1/reviews/{id}/audits/{auditID}.
func (c *Client) GetReviewAudit(ctx context.Context, reviewID, auditID string) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s", url.PathEscape(reviewID), url.PathEscape(auditID))
	err := c.doJSON(ctx, http.MethodGet, path, nil, &res)
	return res, err
}

// UpdateReviewAuditRunStatus calls POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/status.
func (c *Client) UpdateReviewAuditRunStatus(ctx context.Context, reviewID, auditID, reviewer string, req *server.UpdateReviewAuditRunRequest) (store.ReviewAuditRun, error) {
	var res store.ReviewAuditRun
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/%s/status",
		url.PathEscape(reviewID), url.PathEscape(auditID), url.PathEscape(reviewer))
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}

// CompleteReviewAuditRun calls POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/complete.
func (c *Client) CompleteReviewAuditRun(ctx context.Context, reviewID, auditID, reviewer string, req *server.CompleteReviewAuditRunRequest) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/%s/complete",
		url.PathEscape(reviewID), url.PathEscape(auditID), url.PathEscape(reviewer))
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}

// FailReviewAuditRun calls POST /api/v1/reviews/{id}/audits/{auditID}/runs/{reviewer}/fail.
func (c *Client) FailReviewAuditRun(ctx context.Context, reviewID, auditID, reviewer string, req *server.FailReviewAuditRunRequest) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/runs/%s/fail",
		url.PathEscape(reviewID), url.PathEscape(auditID), url.PathEscape(reviewer))
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}

// FinalizeReviewAudit calls POST /api/v1/reviews/{id}/audits/{auditID}/finalize.
func (c *Client) FinalizeReviewAudit(ctx context.Context, reviewID, auditID string, req *server.FinalizeReviewAuditRequest) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/finalize", url.PathEscape(reviewID), url.PathEscape(auditID))
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}

// CancelReviewAudit calls POST /api/v1/reviews/{id}/audits/{auditID}/cancel.
func (c *Client) CancelReviewAudit(ctx context.Context, reviewID, auditID, reason string) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/cancel", url.PathEscape(reviewID), url.PathEscape(auditID))
	err := c.doJSON(ctx, http.MethodPost, path, &server.CancelReviewAuditRequest{Reason: reason}, &res)
	return res, err
}

// ReplyReviewFinding calls POST /api/v1/reviews/{id}/audits/{auditID}/findings/{findingID}/reply.
func (c *Client) ReplyReviewFinding(ctx context.Context, reviewID, auditID string, findingID int64, req *server.ReplyReviewFindingRequest) (server.ReviewAuditDetailResponse, error) {
	var res server.ReviewAuditDetailResponse
	path := fmt.Sprintf("/api/v1/reviews/%s/audits/%s/findings/%d/reply",
		url.PathEscape(reviewID), url.PathEscape(auditID), findingID)
	err := c.doJSON(ctx, http.MethodPost, path, req, &res)
	return res, err
}
