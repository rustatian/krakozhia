package apiclient

import (
	"bufio"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

// CreateTutorial calls POST /api/v1/tutorials.
func (c *Client) CreateTutorial(ctx context.Context, req *store.CreateTutorialInput) (server.TutorialSummaryResponse, error) {
	var out server.TutorialSummaryResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/tutorials", req, &out)
	return out, err
}

// PushTutorialSteps calls gzip-compressed POST /api/v1/tutorials/{id}/steps.
func (c *Client) PushTutorialSteps(ctx context.Context, tutorialID, claimToken string, steps []store.TutorialStepUploadInput) (server.PushTutorialStepsResponse, error) {
	var out server.PushTutorialStepsResponse
	err := c.doGzipJSON(ctx, http.MethodPost, "/api/v1/tutorials/"+url.PathEscape(tutorialID)+"/steps", server.PushTutorialStepsRequest{
		ClaimToken: strings.TrimSpace(claimToken),
		Steps:      steps,
	}, &out)
	return out, err
}

// ListTutorials calls GET /api/v1/tutorials.
func (c *Client) ListTutorials(ctx context.Context, project, status string, limit int) ([]server.TutorialSummaryResponse, error) {
	q := url.Values{}
	if project != "" {
		q.Set("project", project)
	}
	if status != "" {
		q.Set("status", status)
	}
	if limit > 0 {
		q.Set("limit", strconv.Itoa(limit))
	}
	path := "/api/v1/tutorials"
	if encoded := q.Encode(); encoded != "" {
		path += "?" + encoded
	}
	var out struct {
		Tutorials []server.TutorialSummaryResponse `json:"tutorials"`
	}
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out.Tutorials, err
}

// GetTutorial calls GET /api/v1/tutorials/{id}.
func (c *Client) GetTutorial(ctx context.Context, tutorialID string) (server.TutorialDetailResponse, error) {
	var out server.TutorialDetailResponse
	err := c.doJSON(ctx, http.MethodGet, "/api/v1/tutorials/"+url.PathEscape(tutorialID), nil, &out)
	return out, err
}

// DeleteTutorial calls DELETE /api/v1/tutorials/{id}.
func (c *Client) DeleteTutorial(ctx context.Context, tutorialID string) error {
	return c.doJSON(ctx, http.MethodDelete, "/api/v1/tutorials/"+url.PathEscape(tutorialID), nil, nil)
}

// ClaimTutorial calls POST /api/v1/tutorials/{id}/claim.
func (c *Client) ClaimTutorial(ctx context.Context, tutorialID string, req *server.ClaimTutorialRequest) (server.ClaimTutorialResponse, error) {
	var out server.ClaimTutorialResponse
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/tutorials/"+url.PathEscape(tutorialID)+"/claim", req, &out)
	return out, err
}

// HeartbeatTutorial calls POST /api/v1/tutorials/{id}/heartbeat.
func (c *Client) HeartbeatTutorial(ctx context.Context, tutorialID string, req *server.HeartbeatTutorialRequest) error {
	return c.doJSON(ctx, http.MethodPost, "/api/v1/tutorials/"+url.PathEscape(tutorialID)+"/heartbeat", req, nil)
}

// UpdateTutorialStatus calls POST /api/v1/tutorials/{id}/status.
func (c *Client) UpdateTutorialStatus(ctx context.Context, req *server.UpdateTutorialStatusRequest) (store.Tutorial, error) {
	var out store.Tutorial
	err := c.doJSON(ctx, http.MethodPost, "/api/v1/tutorials/"+url.PathEscape(req.TutorialID)+"/status", req, &out)
	return out, err
}

// GetReviewDetail calls GET /api/v1/reviews/{id}.
func (c *Client) GetReviewDetail(ctx context.Context, reviewID string, revision int) (server.ReviewDetailResponse, error) {
	path := "/api/v1/reviews/" + url.PathEscape(reviewID)
	if revision > 0 {
		path += "?revision=" + strconv.Itoa(revision)
	}
	var out server.ReviewDetailResponse
	err := c.doJSON(ctx, http.MethodGet, path, nil, &out)
	return out, err
}

// WatchTutorial streams GET /api/v1/tutorials/{id}/events until an actionable question or cancellation event arrives.
func (c *Client) WatchTutorial(ctx context.Context, tutorialID string, afterComment int64) (server.TutorialEvent, error) {
	cleanID := strings.TrimSpace(tutorialID)
	if cleanID == "" {
		return server.TutorialEvent{}, errors.New("tutorial id is required")
	}
	if afterComment < 0 {
		return server.TutorialEvent{}, errors.New("after_comment must be non-negative")
	}

	var matched server.TutorialEvent
	var stopErr = errors.New("matched tutorial event")
	targetURL := func(cursor int64) string {
		target := c.baseURL + "/api/v1/tutorials/" + url.PathEscape(cleanID) + "/events"
		if cursor > 0 {
			target += "?after_comment=" + strconv.FormatInt(cursor, 10)
		}
		return target
	}

	err := c.streamTutorialSSE(ctx, afterComment, targetURL, func(ev *server.TutorialEvent) error {
		if isTutorialWatchWakeupEvent(ev) {
			matched = *ev
			return stopErr
		}
		return nil
	})
	if errors.Is(err, stopErr) {
		if matched.AfterComment < afterComment {
			matched.AfterComment = afterComment
		}
		return matched, nil
	}
	return server.TutorialEvent{}, err
}

// StreamTutorialEvents connects to GET /api/v1/tutorials/events and delivers events to onEvent across reconnects.
func (c *Client) StreamTutorialEvents(ctx context.Context, afterComment int64, staleAfter time.Duration, onEvent func(*server.TutorialEvent) error) error {
	if afterComment < 0 {
		return errors.New("after_comment must be non-negative")
	}
	staleSec := int(staleAfter.Seconds())
	targetURL := func(cursor int64) string {
		q := url.Values{}
		if cursor > 0 {
			q.Set("after_comment", strconv.FormatInt(cursor, 10))
		}
		if staleSec > 0 {
			q.Set("stale_after_seconds", strconv.Itoa(staleSec))
		}
		target := c.baseURL + "/api/v1/tutorials/events"
		if encoded := q.Encode(); encoded != "" {
			target += "?" + encoded
		}
		return target
	}
	return c.streamTutorialSSE(ctx, afterComment, targetURL, onEvent)
}

func (c *Client) streamTutorialSSE(
	ctx context.Context,
	afterComment int64,
	targetFn func(cursor int64) string,
	onEvent func(*server.TutorialEvent) error,
) error {
	sseClient, closeSSE := c.newSSEClient()
	defer closeSSE()

	backoffs := []time.Duration{time.Second, 2 * time.Second, 5 * time.Second, 10 * time.Second}
	attempt := 0
	cursor := afterComment

	for {
		attemptCtx, attemptCancel := context.WithCancel(ctx)
		idleTimer := time.AfterFunc(sseIdleTimeout, attemptCancel)

		req, err := http.NewRequestWithContext(attemptCtx, http.MethodGet, targetFn(cursor), http.NoBody)
		if err != nil {
			idleTimer.Stop()
			attemptCancel()
			return err
		}
		req.Header.Set("Authorization", "Bearer "+c.token)
		req.Header.Set("Accept", "text/event-stream")
		req.Header.Set("Cache-Control", "no-cache")

		resp, err := sseClient.Do(req)
		if err != nil {
			idleTimer.Stop()
			attemptCancel()
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if waitErr := sleepWithContext(ctx, backoffs[min(attempt, len(backoffs)-1)]); waitErr != nil {
				return waitErr
			}
			attempt++
			continue
		}

		if resp.StatusCode != http.StatusOK {
			idleTimer.Stop()
			raw, _ := io.ReadAll(io.LimitReader(resp.Body, 64<<10))
			_ = resp.Body.Close()
			attemptCancel()
			apiErr := formatAPIError(resp.StatusCode, raw)
			if resp.StatusCode >= 400 && resp.StatusCode < 500 &&
				resp.StatusCode != http.StatusTooManyRequests &&
				resp.StatusCode != http.StatusRequestTimeout {
				return apiErr
			}
			if waitErr := sleepWithContext(ctx, backoffs[min(attempt, len(backoffs)-1)]); waitErr != nil {
				return waitErr
			}
			attempt++
			continue
		}

		idleTimer.Reset(sseIdleTimeout)
		progressed, nextCursor, readErr := readTutorialSSEStream(resp.Body, cursor, func() {
			idleTimer.Reset(sseIdleTimeout)
		}, onEvent)
		cursor = nextCursor
		idleTimer.Stop()
		_ = resp.Body.Close()
		attemptCancel()

		if errors.Is(readErr, errMaxSSEEventSize) {
			return readErr
		}
		if cbErr, ok := errors.AsType[*sseCallbackError](readErr); ok {
			return cbErr.err
		}
		if ctx.Err() != nil {
			return ctx.Err()
		}

		waitDur := backoffs[min(attempt, len(backoffs)-1)]
		if progressed {
			attempt = 0
			waitDur = backoffs[0]
		}
		if waitErr := sleepWithContext(ctx, waitDur); waitErr != nil {
			return waitErr
		}
		attempt++
	}
}

type sseCallbackError struct {
	err error
}

func (e *sseCallbackError) Error() string {
	return e.err.Error()
}

func (e *sseCallbackError) Unwrap() error {
	return e.err
}

func readTutorialSSEStream(
	r io.Reader,
	cursor int64,
	onLine func(),
	onEvent func(*server.TutorialEvent) error,
) (bool, int64, error) {
	reader := bufio.NewReaderSize(r, 64<<10)
	var (
		eventName  string
		dataLines  []string
		eventBytes int
		progressed bool
	)

	dispatch := func() error {
		if len(dataLines) == 0 {
			eventName = ""
			eventBytes = 0
			return nil
		}
		payload := strings.Join(dataLines, "\n")
		curName := eventName
		eventName = ""
		dataLines = nil
		eventBytes = 0

		var ev server.TutorialEvent
		if err := json.Unmarshal([]byte(payload), &ev); err != nil {
			return nil //nolint:nilerr // ignore malformed SSE frame payloads to keep the stream alive.
		}
		progressed = true
		if ev.Event == "" {
			ev.Event = curName
		}
		if ev.AfterComment > cursor {
			cursor = ev.AfterComment
		}
		if ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman && ev.Comment.ID > cursor {
			cursor = ev.Comment.ID
		}
		if onEvent != nil {
			if cbErr := onEvent(&ev); cbErr != nil {
				return &sseCallbackError{err: cbErr}
			}
		}
		return nil
	}

	for {
		line, err := readSSELine(reader, maxSSEEventBytes-eventBytes)
		if err != nil && !errors.Is(err, io.EOF) {
			return progressed, cursor, err
		}
		if line != "" {
			if onLine != nil {
				onLine()
			}
			trimmed := strings.TrimRight(line, "\r\n")
			switch {
			case trimmed == "":
				if cbErr := dispatch(); cbErr != nil {
					return true, cursor, cbErr
				}
			case strings.HasPrefix(trimmed, ":"):
				if trimmed == ": keepalive" {
					progressed = true
				}
			default:
				eventBytes += len(trimmed)
				if eventBytes > maxSSEEventBytes {
					return progressed, cursor, fmt.Errorf("%w (%d bytes)", errMaxSSEEventSize, eventBytes)
				}
				field, val, hasColon := strings.Cut(trimmed, ":")
				if hasColon {
					val = strings.TrimPrefix(val, " ")
				}
				switch field {
				case "event":
					eventName = val
				case "data":
					dataLines = append(dataLines, val)
				}
			}
		}
		if errors.Is(err, io.EOF) {
			if cbErr := dispatch(); cbErr != nil {
				return true, cursor, cbErr
			}
			return progressed, cursor, io.EOF
		}
	}
}

func isTutorialWatchWakeupEvent(ev *server.TutorialEvent) bool {
	switch ev.Event {
	case "tutorial.comment.created", "comment.replied":
		return ev.Comment != nil && ev.Comment.Author == store.CommentAuthorHuman
	case "tutorial.cancelled", "tutorial.deleted":
		return true
	}
	return false
}
