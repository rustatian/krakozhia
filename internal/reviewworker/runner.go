package reviewworker

import (
	"bufio"
	"bytes"
	"cmp"
	"context"
	"encoding/json/jsontext"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path"
	"path/filepath"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/reviewwf"
	"github.com/rustatian/krakozhia/internal/store"
	"github.com/rustatian/krakozhia/internal/workerenv"
)

const (
	maxReviewerJSONLLineBytes = 4 << 20
	maxReviewerStderrBytes    = 64 << 10
	followupFieldUnchanged    = "unchanged"
)

// Strict JSON Schema for Pass 1 and delta code review output.
// Every object includes additionalProperties: false and lists all properties in required for Codex strict mode.
const reviewAuditOutputSchemaJSON = `{
  "type": "object",
  "additionalProperties": false,
  "required": ["summary_md", "findings"],
  "properties": {
    "summary_md": { "type": "string" },
    "findings": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": [
          "title",
          "severity",
          "likelihood",
          "category",
          "file_path",
          "side",
          "start_line",
          "end_line",
          "body_md",
          "trigger_md",
          "suggested_fix_md",
          "references"
        ],
        "properties": {
          "title": { "type": "string" },
          "severity": { "type": "string", "enum": ["critical", "high", "medium", "low"] },
          "likelihood": { "type": "string", "enum": ["high", "medium", "low"] },
          "category": { "type": "string", "enum": ["bug", "security", "concurrency", "data_loss", "standards", "spec", "test", "performance", "simplification", "dead_test", "other"] },
          "file_path": { "type": "string" },
          "side": { "type": "string", "enum": ["after", "before", "general"] },
          "start_line": { "type": "integer" },
          "end_line": { "type": "integer" },
          "body_md": { "type": "string" },
          "trigger_md": { "type": "string" },
          "suggested_fix_md": { "type": "string" },
          "references": {
            "type": "array",
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": ["file_path", "symbol", "start_line", "end_line", "snippet"],
              "properties": {
                "file_path": { "type": "string" },
                "symbol": { "type": "string" },
                "start_line": { "type": "integer" },
                "end_line": { "type": "integer" },
                "snippet": { "type": "string" }
              }
            }
          }
        }
      }
    }
  }
}`

// Strict JSON Schema for reviewer follow-up / rebuttal turns.
const reviewFollowupOutputSchemaJSON = `{
  "type": "object",
  "additionalProperties": false,
  "required": ["stance", "body_md", "updated_severity", "updated_likelihood", "references"],
  "properties": {
    "stance": { "type": "string", "enum": ["maintained", "revised", "withdrawn"] },
    "body_md": { "type": "string" },
    "updated_severity": { "type": "string", "enum": ["unchanged", "critical", "high", "medium", "low"] },
    "updated_likelihood": { "type": "string", "enum": ["unchanged", "high", "medium", "low"] },
    "references": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["file_path", "symbol", "start_line", "end_line", "snippet"],
        "properties": {
          "file_path": { "type": "string" },
          "symbol": { "type": "string" },
          "start_line": { "type": "integer" },
          "end_line": { "type": "integer" },
          "snippet": { "type": "string" }
        }
      }
    }
  }
}`

type reviewerAuditPayload struct {
	SummaryMD string                     `json:"summary_md"`
	Findings  []store.ReviewFindingInput `json:"findings"`
}

type reviewerFollowupPayload struct {
	Stance            string                      `json:"stance"`
	BodyMD            string                      `json:"body_md"`
	UpdatedSeverity   string                      `json:"updated_severity,omitempty"`
	UpdatedLikelihood string                      `json:"updated_likelihood,omitempty"`
	References        []store.ReviewCodeReference `json:"references,omitempty"`
}

// Strict JSON Schema for Stage 1 Planner output.
const plannerOutputSchemaJSON = `{
  "type": "object",
  "additionalProperties": false,
  "required": ["summary", "selected", "skipped"],
  "properties": {
    "summary": { "type": "string" },
    "selected": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["lens", "node_key", "model", "focus_bullets", "target_bundles", "assigned_skills"],
        "properties": {
          "lens": { "type": "string", "enum": ["correctness-security", "standards-simplification", "tests-verification", "performance-systems", "infra-ops"] },
          "node_key": { "type": "string" },
          "model": { "type": "string", "enum": ["gemini-helium-high", "gemini-helium-medium"] },
          "focus_bullets": { "type": "array", "items": { "type": "string" } },
          "target_bundles": { "type": "array", "items": { "type": "string" } },
          "assigned_skills": { "type": "array", "items": { "type": "string" } }
        }
      }
    },
    "skipped": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["lens", "node_key", "reason"],
        "properties": {
          "lens": { "type": "string", "enum": ["correctness-security", "standards-simplification", "tests-verification", "performance-systems", "infra-ops"] },
          "node_key": { "type": "string" },
          "reason": { "type": "string" }
        }
      }
    }
  }
}`

// Strict JSON Schema for Stage 2 Synthesizer output.
const synthesizerOutputSchemaJSON = `{
  "type": "object",
  "additionalProperties": false,
  "required": ["summary_md", "clusters", "dismissals"],
  "properties": {
    "summary_md": { "type": "string" },
    "clusters": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["canonical_finding_id", "duplicate_ids", "found_by_nodes"],
        "properties": {
          "canonical_finding_id": { "type": "integer" },
          "duplicate_ids": { "type": "array", "items": { "type": "integer" } },
          "found_by_nodes": { "type": "array", "items": { "type": "string" } }
        }
      }
    },
    "dismissals": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["finding_id", "reason"],
        "properties": {
          "finding_id": { "type": "integer" },
          "reason": { "type": "string" }
        }
      }
    }
  }
}`

type reviewerRunOptions struct {
	Reviewer        string
	Binary          string
	AgyMode         string
	Model           string
	ReasoningEffort string
	EnableSubagents bool
	CodexProfile    string
	Prompt          string
	WorkDir         string
	RefDir          string
	RepoMapDir      string
	SkillDirs       []string
	SchemaPath      string
	OutFile         string
	ResumeSessionID string
}

func ensureCodexEffortProfile(effort string) (string, error) {
	clean := strings.ToLower(strings.TrimSpace(effort))
	if clean == "" {
		return "", nil
	}
	for _, r := range clean {
		ok := (r >= 'a' && r <= 'z') || (r >= '0' && r <= '9') || r == '-' || r == '_'
		if !ok {
			return "", fmt.Errorf("invalid codex reasoning effort %q", effort)
		}
	}
	codexHome := strings.TrimSpace(os.Getenv("CODEX_HOME"))
	if codexHome == "" {
		home, err := os.UserHomeDir()
		if err != nil {
			return "", fmt.Errorf("resolve home directory for codex profile: %w", err)
		}
		codexHome = filepath.Join(home, ".codex")
	}
	profileName := "krakozhia-" + clean
	targetPath := filepath.Join(codexHome, profileName+".config.toml")
	want := fmt.Appendf(nil, "model_reasoning_effort = %q\n", clean)
	if existing, err := os.ReadFile(targetPath); err == nil && bytes.Equal(existing, want) { //nolint:gosec // CODEX_HOME is operator-configured and effort is restricted to [a-z0-9_-].
		return profileName, nil
	}
	if err := os.MkdirAll(codexHome, 0o700); err != nil { //nolint:gosec // CODEX_HOME is operator-configured.
		return "", fmt.Errorf("create codex home dir: %w", err)
	}
	tmp, err := os.CreateTemp(codexHome, ".krakozhia-profile-*.tmp")
	if err != nil {
		return "", fmt.Errorf("create temp codex profile: %w", err)
	}
	tmpPath := tmp.Name()
	if err := tmp.Chmod(0o600); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath) //nolint:gosec // tmpPath is created by os.CreateTemp inside CODEX_HOME.
		return "", err
	}
	if _, err := tmp.Write(want); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath) //nolint:gosec // tmpPath is created by os.CreateTemp inside CODEX_HOME.
		return "", err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath) //nolint:gosec // tmpPath is created by os.CreateTemp inside CODEX_HOME.
		return "", err
	}
	if err := os.Rename(tmpPath, targetPath); err != nil { //nolint:gosec // Atomic rename inside operator-configured CODEX_HOME.
		_ = os.Remove(tmpPath) //nolint:gosec // tmpPath is created by os.CreateTemp inside CODEX_HOME.
		return "", fmt.Errorf("rename codex profile: %w", err)
	}
	return profileName, nil
}

type reviewerCLIResult struct {
	SessionID string
	FinalText string
	Stderr    string
}

func normalizeAgentKind(reviewer, bin string) string {
	switch strings.ToLower(strings.TrimSpace(reviewer)) {
	case store.ReviewerCodex:
		return store.ReviewerCodex
	case store.ReviewerAgy:
		return store.ReviewerAgy
	}
	base := strings.ToLower(path.Base(strings.ReplaceAll(bin, "\\", "/")))
	switch ext := path.Ext(base); ext {
	case ".exe", ".cmd", ".bat":
		base = strings.TrimSuffix(base, ext)
	}
	return base
}

func buildReviewerCommandArgs(opts *reviewerRunOptions) []string {
	kind := normalizeAgentKind(opts.Reviewer, opts.Binary)
	switch kind {
	case store.ReviewerCodex:
		// codex exec resume inherits cwd and profile from the stored thread and does not accept -C, --add-dir, -p, or --subagents.
		if opts.ResumeSessionID != "" {
			args := []string{"exec", "resume", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check"}
			if model := strings.TrimSpace(opts.Model); model != "" {
				args = append(args, "-m", model)
			}
			if opts.SchemaPath != "" {
				args = append(args, "--output-schema", opts.SchemaPath)
			}
			if opts.OutFile != "" {
				args = append(args, "-o", opts.OutFile)
			}
			return append(args, opts.ResumeSessionID, opts.Prompt)
		}
		args := []string{"exec", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check", "-C", opts.WorkDir}
		if model := strings.TrimSpace(opts.Model); model != "" {
			args = append(args, "-m", model)
		}
		if opts.EnableSubagents {
			args = append(args, "--subagents")
		}
		if profile := strings.TrimSpace(opts.CodexProfile); profile != "" {
			args = append(args, "-p", profile)
		}
		if opts.SchemaPath != "" {
			args = append(args, "--output-schema", opts.SchemaPath)
		}
		if opts.OutFile != "" {
			args = append(args, "-o", opts.OutFile)
		}
		return append(args, opts.Prompt)
	case "claude":
		args := []string{"-p", opts.Prompt, "--output-format", "stream-json", "--permission-mode", "plan", "--add-dir", opts.RefDir}
		if opts.RepoMapDir != "" {
			args = append(args, "--add-dir", opts.RepoMapDir)
		}
		for _, dir := range opts.SkillDirs {
			if trimmed := strings.TrimSpace(dir); trimmed != "" {
				args = append(args, "--add-dir", trimmed)
			}
		}
		if opts.ResumeSessionID != "" {
			args = append(args, "--resume", opts.ResumeSessionID)
		}
		return args
	default:
		mode := cmp.Or(strings.TrimSpace(opts.AgyMode), "plan")
		args := []string{"--no-server", "-p", opts.Prompt, "--output-format", "stream-json", "--mode", mode, "--dangerously-skip-permissions"}
		if model := strings.TrimSpace(opts.Model); model != "" {
			args = append(args, "--model", model)
		}
		args = append(args, "--add-dir", opts.RefDir)
		if opts.SchemaPath != "" {
			args = append(args, "--json-schema", opts.SchemaPath)
		}
		if opts.RepoMapDir != "" {
			args = append(args, "--add-dir", opts.RepoMapDir)
		}
		for _, dir := range opts.SkillDirs {
			if trimmed := strings.TrimSpace(dir); trimmed != "" {
				args = append(args, "--add-dir", trimmed)
			}
		}
		if opts.ResumeSessionID != "" {
			args = append(args, "-r", opts.ResumeSessionID)
		}
		return args
	}
}

func runReviewerCLI(
	ctx context.Context,
	opts *reviewerRunOptions,
	onProgress func(sessionID, stage string),
) (reviewerCLIResult, error) {
	args := buildReviewerCommandArgs(opts)
	cmd := exec.CommandContext(ctx, opts.Binary, args...) //nolint:gosec // opts.Binary is resolved via exec.LookPath from operator flags or defaults at worker startup.
	cmd.Dir = opts.WorkDir
	cmd.Env = workerenv.Filter(os.Environ(), workerenv.Options{})
	workerenv.ConfigureAgentProcessGroup(cmd)

	stdoutPipe, err := cmd.StdoutPipe()
	if err != nil {
		return reviewerCLIResult{}, fmt.Errorf("stdout pipe: %w", err)
	}
	var stderrBuf limitedBuffer
	stderrBuf.limit = maxReviewerStderrBytes
	cmd.Stderr = &stderrBuf

	if err := cmd.Start(); err != nil {
		return reviewerCLIResult{}, fmt.Errorf("start %s: %w", opts.Reviewer, err)
	}

	parsed := parseReviewerJSONLStream(stdoutPipe, onProgress)
	waitErr := cmd.Wait()

	finalText := parsed.FinalText
	if opts.OutFile != "" {
		if raw, readErr := os.ReadFile(opts.OutFile); readErr == nil && len(bytes.TrimSpace(raw)) > 0 {
			finalText = string(bytes.TrimSpace(raw))
		}
	}

	res := reviewerCLIResult{
		SessionID: parsed.SessionID,
		FinalText: strings.TrimSpace(finalText),
		Stderr:    strings.TrimSpace(stderrBuf.String()),
	}
	if waitErr != nil {
		if parsed.StreamError != "" {
			return res, fmt.Errorf("%w: %s", waitErr, parsed.StreamError)
		}
		return res, waitErr
	}
	if parsed.StreamError != "" {
		return res, errors.New(parsed.StreamError)
	}
	return res, nil
}

type limitedBuffer struct {
	buf   bytes.Buffer
	limit int
}

func (b *limitedBuffer) Write(p []byte) (int, error) {
	if b.limit <= 0 || b.buf.Len() < b.limit {
		remain := b.limit - b.buf.Len()
		if b.limit <= 0 || len(p) <= remain {
			_, _ = b.buf.Write(p)
		} else {
			_, _ = b.buf.Write(p[:remain])
		}
	}
	return len(p), nil
}

func (b *limitedBuffer) String() string {
	return b.buf.String()
}

type streamJSONLResultObject struct {
	ConversationID   string         `json:"conversation_id"`
	CamelConvID      string         `json:"conversationId"`
	SessionID        string         `json:"session_id"`
	Status           string         `json:"status"`
	IsError          bool           `json:"is_error"`
	Error            jsontext.Value `json:"error"`
	Message          jsontext.Value `json:"message"`
	Response         string         `json:"response"`
	Text             string         `json:"text"`
	StructuredOutput jsontext.Value `json:"structured_output"`
}

type streamJSONLEvent struct {
	Type             string         `json:"type"`
	Event            string         `json:"event"`
	StepType         string         `json:"step_type"`
	Status           string         `json:"status"`
	IsError          bool           `json:"is_error"`
	Error            jsontext.Value `json:"error"`
	ThreadID         string         `json:"thread_id"`
	ConversationID   string         `json:"conversation_id"`
	CamelConvID      string         `json:"conversationId"`
	SessionID        string         `json:"session_id"`
	Result           jsontext.Value `json:"result"`
	StructuredOutput jsontext.Value `json:"structured_output"`
	Response         string         `json:"response"`
	Text             string         `json:"text"`
	Content          string         `json:"content"`
	Message          jsontext.Value `json:"message"`
	ToolName         string         `json:"tool_name"`
	Name             string         `json:"name"`
	Item             *struct {
		Type    string `json:"type"`
		Text    string `json:"text"`
		Command string `json:"command"`
		Tool    string `json:"tool"`
	} `json:"item"`
}

type parsedStreamResult struct {
	SessionID   string
	FinalText   string
	StreamError string
}

func parseReviewerJSONLStream(r io.Reader, onProgress func(sessionID, stage string)) parsedStreamResult {
	scanner := bufio.NewScanner(r)
	scanner.Buffer(make([]byte, 64<<10), maxReviewerJSONLLineBytes)

	var (
		sessionID     string
		lastAgentText string
		streamError   string
		sawJSONLEvent bool
		rawLines      []string
	)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		if !sawJSONLEvent && len(rawLines) < 32 {
			rawLines = append(rawLines, line)
		}
		if line[0] != '{' {
			continue
		}
		var ev streamJSONLEvent
		if err := json.Unmarshal([]byte(line), &ev); err != nil {
			continue
		}
		if ev.Type != "" || ev.Event != "" {
			sawJSONLEvent = true
			rawLines = nil
		}
		resSessionID, resText, resErr := parseEventResult(ev.Result)
		if sid := cmp.Or(
			strings.TrimSpace(ev.ThreadID),
			strings.TrimSpace(ev.ConversationID),
			strings.TrimSpace(ev.CamelConvID),
			strings.TrimSpace(ev.SessionID),
			resSessionID,
		); sid != "" {
			sessionID = sid
		}

		if errText := extractEventError(&ev, resErr, resText); errText != "" {
			streamError = errText
			lastAgentText = ""
			continue
		}

		stage := stageLabelForEvent(&ev)
		if stage != "" && onProgress != nil {
			onProgress(sessionID, stage)
		}

		if txt := extractEventText(&ev, resText); txt != "" {
			lastAgentText = txt
		}
		if isTerminalResultEvent(&ev) && lastAgentText != "" {
			streamError = ""
		}
	}
	// Drain any remaining stdout if scanning stopped early (for example on an oversized line) so cmd.Wait never deadlocks.
	if scanner.Err() != nil {
		_, _ = io.Copy(io.Discard, r)
	}

	if !sawJSONLEvent && lastAgentText == "" && streamError == "" && len(rawLines) > 0 {
		lastAgentText = strings.Join(rawLines, "\n")
	}
	return parsedStreamResult{
		SessionID:   sessionID,
		FinalText:   lastAgentText,
		StreamError: streamError,
	}
}

func isErrorStatus(status string) bool {
	return strings.EqualFold(strings.TrimSpace(status), "error") ||
		strings.EqualFold(strings.TrimSpace(status), "failed")
}

func isTerminalResultEvent(ev *streamJSONLEvent) bool {
	kind := cmp.Or(strings.TrimSpace(ev.Type), strings.TrimSpace(ev.Event))
	return kind == "result" || kind == "turn.completed"
}

func extractJSONErrorText(raw jsontext.Value) string {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || bytes.Equal(trimmed, []byte("null")) || bytes.Equal(trimmed, []byte("{}")) {
		return ""
	}
	switch trimmed[0] {
	case '"':
		var s string
		if err := json.Unmarshal(trimmed, &s); err == nil {
			return strings.TrimSpace(s)
		}
		return ""
	case '{':
		var obj struct {
			Message string `json:"message"`
			Error   string `json:"error"`
		}
		if err := json.Unmarshal(trimmed, &obj); err == nil {
			if msg := cmp.Or(strings.TrimSpace(obj.Message), strings.TrimSpace(obj.Error)); msg != "" {
				return msg
			}
		}
		return string(trimmed)
	default:
		return string(trimmed)
	}
}

func extractEventError(ev *streamJSONLEvent, resErr, resText string) string {
	kind := cmp.Or(strings.TrimSpace(ev.Type), strings.TrimSpace(ev.Event))
	switch kind {
	case "step_update", "tool_use", "tool_call", "item.started", "item.completed":
		return ""
	}
	if resErr != "" {
		return resErr
	}
	evErr := extractJSONErrorText(ev.Error)
	isErrEvent := ev.IsError || evErr != "" || isErrorStatus(ev.Status) || kind == "error" || kind == "turn.failed"
	if !isErrEvent {
		return ""
	}
	return cmp.Or(
		evErr,
		extractJSONErrorText(ev.Message),
		resText,
		strings.TrimSpace(ev.Response),
		strings.TrimSpace(ev.Text),
		strings.TrimSpace(ev.Content),
		"reviewer stream reported error",
	)
}

func parseEventResult(raw jsontext.Value) (sessionID, text, errText string) {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || bytes.Equal(trimmed, []byte("null")) {
		return "", "", ""
	}
	if trimmed[0] == '"' {
		var s string
		if err := json.Unmarshal(trimmed, &s); err == nil {
			return "", strings.TrimSpace(s), ""
		}
		return "", "", ""
	}
	if trimmed[0] == '{' {
		var obj streamJSONLResultObject
		if err := json.Unmarshal(trimmed, &obj); err == nil {
			sid := cmp.Or(
				strings.TrimSpace(obj.ConversationID),
				strings.TrimSpace(obj.CamelConvID),
				strings.TrimSpace(obj.SessionID),
			)
			objErr := extractJSONErrorText(obj.Error)
			if obj.IsError || isErrorStatus(obj.Status) || objErr != "" {
				return sid, "", cmp.Or(
					objErr,
					extractJSONErrorText(obj.Message),
					strings.TrimSpace(obj.Response),
					strings.TrimSpace(obj.Text),
					"reviewer reported "+strings.ToLower(strings.TrimSpace(cmp.Or(obj.Status, "error"))),
				)
			}
			if so := rawJSONObjectString(obj.StructuredOutput); so != "" {
				return sid, so, ""
			}
			return sid, cmp.Or(strings.TrimSpace(obj.Response), strings.TrimSpace(obj.Text)), ""
		}
	}
	return "", "", ""
}

func rawJSONObjectString(raw jsontext.Value) string {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || trimmed[0] != '{' {
		return ""
	}
	return string(trimmed)
}

func stageLabelForEvent(ev *streamJSONLEvent) string {
	kind := cmp.Or(strings.TrimSpace(ev.Type), strings.TrimSpace(ev.Event))
	switch kind {
	case "thread.started", "session.started", "init":
		return "Started review session"
	case "turn.started":
		return "Analyzing diff and context"
	case "step_update":
		if tool := cmp.Or(strings.TrimSpace(ev.ToolName), strings.TrimSpace(ev.Name)); tool != "" {
			return "Calling tool: " + tool
		}
		if step := strings.TrimSpace(ev.StepType); step != "" {
			return "Running step: " + step
		}
		return "Reasoning over code paths"
	case "item.started":
		if ev.Item == nil {
			return ""
		}
		switch ev.Item.Type {
		case "command_execution":
			return "Running read-only inspection"
		case "mcp_tool_call":
			return "Querying krakozhia knowledge base"
		case "reasoning":
			return "Reasoning over code paths"
		case "agent_message":
			return "Drafting structured findings"
		}
	case "tool_use", "tool_call":
		tool := cmp.Or(ev.ToolName, ev.Name)
		if tool != "" {
			return "Calling tool: " + tool
		}
		return "Running tool"
	case "turn.completed", "result":
		return "Formatting final response"
	}
	return ""
}

func extractEventText(ev *streamJSONLEvent, resText string) string {
	if so := rawJSONObjectString(ev.StructuredOutput); so != "" {
		return so
	}
	if resText != "" {
		return resText
	}
	if ev.Item != nil && ev.Item.Type == "agent_message" && strings.TrimSpace(ev.Item.Text) != "" {
		return strings.TrimSpace(ev.Item.Text)
	}
	return cmp.Or(
		strings.TrimSpace(ev.Response),
		strings.TrimSpace(ev.Text),
		strings.TrimSpace(ev.Content),
	)
}

func decodeStructuredJSON[T any](raw string) (T, error) {
	var zero T
	cleaned := strings.TrimSpace(raw)
	if cleaned == "" {
		return zero, errors.New("reviewer returned empty output")
	}
	// Strip optional ```json ... ``` fences when a CLI wraps the payload.
	if strings.HasPrefix(cleaned, "```") {
		if nl := strings.IndexByte(cleaned, '\n'); nl >= 0 {
			cleaned = cleaned[nl+1:]
		}
		cleaned = strings.TrimSuffix(strings.TrimSpace(cleaned), "```")
		cleaned = strings.TrimSpace(cleaned)
	}

	var out T
	if err := json.Unmarshal([]byte(cleaned), &out); err == nil {
		return out, nil
	}
	// Fall back to the outermost JSON object if prose preceded or followed it.
	start := strings.IndexByte(cleaned, '{')
	end := strings.LastIndexByte(cleaned, '}')
	if start >= 0 && end > start {
		if err := json.Unmarshal([]byte(cleaned[start:end+1]), &out); err == nil {
			return out, nil
		}
	}
	return zero, errors.New("failed to parse structured JSON output")
}

func isAuthExpiredOutput(err error, stderr, output string) bool {
	combined := strings.ToLower(strings.Join([]string{
		fmt.Sprint(err),
		stderr,
		output,
	}, " "))
	markers := []string{
		"401 unauthorized",
		"authentication failed",
		"reauthenticationrequired",
		"token expired",
		"please run codex login",
		"not logged in",
		"login required",
		"invalid api key",
	}
	return slices.ContainsFunc(markers, func(m string) bool {
		return strings.Contains(combined, m)
	})
}

func buildAuditPromptInput(
	reviewer string,
	detail *api.ReviewDetailResponse,
	mode string,
	baseRevision int,
	ws *auditWorkspace,
) reviewwf.AuditPromptInput {
	reviewSnapshotDir := filepath.Join(ws.refDir, "review")
	in := reviewwf.AuditPromptInput{
		ReviewID:            detail.Review.ID,
		Title:               detail.Review.Title,
		Project:             detail.Review.Project,
		RepoFullName:        detail.Review.RepoFullName,
		Branch:              detail.Review.Branch,
		BaseRef:             detail.Review.BaseRef,
		BaseSHA:             detail.Revision.BaseSHA,
		Revision:            detail.Revision.Revision,
		SnapshotDir:         reviewSnapshotDir,
		MaxFilesPerBundle:   reviewwf.MaxFilesPerReviewBundle,
		KrakozhiaSkillPath:  filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"),
		HostSkillCountLabel: strconv.Itoa(ws.hostSkillCount),
		HostSkillsPath:      cmp.Or(ws.hostSkillsPath, filepath.Join(reviewSnapshotDir, "HOST_SKILLS.md")),
		SkillDirs:           ws.skillDirs,
		RepoMapDir:          ws.repoMapDir,
		RepoOverlayDir:      ws.repoOverlayDir,
	}
	if mode == store.AuditModeDelta && baseRevision > 0 {
		in.BaseRevision = baseRevision
		in.BaseSnapshotDir = filepath.Join(ws.refDir, "base_revision")
	}
	if ws.bundleCount > 0 {
		in.BundleCountLabel = strconv.Itoa(ws.bundleCount)
	}
	if ws.globalInstructions != "" {
		in.GlobalInstructionsPath = filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md")
	}
	if ws.designDocID != "" {
		in.DesignDocID = ws.designDocID
		in.DesignDocPath = filepath.Join(reviewSnapshotDir, "DESIGN_DOC.md")
	}
	if ws.learningCount > 0 {
		in.LearningCountLabel = strconv.Itoa(ws.learningCount)
		in.LearningsPath = filepath.Join(reviewSnapshotDir, "LEARNINGS.md")
	}
	if ws.hasPriorTriage {
		in.PriorTriagePath = filepath.Join(reviewSnapshotDir, "PRIOR_TRIAGE.md")
	}
	if ws.repoOverlayDir != "" {
		in.RepoOverlayShortSHA = detail.Revision.BaseSHA[:min(12, len(detail.Revision.BaseSHA))]
	}
	// Codex loads <WorkDir>/AGENTS.md automatically on every turn; avoid duplicating it in Turn 1.
	if ws.globalInstructions != "" && normalizeAgentKind(reviewer, "") != store.ReviewerCodex {
		in.InlineGlobalInstructions = ws.globalInstructions
	}
	return in
}

func buildReviewerAuditPrompt(
	reviewer string,
	detail *api.ReviewDetailResponse,
	mode string,
	baseRevision int,
	ws *auditWorkspace,
) string {
	in := buildAuditPromptInput(reviewer, detail, mode, baseRevision, ws)
	return reviewwf.BuildAuditPrompt(&in)
}

func buildSpecialistAuditPrompt(
	task reviewwf.ReviewerTaskInput,
	detail *api.ReviewDetailResponse,
	ws *auditWorkspace,
) string {
	spec, _ := reviewwf.LookupSpecialistLens(task.Lens)
	return reviewwf.BuildSpecialistAuditPrompt(&reviewwf.SpecialistAuditPromptInput{
		Audit:          buildAuditPromptInput(string(task.Reviewer), detail, string(task.Mode), task.BaseRevision, ws),
		Lens:           task.Lens,
		LensLabel:      cmp.Or(spec.Label, task.Lens),
		LensFocusRules: spec.FocusRules,
		FocusMD:        task.FocusMD,
		TargetBundles:  task.TargetBundles,
		AssignedSkills: task.AssignedSkills,
	})
}

func buildPlannerPrompt(
	task reviewwf.PlanAuditTaskInput,
	detail *api.ReviewDetailResponse,
	ws *auditWorkspace,
) string {
	return reviewwf.BuildPlannerPrompt(&reviewwf.PlannerPromptInput{
		Audit:             buildAuditPromptInput(store.ReviewerAgy, detail, string(task.Mode), task.BaseRevision, ws),
		CandidateSkills:   task.Gate.CandidateSkills,
		Bundles:           task.Gate.Bundles,
		DocsOnly:          task.Gate.DocsOnly,
		NonDocFiles:       task.Gate.NonDocFiles,
		ChangedLines:      task.Gate.ChangedLines,
		MaxSelectedLenses: reviewwf.MaxActiveSpecialistLenses,
	})
}

func buildSynthesizerPrompt(
	detail *api.ReviewDetailResponse,
	mode string,
	baseRevision int,
	ws *auditWorkspace,
	rawPath string,
	rawCount int,
) string {
	return reviewwf.BuildSynthesizerPrompt(&reviewwf.SynthesizerPromptInput{
		Audit:           buildAuditPromptInput(store.ReviewerAgy, detail, mode, baseRevision, ws),
		RawFindingsPath: rawPath,
		RawFindingCount: rawCount,
	})
}

var retryAfterSecondsRE = regexp.MustCompile(`(?i)(?:retry[- ]after[:=\s]+|try again in\s+)(\d+)\s*(?:s|sec|seconds)?`)

func parseRateLimitRetryDelay(err error, stderr, output string) (time.Duration, bool) {
	combined := strings.ToLower(strings.Join([]string{
		fmt.Sprint(err),
		stderr,
		output,
	}, " "))
	rateLimitMarkers := []string{
		"429 too many requests",
		"status 429",
		"http 429",
		"rate limit",
		"rate_limit",
		"too many requests",
		"resource_exhausted",
		"quota exceeded",
	}
	if !slices.ContainsFunc(rateLimitMarkers, func(m string) bool {
		return strings.Contains(combined, m)
	}) {
		return 0, false
	}
	delay := time.Minute
	if sub := retryAfterSecondsRE.FindStringSubmatch(combined); len(sub) == 2 {
		if secs, convErr := strconv.Atoi(sub[1]); convErr == nil && secs > 0 {
			delay = min(max(time.Duration(secs)*time.Second, 5*time.Second), 5*time.Minute)
		}
	}
	return delay, true
}

func isDeterministicCLIError(err error, stderr, output string) bool {
	combined := strings.ToLower(strings.Join([]string{
		fmt.Sprint(err),
		stderr,
		output,
	}, " "))
	markers := []string{
		"unknown flag",
		"unexpected argument",
		"unrecognized option",
		"invalid json schema",
		"invalid_json_schema",
		"model_not_found",
		"model not found",
		"content policy",
		"safety filter",
	}
	return slices.ContainsFunc(markers, func(m string) bool {
		return strings.Contains(combined, m)
	})
}

func buildReviewerFollowupPrompt(
	detail *api.ReviewDetailResponse,
	finding *store.ReviewFinding,
	author string,
	messageID int64,
	question string,
	ws *auditWorkspace,
	inlineGlobal bool,
) string {
	reviewSnapshotDir := filepath.Join(ws.refDir, "review")
	prior := make([]reviewwf.FollowupMessageInput, 0, len(finding.Messages))
	for i := range finding.Messages {
		m := &finding.Messages[i]
		if messageID > 0 && m.ID == messageID {
			continue
		}
		prior = append(prior, reviewwf.FollowupMessageInput{
			Author: m.Author,
			Stance: m.Stance,
			BodyMD: m.BodyMD,
		})
	}
	in := reviewwf.FollowupPromptInput{
		ReviewID:            detail.Review.ID,
		RevisionLabel:       strconv.Itoa(detail.Revision.Revision),
		FindingIDLabel:      strconv.FormatInt(finding.ID, 10),
		FindingTitle:        finding.Title,
		FilePath:            finding.FilePath,
		Side:                finding.Side,
		LineRangeLabel:      fmt.Sprintf("L%d-%d", finding.StartLine, finding.EndLine),
		Severity:            finding.Severity,
		Likelihood:          finding.Likelihood,
		BodyMD:              finding.BodyMD,
		TriggerMD:           finding.TriggerMD,
		PriorMessages:       prior,
		Author:              author,
		Question:            question,
		SnapshotDir:         reviewSnapshotDir,
		KrakozhiaSkillPath:  filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"),
		HostSkillCountLabel: strconv.Itoa(ws.hostSkillCount),
		HostSkillsPath:      cmp.Or(ws.hostSkillsPath, filepath.Join(reviewSnapshotDir, "HOST_SKILLS.md")),
		SkillDirs:           ws.skillDirs,
		RepoMapDir:          ws.repoMapDir,
		RepoOverlayDir:      ws.repoOverlayDir,
	}
	if ws.globalInstructions != "" {
		in.GlobalInstructionsPath = filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md")
	}
	if ws.designDocID != "" {
		in.DesignDocID = ws.designDocID
		in.DesignDocPath = filepath.Join(reviewSnapshotDir, "DESIGN_DOC.md")
	}
	if ws.learningCount > 0 {
		in.LearningCountLabel = strconv.Itoa(ws.learningCount)
		in.LearningsPath = filepath.Join(reviewSnapshotDir, "LEARNINGS.md")
	}
	if ws.hasPriorTriage {
		in.PriorTriagePath = filepath.Join(reviewSnapshotDir, "PRIOR_TRIAGE.md")
	}
	if ws.repoOverlayDir != "" {
		in.RepoOverlayShortSHA = detail.Revision.BaseSHA[:min(12, len(detail.Revision.BaseSHA))]
	}
	if inlineGlobal && ws.globalInstructions != "" {
		in.InlineGlobalInstructions = ws.globalInstructions
	}
	return reviewwf.BuildFollowupPrompt(&in)
}
