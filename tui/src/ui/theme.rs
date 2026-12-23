use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::pb;

pub const BG_SURFACE: Color = Color::Rgb(20, 23, 29);
pub const BG_PANEL: Color = Color::Rgb(28, 32, 40);
pub const BG_SELECTED: Color = Color::Rgb(42, 54, 72);
pub const BG_ADDED: Color = Color::Rgb(20, 48, 32);
pub const BG_ADDED_EMPH: Color = Color::Rgb(34, 88, 52);
pub const BG_DELETED: Color = Color::Rgb(58, 24, 28);
pub const BG_DELETED_EMPH: Color = Color::Rgb(104, 38, 44);
pub const BG_FINDING_TINT: Color = Color::Rgb(58, 48, 20);
pub const BG_COMMENT_CARD: Color = Color::Rgb(32, 39, 51);
pub const FG_TEXT: Color = Color::Rgb(226, 232, 240);
pub const FG_MUTED: Color = Color::Rgb(140, 152, 170);
pub const FG_ACCENT: Color = Color::Rgb(96, 175, 255);
pub const FG_SUCCESS: Color = Color::Rgb(86, 211, 128);
pub const FG_WARNING: Color = Color::Rgb(245, 194, 78);
pub const FG_ERROR: Color = Color::Rgb(248, 113, 113);
pub const FG_PURPLE: Color = Color::Rgb(192, 132, 252);
pub const FG_BORDER: Color = Color::Rgb(68, 76, 92);

/// Returns the default surface style.
pub const fn base_style() -> Style {
    Style::new().fg(FG_TEXT).bg(BG_SURFACE)
}

/// Returns the muted secondary text style.
pub const fn muted_style() -> Style {
    Style::new().fg(FG_MUTED)
}

/// Returns the default border style.
pub const fn border_style() -> Style {
    Style::new().fg(FG_BORDER)
}

/// Returns the focused border style.
pub const fn focused_border_style() -> Style {
    Style::new().fg(FG_ACCENT).add_modifier(Modifier::BOLD)
}

/// Returns the selected row highlight style.
pub const fn selected_style() -> Style {
    Style::new()
        .fg(FG_TEXT)
        .bg(BG_SELECTED)
        .add_modifier(Modifier::BOLD)
}

/// Formats a compact styled badge span.
pub fn badge_span<'a>(label: &'a str, fg: Color) -> Span<'a> {
    Span::styled(label, Style::new().fg(fg).add_modifier(Modifier::BOLD))
}

/// Truncates `input` to at most `max_chars` Unicode scalar values.
pub fn truncate_chars(input: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = input.chars().count();
    if count <= max_chars {
        return input.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = input.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Truncates `input` and flattens newlines to spaces for single-line labels.
pub fn single_line_excerpt(input: &str, max_chars: usize) -> String {
    let flat: String = input
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    truncate_chars(flat.trim(), max_chars)
}

/// Returns a short display label and color for a review status.
pub const fn review_status_badge(status: pb::ReviewStatus) -> (&'static str, Color) {
    match status {
        pb::ReviewStatus::Open => ("OPEN", FG_ACCENT),
        pb::ReviewStatus::ChangesRequested => ("CHNG", FG_WARNING),
        pb::ReviewStatus::Approved => ("APPR", FG_SUCCESS),
        pb::ReviewStatus::Archived => ("ARCH", FG_MUTED),
        pb::ReviewStatus::Draft => ("DRFT", FG_PURPLE),
        pb::ReviewStatus::Unspecified => ("UNKN", FG_MUTED),
    }
}

/// Returns a short display label and color for an audit status.
pub const fn audit_status_badge(status: pb::AuditStatus) -> (&'static str, Color) {
    match status {
        pb::AuditStatus::Queued => ("QUEUED", FG_WARNING),
        pb::AuditStatus::Reviewing => ("REVIEW", FG_ACCENT),
        pb::AuditStatus::AwaitingTriage => ("TRIAGE", FG_ACCENT),
        pb::AuditStatus::RebuttalRunning => ("REBUT", FG_PURPLE),
        pb::AuditStatus::AwaitingHuman => ("HUMAN", FG_WARNING),
        pb::AuditStatus::FixesApproved => ("FIXING", FG_PURPLE),
        pb::AuditStatus::Completed => ("DONE", FG_SUCCESS),
        pb::AuditStatus::Failed => ("FAILED", FG_ERROR),
        pb::AuditStatus::Cancelled => ("CANCEL", FG_MUTED),
        pb::AuditStatus::Unspecified => ("NONE", FG_MUTED),
    }
}

/// Returns a static glyph and color for an audit run status.
pub const fn run_status_color(status: pb::AuditRunStatus) -> Color {
    match status {
        pb::AuditRunStatus::Running => FG_ACCENT,
        pb::AuditRunStatus::Completed => FG_SUCCESS,
        pb::AuditRunStatus::Failed => FG_ERROR,
        pb::AuditRunStatus::Skipped => FG_MUTED,
        pb::AuditRunStatus::Queued => FG_WARNING,
        pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => FG_MUTED,
    }
}

/// Returns a short display label and color for a finding severity.
pub const fn severity_badge(severity: pb::FindingSeverity) -> (&'static str, Color) {
    match severity {
        pb::FindingSeverity::Critical => ("CRIT", FG_ERROR),
        pb::FindingSeverity::High => ("HIGH", FG_WARNING),
        pb::FindingSeverity::Medium => ("MED", FG_ACCENT),
        pb::FindingSeverity::Low => ("LOW", FG_MUTED),
        pb::FindingSeverity::Unspecified => ("INFO", FG_MUTED),
    }
}

/// Returns a short display label and color for a finding triage status.
pub const fn triage_badge(status: pb::FindingTriageStatus) -> (&'static str, Color) {
    match status {
        pb::FindingTriageStatus::Confirmed => ("CONF", FG_SUCCESS),
        pb::FindingTriageStatus::Disputed => ("DISP", FG_WARNING),
        pb::FindingTriageStatus::Dismissed => ("DISM", FG_MUTED),
        pb::FindingTriageStatus::Pending | pb::FindingTriageStatus::Unspecified => {
            ("PEND", FG_ACCENT)
        }
    }
}

/// Returns a short display label and color for a human fix-queue decision.
pub const fn decision_badge(decision: pb::FindingFixDecision) -> (&'static str, Color) {
    match decision {
        pb::FindingFixDecision::Approved => ("FIX", FG_SUCCESS),
        pb::FindingFixDecision::Rejected => ("SKIP", FG_MUTED),
        pb::FindingFixDecision::Pending | pb::FindingFixDecision::Unspecified => {
            ("PEND", FG_WARNING)
        }
    }
}

/// Returns a short display label and color for a comment status.
pub const fn comment_status_badge(status: pb::CommentStatus) -> (&'static str, Color) {
    match status {
        pb::CommentStatus::Open => ("OPEN", FG_WARNING),
        pb::CommentStatus::Addressed => ("ADDR", FG_ACCENT),
        pb::CommentStatus::Resolved => ("DONE", FG_SUCCESS),
        pb::CommentStatus::Unspecified => ("UNKN", FG_MUTED),
    }
}

/// Returns a single-letter label and color for a file change type.
pub const fn file_change_badge(change_type: pb::FileChangeType) -> (&'static str, Color) {
    match change_type {
        pb::FileChangeType::Added => ("A", FG_SUCCESS),
        pb::FileChangeType::Deleted => ("D", FG_ERROR),
        pb::FileChangeType::Renamed => ("R", FG_PURPLE),
        pb::FileChangeType::Context => ("C", FG_MUTED),
        pb::FileChangeType::Modified | pb::FileChangeType::Unspecified => ("M", FG_WARNING),
    }
}

/// Returns a centered sub-rectangle clamped safely inside `area`.
pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let clamped_x = percent_x.clamp(20, 100);
    let clamped_y = percent_y.clamp(20, 100);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - clamped_y) / 2),
            Constraint::Percentage(clamped_y),
            Constraint::Percentage(100 - clamped_y - (100 - clamped_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - clamped_x) / 2),
            Constraint::Percentage(clamped_x),
            Constraint::Percentage(100 - clamped_x - (100 - clamped_x) / 2),
        ])
        .split(vertical[1])[1]
}
