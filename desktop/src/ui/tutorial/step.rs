use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::list::ListItem;
use gpui_component::tooltip::Tooltip;
use gpui_component::tree::{TreeEntry, TreeItem, tree};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    TutorialCommentThread, TutorialDetailData, TutorialFile, TutorialFileMeta, TutorialNote,
    TutorialSection, TutorialStep,
};
use crate::assets::{FileTypeIcon, ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::code_diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffGutterMarker,
    DiffHoverHighlight, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, ComposerCancelSpec, ComposerCardSpec, Metrics,
    PaneResizeDrag, ResizeHandleAnchor, SegmentOption, action_button, composer_card, copy_button,
    disclosure_button, empty_state, error_panel, markdown_view, neutral_badge, section_header,
    segmented_control, surface_card, tone_badge, tree_filter_field, vertical_resize_handle,
};
use crate::ui::review::badges::{file_change_style, now_unix_secs};

use super::detail::{
    GuidedDiffKey, TUTORIAL_CHECKS_DRAWER_W, TUTORIAL_FILES_PANE_DEFAULT_W, TutorialDetailView,
    TutorialInlineComposerState, TutorialPaneResize, TutorialResizeTarget,
    min_required_pane_budget,
};
use super::discussion::{
    CommentCardOptions, filter_visible_notes, lines_overlap, note_ids_rendered_in_sections,
};
use super::{
    TutorialCodeMode, callout_kind_style, comment_author_label, format_short_sha,
    tutorial_comment_side_to_diff,
};

enum DirNodeChild {
    Dir(DirBuilder),
    File(String),
}

struct DirBuilder {
    name: String,
    full_path: String,
    children: BTreeMap<String, DirNodeChild>,
}

impl DirBuilder {
    fn new(name: String, full_path: String) -> Self {
        Self {
            name,
            full_path,
            children: BTreeMap::new(),
        }
    }

    fn insert(&mut self, parts: &[&str], file_path: &str, prefix: &str) {
        let Some((head, tail)) = parts.split_first() else {
            return;
        };
        if tail.is_empty() {
            self.children.insert(
                format!("1:{head}"),
                DirNodeChild::File(file_path.to_string()),
            );
            return;
        }
        let dir_path = if prefix.is_empty() {
            (*head).to_string()
        } else {
            format!("{prefix}/{head}")
        };
        let entry = self.children.entry(format!("0:{head}")).or_insert_with(|| {
            DirNodeChild::Dir(DirBuilder::new((*head).to_string(), dir_path.clone()))
        });
        if let DirNodeChild::Dir(sub) = entry {
            sub.insert(tail, file_path, &dir_path);
        }
    }
}

fn compact_dir(mut dir: DirBuilder) -> DirBuilder {
    while dir.children.len() == 1 {
        let only_dir = matches!(dir.children.values().next(), Some(DirNodeChild::Dir(_)));
        if !only_dir {
            break;
        }
        let Some((_, DirNodeChild::Dir(sub))) = dir.children.pop_first() else {
            break;
        };
        dir.name = if dir.name.is_empty() {
            sub.name
        } else {
            format!("{}/{}", dir.name, sub.name)
        };
        dir.full_path = sub.full_path;
        dir.children = sub.children;
    }
    dir
}

fn into_tree_items_from_children(children: BTreeMap<String, DirNodeChild>) -> Vec<TreeItem> {
    children
        .into_values()
        .map(|child| match child {
            DirNodeChild::Dir(sub) => {
                let compacted = compact_dir(sub);
                let id = SharedString::from(format!("dir:{}", compacted.full_path));
                TreeItem::new(id, compacted.name)
                    .expanded(true)
                    .children(into_tree_items_from_children(compacted.children))
            }
            DirNodeChild::File(path) => {
                let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                TreeItem::new(SharedString::from(format!("file:{path}")), name)
            }
        })
        .collect()
}

pub(super) fn build_tutorial_file_tree_items(paths: &[String]) -> Vec<TreeItem> {
    let mut root = DirBuilder::new(String::new(), String::new());
    for path in paths {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        root.insert(&parts, path, "");
    }
    into_tree_items_from_children(root.children)
}

#[derive(Clone, Copy, Default)]
struct TreeEntryCounts {
    notes: usize,
    open_comments: usize,
}

struct DiffOverlaySet {
    annotations: Vec<DiffAnnotation>,
    gutter_markers: Vec<DiffGutterMarker>,
    decorations: Vec<DiffDecoration>,
}

fn note_diff_side(change_type: pb::FileChangeType, code_mode: TutorialCodeMode) -> DiffSide {
    if code_mode == TutorialCodeMode::Diff && change_type == pb::FileChangeType::Deleted {
        DiffSide::Original
    } else {
        DiffSide::Modified
    }
}

fn clamp_line_in_range(line: i32, min_line: i32, max_line: i32) -> usize {
    if max_line > 0 {
        line.clamp(min_line.max(1), max_line.max(min_line.max(1))) as usize
    } else {
        line.max(1) as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GutterLineKey {
    side: DiffSide,
    line: usize,
}

#[allow(clippy::too_many_arguments)]
fn build_overlays_for_file(
    notes: &[&TutorialNote],
    threads: &[&TutorialCommentThread],
    inline_composer: Option<&TutorialInlineComposerState>,
    target_key: &str,
    file_path: &str,
    change_type: pb::FileChangeType,
    code_mode: TutorialCodeMode,
    min_line: i32,
    max_line: i32,
    build_hidden: bool,
    palette: ThemePalette,
) -> DiffOverlaySet {
    let mut annotations = Vec::new();
    let mut gutter_markers = Vec::new();
    let mut decorations = Vec::new();
    let mut seen_gutter_lines: HashSet<GutterLineKey> = HashSet::new();

    for note in filter_visible_notes(notes, build_hidden) {
        if note.file_path != file_path {
            continue;
        }
        if max_line > 0 && !lines_overlap(min_line, max_line, note.start_line, note.end_line) {
            continue;
        }
        let side = note_diff_side(change_type, code_mode);
        let raw_anchor = note.end_line.max(note.start_line).max(1);
        let anchor_line = clamp_line_in_range(raw_anchor, min_line, max_line);
        let pos =
            DiffLinePosition::new(SharedString::from(file_path.to_string()), side, anchor_line);
        annotations.push(DiffAnnotation::line(
            ("ann-tut-note", note.id as u64),
            pos.clone(),
        ));

        if seen_gutter_lines.insert(GutterLineKey {
            side,
            line: anchor_line,
        }) {
            let label = super::note_category_style(note.category, palette).label;
            gutter_markers.push(
                DiffGutterMarker::new(("gutter-tut-note", note.id as u64), pos)
                    .with_label(format!("{label} note")),
            );
        }

        let start = clamp_line_in_range(note.start_line.max(1), min_line, max_line);
        let end = clamp_line_in_range(
            note.end_line.max(note.start_line).max(1),
            min_line,
            max_line,
        );
        let tint = match note.category {
            pb::TutorialNoteCategory::SkipRisk => palette.danger_bg,
            pb::TutorialNoteCategory::Gotcha => palette.warn_bg,
            pb::TutorialNoteCategory::Invariant => palette.ai_bg,
            pb::TutorialNoteCategory::Why | pb::TutorialNoteCategory::Unspecified => {
                palette.info_bg
            }
        };
        decorations.push(
            DiffDecoration::new(DiffLineRange::new(
                SharedString::from(file_path.to_string()),
                side,
                start,
                end,
            ))
            .with_background(tint),
        );
    }

    for thread in threads {
        let root = &thread.root;
        if root.file_path != file_path || root.side == pb::CommentSide::General {
            continue;
        }
        if code_mode != TutorialCodeMode::Diff && root.side == pb::CommentSide::Before {
            continue;
        }
        if max_line > 0 && !lines_overlap(min_line, max_line, root.start_line, root.end_line) {
            continue;
        }
        let side = if code_mode == TutorialCodeMode::Diff {
            tutorial_comment_side_to_diff(root.side)
        } else {
            DiffSide::Modified
        };
        let raw_anchor = root.end_line.max(root.start_line).max(1);
        let anchor_line = clamp_line_in_range(raw_anchor, min_line, max_line);
        let pos =
            DiffLinePosition::new(SharedString::from(file_path.to_string()), side, anchor_line);
        annotations.push(DiffAnnotation::line(
            ("ann-tut-comment", root.id as u64),
            pos.clone(),
        ));
        if seen_gutter_lines.insert(GutterLineKey {
            side,
            line: anchor_line,
        }) {
            gutter_markers.push(
                DiffGutterMarker::new(("gutter-tut-comment", root.id as u64), pos)
                    .with_label(format!("Question by {}", comment_author_label(root.author))),
            );
        }
    }

    if let Some(composer) = inline_composer
        && composer.target_key == target_key
        && composer.file_path == file_path
    {
        let side = if code_mode == TutorialCodeMode::Diff {
            tutorial_comment_side_to_diff(composer.side)
        } else {
            DiffSide::Modified
        };
        let line = clamp_line_in_range(
            composer.end_line.max(composer.start_line).max(1),
            min_line,
            max_line,
        );
        let pos = DiffLinePosition::new(SharedString::from(file_path.to_string()), side, line);
        annotations.push(DiffAnnotation::line(
            SharedString::from("ann-tut-composer"),
            pos,
        ));
    }

    DiffOverlaySet {
        annotations,
        gutter_markers,
        decorations,
    }
}

fn render_build_mode_veil(
    step_index: i32,
    section_id: &str,
    subtitle: &str,
    palette: ThemePalette,
    cx: &Context<TutorialDetailView>,
) -> gpui::Div {
    let view = cx.entity();
    surface_card(palette).border_color(palette.accent).child(
        v_flex().w_full().min_w_0().p(px(14.)).gap(px(8.)).child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(IconName::EyeOff, px(ICON_ROW), palette.accent))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child("Implementation hidden in Build Mode"),
                                )
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.fg_muted)
                                        .child(subtitle.to_string()),
                                ),
                        ),
                )
                .child(action_button(
                    ActionButtonSpec {
                        id: SharedString::from(format!("tut-reveal-{section_id}")),
                        label: Some("Reveal implementation".into()),
                        icon: Some(IconName::Eye),
                        variant: ActionVariant::Secondary,
                        size: ActionSize::Row,
                        disabled: false,
                        tooltip: None,
                        palette,
                    },
                    move |window, cx| {
                        view.update(cx, |this, cx| {
                            this.toggle_step_revealed(step_index, window, cx);
                        });
                    },
                )),
        ),
    )
}

fn collect_extra_guided_notes<'a>(
    rendered_sections: &[&TutorialSection],
    step_notes: &[&'a TutorialNote],
    build_hidden: bool,
) -> Vec<&'a TutorialNote> {
    let covered_notes = note_ids_rendered_in_sections(rendered_sections, step_notes);
    filter_visible_notes(step_notes, build_hidden)
        .into_iter()
        .filter(|n| !covered_notes.contains(&n.id))
        .collect()
}

impl TutorialDetailView {
    pub(super) fn render_step_diff_annotation(
        &self,
        ann: &DiffAnnotation,
        ann_prefix: &str,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        match ann.id() {
            ElementId::Name(name) if name == "ann-tut-composer" => {
                if let Some(composer) = &self.inline_composer {
                    let loc = if composer.end_line > composer.start_line {
                        format!(
                            "{}:{}-{}",
                            composer.file_path, composer.start_line, composer.end_line
                        )
                    } else {
                        format!("{}:{}", composer.file_path, composer.start_line)
                    };
                    let view = cx.entity();
                    let cancel_view = view.clone();
                    return composer_card(
                        ComposerCardSpec {
                            title: None,
                            location: Some(loc.into()),
                            header_hint: None,
                            footer_hint: Some("Cmd/Ctrl+Enter".into()),
                            submit_id: "tut-inline-submit".into(),
                            submit_label: "Ask".into(),
                            submit_icon: Some(IconName::Send),
                            submit_variant: ActionVariant::Primary,
                            button_size: ActionSize::Row,
                            disabled: self.busy,
                            palette,
                        },
                        &composer.input,
                        Some(ComposerCancelSpec {
                            id: "tut-inline-cancel".into(),
                            label: "Cancel".into(),
                            on_click: Box::new(move |_, cx| {
                                cancel_view.update(cx, |this, cx| {
                                    this.cancel_inline_composer(cx);
                                });
                            }),
                        }),
                        move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.submit_inline_question(window, cx);
                            });
                        },
                        window,
                        cx,
                    );
                }
            }
            ElementId::NamedInteger(name, raw_id) if name == "ann-tut-note" => {
                let nid = *raw_id as i64;
                if let Some(detail) = &self.detail
                    && let Some(note) = detail.notes.iter().find(|n| n.id == nid)
                {
                    return self
                        .render_note_card(&format!("{ann_prefix}-note-{nid}"), note, palette, cx)
                        .into_any_element();
                }
            }
            ElementId::NamedInteger(name, raw_id) if name == "ann-tut-comment" => {
                let cid = *raw_id as i64;
                if let Some(detail) = &self.detail
                    && let Some(thread) = detail.comments.iter().find(|t| t.root.id == cid)
                {
                    return self.render_comment_thread_card(
                        thread,
                        CommentCardOptions {
                            id_prefix: ann_prefix,
                            compact: true,
                            hide_code_snippet: false,
                            now: now_unix_secs(),
                        },
                        palette,
                        window,
                        cx,
                    );
                }
            }
            _ => {}
        }
        div().into_any_element()
    }

    pub(super) fn render_step_page(
        &self,
        detail: &TutorialDetailData,
        step: &TutorialStep,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let step_index = step.step_index;
        let next_completed = !step.completed;
        let step_revealed = self.is_step_revealed(step_index);
        let build_hidden = self.build_mode && !step_revealed;
        let sha = format_short_sha(&step.commit_sha);

        let step_files = self.cached_step_files(step_index);
        let files_loading = self.is_step_files_loading(step_index);
        let files_error = self.step_files_error(step_index);

        let step_notes: Vec<&TutorialNote> = detail
            .notes
            .iter()
            .filter(|n| n.step_index == step_index)
            .collect();
        let step_threads: Vec<&TutorialCommentThread> = detail
            .comments
            .iter()
            .filter(|t| t.root.step_index == step_index)
            .collect();

        let view = cx.entity();
        let mode_tabs = segmented_control(
            "tut-step-mode-tabs",
            TutorialCodeMode::ALL
                .iter()
                .map(|mode| SegmentOption::new(mode.label()))
                .collect(),
            self.code_mode.index(),
            palette,
            {
                let view = view.clone();
                move |idx, window, cx| {
                    view.update(cx, |this, cx| {
                        this.set_code_mode(TutorialCodeMode::from_index(idx), window, cx);
                    });
                }
            },
        );

        let sub_header = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .px(px(16.))
            .py(px(10.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(Metrics::TYPE_BODY))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(format!("Step {step_index}: {}", step.title)),
                    )
                    .when(!sha.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(4.))
                                .child(
                                    neutral_badge(format!("commit {sha}"), palette)
                                        .font_family(MONO_FONT),
                                )
                                .child(
                                    copy_button(
                                        "tut-step-copy-sha",
                                        step.commit_sha.clone(),
                                        ActionSize::Row,
                                        palette,
                                    )
                                    .tooltip("Copy commit SHA"),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .min_w_0()
                    .max_w_full()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(mode_tabs)
                    .when(self.build_mode, |el| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-step-reveal".into(),
                                label: Some(
                                    if step_revealed {
                                        "Hide implementation"
                                    } else {
                                        "Reveal implementation"
                                    }
                                    .into(),
                                ),
                                icon: Some(if step_revealed {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                }),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_step_revealed(step_index, window, cx);
                                });
                            },
                        ))
                    })
                    .when(self.code_mode != TutorialCodeMode::Guided, |el| {
                        let pane_layout = self.effective_pane_layout(window);
                        let drawer_visible = pane_layout.show_checks_drawer;
                        let can_open_drawer = min_required_pane_budget(false, false, true)
                            <= self.content_pane_budget(window);
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "tut-toggle-checks-drawer".into(),
                                label: Some("Checks & Q&A".into()),
                                icon: Some(IconName::PanelRight),
                                variant: if drawer_visible {
                                    ActionVariant::Secondary
                                } else {
                                    ActionVariant::Ghost
                                },
                                size: ActionSize::Standard,
                                disabled: !drawer_visible && !can_open_drawer,
                                tooltip: (!drawer_visible && !can_open_drawer)
                                    .then_some("Window too narrow to show checks drawer".into()),
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_checks_drawer(window, cx);
                                });
                            },
                        ))
                    })
                    .child(action_button(
                        ActionButtonSpec {
                            id: "tut-step-complete".into(),
                            label: Some(
                                if step.completed {
                                    "Completed"
                                } else {
                                    "Mark complete"
                                }
                                .into(),
                            ),
                            icon: Some(if step.completed {
                                IconName::CircleCheck
                            } else {
                                IconName::Check
                            }),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: self.busy,
                            tooltip: None,
                            palette,
                        },
                        move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.toggle_step_completed(step_index, next_completed, window, cx);
                            });
                        },
                    )),
            );

        let body = match self.code_mode {
            TutorialCodeMode::Guided => self.render_guided_step_body(
                step,
                step_files,
                files_loading,
                files_error,
                &step_notes,
                &step_threads,
                build_hidden,
                palette,
                window,
                cx,
            ),
            TutorialCodeMode::Diff | TutorialCodeMode::Full => self.render_split_step_workbench(
                detail,
                step,
                step_files,
                files_loading,
                files_error,
                &step_notes,
                &step_threads,
                build_hidden,
                palette,
                window,
                cx,
            ),
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_hidden()
            .child(sub_header)
            .child(body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_guided_step_body(
        &self,
        step: &TutorialStep,
        step_files: Option<&Vec<TutorialFile>>,
        files_loading: bool,
        files_error: Option<&str>,
        step_notes: &[&TutorialNote],
        step_threads: &[&TutorialCommentThread],
        build_hidden: bool,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let step_index = step.step_index;
        let mut content = v_flex().w_full().min_w_0().gap(px(16.));

        if !step.summary_md.trim().is_empty() {
            content = content.child(surface_card(palette).child(
                v_flex().w_full().min_w_0().p(px(14.)).child(markdown_view(
                    SharedString::from(format!("tut-step-summary-{step_index}")),
                    step.summary_md.clone(),
                    self.mermaid_plugin.clone(),
                    palette,
                )),
            ));
        }

        if let Some(visuals_el) = self.render_step_visuals(step_index, &step.visuals, palette, cx) {
            content = content.child(visuals_el);
        }

        if let Some(err) = files_error {
            let view = cx.entity();
            content = content.child(error_panel(
                "tut-step-files-error",
                err.to_string(),
                palette,
                Some(Box::new(move |window, cx| {
                    view.update(cx, |this, cx| {
                        this.reload_step_files(step_index, window, cx);
                    });
                })),
            ));
        }

        let mut covered_paths: HashSet<String> = HashSet::new();
        for (idx, sec) in step.sections.iter().enumerate() {
            if !sec.file_path.is_empty() {
                covered_paths.insert(sec.file_path.clone());
            }
            let sec_key = if sec.id.is_empty() {
                format!("idx-{idx}")
            } else {
                sec.id.clone()
            };
            content = content.child(self.render_guided_section_card(
                step_index,
                idx,
                sec,
                &sec_key,
                step_files,
                files_loading,
                step_notes,
                step_threads,
                build_hidden,
                palette,
                window,
                cx,
            ));
        }

        // Render step files omitted from explicit Guided sections so no code stays unreachable.
        let unreferenced_files: Vec<TutorialFile> = step_files
            .map(|files| {
                files
                    .iter()
                    .filter(|f| !covered_paths.contains(&f.path))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let unreferenced_sections: Vec<TutorialSection> = unreferenced_files
            .iter()
            .enumerate()
            .map(|(idx, file)| TutorialSection {
                id: format!("unref-{idx}"),
                title: format!("Additional file: {}", file.path),
                file_path: file.path.clone(),
                ..Default::default()
            })
            .collect();
        for (idx, synthetic) in unreferenced_sections.iter().enumerate() {
            let sec_key = format!("unref-{idx}-{}", synthetic.file_path);
            content = content.child(self.render_guided_section_card(
                step_index,
                step.sections.len() + idx,
                synthetic,
                &sec_key,
                step_files,
                false,
                step_notes,
                step_threads,
                build_hidden,
                palette,
                window,
                cx,
            ));
        }

        let mut rendered_sections: Vec<&TutorialSection> = step.sections.iter().collect();
        rendered_sections.extend(unreferenced_sections.iter());
        let extra_notes = collect_extra_guided_notes(&rendered_sections, step_notes, build_hidden);
        if !extra_notes.is_empty() {
            let mut extra_body = v_flex()
                .w_full()
                .min_w_0()
                .p(px(14.))
                .gap(px(8.))
                .child(section_header("Step Notes", None, palette));
            for note in extra_notes {
                extra_body = extra_body.child(self.render_note_card(
                    &format!("tut-extra-note-{step_index}-{}", note.id),
                    note,
                    palette,
                    cx,
                ));
            }
            content = content.child(surface_card(palette).child(extra_body));
        }

        if let Some(checks_el) = render_verification_checks(step, palette) {
            content = content.child(checks_el);
        }

        content = content.child(self.render_qa_panel(step_index, false, palette, window, cx));

        div()
            .id(SharedString::from(format!(
                "tut-guided-scroll-{step_index}"
            )))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .overflow_y_scroll()
            .overflow_x_hidden()
            .restrict_scroll_to_axis()
            .track_scroll(&self.guided_scroll_handle)
            .p(px(Metrics::PAGE_EDGE))
            .child(content)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_guided_section_card(
        &self,
        step_index: i32,
        idx: usize,
        sec: &TutorialSection,
        sec_key: &str,
        step_files: Option<&Vec<TutorialFile>>,
        files_loading: bool,
        step_notes: &[&TutorialNote],
        step_threads: &[&TutorialCommentThread],
        build_hidden: bool,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::Div {
        let loc = if sec.file_path.is_empty() {
            String::new()
        } else if sec.start_line > 0 && sec.end_line >= sec.start_line {
            format!("{}:{}-{}", sec.file_path, sec.start_line, sec.end_line)
        } else if sec.start_line > 0 {
            format!("{}:{}", sec.file_path, sec.start_line)
        } else {
            sec.file_path.clone()
        };
        let view = cx.entity();
        let hint_key = format!("{step_index}:{sec_key}");
        let hint_open = self.expanded_hints.contains(&hint_key);

        let mut card = v_flex().w_full().min_w_0().p(px(14.)).gap(px(10.)).child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(Metrics::TYPE_BODY))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(format!("{step_index}.{} {}", idx + 1, sec.title)),
                )
                .when(!loc.is_empty(), |el| {
                    let path_diff = sec.file_path.clone();
                    let path_full = sec.file_path.clone();
                    let start_l = sec.start_line.max(1);
                    let view_diff = view.clone();
                    let view_full = view.clone();
                    el.child(
                        h_flex()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                neutral_badge(loc, palette)
                                    .min_w_0()
                                    .max_w(px(280.))
                                    .font_family(MONO_FONT),
                            )
                            .child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!(
                                        "tut-sec-diff-{step_index}-{idx}"
                                    )),
                                    label: Some("Diff".into()),
                                    icon: None,
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_diff.update(cx, |this, cx| {
                                        this.open_section_in_mode(
                                            TutorialCodeMode::Diff,
                                            &path_diff,
                                            start_l,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: SharedString::from(format!(
                                        "tut-sec-full-{step_index}-{idx}"
                                    )),
                                    label: Some("Full".into()),
                                    icon: None,
                                    variant: ActionVariant::Ghost,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |window, cx| {
                                    view_full.update(cx, |this, cx| {
                                        this.open_section_in_mode(
                                            TutorialCodeMode::Full,
                                            &path_full,
                                            start_l,
                                            window,
                                            cx,
                                        );
                                    });
                                },
                            )),
                    )
                }),
        );

        if !sec.intro_md.trim().is_empty() {
            card = card.child(markdown_view(
                SharedString::from(format!("tut-sec-intro-{step_index}-{idx}")),
                sec.intro_md.clone(),
                self.mermaid_plugin.clone(),
                palette,
            ));
        }

        for (c_ix, callout) in sec.callouts.iter().enumerate() {
            let st = callout_kind_style(callout.kind, palette);
            card = card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(st.bg)
                    .border_1()
                    .border_color(st.border)
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .child(tone_badge(st.label, st.into()))
                            .when(!callout.title.is_empty(), |el| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child(callout.title.clone()),
                                )
                            }),
                    )
                    .child(markdown_view(
                        SharedString::from(format!("tut-sec-callout-{step_index}-{idx}-{c_ix}")),
                        callout.body_md.clone(),
                        self.mermaid_plugin.clone(),
                        palette,
                    )),
            );
        }

        if !sec.command.trim().is_empty() {
            card = card.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(Metrics::RADIUS_MD))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border_subtle)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .flex_1()
                            .min_w_0()
                            .child(lucide_icon(
                                IconName::Terminal,
                                px(ICON_MICRO),
                                palette.aqua,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg)
                                    .child(sec.command.clone()),
                            ),
                    )
                    .child(
                        div().flex_shrink_0().child(
                            copy_button(
                                format!("tut-sec-cmd-copy-{step_index}-{idx}"),
                                sec.command.clone(),
                                ActionSize::Row,
                                palette,
                            )
                            .tooltip("Copy command"),
                        ),
                    ),
            );
        }

        if !sec.hint_md.trim().is_empty() {
            let toggle_key = hint_key;
            let view_hint = view;
            card = card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.))
                    .child(disclosure_button(
                        SharedString::from(format!("tut-sec-hint-toggle-{step_index}-{idx}")),
                        hint_open,
                        if hint_open { "Hide hint" } else { "Show hint" },
                        palette,
                        move |_, cx| {
                            view_hint.update(cx, |this, cx| {
                                this.toggle_hint(toggle_key.clone(), cx);
                            });
                        },
                    ))
                    .when(hint_open, |el| {
                        el.child(
                            v_flex()
                                .w_full()
                                .min_w_0()
                                .p(px(10.))
                                .rounded(px(Metrics::RADIUS_MD))
                                .bg(palette.surface_2)
                                .border_1()
                                .border_color(palette.border_subtle)
                                .child(markdown_view(
                                    SharedString::from(format!(
                                        "tut-sec-hint-md-{step_index}-{idx}"
                                    )),
                                    sec.hint_md.clone(),
                                    self.mermaid_plugin.clone(),
                                    palette,
                                )),
                        )
                    }),
            );
        }

        if !sec.file_path.is_empty() {
            let matching_notes: Vec<&TutorialNote> = step_notes
                .iter()
                .copied()
                .filter(|n| {
                    n.file_path == sec.file_path
                        && lines_overlap(sec.start_line, sec.end_line, n.start_line, n.end_line)
                })
                .collect();
            let matching_threads: Vec<&TutorialCommentThread> = step_threads
                .iter()
                .copied()
                .filter(|t| {
                    t.root.file_path == sec.file_path
                        && t.root.side != pb::CommentSide::General
                        && t.root.side != pb::CommentSide::Before
                        && lines_overlap(
                            sec.start_line,
                            sec.end_line,
                            t.root.start_line,
                            t.root.end_line,
                        )
                })
                .collect();

            if build_hidden {
                card = card.child(render_build_mode_veil(
                    step_index,
                    &format!("{step_index}-{idx}"),
                    "Implement from the goal, hints, and checks above, then reveal when ready.",
                    palette,
                    cx,
                ));
                for note in filter_visible_notes(&matching_notes, true) {
                    card = card.child(self.render_note_card(
                        &format!("tut-build-skip-{step_index}-{idx}-{}", note.id),
                        note,
                        palette,
                        cx,
                    ));
                }
                let build_prefix = format!("tut-build-{step_index}-{idx}");
                for thread in matching_threads {
                    card = card.child(self.render_comment_thread_card(
                        thread,
                        CommentCardOptions {
                            id_prefix: &build_prefix,
                            compact: true,
                            hide_code_snippet: true,
                            now: now_unix_secs(),
                        },
                        palette,
                        window,
                        cx,
                    ));
                }
            } else if files_loading && step_files.is_none() {
                card = card.child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .p(px(10.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.surface_2)
                        .child(lucide_icon(
                            IconName::Loader,
                            px(ICON_MICRO),
                            palette.fg_muted,
                        ))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child("Loading step code slice..."),
                        ),
                );
            } else if let Some(file) =
                step_files.and_then(|files| files.iter().find(|f| f.path == sec.file_path))
            {
                let key = GuidedDiffKey {
                    step_index,
                    section_key: sec_key.to_string(),
                    start_line: sec.start_line,
                    end_line: sec.end_line,
                };
                if let Some(cached) = self.guided_diffs.get(&key) {
                    let overlays = build_overlays_for_file(
                        step_notes,
                        step_threads,
                        self.inline_composer.as_ref(),
                        sec_key,
                        &file.path,
                        file.change_type,
                        TutorialCodeMode::Guided,
                        sec.start_line,
                        sec.end_line,
                        false,
                        palette,
                    );
                    let has_composer = self
                        .inline_composer
                        .as_ref()
                        .is_some_and(|c| c.target_key == sec_key);
                    let extra_px = overlays.annotations.len() as f32 * 96.0
                        + if has_composer { 140.0 } else { 0.0 };
                    let diff_height = if cached.diff_state.read(cx).is_file_collapsed_at(0) {
                        let file_ann_px = overlays
                            .annotations
                            .iter()
                            .filter(|a| a.position().is_none())
                            .count() as f32
                            * 96.0;
                        (40.0 + file_ann_px).clamp(40.0, 560.0)
                    } else {
                        (56.0 + cached.line_count as f32 * 22.0 + extra_px).clamp(160.0, 560.0)
                    };

                    let file_change = file.change_type;
                    let added_lines = file.added_lines;
                    let deleted_lines = file.deleted_lines;
                    let range_badge = if sec.start_line > 0 && sec.end_line >= sec.start_line {
                        format!("L{}-{}", sec.start_line, sec.end_line)
                    } else {
                        String::new()
                    };
                    let entity_ann = cx.entity();
                    let entity_add = cx.entity();
                    let diff_state_gutter = cached.diff_state.clone();
                    let target_key_add = sec_key.to_string();
                    let slice_min_line = sec.start_line;
                    let slice_max_line = sec.end_line;

                    let diff_el = Diff::new(&cached.diff_state)
                        .size_full()
                        .min_h_0()
                        .line_number(true)
                        .syntax_highlight(true)
                        .soft_wrap(false)
                        .change_indicator(DiffChangeIndicator::Bars)
                        .hover_highlight(DiffHoverHighlight::Both)
                        .render_header_prefix(|df, _, cx| {
                            let pal = ThemePalette::for_mode(cx.theme().mode);
                            FileTypeIcon::for_path(df.path()).render(px(ICON_ROW), pal)
                        })
                        .render_header_suffix(move |_, _, cx| {
                            let pal = ThemePalette::for_mode(cx.theme().mode);
                            let ch = file_change_style(file_change, pal);
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .when(!range_badge.is_empty(), |el| {
                                    el.child(
                                        neutral_badge(range_badge.clone(), pal)
                                            .font_family(MONO_FONT),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .text_color(pal.ok)
                                        .child(format!("+{added_lines}")),
                                )
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .text_color(pal.danger)
                                        .child(format!("-{deleted_lines}")),
                                )
                                .child(tone_badge(ch.label, ch.into()))
                        })
                        .gutter_markers(overlays.gutter_markers)
                        .render_gutter_marker(move |marker, _, cx| {
                            let pal = ThemePalette::for_mode(cx.theme().mode);
                            let is_note = matches!(
                                marker.id(),
                                ElementId::NamedInteger(name, _) if name == "gutter-tut-note"
                            );
                            let (icon, color) = if is_note {
                                (IconName::Info, pal.info)
                            } else {
                                (IconName::MessageSquare, pal.warn)
                            };
                            let marker_pos = marker.position().clone();
                            let ds = diff_state_gutter.clone();
                            Button::new(marker.id().clone())
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(icon, px(ICON_MICRO), color))
                                .tooltip(marker.label().clone())
                                .on_click(move |_, _, cx| {
                                    ds.update(cx, |s, cx| {
                                        s.scroll_to_line(marker_pos.clone(), cx);
                                    });
                                })
                        })
                        .decorations(overlays.decorations)
                        .annotations(overlays.annotations)
                        .render_annotation({
                            let ann_prefix = format!("tut-ann-{step_index}-{sec_key}");
                            move |ann, window, cx| {
                                let pal = ThemePalette::for_mode(cx.theme().mode);
                                entity_ann.update(cx, |this, cx| {
                                    this.render_step_diff_annotation(
                                        ann,
                                        &ann_prefix,
                                        pal,
                                        window,
                                        cx,
                                    )
                                })
                            }
                        })
                        .on_add_annotation(move |range, window, cx| {
                            let key = target_key_add.clone();
                            entity_add.update(cx, |this, cx| {
                                this.open_inline_composer(
                                    step_index,
                                    range,
                                    key,
                                    slice_min_line,
                                    slice_max_line,
                                    window,
                                    cx,
                                );
                            });
                        });

                    card = card.child(
                        div()
                            .w_full()
                            .h(px(diff_height))
                            .min_h_0()
                            .rounded(px(Metrics::RADIUS_MD))
                            .border_1()
                            .border_color(palette.border)
                            .overflow_hidden()
                            .child(diff_el),
                    );
                }
            }
        }

        if !build_hidden && !sec.after_md.trim().is_empty() {
            card = card.child(markdown_view(
                SharedString::from(format!("tut-sec-after-{step_index}-{idx}")),
                sec.after_md.clone(),
                self.mermaid_plugin.clone(),
                palette,
            ));
        }

        surface_card(palette).child(card)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_split_step_workbench(
        &self,
        detail: &TutorialDetailData,
        step: &TutorialStep,
        step_files: Option<&Vec<TutorialFile>>,
        files_loading: bool,
        files_error: Option<&str>,
        step_notes: &[&TutorialNote],
        step_threads: &[&TutorialCommentThread],
        build_hidden: bool,
        palette: ThemePalette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let step_index = step.step_index;
        let query = self
            .file_filter_input
            .read(cx)
            .value()
            .trim()
            .to_ascii_lowercase();
        let active_metas = self.step_file_metas(detail, step_index);
        let filtered_metas: Vec<&TutorialFileMeta> = active_metas
            .iter()
            .copied()
            .filter(|m| query.is_empty() || m.path.to_ascii_lowercase().contains(&query))
            .collect();

        let mut tree_info: HashMap<String, pb::FileChangeType> = HashMap::new();
        let mut counts_by_file: HashMap<String, TreeEntryCounts> = HashMap::new();
        for m in &filtered_metas {
            tree_info.insert(m.path.clone(), m.change_type);
        }
        for n in step_notes {
            if tree_info.contains_key(&n.file_path) {
                counts_by_file.entry(n.file_path.clone()).or_default().notes += 1;
            }
        }
        for t in step_threads {
            if t.root.status == pb::CommentStatus::Open && tree_info.contains_key(&t.root.file_path)
            {
                counts_by_file
                    .entry(t.root.file_path.clone())
                    .or_default()
                    .open_comments += 1;
            }
        }

        let selected_path = self
            .selected_file_path
            .clone()
            .or_else(|| filtered_metas.first().map(|m| m.path.clone()));
        let view = cx.entity();
        let entity_tree = view.clone();

        let pane_layout = self.effective_pane_layout(window);
        let left_tree = pane_layout.files_pane.map(|files_pane_w| {
            let view_clear = view.clone();
            v_flex()
                .w(px(files_pane_w))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(palette.surface)
                .border_r_1()
                .border_color(palette.border)
                .p(px(8.))
                .gap(px(8.))
                .child(tree_filter_field(
                    "tut-file-filter-clear",
                    &self.file_filter_input,
                    !query.is_empty(),
                    palette,
                    move |window, cx| {
                        view_clear.update(cx, |this, cx| {
                            this.file_filter_input.update(cx, |input, cx| {
                                input.clean(window, cx);
                            });
                        });
                    },
                ))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(tree(
                            &self.tree_state,
                            move |ix, entry: &TreeEntry, selected, _, cx| {
                                let pal = ThemePalette::for_mode(cx.theme().mode);
                                let item = entry.item();
                                let id_str = item.id.as_ref();
                                if let Some(path) = id_str.strip_prefix("file:") {
                                    let click_path = path.to_string();
                                    let entity_click = entity_tree.clone();
                                    let info = tree_info.get(path).copied();
                                    let ch =
                                        info.map(|ct| file_change_style(ct, pal)).unwrap_or_else(
                                            || file_change_style(pb::FileChangeType::Modified, pal),
                                        );
                                    let counts =
                                        counts_by_file.get(path).copied().unwrap_or_default();
                                    let tip_path = SharedString::from(click_path.clone());
                                    let indent = 8.0 + entry.depth() as f32 * 16.0;
                                    ListItem::new(SharedString::from(format!("tut-tree-row-{ix}")))
                                        .selected(selected)
                                        .h(px(28.))
                                        .py(px(0.))
                                        .pl(px(indent))
                                        .pr(px(8.))
                                        .rounded(px(Metrics::RADIUS_MD))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip_path.clone()).build(window, cx)
                                        })
                                        .on_click(move |_, window, cx| {
                                            entity_click.update(cx, |this, cx| {
                                                this.select_file_by_path(&click_path, window, cx);
                                            });
                                        })
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(6.))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .child(
                                                            FileTypeIcon::for_path(path)
                                                                .render(px(14.), pal),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_size(px(Metrics::TYPE_DESC))
                                                                .font_weight(
                                                                    gpui::FontWeight::MEDIUM,
                                                                )
                                                                .truncate()
                                                                .text_color(if selected {
                                                                    pal.fg
                                                                } else {
                                                                    pal.fg_muted
                                                                })
                                                                .child(item.label.clone()),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap(px(4.))
                                                        .when(counts.notes > 0, |row| {
                                                            row.child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap(px(2.))
                                                                    .child(lucide_icon(
                                                                        IconName::Info,
                                                                        px(ICON_MICRO),
                                                                        pal.info,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(
                                                                                Metrics::TYPE_DESC,
                                                                            ))
                                                                            .font_family(MONO_FONT)
                                                                            .text_color(pal.info)
                                                                            .child(format!(
                                                                                "{}",
                                                                                counts.notes
                                                                            )),
                                                                    ),
                                                            )
                                                        })
                                                        .when(counts.open_comments > 0, |row| {
                                                            row.child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap(px(2.))
                                                                    .child(lucide_icon(
                                                                        IconName::MessageSquare,
                                                                        px(ICON_MICRO),
                                                                        pal.warn,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(
                                                                                Metrics::TYPE_DESC,
                                                                            ))
                                                                            .font_family(MONO_FONT)
                                                                            .text_color(pal.warn)
                                                                            .child(format!(
                                                                                "{}",
                                                                                counts
                                                                                    .open_comments
                                                                            )),
                                                                    ),
                                                            )
                                                        })
                                                        .child(
                                                            div()
                                                                .w(px(16.))
                                                                .flex()
                                                                .justify_center()
                                                                .text_size(px(Metrics::TYPE_META))
                                                                .font_family(MONO_FONT)
                                                                .font_weight(
                                                                    gpui::FontWeight::MEDIUM,
                                                                )
                                                                .text_color(ch.fg)
                                                                .child(ch.label),
                                                        ),
                                                ),
                                        )
                                } else {
                                    let dir_prefix =
                                        item.id.as_ref().strip_prefix("dir:").unwrap_or("");
                                    let tip_dir = SharedString::from(dir_prefix.to_string());
                                    let mut dir_counts = TreeEntryCounts::default();
                                    for (p, c) in &counts_by_file {
                                        if dir_prefix.is_empty()
                                            || p.starts_with(&format!("{dir_prefix}/"))
                                        {
                                            dir_counts.notes += c.notes;
                                            dir_counts.open_comments += c.open_comments;
                                        }
                                    }
                                    let indent = 8.0 + entry.depth() as f32 * 16.0;
                                    ListItem::new(SharedString::from(format!("tut-tree-dir-{ix}")))
                                        .selected(selected)
                                        .h(px(28.))
                                        .py(px(0.))
                                        .pl(px(indent))
                                        .pr(px(8.))
                                        .rounded(px(Metrics::RADIUS_MD))
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(tip_dir.clone()).build(window, cx)
                                        })
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(6.))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .child(lucide_icon(
                                                            if entry.is_expanded() {
                                                                IconName::ChevronDown
                                                            } else {
                                                                IconName::ChevronRight
                                                            },
                                                            px(13.),
                                                            pal.fg_subtle,
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_size(px(Metrics::TYPE_DESC))
                                                                .font_weight(
                                                                    gpui::FontWeight::MEDIUM,
                                                                )
                                                                .truncate()
                                                                .text_color(if selected {
                                                                    pal.fg
                                                                } else {
                                                                    pal.fg_muted
                                                                })
                                                                .child(item.label.clone()),
                                                        ),
                                                )
                                                .child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap(px(4.))
                                                        .when(dir_counts.notes > 0, |row| {
                                                            row.child(
                                                                h_flex()
                                                                    .items_center()
                                                                    .gap(px(2.))
                                                                    .child(lucide_icon(
                                                                        IconName::Info,
                                                                        px(ICON_MICRO),
                                                                        pal.info,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_size(px(
                                                                                Metrics::TYPE_DESC,
                                                                            ))
                                                                            .font_family(MONO_FONT)
                                                                            .text_color(pal.info)
                                                                            .child(format!(
                                                                                "{}",
                                                                                dir_counts.notes
                                                                            )),
                                                                    ),
                                                            )
                                                        })
                                                        .when(
                                                            dir_counts.notes == 0
                                                                && dir_counts.open_comments > 0,
                                                            |row| {
                                                                row.child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap(px(2.))
                                                                        .child(lucide_icon(
                                                                            IconName::MessageSquare,
                                                                            px(ICON_MICRO),
                                                                            pal.warn,
                                                                        ))
                                                                        .child(
                                                                            div()
                                                                                .text_size(px(
                                                                                    Metrics::TYPE_DESC,
                                                                                ))
                                                                                .font_family(MONO_FONT)
                                                                                .text_color(pal.warn)
                                                                                .child(format!(
                                                                                    "{}",
                                                                                    dir_counts
                                                                                        .open_comments
                                                                                )),
                                                                        ),
                                                                )
                                                            },
                                                        ),
                                                ),
                                        )
                                }
                            },
                        )),
                )
        });

        let selected_meta = selected_path
            .as_deref()
            .and_then(|sel| active_metas.iter().find(|m| m.path == sel));
        let selected_file = selected_path
            .as_deref()
            .and_then(|sel| step_files.and_then(|files| files.iter().find(|f| f.path == sel)));

        let diff_empty = self.diff_state.read(cx).files().is_empty();
        let diff_synced = self.active_diff_is_synced(selected_path.as_deref());
        let diff_ready = files_error.is_none()
            && !build_hidden
            && selected_file.is_some()
            && diff_synced
            && !diff_empty;
        let diff_toolbar = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child({
                        let files_visible = pane_layout.files_pane.is_some();
                        let can_open_files = min_required_pane_budget(false, true, false)
                            <= self.content_pane_budget(window);
                        action_button(
                            ActionButtonSpec {
                                id: "tut-toggle-files-pane".into(),
                                label: Some(
                                    if files_visible { "Hide files" } else { "Files" }.into(),
                                ),
                                icon: Some(if files_visible {
                                    IconName::PanelLeftClose
                                } else {
                                    IconName::PanelLeftOpen
                                }),
                                variant: if files_visible {
                                    ActionVariant::Secondary
                                } else {
                                    ActionVariant::Ghost
                                },
                                size: ActionSize::Standard,
                                disabled: !files_visible && !can_open_files,
                                tooltip: (!files_visible && !can_open_files)
                                    .then_some("Window too narrow to show files pane".into()),
                                palette,
                            },
                            {
                                let view = view.clone();
                                move |window, cx| {
                                    view.update(cx, |this, cx| this.toggle_files_pane(window, cx));
                                }
                            },
                        )
                    })
                    .when(self.code_mode == TutorialCodeMode::Diff, |el| {
                        let view_mode = view.clone();
                        let view_ctx = view.clone();
                        let view_prev = view.clone();
                        let view_next = view.clone();
                        el.child(segmented_control(
                            "tut-diff-mode",
                            vec![SegmentOption::new("Unified"), SegmentOption::new("Split")],
                            usize::from(self.diff_mode == DiffMode::Split),
                            palette,
                            move |idx, _, cx| {
                                view_mode.update(cx, |this, cx| {
                                    this.set_diff_mode(
                                        if idx == 1 {
                                            DiffMode::Split
                                        } else {
                                            DiffMode::Unified
                                        },
                                        cx,
                                    );
                                });
                            },
                        ))
                        .child(segmented_control(
                            "tut-diff-context",
                            vec![SegmentOption::new("Hunks"), SegmentOption::new("Full")],
                            usize::from(self.show_full_context),
                            palette,
                            move |idx, window, cx| {
                                view_ctx.update(cx, |this, cx| {
                                    let want_full = idx == 1;
                                    if this.show_full_context != want_full {
                                        this.toggle_full_context(window, cx);
                                    }
                                });
                            },
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "tut-diff-prev-hunk".into(),
                                label: None,
                                icon: Some(IconName::ChevronUp),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: !diff_ready,
                                tooltip: Some("Previous change".into()),
                                palette,
                            },
                            move |_, cx| {
                                view_prev.update(cx, |this, cx| {
                                    if !this.is_step_diff_ready(step_index, None, cx) {
                                        return;
                                    }
                                    this.pending_diff_target = None;
                                    this.diff_state.update(cx, |s, cx| s.previous_change(cx));
                                });
                            },
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "tut-diff-next-hunk".into(),
                                label: None,
                                icon: Some(IconName::ChevronDown),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: !diff_ready,
                                tooltip: Some("Next change".into()),
                                palette,
                            },
                            move |_, cx| {
                                view_next.update(cx, |this, cx| {
                                    if !this.is_step_diff_ready(step_index, None, cx) {
                                        return;
                                    }
                                    this.pending_diff_target = None;
                                    this.diff_state.update(cx, |s, cx| s.next_change(cx));
                                });
                            },
                        ))
                    }),
            )
            .when_some(selected_meta, |el, meta| {
                let ch = file_change_style(meta.change_type, palette);
                el.child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_muted)
                                .child(meta.path.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_family(MONO_FONT)
                                .text_color(palette.ok)
                                .child(format!("+{}", meta.added_lines)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .font_family(MONO_FONT)
                                .text_color(palette.danger)
                                .child(format!("-{}", meta.deleted_lines)),
                        )
                        .child(tone_badge(ch.label, ch.into())),
                )
            });

        let center_body = if let Some(err) = files_error {
            let view_retry = view;
            div()
                .flex_1()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(error_panel(
                    "tut-split-files-error",
                    err.to_string(),
                    palette,
                    Some(Box::new(move |window, cx| {
                        view_retry.update(cx, |this, cx| {
                            this.reload_step_files(step_index, window, cx);
                        });
                    })),
                ))
                .into_any_element()
        } else if build_hidden {
            let mut hidden_col = v_flex().w_full().min_w_0().gap(px(12.)).child(
                render_build_mode_veil(
                    step_index,
                    &format!("split-{step_index}"),
                    "Switch to Guided mode for goals and hints, or reveal this step when ready.",
                    palette,
                    cx,
                ),
            );
            if let Some(sel) = selected_path.as_deref() {
                for note in step_notes.iter().copied().filter(|n| {
                    n.file_path == sel && n.category == pb::TutorialNoteCategory::SkipRisk
                }) {
                    hidden_col = hidden_col.child(self.render_note_card(
                        &format!("tut-split-skip-{step_index}-{}", note.id),
                        note,
                        palette,
                        cx,
                    ));
                }
                let split_prefix = format!("tut-split-build-{step_index}");
                for thread in step_threads
                    .iter()
                    .copied()
                    .filter(|t| t.root.file_path == sel)
                {
                    hidden_col = hidden_col.child(self.render_comment_thread_card(
                        thread,
                        CommentCardOptions {
                            id_prefix: &split_prefix,
                            compact: true,
                            hide_code_snippet: true,
                            now: now_unix_secs(),
                        },
                        palette,
                        window,
                        cx,
                    ));
                }
            }
            div()
                .id(SharedString::from(format!(
                    "tut-split-hidden-scroll-{step_index}"
                )))
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_x_hidden()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .p(px(Metrics::PAGE_EDGE))
                .child(hidden_col)
                .into_any_element()
        } else if files_loading && step_files.is_none() {
            div()
                .flex_1()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::Loader,
                    "Loading step files",
                    "Fetching step files from the server...",
                    None,
                    palette,
                )))
                .into_any_element()
        } else if let (Some(sel_path), Some(file)) = (selected_path.as_deref(), selected_file)
            && diff_synced
            && !diff_empty
        {
            let overlays = build_overlays_for_file(
                step_notes,
                step_threads,
                self.inline_composer.as_ref(),
                "main",
                sel_path,
                file.change_type,
                self.code_mode,
                0,
                0,
                false,
                palette,
            );
            let entity_ann = view.clone();
            let entity_add = view;
            let diff_state_gutter = self.diff_state.clone();
            let ch_style = file_change_style(file.change_type, palette);
            let added_lines = file.added_lines;
            let deleted_lines = file.deleted_lines;

            Diff::new(&self.diff_state)
                .flex_1()
                .min_h_0()
                .size_full()
                .line_number(true)
                .syntax_highlight(true)
                .soft_wrap(false)
                .change_indicator(DiffChangeIndicator::Bars)
                .hover_highlight(DiffHoverHighlight::Both)
                .render_header_prefix(|df, _, cx| {
                    let pal = ThemePalette::for_mode(cx.theme().mode);
                    FileTypeIcon::for_path(df.path()).render(px(ICON_ROW), pal)
                })
                .render_header_suffix(move |_, _, cx| {
                    let pal = ThemePalette::for_mode(cx.theme().mode);
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(pal.ok)
                                .child(format!("+{added_lines}")),
                        )
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(pal.danger)
                                .child(format!("-{deleted_lines}")),
                        )
                        .child(tone_badge(ch_style.label, ch_style.into()))
                })
                .gutter_markers(overlays.gutter_markers)
                .render_gutter_marker(move |marker, _, cx| {
                    let pal = ThemePalette::for_mode(cx.theme().mode);
                    let is_note = matches!(
                        marker.id(),
                        ElementId::NamedInteger(name, _) if name == "gutter-tut-note"
                    );
                    let (icon, color) = if is_note {
                        (IconName::Info, pal.info)
                    } else {
                        (IconName::MessageSquare, pal.warn)
                    };
                    let marker_pos = marker.position().clone();
                    let ds = diff_state_gutter.clone();
                    Button::new(marker.id().clone())
                        .ghost()
                        .xsmall()
                        .icon(lucide_icon(icon, px(ICON_MICRO), color))
                        .tooltip(marker.label().clone())
                        .on_click(move |_, _, cx| {
                            ds.update(cx, |s, cx| {
                                s.scroll_to_line(marker_pos.clone(), cx);
                            });
                        })
                })
                .decorations(overlays.decorations)
                .annotations(overlays.annotations)
                .render_annotation(move |ann, window, cx| {
                    let pal = ThemePalette::for_mode(cx.theme().mode);
                    entity_ann.update(cx, |this, cx| {
                        this.render_step_diff_annotation(ann, "tut-ann-split", pal, window, cx)
                    })
                })
                .on_add_annotation(move |range, window, cx| {
                    entity_add.update(cx, |this, cx| {
                        this.open_inline_composer(
                            step_index,
                            range,
                            "main".to_string(),
                            0,
                            0,
                            window,
                            cx,
                        );
                    });
                })
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::FileCode,
                    "No file selected",
                    "Select a step file on the left to inspect code and annotations.",
                    None,
                    palette,
                )))
                .into_any_element()
        };

        let center_pane = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .overflow_hidden()
            .child(diff_toolbar)
            .child(center_body);

        let checks_drawer = pane_layout.show_checks_drawer.then(|| {
            let mut col = v_flex().w_full().min_w_0().gap(px(12.));
            if let Some(checks) = render_verification_checks(step, palette) {
                col = col.child(checks);
            }
            col = col.child(self.render_qa_panel(step_index, false, palette, window, cx));

            div()
                .id(SharedString::from(format!(
                    "tut-drawer-scroll-{step_index}"
                )))
                .w(px(TUTORIAL_CHECKS_DRAWER_W))
                .flex_shrink_0()
                .h_full()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .restrict_scroll_to_axis()
                .bg(palette.bg)
                .border_l_1()
                .border_color(palette.border)
                .p(px(14.))
                .child(col)
        });

        let view_files_start = cx.entity();
        let view_files_reset = cx.entity();
        let files_dragging = self
            .resizing_pane
            .is_some_and(|r| r.target == TutorialResizeTarget::FilesPane);

        h_flex()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .when_some(left_tree, |el, tree_pane| el.child(tree_pane))
            .child(center_pane)
            .when_some(checks_drawer, |el, drawer| el.child(drawer))
            .when_some(pane_layout.files_pane, |el, files_pane_w| {
                el.child(vertical_resize_handle(
                    "tut-files-resize-handle",
                    ResizeHandleAnchor::Left(files_pane_w),
                    files_dragging,
                    palette,
                    move |start_x, window, cx| {
                        view_files_start.update(cx, |this, cx| {
                            let layout = this.effective_pane_layout(window);
                            let effective_w = layout.files_pane.unwrap_or(this.files_pane_width);
                            this.resizing_pane = Some(TutorialPaneResize {
                                target: TutorialResizeTarget::FilesPane,
                                drag: PaneResizeDrag {
                                    start_x,
                                    start_width: effective_w,
                                },
                                locked_rail: layout.curriculum_rail.map(|rail_width| {
                                    super::detail::ConstrainedRailCap {
                                        rail_width,
                                        side_budget: layout.side_budget,
                                    }
                                }),
                            });
                            cx.notify();
                        });
                    },
                    move |_, cx| {
                        view_files_reset.update(cx, |this, cx| {
                            this.files_pane_width = TUTORIAL_FILES_PANE_DEFAULT_W;
                            this.constrained_rail_cap = None;
                            this.last_resized_pane = Some(TutorialResizeTarget::FilesPane);
                            if this
                                .resizing_pane
                                .is_some_and(|r| r.target == TutorialResizeTarget::FilesPane)
                            {
                                this.resizing_pane = None;
                            }
                            cx.notify();
                        });
                    },
                ))
            })
            .into_any_element()
    }
}

fn render_verification_checks(step: &TutorialStep, palette: ThemePalette) -> Option<gpui::Div> {
    if step.checks.is_empty() {
        return None;
    }
    let mut table = v_flex().w_full().min_w_0().gap(px(8.));
    for (idx, check) in step.checks.iter().enumerate() {
        let (label, tone) = if check.passed {
            ("pass", palette.ok_tone())
        } else {
            ("fail", palette.danger_tone())
        };
        table = table.child(
            v_flex()
                .w_full()
                .min_w_0()
                .p(px(10.))
                .rounded(px(Metrics::RADIUS_MD))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border_subtle)
                .gap(px(6.))
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .flex_1()
                                .min_w_0()
                                .child(tone_badge(label, tone).font_family(MONO_FONT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg)
                                        .child(check.command.clone()),
                                ),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                copy_button(
                                    format!("tut-check-cmd-{}-{idx}", step.step_index),
                                    check.command.clone(),
                                    ActionSize::Row,
                                    palette,
                                )
                                .tooltip("Copy check command"),
                            ),
                        ),
                )
                .when(!check.output_excerpt.trim().is_empty(), |el| {
                    el.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .justify_between()
                            .gap(px(6.))
                            .p(px(8.))
                            .rounded(px(Metrics::RADIUS_SM))
                            .bg(palette.bg)
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "tut-check-out-scroll-{}-{idx}",
                                        step.step_index
                                    )))
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_x_scroll()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg_muted)
                                    .child(check.output_excerpt.clone()),
                            )
                            .child(
                                div().flex_shrink_0().child(
                                    copy_button(
                                        format!("tut-check-out-{}-{idx}", step.step_index),
                                        check.output_excerpt.clone(),
                                        ActionSize::Row,
                                        palette,
                                    )
                                    .tooltip("Copy output"),
                                ),
                            ),
                    )
                }),
        );
    }

    Some(
        surface_card(palette).child(
            v_flex()
                .w_full()
                .min_w_0()
                .p(px(14.))
                .gap(px(10.))
                .child(section_header("Verification Checks", None, palette))
                .child(table),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_note(
        id: i64,
        file_path: &str,
        start_line: i32,
        end_line: i32,
        category: pb::TutorialNoteCategory,
    ) -> TutorialNote {
        TutorialNote {
            id,
            tutorial_id: "tut_test".to_string(),
            step_index: 1,
            file_path: file_path.to_string(),
            start_line,
            end_line,
            order_index: id as i32,
            category,
            body_md: format!("Note {id}"),
            references: Vec::new(),
            created_at: None,
        }
    }

    #[test]
    fn guided_extra_notes_keep_out_of_range_and_skip_unreferenced_synthetic_duplicates() {
        let covered_sec = TutorialSection {
            id: "sec-1".to_string(),
            title: "Core slice".to_string(),
            file_path: "src/a.rs".to_string(),
            start_line: 10,
            end_line: 20,
            ..Default::default()
        };
        let unref_sec = TutorialSection {
            id: "unref-0".to_string(),
            title: "Additional file".to_string(),
            file_path: "src/extra.rs".to_string(),
            start_line: 0,
            end_line: 0,
            ..Default::default()
        };

        let n_in_sec = sample_note(1, "src/a.rs", 12, 14, pb::TutorialNoteCategory::Why);
        let n_out_of_sec = sample_note(2, "src/a.rs", 50, 60, pb::TutorialNoteCategory::Why);
        let n_skip_out = sample_note(3, "src/a.rs", 70, 75, pb::TutorialNoteCategory::SkipRisk);
        let n_extra_file = sample_note(4, "src/extra.rs", 3, 4, pb::TutorialNoteCategory::Gotcha);
        let all_notes = [&n_in_sec, &n_out_of_sec, &n_skip_out, &n_extra_file];

        let with_synthetic = [&covered_sec, &unref_sec];
        let guided_ids: Vec<i64> = collect_extra_guided_notes(&with_synthetic, &all_notes, false)
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(guided_ids, vec![2, 3]);

        let build_ids: Vec<i64> = collect_extra_guided_notes(&with_synthetic, &all_notes, true)
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(build_ids, vec![3]);

        let without_synthetic = [&covered_sec];
        let before_files_ids: Vec<i64> =
            collect_extra_guided_notes(&without_synthetic, &all_notes, false)
                .into_iter()
                .map(|n| n.id)
                .collect();
        assert_eq!(before_files_ids, vec![2, 3, 4]);
    }
}
