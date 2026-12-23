use std::collections::{BTreeMap, HashMap};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};

use crate::api::{ReviewCommentThread, ReviewFileMeta};
use crate::diff::{
    DiffDocument, DiffLine, DiffLineKind, DiffLineSpan, DisplayRow, HighlightedSegment,
    SyntaxHighlighter, build_folded_rows,
};
use crate::state::{AppState, ComposerTarget, DetailState, FileCacheKey, is_actionable_finding};

use super::theme::{
    BG_ADDED, BG_ADDED_EMPH, BG_COMMENT_CARD, BG_DELETED, BG_DELETED_EMPH, BG_FINDING_TINT,
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, border_style,
    comment_status_badge, file_change_badge, focused_border_style, muted_style, selected_style,
    single_line_excerpt, truncate_chars,
};

/// Single row rendered in the compacted file tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeRow {
    Dir {
        path: String,
        label: String,
        depth: usize,
        collapsed: bool,
    },
    File {
        meta_index: usize,
        path: String,
        label: String,
        depth: usize,
        finding_count: usize,
    },
}

#[derive(Default)]
struct DirNode {
    dirs: BTreeMap<String, DirNode>,
    files: Vec<FileEntry>,
}

struct FileEntry {
    meta_index: usize,
    name: String,
    full_path: String,
    finding_count: usize,
}

fn finding_counts_by_path(detail_state: &DetailState) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    let Some(findings) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| a.findings.as_slice())
    else {
        return map;
    };
    for finding in findings {
        if is_actionable_finding(finding) {
            *map.entry(finding.file_path.clone()).or_insert(0) += 1;
        }
    }
    map
}

fn active_files_meta(detail_state: &DetailState) -> &[ReviewFileMeta] {
    let Some(detail) = detail_state.detail.as_ref() else {
        return &[];
    };
    if detail_state.compare_revision > 0 && !detail.compare_files_meta.is_empty() {
        &detail.compare_files_meta
    } else {
        &detail.files_meta
    }
}

/// Builds the compacted, collapsible file tree matching `findings_only` and `file_filter`.
pub fn build_tree_rows(detail_state: &DetailState) -> Vec<TreeRow> {
    let files = active_files_meta(detail_state);
    let counts = finding_counts_by_path(detail_state);
    let filter_lower = detail_state.file_filter.trim().to_ascii_lowercase();
    let mut root = DirNode::default();

    for (idx, meta) in files.iter().enumerate() {
        let finding_count = counts.get(&meta.path).copied().unwrap_or(0);
        if detail_state.findings_only && finding_count == 0 {
            continue;
        }
        if !filter_lower.is_empty() && !meta.path.to_ascii_lowercase().contains(&filter_lower) {
            continue;
        }
        let mut parts: Vec<&str> = meta.path.split('/').filter(|p| !p.is_empty()).collect();
        let Some(file_name) = parts.pop() else {
            continue;
        };
        let mut cur = &mut root;
        for part in parts {
            cur = cur.dirs.entry(part.to_string()).or_default();
        }
        cur.files.push(FileEntry {
            meta_index: idx,
            name: file_name.to_string(),
            full_path: meta.path.clone(),
            finding_count,
        });
    }

    let mut rows = Vec::new();
    flatten_dir(&root, "", 0, detail_state, &mut rows);
    rows
}

fn flatten_dir(
    node: &DirNode,
    prefix: &str,
    depth: usize,
    detail_state: &DetailState,
    out: &mut Vec<TreeRow>,
) {
    for (dir_name, child) in &node.dirs {
        let mut label = dir_name.clone();
        let mut full_path = if prefix.is_empty() {
            dir_name.clone()
        } else {
            format!("{prefix}/{dir_name}")
        };
        let mut current = child;
        // Compact single-child directory chains like `tui/src/auth`.
        while current.files.is_empty() && current.dirs.len() == 1 {
            let Some((next_name, next_node)) = current.dirs.iter().next() else {
                break;
            };
            label.push('/');
            label.push_str(next_name);
            full_path.push('/');
            full_path.push_str(next_name);
            current = next_node;
        }
        let collapsed = detail_state.collapsed_dirs.contains(&full_path);
        out.push(TreeRow::Dir {
            path: full_path.clone(),
            label,
            depth,
            collapsed,
        });
        if !collapsed {
            flatten_dir(current, &full_path, depth + 1, detail_state, out);
        }
    }

    for file in &node.files {
        out.push(TreeRow::File {
            meta_index: file.meta_index,
            path: file.full_path.clone(),
            label: file.name.clone(),
            depth,
            finding_count: file.finding_count,
        });
    }
}

/// Returns the active file list metadata and currently selected file index.
pub fn selected_file_meta(detail_state: &DetailState) -> Option<&ReviewFileMeta> {
    let files = active_files_meta(detail_state);
    files.get(detail_state.selected_file_index)
}

/// Renders the `3:Changes` split workbench with compacted tree and highlighted diff.
pub fn render_changes(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    highlighter: &SyntaxHighlighter,
) {
    if area.width < 12 || area.height < 6 {
        return;
    }

    let Some(detail_state) = state.detail.as_ref() else {
        frame.render_widget(
            Paragraph::new("No review loaded.").style(muted_style()),
            area,
        );
        return;
    };
    let Some(detail) = detail_state.detail.as_ref() else {
        frame.render_widget(Paragraph::new("Loading review…").style(muted_style()), area);
        return;
    };

    let notice_height = u16::from(detail_state.pending_revision_notice.is_some());
    let has_inline_composer = detail_state
        .composer
        .as_ref()
        .is_some_and(|c| matches!(c.target, ComposerTarget::InlineComment { .. }));
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(notice_height),
            Constraint::Min(4),
            Constraint::Length(if has_inline_composer { 4 } else { 0 }),
        ])
        .split(area);

    if let Some(notice) = detail_state.pending_revision_notice.as_ref() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {} ", notice.message),
                Style::new().fg(FG_WARNING).bg(BG_PANEL),
            ))),
            outer[0],
        );
    }

    let tree_width = if area.width >= 120 { 34 } else { 24 };
    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(tree_width), Constraint::Min(20)])
        .split(outer[1]);

    let tree_rows = build_tree_rows(detail_state);
    render_file_tree(frame, split[0], detail_state, &tree_rows);

    let files = active_files_meta(detail_state);
    let selected_meta = files.get(
        detail_state
            .selected_file_index
            .min(files.len().saturating_sub(1)),
    );
    render_diff_pane(
        frame,
        split[1],
        detail_state,
        selected_meta,
        highlighter,
        &detail.comments,
    );

    if has_inline_composer && let Some(composer) = detail_state.composer.as_ref() {
        let title = match &composer.target {
            ComposerTarget::InlineComment {
                file_path,
                start_line,
                ..
            } => format!(" Comment {file_path}:{start_line} [Ctrl+S:Send | Esc:Cancel] "),
            _ => " Comment ".to_string(),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(focused_border_style())
            .title(title);
        frame.render_widget(
            Paragraph::new(composer.body.as_str())
                .wrap(Wrap { trim: false })
                .block(block),
            outer[2],
        );
    }
}

fn render_file_tree(
    frame: &mut Frame<'_>,
    area: Rect,
    detail_state: &DetailState,
    tree_rows: &[TreeRow],
) {
    let files = active_files_meta(detail_state);
    let viewed_count = files.iter().filter(|f| f.viewed).count();
    let mode = if detail_state.findings_only {
        "Findings"
    } else {
        "All"
    };
    let title = format!(" Files [{mode}] {viewed_count}/{} ", files.len());
    let border = if detail_state.changes_focus_tree || detail_state.file_filter_active {
        focused_border_style()
    } else {
        border_style()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(title);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let filter_text = if detail_state.file_filter_active {
        format!("/{}_", detail_state.file_filter)
    } else if detail_state.file_filter.is_empty() {
        "/:filter t:mode".to_string()
    } else {
        format!("/{}", detail_state.file_filter)
    };
    frame.render_widget(
        Paragraph::new(truncate_chars(&filter_text, chunks[0].width as usize)).style(
            if detail_state.file_filter_active || !detail_state.file_filter.is_empty() {
                Style::new().fg(FG_WARNING)
            } else {
                muted_style()
            },
        ),
        chunks[0],
    );

    if tree_rows.is_empty() {
        frame.render_widget(
            Paragraph::new("No matching files.").style(muted_style()),
            chunks[1],
        );
        return;
    }

    let cursor = detail_state.tree_cursor.min(tree_rows.len() - 1);
    let max_visible = chunks[1].height as usize;
    let scroll = if max_visible > 0 && cursor >= max_visible {
        cursor + 1 - max_visible
    } else {
        0
    };
    let max_w = chunks[1].width as usize;

    let items: Vec<ListItem<'_>> = tree_rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(row_idx, row)| {
            let is_cursor = detail_state.changes_focus_tree && row_idx == cursor;
            match row {
                TreeRow::Dir {
                    label,
                    depth,
                    collapsed,
                    ..
                } => {
                    let indent = "  ".repeat(*depth);
                    let arrow = if *collapsed { "▸" } else { "▾" };
                    let text = format!("{indent}{arrow} {label}/");
                    ListItem::new(Line::from(Span::styled(
                        truncate_chars(&text, max_w),
                        if is_cursor {
                            selected_style()
                        } else {
                            Style::new().fg(FG_ACCENT)
                        },
                    )))
                }
                TreeRow::File {
                    meta_index,
                    label,
                    depth,
                    finding_count,
                    ..
                } => {
                    let indent = "  ".repeat(*depth);
                    let meta = files.get(*meta_index);
                    let (ch_label, ch_color) =
                        meta.map_or(("M", FG_WARNING), |m| file_change_badge(m.change_type));
                    let viewed = meta.is_some_and(|m| m.viewed);
                    let active_file = *meta_index == detail_state.selected_file_index;
                    let viewed_mark = if viewed { "✓" } else { " " };
                    let finding_tag = if *finding_count > 0 {
                        format!(" !{finding_count}")
                    } else {
                        String::new()
                    };
                    let avail = max_w.saturating_sub(depth * 2 + 6 + finding_tag.len());
                    let style = if is_cursor || active_file {
                        selected_style()
                    } else {
                        Style::default()
                    };
                    ListItem::new(Line::from(vec![
                        Span::raw(indent),
                        Span::styled(ch_label, Style::new().fg(ch_color)),
                        Span::raw(" "),
                        Span::styled(viewed_mark, Style::new().fg(FG_SUCCESS)),
                        Span::raw(" "),
                        Span::raw(truncate_chars(label, avail.max(4))),
                        Span::styled(finding_tag, Style::new().fg(FG_WARNING)),
                    ]))
                    .style(style)
                }
            }
        })
        .collect();
    frame.render_widget(List::new(items), chunks[1]);
}

fn render_diff_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    detail_state: &DetailState,
    meta: Option<&ReviewFileMeta>,
    highlighter: &SyntaxHighlighter,
    comments: &[ReviewCommentThread],
) {
    let border = if detail_state.changes_focus_tree || detail_state.file_filter_active {
        border_style()
    } else {
        focused_border_style()
    };
    let Some(meta) = meta else {
        frame.render_widget(
            Paragraph::new("Select a file to view its diff.")
                .style(muted_style())
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(border)
                        .title(" Diff "),
                ),
            area,
        );
        return;
    };

    let mode_label = if detail_state.hunk_only {
        "Hunk"
    } else {
        "Full"
    };
    let compare_label = if detail_state.compare_revision > 0 {
        format!(
            " r{} vs r{}",
            detail_state.viewed_revision, detail_state.compare_revision
        )
    } else {
        format!(" r{}", detail_state.viewed_revision)
    };
    let viewed_tag = if meta.viewed { " ✓ Viewed" } else { "" };
    let title = format!(
        " {} (+{}/-{}) [{mode_label}]{compare_label}{viewed_tag} ",
        truncate_chars(&meta.path, area.width.saturating_sub(36).max(8) as usize),
        meta.added_lines,
        meta.deleted_lines
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(title);

    if !meta.omitted_reason.is_empty() {
        frame.render_widget(
            Paragraph::new(format!("Diff omitted: {}", meta.omitted_reason))
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    }

    let key = FileCacheKey {
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: meta.path.clone(),
    };
    let Some(doc) = detail_state.file_cache.get(&key) else {
        frame.render_widget(
            Paragraph::new("Loading diff…")
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    };

    let finding_ranges = active_finding_ranges(detail_state, &doc.path);
    let comment_map = comments_by_line(comments, &doc.path);
    let rows = build_folded_rows(
        doc,
        detail_state.hunk_only.then_some(3),
        &detail_state.expanded_folds,
    );
    let rendered = build_diff_lines(doc, &rows, highlighter, &finding_ranges, &comment_map);
    let scroll_y = detail_state
        .diff_scroll
        .min(rendered.len().saturating_sub(1))
        .min(u16::MAX as usize) as u16;

    frame.render_widget(
        Paragraph::new(rendered).scroll((scroll_y, 0)).block(block),
        area,
    );
}

struct LineRange {
    start: usize,
    end: usize,
}

fn active_finding_ranges(detail_state: &DetailState, path: &str) -> Vec<LineRange> {
    let Some(findings) = detail_state
        .detail
        .as_ref()
        .and_then(|d| d.latest_audit.as_ref())
        .map(|a| a.findings.as_slice())
    else {
        return Vec::new();
    };
    findings
        .iter()
        .filter(|f| is_actionable_finding(f) && f.file_path == path && f.start_line > 0)
        .map(|f| {
            let start = f.start_line as usize;
            let end = f.end_line.max(f.start_line) as usize;
            LineRange { start, end }
        })
        .collect()
}

fn has_finding_on_line(ranges: &[LineRange], line_no: Option<usize>) -> bool {
    let Some(line_no) = line_no else {
        return false;
    };
    ranges
        .iter()
        .any(|r| line_no >= r.start && line_no <= r.end)
}

fn comments_by_line<'a>(
    threads: &'a [ReviewCommentThread],
    path: &str,
) -> HashMap<usize, Vec<&'a ReviewCommentThread>> {
    let mut map: HashMap<usize, Vec<&'a ReviewCommentThread>> = HashMap::new();
    for thread in threads {
        if thread.root.file_path == path {
            let line = thread.root.end_line.max(thread.root.start_line).max(0) as usize;
            map.entry(line).or_default().push(thread);
        }
    }
    map
}

fn build_diff_lines(
    doc: &DiffDocument,
    rows: &[DisplayRow],
    highlighter: &SyntaxHighlighter,
    finding_ranges: &[LineRange],
    comment_map: &HashMap<usize, Vec<&ReviewCommentThread>>,
) -> Vec<Line<'static>> {
    let mut out = Vec::with_capacity(rows.len() + 8);
    if let Some(file_threads) = comment_map.get(&0) {
        for thread in file_threads {
            append_comment_card(&mut out, thread);
        }
    }

    let highlighted_segments: Vec<Vec<Vec<HighlightedSegment>>> = doc
        .segments
        .iter()
        .map(|seg| {
            let texts: Vec<&str> = seg.lines.iter().map(|line| line.text.as_str()).collect();
            highlighter.highlight_lines(&doc.language, &doc.path, &texts)
        })
        .collect();

    for row in rows {
        match row {
            DisplayRow::HunkHeader { header, .. } => {
                out.push(Line::from(Span::styled(
                    header.clone(),
                    Style::new().fg(FG_ACCENT).bg(BG_PANEL),
                )));
            }
            DisplayRow::Fold { hidden_count, .. } => {
                out.push(Line::from(Span::styled(
                    format!("··· {hidden_count} hidden lines (z: expand) ···"),
                    Style::new().fg(FG_MUTED).bg(BG_PANEL),
                )));
            }
            DisplayRow::Line {
                segment_ix,
                line_ix,
            } => {
                let Some(line) = doc
                    .segments
                    .get(*segment_ix)
                    .and_then(|seg| seg.lines.get(*line_ix))
                else {
                    continue;
                };
                let hl = highlighted_segments
                    .get(*segment_ix)
                    .and_then(|seg| seg.get(*line_ix))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let has_finding =
                    has_finding_on_line(finding_ranges, line.new_line.or(line.old_line));
                out.push(render_code_line(line, hl, has_finding));

                if let Some(new_line) = line.new_line
                    && let Some(threads) = comment_map.get(&new_line)
                {
                    for thread in threads {
                        append_comment_card(&mut out, thread);
                    }
                }
            }
        }
    }
    out
}

fn render_code_line(
    line: &DiffLine,
    hl_segments: &[HighlightedSegment],
    has_finding: bool,
) -> Line<'static> {
    let (sigil, sigil_color, base_bg, emph_bg) = match line.kind {
        DiffLineKind::Added => ('+', FG_SUCCESS, BG_ADDED, BG_ADDED_EMPH),
        DiffLineKind::Deleted => ('-', FG_ERROR, BG_DELETED, BG_DELETED_EMPH),
        DiffLineKind::Context => {
            let bg = if has_finding {
                BG_FINDING_TINT
            } else {
                Color::Reset
            };
            (' ', FG_MUTED, bg, bg)
        }
    };
    let old_no = line
        .old_line
        .map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));
    let new_no = line
        .new_line
        .map_or_else(|| "    ".to_string(), |n| format!("{n:>4}"));
    let finding_gutter = if has_finding { "!" } else { " " };

    let mut spans = vec![
        Span::styled(
            format!("{old_no} {new_no} "),
            Style::new().fg(FG_MUTED).bg(base_bg),
        ),
        Span::styled(
            finding_gutter,
            Style::new()
                .fg(FG_WARNING)
                .bg(base_bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{sigil} "),
            Style::new().fg(sigil_color).bg(base_bg),
        ),
    ];

    append_highlighted_with_emphasis(
        &mut spans,
        hl_segments,
        &line.emphasis_ranges,
        base_bg,
        emph_bg,
    );
    Line::from(spans)
}

fn is_in_emphasis(byte_idx: usize, ranges: &[DiffLineSpan]) -> bool {
    ranges
        .iter()
        .any(|r| byte_idx >= r.start && byte_idx < r.end)
}

fn append_highlighted_with_emphasis(
    spans: &mut Vec<Span<'static>>,
    hl_segments: &[HighlightedSegment],
    emphasis_ranges: &[DiffLineSpan],
    base_bg: Color,
    emph_bg: Color,
) {
    let mut byte_pos = 0usize;
    for seg in hl_segments {
        let fg = seg.fg.unwrap_or(FG_TEXT);
        if emphasis_ranges.is_empty() {
            spans.push(Span::styled(
                seg.text.clone(),
                Style::new().fg(fg).bg(base_bg),
            ));
            byte_pos += seg.text.len();
            continue;
        }
        let mut start = 0usize;
        let mut cur_emph = is_in_emphasis(byte_pos, emphasis_ranges);
        for (rel_idx, _) in seg.text.char_indices() {
            let next_emph = is_in_emphasis(byte_pos + rel_idx, emphasis_ranges);
            if next_emph != cur_emph {
                if rel_idx > start {
                    spans.push(Span::styled(
                        seg.text[start..rel_idx].to_string(),
                        Style::new()
                            .fg(fg)
                            .bg(if cur_emph { emph_bg } else { base_bg }),
                    ));
                }
                start = rel_idx;
                cur_emph = next_emph;
            }
        }
        if start < seg.text.len() {
            spans.push(Span::styled(
                seg.text[start..].to_string(),
                Style::new()
                    .fg(fg)
                    .bg(if cur_emph { emph_bg } else { base_bg }),
            ));
        }
        byte_pos += seg.text.len();
    }
}

fn append_comment_card(out: &mut Vec<Line<'static>>, thread: &ReviewCommentThread) {
    let (st_label, st_color) = comment_status_badge(thread.root.status);
    let bg = Style::new().bg(BG_COMMENT_CARD);
    out.push(Line::from(vec![
        Span::styled("  ┌ ", Style::new().fg(FG_ACCENT).bg(BG_COMMENT_CARD)),
        Span::styled(
            format!("[{st_label}] "),
            Style::new().fg(st_color).bg(BG_COMMENT_CARD),
        ),
        Span::styled(
            format!("{:?}: ", thread.root.author),
            Style::new()
                .fg(FG_TEXT)
                .bg(BG_COMMENT_CARD)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(single_line_excerpt(&thread.root.body, 140), bg.fg(FG_TEXT)),
    ]));
    for reply in &thread.replies {
        out.push(Line::from(vec![
            Span::styled("  │ ↳ ", Style::new().fg(FG_MUTED).bg(BG_COMMENT_CARD)),
            Span::styled(
                format!("{:?}: ", reply.author),
                Style::new().fg(FG_ACCENT).bg(BG_COMMENT_CARD),
            ),
            Span::styled(single_line_excerpt(&reply.body, 130), bg.fg(FG_MUTED)),
        ]));
    }
}
