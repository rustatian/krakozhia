package cli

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

	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	maxReviewerJSONLLineBytes = 4 << 20
	maxReviewerStderrBytes    = 64 << 10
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
    "updated_severity": { "type": "string", "enum": ["", "critical", "high", "medium", "low"] },
    "updated_likelihood": { "type": "string", "enum": ["", "high", "medium", "low"] },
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

type reviewerRunOptions struct {
	Reviewer        string
	Binary          string
	AgyMode         string
	Prompt          string
	WorkDir         string
	RefDir          string
	RepoMapDir      string
	SkillDirs       []string
	SchemaPath      string
	OutFile         string
	ResumeSessionID string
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
		// codex exec resume inherits cwd from the stored thread and does not accept -C/--add-dir.
		if opts.ResumeSessionID != "" {
			args := []string{"exec", "resume", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check"}
			if opts.SchemaPath != "" {
				args = append(args, "--output-schema", opts.SchemaPath)
			}
			if opts.OutFile != "" {
				args = append(args, "-o", opts.OutFile)
			}
			return append(args, opts.ResumeSessionID, opts.Prompt)
		}
		args := []string{"exec", "--dangerously-bypass-approvals-and-sandbox", "--json", "--skip-git-repo-check", "-C", opts.WorkDir}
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
		args := []string{"-p", opts.Prompt, "--output-format", "stream-json", "--mode", mode, "--add-dir", opts.RefDir}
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
	configureAgentProcessGroup(cmd)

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
		return res, waitErr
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
	Response         string         `json:"response"`
	Text             string         `json:"text"`
	StructuredOutput jsontext.Value `json:"structured_output"`
}

type streamJSONLEvent struct {
	Type             string         `json:"type"`
	Event            string         `json:"event"`
	StepType         string         `json:"step_type"`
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
	SessionID string
	FinalText string
}

func parseReviewerJSONLStream(r io.Reader, onProgress func(sessionID, stage string)) parsedStreamResult {
	scanner := bufio.NewScanner(r)
	scanner.Buffer(make([]byte, 64<<10), maxReviewerJSONLLineBytes)

	var (
		sessionID     string
		lastAgentText string
		rawLines      []string
	)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		if len(rawLines) < 32 {
			rawLines = append(rawLines, line)
		}
		if line[0] != '{' {
			continue
		}
		var ev streamJSONLEvent
		if err := json.Unmarshal([]byte(line), &ev); err != nil {
			continue
		}
		resSessionID, resText := parseEventResult(ev.Result)
		if sid := cmp.Or(
			strings.TrimSpace(ev.ThreadID),
			strings.TrimSpace(ev.ConversationID),
			strings.TrimSpace(ev.CamelConvID),
			strings.TrimSpace(ev.SessionID),
			resSessionID,
		); sid != "" {
			sessionID = sid
		}

		stage := stageLabelForEvent(&ev)
		if stage != "" && onProgress != nil {
			onProgress(sessionID, stage)
		}

		if txt := extractEventText(&ev, resText); txt != "" {
			lastAgentText = txt
		}
	}
	// Drain any remaining stdout if scanning stopped early (for example on an oversized line) so cmd.Wait never deadlocks.
	if scanner.Err() != nil {
		_, _ = io.Copy(io.Discard, r)
	}

	if lastAgentText == "" && len(rawLines) > 0 {
		lastAgentText = strings.Join(rawLines, "\n")
	}
	return parsedStreamResult{
		SessionID: sessionID,
		FinalText: lastAgentText,
	}
}

func parseEventResult(raw jsontext.Value) (sessionID, text string) {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) == 0 || bytes.Equal(trimmed, []byte("null")) {
		return "", ""
	}
	if trimmed[0] == '"' {
		var s string
		if err := json.Unmarshal(trimmed, &s); err == nil {
			return "", strings.TrimSpace(s)
		}
		return "", ""
	}
	if trimmed[0] == '{' {
		var obj streamJSONLResultObject
		if err := json.Unmarshal(trimmed, &obj); err == nil {
			sid := cmp.Or(
				strings.TrimSpace(obj.ConversationID),
				strings.TrimSpace(obj.CamelConvID),
				strings.TrimSpace(obj.SessionID),
			)
			if so := rawJSONObjectString(obj.StructuredOutput); so != "" {
				return sid, so
			}
			return sid, cmp.Or(strings.TrimSpace(obj.Response), strings.TrimSpace(obj.Text))
		}
	}
	return "", ""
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

func buildReviewerAuditPrompt(
	detail *server.ReviewDetailResponse,
	mode string,
	baseRevision int,
	ws *auditWorkspace,
) string {
	reviewSnapshotDir := filepath.Join(ws.refDir, "review")
	var b strings.Builder
	if mode == store.AuditModeDelta && baseRevision > 0 {
		fmt.Fprintf(&b, "Perform a read-only delta code review of krakozhia review %q (%s), verifying changes from Revision %d to Revision %d.\n\n",
			detail.Review.ID, detail.Review.Title, baseRevision, detail.Revision.Revision)
	} else {
		fmt.Fprintf(&b, "Perform an independent, thorough, read-only code review of krakozhia review %q (%s), Revision %d.\n\n",
			detail.Review.ID, detail.Review.Title, detail.Revision.Revision)
	}

	fmt.Fprintf(&b, "Metadata:\n- Project: %s\n- Branch: %s -> %s\n- Revision: %d\n",
		detail.Review.Project, detail.Review.Branch, detail.Review.BaseRef, detail.Revision.Revision)
	fmt.Fprintf(&b, "- Materialized snapshot (read-only): %s\n", reviewSnapshotDir)
	if ws.globalInstructions != "" {
		fmt.Fprintf(&b, "- Global instructions (AGENTS.md): %s\n", filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}
	if ws.hasProjectBrief {
		fmt.Fprintf(&b, "- Project brief (from krakozhia): %s\n", filepath.Join(reviewSnapshotDir, "PROJECT_BRIEF.md"))
	}
	if ws.learningCount > 0 {
		fmt.Fprintf(&b, "- Active krakozhia learnings (%d rules): %s\n", ws.learningCount, filepath.Join(reviewSnapshotDir, "LEARNINGS.md"))
	}
	if ws.hasPriorTriage {
		fmt.Fprintf(&b, "- Prior revision triage decisions: %s\n", filepath.Join(reviewSnapshotDir, "PRIOR_TRIAGE.md"))
	}
	fmt.Fprintf(&b, "- Krakozhia skill: %s\n", filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"))
	fmt.Fprintf(&b, "- Available host skills catalog (%d skills): %s\n", ws.hostSkillCount, filepath.Join(reviewSnapshotDir, "HOST_SKILLS.md"))
	if len(ws.skillDirs) > 0 {
		fmt.Fprintf(&b, "- Host skill directories (read-only): %s\n", strings.Join(ws.skillDirs, ", "))
	}
	if mode == store.AuditModeDelta && baseRevision > 0 {
		fmt.Fprintf(&b, "- Previous revision %d snapshot (read-only): %s\n", baseRevision, filepath.Join(ws.refDir, "base_revision"))
	}
	if ws.repoMapDir != "" {
		fmt.Fprintf(&b, "- Local repository checkout (read-only, never modify files): %s\n", ws.repoMapDir)
	}

	if ws.globalInstructions != "" {
		b.WriteString("\n## Global Instructions (from krakozhia)\n\n")
		b.WriteString(ws.globalInstructions)
		b.WriteString("\n")
	}

	b.WriteString("\nReview Rules:\n")
	b.WriteString("1. Read manifest.md, review.json (summary, tests, comments), diffs/, files/, and before/ under the materialized snapshot. Use your subagents freely to inspect callers, tests, and specs.\n")
	b.WriteString("2. Read LEARNINGS.md and PROJECT_BRIEF.md when present, and use the full krakozhia knowledge base via MCP (search_knowledge, get_document, get_note, list_documents, find_related, get_learnings, get_project_brief) or the krakozhia CLI to verify specs, prior decisions, operational facts, and standing rules.\n")
	b.WriteString("3. Inspect HOST_SKILLS.md and read the SKILL.md (and relevant references/) for every installed host skill that applies to the touched languages, frameworks, or domains (for example use-modern-go, temporal-developer, code-security, rust-review, postgres-best-practices) and treat those skills and krakozhia learnings as binding review standards.\n")
	b.WriteString("4. Actively review for simplification and dead code under our krakozhia rules (code-review-principles, unslop): flag dead code, unused helpers, unnecessary wrappers or abstractions, overdefensive validations, duplicated logic, and overly complex flows using category \"simplification\".\n")
	b.WriteString("5. Actively review tests under our krakozhia rules (test-design-and-table-style): flag dead tests, trivial smoke tests, tautological or mock-only tests, and redundant test bloat using category \"dead_test\".\n")
	b.WriteString("6. If PRIOR_TRIAGE.md is present (delta review), verify that prior confirmed findings are fixed cleanly and do not re-raise dismissed verdicts or policy decisions unless new code in this delta directly contradicts the dismissal.\n")
	b.WriteString("7. Validate every potential finding against real code paths before reporting it: state the exact trigger, preconditions, likelihood (high/medium/low), and real user or operator impact. Skip speculative nits, synthetic API misuse without a realistic caller, and unchanged base-branch behavior.\n")
	b.WriteString("8. Never modify repository files, workspace files, or git state.\n")
	b.WriteString("9. Return ONLY valid JSON matching the required output schema. Write all English prose in ASD-STE100 Simplified Technical English without em-dashes or en-dashes.\n")
	return b.String()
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
	detail *server.ReviewDetailResponse,
	finding *store.ReviewFinding,
	author string,
	messageID int64,
	question string,
	ws *auditWorkspace,
) string {
	reviewSnapshotDir := filepath.Join(ws.refDir, "review")
	var b strings.Builder
	fmt.Fprintf(&b, "Respond to a follow-up %s on finding #%d (%s) in krakozhia review %q (Revision %d).\n\n",
		author, finding.ID, finding.Title, detail.Review.ID, detail.Revision.Revision)
	if finding.FilePath != "" {
		fmt.Fprintf(&b, "Finding Location: %s (%s L%d-%d)\n", finding.FilePath, finding.Side, finding.StartLine, finding.EndLine)
	}
	fmt.Fprintf(&b, "Original Finding (%s / %s):\n%s\n", finding.Severity, finding.Likelihood, finding.BodyMD)
	if finding.TriggerMD != "" {
		fmt.Fprintf(&b, "\nOriginal Trigger:\n%s\n", finding.TriggerMD)
	}
	priorCount := 0
	for i := range finding.Messages {
		m := &finding.Messages[i]
		if messageID > 0 && m.ID == messageID {
			continue
		}
		if priorCount == 0 {
			b.WriteString("\nPrior Discussion:\n")
		}
		priorCount++
		fmt.Fprintf(&b, "- [%s %s] %s\n", m.Author, m.Stance, m.BodyMD)
	}
	fmt.Fprintf(&b, "\nNew %s Message:\n%s\n", author, question)
	fmt.Fprintf(&b, "\nRead-only snapshot: %s\n", reviewSnapshotDir)
	if ws.globalInstructions != "" {
		fmt.Fprintf(&b, "Global instructions (AGENTS.md): %s\n", filepath.Join(reviewSnapshotDir, "GLOBAL_AGENTS.md"))
	}
	if ws.hasProjectBrief {
		fmt.Fprintf(&b, "Project brief: %s\n", filepath.Join(reviewSnapshotDir, "PROJECT_BRIEF.md"))
	}
	if ws.learningCount > 0 {
		fmt.Fprintf(&b, "Active krakozhia learnings (%d rules): %s\n", ws.learningCount, filepath.Join(reviewSnapshotDir, "LEARNINGS.md"))
	}
	if ws.hasPriorTriage {
		fmt.Fprintf(&b, "Prior revision triage verdicts: %s\n", filepath.Join(reviewSnapshotDir, "PRIOR_TRIAGE.md"))
	}
	fmt.Fprintf(&b, "Krakozhia skill: %s\n", filepath.Join(reviewSnapshotDir, "KRAKOZHIA_SKILL.md"))
	fmt.Fprintf(&b, "Available host skills catalog (%d skills): %s\n", ws.hostSkillCount, filepath.Join(reviewSnapshotDir, "HOST_SKILLS.md"))
	if ws.repoMapDir != "" {
		fmt.Fprintf(&b, "Read-only local checkout: %s\n", ws.repoMapDir)
	}
	b.WriteString("\nRe-verify the claim against real code paths. Choose stance:\n")
	b.WriteString("- \"withdrawn\": if the challenge proves the finding is not reachable or is a false positive.\n")
	b.WriteString("- \"revised\": if the issue exists but its severity, likelihood, or scope needs adjustment.\n")
	b.WriteString("- \"maintained\": if the issue still holds, citing concrete code paths and trigger evidence.\n")
	b.WriteString("Return ONLY valid JSON matching the required output schema, in ASD-STE100 Simplified Technical English without em-dashes or en-dashes.\n")
	return b.String()
}
