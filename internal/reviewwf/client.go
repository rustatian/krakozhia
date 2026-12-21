package reviewwf

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/url"
	"strings"

	"go.temporal.io/sdk/client"
	temporallog "go.temporal.io/sdk/log"
	"go.temporal.io/sdk/temporal"
)

// ClientConfig configures a Temporal client connection for starting and updating review audits.
type ClientConfig struct {
	Address             string
	Namespace           string
	WorkflowTaskQueue   string
	ReviewerQueuePrefix string
	UIURL               string
	Lazy                bool
}

// Client wraps go.temporal.io/sdk/client for starting, updating, signaling, and cancelling review audits.
type Client struct {
	tc                  client.Client
	namespace           string
	workflowTaskQueue   string
	reviewerQueuePrefix string
	uiURL               string
}

// Dial connects to a Temporal cluster frontend using cfg.
func Dial(cfg ClientConfig) (*Client, error) {
	addr := strings.TrimSpace(cfg.Address)
	if addr == "" {
		return nil, errors.New("temporal address is required")
	}
	ns := cmp.Or(strings.TrimSpace(cfg.Namespace), client.DefaultNamespace)
	opts := client.Options{
		HostPort:  addr,
		Namespace: ns,
		Logger:    temporallog.NewStructuredLogger(slog.Default()),
	}
	var (
		tc  client.Client
		err error
	)
	if cfg.Lazy {
		tc, err = client.NewLazyClient(opts)
	} else {
		tc, err = client.Dial(opts)
	}
	if err != nil {
		return nil, fmt.Errorf("dial temporal %s: %w", addr, err)
	}
	return &Client{
		tc:                  tc,
		namespace:           ns,
		workflowTaskQueue:   cmp.Or(strings.TrimSpace(cfg.WorkflowTaskQueue), DefaultWorkflowTaskQueue),
		reviewerQueuePrefix: cmp.Or(strings.TrimSpace(cfg.ReviewerQueuePrefix), ReviewerTaskQueuePrefix),
		uiURL:               strings.TrimRight(strings.TrimSpace(cfg.UIURL), "/"),
	}, nil
}

// Close releases the underlying Temporal gRPC client connection.
func (c *Client) Close() error {
	if c == nil || c.tc == nil {
		return nil
	}
	c.tc.Close()
	return nil
}

// Raw returns the underlying Temporal SDK client for worker registration.
func (c *Client) Raw() client.Client {
	if c == nil {
		return nil
	}
	return c.tc
}

// Namespace returns the configured Temporal namespace.
func (c *Client) Namespace() string {
	if c == nil {
		return ""
	}
	return c.namespace
}

// WorkflowTaskQueue returns the configured Temporal workflow task queue name.
func (c *Client) WorkflowTaskQueue() string {
	if c == nil {
		return ""
	}
	return c.workflowTaskQueue
}

// UIURL returns the configured Temporal Web UI base URL.
func (c *Client) UIURL() string {
	if c == nil {
		return ""
	}
	return c.uiURL
}

// WorkflowURL builds a Temporal Web UI deep link for an audit workflow execution when UIURL is configured.
func (c *Client) WorkflowURL(workflowID, runID string) string {
	if c == nil || c.uiURL == "" || strings.TrimSpace(workflowID) == "" {
		return ""
	}
	ns := url.PathEscape(cmp.Or(c.namespace, client.DefaultNamespace))
	wf := url.PathEscape(strings.TrimSpace(workflowID))
	if rid := strings.TrimSpace(runID); rid != "" {
		return fmt.Sprintf("%s/namespaces/%s/workflows/%s/%s/history", c.uiURL, ns, wf, url.PathEscape(rid))
	}
	return fmt.Sprintf("%s/namespaces/%s/workflows/%s", c.uiURL, ns, wf)
}

// StartAudit launches a ReviewAuditWorkflow execution and returns its WorkflowID and FirstExecutionRunID.
func (c *Client) StartAudit(ctx context.Context, workflowID string, in ReviewAuditInput) (string, string, error) {
	if c == nil || c.tc == nil {
		return "", "", errors.New("temporal client is not configured")
	}
	in.ReviewerQueuePrefix = cmp.Or(in.ReviewerQueuePrefix, c.reviewerQueuePrefix)
	run, err := c.tc.ExecuteWorkflow(ctx, client.StartWorkflowOptions{
		ID:        strings.TrimSpace(workflowID),
		TaskQueue: c.workflowTaskQueue,
	}, ReviewAuditWorkflow, in)
	if err != nil {
		return "", "", err
	}
	return run.GetID(), run.GetFirstExecutionRunID(), nil
}

// RequestFollowup delivers a validated rebuttal or human question Update to the active run of an audit workflow chain.
// It returns once the workflow Validator accepts the Update rather than blocking until the CLI activity completes.
func (c *Client) RequestFollowup(ctx context.Context, workflowID, firstExecutionRunID string, req FollowupRequest) error {
	if c == nil || c.tc == nil {
		return errors.New("temporal client is not configured")
	}
	opts := client.UpdateWorkflowOptions{
		UpdateID:     fmt.Sprintf("followup-%d-%d", req.FindingID, req.MessageID),
		WorkflowID:   strings.TrimSpace(workflowID),
		UpdateName:   UpdateFollowupRequest,
		Args:         []any{req},
		WaitForStage: client.WorkflowUpdateStageAccepted,
	}
	if rid := strings.TrimSpace(firstExecutionRunID); rid != "" {
		opts.FirstExecutionRunID = rid
	}
	handle, err := c.tc.UpdateWorkflow(ctx, opts)
	if err != nil {
		return err
	}
	return checkAcceptedUpdateHandle(ctx, handle)
}

// RequestRetryReviewer delivers a validated retry Update for one failed reviewer to the active run of an audit workflow chain.
func (c *Client) RequestRetryReviewer(ctx context.Context, workflowID, firstExecutionRunID string, reviewer Reviewer) error {
	return c.RequestRetryNode(ctx, workflowID, firstExecutionRunID, "", reviewer)
}

// RequestRetryNode delivers a validated retry Update for one failed graph node to the active run of an audit workflow chain.
func (c *Client) RequestRetryNode(ctx context.Context, workflowID, firstExecutionRunID, nodeKey string, reviewer Reviewer) error {
	if c == nil || c.tc == nil {
		return errors.New("temporal client is not configured")
	}
	opts := client.UpdateWorkflowOptions{
		WorkflowID:   strings.TrimSpace(workflowID),
		UpdateName:   UpdateRetryReviewer,
		Args:         []any{RetryReviewerRequest{Reviewer: Reviewer(strings.TrimSpace(string(reviewer))), NodeKey: strings.TrimSpace(nodeKey)}},
		WaitForStage: client.WorkflowUpdateStageAccepted,
	}
	if rid := strings.TrimSpace(firstExecutionRunID); rid != "" {
		opts.FirstExecutionRunID = rid
	}
	handle, err := c.tc.UpdateWorkflow(ctx, opts)
	if err != nil {
		return err
	}
	return checkAcceptedUpdateHandle(ctx, handle)
}

// checkAcceptedUpdateHandle surfaces immediate validator rejections stored inside a
// completed update handle without blocking on accepted asynchronous update handlers
// or misclassifying completed handler/activity errors as validator rejections.
func checkAcceptedUpdateHandle(ctx context.Context, handle client.WorkflowUpdateHandle) error {
	if handle == nil {
		return nil
	}
	probeCtx, cancel := context.WithCancel(ctx)
	cancel()
	err := handle.Get(probeCtx, nil)
	if err == nil {
		return nil
	}
	if appErr, ok := errors.AsType[*temporal.ApplicationError](err); ok && appErr.Type() == ErrTypeUpdateRejected {
		return err
	}
	return nil
}

// SignalComplete closes the active run of an audit workflow cleanly.
func (c *Client) SignalComplete(ctx context.Context, workflowID, _, reason string) error {
	if c == nil || c.tc == nil {
		return errors.New("temporal client is not configured")
	}
	return c.tc.SignalWorkflow(ctx, strings.TrimSpace(workflowID), "", SignalCompleteAudit, CompleteAuditSignal{
		Reason: reason,
	})
}

// CancelAudit requests Temporal cancellation for an active audit workflow chain.
func (c *Client) CancelAudit(ctx context.Context, workflowID, firstExecutionRunID string) error {
	if c == nil || c.tc == nil {
		return errors.New("temporal client is not configured")
	}
	opts := client.CancelWorkflowOptions{
		WorkflowID: strings.TrimSpace(workflowID),
	}
	if rid := strings.TrimSpace(firstExecutionRunID); rid != "" {
		opts.FirstExecutionRunID = rid
	}
	return c.tc.CancelWorkflowWithOptions(ctx, opts)
}
