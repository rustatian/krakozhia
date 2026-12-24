use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Padding, Paragraph, Wrap};

use crate::api::{
    AuditPromptRecord, ReviewAuditMode, ReviewAuditPromptPhase, ReviewAuditRunStatus,
    run_effective_node_key,
};
use crate::state::{AppState, ModalState, PromptsPane};

use super::layout::{ListRegion, ModalLayout, ScrollRegion};
use super::markdown::render_markdown;
use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_SUCCESS, FG_TEXT, FG_WARNING, border_style, centered_rect,
    focused_border_style, muted_style, run_status_color, sanitize_terminal_text, selected_style,
    truncate_chars, wrapped_line_count,
};

/// Renders the active modal dialog over the current screen.
pub fn render_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState, layout: &mut ModalLayout) {
    let Some(modal) = state.modal.as_ref() else {
        return;
    };
    if area.width < 16 || area.height < 7 {
        return;
    }

    match modal {
        ModalState::Help => render_help(frame, area, layout),
        ModalState::ConfirmDelete { review_id, title } => {
            render_confirm_delete(frame, area, review_id, title, layout);
        }
        ModalState::ConfirmApprove { review_id, title } => {
            render_confirm_approve(frame, area, review_id, title, layout);
        }
        ModalState::StartAudit {
            mode,
            base_revision,
        } => render_start_audit(frame, area, *mode, *base_revision, layout),
        ModalState::Prompts {
            loading,
            error,
            pane,
            selected_index,
            scroll,
            prompts,
        } => render_prompts(
            frame,
            area,
            state,
            PromptsView {
                loading: *loading,
                error: error.as_deref(),
                pane: *pane,
                selected_index: *selected_index,
                scroll: *scroll,
                prompts,
            },
            layout,
        ),
        ModalState::Search { query } => render_search(frame, area, query, layout),
        ModalState::DesignDoc { scroll } => render_design_doc(frame, area, state, *scroll, layout),
        ModalState::SubmitFixPlan {
            queued_count,
            use_queued,
        } => render_submit_fix_plan(frame, area, *queued_count, *use_queued, layout),
        ModalState::RevisionPicker { selected_index } => {
            render_revision_picker(frame, area, state, *selected_index, layout);
        }
    }
}

fn modal_frame(
    frame: &mut Frame<'_>,
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    title: &str,
    layout: &mut ModalLayout,
) -> Rect {
    let popup = centered_rect(percent_x, percent_y, area);
    layout.popup = Some(popup);
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(focused_border_style())
        .style(Style::new().bg(BG_PANEL).fg(FG_TEXT))
        .title(format!(" {title} "));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    inner
}

fn render_help(frame: &mut Frame<'_>, area: Rect, layout: &mut ModalLayout) {
    let inner = modal_frame(frame, area, 96, 92, "Keybindings", layout);
    let left = vec![
        Line::from(Span::styled(
            "Global / Detail",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1-3: Tab   Esc: Inbox   q: Quit"),
        Line::from("  v: Rev   a: Approve   R: Reopen"),
        Line::from("  A: Archive  D: Del  u: Audit"),
        Line::from("  x: Cancel  o: Temporal  p: Prompts"),
        Line::from("  ?: Help"),
        Line::default(),
        Line::from(Span::styled(
            "Inbox",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab/h/l: Status   /: Filter"),
        Line::from("  j/k: Move   Enter: Open"),
    ];
    let right = vec![
        Line::from(Span::styled(
            "1:Graph",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  hjkl/Arrows: Select node"),
        Line::from("  Enter: Filter Findings  r: Retry"),
        Line::default(),
        Line::from(Span::styled(
            "2:Findings",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab: Pane  f: Queue  s: Skip"),
        Line::from("  0: Reset  S: Stage  F: Plan"),
        Line::from("  h: Hidden  c: Clear"),
        Line::default(),
        Line::from(Span::styled(
            "3:Overview",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  d: Design doc"),
        Line::default(),
        Line::from(Span::styled(
            "Modals",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab: Pane  j/k: Move/Scroll"),
        Line::from("  PgUp/PgDn: Page  Esc: Close"),
    ];
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), cols[0]);
    frame.render_widget(Paragraph::new(right).wrap(Wrap { trim: false }), cols[1]);
}

fn render_confirm_delete(
    frame: &mut Frame<'_>,
    area: Rect,
    review_id: &str,
    title: &str,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 60, 32, "Delete Review", layout);
    let lines = vec![
        Line::from(Span::styled(
            "Delete this review permanently?",
            Style::new().fg(FG_ERROR).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
        Line::from(format!(
            "{} ({})",
            truncate_chars(title, 48),
            sanitize_terminal_text(review_id)
        )),
        Line::default(),
        Line::from(Span::styled(
            "[y / Enter: Delete]   [n / Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_confirm_approve(
    frame: &mut Frame<'_>,
    area: Rect,
    review_id: &str,
    title: &str,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 60, 32, "Approve Review", layout);
    let lines = vec![
        Line::from(Span::styled(
            "Approve this review?",
            Style::new().fg(FG_SUCCESS).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
        Line::from(format!(
            "{} ({})",
            truncate_chars(title, 48),
            sanitize_terminal_text(review_id)
        )),
        Line::default(),
        Line::from(Span::styled(
            "[y / Enter: Approve]   [n / Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_start_audit(
    frame: &mut Frame<'_>,
    area: Rect,
    mode: ReviewAuditMode,
    base_revision: i32,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 60, 38, "Start Audit", layout);
    let mode_label = match mode {
        ReviewAuditMode::Delta => "Delta",
        ReviewAuditMode::Full => "Full",
    };
    let lines = vec![
        Line::from(vec![
            Span::raw("Mode: "),
            Span::styled(
                mode_label,
                Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  (Tab/h/l to toggle)", muted_style()),
        ]),
        Line::from(vec![
            Span::raw("Base revision: "),
            Span::styled(
                if base_revision > 0 {
                    format!("r{base_revision}")
                } else {
                    "none".to_string()
                },
                Style::new().fg(FG_WARNING),
            ),
            Span::styled("  (-/+ to adjust)", muted_style()),
        ]),
        Line::default(),
        Line::from(Span::styled(
            "[Enter: Start]   [Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

struct PromptsView<'a> {
    loading: bool,
    error: Option<&'a str>,
    pane: PromptsPane,
    selected_index: usize,
    scroll: usize,
    prompts: &'a [AuditPromptRecord],
}

fn prompt_display_label(prompt: &AuditPromptRecord) -> String {
    let base = sanitize_terminal_text(&prompt.node_key);
    let phase = match prompt.phase {
        ReviewAuditPromptPhase::Pass1 => "",
        ReviewAuditPromptPhase::Planner => " (planner)",
        ReviewAuditPromptPhase::Synthesizer => " (synth)",
    };
    if prompt.attempt > 1 {
        format!("{base}{phase} #{}", prompt.attempt)
    } else {
        format!("{base}{phase}")
    }
}

fn prompt_run_status(state: &AppState, node_key: &str) -> Option<ReviewAuditRunStatus> {
    state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .and_then(|d| d.latest_audit.as_ref())
        .and_then(|audit| {
            audit
                .runs
                .iter()
                .find(|run| run_effective_node_key(run) == node_key)
        })
        .map(|run| run.status)
}

fn render_prompts(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    view: PromptsView<'_>,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 88, 80, "Audit Prompts [Tab:Pane]", layout);
    if view.loading {
        frame.render_widget(
            Paragraph::new("Loading prompts…").style(muted_style()),
            inner,
        );
        return;
    }
    if let Some(err) = view.error {
        frame.render_widget(
            Paragraph::new(sanitize_terminal_text(err)).style(Style::new().fg(FG_ERROR)),
            inner,
        );
        return;
    }
    if view.prompts.is_empty() {
        frame.render_widget(
            Paragraph::new("No stored prompts for this audit.").style(muted_style()),
            inner,
        );
        return;
    }

    let split = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(24), Constraint::Min(20)])
        .split(inner);

    let list_border = if view.pane == PromptsPane::List {
        focused_border_style()
    } else {
        border_style()
    };
    let list_block = Block::default()
        .borders(Borders::ALL)
        .border_style(list_border)
        .title(" Reviewers ");
    let list_inner = list_block.inner(split[0]);

    let selected = view.selected_index.min(view.prompts.len() - 1);
    let max_visible = list_inner.height as usize;
    let list_scroll = if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    layout.prompts_list = Some(ListRegion {
        area: split[0],
        rows_area: list_inner,
        scroll_offset: list_scroll,
        total_items: view.prompts.len(),
    });
    let item_width = list_inner.width.saturating_sub(1).max(1) as usize;
    let list_items: Vec<ListItem<'_>> = view
        .prompts
        .iter()
        .enumerate()
        .skip(list_scroll)
        .take(max_visible.max(1))
        .map(|(idx, prompt)| {
            let style = if idx == selected {
                selected_style()
            } else {
                let color =
                    prompt_run_status(state, &prompt.node_key).map_or(FG_TEXT, run_status_color);
                Style::new().fg(color)
            };
            ListItem::new(truncate_chars(&prompt_display_label(prompt), item_width)).style(style)
        })
        .collect();
    frame.render_widget(List::new(list_items).block(list_block), split[0]);

    let body_border = if view.pane == PromptsPane::Body {
        focused_border_style()
    } else {
        border_style()
    };
    let body_block = Block::default()
        .borders(Borders::ALL)
        .border_style(body_border)
        .padding(Padding::horizontal(1))
        .title(" Prompt ");
    let body_inner = body_block.inner(split[1]);

    let active = &view.prompts[selected];
    let mut lines = vec![Line::from(Span::styled(
        prompt_display_label(active),
        Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
    ))];
    if !active.injected_context.is_empty() {
        let names: Vec<String> = active
            .injected_context
            .iter()
            .map(|ctx| sanitize_terminal_text(&ctx.name))
            .collect();
        lines.push(Line::from(Span::styled(
            format!("Context: {}", names.join(", ")),
            muted_style(),
        )));
    }
    lines.push(Line::default());
    lines.extend(render_markdown(&active.prompt_md, body_inner.width));
    let total_lines = wrapped_line_count(&lines, body_inner.width);
    let max_scroll = total_lines.saturating_sub(body_inner.height as usize);
    layout.prompts_body = Some(ScrollRegion {
        area: split[1],
        max_scroll,
    });
    let scroll_y = view.scroll.min(max_scroll).min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0))
            .block(body_block),
        split[1],
    );
}

fn render_search(frame: &mut Frame<'_>, area: Rect, query: &str, layout: &mut ModalLayout) {
    let inner = modal_frame(frame, area, 56, 26, "Filter Reviews", layout);
    let lines = vec![
        Line::from(format!("/{}_", sanitize_terminal_text(query))),
        Line::default(),
        Line::from(Span::styled(
            "[Enter: Apply]   [Esc: Clear/Close]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_design_doc(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    scroll: usize,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 84, 80, "Design Doc", layout);
    let content = state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .map(|d| d.review.design_doc_md.as_str())
        .unwrap_or("");
    let body = if content.trim().is_empty() {
        "No design doc attached to this review."
    } else {
        content
    };
    let lines = render_markdown(body, inner.width);
    let total_lines = wrapped_line_count(&lines, inner.width);
    let max_scroll = total_lines.saturating_sub(inner.height as usize);
    layout.design_doc = Some(ScrollRegion {
        area: inner,
        max_scroll,
    });
    let scroll_y = scroll.min(max_scroll).min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        inner,
    );
}

fn render_submit_fix_plan(
    frame: &mut Frame<'_>,
    area: Rect,
    queued_count: usize,
    use_queued: bool,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 62, 36, "Submit Fix Plan", layout);
    if inner.height >= 2 {
        layout.submit_use_queued = Some(Rect::new(inner.x, inner.y, inner.width, 1));
        layout.submit_no_fixes = Some(Rect::new(
            inner.x,
            inner.y.saturating_add(1),
            inner.width,
            1,
        ));
    }
    let queued_marker = if use_queued { "●" } else { "○" };
    let none_marker = if use_queued { "○" } else { "●" };
    let lines = vec![
        Line::from(Span::styled(
            format!("{queued_marker} Use queued fixes ({queued_count})"),
            if use_queued {
                selected_style()
            } else {
                Style::default()
            },
        )),
        Line::from(Span::styled(
            format!("{none_marker} No fixes needed"),
            if use_queued {
                Style::default()
            } else {
                selected_style()
            },
        )),
        Line::default(),
        Line::from(Span::styled(
            "[Tab/j/k: Choose]   [Enter: Submit]   [Esc: Cancel]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_revision_picker(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    selected_index: usize,
    layout: &mut ModalLayout,
) {
    let inner = modal_frame(frame, area, 62, 54, "Select Revision", layout);
    let revisions = state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .map(|d| d.revisions.as_slice())
        .unwrap_or(&[]);

    let entries: Vec<String> = revisions
        .iter()
        .map(|rev| {
            format!(
                "r{}  {}  {}",
                rev.revision,
                truncate_chars(&rev.head_sha, 8),
                truncate_chars(&rev.step_summary_md, 24)
            )
        })
        .collect();
    if entries.is_empty() {
        layout.revision_picker = Some(ListRegion {
            area: inner,
            rows_area: Rect::default(),
            scroll_offset: 0,
            total_items: 0,
        });
        frame.render_widget(
            Paragraph::new("No revisions available.").style(muted_style()),
            inner,
        );
        return;
    }

    let selected = selected_index.min(entries.len() - 1);
    let max_visible = inner.height as usize;
    let scroll = if max_visible > 0 && selected >= max_visible {
        selected + 1 - max_visible
    } else {
        0
    };
    layout.revision_picker = Some(ListRegion {
        area: inner,
        rows_area: inner,
        scroll_offset: scroll,
        total_items: entries.len(),
    });
    let items: Vec<ListItem<'_>> = entries
        .into_iter()
        .enumerate()
        .skip(scroll)
        .take(max_visible.max(1))
        .map(|(idx, text)| {
            ListItem::new(text).style(if idx == selected {
                selected_style()
            } else {
                Style::default()
            })
        })
        .collect();
    frame.render_widget(List::new(items), inner);
}
