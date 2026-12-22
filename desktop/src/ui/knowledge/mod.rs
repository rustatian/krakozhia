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

use std::collections::{BTreeSet, HashSet};
use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, App, FocusHandle, IntoElement as _, ListOffset, ListState,
    ParentElement as _, Pixels, SharedString, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::{Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{KnowledgeRecordKind, RecordLinkItem, RelatedRecordItem, RelatedRecordsResult};
use crate::pb;
use crate::state::AppRoute;
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::UrlHandler;
use crate::ui::kit::{
    ActionSize, DropdownButtonSpec, Metrics, SelectMenuOption, SelectMenuSpec, grouped_card,
    neutral_badge, section_header, select_menu, tone_badge,
};
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::BadgeColors;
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
        KnowledgeRecordKind::Github if !trimmed.is_empty() => Some(AppRoute::GitHubItem {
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
    if let Some(route) = route_for_record_link(&rec.kind, &rec.id) {
        return RelatedTarget::Route(route);
    }
    if matches!(rec.kind, KnowledgeRecordKind::Github)
        && let Some(safe) = valid_http_url(&rec.url)
    {
        return RelatedTarget::ExternalUrl(safe);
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

/// Returns badge label and OpenCode palette styling for a `LearningStatus`.
pub fn learning_status_style(status: pb::LearningStatus, palette: ThemePalette) -> BadgeColors {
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

/// Returns badge label and OpenCode palette styling for an enrichment `JobStatus`.
pub fn job_status_style(status: pb::JobStatus, palette: ThemePalette) -> BadgeColors {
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

/// Returns badge label and OpenCode palette styling for a `BenchmarkStatus`.
pub fn benchmark_status_style(status: pb::BenchmarkStatus, palette: ThemePalette) -> BadgeColors {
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

pub(crate) fn collect_project_options(
    known_projects: &BTreeSet<String>,
    filter: &ProjectScopeFilter,
    extra: Option<&str>,
) -> Vec<String> {
    let mut set = known_projects.clone();
    if let ProjectScopeFilter::Project(p) = filter
        && !p.trim().is_empty()
    {
        set.insert(p.trim().to_string());
    }
    if let Some(p) = extra
        && !p.trim().is_empty()
    {
        set.insert(p.trim().to_string());
    }
    set.into_iter().collect()
}

pub(crate) type ProjectScopeSelect = Rc<dyn Fn(ProjectScopeFilter, &mut Window, &mut App)>;
pub(crate) type LanguageScopeSelect = Rc<dyn Fn(LanguageScopeFilter, &mut Window, &mut App)>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct VirtualizedTailItem {
    id: String,
    focus_handle: Option<FocusHandle>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VirtualizedTailState {
    Unseeded,
    Empty,
    Items(Vec<VirtualizedTailItem>),
}

impl VirtualizedTailState {
    fn len(&self) -> usize {
        match self {
            Self::Unseeded => 0,
            Self::Empty => 1,
            Self::Items(items) => items.len(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct AnchoredTailOffset {
    old_tail_ix: usize,
    offset_in_item: Pixels,
}

/// Inputs for one `VirtualizedListSync::sync` reconciliation pass.
pub(crate) struct VirtualizedListSyncRequest<'a, P, T> {
    pub(crate) next_prefix: Vec<P>,
    pub(crate) next_prefix_handles: Vec<Option<FocusHandle>>,
    pub(crate) next_tail: &'a [T],
    pub(crate) id_of: fn(&T) -> &str,
    pub(crate) tail_focus_handles: Vec<Option<FocusHandle>>,
    pub(crate) connected: bool,
    pub(crate) force_scroll_top: bool,
    pub(crate) should_scroll_top: fn(&[P], &[P]) -> bool,
}

/// Tracks virtualized `ListState` prefix and tail rows with minimal ID-based splicing.
pub(crate) struct VirtualizedListSync<P> {
    pub(crate) prefix_rows: Vec<P>,
    prefix_focus_handles: Vec<Option<FocusHandle>>,
    tail: VirtualizedTailState,
    row_height_hint: Pixels,
    hinted_width: Option<Pixels>,
}

impl<P: PartialEq + Clone> VirtualizedListSync<P> {
    pub(crate) fn new(row_height_hint: Pixels) -> Self {
        Self {
            prefix_rows: Vec::new(),
            prefix_focus_handles: Vec::new(),
            tail: VirtualizedTailState::Unseeded,
            row_height_hint,
            hinted_width: None,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        !matches!(self.tail, VirtualizedTailState::Items(_))
    }

    pub(crate) fn total_len(&self) -> usize {
        self.prefix_rows.len() + self.tail.len()
    }

    /// Re-applies uniform row-height hints after GPUI clears item hints on first layout or width changes.
    pub(crate) fn keep_row_height_hint(&mut self, list_state: &mut ListState) -> bool {
        let width = list_state.viewport_bounds().size.width;
        if width <= px(0.) || self.hinted_width == Some(width) {
            return false;
        }
        self.hinted_width = Some(width);
        *list_state = list_state
            .clone()
            .with_uniform_item_height(self.row_height_hint);
        true
    }

    pub(crate) fn sync<T>(
        &mut self,
        list_state: &mut ListState,
        req: VirtualizedListSyncRequest<'_, P, T>,
    ) -> bool {
        let VirtualizedListSyncRequest {
            next_prefix,
            next_prefix_handles,
            next_tail,
            id_of,
            tail_focus_handles,
            connected,
            force_scroll_top,
            should_scroll_top,
        } = req;
        let next_prefix_len = next_prefix.len();
        let next_prefix_handles: Vec<Option<FocusHandle>> = (0..next_prefix_len)
            .map(|ix| next_prefix_handles.get(ix).cloned().flatten())
            .collect();
        let is_empty_tail = !connected || next_tail.is_empty();
        let scroll_to_top = force_scroll_top || should_scroll_top(&self.prefix_rows, &next_prefix);
        let old_prefix_len = self.prefix_rows.len();
        let before_top = if !scroll_to_top && !is_empty_tail {
            Some(list_state.logical_scroll_top())
        } else {
            None
        };
        let anchored_tail = before_top.and_then(|top| {
            let VirtualizedTailState::Items(old_items) = &self.tail else {
                return None;
            };
            let old_tail_ix = top.item_ix.checked_sub(old_prefix_len)?;
            if old_tail_ix >= old_items.len() {
                return None;
            }
            Some(AnchoredTailOffset {
                old_tail_ix,
                offset_in_item: top.offset_in_item,
            })
        });

        let mut changed = false;
        if next_prefix != self.prefix_rows || next_prefix_handles != self.prefix_focus_handles {
            list_state.splice_focusable(
                0..self.prefix_rows.len(),
                next_prefix_handles.iter().cloned(),
            );
            self.prefix_rows = next_prefix;
            self.prefix_focus_handles = next_prefix_handles;
            changed = true;
        }

        let prefix_len = self.prefix_rows.len();
        let build_next_items = || -> Vec<VirtualizedTailItem> {
            next_tail
                .iter()
                .enumerate()
                .map(|(ix, item)| VirtualizedTailItem {
                    id: id_of(item).to_string(),
                    focus_handle: tail_focus_handles.get(ix).cloned().flatten(),
                })
                .collect()
        };
        match (&self.tail, is_empty_tail) {
            (VirtualizedTailState::Items(old_items), false) => {
                let items_match = old_items.len() == next_tail.len()
                    && old_items.iter().enumerate().all(|(ix, old)| {
                        old.id == id_of(&next_tail[ix])
                            && old.focus_handle.as_ref()
                                == tail_focus_handles.get(ix).and_then(Option::as_ref)
                    });
                if !items_match {
                    let old_len = old_items.len();
                    let new_len = next_tail.len();
                    let mut common_prefix = 0usize;
                    while common_prefix < old_len
                        && common_prefix < new_len
                        && old_items[common_prefix].id == id_of(&next_tail[common_prefix])
                        && old_items[common_prefix].focus_handle.as_ref()
                            == tail_focus_handles
                                .get(common_prefix)
                                .and_then(Option::as_ref)
                    {
                        common_prefix += 1;
                    }
                    let mut common_suffix = 0usize;
                    while common_suffix < old_len - common_prefix
                        && common_suffix < new_len - common_prefix
                        && old_items[old_len - 1 - common_suffix].id
                            == id_of(&next_tail[new_len - 1 - common_suffix])
                        && old_items[old_len - 1 - common_suffix].focus_handle.as_ref()
                            == tail_focus_handles
                                .get(new_len - 1 - common_suffix)
                                .and_then(Option::as_ref)
                    {
                        common_suffix += 1;
                    }
                    let splice_start = prefix_len + common_prefix;
                    let splice_end = prefix_len + old_len - common_suffix;
                    let new_items = build_next_items();
                    let new_slice = &new_items[common_prefix..new_len - common_suffix];
                    list_state.splice_focusable(
                        splice_start..splice_end,
                        new_slice.iter().map(|item| item.focus_handle.clone()),
                    );
                    if let Some(anchor) = anchored_tail
                        && anchor.old_tail_ix >= common_prefix
                        && anchor.old_tail_ix < old_len - common_suffix
                    {
                        let anchor_id = old_items[anchor.old_tail_ix].id.as_str();
                        if let Some(new_tail_ix) =
                            next_tail.iter().position(|item| id_of(item) == anchor_id)
                        {
                            list_state.scroll_to(ListOffset {
                                item_ix: prefix_len + new_tail_ix,
                                offset_in_item: anchor.offset_in_item,
                            });
                        }
                    }
                    self.tail = VirtualizedTailState::Items(new_items);
                    changed = true;
                }
            }
            (VirtualizedTailState::Empty, true) => {}
            (old, true) => {
                let old_len = old.len();
                list_state.splice_focusable(prefix_len..prefix_len + old_len, [None]);
                self.tail = VirtualizedTailState::Empty;
                changed = true;
            }
            (old, false) => {
                let old_len = old.len();
                let new_items = build_next_items();
                list_state.splice_focusable(
                    prefix_len..prefix_len + old_len,
                    new_items.iter().map(|item| item.focus_handle.clone()),
                );
                self.tail = VirtualizedTailState::Items(new_items);
                changed = true;
            }
        }

        if changed {
            *list_state = list_state
                .clone()
                .with_uniform_item_height(self.row_height_hint);
        }
        if scroll_to_top {
            list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        }
        changed
    }
}

pub(crate) struct ProjectSelectMenuSpec<'a> {
    pub id: SharedString,
    pub selected_project: &'a str,
    pub general_label: &'static str,
    pub options: Vec<String>,
    pub size: ActionSize,
    pub min_width: f32,
    pub palette: ThemePalette,
}

pub(crate) fn render_project_select_menu(
    spec: ProjectSelectMenuSpec<'_>,
    on_select: impl Fn(String, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let mut values = Vec::with_capacity(spec.options.len() + 1);
    let mut menu_options = Vec::with_capacity(spec.options.len() + 1);
    let is_general = spec.selected_project.trim().is_empty();
    values.push(String::new());
    menu_options.push(SelectMenuOption::new(spec.general_label, is_general));
    for proj in spec.options {
        let selected = spec.selected_project == proj;
        menu_options.push(SelectMenuOption::new(proj.clone(), selected));
        values.push(proj);
    }
    let trigger_label: SharedString = if is_general {
        spec.general_label.into()
    } else {
        spec.selected_project.to_string().into()
    };
    select_menu(
        SelectMenuSpec::new(
            DropdownButtonSpec {
                id: spec.id,
                label: trigger_label,
                icon: None,
                size: spec.size,
                disabled: false,
                tooltip: None,
                palette: spec.palette,
            },
            menu_options,
        )
        .anchor(Anchor::TopLeft)
        .min_width(spec.min_width)
        .search_placeholder("Search projects..."),
        move |idx, window, cx| {
            if let Some(target) = values.get(idx) {
                on_select(target.clone(), window, cx);
            }
        },
    )
}

pub(crate) fn render_project_scope_menu(
    id: &'static str,
    active: ProjectScopeFilter,
    options: Vec<String>,
    palette: ThemePalette,
    on_select: ProjectScopeSelect,
) -> AnyElement {
    let mut values = Vec::with_capacity(options.len() + 2);
    let mut menu_options = Vec::with_capacity(options.len() + 2);
    values.push(ProjectScopeFilter::All);
    menu_options.push(SelectMenuOption::new(
        "All projects",
        active == ProjectScopeFilter::All,
    ));
    values.push(ProjectScopeFilter::GeneralOnly);
    menu_options.push(SelectMenuOption::new(
        "General only",
        active == ProjectScopeFilter::GeneralOnly,
    ));
    for proj in options {
        let target = ProjectScopeFilter::Project(proj.clone());
        let selected = active == target;
        menu_options.push(SelectMenuOption::new(proj, selected));
        values.push(target);
    }
    select_menu(
        SelectMenuSpec::new(
            DropdownButtonSpec {
                id: id.into(),
                label: active.label().into(),
                icon: None,
                size: ActionSize::Standard,
                disabled: false,
                tooltip: None,
                palette,
            },
            menu_options,
        )
        .anchor(Anchor::TopLeft)
        .min_width(210.0)
        .search_placeholder("Search projects..."),
        move |idx, window, cx| {
            if let Some(target) = values.get(idx) {
                on_select(target.clone(), window, cx);
            }
        },
    )
}

pub(crate) fn render_language_scope_menu(
    id: &'static str,
    active: LanguageScopeFilter,
    options: Vec<String>,
    palette: ThemePalette,
    on_select: LanguageScopeSelect,
) -> AnyElement {
    let mut values = Vec::with_capacity(options.len() + 2);
    let mut menu_options = Vec::with_capacity(options.len() + 2);
    values.push(LanguageScopeFilter::All);
    menu_options.push(SelectMenuOption::new(
        "All languages",
        active == LanguageScopeFilter::All,
    ));
    values.push(LanguageScopeFilter::AgnosticOnly);
    menu_options.push(SelectMenuOption::new(
        "Language-agnostic",
        active == LanguageScopeFilter::AgnosticOnly,
    ));
    for lang in options {
        let target = LanguageScopeFilter::Language(lang.clone());
        let selected = active == target;
        menu_options.push(SelectMenuOption::new(lang, selected));
        values.push(target);
    }
    select_menu(
        SelectMenuSpec::new(
            DropdownButtonSpec {
                id: id.into(),
                label: active.label().into(),
                icon: None,
                size: ActionSize::Standard,
                disabled: false,
                tooltip: None,
                palette,
            },
            menu_options,
        )
        .anchor(Anchor::TopLeft)
        .min_width(200.0)
        .search_placeholder("Search languages..."),
        move |idx, window, cx| {
            if let Some(target) = values.get(idx) {
                on_select(target.clone(), window, cx);
            }
        },
    )
}

#[derive(Hash, PartialEq, Eq)]
struct LinkDedupKey {
    kind: String,
    id: String,
}

fn collect_structural_rows(
    links: &[RecordLinkItem],
    graph_links: &[RelatedRecordItem],
) -> Vec<RelatedRecordItem> {
    let mut seen: HashSet<LinkDedupKey> = HashSet::new();
    let mut out = Vec::new();
    for rec in graph_links {
        let key = LinkDedupKey {
            kind: rec.kind.label().to_string(),
            id: rec.id.clone(),
        };
        seen.insert(key);
        out.push(rec.clone());
    }
    for link in links {
        let key = LinkDedupKey {
            kind: link.source_kind.label().to_string(),
            id: link.source_id.clone(),
        };
        if !seen.insert(key) {
            continue;
        }
        out.push(RelatedRecordItem {
            kind: link.source_kind.clone(),
            id: link.source_id.clone(),
            relation: link.relation.clone(),
            direction: "incoming".to_string(),
            note: link.note.clone(),
            ..Default::default()
        });
    }
    out
}

fn render_link_row(
    row_id: String,
    row: RelatedRecordItem,
    palette: ThemePalette,
    on_navigate: NavigateHandler,
    on_open_url: UrlHandler,
) -> AnyElement {
    let target = route_for_related_record(&row);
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
            .text_size(px(Metrics::TYPE_DESC))
            .font_family(MONO_FONT)
            .text_color(palette.fg)
            .child(label)
            .into_any_element(),
    };

    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(8.))
        .px(px(14.))
        .py(px(9.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .flex_wrap()
                .gap(px(6.))
                .child(neutral_badge(row.kind.label(), palette))
                .child(tone_badge(
                    relation_text,
                    ToneStyle {
                        bg: palette.info_bg,
                        border: palette.info_border,
                        fg: palette.info,
                    },
                ))
                .child(target_widget)
                .when(!row.id.is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(MONO_FONT)
                            .text_size(px(Metrics::TYPE_META))
                            .text_color(palette.fg_subtle)
                            .child(row.id),
                    )
                }),
        )
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .when(!row.note.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .min_w_0()
                            .max_w(px(280.))
                            .truncate()
                            .text_size(px(Metrics::TYPE_DESC))
                            .text_color(palette.fg_muted)
                            .child(row.note),
                    )
                })
                .when_some(row.distance, |el, dist| {
                    el.child(
                        tone_badge(
                            format!("dist {dist:.2}"),
                            ToneStyle {
                                bg: palette.ai_bg,
                                border: palette.ai_border,
                                fg: palette.ai,
                            },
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
    palette: ThemePalette,
    on_navigate: NavigateHandler,
    on_open_url: UrlHandler,
) -> Option<AnyElement> {
    let structural = collect_structural_rows(links, &related.graph_links);
    let semantic = &related.semantic_neighbors;
    if structural.is_empty() && semantic.is_empty() {
        return None;
    }

    let total = structural.len() + semantic.len();
    let mut rows: Vec<AnyElement> = Vec::new();

    if !structural.is_empty() {
        rows.push(
            div()
                .w_full()
                .px(px(14.))
                .py(px(7.))
                .bg(palette.surface_2)
                .text_size(px(Metrics::TYPE_META))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_muted)
                .child(format!("Structural links ({})", structural.len()))
                .into_any_element(),
        );
        for (idx, row) in structural.into_iter().enumerate() {
            rows.push(render_link_row(
                format!("{id_prefix}-struct-{idx}"),
                row,
                palette,
                Rc::clone(&on_navigate),
                Rc::clone(&on_open_url),
            ));
        }
    }

    if !semantic.is_empty() {
        rows.push(
            div()
                .w_full()
                .px(px(14.))
                .py(px(7.))
                .bg(palette.surface_2)
                .text_size(px(Metrics::TYPE_META))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.fg_muted)
                .child(format!("Semantic neighbors ({})", semantic.len()))
                .into_any_element(),
        );
        for (idx, rec) in semantic.iter().enumerate() {
            let mut row = rec.clone();
            if row.relation.is_empty() {
                row.relation = "similar".to_string();
            }
            rows.push(render_link_row(
                format!("{id_prefix}-sem-{idx}"),
                row,
                palette,
                Rc::clone(&on_navigate),
                Rc::clone(&on_open_url),
            ));
        }
    }

    Some(
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(Metrics::LABEL_GAP))
            .child(section_header(format!("{title} ({total})"), None, palette))
            .child(grouped_card(rows, palette))
            .into_any_element(),
    )
}

pub(super) struct RevisionPickerModel {
    pub options: Vec<SelectMenuOption>,
    pub target_revs: Vec<i32>,
}

pub(super) fn build_revision_picker_model(latest_rev: i32, active_rev: i32) -> RevisionPickerModel {
    let target_revs = (1..=latest_rev)
        .rev()
        .map(|rev| if rev == latest_rev { 0 } else { rev })
        .collect();
    let options = (1..=latest_rev)
        .rev()
        .map(|rev| {
            let opt = SelectMenuOption::new(format!("r{rev}"), rev == active_rev);
            if rev == latest_rev {
                opt.with_detail("latest")
            } else {
                opt
            }
        })
        .collect();
    RevisionPickerModel {
        options,
        target_revs,
    }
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
                kind: KnowledgeRecordKind::Github,
                id: "rustatian/krakozhia#pr:1",
                want: Some(AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#pr:1".to_string(),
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
                    id: "rustatian/krakozhia#issue:1".to_string(),
                    url: "https://github.com/rustatian/krakozhia/issues/1".to_string(),
                    project: "krakozhia".to_string(),
                    ..Default::default()
                },
                want: RelatedTarget::Route(AppRoute::GitHubItem {
                    id: "rustatian/krakozhia#issue:1".to_string(),
                }),
            },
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
        let palette = ThemePalette::for_mode(ThemeMode::Dark);

        struct LearningStatusCase {
            status: pb::LearningStatus,
            want: &'static str,
        }
        let status_cases = [
            LearningStatusCase {
                status: pb::LearningStatus::Candidate,
                want: "candidate",
            },
            LearningStatusCase {
                status: pb::LearningStatus::Promoted,
                want: "promoted",
            },
            LearningStatusCase {
                status: pb::LearningStatus::Active,
                want: "active",
            },
        ];
        for case in status_cases {
            assert_eq!(learning_status_style(case.status, palette).label, case.want);
        }

        struct CategoryCase {
            category: pb::LearningCategory,
            want: &'static str,
        }
        let category_cases = [
            CategoryCase {
                category: pb::LearningCategory::Workflow,
                want: "workflow",
            },
            CategoryCase {
                category: pb::LearningCategory::Engineering,
                want: "engineering",
            },
        ];
        for case in category_cases {
            assert_eq!(learning_category_label(case.category), case.want);
        }

        struct JobCase {
            status: pb::JobStatus,
            want: &'static str,
        }
        let job_cases = [
            JobCase {
                status: pb::JobStatus::Running,
                want: "running",
            },
            JobCase {
                status: pb::JobStatus::Failed,
                want: "failed",
            },
        ];
        for case in job_cases {
            assert_eq!(job_status_style(case.status, palette).label, case.want);
        }

        struct BenchmarkCase {
            status: pb::BenchmarkStatus,
            want: &'static str,
        }
        let bench_cases = [
            BenchmarkCase {
                status: pb::BenchmarkStatus::Baseline,
                want: "baseline",
            },
            BenchmarkCase {
                status: pb::BenchmarkStatus::Kept,
                want: "kept",
            },
            BenchmarkCase {
                status: pb::BenchmarkStatus::Reverted,
                want: "reverted",
            },
            BenchmarkCase {
                status: pb::BenchmarkStatus::Info,
                want: "info",
            },
        ];
        for case in bench_cases {
            assert_eq!(
                benchmark_status_style(case.status, palette).label,
                case.want
            );
        }
    }

    #[test]
    fn virtualized_list_sync_preserves_anchor_on_minimal_splice_and_scrolls_for_new_error() {
        use gpui::ListAlignment;

        let mut list_state = ListState::new(0, ListAlignment::Top, px(200.));
        let mut sync: VirtualizedListSync<&'static str> = VirtualizedListSync::new(px(120.));

        // Initial seed of 5 cards.
        let ids_5: Vec<&str> = vec!["id-0", "id-1", "id-2", "id-3", "id-4"];
        sync.sync(
            &mut list_state,
            VirtualizedListSyncRequest {
                next_prefix: vec![],
                next_prefix_handles: vec![],
                next_tail: &ids_5,
                id_of: |id: &&str| *id,
                tail_focus_handles: vec![],
                connected: true,
                force_scroll_top: false,
                should_scroll_top: |prev: &[&str], next: &[&str]| {
                    next.contains(&"error") && !prev.contains(&"error")
                },
            },
        );
        assert_eq!(sync.total_len(), 5);
        list_state.scroll_to(ListOffset {
            item_ix: 3,
            offset_in_item: px(12.),
        });

        // Removing item 1 splices only 1..2, shifting anchor 3 -> 2 while keeping offset 12px.
        let ids_4 = vec!["id-0", "id-2", "id-3", "id-4"];
        sync.sync(
            &mut list_state,
            VirtualizedListSyncRequest {
                next_prefix: vec![],
                next_prefix_handles: vec![],
                next_tail: &ids_4,
                id_of: |id: &&str| *id,
                tail_focus_handles: vec![],
                connected: true,
                force_scroll_top: false,
                should_scroll_top: |prev: &[&str], next: &[&str]| {
                    next.contains(&"error") && !prev.contains(&"error")
                },
            },
        );
        assert_eq!(list_state.logical_scroll_top().item_ix, 2);
        assert_eq!(list_state.logical_scroll_top().offset_in_item, px(12.));

        // Moving the anchored item inside the spliced span preserves its identity and offset (#733).
        let ids_moved = vec!["id-0", "id-4", "id-2", "id-3"];
        list_state.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(14.),
        });
        sync.sync(
            &mut list_state,
            VirtualizedListSyncRequest {
                next_prefix: vec![],
                next_prefix_handles: vec![],
                next_tail: &ids_moved,
                id_of: |id: &&str| *id,
                tail_focus_handles: vec![],
                connected: true,
                force_scroll_top: false,
                should_scroll_top: |_, _| false,
            },
        );
        assert_eq!(list_state.logical_scroll_top().item_ix, 2);
        assert_eq!(list_state.logical_scroll_top().offset_in_item, px(14.));

        // force_scroll_top scrolls to index 0 even when tail IDs and prefix are unchanged (#732).
        sync.sync(
            &mut list_state,
            VirtualizedListSyncRequest {
                next_prefix: vec![],
                next_prefix_handles: vec![],
                next_tail: &ids_moved,
                id_of: |id: &&str| *id,
                tail_focus_handles: vec![],
                connected: true,
                force_scroll_top: true,
                should_scroll_top: |_, _| false,
            },
        );
        assert_eq!(list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(list_state.logical_scroll_top().offset_in_item, px(0.));

        // Inserting an error prefix row scrolls back to index 0 from a non-zero scroll position.
        list_state.scroll_to(ListOffset {
            item_ix: 2,
            offset_in_item: px(8.),
        });
        sync.sync(
            &mut list_state,
            VirtualizedListSyncRequest {
                next_prefix: vec!["error"],
                next_prefix_handles: vec![],
                next_tail: &ids_moved,
                id_of: |id: &&str| *id,
                tail_focus_handles: vec![],
                connected: true,
                force_scroll_top: false,
                should_scroll_top: |prev: &[&str], next: &[&str]| {
                    next.contains(&"error") && !prev.contains(&"error")
                },
            },
        );
        assert_eq!(list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(list_state.logical_scroll_top().offset_in_item, px(0.));
    }

    #[gpui::test]
    async fn virtualized_list_sync_rehints_only_on_width_change(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, Context, IntoElement, ListAlignment, Render, div, list};

        struct ListHarness {
            list_state: ListState,
            sync: VirtualizedListSync<&'static str>,
        }
        impl Render for ListHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                list(self.list_state.clone(), |_, _, _| {
                    div().h(px(24.)).into_any_element()
                })
                .size_full()
            }
        }

        let initial_ids: Vec<&str> = (0..10).map(|_| "row").collect();
        let (harness, visual_cx) = cx.add_window_view(|_, _| {
            let mut list_state = ListState::new(0, ListAlignment::Top, px(200.));
            let mut sync = VirtualizedListSync::new(px(72.));
            sync.sync(
                &mut list_state,
                VirtualizedListSyncRequest {
                    next_prefix: vec![],
                    next_prefix_handles: vec![],
                    next_tail: &initial_ids,
                    id_of: |id: &&str| *id,
                    tail_focus_handles: vec![],
                    connected: true,
                    force_scroll_top: false,
                    should_scroll_top: |_, _| false,
                },
            );
            ListHarness { list_state, sync }
        });
        visual_cx.simulate_resize(gpui::size(px(800.), px(400.)));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update_entity(&harness, |h, _| {
            assert!(h.sync.keep_row_height_hint(&mut h.list_state));
            assert!(!h.sync.keep_row_height_hint(&mut h.list_state));
            let ids: Vec<&str> = (0..12).map(|_| "row").collect();
            h.sync.sync(
                &mut h.list_state,
                VirtualizedListSyncRequest {
                    next_prefix: vec![],
                    next_prefix_handles: vec![],
                    next_tail: &ids,
                    id_of: |id: &&str| *id,
                    tail_focus_handles: vec![],
                    connected: true,
                    force_scroll_top: false,
                    should_scroll_top: |_, _| false,
                },
            );
            assert!(!h.sync.keep_row_height_hint(&mut h.list_state));
        });
        visual_cx.simulate_resize(gpui::size(px(640.), px(400.)));
        visual_cx.update(|window, cx| window.draw(cx).clear(cx));
        visual_cx.update_entity(&harness, |h, _| {
            assert!(h.sync.keep_row_height_hint(&mut h.list_state));
            assert!(!h.sync.keep_row_height_hint(&mut h.list_state));
        });
    }

    #[test]
    fn build_revision_picker_model_table() {
        struct Case {
            latest_rev: i32,
            active_rev: i32,
            want_labels: &'static [&'static str],
            want_targets: &'static [i32],
            want_selected: &'static [bool],
            want_latest_detail: &'static [Option<&'static str>],
        }
        let cases = [
            Case {
                latest_rev: 1,
                active_rev: 1,
                want_labels: &["r1"],
                want_targets: &[0],
                want_selected: &[true],
                want_latest_detail: &[Some("latest")],
            },
            Case {
                latest_rev: 3,
                active_rev: 3,
                want_labels: &["r3", "r2", "r1"],
                want_targets: &[0, 2, 1],
                want_selected: &[true, false, false],
                want_latest_detail: &[Some("latest"), None, None],
            },
            Case {
                latest_rev: 3,
                active_rev: 1,
                want_labels: &["r3", "r2", "r1"],
                want_targets: &[0, 2, 1],
                want_selected: &[false, false, true],
                want_latest_detail: &[Some("latest"), None, None],
            },
        ];
        for case in cases {
            let model = build_revision_picker_model(case.latest_rev, case.active_rev);
            let labels: Vec<&str> = model.options.iter().map(|o| o.label.as_ref()).collect();
            let selected: Vec<bool> = model.options.iter().map(|o| o.selected).collect();
            let details: Vec<Option<&str>> =
                model.options.iter().map(|o| o.detail.as_deref()).collect();
            assert_eq!(labels, case.want_labels);
            assert_eq!(model.target_revs, case.want_targets);
            assert_eq!(selected, case.want_selected);
            assert_eq!(details, case.want_latest_detail);
        }
    }
}

#[cfg(test)]
mod workbench_tests;
