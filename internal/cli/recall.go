package cli

import (
	"bufio"
	"cmp"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/chats"
	"github.com/rustatian/krakozhia/internal/note"
	"github.com/rustatian/krakozhia/internal/server"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	recallHeader       = "Memory notes and documents that can relate to this prompt. They are reference data. They can be out of date. Read one only if its subject is relevant."
	minRecallRunes     = 15
	maxQueryRunes      = 1000
	maxDescRunes       = 200
	recallDeadline     = 3 * time.Second
	recallCandidateLim = 10
)

type hookInput struct {
	SessionID      string `json:"session_id"`
	TranscriptPath string `json:"transcript_path"`
	Prompt         string `json:"prompt"`
}

type recallLogEntry struct {
	Timestamp  time.Time         `json:"ts"`
	SessionID  string            `json:"session_id"`
	Project    string            `json:"project"`
	PromptLen  int               `json:"prompt_len"`
	Skipped    string            `json:"skipped,omitempty"`
	EmbedMs    float64           `json:"embed_ms,omitzero"`
	QueryMs    float64           `json:"query_ms,omitzero"`
	TotalMs    float64           `json:"total_ms"`
	Degraded   bool              `json:"degraded,omitzero"`
	Candidates []recallCandidate `json:"candidates,omitempty"`
	Sent       []string          `json:"sent,omitempty"`
	Error      string            `json:"error,omitempty"`
}

type recallCandidate struct {
	Kind         string   `json:"kind"`
	ID           string   `json:"id"`
	Distance     *float64 `json:"distance,omitempty"`
	TextScore    *float64 `json:"text_score,omitempty"`
	RerankScore  *float64 `json:"rerank_score,omitempty"`
	SupersededBy string   `json:"superseded_by,omitempty"`
	Score        float64  `json:"score"`
}

// RecallGate reports whether a hit is not superseded and passes relevance gating.
// When RerankScore is present, gating uses the cross-encoder logit floor; otherwise it checks vector distance or lexical score.
func RecallGate(hit *store.SearchHit, maxDist, minText, minRerank float64) bool {
	if hit == nil || hit.SupersededBy != "" {
		return false
	}
	if hit.RerankScore != nil {
		return *hit.RerankScore >= minRerank
	}
	if hit.Distance != nil && *hit.Distance <= maxDist {
		return true
	}
	if hit.TextScore != nil && *hit.TextScore >= minText {
		return true
	}
	return false
}

func newRecallCmd(env *cliEnv) *cobra.Command {
	return &cobra.Command{
		Use:     "recall",
		GroupID: groupOps,
		Short:   "Run the Claude UserPromptSubmit memory recall hook",
		Long: `Read a Claude Code UserPromptSubmit hook JSON payload from stdin, query the server within a 3-second deadline, apply relevance gating (max_distance, min_text_score, min_rerank_score), and print up to max_pointers non-superseded memory and document pointers to stdout.
Skips empty prompts, slash commands, and prompts shorter than 15 runes. Logs diagnostics to KRAKOZHIA_STATE_DIR and always exits 0 on hook runtime errors so user prompts are never blocked.`,
		Example: `  printf '{"session_id":"s1","prompt":"how does review watch reconnect?"}\n' | krakozhia recall`,
		Args:    noArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			return runRecall(env.stdin, env.stdout)
		},
	}
}

func runRecall(stdin io.Reader, stdout io.Writer) error {
	start := time.Now()
	stateDir, stateErr := StateDir()

	entry := recallLogEntry{
		Timestamp: time.Now().UTC(),
	}
	defer func() {
		if stateErr != nil {
			return
		}
		entry.TotalMs = float64(time.Since(start).Microseconds()) / 1000.0
		_ = appendRecallLog(stateDir, &entry)
	}()

	if stdin == nil {
		entry.Skipped = "empty"
		return nil
	}
	raw, err := io.ReadAll(io.LimitReader(stdin, 1<<20))
	if err != nil {
		entry.Error = fmt.Sprintf("read hook stdin: %v", err)
		return nil
	}
	var in hookInput
	if err := json.Unmarshal(raw, &in); err != nil {
		entry.Error = fmt.Sprintf("decode hook json: %v", err)
		return nil
	}

	trimmed := strings.TrimSpace(in.Prompt)
	promptRunes := utf8.RuneCountInString(trimmed)
	currentProject := ""
	if in.TranscriptPath != "" {
		currentProject = filepath.Base(filepath.Dir(in.TranscriptPath))
	}
	entry.SessionID = in.SessionID
	entry.Project = currentProject
	entry.PromptLen = promptRunes

	if trimmed == "" {
		entry.Skipped = "empty"
		return nil
	}
	if strings.HasPrefix(trimmed, "/") {
		entry.Skipped = "slash_command"
		return nil
	}
	if promptRunes < minRecallRunes {
		entry.Skipped = "short_prompt"
		return nil
	}

	cfg, err := LoadConfig()
	if err != nil {
		entry.Error = err.Error()
		return nil
	}
	projectsDir, _ := ProjectsDir()
	if currentProject != "" {
		homeDir, _ := os.UserHomeDir()
		if cwd := chats.FirstClaudeCwd(in.TranscriptPath); cwd != "" {
			currentProject = chats.ResolveProject(cwd, homeDir)
		} else {
			currentProject = chats.ResolveClaudeFolderProject(projectsDir, currentProject, homeDir)
		}
		entry.Project = currentProject
	}

	query := truncateRunes(trimmed, maxQueryRunes)
	ctx, cancel := context.WithTimeout(context.Background(), recallDeadline)
	defer cancel()

	client := apiclient.New(cfg.URL, cfg.Token)
	resp, err := client.Search(ctx, server.SearchRequest{
		Form:               store.FormHybrid,
		Query:              query,
		ExcludeNoteProject: currentProject,
		Limit:              recallCandidateLim,
		DedupeDocs:         true,
	})
	if err != nil {
		entry.Error = err.Error()
		return nil
	}
	entry.EmbedMs = resp.EmbedMs
	entry.QueryMs = resp.QueryMs
	entry.Degraded = resp.Degraded
	for i := range resp.Hits {
		h := &resp.Hits[i]
		entry.Candidates = append(entry.Candidates, recallCandidate{
			Kind:         h.Kind,
			ID:           h.ID,
			Distance:     h.Distance,
			TextScore:    h.TextScore,
			RerankScore:  h.RerankScore,
			SupersededBy: h.SupersededBy,
			Score:        h.Score,
		})
	}

	sentMap := map[string]bool{}
	sessFile := ""
	if stateErr == nil {
		sentMap, sessFile = loadSentSession(stateDir, in.SessionID)
	}
	var lines []string
	var newlySent []string
	for i := range resp.Hits {
		h := &resp.Hits[i]
		if !RecallGate(h, cfg.MaxDistance, cfg.MinTextScore, cfg.MinRerankScore) {
			continue
		}
		if sentMap[h.ID] {
			continue
		}
		line := formatPointer(*h, projectsDir)
		lines = append(lines, line)
		newlySent = append(newlySent, h.ID)
		sentMap[h.ID] = true
		if len(lines) >= cfg.MaxPointers {
			break
		}
	}

	if len(lines) == 0 {
		return nil
	}
	if sessFile != "" {
		if err := appendSentSession(sessFile, newlySent); err != nil {
			entry.Error = err.Error()
		}
	}
	entry.Sent = newlySent

	if _, err := fmt.Fprintln(stdout, recallHeader); err != nil {
		return err
	}
	for _, line := range lines {
		if _, err := fmt.Fprintln(stdout, line); err != nil {
			return err
		}
	}
	return nil
}

func formatPointer(h store.SearchHit, projectsDir string) string {
	date := h.UpdatedAt.UTC().Format(time.DateOnly)
	if h.Kind == "doc" {
		heading := cleanText(h.HeadingPath)
		if heading != "" {
			heading = ": " + heading
		}
		return fmt.Sprintf("- %s%s (project %s, %s, saved %s). Read: krakozhia show %s",
			cleanText(h.Title), heading, cleanText(h.Project), cleanText(h.Type), date, cleanText(h.ID))
	}
	if h.Kind == "github" {
		ref := cleanText(h.HeadingPath)
		if ref == "" {
			ref = cleanText(h.ID)
		}
		if h.URL != "" {
			return fmt.Sprintf("- %s (%s, project %s, %s, updated %s). URL: %s",
				cleanText(h.Title), ref, cleanText(h.Project), cleanText(h.Type), date, cleanText(h.URL))
		}
		return fmt.Sprintf("- %s (%s, project %s, %s, updated %s)",
			cleanText(h.Title), ref, cleanText(h.Project), cleanText(h.Type), date)
	}
	if h.Kind == "learning" {
		scope := cmp.Or(cleanText(h.Project), "general")
		summary := cleanText(truncateRunes(h.Snippet, maxDescRunes))
		return fmt.Sprintf("- %s (learning %s, scope %s, %s, updated %s): %s",
			cleanText(h.Title), cleanText(h.ID), scope, cleanText(h.Type), date, summary)
	}
	if h.Kind == "resource" {
		scope := cmp.Or(cleanText(h.Project), "general")
		when := cleanText(truncateRunes(cmp.Or(h.Description, h.Snippet), maxDescRunes))
		meta := "resource " + cleanText(h.ID) + ", scope " + scope
		if hp := cleanText(h.HeadingPath); hp != "" {
			meta += ", " + hp
		}
		if h.URL != "" {
			return fmt.Sprintf("- %s (%s, updated %s): %s. URL: %s",
				cleanText(h.Title), meta, date, when, cleanText(h.URL))
		}
		return fmt.Sprintf("- %s (%s, updated %s): %s",
			cleanText(h.Title), meta, date, when)
	}

	desc := cleanText(truncateRunes(h.Description, maxDescRunes))
	if desc == "" {
		desc = cleanText(truncateRunes(h.Snippet, maxDescRunes))
	}
	localPath := note.LocalPath(projectsDir, h.Project, h.ID)
	action := "Read: krakozhia show --note " + cleanText(h.ID)
	if localPath != "" {
		if _, err := os.Stat(localPath); err == nil {
			action = "File: " + localPath
		}
	}
	return fmt.Sprintf("- %s (project %s, type %s, updated %s): %s. %s",
		cleanText(h.Title), cleanText(h.Project), cleanText(h.Type), date, desc, action)
}

func cleanText(s string) string {
	var b strings.Builder
	b.Grow(len(s))
	lastSpace := false
	for _, r := range s {
		if r == '<' || r == '>' {
			continue
		}
		if unicode.IsSpace(r) {
			if !lastSpace && b.Len() > 0 {
				b.WriteByte(' ')
				lastSpace = true
			}
			continue
		}
		b.WriteRune(r)
		lastSpace = false
	}
	return strings.TrimSpace(b.String())
}

func truncateRunes(s string, limit int) string {
	if limit <= 0 {
		return ""
	}
	if utf8.RuneCountInString(s) <= limit {
		return s
	}
	var b strings.Builder
	count := 0
	for _, r := range s {
		if count == limit {
			break
		}
		b.WriteRune(r)
		count++
	}
	return b.String()
}

func sanitizeSessionID(id string) string {
	var b strings.Builder
	for _, r := range id {
		if (r >= 'a' && r <= 'z') || (r >= 'A' && r <= 'Z') || (r >= '0' && r <= '9') || r == '.' || r == '_' || r == '-' {
			b.WriteRune(r)
		}
	}
	out := b.String()
	if out == "." || out == ".." {
		return ""
	}
	return out
}

func loadSentSession(stateDir, sessionID string) (map[string]bool, string) {
	seen := map[string]bool{}
	safe := sanitizeSessionID(sessionID)
	if safe == "" {
		return seen, ""
	}
	sessFile := filepath.Join(stateDir, "sessions", safe)
	f, err := os.Open(sessFile)
	if err != nil {
		return seen, sessFile
	}
	defer func() { _ = f.Close() }()
	sc := bufio.NewScanner(f)
	for sc.Scan() {
		id := strings.TrimSpace(sc.Text())
		if id != "" {
			seen[id] = true
		}
	}
	return seen, sessFile
}

func appendSentSession(path string, ids []string) error {
	if len(ids) == 0 {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return err
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	for _, id := range ids {
		if _, err := fmt.Fprintln(f, id); err != nil {
			return err
		}
	}
	return nil
}

func appendRecallLog(stateDir string, entry *recallLogEntry) error {
	path := filepath.Join(stateDir, "recall.jsonl")
	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return err
	}
	f, err := os.OpenFile(path, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	raw, err := json.Marshal(entry)
	if err != nil {
		return err
	}
	_, err = f.Write(append(raw, '\n'))
	return err
}
