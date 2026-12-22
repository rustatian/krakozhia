pub mod detail;
pub mod inbox;
#[cfg(test)]
mod tests;

pub use detail::{GitHubItemDetailEvent, GitHubItemDetailView};
pub use inbox::{GitHubItemStateFilter, GitHubTab, GitHubView, GitHubViewEvent};

use gpui::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::h_flex;
use gpui_kit_assets::IconName;

use crate::assets::{ICON_MICRO, lucide_icon};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::kit::Metrics;
use crate::ui::review::badges::BadgeColors;

/// Styled label, icon, and palette colors for a GitHub CI check rollup pill.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GitHubChecksBadge {
    pub label: String,
    pub icon: IconName,
    pub tone: ToneStyle,
}

/// Returns a display style for a GitHub item state (`open`, `draft`, `merged`, `closed`).
pub(crate) fn github_item_state_style(
    state: &str,
    is_draft: bool,
    palette: ThemePalette,
) -> BadgeColors {
    let normalized = state.trim().to_ascii_lowercase();
    if normalized == "merged" {
        return BadgeColors {
            label: "merged",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        };
    }
    if normalized == "closed" {
        return BadgeColors {
            label: "closed",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        };
    }
    if normalized == "draft" || is_draft {
        return BadgeColors {
            label: "draft",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        };
    }
    BadgeColors {
        label: "open",
        bg: palette.ok_bg,
        border: palette.ok_border,
        fg: palette.ok,
    }
}

/// Returns a leading status icon matching a GitHub item kind and state.
pub(crate) fn github_item_icon(kind: &str, state: &str, is_draft: bool) -> IconName {
    let kind_norm = kind.trim().to_ascii_lowercase();
    let state_norm = state.trim().to_ascii_lowercase();
    match (kind_norm.as_str(), state_norm.as_str()) {
        ("pr", "draft") => IconName::GitPullRequestDraft,
        ("pr", _) if is_draft => IconName::GitPullRequestDraft,
        ("pr", _) => IconName::GitPullRequest,
        ("issue", "closed") => IconName::CircleCheck,
        ("issue", _) => IconName::CircleAlert,
        _ => IconName::MessageSquare,
    }
}

/// Returns badge styling for a normalized PR review decision.
pub(crate) fn github_review_decision_style(
    decision: &str,
    palette: ThemePalette,
) -> Option<BadgeColors> {
    match decision.trim().to_ascii_lowercase().as_str() {
        "approved" => Some(BadgeColors {
            label: "approved",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        }),
        "changes_requested" => Some(BadgeColors {
            label: "changes requested",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        }),
        "review_required" => Some(BadgeColors {
            label: "review required",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        }),
        _ => None,
    }
}

/// Returns a CI check rollup badge with icon, counts, and tone when check state or counts exist.
pub(crate) fn github_checks_badge(
    checks_state: &str,
    passed: i32,
    failed: i32,
    pending: i32,
    palette: ThemePalette,
) -> Option<GitHubChecksBadge> {
    let normalized = checks_state.trim().to_ascii_lowercase();
    let total = passed.saturating_add(failed).saturating_add(pending);
    if normalized.is_empty() && total == 0 {
        return None;
    }
    let effective = if !normalized.is_empty() {
        normalized.as_str()
    } else if failed > 0 {
        "failure"
    } else if pending > 0 {
        "pending"
    } else {
        "success"
    };

    match effective {
        "success" => Some(GitHubChecksBadge {
            label: if total > 0 {
                format!("{passed}/{total} checks")
            } else {
                "checks passed".to_string()
            },
            icon: IconName::CircleCheck,
            tone: ToneStyle {
                bg: palette.ok_bg,
                border: palette.ok_border,
                fg: palette.ok,
            },
        }),
        "failure" | "error" | "timed_out" | "action_required" => Some(GitHubChecksBadge {
            label: if failed > 0 {
                format!("{failed} failed")
            } else {
                "checks failed".to_string()
            },
            icon: IconName::CircleX,
            tone: ToneStyle {
                bg: palette.danger_bg,
                border: palette.danger_border,
                fg: palette.danger,
            },
        }),
        "pending" | "in_progress" | "queued" => Some(GitHubChecksBadge {
            label: if pending > 0 {
                format!("{pending} pending")
            } else {
                "checks pending".to_string()
            },
            icon: IconName::Clock,
            tone: ToneStyle {
                bg: palette.warn_bg,
                border: palette.warn_border,
                fg: palette.warn,
            },
        }),
        other => Some(GitHubChecksBadge {
            label: other.to_string(),
            icon: IconName::Info,
            tone: ToneStyle {
                bg: palette.surface_2,
                border: palette.border,
                fg: palette.fg_muted,
            },
        }),
    }
}

/// Formats a compact branch chip label for pull requests.
pub(crate) fn format_pr_branch_label(head_ref: &str, base_ref: &str) -> Option<String> {
    let head = head_ref.trim();
    let base = base_ref.trim();
    if head.is_empty() && base.is_empty() {
        return None;
    }
    if head.is_empty() {
        return Some(base.to_string());
    }
    if base.is_empty() {
        return Some(head.to_string());
    }
    Some(format!("{head} -> {base}"))
}

/// Renders a compact CI check rollup pill with icon and status label.
pub(crate) fn render_checks_pill(badge: GitHubChecksBadge) -> AnyElement {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.))
        .px(px(6.))
        .py(px(2.))
        .rounded(px(Metrics::RADIUS_SM))
        .bg(badge.tone.bg)
        .border_1()
        .border_color(badge.tone.border)
        .child(lucide_icon(badge.icon, px(ICON_MICRO), badge.tone.fg))
        .child(
            div()
                .font_family(MONO_FONT)
                .text_size(px(Metrics::TYPE_META))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(badge.tone.fg)
                .whitespace_nowrap()
                .child(badge.label),
        )
        .into_any_element()
}

/// Renders a trailing external-link icon button that stops parent click propagation.
pub(crate) fn render_external_link_icon(
    id: impl Into<SharedString>,
    url: String,
    palette: ThemePalette,
) -> AnyElement {
    let id_shared: SharedString = id.into();
    let dbg_id = id_shared.clone();
    div()
        .id(id_shared)
        .debug_selector(move || dbg_id.to_string())
        .w(px(Metrics::ROW_BTN_H))
        .h(px(Metrics::ROW_BTN_H))
        .flex_shrink_0()
        .rounded(px(Metrics::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(palette.surface_3))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            cx.open_url(&url);
        })
        .child(lucide_icon(
            IconName::ExternalLink,
            px(ICON_MICRO),
            palette.fg_muted,
        ))
        .into_any_element()
}
