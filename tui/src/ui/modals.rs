use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

use crate::pb;
use crate::state::{AppState, ModalState, PendingLeaveAction};

use super::theme::{
    BG_PANEL, FG_ACCENT, FG_ERROR, FG_SUCCESS, FG_TEXT, FG_WARNING, centered_rect,
    focused_border_style, muted_style, run_status_color, sanitize_terminal_text, selected_style,
    truncate_chars, wrapped_line_count,
};

/// Renders the active modal dialog over the current screen.
pub fn render_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let Some(modal) = state.modal.as_ref() else {
        return;
    };
    if area.width < 16 || area.height < 7 {
        return;
    }

    match modal {
        ModalState::Help => render_help(frame, area),
        ModalState::ConfirmDelete { review_id, title } => {
            render_confirm_delete(frame, area, review_id, title);
        }
        ModalState::ConfirmApprove { review_id, title } => {
            render_confirm_approve(frame, area, review_id, title);
        }
        ModalState::StartAudit {
            mode,
            base_revision,
        } => render_start_audit(frame, area, *mode, *base_revision),
        ModalState::Prompts {
            loading,
            error,
            selected_index,
            scroll,
            prompts,
        } => render_prompts(
            frame,
            area,
            *loading,
            error.as_deref(),
            *selected_index,
            *scroll,
            prompts,
        ),
        ModalState::Search { query } => render_search(frame, area, query),
        ModalState::DesignDoc { scroll } => render_design_doc(frame, area, state, *scroll),
        ModalState::UnsavedDrafts { action } => render_unsaved_drafts(frame, area, *action),
        ModalState::SubmitFixPlan {
            queued_count,
            use_queued,
        } => render_submit_fix_plan(frame, area, *queued_count, *use_queued),
        ModalState::RevisionPicker {
            compare,
            selected_index,
        } => render_revision_picker(frame, area, state, *compare, *selected_index),
    }
}

fn modal_frame(
    frame: &mut Frame<'_>,
    area: Rect,
    percent_x: u16,
    percent_y: u16,
    title: &str,
) -> Rect {
    let popup = centered_rect(percent_x, percent_y, area);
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

fn render_help(frame: &mut Frame<'_>, area: Rect) {
    let inner = modal_frame(frame, area, 96, 92, "Keybindings");
    let left = vec![
        Line::from(Span::styled(
            "Global / Detail",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  1-4: Tab   Esc: Inbox   q: Quit"),
        Line::from("  a: Approve  R: Reopen  A: Archive"),
        Line::from("  D: Del  u: Audit  x: Cancel"),
        Line::from("  o: Temporal  p: Prompts  ?: Help"),
        Line::default(),
        Line::from(Span::styled(
            "Inbox",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab/h/l: Status   /: Filter"),
        Line::from("  j/k: Move   Enter: Open"),
        Line::default(),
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
        Line::from("  f: Queue  s: Skip  0: Reset"),
        Line::from("  S: Stage  F: Plan  m: Ask"),
        Line::from("  g: Jump   h: Hidden  c: Clear"),
    ];
    let right = vec![
        Line::from(Span::styled(
            "3:Changes",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Tab: Tree/Diff  t: All/Findings"),
        Line::from("  /: Filter  H: Hunk/Full  z: Fold"),
        Line::from("  n/N: Next/Prev hunk  v: Viewed"),
        Line::from("  r: Rev  c: Compare  i: Comment"),
        Line::default(),
        Line::from(Span::styled(
            "4:Overview & Discussion",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  d: Design doc   n: New comment"),
        Line::from("  r: Reply   e: Resolve/Reopen"),
        Line::from("  J/K: Reading order"),
        Line::from("  Enter: Jump file"),
        Line::default(),
        Line::from(Span::styled(
            "Composer / Modals",
            Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD),
        )),
        Line::from("  Ctrl+S: Send   Enter: Newline"),
        Line::from("  Esc: Close (guards drafts)"),
    ];
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);
    frame.render_widget(Paragraph::new(left).wrap(Wrap { trim: false }), cols[0]);
    frame.render_widget(Paragraph::new(right).wrap(Wrap { trim: false }), cols[1]);
}

fn render_confirm_delete(frame: &mut Frame<'_>, area: Rect, review_id: &str, title: &str) {
    let inner = modal_frame(frame, area, 60, 32, "Delete Review");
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

fn render_confirm_approve(frame: &mut Frame<'_>, area: Rect, review_id: &str, title: &str) {
    let inner = modal_frame(frame, area, 60, 32, "Approve Review");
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

fn render_start_audit(frame: &mut Frame<'_>, area: Rect, mode: pb::AuditMode, base_revision: i32) {
    let inner = modal_frame(frame, area, 60, 38, "Start Audit");
    let mode_label = match mode {
        pb::AuditMode::Delta => "Delta",
        _ => "Full",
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

fn render_prompts(
    frame: &mut Frame<'_>,
    area: Rect,
    loading: bool,
    error: Option<&str>,
    selected_index: usize,
    scroll: usize,
    prompts: &[crate::api::ReviewAuditRunPrompt],
) {
    let inner = modal_frame(
        frame,
        area,
        88,
        80,
        "Audit Prompts [j/k:Node PgUp/PgDn:Scroll]",
    );
    if loading {
        frame.render_widget(
            Paragraph::new("Loading prompts…").style(muted_style()),
            inner,
        );
        return;
    }
    if let Some(err) = error {
        frame.render_widget(
            Paragraph::new(sanitize_terminal_text(err)).style(Style::new().fg(FG_ERROR)),
            inner,
        );
        return;
    }
    if prompts.is_empty() {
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

    let selected = selected_index.min(prompts.len() - 1);
    let list_items: Vec<ListItem<'_>> = prompts
        .iter()
        .enumerate()
        .map(|(idx, prompt)| {
            let style = if idx == selected {
                selected_style()
            } else {
                Style::new().fg(run_status_color(prompt.status))
            };
            ListItem::new(truncate_chars(&prompt.reviewer, 21)).style(style)
        })
        .collect();
    frame.render_widget(
        List::new(list_items).block(Block::default().borders(Borders::RIGHT)),
        split[0],
    );

    let active = &prompts[selected];
    let mut lines = vec![Line::from(Span::styled(
        sanitize_terminal_text(&active.reviewer),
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
    for line in active.prompt_md.lines() {
        lines.push(Line::from(sanitize_terminal_text(line)));
    }
    let total_lines = wrapped_line_count(&lines, split[1].width);
    let max_scroll = total_lines.saturating_sub(split[1].height as usize);
    let scroll_y = scroll.min(max_scroll).min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        split[1],
    );
}

fn render_search(frame: &mut Frame<'_>, area: Rect, query: &str) {
    let inner = modal_frame(frame, area, 56, 26, "Filter Reviews");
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

fn render_design_doc(frame: &mut Frame<'_>, area: Rect, state: &AppState, scroll: usize) {
    let inner = modal_frame(frame, area, 84, 80, "Design Doc");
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
    let lines: Vec<Line<'_>> = body
        .lines()
        .map(|l| Line::from(sanitize_terminal_text(l)))
        .collect();
    let total_lines = wrapped_line_count(&lines, inner.width);
    let max_scroll = total_lines.saturating_sub(inner.height as usize);
    let scroll_y = scroll.min(max_scroll).min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        inner,
    );
}

fn render_unsaved_drafts(frame: &mut Frame<'_>, area: Rect, action: PendingLeaveAction) {
    let target = match action {
        PendingLeaveAction::Quit => "quit",
        PendingLeaveAction::BackToInbox => "return to the inbox",
        PendingLeaveAction::DiscardComposer => "close this composer",
    };
    let inner = modal_frame(frame, area, 60, 32, "Unsaved Drafts");
    let lines = vec![
        Line::from(Span::styled(
            "You have unsaved draft text.",
            Style::new().fg(FG_WARNING).add_modifier(Modifier::BOLD),
        )),
        Line::from(format!("Discard draft and {target}?")),
        Line::default(),
        Line::from(Span::styled(
            "[d / Enter: Discard]   [Esc: Keep Editing]",
            muted_style(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_submit_fix_plan(
    frame: &mut Frame<'_>,
    area: Rect,
    queued_count: usize,
    use_queued: bool,
) {
    let inner = modal_frame(frame, area, 62, 36, "Submit Fix Plan");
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
    compare: bool,
    selected_index: usize,
) {
    let title = if compare {
        "Compare Revision"
    } else {
        "Select Revision"
    };
    let inner = modal_frame(frame, area, 62, 54, title);
    let revisions = state
        .detail
        .as_ref()
        .and_then(|d| d.detail.as_ref())
        .map(|d| d.revisions.as_slice())
        .unwrap_or(&[]);

    let mut entries = Vec::new();
    if compare {
        entries.push("Base (no compare)".to_string());
    }
    for rev in revisions {
        entries.push(format!(
            "r{}  {}  {}",
            rev.revision,
            truncate_chars(&rev.head_sha, 8),
            truncate_chars(&rev.step_summary_md, 24)
        ));
    }
    if entries.is_empty() {
        frame.render_widget(
            Paragraph::new("No revisions available.").style(muted_style()),
            inner,
        );
        return;
    }

    let selected = selected_index.min(entries.len() - 1);
    let items: Vec<ListItem<'_>> = entries
        .into_iter()
        .enumerate()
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
