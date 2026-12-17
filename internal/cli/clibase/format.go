package clibase

import (
	"cmp"
	"fmt"
	"os"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/rustatian/krakozhia/internal/note"
	"github.com/rustatian/krakozhia/internal/store"
)

// MaxQueryRunes caps search and recall query length before hitting the API.
const MaxQueryRunes = 1000

const maxDescRunes = 200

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

// FormatPointer renders one search hit as a single CLI pointer line.
func FormatPointer(h store.SearchHit, projectsDir string) string {
	date := h.UpdatedAt.UTC().Format(time.DateOnly)
	switch h.Kind {
	case "doc":
		heading := CleanText(h.HeadingPath)
		if heading != "" {
			heading = ": " + heading
		}
		return fmt.Sprintf("- %s%s (project %s, %s, saved %s). Read: krakozhia show %s",
			CleanText(h.Title), heading, CleanText(h.Project), CleanText(h.Type), date, CleanText(h.ID))
	case "github":
		ref := CleanText(h.HeadingPath)
		if ref == "" {
			ref = CleanText(h.ID)
		}
		if h.URL != "" {
			return fmt.Sprintf("- %s (%s, project %s, %s, updated %s). URL: %s",
				CleanText(h.Title), ref, CleanText(h.Project), CleanText(h.Type), date, CleanText(h.URL))
		}
		return fmt.Sprintf("- %s (%s, project %s, %s, updated %s)",
			CleanText(h.Title), ref, CleanText(h.Project), CleanText(h.Type), date)
	case "learning":
		scope := cmp.Or(CleanText(h.Project), "general")
		summary := CleanText(TruncateRunes(h.Snippet, maxDescRunes))
		return fmt.Sprintf("- %s (learning %s, scope %s, %s, updated %s): %s",
			CleanText(h.Title), CleanText(h.ID), scope, CleanText(h.Type), date, summary)
	case "resource":
		scope := cmp.Or(CleanText(h.Project), "general")
		when := CleanText(TruncateRunes(cmp.Or(h.Description, h.Snippet), maxDescRunes))
		meta := "resource " + CleanText(h.ID) + ", scope " + scope
		if hp := CleanText(h.HeadingPath); hp != "" {
			meta += ", " + hp
		}
		if h.URL != "" {
			return fmt.Sprintf("- %s (%s, updated %s): %s. URL: %s",
				CleanText(h.Title), meta, date, when, CleanText(h.URL))
		}
		return fmt.Sprintf("- %s (%s, updated %s): %s",
			CleanText(h.Title), meta, date, when)
	default:
		desc := CleanText(TruncateRunes(h.Description, maxDescRunes))
		if desc == "" {
			desc = CleanText(TruncateRunes(h.Snippet, maxDescRunes))
		}
		localPath := note.LocalPath(projectsDir, h.Project, h.ID)
		action := "Read: krakozhia show --note " + CleanText(h.ID)
		if localPath != "" {
			if _, err := os.Stat(localPath); err == nil {
				action = "File: " + localPath
			}
		}
		return fmt.Sprintf("- %s (project %s, type %s, updated %s): %s. %s",
			CleanText(h.Title), CleanText(h.Project), CleanText(h.Type), date, desc, action)
	}
}

// CleanText strips angle brackets and collapses whitespace runs into single spaces.
func CleanText(s string) string {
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

// TruncateRunes returns at most limit Unicode runes from s.
func TruncateRunes(s string, limit int) string {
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
