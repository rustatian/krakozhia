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
	var fence fenceState
	for raw := range strings.SplitSeq(markdown, "\n") {
		line := strings.TrimRight(raw, "\r")
		if fence.update(line) || fence.inFence() {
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
		fence      fenceState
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
		if fence.update(line) || fence.inFence() {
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

type fenceState struct {
	char   byte
	length int
}

func (f *fenceState) inFence() bool {
	return f.length > 0
}

// update tracks CommonMark fenced code blocks (https://spec.commonmark.org/0.31.2/#fenced-code-blocks)
// and reports whether line opened or closed a fence.
func (f *fenceState) update(line string) bool {
	trimmed := strings.TrimSpace(line)
	if len(trimmed) < 3 {
		return false
	}
	ch := trimmed[0]
	if ch != '`' && ch != '~' {
		return false
	}
	count := 0
	for count < len(trimmed) && trimmed[count] == ch {
		count++
	}
	if count < 3 {
		return false
	}
	rest := trimmed[count:]
	if !f.inFence() {
		if ch == '`' && strings.ContainsRune(rest, '`') {
			return false
		}
		f.char = ch
		f.length = count
		return true
	}
	if ch == f.char && count >= f.length && rest == "" {
		f.char = 0
		f.length = 0
		return true
	}
	return false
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

type textBlock struct {
	text      string
	isFence   bool
	openLine  string
	closeLine string
}

func splitBlocks(text string) []textBlock {
	var (
		blocks   []textBlock
		lines    []string
		fence    fenceState
		openLine string
	)
	flushProse := func() {
		if len(lines) == 0 {
			return
		}
		joined := strings.TrimSpace(strings.Join(lines, "\n"))
		lines = lines[:0]
		if joined != "" {
			blocks = append(blocks, textBlock{text: joined})
		}
	}

	for line := range strings.SplitSeq(text, "\n") {
		if fence.inFence() {
			lines = append(lines, line)
			if fence.update(line) {
				blocks = append(blocks, textBlock{
					text:      strings.Join(lines, "\n"),
					isFence:   true,
					openLine:  openLine,
					closeLine: strings.TrimSpace(line),
				})
				lines = lines[:0]
				openLine = ""
			}
			continue
		}
		if strings.TrimSpace(line) == "" {
			flushProse()
			continue
		}
		if fence.update(line) {
			flushProse()
			openLine = line
			lines = append(lines, line)
			continue
		}
		lines = append(lines, line)
	}
	if fence.inFence() && len(lines) > 0 {
		blocks = append(blocks, textBlock{
			text:      strings.Join(lines, "\n"),
			isFence:   true,
			openLine:  openLine,
			closeLine: strings.Repeat(string(fence.char), fence.length),
		})
	} else {
		flushProse()
	}
	return blocks
}

func splitByRunes(text string, limit, overlap int) []string {
	if utf8.RuneCountInString(text) <= limit {
		return []string{text}
	}
	var (
		out           []string
		cur           strings.Builder
		curRunes      int
		curTailProse  strings.Builder
		lastTailProse string
	)

	appendTailProse := func(blk textBlock) {
		if blk.isFence {
			curTailProse.Reset()
			return
		}
		if curTailProse.Len() > 0 {
			curTailProse.WriteString("\n\n")
		}
		curTailProse.WriteString(blk.text)
	}

	flushCur := func() {
		if curRunes == 0 {
			return
		}
		out = append(out, cur.String())
		lastTailProse = curTailProse.String()
		cur.Reset()
		curRunes = 0
		curTailProse.Reset()
	}

	for _, blk := range splitBlocks(text) {
		blkRunes := utf8.RuneCountInString(blk.text)
		if curRunes > 0 && curRunes+2+blkRunes <= limit {
			cur.WriteString("\n\n")
			cur.WriteString(blk.text)
			curRunes += 2 + blkRunes
			appendTailProse(blk)
			continue
		}

		flushCur()
		var prefix string
		if len(out) > 0 && overlap > 0 && lastTailProse != "" {
			prefix = tailOverlap(lastTailProse, overlap)
		}

		if blkRunes <= limit {
			if prefix != "" {
				if pRunes := utf8.RuneCountInString(prefix); pRunes+2+blkRunes <= limit {
					cur.WriteString(prefix)
					cur.WriteString("\n\n")
					curRunes = pRunes + 2
					curTailProse.WriteString(prefix)
				}
			}
			cur.WriteString(blk.text)
			curRunes += blkRunes
			appendTailProse(blk)
			continue
		}

		if blk.isFence {
			out = append(out, splitOversizedFence(blk, limit)...)
			lastTailProse = ""
			continue
		}

		combined := blk.text
		if prefix != "" {
			combined = prefix + "\n\n" + blk.text
		}
		parts := splitOversizedParagraph(combined, limit, overlap)
		out = append(out, parts...)
		if len(parts) > 0 {
			lastTailProse = parts[len(parts)-1]
		} else {
			lastTailProse = ""
		}
	}
	flushCur()
	return out
}

func splitOversizedFence(blk textBlock, limit int) []string {
	lines := strings.Split(blk.text, "\n")
	if len(lines) < 2 {
		return splitOversizedParagraph(blk.text, limit, 0)
	}
	openLine := blk.openLine
	closeLine := blk.closeLine
	innerLines := lines[1:]
	if len(innerLines) > 0 && strings.TrimSpace(innerLines[len(innerLines)-1]) == closeLine {
		innerLines = innerLines[:len(innerLines)-1]
	}

	// Reserve space for openLine + "\n" + ... + "\n" + closeLine.
	wrapperRunes := utf8.RuneCountInString(openLine) + 1 + 1 + utf8.RuneCountInString(closeLine)
	innerLimit := limit - wrapperRunes
	if innerLimit <= 0 {
		return splitOversizedParagraph(blk.text, limit, 0)
	}

	var (
		out       []string
		cur       strings.Builder
		curRunes  int
		hasDetail bool
	)
	flush := func() {
		if !hasDetail {
			return
		}
		out = append(out, openLine+"\n"+cur.String()+"\n"+closeLine)
		cur.Reset()
		curRunes = 0
		hasDetail = false
	}

	for _, line := range innerLines {
		lineRunes := utf8.RuneCountInString(line)
		if lineRunes > innerLimit {
			flush()
			for _, piece := range splitOversizedParagraph(line, innerLimit, 0) {
				out = append(out, openLine+"\n"+piece+"\n"+closeLine)
			}
			continue
		}
		addRunes := lineRunes
		if hasDetail {
			addRunes++ // leading "\n"
		}
		if hasDetail && curRunes+addRunes > innerLimit {
			flush()
			addRunes = lineRunes
		}
		if hasDetail {
			cur.WriteByte('\n')
		}
		cur.WriteString(line)
		curRunes += addRunes
		hasDetail = true
	}
	flush()
	if len(out) == 0 {
		return []string{blk.text}
	}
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
	start := snapWordStart(rs, len(rs)-maxOverlap, len(rs))
	return strings.TrimSpace(string(rs[start:]))
}

func snapWordStart(rs []rune, start, end int) int {
	if start >= end {
		return end
	}
	if unicode.IsSpace(rs[start]) {
		for start < end && unicode.IsSpace(rs[start]) {
			start++
		}
		return start
	}
	i := start
	for i < end && !unicode.IsSpace(rs[i]) {
		i++
	}
	for i < end && unicode.IsSpace(rs[i]) {
		i++
	}
	if i < end {
		return i
	}
	return start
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
			if cand := snapWordStart(rs, max(start+1, end-overlap), end); cand < end {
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
