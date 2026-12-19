use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::clipboard::Clipboard;
use gpui_component::input::{Input, Textarea};
use gpui_component::list::ListItem;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::text::TextView;
use gpui_component::tree::{TreeEntry, TreeItem, tree};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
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
use crate::ui::review::badges::{file_change_style, now_unix_secs, status_pill, tone_pill};

use super::detail::{GuidedDiffKey, TutorialDetailView, TutorialInlineComposerState};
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

fn render_indent_guides(depth: usize, palette: ThemePalette) -> gpui::Div {
    let mut guides = h_flex().items_center().flex_shrink_0();
    for _ in 0..depth {
        guides = guides.child(
            div()
                .w(px(12.))
                .h(px(20.))
                .flex()
                .items_center()
                .pl(px(5.))
                .child(div().w(px(1.)).h_full().bg(palette.border.opacity(0.6))),
        );
    }
    guides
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
    v_flex()
        .p(px(14.))
        .rounded(px(8.))
        .bg(palette.surface_2)
        .border_1()
        .border_color(palette.accent)
        .gap(px(8.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(IconName::EyeOff, px(ICON_ROW), palette.accent))
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child("Implementation hidden in Build Mode"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(subtitle.to_string()),
                                ),
                        ),
                )
                .child(
                    Button::new(SharedString::from(format!("tut-reveal-{section_id}")))
                        .primary()
                        .xsmall()
                        .icon(IconName::Eye)
                        .label("Reveal implementation")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_step_revealed(step_index, window, cx);
                        })),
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
                    return v_flex()
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.accent)
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.accent)
                                        .child(format!("Ask question on {loc}")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_subtle)
                                        .child("Cmd/Ctrl+Enter to post"),
                                ),
                        )
                        .child(Textarea::new(&composer.input).disabled(self.busy))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap(px(6.))
                                .child(
                                    Button::new("tut-inline-cancel")
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_inline_composer(cx);
                                        })),
                                )
                                .child(
                                    Button::new("tut-inline-submit")
                                        .primary()
                                        .xsmall()
                                        .label("Ask")
                                        .disabled(self.busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_inline_question(window, cx);
                                        })),
                                ),
                        )
                        .into_any_element();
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

        let mode_tabs = TutorialCodeMode::ALL
            .iter()
            .fold(
                TabBar::new("tut-step-mode-tabs")
                    .segmented()
                    .small()
                    .selected_index(self.code_mode.index()),
                |bar, mode| bar.child(Tab::new().label(mode.label())),
            )
            .on_click(cx.listener(|this, &idx, window, cx| {
                this.set_code_mode(TutorialCodeMode::from_index(idx), window, cx);
            }));

        let sub_header = h_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .px(px(18.))
            .py(px(10.))
            .bg(palette.surface_2)
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(format!("Step {step_index}: {}", step.title)),
                    )
                    .when(!sha.is_empty(), |el| {
                        el.child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .child(
                                    tone_pill(
                                        format!("commit {sha}"),
                                        palette.surface,
                                        palette.border,
                                        palette.fg_muted,
                                    )
                                    .font_family(MONO_FONT),
                                )
                                .child(
                                    Clipboard::new("tut-step-copy-sha")
                                        .value(step.commit_sha.clone())
                                        .tooltip("Copy commit SHA"),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .flex_wrap()
                    .child(mode_tabs)
                    .when(self.build_mode, |el| {
                        el.child(
                            Button::new("tut-step-reveal")
                                .outline()
                                .xsmall()
                                .icon(if step_revealed {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                })
                                .label(if step_revealed {
                                    "Hide implementation"
                                } else {
                                    "Reveal implementation"
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toggle_step_revealed(step_index, window, cx);
                                })),
                        )
                    })
                    .when(self.code_mode != TutorialCodeMode::Guided, |el| {
                        el.child(
                            Button::new("tut-toggle-checks-drawer")
                                .xsmall()
                                .icon(IconName::PanelRight)
                                .label("Checks & Q&A")
                                .when(self.checks_drawer_open, ButtonVariants::primary)
                                .when(!self.checks_drawer_open, Button::outline)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_checks_drawer(window.viewport_size().width, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("tut-step-complete")
                            .xsmall()
                            .icon(if step.completed {
                                IconName::CircleCheck
                            } else {
                                IconName::Check
                            })
                            .label(if step.completed {
                                "Completed"
                            } else {
                                "Mark complete"
                            })
                            .when(step.completed, ButtonVariants::success)
                            .when(!step.completed, Button::outline)
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.toggle_step_completed(step_index, next_completed, window, cx);
                            })),
                    ),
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
        cx: &Context<Self>,
    ) -> AnyElement {
        let step_index = step.step_index;
        let mut content = v_flex().w_full().min_w_0().max_w(px(1120.)).gap(px(16.));

        if !step.summary_md.trim().is_empty() {
            content = content.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .p(px(14.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        TextView::markdown(
                            SharedString::from(format!("tut-step-summary-{step_index}")),
                            step.summary_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        if let Some(visuals_el) = self.render_step_visuals(step_index, &step.visuals, palette, cx) {
            content = content.child(visuals_el);
        }

        if let Some(err) = files_error {
            content = content.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(palette.danger_bg)
                    .border_1()
                    .border_color(palette.danger_border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(palette.danger)
                            .child(err.to_string()),
                    )
                    .child(
                        Button::new("tut-step-files-retry")
                            .outline()
                            .xsmall()
                            .icon(IconName::RotateCcw)
                            .label("Retry step files")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reload_step_files(step_index, window, cx);
                            })),
                    ),
            );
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
                cx,
            ));
        }

        let mut rendered_sections: Vec<&TutorialSection> = step.sections.iter().collect();
        rendered_sections.extend(unreferenced_sections.iter());
        let extra_notes = collect_extra_guided_notes(&rendered_sections, step_notes, build_hidden);
        if !extra_notes.is_empty() {
            let mut extra_box = v_flex()
                .p(px(14.))
                .rounded(px(8.))
                .bg(palette.surface)
                .border_1()
                .border_color(palette.border)
                .gap(px(8.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child("Step Notes"),
                );
            for note in extra_notes {
                extra_box = extra_box.child(self.render_note_card(
                    &format!("tut-extra-note-{step_index}-{}", note.id),
                    note,
                    palette,
                    cx,
                ));
            }
            content = content.child(extra_box);
        }

        if let Some(checks_el) = render_verification_checks(step, palette) {
            content = content.child(checks_el);
        }

        content = content.child(self.render_qa_panel(step_index, false, palette, cx));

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
            .track_scroll(&self.guided_scroll_handle)
            .p(px(24.))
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
        let hint_key = format!("{step_index}:{sec_key}");
        let hint_open = self.expanded_hints.contains(&hint_key);

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .p(px(14.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .gap(px(10.))
            .child(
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
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child(format!("{step_index}.{} {}", idx + 1, sec.title)),
                    )
                    .when(!loc.is_empty(), |el| {
                        let path_diff = sec.file_path.clone();
                        let path_full = sec.file_path.clone();
                        let start_l = sec.start_line.max(1);
                        el.child(
                            h_flex()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    tone_pill(
                                        loc,
                                        palette.surface_2,
                                        palette.border,
                                        palette.fg_muted,
                                    )
                                    .min_w_0()
                                    .truncate()
                                    .font_family(MONO_FONT),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "tut-sec-diff-{step_index}-{idx}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Diff")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_section_in_mode(
                                            TutorialCodeMode::Diff,
                                            &path_diff,
                                            start_l,
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "tut-sec-full-{step_index}-{idx}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Full")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_section_in_mode(
                                            TutorialCodeMode::Full,
                                            &path_full,
                                            start_l,
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        )
                    }),
            );

        if !sec.intro_md.trim().is_empty() {
            card = card.child(
                TextView::markdown(
                    SharedString::from(format!("tut-sec-intro-{step_index}-{idx}")),
                    sec.intro_md.clone(),
                )
                .plugin(self.mermaid_plugin.clone())
                .selectable(true),
            );
        }

        for (c_ix, callout) in sec.callouts.iter().enumerate() {
            let st = callout_kind_style(callout.kind, palette);
            card = card.child(
                v_flex()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(st.bg)
                    .border_1()
                    .border_color(st.border)
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(status_pill(st.label, st))
                            .when(!callout.title.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(palette.fg)
                                        .child(callout.title.clone()),
                                )
                            }),
                    )
                    .child(
                        TextView::markdown(
                            SharedString::from(format!(
                                "tut-sec-callout-{step_index}-{idx}-{c_ix}"
                            )),
                            callout.body_md.clone(),
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true),
                    ),
            );
        }

        if !sec.command.trim().is_empty() {
            card = card.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(palette.surface_2)
                    .border_1()
                    .border_color(palette.border)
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
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg)
                                    .child(sec.command.clone()),
                            ),
                    )
                    .child(
                        Clipboard::new(SharedString::from(format!(
                            "tut-sec-cmd-copy-{step_index}-{idx}"
                        )))
                        .value(sec.command.clone())
                        .tooltip("Copy command"),
                    ),
            );
        }

        if !sec.hint_md.trim().is_empty() {
            let toggle_key = hint_key;
            card = card.child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        h_flex().child(
                            Button::new(SharedString::from(format!(
                                "tut-sec-hint-toggle-{step_index}-{idx}"
                            )))
                            .outline()
                            .xsmall()
                            .icon(IconName::Lightbulb)
                            .label(if hint_open { "Hide hint" } else { "Show hint" })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.toggle_hint(toggle_key.clone(), cx);
                                },
                            )),
                        ),
                    )
                    .when(hint_open, |el| {
                        el.child(
                            v_flex()
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(palette.surface_2)
                                .border_1()
                                .border_color(palette.border)
                                .child(
                                    TextView::markdown(
                                        SharedString::from(format!(
                                            "tut-sec-hint-md-{step_index}-{idx}"
                                        )),
                                        sec.hint_md.clone(),
                                    )
                                    .plugin(self.mermaid_plugin.clone())
                                    .selectable(true),
                                ),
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
                        cx,
                    ));
                }
            } else if files_loading && step_files.is_none() {
                card = card.child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .p(px(10.))
                        .rounded(px(6.))
                        .bg(palette.surface_2)
                        .child(lucide_icon(
                            IconName::Loader,
                            px(ICON_MICRO),
                            palette.fg_muted,
                        ))
                        .child(
                            div()
                                .text_xs()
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
                    let diff_height =
                        (48.0 + cached.line_count as f32 * 22.0 + extra_px).clamp(160.0, 560.0);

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
                                        tone_pill(
                                            range_badge.clone(),
                                            pal.surface_2,
                                            pal.border,
                                            pal.fg_muted,
                                        )
                                        .font_family(MONO_FONT),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(pal.ok)
                                        .child(format!("+{added_lines}")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(pal.danger)
                                        .child(format!("-{deleted_lines}")),
                                )
                                .child(status_pill(ch.label, ch))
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
                                .icon(lucide_icon(icon, px(11.), color))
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
                            move |ann, _, cx| {
                                let pal = ThemePalette::for_mode(cx.theme().mode);
                                entity_ann.update(cx, |this, cx| {
                                    this.render_step_diff_annotation(ann, &ann_prefix, pal, cx)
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

                    card = card.child(div().w_full().h(px(diff_height)).min_h_0().child(diff_el));
                }
            }
        }

        if !build_hidden && !sec.after_md.trim().is_empty() {
            card = card.child(
                TextView::markdown(
                    SharedString::from(format!("tut-sec-after-{step_index}-{idx}")),
                    sec.after_md.clone(),
                )
                .plugin(self.mermaid_plugin.clone())
                .selectable(true),
            );
        }

        card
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
            counts_by_file.entry(n.file_path.clone()).or_default().notes += 1;
        }
        for t in step_threads {
            if t.root.status == pb::CommentStatus::Open && !t.root.file_path.is_empty() {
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
        let entity_tree = cx.entity();

        let left_tree = self.files_pane_open.then(|| {
            v_flex()
                .w(px(204.))
                .flex_shrink_0()
                .h_full()
                .min_h_0()
                .bg(palette.surface)
                .border_r_1()
                .border_color(palette.border)
                .p(px(10.))
                .gap(px(8.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&self.file_filter_input).small()),
                        )
                        .when(!query.is_empty(), |el| {
                            el.child(
                                Button::new("tut-file-filter-clear")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.file_filter_input.update(cx, |input, cx| {
                                            input.clean(window, cx);
                                        });
                                    })),
                            )
                        }),
                )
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
                                    ListItem::new(SharedString::from(format!("tut-tree-row-{ix}")))
                                        .selected(selected)
                                        .pl(px(6.))
                                        .pr(px(6.))
                                        .py(px(2.))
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
                                                .gap(px(4.))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(5.))
                                                        .child(render_indent_guides(
                                                            entry.depth(),
                                                            pal,
                                                        ))
                                                        .child(
                                                            FileTypeIcon::for_path(path)
                                                                .render(px(ICON_ROW), pal),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_xs()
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
                                                                        px(10.5),
                                                                        pal.info,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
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
                                                                        px(10.5),
                                                                        pal.warn,
                                                                    ))
                                                                    .child(
                                                                        div()
                                                                            .text_xs()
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
                                                                .w(px(14.))
                                                                .flex()
                                                                .justify_center()
                                                                .text_xs()
                                                                .font_family(MONO_FONT)
                                                                .font_weight(
                                                                    gpui::FontWeight::SEMIBOLD,
                                                                )
                                                                .text_color(ch.fg)
                                                                .child(ch.label),
                                                        ),
                                                ),
                                        )
                                } else {
                                    let dir_prefix =
                                        item.id.as_ref().strip_prefix("dir:").unwrap_or("");
                                    let has_activity = counts_by_file.iter().any(|(p, c)| {
                                        (c.notes > 0 || c.open_comments > 0)
                                            && (dir_prefix.is_empty()
                                                || p.starts_with(&format!("{dir_prefix}/")))
                                    });
                                    ListItem::new(SharedString::from(format!("tut-tree-dir-{ix}")))
                                        .selected(selected)
                                        .pl(px(6.))
                                        .pr(px(6.))
                                        .py(px(2.))
                                        .child(
                                            h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(4.))
                                                .child(
                                                    h_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .items_center()
                                                        .gap(px(5.))
                                                        .child(render_indent_guides(
                                                            entry.depth(),
                                                            pal,
                                                        ))
                                                        .child(lucide_icon(
                                                            if entry.is_expanded() {
                                                                IconName::ChevronDown
                                                            } else {
                                                                IconName::ChevronRight
                                                            },
                                                            px(11.5),
                                                            pal.fg_subtle,
                                                        ))
                                                        .child(lucide_icon(
                                                            if entry.is_expanded() {
                                                                IconName::FolderOpen
                                                            } else {
                                                                IconName::Folder
                                                            },
                                                            px(ICON_ROW),
                                                            pal.fg_muted,
                                                        ))
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_xs()
                                                                .truncate()
                                                                .text_color(pal.fg_muted)
                                                                .child(item.label.clone()),
                                                        ),
                                                )
                                                .when(has_activity, |row| {
                                                    row.child(
                                                        div()
                                                            .w(px(6.))
                                                            .h(px(6.))
                                                            .rounded(px(999.))
                                                            .bg(pal.aqua),
                                                    )
                                                }),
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
                    .gap(px(6.))
                    .child(
                        Button::new("tut-toggle-files-pane")
                            .outline()
                            .xsmall()
                            .icon(if self.files_pane_open {
                                IconName::PanelLeftClose
                            } else {
                                IconName::PanelLeftOpen
                            })
                            .label(if self.files_pane_open {
                                "Hide files"
                            } else {
                                "Files"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_files_pane(cx);
                            })),
                    )
                    .when(self.code_mode == TutorialCodeMode::Diff, |el| {
                        el.child(
                            Button::new("tut-diff-unified")
                                .xsmall()
                                .label("Unified")
                                .when(self.diff_mode == DiffMode::Unified, ButtonVariants::primary)
                                .when(self.diff_mode != DiffMode::Unified, ButtonVariants::ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_diff_mode(DiffMode::Unified, cx);
                                })),
                        )
                        .child(
                            Button::new("tut-diff-split")
                                .xsmall()
                                .label("Split")
                                .when(self.diff_mode == DiffMode::Split, ButtonVariants::primary)
                                .when(self.diff_mode != DiffMode::Split, ButtonVariants::ghost)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_diff_mode(DiffMode::Split, cx);
                                })),
                        )
                        .child(
                            Button::new("tut-diff-full-context")
                                .xsmall()
                                .icon(IconName::UnfoldVertical)
                                .label("Show full")
                                .when(self.show_full_context, ButtonVariants::primary)
                                .when(!self.show_full_context, Button::outline)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_full_context(window, cx);
                                })),
                        )
                        .child(
                            Button::new("tut-diff-prev-hunk")
                                .outline()
                                .xsmall()
                                .icon(IconName::ChevronUp)
                                .tooltip("Previous change")
                                .disabled(self.diff_state.read(cx).files().is_empty())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.diff_state.update(cx, |s, cx| s.previous_change(cx));
                                })),
                        )
                        .child(
                            Button::new("tut-diff-next-hunk")
                                .outline()
                                .xsmall()
                                .icon(IconName::ChevronDown)
                                .tooltip("Next change")
                                .disabled(self.diff_state.read(cx).files().is_empty())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.diff_state.update(cx, |s, cx| s.next_change(cx));
                                })),
                        )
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
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_muted)
                                .child(meta.path.clone()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.ok)
                                .child(format!("+{}", meta.added_lines)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.danger)
                                .child(format!("-{}", meta.deleted_lines)),
                        )
                        .child(status_pill(ch.label, ch)),
                )
            });

        let center_body = if let Some(err) = files_error {
            v_flex()
                .flex_1()
                .p(px(20.))
                .gap(px(8.))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.danger)
                        .child(err.to_string()),
                )
                .child(
                    h_flex().child(
                        Button::new("tut-split-retry")
                            .outline()
                            .small()
                            .icon(IconName::RotateCcw)
                            .label("Retry loading step files")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reload_step_files(step_index, window, cx);
                            })),
                    ),
                )
                .into_any_element()
        } else if build_hidden {
            let mut hidden_col = v_flex().flex_1().min_h_0().p(px(20.)).gap(px(12.)).child(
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
                        cx,
                    ));
                }
            }
            hidden_col.into_any_element()
        } else if files_loading && step_files.is_none() {
            v_flex()
                .flex_1()
                .p(px(20.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(lucide_icon(
                            IconName::Loader,
                            px(ICON_ROW),
                            palette.fg_muted,
                        ))
                        .child(
                            div()
                                .text_sm()
                                .text_color(palette.fg_muted)
                                .child("Loading step files..."),
                        ),
                )
                .into_any_element()
        } else if let (Some(sel_path), Some(file)) = (selected_path.as_deref(), selected_file)
            && !self.diff_state.read(cx).files().is_empty()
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
            let entity_ann = cx.entity();
            let entity_add = cx.entity();
            let diff_state_gutter = self.diff_state.clone();
            let hunk_count = if self.code_mode == TutorialCodeMode::Diff {
                self.current_diff_hunk_count
            } else {
                0
            };
            let ch_style = file_change_style(file.change_type, palette);
            let added_lines = file.added_lines;
            let deleted_lines = file.deleted_lines;
            let is_diff = self.code_mode == TutorialCodeMode::Diff;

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
                        .gap(px(6.))
                        .when(is_diff && hunk_count > 0, |el| {
                            el.child(
                                div()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(pal.fg_subtle)
                                    .child(if hunk_count == 1 {
                                        "1 hunk".to_string()
                                    } else {
                                        format!("{hunk_count} hunks")
                                    }),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(pal.ok)
                                .child(format!("+{added_lines}")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(pal.danger)
                                .child(format!("-{deleted_lines}")),
                        )
                        .child(status_pill(ch_style.label, ch_style))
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
                        .icon(lucide_icon(icon, px(11.), color))
                        .tooltip(marker.label().clone())
                        .on_click(move |_, _, cx| {
                            ds.update(cx, |s, cx| {
                                s.scroll_to_line(marker_pos.clone(), cx);
                            });
                        })
                })
                .decorations(overlays.decorations)
                .annotations(overlays.annotations)
                .render_annotation(move |ann, _, cx| {
                    let pal = ThemePalette::for_mode(cx.theme().mode);
                    entity_ann.update(cx, |this, cx| {
                        this.render_step_diff_annotation(ann, "tut-ann-split", pal, cx)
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
            v_flex()
                .flex_1()
                .p(px(20.))
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.fg_muted)
                        .child("Select a step file on the left to inspect code and annotations."),
                )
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

        let checks_drawer = self.checks_drawer_open.then(|| {
            let mut col = v_flex().w_full().min_w_0().gap(px(12.));
            if let Some(checks) = render_verification_checks(step, palette) {
                col = col.child(checks);
            }
            col = col.child(self.render_qa_panel(step_index, false, palette, cx));

            div()
                .id(SharedString::from(format!(
                    "tut-drawer-scroll-{step_index}"
                )))
                .w(px(300.))
                .flex_shrink_0()
                .h_full()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .overflow_x_hidden()
                .bg(palette.surface)
                .border_l_1()
                .border_color(palette.border)
                .p(px(14.))
                .child(col)
        });

        h_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .when_some(left_tree, |el, tree_pane| el.child(tree_pane))
            .child(center_pane)
            .when_some(checks_drawer, |el, drawer| el.child(drawer))
            .into_any_element()
    }
}

fn render_verification_checks(step: &TutorialStep, palette: ThemePalette) -> Option<gpui::Div> {
    if step.checks.is_empty() {
        return None;
    }
    let mut table = v_flex().gap(px(8.));
    for (idx, check) in step.checks.iter().enumerate() {
        let (label, bg, border, fg) = if check.passed {
            ("pass", palette.ok_bg, palette.ok_border, palette.ok)
        } else {
            (
                "fail",
                palette.danger_bg,
                palette.danger_border,
                palette.danger,
            )
        };
        table = table.child(
            v_flex()
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border)
                .gap(px(6.))
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .flex_1()
                                .min_w_0()
                                .child(tone_pill(label, bg, border, fg).font_family(MONO_FONT))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .font_family(MONO_FONT)
                                        .text_color(palette.fg)
                                        .child(check.command.clone()),
                                ),
                        )
                        .child(
                            Clipboard::new(SharedString::from(format!(
                                "tut-check-cmd-{}-{idx}",
                                step.step_index
                            )))
                            .value(check.command.clone())
                            .tooltip("Copy check command"),
                        ),
                )
                .when(!check.output_excerpt.trim().is_empty(), |el| {
                    el.child(
                        h_flex()
                            .items_start()
                            .justify_between()
                            .gap(px(6.))
                            .p(px(8.))
                            .rounded(px(4.))
                            .bg(palette.bg)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .font_family(MONO_FONT)
                                    .text_color(palette.fg_muted)
                                    .child(check.output_excerpt.clone()),
                            )
                            .child(
                                Clipboard::new(SharedString::from(format!(
                                    "tut-check-out-{}-{idx}",
                                    step.step_index
                                )))
                                .value(check.output_excerpt.clone())
                                .tooltip("Copy output"),
                            ),
                    )
                }),
        );
    }

    Some(
        v_flex()
            .p(px(14.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(palette.border)
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(lucide_icon(IconName::Play, px(ICON_MICRO), palette.ok))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child("Verification Checks"),
                    ),
            )
            .child(table),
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
