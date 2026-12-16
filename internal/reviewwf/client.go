package reviewwf

import (
	"cmp"
	"context"
	"fmt"
	"net/url"
	"strings"

	"go.temporal.io/sdk/client"
)

// ClientConfig configures a Temporal client connection for starting and signaling review audits.
type ClientConfig struct {
	Address             string
	Namespace           string
	WorkflowTaskQueue   string
	ReviewerQueuePrefix string
	UIURL               string
	Lazy                bool
}

// Client wraps go.temporal.io/sdk/client for starting, signaling, querying, and cancelling review audits.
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
		return nil, fmt.Errorf("temporal address is required")
	}
	ns := cmp.Or(strings.TrimSpace(cfg.Namespace), client.DefaultNamespace)
	opts := client.Options{
		HostPort:  addr,
		Namespace: ns,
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
		return "", "", fmt.Errorf("temporal client is not configured")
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

// SignalFollowup delivers a rebuttal or human question Signal to a running audit workflow.
func (c *Client) SignalFollowup(ctx context.Context, workflowID, runID string, sig FollowupSignal) error {
	if c == nil || c.tc == nil {
		return fmt.Errorf("temporal client is not configured")
	}
	return c.tc.SignalWorkflow(ctx, strings.TrimSpace(workflowID), strings.TrimSpace(runID), SignalFollowupRequest, sig)
}

// SignalRetryReviewer asks a running audit workflow to retry one failed reviewer.
func (c *Client) SignalRetryReviewer(ctx context.Context, workflowID, runID, reviewer string) error {
	if c == nil || c.tc == nil {
		return fmt.Errorf("temporal client is not configured")
	}
	return c.tc.SignalWorkflow(ctx, strings.TrimSpace(workflowID), strings.TrimSpace(runID), SignalRetryReviewer, RetryReviewerSignal{
		Reviewer: reviewer,
	})
}

// SignalComplete closes an active audit workflow cleanly.
func (c *Client) SignalComplete(ctx context.Context, workflowID, runID, reason string) error {
	if c == nil || c.tc == nil {
		return fmt.Errorf("temporal client is not configured")
	}
	return c.tc.SignalWorkflow(ctx, strings.TrimSpace(workflowID), strings.TrimSpace(runID), SignalCompleteAudit, CompleteAuditSignal{
		Reason: reason,
	})
}

// CancelAudit requests Temporal cancellation for an active audit workflow chain.
func (c *Client) CancelAudit(ctx context.Context, workflowID, firstExecutionRunID string) error {
	if c == nil || c.tc == nil {
		return fmt.Errorf("temporal client is not configured")
	}
	opts := client.CancelWorkflowOptions{
		WorkflowID: strings.TrimSpace(workflowID),
	}
	if rid := strings.TrimSpace(firstExecutionRunID); rid != "" {
		opts.FirstExecutionRunID = rid
	}
	return c.tc.CancelWorkflowWithOptions(ctx, opts)
}
