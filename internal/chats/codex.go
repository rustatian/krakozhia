package chats

import (
	"bufio"
	"cmp"
	"encoding/json"
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

type codexLine struct {
	Timestamp string          `json:"timestamp"`
	Type      string          `json:"type"`
	Payload   json.RawMessage `json:"payload"`
}

type codexMeta struct {
	ID           string          `json:"id"`
	SessionID    string          `json:"session_id"`
	Cwd          string          `json:"cwd"`
	Source       json.RawMessage `json:"source"`
	ThreadSource string          `json:"thread_source"`
}

type codexResponseItem struct {
	Type    string `json:"type"`
	Role    string `json:"role"`
	Content []struct {
		Type string `json:"type"`
		Text string `json:"text"`
	} `json:"content"`
}

// ScanCodex parses top-level Codex rollout JSONL sessions under <codexDir>/sessions.
func ScanCodex(codexDir, homeDir string, opts ScanOptions) ([]Session, error) {
	if ids, filterIDs := opts.agentExternalIDs("codex"); filterIDs && len(ids) == 0 {
		return nil, nil
	}
	root := filepath.Join(codexDir, "sessions")
	if _, err := os.Stat(root); errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}

	var out []Session
	err := filepath.WalkDir(root, func(p string, d fs.DirEntry, err error) error {
		if err != nil || d.IsDir() || !strings.HasSuffix(d.Name(), ".jsonl") {
			return nil //nolint:nilerr // skip unreadable paths while walking Codex session directories.
		}
		info, err := d.Info()
		if err != nil {
			return nil //nolint:nilerr // skip entries whose metadata cannot be read during best-effort scan.
		}
		mtime := info.ModTime().UTC()
		if !opts.inWindow(mtime) {
			return nil
		}
		if sess, ok := parseCodexFile(p, mtime, homeDir, opts); ok {
			out = append(out, sess)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	slices.SortFunc(out, func(a, b Session) int { return strings.Compare(a.ID, b.ID) })
	return out, nil
}

func parseCodexFile(path string, mtime time.Time, homeDir string, opts ScanOptions) (Session, bool) {
	f, err := os.Open(path)
	if err != nil {
		return Session{}, false
	}
	defer func() { _ = f.Close() }()

	var (
		sessionID string
		cwd       string
		started   time.Time
		updated   time.Time
		turns     []Turn
	)

	r := bufio.NewReaderSize(f, 64*1024)
	for {
		line, err := r.ReadBytes('\n')
		if len(line) > 0 {
			var cl codexLine
			if json.Unmarshal(line, &cl) == nil {
				if ts, ok := parseTimeFlex(cl.Timestamp); ok {
					if started.IsZero() || ts.Before(started) {
						started = ts
					}
					if ts.After(updated) {
						updated = ts
					}
				}
				switch cl.Type {
				case "session_meta":
					var meta codexMeta
					if json.Unmarshal(cl.Payload, &meta) == nil {
						if isCodexSubagent(meta) {
							return Session{}, false
						}
						sessionID = cmp.Or(sessionID, meta.ID, meta.SessionID)
						if sessionID != "" && !opts.matchID("codex", sessionID) {
							return Session{}, false
						}
						cwd = cmp.Or(cwd, meta.Cwd)
						if isEphemeralTempWorkspace(cwd, homeDir) {
							return Session{}, false
						}
					}
				case "response_item":
					var item codexResponseItem
					if json.Unmarshal(cl.Payload, &item) == nil && item.Type == "message" &&
						(item.Role == "user" || item.Role == "assistant") {
						var parts []string
						for _, c := range item.Content {
							if (c.Type == "input_text" || c.Type == "output_text" || c.Type == "text") &&
								strings.TrimSpace(c.Text) != "" {
								parts = append(parts, strings.TrimSpace(c.Text))
							}
						}
						if len(parts) > 0 {
							turns = append(turns, Turn{Role: item.Role, Text: strings.Join(parts, "\n")})
						}
					}
				}
			}
		}
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			break
		}
	}

	if sessionID == "" {
		sessionID = strings.TrimSuffix(filepath.Base(path), ".jsonl")
	}
	if !opts.matchID("codex", sessionID) {
		return Session{}, false
	}
	excerpt, ok := FormatTurns(turns, defaultMaxExcerptRunes)
	if !ok {
		return Session{}, false
	}
	if started.IsZero() {
		started = mtime
	}
	if updated.IsZero() {
		updated = mtime
	}
	project, repoFullName := ResolveWorkspace(cwd, homeDir)
	return Session{
		ID:             "codex:" + sessionID,
		SourceAgent:    "codex",
		ExternalID:     sessionID,
		Project:        project,
		WorkspacePath:  cwd,
		RepoFullName:   repoFullName,
		Title:          deriveTitle("", turns),
		StartedAt:      started,
		UpdatedAt:      updated,
		TranscriptHash: hashExcerpt(excerpt),
		RawExcerpt:     excerpt,
	}, true
}

func isCodexSubagent(meta codexMeta) bool {
	if strings.EqualFold(meta.ThreadSource, "subagent") {
		return true
	}
	trimmed := strings.TrimSpace(string(meta.Source))
	return strings.HasPrefix(trimmed, "{")
}
