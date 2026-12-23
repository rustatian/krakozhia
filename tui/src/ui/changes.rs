use std::collections::{BTreeMap, HashMap, HashSet};

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};

use crate::api::{ReviewCommentThread, ReviewFileMeta};
use crate::diff::{
    DiffDocument, DiffLine, DiffLineKind, DiffLineSpan, DisplayRow, FoldKey, HighlightedSegment,
    SyntaxHighlighter, build_folded_rows,
};
use crate::pb;
use crate::state::{
    AppState, CachedFile, ComposerTarget, DetailState, FileCacheKey, is_actionable_finding,
};

use super::theme::{
    BG_ADDED, BG_ADDED_EMPH, BG_COMMENT_CARD, BG_DELETED, BG_DELETED_EMPH, BG_FINDING_TINT,
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_MUTED, FG_SUCCESS, FG_TEXT, FG_WARNING, border_style,
    comment_status_badge, file_change_badge, focused_border_style, muted_style,
    sanitize_terminal_text, selected_style, single_line_excerpt, truncate_chars,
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

/// Returns the active file metadata slice (`compare_files_meta` when comparing).
pub fn active_files_meta(detail_state: &DetailState) -> &[ReviewFileMeta] {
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

fn line_matches_side(line: &DiffLine, side: pb::CommentSide, target_line: usize) -> bool {
    match side {
        pb::CommentSide::Before => line.old_line == Some(target_line),
        pb::CommentSide::After | pb::CommentSide::General | pb::CommentSide::Unspecified => {
            line.new_line == Some(target_line)
        }
        pb::CommentSide::File => false,
    }
}

/// Returns the display row index matching `target_line` on `side`.
pub fn row_index_for_line(
    doc: &DiffDocument,
    rows: &[DisplayRow],
    side: pb::CommentSide,
    target_line: usize,
) -> Option<usize> {
    if target_line == 0 {
        return Some(0);
    }
    rows.iter().position(|row| match row {
        DisplayRow::Line {
            segment_ix,
            line_ix,
        } => doc
            .segments
            .get(*segment_ix)
            .and_then(|seg| seg.lines.get(*line_ix))
            .is_some_and(|line| line_matches_side(line, side, target_line)),
        DisplayRow::HunkHeader { .. } | DisplayRow::Fold { .. } => false,
    })
}

/// Resolves the row index for `target_line` on `side`, expanding its fold if hidden.
pub fn resolve_line_row(
    doc: &DiffDocument,
    hunk_only: bool,
    expanded_folds: &mut HashSet<FoldKey>,
    side: pb::CommentSide,
    target_line: usize,
) -> usize {
    let context = hunk_only.then_some(3);
    let rows = build_folded_rows(doc, context, expanded_folds);
    if let Some(idx) = row_index_for_line(doc, &rows, side, target_line) {
        return idx;
    }

    let fold_to_expand = rows.iter().find_map(|row| match row {
        DisplayRow::Fold {
            key,
            segment_ix,
            start_line_ix,
            end_line_ix,
            ..
        } => doc.segments.get(*segment_ix).and_then(|seg| {
            let end = (*end_line_ix).min(seg.lines.len());
            seg.lines[*start_line_ix..end]
                .iter()
                .any(|line| line_matches_side(line, side, target_line))
                .then_some(*key)
        }),
        DisplayRow::HunkHeader { .. } | DisplayRow::Line { .. } => None,
    });

    if let Some(key) = fold_to_expand {
        expanded_folds.insert(key);
        let expanded_rows = build_folded_rows(doc, context, expanded_folds);
        return row_index_for_line(doc, &expanded_rows, side, target_line)
            .unwrap_or(0)
            .min(expanded_rows.len().saturating_sub(1));
    }

    0
}

/// Returns the active file metadata entry selected by `selected_file_index`.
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
                format!(" {} ", sanitize_terminal_text(&notice.message)),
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
            } => {
                let clean_path = sanitize_terminal_text(file_path);
                if composer.submitting {
                    format!(" Comment {clean_path}:{start_line} [Sending…] ")
                } else {
                    format!(" Comment {clean_path}:{start_line} [Ctrl+S:Send | Esc:Cancel] ")
                }
            }
            _ => " Comment ".to_string(),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(focused_border_style())
            .title(title);
        let body_lines: Vec<Line<'_>> = composer
            .body
            .lines()
            .map(|l| Line::from(sanitize_terminal_text(l)))
            .collect();
        frame.render_widget(
            Paragraph::new(body_lines)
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
            Paragraph::new(format!(
                "Diff omitted: {}",
                sanitize_terminal_text(&meta.omitted_reason)
            ))
            .style(muted_style())
            .block(block),
            area,
        );
        return;
    }

    let key = FileCacheKey {
        review_id: detail_state.review_id.clone(),
        revision: detail_state.viewed_revision,
        compare_revision: detail_state.compare_revision,
        path: meta.path.clone(),
    };
    let Some(cached) = detail_state.file_cache.get(&key) else {
        frame.render_widget(
            Paragraph::new("Loading diff…")
                .style(muted_style())
                .block(block),
            area,
        );
        return;
    };

    let finding_ranges = active_finding_ranges(detail_state, &cached.doc.path);
    let comment_map = comments_by_anchor(comments, &cached.doc.path);
    let rows = build_folded_rows(
        &cached.doc,
        detail_state.hunk_only.then_some(3),
        &detail_state.expanded_folds,
    );
    let viewport_height = area.height.saturating_sub(2) as usize;
    let start_row = detail_state.diff_scroll.min(rows.len().saturating_sub(1));
    let rendered = build_visible_diff_lines(
        cached,
        &rows,
        start_row,
        viewport_height,
        highlighter,
        &finding_ranges,
        &comment_map,
    );

    frame.render_widget(Paragraph::new(rendered).block(block), area);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LineAnchor {
    side: pb::CommentSide,
    line: usize,
}

struct FindingRange {
    side: pb::CommentSide,
    start: usize,
    end: usize,
}

fn normalize_comment_side(side: pb::CommentSide) -> pb::CommentSide {
    match side {
        pb::CommentSide::Before => pb::CommentSide::Before,
        pb::CommentSide::File => pb::CommentSide::File,
        pb::CommentSide::After | pb::CommentSide::General | pb::CommentSide::Unspecified => {
            pb::CommentSide::After
        }
    }
}

fn active_finding_ranges(detail_state: &DetailState, path: &str) -> Vec<FindingRange> {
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
            FindingRange {
                side: normalize_comment_side(f.side),
                start,
                end,
            }
        })
        .collect()
}

fn has_finding_on_line(ranges: &[FindingRange], line: &DiffLine) -> bool {
    ranges.iter().any(|r| match r.side {
        pb::CommentSide::Before => line.old_line.is_some_and(|n| n >= r.start && n <= r.end),
        pb::CommentSide::After | pb::CommentSide::General | pb::CommentSide::Unspecified => {
            line.new_line.is_some_and(|n| n >= r.start && n <= r.end)
        }
        pb::CommentSide::File => false,
    })
}

struct CommentIndex<'a> {
    file_level: Vec<&'a ReviewCommentThread>,
    by_line: HashMap<LineAnchor, Vec<&'a ReviewCommentThread>>,
}

fn comments_by_anchor<'a>(threads: &'a [ReviewCommentThread], path: &str) -> CommentIndex<'a> {
    let mut file_level = Vec::new();
    let mut by_line: HashMap<LineAnchor, Vec<&'a ReviewCommentThread>> = HashMap::new();
    for thread in threads {
        if thread.root.file_path != path {
            continue;
        }
        let side = normalize_comment_side(thread.root.side);
        let line = thread.root.end_line.max(thread.root.start_line).max(0) as usize;
        if side == pb::CommentSide::File || line == 0 {
            file_level.push(thread);
        } else {
            by_line
                .entry(LineAnchor { side, line })
                .or_default()
                .push(thread);
        }
    }
    CommentIndex {
        file_level,
        by_line,
    }
}

fn build_visible_diff_lines(
    cached: &CachedFile,
    rows: &[DisplayRow],
    start_row: usize,
    viewport_height: usize,
    highlighter: &SyntaxHighlighter,
    finding_ranges: &[FindingRange],
    comments: &CommentIndex<'_>,
) -> Vec<Line<'static>> {
    if viewport_height == 0 {
        return Vec::new();
    }
    let doc = &cached.doc;
    let use_cached = cached.has_matching_highlights();
    let mut out = Vec::with_capacity(viewport_height + 4);

    if start_row == 0 {
        for thread in &comments.file_level {
            if out.len() >= viewport_height {
                break;
            }
            append_comment_card(&mut out, thread);
        }
    }

    for row in rows.iter().skip(start_row) {
        if out.len() >= viewport_height {
            break;
        }
        match row {
            DisplayRow::HunkHeader { header, .. } => {
                out.push(Line::from(Span::styled(
                    sanitize_terminal_text(header),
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
                let owned_hl;
                let hl_slice = if use_cached {
                    cached
                        .highlighted
                        .get(*segment_ix)
                        .and_then(|seg| seg.get(*line_ix))
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                } else {
                    owned_hl = highlighter.highlight_line(&doc.language, &doc.path, &line.text);
                    owned_hl.as_slice()
                };
                let has_finding = has_finding_on_line(finding_ranges, line);
                out.push(render_code_line(line, hl_slice, has_finding));

                if let Some(old_line) = line.old_line
                    && let Some(threads) = comments.by_line.get(&LineAnchor {
                        side: pb::CommentSide::Before,
                        line: old_line,
                    })
                {
                    for thread in threads {
                        append_comment_card(&mut out, thread);
                    }
                }
                if let Some(new_line) = line.new_line
                    && let Some(threads) = comments.by_line.get(&LineAnchor {
                        side: pb::CommentSide::After,
                        line: new_line,
                    })
                {
                    for thread in threads {
                        append_comment_card(&mut out, thread);
                    }
                }
            }
        }
    }
    out.truncate(viewport_height);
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
                sanitize_terminal_text(&seg.text),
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
                        sanitize_terminal_text(&seg.text[start..rel_idx]),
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
                sanitize_terminal_text(&seg.text[start..]),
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
