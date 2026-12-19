pub mod detail;
pub mod discussion;
pub mod header;
pub mod inbox;
pub mod overview;
pub mod step;
pub mod visuals;
#[cfg(test)]
mod workbench_tests;

pub use detail::TutorialDetailView;
pub use inbox::{TutorialStatusFilter, TutorialsInboxEvent, TutorialsInboxView};

use gpui_component::diff::DiffSide;

use crate::pb;
use crate::theme::{GruvboxPalette, ToneStyle};

use super::review::badges::BadgeColors;

/// Active left-rail selection inside `TutorialDetailView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TutorialSelection {
    #[default]
    Overview,
    Step(i32),
}

/// Active code display mode inside a tutorial step view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TutorialCodeMode {
    #[default]
    Guided,
    Diff,
    Full,
}

impl TutorialCodeMode {
    pub const ALL: [Self; 3] = [Self::Guided, Self::Diff, Self::Full];

    /// Short human-readable label for toolbars and status bar metrics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Guided => "Guided",
            Self::Diff => "Diff",
            Self::Full => "Full files",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }
}

/// Contextual tutorial progress and mode metrics for the bottom workspace `StatusBar`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorialBarMetrics {
    pub project: String,
    pub step_label: String,
    pub completed_steps: usize,
    pub total_steps: usize,
    pub mode_label: &'static str,
    pub build_mode: bool,
}

/// Events emitted from `TutorialDetailView` up to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TutorialDetailEvent {
    OpenReview {
        id: String,
        file_path: Option<String>,
        line: Option<i32>,
    },
    Deleted,
}

/// Builds a deterministic macOS notification tag encoding the target tutorial ID.
pub fn tutorial_notification_tag(tutorial_id: &str, event_kind: &str) -> String {
    format!("tutorial:{tutorial_id}:{event_kind}")
}

/// Extracts the tutorial ID from a notification tag built by `tutorial_notification_tag`.
pub fn parse_tutorial_notification_tag(tag: &str) -> Option<&str> {
    let rest = tag.strip_prefix("tutorial:")?;
    let (tutorial_id, event_kind) = rest.rsplit_once(':')?;
    if tutorial_id.is_empty() || event_kind.is_empty() {
        return None;
    }
    Some(tutorial_id)
}

/// Shortens a git SHA to 7 characters for rail and header pills.
pub fn format_short_sha(sha: &str) -> String {
    sha.trim().chars().take(7).collect()
}

/// Maps tutorial comment side to `gpui_component::diff::DiffSide`.
pub fn tutorial_comment_side_to_diff(side: pb::CommentSide) -> DiffSide {
    match side {
        pb::CommentSide::Before => DiffSide::Original,
        _ => DiffSide::Modified,
    }
}

/// Returns human-readable author label for tutorial comments.
pub fn comment_author_label(author: pb::CommentAuthor) -> &'static str {
    match author {
        pb::CommentAuthor::Agent => "Agent",
        pb::CommentAuthor::Human | pb::CommentAuthor::Unspecified => "Human",
    }
}

/// Maps free-form semantic tone strings (`amber`, `blue`, `green`, etc.) to Gruvbox diagram tones.
pub fn semantic_tone_style(tone: &str, palette: GruvboxPalette) -> ToneStyle {
    match tone.trim().to_ascii_lowercase().as_str() {
        "cream" => palette.diagram_cream,
        "yellow" | "amber" | "warn" => palette.diagram_yellow,
        "green" | "ok" => palette.diagram_green,
        "aqua" | "blue" | "info" => palette.diagram_aqua,
        "orange" | "red" | "danger" => palette.diagram_orange,
        "purple" | "ai" => palette.diagram_purple,
        _ => palette.diagram_neutral,
    }
}

/// Returns compact badge label and Gruvbox colors for a `TutorialStatus`.
pub fn tutorial_status_style(status: pb::TutorialStatus, palette: GruvboxPalette) -> BadgeColors {
    match status {
        pb::TutorialStatus::Ready => BadgeColors {
            label: "ready",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::TutorialStatus::Generating => BadgeColors {
            label: "generating",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::TutorialStatus::Requested | pb::TutorialStatus::Unspecified => BadgeColors {
            label: "requested",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::TutorialStatus::Failed => BadgeColors {
            label: "failed",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::TutorialStatus::Cancelled => BadgeColors {
            label: "cancelled",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

/// Returns compact badge label and Gruvbox colors for a `TutorialNoteCategory`.
pub fn note_category_style(
    category: pb::TutorialNoteCategory,
    palette: GruvboxPalette,
) -> BadgeColors {
    match category {
        pb::TutorialNoteCategory::Why | pb::TutorialNoteCategory::Unspecified => BadgeColors {
            label: "WHY",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::TutorialNoteCategory::Invariant => BadgeColors {
            label: "INVARIANT",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::TutorialNoteCategory::Gotcha => BadgeColors {
            label: "GOTCHA",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::TutorialNoteCategory::SkipRisk => BadgeColors {
            label: "SKIP RISK",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
    }
}

/// Returns compact badge label and Gruvbox colors for a `TutorialCalloutKind`.
pub fn callout_kind_style(kind: pb::TutorialCalloutKind, palette: GruvboxPalette) -> BadgeColors {
    match kind {
        pb::TutorialCalloutKind::BreaksIfSkipped => BadgeColors {
            label: "BREAKS IF SKIPPED",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::TutorialCalloutKind::Invariant => BadgeColors {
            label: "INVARIANT",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::TutorialCalloutKind::Gotcha => BadgeColors {
            label: "GOTCHA",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::TutorialCalloutKind::Tip | pb::TutorialCalloutKind::Unspecified => BadgeColors {
            label: "TIP",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
    }
}

/// Returns compact label and Gruvbox colors for live tutorial worker presence.
pub fn worker_presence_style(
    status: pb::WorkerPresenceStatus,
    palette: GruvboxPalette,
) -> BadgeColors {
    match status {
        pb::WorkerPresenceStatus::Online => BadgeColors {
            label: "Worker online",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::WorkerPresenceStatus::Replying => BadgeColors {
            label: "Worker replying",
            bg: palette.ai_bg,
            border: palette.ai_border,
            fg: palette.ai,
        },
        pb::WorkerPresenceStatus::Offline | pb::WorkerPresenceStatus::Unspecified => BadgeColors {
            label: "Worker offline",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

#[cfg(test)]
mod tests {
    use gpui_component::ThemeMode;

    use super::*;

    #[test]
    fn tutorial_notification_tag_and_badges_table() {
        struct TagCase<'a> {
            tag: &'a str,
            want: Option<&'a str>,
        }
        let tag_cases = [
            TagCase {
                tag: "tutorial:tut_123:ready",
                want: Some("tut_123"),
            },
            TagCase {
                tag: "tutorial:tut:with:colon:comment",
                want: Some("tut:with:colon"),
            },
            TagCase {
                tag: "review:rev_1:comment",
                want: None,
            },
            TagCase {
                tag: "tutorial::ready",
                want: None,
            },
            TagCase {
                tag: "tutorial:tut_123:",
                want: None,
            },
        ];
        for case in tag_cases {
            assert_eq!(parse_tutorial_notification_tag(case.tag), case.want);
        }
        assert_eq!(
            tutorial_notification_tag("tut_42", "comment"),
            "tutorial:tut_42:comment"
        );
        assert_eq!(format_short_sha("abcdef123456"), "abcdef1");

        let palette = GruvboxPalette::for_mode(ThemeMode::Dark);
        assert_eq!(
            tutorial_status_style(pb::TutorialStatus::Ready, palette).label,
            "ready"
        );
        assert_eq!(
            note_category_style(pb::TutorialNoteCategory::SkipRisk, palette).label,
            "SKIP RISK"
        );
        assert_eq!(
            callout_kind_style(pb::TutorialCalloutKind::BreaksIfSkipped, palette).label,
            "BREAKS IF SKIPPED"
        );
        assert_eq!(
            worker_presence_style(pb::WorkerPresenceStatus::Replying, palette).label,
            "Worker replying"
        );
        assert_eq!(
            semantic_tone_style("blue", palette).fg,
            palette.diagram_aqua.fg
        );
        assert_eq!(TutorialCodeMode::from_index(1), TutorialCodeMode::Diff);
        assert_eq!(TutorialCodeMode::Full.label(), "Full files");
    }
}
