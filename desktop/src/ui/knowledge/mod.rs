pub mod document_view;
pub mod instructions_view;
pub mod jobs_view;
pub mod learnings_view;
pub mod note_view;
pub mod project_detail;
pub mod prompts_view;
pub mod resources_view;

pub use document_view::{DocumentView, DocumentViewEvent};
pub use instructions_view::{InstructionsMode, InstructionsView, can_edit_instructions};
pub use jobs_view::{JobStatusFilter, JobsStreamHealth, JobsView, JobsViewEvent};
pub use learnings_view::{
    LearningCategoryFilter, LearningStatusFilter, LearningsView, LearningsViewEvent,
    build_list_learnings_filter, toggle_merge_selection,
};
pub use note_view::{NoteView, NoteViewEvent};
pub use project_detail::{ProjectDetailEvent, ProjectDetailView, ProjectFilterTarget};
pub use prompts_view::{PromptsView, PromptsViewEvent};
pub use resources_view::{ResourcesView, ResourcesViewEvent, build_list_resources_filter};

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{KnowledgeRecordKind, RecordLinkItem, RelatedRecordItem, RelatedRecordsResult};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::AppRoute;
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::UrlHandler;
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::{BadgeColors, status_pill, tone_pill};
use crate::ui::review::valid_http_url;

/// Maximum number of learnings selectable for a single AI consolidation merge.
pub const MAX_MERGE_LEARNINGS: usize = 6;
/// Soft character limit displayed beside learning content editors.
pub const LEARNING_CONTENT_SOFT_LIMIT: usize = 600;
/// Canonical token representing project-agnostic (`general`) records in gRPC filters.
pub const GENERAL_PROJECT_TOKEN: &str = "general";

/// Shared project scope selector used by Learnings and Curated Resources filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ProjectScopeFilter {
    #[default]
    All,
    GeneralOnly,
    Project(String),
}

impl ProjectScopeFilter {
    /// Returns a concise display label for filter dropdown triggers.
    pub fn label(&self) -> String {
        match self {
            Self::All => "All projects".to_string(),
            Self::GeneralOnly => "General only".to_string(),
            Self::Project(p) => format!("Project: {p}"),
        }
    }
}

/// Shared language scope selector used by Learnings and Curated Resources filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LanguageScopeFilter {
    #[default]
    All,
    AgnosticOnly,
    Language(String),
}

impl LanguageScopeFilter {
    /// Returns a concise display label for filter dropdown triggers.
    pub fn label(&self) -> String {
        match self {
            Self::All => "All languages".to_string(),
            Self::AgnosticOnly => "Language-agnostic".to_string(),
            Self::Language(lang) => format!("Language: {lang}"),
        }
    }
}

pub(crate) struct ResolvedScopeFilter {
    pub project: String,
    pub include_general: bool,
    pub languages: Vec<String>,
    pub languages_none: bool,
    pub include_agnostic: bool,
}

pub(crate) fn resolve_scope_filter(
    project: &ProjectScopeFilter,
    language: &LanguageScopeFilter,
) -> ResolvedScopeFilter {
    struct ProjectFields {
        project: String,
        include_general: bool,
    }
    let proj_fields = match project {
        ProjectScopeFilter::All => ProjectFields {
            project: String::new(),
            include_general: true,
        },
        ProjectScopeFilter::GeneralOnly => ProjectFields {
            project: GENERAL_PROJECT_TOKEN.to_string(),
            include_general: false,
        },
        ProjectScopeFilter::Project(p) => ProjectFields {
            project: p.trim().to_string(),
            include_general: false,
        },
    };
    struct LangFields {
        languages: Vec<String>,
        languages_none: bool,
        include_agnostic: bool,
    }
    let lang_fields = match language {
        LanguageScopeFilter::All => LangFields {
            languages: Vec::new(),
            languages_none: false,
            include_agnostic: true,
        },
        LanguageScopeFilter::AgnosticOnly => LangFields {
            languages: Vec::new(),
            languages_none: true,
            include_agnostic: false,
        },
        LanguageScopeFilter::Language(lang) => {
            let trimmed = lang.trim().to_ascii_lowercase();
            LangFields {
                languages: if trimmed.is_empty() {
                    Vec::new()
                } else {
                    vec![trimmed]
                },
                languages_none: false,
                include_agnostic: false,
            }
        }
    };
    ResolvedScopeFilter {
        project: proj_fields.project,
        include_general: proj_fields.include_general,
        languages: lang_fields.languages,
        languages_none: lang_fields.languages_none,
        include_agnostic: lang_fields.include_agnostic,
    }
}

/// Target resolved when clicking a graph link or semantic neighbor in a knowledge detail view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelatedTarget {
    Route(AppRoute),
    ExternalUrl(String),
    None,
}

/// Resolves an internal navigation route for a `(kind, id)` record reference if supported.
pub fn route_for_record_link(kind: &KnowledgeRecordKind, id: &str) -> Option<AppRoute> {
    let trimmed = id.trim();
    match kind {
        KnowledgeRecordKind::Doc if !trimmed.is_empty() => {
            let base = trimmed.split('#').next().unwrap_or(trimmed).trim();
            (!base.is_empty()).then(|| AppRoute::Document {
                id: base.to_string(),
            })
        }
        KnowledgeRecordKind::Note if !trimmed.is_empty() => Some(AppRoute::Note {
            id: trimmed.to_string(),
        }),
        KnowledgeRecordKind::Review if !trimmed.is_empty() => Some(AppRoute::ReviewDetail {
            id: trimmed.to_string(),
        }),
        KnowledgeRecordKind::Tutorial if !trimmed.is_empty() => Some(AppRoute::TutorialDetail {
            id: trimmed.to_string(),
        }),
        KnowledgeRecordKind::Learning => Some(AppRoute::Learnings),
        KnowledgeRecordKind::Resource => Some(AppRoute::Resources),
        KnowledgeRecordKind::Doc
        | KnowledgeRecordKind::Note
        | KnowledgeRecordKind::Review
        | KnowledgeRecordKind::Tutorial
        | KnowledgeRecordKind::Github
        | KnowledgeRecordKind::Benchmark
        | KnowledgeRecordKind::Unspecified
        | KnowledgeRecordKind::Other(_) => None,
    }
}

/// Resolves an internal route or safe external URL for a `FindRelated` entry.
pub fn route_for_related_record(rec: &RelatedRecordItem) -> RelatedTarget {
    match &rec.kind {
        KnowledgeRecordKind::Github => {
            if let Some(safe) = valid_http_url(&rec.url) {
                return RelatedTarget::ExternalUrl(safe);
            }
        }
        kind => {
            if let Some(route) = route_for_record_link(kind, &rec.id) {
                return RelatedTarget::Route(route);
            }
        }
    }
    let project = rec.project.trim();
    if !project.is_empty() {
        RelatedTarget::Route(AppRoute::Project {
            name: project.to_string(),
        })
    } else {
        RelatedTarget::None
    }
}

/// Returns badge label and Gruvbox palette styling for a `LearningStatus`.
pub fn learning_status_style(status: pb::LearningStatus, palette: GruvboxPalette) -> BadgeColors {
    match status {
        pb::LearningStatus::Active => BadgeColors {
            label: "active",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::LearningStatus::Promoted => BadgeColors {
            label: "promoted",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::LearningStatus::Candidate => BadgeColors {
            label: "candidate",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
        pb::LearningStatus::Rejected => BadgeColors {
            label: "rejected",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::LearningStatus::Archived => BadgeColors {
            label: "archived",
            bg: palette.surface_2,
            border: palette.border_strong,
            fg: palette.fg_muted,
        },
        pb::LearningStatus::Unspecified => BadgeColors {
            label: "unknown",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

/// Returns canonical lowercase label for a `LearningCategory`.
pub fn learning_category_label(category: pb::LearningCategory) -> &'static str {
    match category {
        pb::LearningCategory::Style => "style",
        pb::LearningCategory::Discussion => "discussion",
        pb::LearningCategory::Workflow => "workflow",
        pb::LearningCategory::Engineering => "engineering",
        pb::LearningCategory::Communication => "communication",
        pb::LearningCategory::Unspecified => "general",
    }
}

/// Returns badge label and Gruvbox palette styling for an enrichment `JobStatus`.
pub fn job_status_style(status: pb::JobStatus, palette: GruvboxPalette) -> BadgeColors {
    match status {
        pb::JobStatus::Done => BadgeColors {
            label: "done",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::JobStatus::Running => BadgeColors {
            label: "running",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::JobStatus::Failed => BadgeColors {
            label: "failed",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::JobStatus::Pending | pb::JobStatus::Unspecified => BadgeColors {
            label: "pending",
            bg: palette.warn_bg,
            border: palette.warn_border,
            fg: palette.warn,
        },
    }
}

/// Returns badge label and Gruvbox palette styling for a `BenchmarkStatus`.
pub fn benchmark_status_style(status: pb::BenchmarkStatus, palette: GruvboxPalette) -> BadgeColors {
    match status {
        pb::BenchmarkStatus::Baseline => BadgeColors {
            label: "baseline",
            bg: palette.info_bg,
            border: palette.info_border,
            fg: palette.info,
        },
        pb::BenchmarkStatus::Kept => BadgeColors {
            label: "kept",
            bg: palette.ok_bg,
            border: palette.ok_border,
            fg: palette.ok,
        },
        pb::BenchmarkStatus::Reverted => BadgeColors {
            label: "reverted",
            bg: palette.danger_bg,
            border: palette.danger_border,
            fg: palette.danger,
        },
        pb::BenchmarkStatus::Info | pb::BenchmarkStatus::Unspecified => BadgeColors {
            label: "info",
            bg: palette.surface_2,
            border: palette.border,
            fg: palette.fg_muted,
        },
    }
}

/// Returns the human-readable lowercase label for a `KnowledgeRecordKind`.
pub fn record_kind_label(kind: &KnowledgeRecordKind) -> &str {
    kind.label()
}

pub(crate) fn render_error_banner(
    id: &'static str,
    message: &str,
    palette: GruvboxPalette,
) -> AnyElement {
    h_flex()
        .id(id)
        .w_full()
        .items_center()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(8.))
        .bg(palette.danger_bg)
        .border_1()
        .border_color(palette.danger_border)
        .child(lucide_icon(
            IconName::TriangleAlert,
            px(ICON_MICRO),
            palette.danger,
        ))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(palette.danger)
                .child(message.to_string()),
        )
        .into_any_element()
}

pub(crate) fn render_empty_section(message: &str, palette: GruvboxPalette) -> AnyElement {
    div()
        .py(px(10.))
        .text_xs()
        .text_color(palette.fg_muted)
        .child(message.to_string())
        .into_any_element()
}

pub(crate) fn render_section_card(
    title: impl Into<String>,
    count: Option<usize>,
    right_slot: Option<AnyElement>,
    palette: GruvboxPalette,
    body: AnyElement,
) -> AnyElement {
    let heading = match count {
        Some(n) => format!("{} ({n})", title.into()),
        None => title.into(),
    };
    v_flex()
        .w_full()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface)
        .border_1()
        .border_color(palette.border)
        .gap(px(10.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(heading),
                )
                .when_some(right_slot, |el, slot| el.child(slot)),
        )
        .child(body)
        .into_any_element()
}

struct DisplayLinkRow {
    kind: KnowledgeRecordKind,
    id: String,
    project: String,
    title: String,
    relation: String,
    direction: String,
    note: String,
    distance: Option<f64>,
    url: String,
}

#[derive(Hash, PartialEq, Eq)]
struct LinkDedupKey {
    kind: String,
    id: String,
}

fn collect_structural_rows(
    links: &[RecordLinkItem],
    graph_links: &[RelatedRecordItem],
) -> Vec<DisplayLinkRow> {
    let mut seen: HashSet<LinkDedupKey> = HashSet::new();
    let mut out = Vec::new();
    for rec in graph_links {
        let key = LinkDedupKey {
            kind: rec.kind.label().to_string(),
            id: rec.id.clone(),
        };
        seen.insert(key);
        out.push(DisplayLinkRow {
            kind: rec.kind.clone(),
            id: rec.id.clone(),
            project: rec.project.clone(),
            title: rec.title.clone(),
            relation: rec.relation.clone(),
            direction: rec.direction.clone(),
            note: rec.note.clone(),
            distance: rec.distance,
            url: rec.url.clone(),
        });
    }
    for link in links {
        let key = LinkDedupKey {
            kind: link.source_kind.label().to_string(),
            id: link.source_id.clone(),
        };
        if !seen.insert(key) {
            continue;
        }
        out.push(DisplayLinkRow {
            kind: link.source_kind.clone(),
            id: link.source_id.clone(),
            project: String::new(),
            title: String::new(),
            relation: link.relation.clone(),
            direction: "incoming".to_string(),
            note: link.note.clone(),
            distance: None,
            url: String::new(),
        });
    }
    out
}

fn render_link_row(
    row_id: String,
    row: DisplayLinkRow,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
    on_open_url: UrlHandler,
) -> AnyElement {
    let rec = RelatedRecordItem {
        kind: row.kind.clone(),
        id: row.id.clone(),
        project: row.project,
        title: row.title.clone(),
        relation: row.relation.clone(),
        direction: row.direction.clone(),
        note: row.note.clone(),
        distance: row.distance,
        url: row.url,
        ..Default::default()
    };
    let target = route_for_related_record(&rec);
    let label = if !row.title.trim().is_empty() {
        row.title
    } else {
        format!("{}:{}", row.kind.label(), row.id)
    };
    let relation_text = if row.relation.trim().is_empty() {
        "related".to_string()
    } else if row.direction.trim().is_empty() {
        row.relation
    } else {
        format!("{} ({})", row.relation, row.direction)
    };

    let target_widget = match target {
        RelatedTarget::Route(route) => Button::new(SharedString::from(row_id))
            .link()
            .small()
            .label(label)
            .on_click(move |_, window, cx| on_navigate(route.clone(), window, cx))
            .into_any_element(),
        RelatedTarget::ExternalUrl(url) => Button::new(SharedString::from(row_id))
            .link()
            .small()
            .icon(IconName::ExternalLink)
            .label(label)
            .on_click(move |_, window, cx| on_open_url(url.clone(), window, cx))
            .into_any_element(),
        RelatedTarget::None => div()
            .text_xs()
            .font_family(MONO_FONT)
            .text_color(palette.fg)
            .child(label)
            .into_any_element(),
    };

    h_flex()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(6.))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(status_pill(
                    row.kind.label(),
                    BadgeColors {
                        label: "",
                        bg: palette.bg,
                        border: palette.border,
                        fg: palette.fg_muted,
                    },
                ))
                .child(tone_pill(
                    relation_text,
                    palette.info_bg,
                    palette.info_border,
                    palette.info,
                ))
                .child(target_widget)
                .when(!row.id.is_empty(), |el| {
                    el.child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(11.))
                            .text_color(palette.fg_subtle)
                            .child(row.id),
                    )
                }),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(6.))
                .when(!row.note.trim().is_empty(), |el| {
                    el.child(div().text_xs().text_color(palette.fg_muted).child(row.note))
                })
                .when_some(row.distance, |el, dist| {
                    el.child(
                        tone_pill(
                            format!("dist {dist:.2}"),
                            palette.ai_bg,
                            palette.ai_border,
                            palette.ai,
                        )
                        .font_family(MONO_FONT),
                    )
                }),
        )
        .into_any_element()
}

pub(crate) fn render_related_records_card(
    id_prefix: &'static str,
    title: &str,
    links: &[RecordLinkItem],
    related: &RelatedRecordsResult,
    palette: GruvboxPalette,
    on_navigate: NavigateHandler,
    on_open_url: UrlHandler,
) -> Option<AnyElement> {
    let structural = collect_structural_rows(links, &related.graph_links);
    let semantic = &related.semantic_neighbors;
    if structural.is_empty() && semantic.is_empty() {
        return None;
    }

    let total = structural.len() + semantic.len();
    let mut body = v_flex().gap(px(8.));

    if !structural.is_empty() {
        body = body.child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.fg_muted)
                .child(format!("Structural links ({})", structural.len())),
        );
        for (idx, row) in structural.into_iter().enumerate() {
            body = body.child(render_link_row(
                format!("{id_prefix}-struct-{idx}"),
                row,
                palette,
                Rc::clone(&on_navigate),
                Rc::clone(&on_open_url),
            ));
        }
    }

    if !semantic.is_empty() {
        body = body.child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.fg_muted)
                .child(format!("Semantic neighbors ({})", semantic.len())),
        );
        for (idx, rec) in semantic.iter().enumerate() {
            body = body.child(render_link_row(
                format!("{id_prefix}-sem-{idx}"),
                DisplayLinkRow {
                    kind: rec.kind.clone(),
                    id: rec.id.clone(),
                    project: rec.project.clone(),
                    title: rec.title.clone(),
                    relation: if rec.relation.is_empty() {
                        "similar".to_string()
                    } else {
                        rec.relation.clone()
                    },
                    direction: rec.direction.clone(),
                    note: rec.note.clone(),
                    distance: rec.distance,
                    url: rec.url.clone(),
                },
                palette,
                Rc::clone(&on_navigate),
                Rc::clone(&on_open_url),
            ));
        }
    }

    Some(render_section_card(
        title,
        Some(total),
        None,
        palette,
        body.into_any_element(),
    ))
}

#[cfg(test)]
mod tests {
    use gpui_component::ThemeMode;

    use super::*;

    #[test]
    fn route_for_record_link_and_related_record_table() {
        struct LinkCase {
            kind: KnowledgeRecordKind,
            id: &'static str,
            want: Option<AppRoute>,
        }
        let link_cases = [
            LinkCase {
                kind: KnowledgeRecordKind::Doc,
                id: "krakozhia/plan#2",
                want: Some(AppRoute::Document {
                    id: "krakozhia/plan".to_string(),
                }),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Note,
                id: "note-1",
                want: Some(AppRoute::Note {
                    id: "note-1".to_string(),
                }),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Review,
                id: "rev-1",
                want: Some(AppRoute::ReviewDetail {
                    id: "rev-1".to_string(),
                }),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Tutorial,
                id: "tut-1",
                want: Some(AppRoute::TutorialDetail {
                    id: "tut-1".to_string(),
                }),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Learning,
                id: "l-1",
                want: Some(AppRoute::Learnings),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Resource,
                id: "r-1",
                want: Some(AppRoute::Resources),
            },
            LinkCase {
                kind: KnowledgeRecordKind::Benchmark,
                id: "bench-1",
                want: None,
            },
            LinkCase {
                kind: KnowledgeRecordKind::Doc,
                id: "   ",
                want: None,
            },
        ];

        for case in link_cases {
            assert_eq!(route_for_record_link(&case.kind, case.id), case.want);
        }

        struct RelatedCase {
            rec: RelatedRecordItem,
            want: RelatedTarget,
        }
        let related_cases = [
            RelatedCase {
                rec: RelatedRecordItem {
                    kind: KnowledgeRecordKind::Github,
                    url: "https://github.com/rustatian/krakozhia/issues/1".to_string(),
                    project: "krakozhia".to_string(),
                    ..Default::default()
                },
                want: RelatedTarget::ExternalUrl(
                    "https://github.com/rustatian/krakozhia/issues/1".to_string(),
                ),
            },
            RelatedCase {
                rec: RelatedRecordItem {
                    kind: KnowledgeRecordKind::Github,
                    url: "javascript:alert(1)".to_string(),
                    project: "krakozhia".to_string(),
                    ..Default::default()
                },
                want: RelatedTarget::Route(AppRoute::Project {
                    name: "krakozhia".to_string(),
                }),
            },
            RelatedCase {
                rec: RelatedRecordItem {
                    kind: KnowledgeRecordKind::Benchmark,
                    project: "krakozhia".to_string(),
                    ..Default::default()
                },
                want: RelatedTarget::Route(AppRoute::Project {
                    name: "krakozhia".to_string(),
                }),
            },
            RelatedCase {
                rec: RelatedRecordItem {
                    kind: KnowledgeRecordKind::Other("chat".to_string()),
                    ..Default::default()
                },
                want: RelatedTarget::None,
            },
        ];

        for case in related_cases {
            assert_eq!(route_for_related_record(&case.rec), case.want);
        }
    }

    #[test]
    fn knowledge_badge_helpers_table() {
        let palette = GruvboxPalette::for_mode(ThemeMode::Dark);
        assert_eq!(
            learning_status_style(pb::LearningStatus::Candidate, palette).label,
            "candidate"
        );
        assert_eq!(
            learning_status_style(pb::LearningStatus::Promoted, palette).label,
            "promoted"
        );
        assert_eq!(
            learning_category_label(pb::LearningCategory::Workflow),
            "workflow"
        );
        assert_eq!(
            job_status_style(pb::JobStatus::Running, palette).label,
            "running"
        );
        assert_eq!(
            benchmark_status_style(pb::BenchmarkStatus::Kept, palette).label,
            "kept"
        );
        assert_eq!(record_kind_label(&KnowledgeRecordKind::Doc), "doc");
    }
}

#[cfg(test)]
mod workbench_tests;
