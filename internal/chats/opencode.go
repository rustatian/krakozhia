package chats

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"
)

type ocUserData struct {
	Text string `json:"text"`
}

type ocAssistantData struct {
	Content []struct {
		Type string `json:"type"`
		Text string `json:"text"`
	} `json:"content"`
}

type ocPartData struct {
	Type string `json:"type"`
	Text string `json:"text"`
}

// ScanOpenCode parses top-level OpenCode sessions from <opencodeDir>/opencode.db.
func ScanOpenCode(opencodeDir, homeDir string, opts ScanOptions) ([]Session, error) {
	targetIDs, filterIDs := opts.agentExternalIDs("opencode")
	if filterIDs && len(targetIDs) == 0 {
		return nil, nil
	}

	dbPath := filepath.Join(opencodeDir, "opencode.db")
	if _, err := os.Stat(dbPath); errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}

	dsn := "file:" + filepath.ToSlash(dbPath) + "?mode=ro&_pragma=busy_timeout(5000)"
	db, err := sql.Open("sqlite", dsn)
	if err != nil {
		return nil, err
	}
	defer func() { _ = db.Close() }()

	ctx := context.Background()
	candidates, err := loadOpenCodeCandidates(ctx, db, opts, targetIDs)
	if err != nil {
		return nil, err
	}

	var out []Session
	for _, c := range candidates {
		if isEphemeralTempWorkspace(c.dir, homeDir) {
			continue
		}
		turns, err := loadOpenCodeTurns(ctx, db, c.id)
		if err != nil {
			continue
		}
		excerpt, ok := FormatTurns(turns, defaultMaxExcerptRunes)
		if !ok {
			continue
		}
		project, repoFullName := ResolveWorkspace(c.dir, homeDir)
		out = append(out, Session{
			ID:             "opencode:" + c.id,
			SourceAgent:    "opencode",
			ExternalID:     c.id,
			Project:        project,
			WorkspacePath:  c.dir,
			RepoFullName:   repoFullName,
			Title:          deriveTitle(c.title, turns),
			StartedAt:      c.createdAt,
			UpdatedAt:      c.updatedAt,
			TranscriptHash: hashExcerpt(excerpt),
			RawExcerpt:     excerpt,
		})
	}
	slices.SortFunc(out, func(a, b Session) int { return strings.Compare(a.ID, b.ID) })
	return out, nil
}

type openCodeMetaRow struct {
	id        string
	dir       string
	title     string
	createdAt time.Time
	updatedAt time.Time
}

func loadOpenCodeCandidates(ctx context.Context, db *sql.DB, opts ScanOptions, targetIDs []string) ([]openCodeMetaRow, error) {
	query := `
		SELECT id, coalesce(directory, ''), coalesce(title, ''), coalesce(time_created, 0), coalesce(time_updated, 0)
		FROM session_v2
		WHERE coalesce(parent_id, '') = ''`
	clause, args := sqlInClause("id", targetIDs)
	rows, err := db.QueryContext(ctx, query+clause, args...)
	if err != nil {
		return nil, err
	}
	defer func() { _ = rows.Close() }()

	var candidates []openCodeMetaRow
	for rows.Next() {
		var r openCodeMetaRow
		var createdMs, updatedMs int64
		if err := rows.Scan(&r.id, &r.dir, &r.title, &createdMs, &updatedMs); err != nil {
			continue
		}
		r.createdAt = epochToTime(createdMs)
		r.updatedAt = epochToTime(updatedMs)
		if r.updatedAt.IsZero() {
			r.updatedAt = r.createdAt
		}
		if !opts.inWindow(r.updatedAt) {
			continue
		}
		candidates = append(candidates, r)
	}
	return candidates, rows.Err()
}

func isMissingOpenCodePartsSchemaErr(err error) bool {
	if err == nil {
		return false
	}
	msg := strings.ToLower(err.Error())
	return strings.Contains(msg, "no such table") || strings.Contains(msg, "no such column")
}

func loadOpenCodeParts(ctx context.Context, db *sql.DB, sessionID string) (map[string][]string, error) {
	partsByMsg := map[string][]string{}
	partRows, err := db.QueryContext(ctx, `
		SELECT message_id, data
		FROM session_part
		WHERE session_id = ? AND type = 'text'
		ORDER BY ordinal ASC`, sessionID)
	if err != nil {
		if isMissingOpenCodePartsSchemaErr(err) {
			return partsByMsg, nil
		}
		return nil, err
	}
	defer func() { _ = partRows.Close() }()

	for partRows.Next() {
		var msgID, raw string
		if err := partRows.Scan(&msgID, &raw); err != nil {
			continue
		}
		var pd ocPartData
		if json.Unmarshal([]byte(raw), &pd) == nil && strings.TrimSpace(pd.Text) != "" {
			partsByMsg[msgID] = append(partsByMsg[msgID], strings.TrimSpace(pd.Text))
		}
	}
	if err := partRows.Err(); err != nil {
		return nil, err
	}
	return partsByMsg, nil
}

func loadOpenCodeTurns(ctx context.Context, db *sql.DB, sessionID string) ([]Turn, error) {
	// Preload session_part text items keyed by message_id (used by newer OpenCode builds).
	partsByMsg, err := loadOpenCodeParts(ctx, db, sessionID)
	if err != nil {
		return nil, err
	}

	msgRows, err := db.QueryContext(ctx, `
		SELECT id, type, data
		FROM session_message
		WHERE session_id = ? AND type IN ('user', 'assistant')
		ORDER BY seq ASC`, sessionID)
	if err != nil {
		return nil, err
	}
	defer func() { _ = msgRows.Close() }()

	var turns []Turn
	for msgRows.Next() {
		var msgID, typ, raw string
		if err := msgRows.Scan(&msgID, &typ, &raw); err != nil {
			continue
		}
		switch typ {
		case "user":
			var u ocUserData
			if json.Unmarshal([]byte(raw), &u) == nil && strings.TrimSpace(u.Text) != "" {
				turns = append(turns, Turn{Role: "user", Text: strings.TrimSpace(u.Text)})
			}
		case "assistant":
			var parts []string
			var a ocAssistantData
			if json.Unmarshal([]byte(raw), &a) == nil {
				for _, c := range a.Content {
					if c.Type == "text" && strings.TrimSpace(c.Text) != "" {
						parts = append(parts, strings.TrimSpace(c.Text))
					}
				}
			}
			if len(parts) == 0 {
				parts = partsByMsg[msgID]
			}
			if len(parts) > 0 {
				turns = append(turns, Turn{Role: "assistant", Text: strings.Join(parts, "\n")})
			}
		}
	}
	return turns, msgRows.Err()
}

func epochToTime(v int64) time.Time {
	if v <= 0 {
		return time.Time{}
	}
	if v > 1e12 {
		return time.UnixMilli(v).UTC()
	}
	return time.Unix(v, 0).UTC()
}
