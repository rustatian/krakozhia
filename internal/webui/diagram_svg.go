package webui

import (
	"fmt"
	"html"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

type svgNodeBox struct {
	Node      store.ReviewDiagramNode
	Tone      string
	Col       int
	Row       int
	X         int
	Y         int
	W         int
	H         int
	TitleRows []string
	SubRows   []string
	RefPath   string
	RefLine   int
	RefHref   string
}

type svgEdgeCurve struct {
	FromID string
	ToID   string
	PathD  string
	Label  string
	LabelX int
	LabelY int
	Dashed bool
}

type svgDiagramLayout struct {
	Width  int
	Height int
	Nodes  []svgNodeBox
	Edges  []svgEdgeCurve
}

func wrapSVGText(raw string, maxChars, maxLines int) []string {
	text := strings.TrimSpace(raw)
	if text == "" {
		return nil
	}
	words := strings.Fields(text)
	if len(words) == 0 {
		return nil
	}
	lines := make([]string, 0, maxLines)
	cur := ""
	for _, w := range words {
		if len([]rune(w)) > maxChars {
			if cur != "" {
				lines = append(lines, cur)
			}
			runes := []rune(w)
			for len(runes) > maxChars && len(lines) < maxLines {
				lines = append(lines, string(runes[:maxChars-1])+"-")
				runes = runes[maxChars-1:]
			}
			cur = string(runes)
			continue
		}
		switch {
		case cur == "":
			cur = w
		case len([]rune(cur))+1+len([]rune(w)) <= maxChars:
			cur += " " + w
		default:
			lines = append(lines, cur)
			cur = w
		}
		if len(lines) >= maxLines {
			break
		}
	}
	if cur != "" && len(lines) < maxLines {
		lines = append(lines, cur)
	}
	if len(lines) == maxLines {
		joined := strings.Join(lines, " ")
		if len([]rune(joined)) < len([]rune(text)) {
			last := []rune(lines[maxLines-1])
			if len(last) > maxChars-3 {
				last = last[:maxChars-3]
			}
			lines[maxLines-1] = strings.TrimRight(string(last), " -") + "..."
		}
	}
	return lines
}

func resolveNodeTone(node store.ReviewDiagramNode, groupTone map[string]string) string {
	switch node.Role {
	case "entry":
		return "cream"
	case "guard", "warn":
		return "yellow"
	case "io":
		return "green"
	case "error":
		return "orange"
	case "shutdown":
		return "purple"
	}
	switch groupTone[node.Group] {
	case "blue":
		return "aqua"
	case "green":
		return "green"
	case "amber":
		return "yellow"
	case "red":
		return "orange"
	case "purple":
		return "purple"
	default:
		return "neutral"
	}
}

func nodeToneColors(tone string) (fillVar, strokeVar, textVar string) {
	switch tone {
	case "cream":
		return "var(--diag-cream-bg)", "var(--diag-cream-border)", "var(--diag-node-fg)"
	case "yellow":
		return "var(--diag-yellow-bg)", "var(--diag-yellow-border)", "var(--diag-node-fg)"
	case "green":
		return "var(--diag-green-bg)", "var(--diag-green-border)", "var(--diag-node-fg)"
	case "aqua":
		return "var(--diag-aqua-bg)", "var(--diag-aqua-border)", "var(--diag-node-fg)"
	case "orange":
		return "var(--diag-orange-bg)", "var(--diag-orange-border)", "var(--diag-node-fg)"
	case "purple":
		return "var(--diag-purple-bg)", "var(--diag-purple-border)", "var(--diag-node-fg)"
	default:
		return "var(--diag-neutral-bg)", "var(--diag-neutral-border)", "var(--diag-neutral-fg)"
	}
}

func buildDiagramSVGLayout(d *store.ReviewDiagram, refHref func(filePath string, line int) string) svgDiagramLayout {
	if d == nil || len(d.Nodes) == 0 {
		return svgDiagramLayout{}
	}

	groupOrder := make(map[string]int, len(d.Groups))
	groupTone := make(map[string]string, len(d.Groups))
	for i, g := range d.Groups {
		groupOrder[g.ID] = i
		groupTone[g.ID] = g.Tone
	}

	idxByID := make(map[string]int, len(d.Nodes))
	for i, n := range d.Nodes {
		idxByID[n.ID] = i
	}

	// Compute longest-path topological layer using DFS back-edge detection
	// so bidirectional flows (A -> B and B -> A) stay in compact adjacent columns.
	layer := make([]int, len(d.Nodes))
	if len(d.Edges) > 0 {
		type edgePair struct{ from, to int }
		adj := make([][]int, len(d.Nodes))
		for _, e := range d.Edges {
			fi, okF := idxByID[e.From]
			ti, okT := idxByID[e.To]
			if !okF || !okT || fi == ti {
				continue
			}
			adj[fi] = append(adj[fi], ti)
		}
		const (
			visitUnseen  = 0
			visitInStack = 1
			visitDone    = 2
		)
		visitState := make([]int, len(d.Nodes))
		isBackEdge := make(map[edgePair]bool)
		var dfs func(u int)
		dfs = func(u int) {
			visitState[u] = visitInStack
			for _, v := range adj[u] {
				switch visitState[v] {
				case visitInStack:
					isBackEdge[edgePair{u, v}] = true
				case visitUnseen:
					dfs(v)
				}
			}
			visitState[u] = visitDone
		}
		for i := range d.Nodes {
			if visitState[i] == visitUnseen {
				dfs(i)
			}
		}
		forwardEdges := make([]edgePair, 0, len(d.Edges))
		for _, e := range d.Edges {
			fi, okF := idxByID[e.From]
			ti, okT := idxByID[e.To]
			if !okF || !okT || fi == ti || isBackEdge[edgePair{fi, ti}] {
				continue
			}
			forwardEdges = append(forwardEdges, edgePair{fi, ti})
		}
		for range len(d.Nodes) {
			changed := false
			for _, ep := range forwardEdges {
				if layer[ep.to] < layer[ep.from]+1 {
					layer[ep.to] = layer[ep.from] + 1
					changed = true
				}
			}
			if !changed {
				break
			}
		}
	} else if len(d.Groups) > 1 {
		for i, n := range d.Nodes {
			if ord, ok := groupOrder[n.Group]; ok {
				layer[i] = ord
			}
		}
	}

	// Group nodes into ordered columns (LR) or rows (TB).
	maxLayer := 0
	for _, l := range layer {
		if l > maxLayer {
			maxLayer = l
		}
	}
	buckets := make([][]int, maxLayer+1)
	for i, l := range layer {
		buckets[l] = append(buckets[l], i)
	}

	const (
		padX     = 28
		padY     = 24
		boxW     = 232
		colGapLR = 86
		rowGapLR = 24
		colGapTB = 32
		rowGapTB = 64
	)

	boxes := make([]svgNodeBox, len(d.Nodes))
	for i, n := range d.Nodes {
		titleRows := wrapSVGText(n.Label, 25, 2)
		subText := n.Detail
		if subText == "" && len(n.References) > 0 {
			r := n.References[0]
			if r.StartLine > 0 {
				subText = fmt.Sprintf("(%s:%d)", r.FilePath, r.StartLine)
			} else {
				subText = fmt.Sprintf("(%s)", r.FilePath)
			}
		}
		subRows := wrapSVGText(subText, 29, 2)
		h := 24 + len(titleRows)*18 + len(subRows)*15
		if len(subRows) > 0 {
			h += 6
		}
		h = max(h, 64)

		refPath := ""
		refLine := 0
		href := ""
		if len(n.References) > 0 {
			refPath = n.References[0].FilePath
			refLine = n.References[0].StartLine
			if refHref != nil {
				href = refHref(refPath, refLine)
			}
		}
		boxes[i] = svgNodeBox{
			Node:      n,
			Tone:      resolveNodeTone(n, groupTone),
			W:         boxW,
			H:         h,
			TitleRows: titleRows,
			SubRows:   subRows,
			RefPath:   refPath,
			RefLine:   refLine,
			RefHref:   href,
		}
	}

	isTB := strings.EqualFold(strings.TrimSpace(d.Direction), "tb")
	var totalW, totalH int

	if isTB {
		rowHeights := make([]int, len(buckets))
		maxRowW := 0
		for l, ids := range buckets {
			if len(ids) == 0 {
				continue
			}
			rowW := len(ids)*boxW + max(0, len(ids)-1)*colGapTB
			if rowW > maxRowW {
				maxRowW = rowW
			}
			for _, idx := range ids {
				if boxes[idx].H > rowHeights[l] {
					rowHeights[l] = boxes[idx].H
				}
			}
		}
		totalW = max(padX*2+maxRowW, 320)
		curY := padY
		for l, ids := range buckets {
			if len(ids) == 0 {
				continue
			}
			rowW := len(ids)*boxW + max(0, len(ids)-1)*colGapTB
			startX := (totalW - rowW) / 2
			for pos, idx := range ids {
				boxes[idx].Row = l
				boxes[idx].Col = pos
				boxes[idx].X = startX + pos*(boxW+colGapTB)
				boxes[idx].Y = curY + (rowHeights[l]-boxes[idx].H)/2
			}
			curY += rowHeights[l] + rowGapTB
		}
		totalH = max(curY-rowGapTB+padY, 160)
	} else {
		colHeights := make([]int, len(buckets))
		nonEmptyCols := 0
		maxColH := 0
		for l, ids := range buckets {
			if len(ids) == 0 {
				continue
			}
			nonEmptyCols++
			h := 0
			for pos, idx := range ids {
				if pos > 0 {
					h += rowGapLR
				}
				h += boxes[idx].H
			}
			colHeights[l] = h
			if h > maxColH {
				maxColH = h
			}
		}
		totalH = max(padY*2+maxColH, 180)
		totalW = max(padX*2+nonEmptyCols*boxW+max(0, nonEmptyCols-1)*colGapLR, 360)
		curX := padX
		for l, ids := range buckets {
			if len(ids) == 0 {
				continue
			}
			curY := (totalH - colHeights[l]) / 2
			for pos, idx := range ids {
				boxes[idx].Col = l
				boxes[idx].Row = pos
				boxes[idx].X = curX
				boxes[idx].Y = curY
				curY += boxes[idx].H + rowGapLR
			}
			curX += boxW + colGapLR
		}
	}

	edges := make([]svgEdgeCurve, 0, len(d.Edges))
	for _, e := range d.Edges {
		fi, okF := idxByID[e.From]
		ti, okT := idxByID[e.To]
		if !okF || !okT || fi == ti {
			continue
		}
		src := boxes[fi]
		dst := boxes[ti]
		var pathD string
		var lx, ly int
		if isTB {
			x1 := src.X + src.W/2
			y1 := src.Y + src.H
			x2 := dst.X + dst.W/2
			y2 := dst.Y
			if y2 < y1 {
				y1 = src.Y
				y2 = dst.Y + dst.H
			}
			dy := max(absInt(y2-y1)/2, 28)
			c1y := y1 + dy
			c2y := y2 - dy
			if y2 < y1 {
				c1y = y1 - dy
				c2y = y2 + dy
			}
			pathD = fmt.Sprintf("M %d %d C %d %d, %d %d, %d %d", x1, y1, x1, c1y, x2, c2y, x2, y2)
			lx = (x1 + x2) / 2
			ly = (y1 + y2) / 2
		} else {
			switch {
			case dst.X < src.X:
				// Return/back-edge: route underneath both nodes so bidirectional arrows stay distinct.
				x1 := src.X + src.W/2
				y1 := src.Y + src.H
				x2 := dst.X + dst.W/2
				y2 := dst.Y + dst.H
				cy := max(y1, y2) + 36
				if cy+20 > totalH {
					totalH = cy + 20
				}
				pathD = fmt.Sprintf("M %d %d C %d %d, %d %d, %d %d", x1, y1, x1, cy, x2, cy, x2, y2)
				lx = (x1 + x2) / 2
				ly = cy - 4
			case dst.X == src.X:
				x1 := src.X + src.W
				y1 := src.Y + src.H/2
				x2 := dst.X + dst.W
				y2 := dst.Y + dst.H/2
				pathD = fmt.Sprintf("M %d %d C %d %d, %d %d, %d %d", x1, y1, x1+48, y1, x2+48, y2, x2, y2)
				lx = x1 + 44
				ly = (y1 + y2) / 2
			default:
				x1 := src.X + src.W
				y1 := src.Y + src.H/2
				x2 := dst.X
				y2 := dst.Y + dst.H/2
				dx := max(absInt(x2-x1)/2, 42)
				pathD = fmt.Sprintf("M %d %d C %d %d, %d %d, %d %d", x1, y1, x1+dx, y1, x2-dx, y2, x2, y2)
				lx = (x1 + x2) / 2
				ly = (y1+y2)/2 - 6
			}
		}
		edges = append(edges, svgEdgeCurve{
			FromID: e.From,
			ToID:   e.To,
			PathD:  pathD,
			Label:  e.Label,
			LabelX: lx,
			LabelY: ly,
			Dashed: e.Style == "dashed",
		})
	}

	return svgDiagramLayout{
		Width:  totalW,
		Height: totalH,
		Nodes:  boxes,
		Edges:  edges,
	}
}

func absInt(v int) int {
	if v < 0 {
		return -v
	}
	return v
}

func renderDiagramSVGString(d *store.ReviewDiagram, refHref func(filePath string, line int) string) string {
	layout := buildDiagramSVGLayout(d, refHref)
	if len(layout.Nodes) == 0 {
		return ""
	}
	var b strings.Builder
	fmt.Fprintf(&b, `<svg class="diagram-svg" viewBox="0 0 %d %d" width="%d" height="%d" role="img" aria-label="%s">`,
		layout.Width, layout.Height, layout.Width, layout.Height, html.EscapeString(orDefault(d.Title, "Architecture diagram")))
	b.WriteString(`<defs><marker id="kr-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 1 L 10 5 L 0 9 z" fill="var(--fg-subtle)"/></marker></defs>`)

	for _, e := range layout.Edges {
		dash := ""
		if e.Dashed {
			dash = ` stroke-dasharray="5 5"`
		}
		fmt.Fprintf(&b, `<path d="%s" fill="none" stroke="var(--fg-subtle)" stroke-width="1.6"%s marker-end="url(#kr-arrow)"/>`, e.PathD, dash)
		if strings.TrimSpace(e.Label) != "" {
			lbl := wrapSVGText(e.Label, 24, 1)
			if len(lbl) > 0 {
				fmt.Fprintf(&b, `<text x="%d" y="%d" text-anchor="middle" fill="var(--fg-muted)" font-size="11" paint-order="stroke" stroke="var(--surface)" stroke-width="4" stroke-linejoin="round">%s</text>`,
					e.LabelX, e.LabelY, html.EscapeString(lbl[0]))
			}
		}
	}

	for i := range layout.Nodes {
		box := &layout.Nodes[i]
		fill, stroke, textCol := nodeToneColors(box.Tone)
		b.WriteString(`<g class="diagram-svg-node"`)
		if box.RefPath != "" && box.RefHref == "" {
			fmt.Fprintf(&b, ` data-jump-file="%s" data-jump-line="%d" role="button" tabindex="0"`,
				html.EscapeString(box.RefPath), box.RefLine)
		}
		b.WriteByte('>')
		if box.RefHref != "" {
			fmt.Fprintf(&b, `<a href="%s">`, html.EscapeString(box.RefHref))
		}
		if box.Node.Detail != "" {
			fmt.Fprintf(&b, `<title>%s: %s</title>`, html.EscapeString(box.Node.Label), html.EscapeString(box.Node.Detail))
		}
		fmt.Fprintf(&b, `<rect x="%d" y="%d" width="%d" height="%d" rx="8" ry="8" fill="%s" stroke="%s" stroke-width="1.4"/>`,
			box.X, box.Y, box.W, box.H, fill, stroke)

		totalTextH := len(box.TitleRows)*18 + len(box.SubRows)*15
		if len(box.SubRows) > 0 {
			totalTextH += 6
		}
		y := box.Y + (box.H-totalTextH)/2 + 14
		cx := box.X + box.W/2
		for _, line := range box.TitleRows {
			fmt.Fprintf(&b, `<text x="%d" y="%d" text-anchor="middle" fill="%s" font-size="13" font-weight="600">%s</text>`,
				cx, y, textCol, html.EscapeString(line))
			y += 18
		}
		if len(box.SubRows) > 0 {
			y += 4
			for _, line := range box.SubRows {
				fmt.Fprintf(&b, `<text x="%d" y="%d" text-anchor="middle" fill="%s" fill-opacity="0.88" font-size="11.5">%s</text>`,
					cx, y, textCol, html.EscapeString(line))
				y += 15
			}
		}
		if box.RefHref != "" {
			b.WriteString(`</a>`)
		}
		b.WriteString(`</g>`)
	}
	b.WriteString(`</svg>`)
	return b.String()
}

func renderStructuredDiagramCode(d *store.ReviewDiagram) string {
	if d == nil {
		return ""
	}
	dir := "LR"
	if strings.EqualFold(strings.TrimSpace(d.Direction), "tb") {
		dir = "TD"
	}
	var b strings.Builder
	fmt.Fprintf(&b, "flowchart %s\n", dir)
	for _, n := range d.Nodes {
		label := strings.ReplaceAll(n.Label, `"`, `'`)
		if n.Detail != "" {
			label += "<br/>" + strings.ReplaceAll(n.Detail, `"`, `'`)
		}
		fmt.Fprintf(&b, "  %s[\"%s\"]\n", n.ID, label)
	}
	for _, e := range d.Edges {
		arrow := "-->"
		if e.Style == "dashed" {
			arrow = "-.->"
		}
		if strings.TrimSpace(e.Label) != "" {
			fmt.Fprintf(&b, "  %s %s|%s| %s\n", e.From, arrow, strings.ReplaceAll(e.Label, "|", "/"), e.To)
		} else {
			fmt.Fprintf(&b, "  %s %s %s\n", e.From, arrow, e.To)
		}
	}
	return b.String()
}

func orDefault(v, fallback string) string {
	if strings.TrimSpace(v) != "" {
		return v
	}
	return fallback
}
