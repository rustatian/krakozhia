package httpx

import (
	jsonv2 "encoding/json/v2"
	"errors"
	"fmt"
	"net/http"
	"time"
)

const (
	// SSEKeepaliveInterval is the default keepalive comment interval for long-lived SSE streams.
	SSEKeepaliveInterval = 25 * time.Second
	// SSEWriteTimeout bounds each SSE frame write and flush.
	SSEWriteTimeout = 15 * time.Second
)

// BeginSSE sets standard Server-Sent Events headers and returns the ResponseController.
func BeginSSE(w http.ResponseWriter) *http.ResponseController {
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("X-Content-Type-Options", "nosniff")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("Connection", "keep-alive")
	w.Header().Set("X-Accel-Buffering", "no")
	return http.NewResponseController(w)
}

// WriteAndFlushSSE runs writeFn with a bounded write deadline and flushes the response.
func WriteAndFlushSSE(rc *http.ResponseController, writeFn func() error) error {
	_ = rc.SetWriteDeadline(time.Now().Add(SSEWriteTimeout))
	defer func() { _ = rc.SetWriteDeadline(time.Time{}) }()

	if err := writeFn(); err != nil {
		return err
	}
	if err := rc.Flush(); err != nil && !errors.Is(err, http.ErrNotSupported) {
		return err
	}
	return nil
}

// WriteSSEEvent marshals payload as JSON and writes a named SSE event frame.
func WriteSSEEvent(w http.ResponseWriter, rc *http.ResponseController, event string, payload any) error {
	raw, err := jsonv2.Marshal(payload)
	if err != nil {
		return err
	}
	return WriteAndFlushSSE(rc, func() error {
		_, err := fmt.Fprintf(w, "event: %s\ndata: %s\n\n", event, raw)
		return err
	})
}
