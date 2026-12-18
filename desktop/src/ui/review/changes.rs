use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, ElementId, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::diff::{Diff, DiffAnnotation, DiffLinePosition, DiffMode, DiffSide};
use gpui_component::input::{Input, Textarea};
use gpui_component::list::ListItem;
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::text::TextView;
use gpui_component::tree::{TreeEntry, TreeItem, tree};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};

use crate::api::{ReviewDetail, ReviewFileMeta, ReviewFinding, is_actionable_finding};
use crate::pb;
use crate::state::ReviewFileCacheKey;
use crate::theme::GruvboxPalette;

use super::badges::{
    file_change_style, finding_severity_style, now_unix_secs, status_pill, tone_pill,
};
use super::detail::ReviewDetailView;

#[derive(Default)]
struct TreeCounts {
    finding_counts: HashMap<String, usize>,
    open_comment_counts: HashMap<String, usize>,
}

enum DirNodeChild {
    Dir(DirBuilder),
    File(ReviewFileMeta),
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

    fn insert(&mut self, parts: &[&str], file: ReviewFileMeta, prefix: &str) {
        let Some((head, tail)) = parts.split_first() else {
            return;
        };
        if tail.is_empty() {
            self.children
                .insert(format!("1:{head}"), DirNodeChild::File(file));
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
            sub.insert(tail, file, &dir_path);
        }
    }

    fn into_tree_items(self) -> Vec<TreeItem> {
        self.children
            .into_values()
            .map(|child| match child {
                DirNodeChild::Dir(sub) => {
                    let id = SharedString::from(format!("dir:{}", sub.full_path));
                    let label = SharedString::from(sub.name.clone());
                    TreeItem::new(id, label)
                        .expanded(true)
                        .children(sub.into_tree_items())
                }
                DirNodeChild::File(file) => {
                    let name = file
                        .path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&file.path)
                        .to_string();
                    TreeItem::new(SharedString::from(format!("file:{}", file.path)), name)
                }
            })
            .collect()
    }
}

pub(super) fn build_file_tree_items(files: &[&ReviewFileMeta]) -> Vec<TreeItem> {
    let mut root = DirBuilder::new(String::new(), String::new());
    for &file in files {
        let parts: Vec<&str> = file.path.split('/').filter(|s| !s.is_empty()).collect();
        root.insert(&parts, file.clone(), "");
    }
    root.into_tree_items()
}

pub(super) fn comment_side_to_diff(side: pb::CommentSide) -> DiffSide {
    match side {
        pb::CommentSide::Before => DiffSide::Original,
        _ => DiffSide::Modified,
    }
}

impl ReviewDetailView {
    pub(super) fn render_changes_tab(
        &self,
        detail: &ReviewDetail,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filtered = self.filtered_files(detail, cx);
        let compare_mode = self.compare_revision > 0;
        let active_files = self.active_files_meta(detail);
        let viewed_count = active_files.iter().filter(|f| f.viewed).count();
        let total_files = active_files.len();

        let toolbar = h_flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap_2()
            .px(px(16.))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Button::new("changes-toggle-files")
                            .outline()
                            .xsmall()
                            .label(if self.files_pane_open {
                                "Hide files"
                            } else {
                                "Files"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.files_pane_open = !this.files_pane_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("changes-mode-focused")
                            .xsmall()
                            .label("Focused")
                            .when(self.focused_mode, ButtonVariants::primary)
                            .when(!self.focused_mode, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_focused_mode(true, window, cx);
                            })),
                    )
                    .child(
                        Button::new("changes-mode-stream")
                            .xsmall()
                            .label("Stream")
                            .when(!self.focused_mode, ButtonVariants::primary)
                            .when(self.focused_mode, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_focused_mode(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("changes-diff-unified")
                            .xsmall()
                            .label("Unified")
                            .when(self.diff_mode == DiffMode::Unified, ButtonVariants::primary)
                            .when(self.diff_mode != DiffMode::Unified, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_diff_mode(DiffMode::Unified, cx);
                            })),
                    )
                    .child(
                        Button::new("changes-diff-split")
                            .xsmall()
                            .label("Split")
                            .when(self.diff_mode == DiffMode::Split, ButtonVariants::primary)
                            .when(self.diff_mode != DiffMode::Split, ButtonVariants::ghost)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_diff_mode(DiffMode::Split, cx);
                            })),
                    )
                    .child(
                        Button::new("changes-show-full")
                            .xsmall()
                            .label("Show full")
                            .when(self.show_full_context, ButtonVariants::primary)
                            .when(!self.show_full_context, Button::outline)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_full_context(cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .when(compare_mode, |el| {
                        el.child(tone_pill(
                            format!(
                                "Compare r{} -> r{}",
                                self.compare_revision, detail.revision.revision
                            ),
                            palette.info_bg,
                            palette.info_border,
                            palette.info,
                        ))
                    })
                    .when(!compare_mode, |el| {
                        el.child(tone_pill(
                            format!("Viewed {viewed_count}/{total_files}"),
                            palette.surface_2,
                            palette.border,
                            palette.fg_muted,
                        ))
                    }),
            );

        #[derive(Clone, Copy)]
        struct TreeFileMeta {
            change_type: pb::FileChangeType,
            viewed: bool,
        }

        let counts = self.compute_tree_counts(detail);
        let file_meta_map: HashMap<String, TreeFileMeta> = active_files
            .iter()
            .map(|f| {
                (
                    f.path.clone(),
                    TreeFileMeta {
                        change_type: f.change_type,
                        viewed: f.viewed,
                    },
                )
            })
            .collect();

        let sidebar_panel = resizable_panel()
            .visible(self.files_pane_open)
            .size(px(270.))
            .size_range(px(190.)..px(480.))
            .child(
                v_flex()
                    .size_full()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(palette.surface)
                    .p(px(10.))
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.file_filter_input).small()),
                            )
                            .when(!self.file_filter_input.read(cx).value().is_empty(), |el| {
                                el.child(
                                    Button::new("changes-clear-filter")
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Close)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.file_filter_input.update(cx, |input, cx| {
                                                input.set_value("", window, cx);
                                            });
                                        })),
                                )
                            }),
                    )
                    .when(!compare_mode, |el| {
                        el.child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("changes-filter-all")
                                        .xsmall()
                                        .flex_1()
                                        .label("All files")
                                        .when(!self.findings_only, ButtonVariants::primary)
                                        .when(self.findings_only, ButtonVariants::ghost)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_findings_only(false, window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("changes-filter-findings")
                                        .xsmall()
                                        .flex_1()
                                        .label("Findings only")
                                        .when(self.findings_only, ButtonVariants::primary)
                                        .when(!self.findings_only, ButtonVariants::ghost)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.set_findings_only(true, window, cx);
                                        })),
                                ),
                        )
                    })
                    .child({
                        let entity_tree = cx.entity();
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_hidden()
                            .child(tree(
                                &self.tree_state,
                                move |ix, entry: &TreeEntry, selected, _, cx| {
                                    let palette = GruvboxPalette::for_mode(cx.theme().mode);
                                    let item = entry.item();
                                    let id_str = item.id.as_ref();
                                    if let Some(path) = id_str.strip_prefix("file:") {
                                        let file_path = path.to_string();
                                        let entity_click = entity_tree.clone();
                                        let meta = file_meta_map.get(path);
                                        let ch_style = meta
                                            .map(|m| file_change_style(m.change_type, palette))
                                            .unwrap_or_else(|| {
                                                file_change_style(
                                                    pb::FileChangeType::Modified,
                                                    palette,
                                                )
                                            });
                                        let findings_n =
                                            counts.finding_counts.get(path).copied().unwrap_or(0);
                                        let comments_n = counts
                                            .open_comment_counts
                                            .get(path)
                                            .copied()
                                            .unwrap_or(0);
                                        let is_viewed =
                                            meta.is_some_and(|m| m.viewed) && !compare_mode;

                                        ListItem::new(SharedString::from(format!("tree-row-{ix}")))
                                            .selected(selected)
                                            .pl(px(8.0 + (entry.depth() as f32) * 12.0))
                                            .pr(px(8.))
                                            .py(px(4.))
                                            .on_click(move |_, window, cx| {
                                                entity_click.update(cx, |this, cx| {
                                                    this.select_file_by_path(
                                                        &file_path, window, cx,
                                                    );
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
                                                            .gap(px(6.))
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .font_family("OpenMono")
                                                                    .font_weight(
                                                                        gpui::FontWeight::SEMIBOLD,
                                                                    )
                                                                    .text_color(ch_style.fg)
                                                                    .child(ch_style.label),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_xs()
                                                                    .truncate()
                                                                    .text_color(if selected {
                                                                        palette.fg
                                                                    } else {
                                                                        palette.fg_muted
                                                                    })
                                                                    .child(item.label.clone()),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .gap(px(4.))
                                                            .when(findings_n > 0, |row| {
                                                                row.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(palette.danger)
                                                                        .child(format!(
                                                                            "!{findings_n}"
                                                                        )),
                                                                )
                                                            })
                                                            .when(comments_n > 0, |row| {
                                                                row.child(
                                                                    div()
                                                                        .text_xs()
                                                                        .text_color(palette.warn)
                                                                        .child(format!(
                                                                            "#{comments_n}"
                                                                        )),
                                                                )
                                                            })
                                                            .when(is_viewed, |row| {
                                                                row.child(
                                                                    Icon::new(IconName::Check)
                                                                        .size(px(12.))
                                                                        .text_color(palette.ok),
                                                                )
                                                            }),
                                                    ),
                                            )
                                    } else {
                                        ListItem::new(SharedString::from(format!("tree-dir-{ix}")))
                                            .selected(selected)
                                            .pl(px(8.0 + (entry.depth() as f32) * 12.0))
                                            .pr(px(8.))
                                            .py(px(4.))
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(6.))
                                                    .child(
                                                        Icon::new(if entry.is_expanded() {
                                                            IconName::FolderOpen
                                                        } else {
                                                            IconName::Folder
                                                        })
                                                        .size(px(13.))
                                                        .text_color(palette.fg_muted),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(palette.fg_muted)
                                                            .truncate()
                                                            .child(item.label.clone()),
                                                    ),
                                            )
                                    }
                                },
                            ))
                    }),
            );

        let main_pane = self.render_diff_main_pane(detail, &filtered, palette, cx);
        let right_panel = resizable_panel().child(
            v_flex()
                .flex_1()
                .size_full()
                .min_h_0()
                .overflow_hidden()
                .child(main_pane),
        );

        v_flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .child(toolbar)
            .child(
                div().flex_1().min_h_0().size_full().child(
                    h_resizable("review-changes-split")
                        .with_state(&self.resizable_state)
                        .child(sidebar_panel)
                        .child(right_panel),
                ),
            )
            .into_any_element()
    }

    fn compute_tree_counts(&self, detail: &ReviewDetail) -> TreeCounts {
        if self.compare_revision > 0 {
            return TreeCounts::default();
        }
        let mut finding_counts: HashMap<String, usize> = HashMap::new();
        let viewed_rev = detail.revision.revision;
        if let Some(audit_detail) = self.revision_audit(detail) {
            for finding in &audit_detail.findings {
                if is_actionable_finding(finding) && !finding.file_path.is_empty() {
                    *finding_counts.entry(finding.file_path.clone()).or_insert(0) += 1;
                }
            }
        }
        let mut open_comment_counts: HashMap<String, usize> = HashMap::new();
        for thread in &detail.comments {
            if thread.root.revision == viewed_rev
                && thread.root.status == pb::CommentStatus::Open
                && !thread.root.file_path.is_empty()
            {
                *open_comment_counts
                    .entry(thread.root.file_path.clone())
                    .or_insert(0) += 1;
            }
        }
        TreeCounts {
            finding_counts,
            open_comment_counts,
        }
    }

    fn render_diff_main_pane(
        &self,
        detail: &ReviewDetail,
        filtered: &[&ReviewFileMeta],
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if filtered.is_empty() {
            return div()
                .flex_1()
                .p(px(24.))
                .text_sm()
                .text_color(palette.fg_muted)
                .child("No changed files match the active filter.")
                .into_any_element();
        }

        let compare_mode = self.compare_revision > 0;
        let entity = cx.entity();
        let active_idx = self.focused_mode.then(|| {
            self.selected_file_path
                .as_deref()
                .and_then(|sel| filtered.iter().position(|f| f.path == sel))
                .unwrap_or(0)
        });

        let focused_header = if let Some(active_idx) = active_idx {
            let current_meta = filtered[active_idx];
            let prev_path = active_idx.checked_sub(1).map(|i| filtered[i].path.clone());
            let next_path = filtered.get(active_idx + 1).map(|f| f.path.clone());
            let current_path = current_meta.path.clone();
            let file_id = current_meta.id;
            let current_viewed = current_meta.viewed;

            Some(
                h_flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .px(px(14.))
                    .py(px(8.))
                    .bg(palette.surface_2)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_xs().text_color(palette.fg_muted).child(format!(
                                "File {} of {}",
                                active_idx + 1,
                                filtered.len()
                            )))
                            .child(
                                div()
                                    .text_xs()
                                    .font_family("OpenMono")
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(current_path),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .when(!compare_mode && file_id > 0, |el| {
                                el.child(
                                    Button::new("focused-toggle-viewed")
                                        .xsmall()
                                        .label(if current_viewed {
                                            "Viewed"
                                        } else {
                                            "Mark viewed"
                                        })
                                        .when(current_viewed, ButtonVariants::success)
                                        .when(!current_viewed, Button::outline)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.toggle_file_viewed(
                                                file_id,
                                                !current_viewed,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("focused-prev-file")
                                    .outline()
                                    .xsmall()
                                    .label("Previous")
                                    .disabled(prev_path.is_none())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(p) = &prev_path {
                                            this.select_file_by_path(p, window, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("focused-next-file")
                                    .outline()
                                    .xsmall()
                                    .label("Next")
                                    .disabled(next_path.is_none())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(p) = &next_path {
                                            this.select_file_by_path(p, window, cx);
                                        }
                                    })),
                            ),
                    ),
            )
        } else {
            None
        };

        // In Focused mode, surface loading / omitted / error card explicitly for the single active file.
        if let Some(active_idx) = active_idx {
            let meta = filtered[active_idx];
            let key = self.cache_key_for_meta(detail, meta);
            if let Some(reason) = self.effective_omitted_reason(detail, meta) {
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(
                        div()
                            .p(px(20.))
                            .text_sm()
                            .text_color(palette.fg_muted)
                            .child(format!("Diff omitted: {reason}")),
                    )
                    .into_any_element();
            }
            if let Some(err) = self.file_errors.get(&key) {
                let err_text = err.clone();
                let meta_owned = (*meta).clone();
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(
                        v_flex()
                            .p(px(20.))
                            .gap(px(8.))
                            .child(div().text_sm().text_color(palette.danger).child(err_text))
                            .child(
                                h_flex().child(
                                    Button::new("focused-retry-file")
                                        .outline()
                                        .small()
                                        .label("Retry")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.retry_file_load(&meta_owned, window, cx);
                                        })),
                                ),
                            ),
                    )
                    .into_any_element();
            }
            if self.file_load_tasks.contains_key(&key) {
                return v_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(
                        div()
                            .p(px(20.))
                            .text_sm()
                            .text_color(palette.fg_muted)
                            .child(format!("Loading diff for {}...", meta.path)),
                    )
                    .into_any_element();
            }
        }

        let visible_files: Vec<&ReviewFileMeta> = if let Some(active_idx) = active_idx {
            vec![filtered[active_idx]]
        } else {
            filtered
                .iter()
                .take(super::detail::MAX_STREAM_MODE_FILES)
                .copied()
                .collect()
        };

        #[derive(Default)]
        struct StreamStatusCounts {
            pending: usize,
            omitted: usize,
            failed: usize,
        }

        let mut status_counts = StreamStatusCounts::default();
        if !self.focused_mode {
            let head_revision = detail.revision.revision;
            for m in &visible_files {
                if !m.omitted_reason.is_empty() {
                    status_counts.omitted += 1;
                    continue;
                }
                let key = self.cache_key_for_parts(head_revision, m.id, &m.path);
                if self.file_load_tasks.contains_key(&key) {
                    status_counts.pending += 1;
                }
                if self
                    .file_cache
                    .peek(&key)
                    .is_some_and(|entry| !entry.omitted_reason.is_empty())
                {
                    status_counts.omitted += 1;
                }
                if self.file_errors.contains_key(&key) {
                    status_counts.failed += 1;
                }
            }
        }

        let status_strip = if !self.focused_mode
            && (status_counts.pending > 0
                || status_counts.omitted > 0
                || status_counts.failed > 0
                || self.stream_truncated_count > 0)
        {
            Some(
                h_flex()
                    .px(px(14.))
                    .py(px(6.))
                    .gap(px(10.))
                    .bg(palette.surface_2)
                    .border_b_1()
                    .border_color(palette.border)
                    .when(status_counts.pending > 0, |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(palette.info)
                                .child(format!("Loading {} file(s)...", status_counts.pending)),
                        )
                    })
                    .when(status_counts.omitted > 0, |el| {
                        el.child(div().text_xs().text_color(palette.fg_muted).child(format!(
                            "{} omitted/binary file(s) excluded from stream",
                            status_counts.omitted
                        )))
                    })
                    .when(self.stream_truncated_count > 0, |el| {
                        el.child(div().text_xs().text_color(palette.fg_muted).child(format!(
                            "Showing first {} files; filter or switch to Focused mode for remaining {} file(s)",
                            super::detail::MAX_STREAM_MODE_FILES,
                            self.stream_truncated_count
                        )))
                    })
                    .when(status_counts.failed > 0, |el| {
                        el.child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div().text_xs().text_color(palette.danger).child(format!(
                                        "{} file(s) failed to load",
                                        status_counts.failed
                                    )),
                                )
                                .child(
                                    Button::new("stream-retry-failed")
                                        .outline()
                                        .xsmall()
                                        .label("Retry failed")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.retry_failed_files(window, cx);
                                        })),
                                ),
                        )
                    }),
            )
        } else {
            None
        };

        let annotations = if compare_mode {
            Vec::new()
        } else {
            self.build_diff_annotations(detail, &visible_files)
        };

        let diff_files_count = self.diff_state.read(cx).files().len();
        let entity_header = entity.clone();
        let entity_ann = entity.clone();
        let entity_add = entity;

        let mut diff_el = Diff::new(&self.diff_state)
            .flex_1()
            .min_h_0()
            .size_full()
            .line_number(true)
            .syntax_highlight(true)
            .soft_wrap(false)
            .render_header_suffix(move |diff_file, _window, cx| {
                let path = diff_file.path().to_string();
                let view = entity_header.read(cx);
                let Some(detail) = &view.detail else {
                    return h_flex().into_any_element();
                };
                let compare_mode = view.compare_revision > 0;
                let focused_mode = view.focused_mode;
                let meta = view
                    .active_files_meta(detail)
                    .iter()
                    .find(|f| f.path == path);
                let file_id = meta.map_or(0, |m| m.id);
                let viewed = meta.is_some_and(|m| m.viewed);
                let busy = view.busy;
                let entity_view = entity_header.clone();

                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .when(!compare_mode && !focused_mode && file_id > 0, |el| {
                        el.child(
                            Button::new(SharedString::from(format!("hdr-viewed-{file_id}")))
                                .xsmall()
                                .label(if viewed { "Viewed" } else { "Mark viewed" })
                                .when(viewed, ButtonVariants::success)
                                .when(!viewed, Button::outline)
                                .disabled(busy)
                                .on_click(move |_, window, cx| {
                                    entity_view.update(cx, |this, cx| {
                                        this.toggle_file_viewed(file_id, !viewed, window, cx);
                                    });
                                }),
                        )
                    })
                    .into_any_element()
            });

        if !compare_mode {
            diff_el = diff_el
                .annotations(annotations)
                .render_annotation(move |ann, window, cx| {
                    entity_ann.update(cx, |this, cx| this.render_diff_annotation(ann, window, cx))
                })
                .on_add_annotation(move |range, window, cx| {
                    entity_add.update(cx, |this, cx| {
                        this.open_inline_composer(range, window, cx);
                    });
                });
        }

        v_flex()
            .flex_1()
            .min_h_0()
            .size_full()
            .when_some(focused_header, |el, h| el.child(h))
            .when_some(status_strip, |el, s| el.child(s))
            .child(if diff_files_count == 0 {
                div()
                    .flex_1()
                    .p(px(20.))
                    .text_sm()
                    .text_color(palette.fg_muted)
                    .child("Select a changed file to inspect its diff.")
                    .into_any_element()
            } else {
                diff_el.into_any_element()
            })
            .into_any_element()
    }

    pub(super) fn build_diff_annotations(
        &self,
        detail: &ReviewDetail,
        visible_files: &[&ReviewFileMeta],
    ) -> Vec<DiffAnnotation> {
        let visible_paths: HashSet<&str> = visible_files.iter().map(|f| f.path.as_str()).collect();
        let viewed_rev = detail.revision.revision;
        let mut out = Vec::new();

        if let Some(audit_detail) = self.revision_audit(detail) {
            for finding in &audit_detail.findings {
                if !is_actionable_finding(finding)
                    || finding.file_path.is_empty()
                    || !visible_paths.contains(finding.file_path.as_str())
                {
                    continue;
                }
                let line = finding.end_line.max(finding.start_line).max(1) as usize;
                let pos = DiffLinePosition::new(
                    SharedString::from(finding.file_path.clone()),
                    comment_side_to_diff(finding.side),
                    line,
                );
                out.push(DiffAnnotation::line(
                    ("ann-finding", finding.id as u64),
                    pos,
                ));
            }
        }

        for thread in &detail.comments {
            let root = &thread.root;
            if root.revision != viewed_rev
                || root.file_path.is_empty()
                || root.side == pb::CommentSide::General
                || !visible_paths.contains(root.file_path.as_str())
            {
                continue;
            }
            let line = root.end_line.max(root.start_line).max(1) as usize;
            let pos = DiffLinePosition::new(
                SharedString::from(root.file_path.clone()),
                comment_side_to_diff(root.side),
                line,
            );
            out.push(DiffAnnotation::line(("ann-comment", root.id as u64), pos));
        }

        if let Some(composer) = &self.inline_composer
            && visible_paths.contains(composer.file_path.as_str())
        {
            let line = composer.end_line.max(composer.start_line).max(1) as usize;
            let pos = DiffLinePosition::new(
                SharedString::from(composer.file_path.clone()),
                comment_side_to_diff(composer.side),
                line,
            );
            out.push(DiffAnnotation::line(
                SharedString::from("ann-composer"),
                pos,
            ));
        }

        out
    }

    pub(super) fn render_diff_annotation(
        &self,
        ann: &DiffAnnotation,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        match ann.id() {
            ElementId::Name(name) if name == "ann-composer" => {
                if let Some(composer) = &self.inline_composer {
                    let loc = if composer.start_line == composer.end_line {
                        format!("{}:{}", composer.file_path, composer.start_line)
                    } else {
                        format!(
                            "{}:{}-{}",
                            composer.file_path, composer.start_line, composer.end_line
                        )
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
                                        .font_family("OpenMono")
                                        .text_color(palette.accent)
                                        .child(format!("New comment on {loc}")),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(palette.fg_subtle)
                                        .child("Cmd/Ctrl+Enter to post"),
                                ),
                        )
                        .child(
                            Textarea::new(&composer.input)
                                .disabled(self.busy || self.is_switching_view()),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("inline-composer-cancel")
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_inline_composer(cx);
                                        })),
                                )
                                .child(
                                    Button::new("inline-composer-submit")
                                        .primary()
                                        .xsmall()
                                        .label("Comment")
                                        .disabled(self.busy || self.is_switching_view())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit_inline_comment(window, cx);
                                        })),
                                ),
                        )
                        .into_any_element();
                }
            }
            ElementId::NamedInteger(name, raw_id) if name == "ann-comment" => {
                let cid = *raw_id as i64;
                if let Some(detail) = self.detail.as_ref()
                    && let Some(thread) = detail.comments.iter().find(|t| t.root.id == cid)
                {
                    return self.render_comment_thread_card(
                        thread,
                        true,
                        now_unix_secs(),
                        palette,
                        cx,
                    );
                }
            }
            ElementId::NamedInteger(name, raw_id) if name == "ann-finding" => {
                let fid = *raw_id as i64;
                if let Some(detail) = self.detail.as_ref()
                    && let Some(audit) = self.revision_audit(detail)
                    && let Some(finding) = audit.findings.iter().find(|f| f.id == fid)
                {
                    return self.render_inline_finding_badge(finding, palette, cx);
                }
            }
            _ => {}
        }
        div().into_any_element()
    }

    fn render_inline_finding_badge(
        &self,
        finding: &ReviewFinding,
        palette: GruvboxPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sev = finding_severity_style(finding.severity, palette);
        let fid = finding.id;
        v_flex()
            .p(px(10.))
            .rounded(px(8.))
            .bg(palette.surface)
            .border_1()
            .border_color(sev.border)
            .gap(px(6.))
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(status_pill(sev.label, sev))
                            .when(!finding.reviewer.is_empty(), |el| {
                                el.child(tone_pill(
                                    finding.reviewer.clone(),
                                    palette.ai_bg,
                                    palette.ai_border,
                                    palette.ai,
                                ))
                            })
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(finding.title.clone()),
                            ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("inline-finding-tab-{fid}")))
                            .ghost()
                            .xsmall()
                            .label("Inspect in Findings")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_tab(super::detail::ReviewTab::Findings, window, cx);
                            })),
                    ),
            )
            .when(!finding.body_md.trim().is_empty(), |el| {
                el.child(
                    TextView::markdown(
                        SharedString::from(format!("inline-finding-body-{fid}")),
                        finding.body_md.clone(),
                    )
                    .plugin(self.mermaid_plugin.clone())
                    .selectable(true),
                )
            })
            .into_any_element()
    }

    pub(super) fn effective_omitted_reason<'a>(
        &'a self,
        detail: &ReviewDetail,
        meta: &'a ReviewFileMeta,
    ) -> Option<&'a str> {
        if !meta.omitted_reason.is_empty() {
            return Some(meta.omitted_reason.as_str());
        }
        let key = self.cache_key_for_meta(detail, meta);
        self.file_cache
            .peek(&key)
            .filter(|entry| !entry.omitted_reason.is_empty())
            .map(|entry| entry.omitted_reason.as_str())
    }

    pub(super) fn cache_key_for_parts(
        &self,
        head_revision: i32,
        file_id: i64,
        path: &str,
    ) -> ReviewFileCacheKey {
        if self.compare_revision > 0 {
            ReviewFileCacheKey::CompareFile {
                review_id: self.review_id.clone(),
                base_revision: self.compare_revision,
                head_revision,
                path: path.to_string(),
            }
        } else {
            ReviewFileCacheKey::RevisionFile {
                review_id: self.review_id.clone(),
                file_id,
            }
        }
    }

    pub(super) fn cache_key_for_meta(
        &self,
        detail: &ReviewDetail,
        meta: &ReviewFileMeta,
    ) -> ReviewFileCacheKey {
        self.cache_key_for_parts(detail.revision.revision, meta.id, &meta.path)
    }
}
