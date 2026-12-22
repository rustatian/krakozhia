use gpui::Hsla;

use crate::api::{ReviewCommentThread, ReviewDetail, ReviewSummary, is_blocking_audit_status};
use crate::pb;
use crate::theme::{ThemePalette, ToneStyle};

const FOCUSED_MODE_FILE_THRESHOLD: usize = 12;

/// Styled badge label and OpenCode color trio for review and knowledge status badges.
#[derive(Debug, Clone, Copy)]
pub struct BadgeColors {
    pub label: &'static str,
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

impl From<BadgeColors> for ToneStyle {
    fn from(badge: BadgeColors) -> Self {
        Self {
            bg: badge.bg,
            border: badge.border,
            fg: badge.fg,
        }
    }
}

/// Returns badge label and OpenCode colors for a `ReviewStatus`.
pub fn review_status_style(status: pb::ReviewStatus, palette: ThemePalette) -> BadgeColors {
    match status {
        pb::ReviewStatus::Approved => BadgeColors {
            label: "approved",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::ReviewStatus::ChangesRequested => BadgeColors {
            label: "changes_requested",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::ReviewStatus::Archived => BadgeColors {
            label: "archived",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
        pb::ReviewStatus::Draft => BadgeColors {
            label: "draft",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::ReviewStatus::Open | pb::ReviewStatus::Unspecified => BadgeColors {
            label: "open",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
    }
}

/// Returns compact badge label and colors for a `FileChangeType`.
pub fn file_change_style(change_type: pb::FileChangeType, palette: ThemePalette) -> BadgeColors {
    match change_type {
        pb::FileChangeType::Added => BadgeColors {
            label: "A",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::FileChangeType::Deleted => BadgeColors {
            label: "D",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::FileChangeType::Renamed => BadgeColors {
            label: "R",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::FileChangeType::Context => BadgeColors {
            label: "C",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
        pb::FileChangeType::Modified | pb::FileChangeType::Unspecified => BadgeColors {
            label: "M",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
    }
}

/// Returns a lowercase label for an `AuditStatus`.
pub fn audit_status_label(status: pb::AuditStatus) -> &'static str {
    match status {
        pb::AuditStatus::Queued => "queued",
        pb::AuditStatus::Reviewing => "reviewing",
        pb::AuditStatus::AwaitingTriage => "awaiting_triage",
        pb::AuditStatus::RebuttalRunning => "rebuttal_running",
        pb::AuditStatus::AwaitingHuman => "awaiting_human",
        pb::AuditStatus::FixesApproved => "fixes_approved",
        pb::AuditStatus::Completed => "completed",
        pb::AuditStatus::Failed => "failed",
        pb::AuditStatus::Cancelled => "cancelled",
        pb::AuditStatus::Unspecified => "unknown",
    }
}

/// Returns badge label and OpenCode colors for an `AuditStatus`.
pub fn audit_status_style(status: pb::AuditStatus, palette: ThemePalette) -> BadgeColors {
    let label = audit_status_label(status);
    match status {
        pb::AuditStatus::Queued => BadgeColors {
            label,
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::AuditStatus::Reviewing => BadgeColors {
            label,
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::AuditStatus::AwaitingTriage => BadgeColors {
            label,
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::AuditStatus::RebuttalRunning => BadgeColors {
            label,
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::AuditStatus::AwaitingHuman => BadgeColors {
            label,
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::AuditStatus::FixesApproved => BadgeColors {
            label,
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::AuditStatus::Completed => BadgeColors {
            label,
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::AuditStatus::Failed => BadgeColors {
            label,
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::AuditStatus::Cancelled => BadgeColors {
            label,
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
        pb::AuditStatus::Unspecified => BadgeColors {
            label,
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

/// Returns badge label and OpenCode colors for an `AuditRunStatus`.
pub fn audit_run_status_style(status: pb::AuditRunStatus, palette: ThemePalette) -> BadgeColors {
    match status {
        pb::AuditRunStatus::Queued => BadgeColors {
            label: "queued",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::AuditRunStatus::Running => BadgeColors {
            label: "running",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::AuditRunStatus::Completed => BadgeColors {
            label: "completed",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::AuditRunStatus::Failed => BadgeColors {
            label: "failed",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::AuditRunStatus::Skipped => BadgeColors {
            label: "skipped",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
        pb::AuditRunStatus::Cancelled | pb::AuditRunStatus::Unspecified => BadgeColors {
            label: "cancelled",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
    }
}

/// Shortens Review Graph node keys for compact badges (`codex:full` -> `codex`, `agy:<lens>` -> `<lens>`).
pub(super) fn short_node_badge_label(node_key: &str) -> &str {
    let key = node_key.trim();
    match key {
        "codex:full" => "codex",
        "agy:general" => "agy",
        _ => key.strip_prefix("agy:").unwrap_or(key),
    }
}

/// Formats elapsed run duration from Unix seconds without producing negative values or overflow.
pub(super) fn format_elapsed_duration(
    started_at: Option<i64>,
    finished_at: Option<i64>,
    status: pb::AuditRunStatus,
    now: i64,
) -> Option<String> {
    let start = started_at?;
    let end = if status == pb::AuditRunStatus::Running {
        now
    } else if let Some(fin) = finished_at {
        fin
    } else {
        start
    };
    let secs = end.saturating_sub(start).max(0);
    if secs == 0 {
        return Some(if status == pb::AuditRunStatus::Running {
            "0s".to_string()
        } else {
            "<1s".to_string()
        });
    }
    if secs < 60 {
        return Some(format!("{secs}s"));
    }
    if secs < 3600 {
        return Some(format!("{}m {:02}s", secs / 60, secs % 60));
    }
    Some(format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60))
}

/// Returns badge label and OpenCode colors for a `FindingSeverity`.
pub fn finding_severity_style(severity: pb::FindingSeverity, palette: ThemePalette) -> BadgeColors {
    match severity {
        pb::FindingSeverity::Critical => BadgeColors {
            label: "critical",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::FindingSeverity::High => BadgeColors {
            label: "high",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.orange,
        },
        pb::FindingSeverity::Medium => BadgeColors {
            label: "medium",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::FindingSeverity::Low | pb::FindingSeverity::Unspecified => BadgeColors {
            label: "low",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
    }
}

/// Returns a readable lowercase category label for a `FindingCategory`.
pub fn finding_category_label(category: pb::FindingCategory) -> &'static str {
    match category {
        pb::FindingCategory::Bug => "bug",
        pb::FindingCategory::Security => "security",
        pb::FindingCategory::Concurrency => "concurrency",
        pb::FindingCategory::DataLoss => "data_loss",
        pb::FindingCategory::Standards => "standards",
        pb::FindingCategory::Spec => "spec",
        pb::FindingCategory::Test => "test",
        pb::FindingCategory::Performance => "performance",
        pb::FindingCategory::Simplification => "simplification",
        pb::FindingCategory::DeadTest => "dead_test",
        pb::FindingCategory::Other | pb::FindingCategory::Unspecified => "other",
    }
}

/// Returns badge label and OpenCode colors for a `FindingTriageStatus`.
pub fn finding_triage_style(status: pb::FindingTriageStatus, palette: ThemePalette) -> BadgeColors {
    match status {
        pb::FindingTriageStatus::Confirmed => BadgeColors {
            label: "confirmed",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::FindingTriageStatus::Disputed => BadgeColors {
            label: "disputed",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::FindingTriageStatus::Dismissed => BadgeColors {
            label: "dismissed",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
        pb::FindingTriageStatus::Pending | pb::FindingTriageStatus::Unspecified => BadgeColors {
            label: "pending",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
    }
}

/// Returns badge label and OpenCode colors for a `FindingStance`.
pub fn finding_stance_style(stance: pb::FindingStance, palette: ThemePalette) -> BadgeColors {
    match stance {
        pb::FindingStance::Challenge => BadgeColors {
            label: "challenge",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::FindingStance::Question => BadgeColors {
            label: "question",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::FindingStance::Maintained => BadgeColors {
            label: "maintained",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::FindingStance::Revised => BadgeColors {
            label: "revised",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::FindingStance::Withdrawn => BadgeColors {
            label: "withdrawn",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
        pb::FindingStance::Failed => BadgeColors {
            label: "failed",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::FindingStance::Unspecified => BadgeColors {
            label: "note",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

/// Returns badge label and OpenCode colors for a `CommentStatus`.
pub fn comment_status_style(status: pb::CommentStatus, palette: ThemePalette) -> BadgeColors {
    match status {
        pb::CommentStatus::Resolved => BadgeColors {
            label: "resolved",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::CommentStatus::Addressed => BadgeColors {
            label: "addressed",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::CommentStatus::Open | pb::CommentStatus::Unspecified => BadgeColors {
            label: "open",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
    }
}

/// Counts open root comment threads on a review detail payload.
pub fn open_comment_count(threads: &[ReviewCommentThread]) -> usize {
    threads
        .iter()
        .filter(|thread| thread.root.status == pb::CommentStatus::Open)
        .count()
}

/// Returns the blocking reason when the review Approve button must stay disabled.
pub fn approve_disabled_reason(detail: &ReviewDetail) -> Option<&'static str> {
    let max_revision = detail
        .revisions
        .iter()
        .map(|rev| rev.revision)
        .max()
        .unwrap_or(detail.review.current_revision);
    if detail.revision.revision > 0 && max_revision > detail.revision.revision {
        return Some("Switch to the latest revision before approving.");
    }
    if detail.revision.status == pb::RevisionStatus::Draft {
        return Some("Cannot approve a draft revision before it is ready.");
    }
    if detail.review.status == pb::ReviewStatus::Archived {
        return Some("Reopen this archived review before approving.");
    }
    if open_comment_count(&detail.comments) > 0 {
        return Some("Resolve all open comments before approving.");
    }
    if detail
        .latest_audit
        .as_ref()
        .is_some_and(|audit| is_blocking_audit_status(audit.audit.status))
    {
        return Some("Wait for or cancel the running audit before approving.");
    }
    None
}

/// Returns true when the inline Approve action can appear on an inbox row.
pub fn can_approve_summary(summary: &ReviewSummary) -> bool {
    !matches!(
        summary.review.status,
        pb::ReviewStatus::Approved | pb::ReviewStatus::Archived
    ) && summary.open_comment_count == 0
        && summary.latest_revision_status != pb::RevisionStatus::Draft
        && !summary
            .audit_summary
            .as_ref()
            .is_some_and(|audit| is_blocking_audit_status(audit.status))
}

/// Returns true when the Changes tab should auto-default to single-file Focused mode.
pub fn should_default_focused_mode(file_count: usize) -> bool {
    file_count > FOCUSED_MODE_FILE_THRESHOLD
}

/// Returns the current UNIX epoch timestamp in whole seconds.
pub fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Builds a deterministic macOS notification tag encoding the target review ID.
pub fn review_notification_tag(review_id: &str, event_kind: &str) -> String {
    format!("review:{review_id}:{event_kind}")
}

/// Extracts the review ID from a notification tag built by `review_notification_tag`.
pub fn parse_review_notification_tag(tag: &str) -> Option<&str> {
    let rest = tag.strip_prefix("review:")?;
    let (review_id, event_kind) = rest.rsplit_once(':')?;
    if review_id.is_empty() || event_kind.is_empty() {
        return None;
    }
    Some(review_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{
        ReviewAudit, ReviewAuditDetail, ReviewAuditSummary, ReviewComment, ReviewInfo,
        ReviewRevision, ReviewRevisionInfo,
    };

    #[test]
    fn can_approve_summary_and_focused_threshold_table() {
        struct InboxCase {
            name: &'static str,
            status: pb::ReviewStatus,
            open_comments: i32,
            rev_status: pb::RevisionStatus,
            audit_status: Option<pb::AuditStatus>,
            expected: bool,
        }

        let cases = [
            InboxCase {
                name: "open ready review with no blockers can approve",
                status: pb::ReviewStatus::Open,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: Some(pb::AuditStatus::Completed),
                expected: true,
            },
            InboxCase {
                name: "already approved hides approve button",
                status: pb::ReviewStatus::Approved,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: false,
            },
            InboxCase {
                name: "open comments block approve",
                status: pb::ReviewStatus::Open,
                open_comments: 2,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: None,
                expected: false,
            },
            InboxCase {
                name: "draft latest revision blocks approve",
                status: pb::ReviewStatus::Open,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Draft,
                audit_status: None,
                expected: false,
            },
            InboxCase {
                name: "blocking audit blocks approve",
                status: pb::ReviewStatus::ChangesRequested,
                open_comments: 0,
                rev_status: pb::RevisionStatus::Ready,
                audit_status: Some(pb::AuditStatus::Reviewing),
                expected: false,
            },
        ];

        for case in cases {
            let summary = ReviewSummary {
                review: ReviewInfo {
                    status: case.status,
                    ..Default::default()
                },
                open_comment_count: case.open_comments,
                latest_revision_status: case.rev_status,
                audit_summary: case.audit_status.map(|status| ReviewAuditSummary {
                    status,
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                can_approve_summary(&summary),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }

        assert!(!should_default_focused_mode(12));
        assert!(should_default_focused_mode(13));
    }

    #[test]
    fn approve_disabled_reason_precedence_and_notification_tag_table() {
        struct ApproveCase {
            name: &'static str,
            review_status: pb::ReviewStatus,
            rev_num: i32,
            rev_status: pb::RevisionStatus,
            open_comment: bool,
            audit_status: Option<pb::AuditStatus>,
            expected: Option<&'static str>,
        }

        let cases = [
            ApproveCase {
                name: "latest ready review with no blockers enables approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: Some(pb::AuditStatus::Completed),
                expected: None,
            },
            ApproveCase {
                name: "older revision blocks approve ahead of open comments",
                review_status: pb::ReviewStatus::Open,
                rev_num: 1,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: true,
                audit_status: None,
                expected: Some("Switch to the latest revision before approving."),
            },
            ApproveCase {
                name: "draft revision blocks approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Draft,
                open_comment: false,
                audit_status: None,
                expected: Some("Cannot approve a draft revision before it is ready."),
            },
            ApproveCase {
                name: "archived review requires reopen",
                review_status: pb::ReviewStatus::Archived,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: None,
                expected: Some("Reopen this archived review before approving."),
            },
            ApproveCase {
                name: "open comment blocks approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: true,
                audit_status: None,
                expected: Some("Resolve all open comments before approving."),
            },
            ApproveCase {
                name: "blocking audit blocks approve",
                review_status: pb::ReviewStatus::Open,
                rev_num: 2,
                rev_status: pb::RevisionStatus::Ready,
                open_comment: false,
                audit_status: Some(pb::AuditStatus::AwaitingTriage),
                expected: Some("Wait for or cancel the running audit before approving."),
            },
        ];

        for case in cases {
            let detail = ReviewDetail {
                review: ReviewInfo {
                    status: case.review_status,
                    current_revision: 2,
                    ..Default::default()
                },
                revisions: vec![
                    ReviewRevisionInfo {
                        revision: 1,
                        status: pb::RevisionStatus::Ready,
                        ..Default::default()
                    },
                    ReviewRevisionInfo {
                        revision: 2,
                        status: pb::RevisionStatus::Ready,
                        ..Default::default()
                    },
                ],
                revision: ReviewRevision {
                    revision: case.rev_num,
                    status: case.rev_status,
                    ..Default::default()
                },
                comments: if case.open_comment {
                    vec![ReviewCommentThread {
                        root: ReviewComment {
                            status: pb::CommentStatus::Open,
                            ..Default::default()
                        },
                        ..Default::default()
                    }]
                } else {
                    Vec::new()
                },
                latest_audit: case.audit_status.map(|status| ReviewAuditDetail {
                    audit: ReviewAudit {
                        status,
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            };
            assert_eq!(
                approve_disabled_reason(&detail),
                case.expected,
                "case '{}' mismatch",
                case.name
            );
        }

        let tag = review_notification_tag("rev-123", "audit");
        assert_eq!(parse_review_notification_tag(&tag), Some("rev-123"));
        assert_eq!(parse_review_notification_tag("other:rev-123:audit"), None);
        assert_eq!(parse_review_notification_tag("review::audit"), None);
        assert_eq!(parse_review_notification_tag("review:rev-123:"), None);
    }

    #[test]
    fn badge_colors_converts_losslessly_into_tone_style() {
        for mode in [
            gpui_component::ThemeMode::Dark,
            gpui_component::ThemeMode::Light,
        ] {
            let palette = ThemePalette::for_mode(mode);
            let badge = review_status_style(pb::ReviewStatus::Approved, palette);
            let tone: ToneStyle = badge.into();
            assert_eq!(tone.bg, badge.bg);
            assert_eq!(tone.border, badge.border);
            assert_eq!(tone.fg, badge.fg);
        }
    }

    #[test]
    fn short_node_badge_label_table() {
        struct Case {
            name: &'static str,
            input: &'static str,
            expected: &'static str,
        }

        let cases = [
            Case {
                name: "codex full shortened",
                input: "codex:full",
                expected: "codex",
            },
            Case {
                name: "agy general shortened",
                input: "agy:general",
                expected: "agy",
            },
            Case {
                name: "specialist prefix stripped",
                input: " agy:correctness-security ",
                expected: "correctness-security",
            },
            Case {
                name: "bare agy prefix yields empty",
                input: "agy:",
                expected: "",
            },
            Case {
                name: "whitespace yields empty",
                input: "   ",
                expected: "",
            },
            Case {
                name: "non-prefixed key kept",
                input: "planner",
                expected: "planner",
            },
        ];

        for case in cases {
            assert_eq!(
                short_node_badge_label(case.input),
                case.expected,
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn format_elapsed_duration_boundary_table() {
        struct Case {
            name: &'static str,
            started_at: Option<i64>,
            finished_at: Option<i64>,
            status: pb::AuditRunStatus,
            now: i64,
            expected: Option<&'static str>,
        }

        let cases = [
            Case {
                name: "missing start returns none",
                started_at: None,
                finished_at: Some(100),
                status: pb::AuditRunStatus::Completed,
                now: 200,
                expected: None,
            },
            Case {
                name: "zero completed shows under one second",
                started_at: Some(100),
                finished_at: Some(100),
                status: pb::AuditRunStatus::Completed,
                now: 200,
                expected: Some("<1s"),
            },
            Case {
                name: "zero running shows 0s",
                started_at: Some(100),
                finished_at: None,
                status: pb::AuditRunStatus::Running,
                now: 100,
                expected: Some("0s"),
            },
            Case {
                name: "running ignores stale prior finished_at during resynthesis",
                started_at: Some(100),
                finished_at: Some(120),
                status: pb::AuditRunStatus::Running,
                now: 175,
                expected: Some("1m 15s"),
            },
            Case {
                name: "running with clock before start clamps to 0s",
                started_at: Some(200),
                finished_at: None,
                status: pb::AuditRunStatus::Running,
                now: 150,
                expected: Some("0s"),
            },
            Case {
                name: "non-running without finished_at uses start",
                started_at: Some(100),
                finished_at: None,
                status: pb::AuditRunStatus::Failed,
                now: 300,
                expected: Some("<1s"),
            },
            Case {
                name: "59s stays seconds",
                started_at: Some(100),
                finished_at: Some(159),
                status: pb::AuditRunStatus::Completed,
                now: 200,
                expected: Some("59s"),
            },
            Case {
                name: "60s rolls to minutes",
                started_at: Some(100),
                finished_at: Some(160),
                status: pb::AuditRunStatus::Completed,
                now: 200,
                expected: Some("1m 00s"),
            },
            Case {
                name: "3599s stays minutes",
                started_at: Some(0),
                finished_at: Some(3599),
                status: pb::AuditRunStatus::Completed,
                now: 4000,
                expected: Some("59m 59s"),
            },
            Case {
                name: "3600s rolls to hours",
                started_at: Some(0),
                finished_at: Some(3600),
                status: pb::AuditRunStatus::Completed,
                now: 4000,
                expected: Some("1h 00m"),
            },
            Case {
                name: "negative unix timestamps compute positive span",
                started_at: Some(-100),
                finished_at: Some(-55),
                status: pb::AuditRunStatus::Completed,
                now: 0,
                expected: Some("45s"),
            },
            Case {
                name: "i64 min start and positive end saturate without panic",
                started_at: Some(i64::MIN),
                finished_at: Some(1),
                status: pb::AuditRunStatus::Completed,
                now: 1,
                expected: Some("2562047788015215h 30m"),
            },
            Case {
                name: "i64 max start and min end clamp cleanly",
                started_at: Some(i64::MAX),
                finished_at: Some(i64::MIN),
                status: pb::AuditRunStatus::Failed,
                now: 0,
                expected: Some("<1s"),
            },
        ];

        for case in cases {
            assert_eq!(
                format_elapsed_duration(case.started_at, case.finished_at, case.status, case.now)
                    .as_deref(),
                case.expected,
                "{}",
                case.name
            );
        }
    }
}
