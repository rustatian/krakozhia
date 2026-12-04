// Package chunk splits Markdown documents into heading-indexed sections for search.
package chunk

import (
	"strings"
	"unicode"
	"unicode/utf8"
)

const (
	maxSectionRunes     = 2000
	sectionOverlapRunes = 200
)

// Section holds one searchable slice of a Markdown document.
type Section struct {
	Index       int
	HeadingPath string
	Content     string
}

// EmbedText returns the heading path followed by the section body for embedding.
func (s Section) EmbedText() string {
	if s.HeadingPath == "" {
		return s.Content
	}
	return s.HeadingPath + "\n\n" + s.Content
}

// Title returns the text of the first level-1 Markdown heading outside code fences.
func Title(markdown string) string {
	var inFence bool
	var fenceChar byte
	for raw := range strings.SplitSeq(markdown, "\n") {
		line := strings.TrimRight(raw, "\r")
		if toggled, ch := updateFence(line, inFence, fenceChar); toggled != inFence {
			inFence = toggled
			fenceChar = ch
			continue
		}
		if inFence {
			continue
		}
		if level, heading := parseHeading(line); level == 1 {
			return heading
		}
	}
	return ""
}

// Split divides markdown at H1 to H4 headings outside code fences and splits sections above 2,000 runes with overlap.
func Split(markdown, fallbackTitle string) []Section {
	var (
		sections   []Section
		bodyLines  []string
		inFence    bool
		fenceChar  byte
		h1         = strings.TrimSpace(fallbackTitle)
		h2, h3, h4 string
	)

	flush := func() {
		body := strings.TrimSpace(strings.Join(bodyLines, "\n"))
		bodyLines = bodyLines[:0]
		if body == "" {
			return
		}
		path := joinPath(h1, h2, h3, h4)
		for _, part := range splitByRunes(body, maxSectionRunes, sectionOverlapRunes) {
			sections = append(sections, Section{
				Index:       len(sections),
				HeadingPath: path,
				Content:     part,
			})
		}
	}

	for raw := range strings.SplitSeq(markdown, "\n") {
		line := strings.TrimRight(raw, "\r")
		if toggled, ch := updateFence(line, inFence, fenceChar); toggled != inFence {
			inFence = toggled
			fenceChar = ch
			bodyLines = append(bodyLines, line)
			continue
		}
		if inFence {
			bodyLines = append(bodyLines, line)
			continue
		}
		level, heading := parseHeading(line)
		switch level {
		case 1:
			flush()
			h1 = heading
			h2, h3, h4 = "", "", ""
		case 2:
			flush()
			h2 = heading
			h3, h4 = "", ""
		case 3:
			flush()
			h3 = heading
			h4 = ""
		case 4:
			flush()
			h4 = heading
		default:
			bodyLines = append(bodyLines, line)
		}
	}
	flush()
	return sections
}

func updateFence(line string, inFence bool, fenceChar byte) (bool, byte) {
	trimmed := strings.TrimSpace(line)
	if len(trimmed) < 3 {
		return inFence, fenceChar
	}
	ch := trimmed[0]
	if ch != '`' && ch != '~' {
		return inFence, fenceChar
	}
	if trimmed[1] != ch || trimmed[2] != ch {
		return inFence, fenceChar
	}
	if !inFence {
		return true, ch
	}
	if ch == fenceChar {
		return false, 0
	}
	return inFence, fenceChar
}

func parseHeading(line string) (int, string) {
	trimmed := strings.TrimSpace(line)
	for level := 1; level <= 4; level++ {
		prefix := strings.Repeat("#", level) + " "
		if rest, ok := strings.CutPrefix(trimmed, prefix); ok {
			return level, strings.TrimSpace(rest)
		}
	}
	return 0, ""
}

func joinPath(parts ...string) string {
	var out []string
	for _, p := range parts {
		if p != "" {
			out = append(out, p)
		}
	}
	return strings.Join(out, " > ")
}

func splitByRunes(text string, limit, overlap int) []string {
	if utf8.RuneCountInString(text) <= limit {
		return []string{text}
	}
	var out []string
	var cur strings.Builder
	curRunes := 0

	flushCur := func() {
		if curRunes == 0 {
			return
		}
		out = append(out, cur.String())
		cur.Reset()
		curRunes = 0
	}

	for para := range strings.SplitSeq(text, "\n\n") {
		para = strings.TrimSpace(para)
		if para == "" {
			continue
		}
		paraRunes := utf8.RuneCountInString(para)
		if curRunes > 0 && curRunes+2+paraRunes <= limit {
			cur.WriteString("\n\n")
			cur.WriteString(para)
			curRunes += 2 + paraRunes
			continue
		}

		flushCur()
		var prefix string
		if len(out) > 0 && overlap > 0 {
			prefix = tailOverlap(out[len(out)-1], overlap)
		}

		if paraRunes <= limit {
			if prefix != "" {
				if pRunes := utf8.RuneCountInString(prefix); pRunes+2+paraRunes <= limit {
					cur.WriteString(prefix)
					cur.WriteString("\n\n")
					curRunes = pRunes + 2
				}
			}
			cur.WriteString(para)
			curRunes += paraRunes
			continue
		}

		combined := para
		if prefix != "" {
			combined = prefix + "\n\n" + para
		}
		out = append(out, splitOversizedParagraph(combined, limit, overlap)...)
	}
	flushCur()
	return out
}

func tailOverlap(text string, maxOverlap int) string {
	if maxOverlap <= 0 {
		return ""
	}
	rs := []rune(strings.TrimSpace(text))
	if len(rs) <= maxOverlap {
		return string(rs)
	}
	start := len(rs) - maxOverlap
	if !unicode.IsSpace(rs[start]) {
		i := start
		for i < len(rs) && !unicode.IsSpace(rs[i]) {
			i++
		}
		for i < len(rs) && unicode.IsSpace(rs[i]) {
			i++
		}
		if i < len(rs) {
			start = i
		}
	} else {
		for start < len(rs) && unicode.IsSpace(rs[start]) {
			start++
		}
	}
	return strings.TrimSpace(string(rs[start:]))
}

func splitOversizedParagraph(para string, limit, overlap int) []string {
	rs := []rune(strings.TrimSpace(para))
	if len(rs) == 0 {
		return nil
	}
	var out []string
	start := 0
	for start < len(rs) {
		for start < len(rs) && unicode.IsSpace(rs[start]) {
			start++
		}
		if start >= len(rs) {
			break
		}
		if len(rs)-start <= limit {
			out = append(out, strings.TrimSpace(string(rs[start:])))
			break
		}

		end := start + limit
		minEnd := start + limit/2
		for i := end; i > minEnd; i-- {
			if unicode.IsSpace(rs[i]) {
				end = i
				break
			}
		}
		if piece := strings.TrimSpace(string(rs[start:end])); piece != "" {
			out = append(out, piece)
		}

		next := end
		if overlap > 0 && overlap < limit {
			cand := max(start+1, end-overlap)
			if !unicode.IsSpace(rs[cand]) {
				i := cand
				for i < end && !unicode.IsSpace(rs[i]) {
					i++
				}
				for i < end && unicode.IsSpace(rs[i]) {
					i++
				}
				if i < end {
					cand = i
				}
			} else {
				for cand < end && unicode.IsSpace(rs[cand]) {
					cand++
				}
			}
			if cand < end {
				next = cand
			}
		}
		if next <= start {
			next = end
		}
		start = next
	}
	return out
}
