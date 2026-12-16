package cli

import (
	"slices"
	"strings"
	"testing"
)

func TestBuildReviewerCommandArgs(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name     string
		opts     reviewerRunOptions
		wantHas  []string
		wantLack []string
	}{
		{
			name: "codex_full_read_only",
			opts: reviewerRunOptions{
				Reviewer:   "codex",
				Binary:     "/usr/local/bin/codex",
				Prompt:     "review this",
				WorkDir:    "/tmp/work",
				SchemaPath: "/tmp/schema.json",
				OutFile:    "/tmp/out.json",
			},
			wantHas: []string{"exec", "--sandbox", "read-only", "--json", "--skip-git-repo-check", "-C", "/tmp/work", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "review this"},
		},
		{
			name: "codex_resume_omits_sandbox_and_cd",
			opts: reviewerRunOptions{
				Reviewer:        "codex",
				Binary:          "codex.cmd",
				Prompt:          "verify delta",
				WorkDir:         "/tmp/work",
				SchemaPath:      "/tmp/schema.json",
				OutFile:         "/tmp/out.json",
				ResumeSessionID: "thread-99",
			},
			wantHas:  []string{"exec", "resume", "--json", "--skip-git-repo-check", "--output-schema", "/tmp/schema.json", "-o", "/tmp/out.json", "thread-99", "verify delta"},
			wantLack: []string{"--sandbox", "-C", "--add-dir"},
		},
		{
			name: "agy_full_with_repo_map",
			opts: reviewerRunOptions{
				Reviewer:   "agy",
				Binary:     "/home/user/.local/bin/agy",
				AgyMode:    "plan",
				Prompt:     "review this",
				RefDir:     "/tmp/ref",
				RepoMapDir: "/repo/krakozhia",
				SchemaPath: "/tmp/schema.json",
			},
			wantHas:  []string{"-p", "review this", "--output-format", "stream-json", "--sandbox", "--mode", "plan", "--add-dir", "/tmp/ref", "/repo/krakozhia", "--json-schema", "/tmp/schema.json"},
			wantLack: []string{"-r"},
		},
		{
			name: "agy_resume_includes_r_flag",
			opts: reviewerRunOptions{
				Reviewer:        "agy",
				Binary:          "agy",
				Prompt:          "recheck",
				RefDir:          "/tmp/ref",
				ResumeSessionID: "conv-123",
			},
			wantHas: []string{"-p", "recheck", "--output-format", "stream-json", "--sandbox", "--mode", "plan", "-r", "conv-123"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := buildReviewerCommandArgs(&tc.opts)
			for _, w := range tc.wantHas {
				if !slices.Contains(got, w) {
					t.Errorf("args %v missing expected token %q", got, w)
				}
			}
			for _, bad := range tc.wantLack {
				if slices.Contains(got, bad) {
					t.Errorf("args %v contains forbidden token %q", got, bad)
				}
			}
		})
	}
}

func TestParseReviewerJSONLStreamAndDecode(t *testing.T) {
	t.Parallel()

	stream := strings.Join([]string{
		`{"type":"thread.started","thread_id":"codex-th-42"}`,
		`{"type":"turn.started"}`,
		`{"type":"item.started","item":{"type":"mcp_tool_call","tool":"get_learnings"}}`,
		`{"type":"item.completed","item":{"type":"agent_message","text":"{\"summary_md\":\"Checked all files.\",\"findings\":[]}"}}`,
		`{"type":"turn.completed"}`,
	}, "\n")

	var stages []string
	parsed := parseReviewerJSONLStream(strings.NewReader(stream), func(_, stage string) {
		stages = append(stages, stage)
	})
	if parsed.SessionID != "codex-th-42" {
		t.Fatalf("SessionID = %q, want codex-th-42", parsed.SessionID)
	}
	if len(stages) < 3 {
		t.Fatalf("expected multiple progress stages, got %v", stages)
	}
	payload, err := decodeStructuredJSON[reviewerAuditPayload](parsed.FinalText)
	if err != nil {
		t.Fatalf("decodeStructuredJSON: %v", err)
	}
	if payload.SummaryMD != "Checked all files." || len(payload.Findings) != 0 {
		t.Fatalf("unexpected decoded payload: %+v", payload)
	}

	// Verify agy 1.5.32 stream-json format (event, conversation_id, step_update, nested result.structured_output).
	agyStream := strings.Join([]string{
		`{"event":"init","conversation_id":"agy-conv-99","message":{"role":"system"}}`,
		`{"event":"step_update","step_type":"TOOL_CALL","tool_name":"read_file"}`,
		`{"event":"result","result":{"conversation_id":"agy-conv-99","status":"SUCCESS","response":"{\"summary_md\":\"fallback\",\"findings\":[]}","structured_output":{"summary_md":"Verified all paths.","findings":[]}}}`,
	}, "\n")
	var agyStages []string
	agyParsed := parseReviewerJSONLStream(strings.NewReader(agyStream), func(_, stage string) {
		agyStages = append(agyStages, stage)
	})
	if agyParsed.SessionID != "agy-conv-99" {
		t.Fatalf("agy SessionID = %q, want agy-conv-99", agyParsed.SessionID)
	}
	if !slices.Contains(agyStages, "Calling tool: read_file") {
		t.Fatalf("expected tool stage in %v", agyStages)
	}
	agyPayload, err := decodeStructuredJSON[reviewerAuditPayload](agyParsed.FinalText)
	if err != nil {
		t.Fatalf("decodeStructuredJSON(agy): %v (raw=%q)", err, agyParsed.FinalText)
	}
	if agyPayload.SummaryMD != "Verified all paths." || len(agyPayload.Findings) != 0 {
		t.Fatalf("unexpected agy payload: %+v", agyPayload)
	}

	// Verify fenced JSON decoding fallback for follow-up replies.
	fenced := "```json\n{\"stance\":\"withdrawn\",\"body_md\":\"Not reachable.\",\"updated_severity\":\"\",\"updated_likelihood\":\"\",\"references\":[]}\n```"
	follow, err := decodeStructuredJSON[reviewerFollowupPayload](fenced)
	if err != nil {
		t.Fatalf("decodeStructuredJSON(fenced): %v", err)
	}
	if follow.Stance != "withdrawn" || follow.BodyMD != "Not reachable." {
		t.Fatalf("unexpected followup payload: %+v", follow)
	}
}

func TestIsAuthExpiredOutput(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name   string
		stderr string
		want   bool
	}{
		{name: "401_unauthorized", stderr: "HTTP 401 Unauthorized: token rejected", want: true},
		{name: "codex_login_prompt", stderr: "Please run codex login to continue", want: true},
		{name: "transient_timeout", stderr: "context deadline exceeded", want: false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := isAuthExpiredOutput(nil, tc.stderr, ""); got != tc.want {
				t.Fatalf("isAuthExpiredOutput(%q) = %v, want %v", tc.stderr, got, tc.want)
			}
		})
	}
}
