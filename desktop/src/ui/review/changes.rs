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
    ReviewAuditDetail, ReviewDetail, ReviewFileMeta, ReviewFinding, is_actionable_finding,
};
use crate::assets::{FileTypeIcon, ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::state::ReviewFileCacheKey;
use crate::theme::{MONO_FONT, ThemePalette};
use crate::ui::code_diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffGutterMarker,
    DiffHoverHighlight, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
};
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, ComposerCancelSpec, ComposerCardSpec, Metrics,
    PaneResizeDrag, PaneResizeUpdate, ResizeHandleAnchor, SegmentOption, action_button,
    composer_card, empty_state, error_panel, markdown_view, neutral_badge,
    pane_resize_capture_layer, segmented_control, surface_card, tone_badge, tree_filter_field,
    update_pane_resize_drag, vertical_resize_handle,
};

use super::badges::{file_change_style, finding_severity_style, now_unix_secs};
use super::detail::{FILES_PANE_DEFAULT_W, FILES_PANE_MIN_W, ReviewDetailView};
use super::discussion::comment_author_label;

#[derive(Default)]
struct TreeCounts {
    finding_counts: HashMap<String, usize>,
    open_comment_counts: HashMap<String, usize>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct FolderIndicator {
    findings: usize,
    open_comments: usize,
}

fn compact_dir(mut dir: DirBuilder) -> DirBuilder {
    while dir.children.len() == 1 {
        let Some(key) = dir.children.keys().next().cloned() else {
            break;
        };
        if !matches!(dir.children.get(&key), Some(DirNodeChild::Dir(_))) {
            break;
        }
        if let Some(DirNodeChild::Dir(child)) = dir.children.remove(&key) {
            dir.name = format!("{}/{}", dir.name, child.name);
            dir.full_path = child.full_path;
            dir.children = child.children;
        }
    }
    dir
}

fn compute_folder_indicators(
    files: &[&ReviewFileMeta],
    counts: &TreeCounts,
) -> HashMap<String, FolderIndicator> {
    let mut map: HashMap<String, FolderIndicator> = HashMap::new();
    for file in files {
        let findings = counts.finding_counts.get(&file.path).copied().unwrap_or(0);
        let open_comments = counts
            .open_comment_counts
            .get(&file.path)
            .copied()
            .unwrap_or(0);
        let mut parts = file.path.split('/').filter(|s| !s.is_empty()).peekable();
        let mut prefix = String::new();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let entry = map.entry(prefix.clone()).or_default();
            entry.findings += findings;
            entry.open_comments += open_comments;
        }
    }
    map
}

#[derive(Default)]
struct DiffOverlays {
    annotations: Vec<DiffAnnotation>,
    gutter_markers: Vec<DiffGutterMarker>,
    decorations: Vec<DiffDecoration>,
}

fn render_tree_count_badge(icon: IconName, count: usize, color: gpui::Hsla) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap(px(2.))
        .child(lucide_icon(icon, px(ICON_MICRO), color))
        .child(
            div()
                .text_size(px(Metrics::TYPE_DESC))
                .font_family(MONO_FONT)
                .text_color(color)
                .child(count.to_string()),
        )
}

fn build_diff_gutter_markers(
    detail: &ReviewDetail,
    revision_audit: Option<&ReviewAuditDetail>,
    visible_paths: &HashSet<&str>,
) -> Vec<DiffGutterMarker> {
    struct PendingGutterMarker {
        id: (&'static str, u64),
        pos: DiffLinePosition,
        label: String,
    }

    let viewed_rev = detail.revision.revision;
    let mut pending: Vec<PendingGutterMarker> = Vec::new();
    let mut by_line: HashMap<DiffLinePosition, usize> = HashMap::new();
    let mut push_marker = |id: (&'static str, u64), pos: DiffLinePosition, label: String| {
        if let Some(&idx) = by_line.get(&pos) {
            pending[idx].label.push('\n');
            pending[idx].label.push_str(&label);
        } else {
            by_line.insert(pos.clone(), pending.len());
            pending.push(PendingGutterMarker { id, pos, label });
        }
    };

    if let Some(audit_detail) = revision_audit {
        for finding in &audit_detail.findings {
            if !is_actionable_finding(finding)
                || finding.file_path.is_empty()
                || !visible_paths.contains(finding.file_path.as_str())
            {
                continue;
            }
            let pos = DiffLinePosition::new(
                SharedString::from(finding.file_path.clone()),
                comment_side_to_diff(finding.side),
                finding.start_line.max(1) as usize,
            );
            push_marker(
                ("gutter-finding", finding.id as u64),
                pos,
                format!("Finding: {}", finding.title),
            );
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
        let pos = DiffLinePosition::new(
            SharedString::from(root.file_path.clone()),
            comment_side_to_diff(root.side),
            root.start_line.max(1) as usize,
        );
        push_marker(
            ("gutter-comment", root.id as u64),
            pos,
            format!("Comment by {}", comment_author_label(root.author)),
        );
    }

    pending
        .into_iter()
        .map(|entry| DiffGutterMarker::new(entry.id, entry.pos).with_label(entry.label))
        .collect()
}

fn build_diff_decorations(
    revision_audit: Option<&ReviewAuditDetail>,
    visible_paths: &HashSet<&str>,
    palette: ThemePalette,
) -> Vec<DiffDecoration> {
    let Some(audit_detail) = revision_audit else {
        return Vec::new();
    };
    let mut out = Vec::new();

    for finding in &audit_detail.findings {
        if !is_actionable_finding(finding)
            || finding.file_path.is_empty()
            || !visible_paths.contains(finding.file_path.as_str())
        {
            continue;
        }
        let start = finding.start_line.max(1) as usize;
        let end = finding.end_line.max(finding.start_line).max(1) as usize;
        let tint = match finding.severity {
            pb::FindingSeverity::Critical | pb::FindingSeverity::High => palette.danger_bg,
            pb::FindingSeverity::Medium => palette.warn_bg,
            _ => palette.info_bg,
        };
        out.push(
            DiffDecoration::new(DiffLineRange::new(
                SharedString::from(finding.file_path.clone()),
                comment_side_to_diff(finding.side),
                start,
                end,
            ))
            .with_background(tint),
        );
    }

    out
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
        into_tree_items_from_children(self.children)
    }
}

fn into_tree_items_from_children(children: BTreeMap<String, DirNodeChild>) -> Vec<TreeItem> {
    children
        .into_values()
        .map(|child| match child {
            DirNodeChild::Dir(sub) => {
                let DirBuilder {
                    name,
                    full_path,
                    children,
                } = compact_dir(sub);
                let id = SharedString::from(format!("dir:{full_path}"));
                TreeItem::new(id, name)
                    .expanded(true)
                    .children(into_tree_items_from_children(children))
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
        palette: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let files_pane_w = self.effective_files_pane_width(window);
        let filtered = self.filtered_files(detail, cx);
        let compare_mode = self.compare_revision > 0;
        let active_files = self.active_files_meta(detail);
        let viewed_count = active_files.iter().filter(|f| f.viewed).count();
        let total_files = active_files.len();
        let view = cx.entity();
        let diff_empty = self.diff_state.read(cx).files().is_empty();

        let toolbar = h_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.))
            .px(px(16.))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .when_some(self.back_return_label(), |el, label| {
                        let view = view.clone();
                        el.child(action_button(
                            ActionButtonSpec {
                                id: "changes-back-return".into(),
                                label: Some(label.into()),
                                icon: Some(IconName::ArrowLeft),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: false,
                                tooltip: Some("Return to previous view (Cmd+[)".into()),
                                palette,
                            },
                            move |window, cx| {
                                view.update(cx, |this, cx| {
                                    this.go_back(window, cx);
                                });
                            },
                        ))
                    })
                    .child(action_button(
                        ActionButtonSpec {
                            id: "changes-toggle-files".into(),
                            label: Some(
                                if self.files_pane_open {
                                    "Hide files"
                                } else {
                                    "Files"
                                }
                                .into(),
                            ),
                            icon: Some(if self.files_pane_open {
                                IconName::PanelLeftClose
                            } else {
                                IconName::PanelLeftOpen
                            }),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: None,
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |_, cx| {
                                view.update(cx, |this, cx| {
                                    this.files_pane_open = !this.files_pane_open;
                                    if !this.files_pane_open {
                                        this.resizing_files_pane = None;
                                    }
                                    cx.notify();
                                });
                            }
                        },
                    ))
                    .child(segmented_control(
                        "changes-mode",
                        vec![SegmentOption::new("Focused"), SegmentOption::new("Stream")],
                        usize::from(!self.focused_mode),
                        palette,
                        {
                            let view = view.clone();
                            move |idx, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.set_focused_mode(idx == 0, window, cx);
                                });
                            }
                        },
                    ))
                    .child(segmented_control(
                        "changes-diff-mode",
                        vec![SegmentOption::new("Unified"), SegmentOption::new("Split")],
                        usize::from(self.diff_mode == DiffMode::Split),
                        palette,
                        {
                            let view = view.clone();
                            move |idx, _, cx| {
                                view.update(cx, |this, cx| {
                                    this.set_diff_mode(
                                        if idx == 1 {
                                            DiffMode::Split
                                        } else {
                                            DiffMode::Unified
                                        },
                                        cx,
                                    );
                                });
                            }
                        },
                    ))
                    .child(segmented_control(
                        "changes-context",
                        vec![SegmentOption::new("Hunks"), SegmentOption::new("Full")],
                        usize::from(self.show_full_context),
                        palette,
                        {
                            let view = view.clone();
                            move |idx, _, cx| {
                                view.update(cx, |this, cx| {
                                    let want_full = idx == 1;
                                    if this.show_full_context != want_full {
                                        this.toggle_full_context(cx);
                                    }
                                });
                            }
                        },
                    ))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "changes-prev-hunk".into(),
                            label: None,
                            icon: Some(IconName::ChevronUp),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: diff_empty,
                            tooltip: Some("Previous change".into()),
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |_, cx| {
                                view.update(cx, |this, cx| {
                                    this.clear_pending_diff_scroll_targets();
                                    this.diff_state
                                        .update(cx, |state, cx| state.previous_change(cx));
                                });
                            }
                        },
                    ))
                    .child(action_button(
                        ActionButtonSpec {
                            id: "changes-next-hunk".into(),
                            label: None,
                            icon: Some(IconName::ChevronDown),
                            variant: ActionVariant::Secondary,
                            size: ActionSize::Standard,
                            disabled: diff_empty,
                            tooltip: Some("Next change".into()),
                            palette,
                        },
                        {
                            let view = view.clone();
                            move |_, cx| {
                                view.update(cx, |this, cx| {
                                    this.clear_pending_diff_scroll_targets();
                                    this.diff_state
                                        .update(cx, |state, cx| state.next_change(cx));
                                });
                            }
                        },
                    )),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .when(compare_mode, |el| {
                        el.child(tone_badge(
                            format!(
                                "Compare r{} -> r{}",
                                self.compare_revision, detail.revision.revision
                            ),
                            palette.info_tone(),
                        ))
                    })
                    .when(!compare_mode, |el| {
                        el.child(neutral_badge(
                            format!("Viewed {viewed_count}/{total_files}"),
                            palette,
                        ))
                    }),
            );

        #[derive(Clone, Copy)]
        struct TreeFileMeta {
            change_type: pb::FileChangeType,
            viewed: bool,
        }

        let counts = self.compute_tree_counts(detail);
        let folder_indicators = compute_folder_indicators(&filtered, &counts);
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

        let sidebar_panel = self.files_pane_open.then(|| {
            div()
                .w(px(files_pane_w))
                .h_full()
                .min_h_0()
                .flex_shrink_0()
                .overflow_hidden()
                .child(
                    v_flex()
                        .size_full()
                        .min_h_0()
                        .overflow_hidden()
                        .bg(palette.surface)
                        .border_r_1()
                        .border_color(palette.border)
                        .p(px(8.))
                        .gap(px(8.))
                        .child({
                            let has_filter = !self.file_filter_input.read(cx).value().is_empty();
                            let view_clear = view.clone();
                            tree_filter_field(
                                "changes-clear-filter",
                                &self.file_filter_input,
                                has_filter,
                                palette,
                                move |window, cx| {
                                    view_clear.update(cx, |this, cx| {
                                        this.file_filter_input.update(cx, |input, cx| {
                                            input.clean(window, cx);
                                        });
                                    });
                                },
                            )
                        })
                        .when(!compare_mode, |el| {
                            let view = view.clone();
                            el.child(h_flex().flex_shrink_0().w_full().min_w_0().child(
                                segmented_control(
                                    "changes-filter",
                                    vec![SegmentOption::new("All"), SegmentOption::new("Findings")],
                                    usize::from(self.findings_only),
                                    palette,
                                    move |idx, window, cx| {
                                        view.update(cx, |this, cx| {
                                            this.set_findings_only(idx == 1, window, cx);
                                        });
                                    },
                                ),
                            ))
                        })
                        .child({
                            let entity_tree = view.clone();
                            div()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_hidden()
                                .child(tree(
                                    &self.tree_state,
                                    move |ix, entry: &TreeEntry, selected, _, cx| {
                                        let palette = ThemePalette::for_mode(cx.theme().mode);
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
                                            let findings_n = counts
                                                .finding_counts
                                                .get(path)
                                                .copied()
                                                .unwrap_or(0);
                                            let comments_n = counts
                                                .open_comment_counts
                                                .get(path)
                                                .copied()
                                                .unwrap_or(0);
                                            let is_viewed =
                                                meta.is_some_and(|m| m.viewed) && !compare_mode;

                                            let tip_path = SharedString::from(file_path.clone());
                                            let indent = 8.0 + entry.depth() as f32 * 16.0;
                                            ListItem::new(SharedString::from(format!(
                                                "tree-row-{ix}"
                                            )))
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
                                                    .gap(px(6.))
                                                    .child(
                                                        h_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .items_center()
                                                            .gap(px(6.))
                                                            .child(
                                                                FileTypeIcon::for_path(path)
                                                                    .render(px(14.), palette),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_size(px(
                                                                        Metrics::TYPE_DESC,
                                                                    ))
                                                                    .font_weight(
                                                                        gpui::FontWeight::MEDIUM,
                                                                    )
                                                                    .truncate()
                                                                    .text_color(if selected {
                                                                        palette.fg
                                                                    } else if is_viewed {
                                                                        palette.fg_subtle
                                                                    } else {
                                                                        palette.fg_muted
                                                                    })
                                                                    .child(item.label.clone()),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .gap(px(5.))
                                                            .when(findings_n > 0, |row| {
                                                                row.child(render_tree_count_badge(
                                                                    IconName::ShieldAlert,
                                                                    findings_n,
                                                                    palette.danger,
                                                                ))
                                                            })
                                                            .when(comments_n > 0, |row| {
                                                                row.child(render_tree_count_badge(
                                                                    IconName::MessageSquare,
                                                                    comments_n,
                                                                    palette.warn,
                                                                ))
                                                            })
                                                            .when(is_viewed, |row| {
                                                                row.child(lucide_icon(
                                                                    IconName::Check,
                                                                    px(12.),
                                                                    palette.ok,
                                                                ))
                                                            })
                                                            .child(
                                                                div()
                                                                    .w(px(16.))
                                                                    .flex()
                                                                    .justify_center()
                                                                    .text_size(px(
                                                                        Metrics::TYPE_META,
                                                                    ))
                                                                    .font_family(MONO_FONT)
                                                                    .font_weight(
                                                                        gpui::FontWeight::MEDIUM,
                                                                    )
                                                                    .text_color(ch_style.fg)
                                                                    .child(ch_style.label),
                                                            ),
                                                    ),
                                            )
                                        } else {
                                            let dir_path =
                                                id_str.strip_prefix("dir:").unwrap_or(id_str);
                                            let tip_dir = SharedString::from(dir_path.to_string());
                                            let ind = folder_indicators
                                                .get(dir_path)
                                                .copied()
                                                .unwrap_or_default();
                                            let indent = 8.0 + entry.depth() as f32 * 16.0;
                                            ListItem::new(SharedString::from(format!(
                                                "tree-dir-{ix}"
                                            )))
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
                                                                palette.fg_subtle,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_size(px(
                                                                        Metrics::TYPE_DESC,
                                                                    ))
                                                                    .font_weight(
                                                                        gpui::FontWeight::MEDIUM,
                                                                    )
                                                                    .text_color(if selected {
                                                                        palette.fg
                                                                    } else {
                                                                        palette.fg_muted
                                                                    })
                                                                    .truncate()
                                                                    .child(item.label.clone()),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .gap(px(5.))
                                                            .when(ind.findings > 0, |row| {
                                                                row.child(render_tree_count_badge(
                                                                    IconName::ShieldAlert,
                                                                    ind.findings,
                                                                    palette.danger,
                                                                ))
                                                            })
                                                            .when(
                                                                ind.findings == 0
                                                                    && ind.open_comments > 0,
                                                                |row| {
                                                                    row.child(
                                                                        render_tree_count_badge(
                                                                            IconName::MessageSquare,
                                                                            ind.open_comments,
                                                                            palette.warn,
                                                                        ),
                                                                    )
                                                                },
                                                            ),
                                                    ),
                                            )
                                        }
                                    },
                                ))
                        }),
                )
        });

        let main_pane = self.render_diff_main_pane(detail, &filtered, palette, cx);
        let right_panel = v_flex()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(main_pane);

        let is_dragging = self.files_pane_open && self.resizing_files_pane.is_some();
        let view_drag_down = view.clone();
        let view_drag_reset = view.clone();
        let view_drag_move = view.clone();
        let view_drag_up = view;

        let resize_handle = vertical_resize_handle(
            "review-changes-resize-handle",
            ResizeHandleAnchor::Left(files_pane_w),
            is_dragging,
            palette,
            move |start_x, window, cx| {
                view_drag_down.update(cx, |this, cx| {
                    this.resizing_files_pane = Some(PaneResizeDrag {
                        start_x,
                        start_width: this.effective_files_pane_width(window),
                    });
                    cx.notify();
                });
            },
            move |_, cx| {
                view_drag_reset.update(cx, |this, cx| {
                    this.files_pane_width = FILES_PANE_DEFAULT_W;
                    cx.notify();
                });
            },
        );

        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .child(toolbar)
            .child(
                h_flex()
                    .id("review-changes-split")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .overflow_hidden()
                    .child(pane_resize_capture_layer(
                        is_dragging,
                        move |ev, window, cx| {
                            if view_drag_move.read(cx).resizing_files_pane.is_none() {
                                return false;
                            }
                            view_drag_move.update(cx, |this, cx| {
                                if !this.files_pane_open {
                                    this.resizing_files_pane = None;
                                    cx.notify();
                                    return false;
                                }
                                let max_w = this.effective_files_pane_max_w(window);
                                let mut width = this.effective_files_pane_width(window);
                                match update_pane_resize_drag(
                                    &mut this.resizing_files_pane,
                                    &mut width,
                                    ev,
                                    FILES_PANE_MIN_W,
                                    max_w,
                                    false,
                                ) {
                                    PaneResizeUpdate::Resized => {
                                        this.files_pane_width = width;
                                        cx.notify();
                                    }
                                    PaneResizeUpdate::Ended => {
                                        cx.notify();
                                    }
                                    PaneResizeUpdate::Unchanged => {}
                                }
                                true
                            })
                        },
                        move |_, cx| {
                            if view_drag_up.read(cx).resizing_files_pane.is_none() {
                                return false;
                            }
                            view_drag_up.update(cx, |this, cx| {
                                if this.resizing_files_pane.take().is_some() {
                                    cx.notify();
                                    this.files_pane_open
                                } else {
                                    false
                                }
                            })
                        },
                    ))
                    .when_some(sidebar_panel, |el, panel| el.child(panel))
                    .child(right_panel)
                    .when(self.files_pane_open, |el| el.child(resize_handle)),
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
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if filtered.is_empty() {
            return div()
                .flex_1()
                .min_w_0()
                .p(px(Metrics::PAGE_EDGE))
                .child(surface_card(palette).child(empty_state(
                    IconName::FileCode,
                    "No matching files",
                    "No changed files match the active filter.",
                    None,
                    palette,
                )))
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
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_2()
                    .px(px(14.))
                    .py(px(8.))
                    .bg(palette.surface)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .text_color(palette.fg_muted)
                                    .child(format!(
                                        "File {} of {}",
                                        active_idx + 1,
                                        filtered.len()
                                    )),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(Metrics::TYPE_DESC))
                                    .font_family(MONO_FONT)
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(current_path),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.))
                            .when(!compare_mode && file_id > 0, |el| {
                                let entity = entity.clone();
                                el.child(action_button(
                                    ActionButtonSpec {
                                        id: "focused-toggle-viewed".into(),
                                        label: Some(
                                            if current_viewed {
                                                "Viewed"
                                            } else {
                                                "Mark viewed"
                                            }
                                            .into(),
                                        ),
                                        icon: current_viewed.then_some(IconName::Check),
                                        variant: ActionVariant::Secondary,
                                        size: ActionSize::Row,
                                        disabled: self.busy,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.toggle_file_viewed(
                                                file_id,
                                                !current_viewed,
                                                window,
                                                cx,
                                            );
                                        });
                                    },
                                ))
                            })
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "focused-prev-file".into(),
                                    label: Some("Previous".into()),
                                    icon: Some(IconName::ChevronLeft),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: prev_path.is_none(),
                                    tooltip: None,
                                    palette,
                                },
                                {
                                    let entity = entity.clone();
                                    move |window, cx| {
                                        if let Some(p) = &prev_path {
                                            entity.update(cx, |this, cx| {
                                                this.select_file_by_path(p, window, cx);
                                            });
                                        }
                                    }
                                },
                            ))
                            .child(action_button(
                                ActionButtonSpec {
                                    id: "focused-next-file".into(),
                                    label: Some("Next".into()),
                                    icon: Some(IconName::ChevronRight),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: next_path.is_none(),
                                    tooltip: None,
                                    palette,
                                },
                                {
                                    let entity = entity.clone();
                                    move |window, cx| {
                                        if let Some(p) = &next_path {
                                            entity.update(cx, |this, cx| {
                                                this.select_file_by_path(p, window, cx);
                                            });
                                        }
                                    }
                                },
                            )),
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
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(
                        div()
                            .p(px(Metrics::PAGE_EDGE))
                            .child(surface_card(palette).child(empty_state(
                                IconName::FileCode,
                                "Diff omitted",
                                format!("Diff omitted: {reason}"),
                                None,
                                palette,
                            ))),
                    )
                    .into_any_element();
            }
            if let Some(err) = self.file_errors.get(&key) {
                let err_text = err.clone();
                let meta_owned = (*meta).clone();
                return v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(div().p(px(Metrics::PAGE_EDGE)).child(error_panel(
                        "focused-file-error",
                        err_text,
                        palette,
                        Some(Box::new(move |window, cx| {
                            entity.update(cx, |this, cx| {
                                this.retry_file_load(&meta_owned, window, cx);
                            });
                        })),
                    )))
                    .into_any_element();
            }
            if self.file_load_tasks.contains_key(&key) {
                return v_flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .size_full()
                    .when_some(focused_header, |el, h| el.child(h))
                    .child(
                        div()
                            .p(px(Metrics::PAGE_EDGE))
                            .child(surface_card(palette).child(empty_state(
                                IconName::FileCode,
                                "Loading diff",
                                format!("Loading diff for {}...", meta.path),
                                None,
                                palette,
                            ))),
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
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .px(px(14.))
                    .py(px(6.))
                    .gap(px(10.))
                    .bg(palette.surface)
                    .border_b_1()
                    .border_color(palette.border)
                    .when(status_counts.pending > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.info)
                                .child(format!("Loading {} file(s)...", status_counts.pending)),
                        )
                    })
                    .when(status_counts.omitted > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "{} omitted/binary file(s) excluded from stream",
                                    status_counts.omitted
                                )),
                        )
                    })
                    .when(self.stream_truncated_count > 0, |el| {
                        el.child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child(format!(
                                    "Showing first {} files; filter or switch to Focused mode for remaining {} file(s)",
                                    super::detail::MAX_STREAM_MODE_FILES,
                                    self.stream_truncated_count
                                )),
                        )
                    })
                    .when(status_counts.failed > 0, |el| {
                        let entity = entity.clone();
                        el.child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .text_size(px(Metrics::TYPE_DESC))
                                        .text_color(palette.danger)
                                        .child(format!(
                                            "{} file(s) failed to load",
                                            status_counts.failed
                                        )),
                                )
                                .child(action_button(
                                    ActionButtonSpec {
                                        id: "stream-retry-failed".into(),
                                        label: Some("Retry failed".into()),
                                        icon: Some(IconName::RotateCcw),
                                        variant: ActionVariant::Secondary,
                                        size: ActionSize::Row,
                                        disabled: false,
                                        tooltip: None,
                                        palette,
                                    },
                                    move |window, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.retry_failed_files(window, cx);
                                        });
                                    },
                                )),
                        )
                    }),
            )
        } else {
            None
        };

        let overlays = if compare_mode {
            DiffOverlays::default()
        } else {
            let visible_paths: HashSet<&str> =
                visible_files.iter().map(|f| f.path.as_str()).collect();
            let revision_audit = self.revision_audit(detail);
            DiffOverlays {
                annotations: self.build_diff_annotations(detail, &visible_paths),
                gutter_markers: build_diff_gutter_markers(detail, revision_audit, &visible_paths),
                decorations: build_diff_decorations(revision_audit, &visible_paths, palette),
            }
        };

        let diff_files_count = self.diff_state.read(cx).files().len();
        let entity_header = entity.clone();
        let entity_gutter = entity.clone();
        let entity_ann = entity.clone();
        let entity_add = entity;

        let mut diff_el = Diff::new(&self.diff_state)
            .flex_1()
            .min_h_0()
            .size_full()
            .line_number(true)
            .syntax_highlight(true)
            .soft_wrap(false)
            .change_indicator(DiffChangeIndicator::Bars)
            .hover_highlight(DiffHoverHighlight::Both)
            .render_header_prefix(|diff_file, _window, cx| {
                let palette = ThemePalette::for_mode(cx.theme().mode);
                FileTypeIcon::for_path(diff_file.path()).render(px(ICON_ROW), palette)
            })
            .render_header_suffix(move |diff_file, _window, cx| {
                let view = entity_header.read(cx);
                let Some(detail) = &view.detail else {
                    return h_flex().into_any_element();
                };
                let palette = ThemePalette::for_mode(cx.theme().mode);
                let compare_mode = view.compare_revision > 0;
                let focused_mode = view.focused_mode;
                let meta = view.active_file_meta_by_path(detail, diff_file.path().as_ref());
                let file_id = meta.map_or(0, |m| m.id);
                let viewed = meta.is_some_and(|m| m.viewed);
                let (added, deleted) = if compare_mode {
                    // CompareFilesMeta zeroes line counts server-side; read exact snapshot counts.
                    (diff_file.additions(), diff_file.deletions())
                } else {
                    (
                        meta.map(|m| m.added_lines.max(0) as usize)
                            .unwrap_or_else(|| diff_file.additions()),
                        meta.map(|m| m.deleted_lines.max(0) as usize)
                            .unwrap_or_else(|| diff_file.deletions()),
                    )
                };
                let added_dbg_path = diff_file.path().clone();
                let deleted_dbg_path = diff_file.path().clone();
                let busy = view.busy;
                let entity_view = entity_header.clone();

                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .when(added > 0, |el| {
                        el.child(
                            div()
                                .debug_selector(move || format!("diff-added-{added_dbg_path}"))
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(palette.ok)
                                .child(format!("+{added}")),
                        )
                    })
                    .when(deleted > 0, |el| {
                        el.child(
                            div()
                                .debug_selector(move || format!("diff-deleted-{deleted_dbg_path}"))
                                .text_size(px(Metrics::TYPE_META))
                                .font_family(MONO_FONT)
                                .text_color(palette.danger)
                                .child(format!("-{deleted}")),
                        )
                    })
                    .when(!compare_mode && !focused_mode && file_id > 0, |el| {
                        let (bg, border, fg) = if viewed {
                            (palette.ok_bg, palette.ok_border, palette.ok)
                        } else {
                            (
                                gpui::transparent_black(),
                                palette.border_subtle,
                                palette.fg_muted,
                            )
                        };
                        let label = if viewed { "Viewed" } else { "Mark viewed" };
                        el.child(
                            div()
                                .id(SharedString::from(format!("hdr-viewed-{file_id}")))
                                .h(px(24.))
                                .px(px(8.))
                                .rounded(px(Metrics::RADIUS_SM))
                                .border_1()
                                .border_color(border)
                                .bg(bg)
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_size(px(Metrics::TYPE_META))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(fg)
                                .whitespace_nowrap()
                                .when(busy, |b| b.opacity(0.45))
                                .when(!busy, |b| {
                                    b.cursor_pointer()
                                        .when(!viewed, |u| {
                                            u.hover(move |s| {
                                                s.bg(palette.surface_2)
                                                    .border_color(palette.border_strong)
                                                    .text_color(palette.fg)
                                            })
                                        })
                                        .on_click(move |_, window, cx| {
                                            entity_view.update(cx, |this, cx| {
                                                this.toggle_file_viewed(
                                                    file_id, !viewed, window, cx,
                                                );
                                            });
                                        })
                                })
                                .when(viewed, |b| {
                                    b.child(lucide_icon(IconName::Check, px(12.), palette.ok))
                                })
                                .child(label),
                        )
                    })
                    .into_any_element()
            });

        if !compare_mode {
            diff_el = diff_el
                .gutter_markers(overlays.gutter_markers)
                .render_gutter_marker(move |marker, _window, cx| {
                    let palette = ThemePalette::for_mode(cx.theme().mode);
                    let label = marker.label().clone();
                    let gutter_finding_id = match marker.id() {
                        ElementId::NamedInteger(name, raw_id) if name == "gutter-finding" => {
                            Some(*raw_id as i64)
                        }
                        _ => None,
                    };
                    let is_finding = gutter_finding_id.is_some();
                    let (icon, color) = if is_finding {
                        (IconName::ShieldAlert, palette.danger)
                    } else {
                        (IconName::MessageSquare, palette.warn)
                    };
                    let marker_pos = marker.position().clone();
                    let entity_click = entity_gutter.clone();
                    Button::new(marker.id().clone())
                        .when_some(gutter_finding_id, |el, fid| {
                            el.debug_selector(move || format!("gutter-finding-{fid}"))
                        })
                        .ghost()
                        .xsmall()
                        .icon(lucide_icon(icon, px(ICON_MICRO), color))
                        .tooltip(label)
                        .on_click(move |_, window, cx| {
                            if let Some(fid) = gutter_finding_id {
                                entity_click.update(cx, |this, cx| {
                                    this.open_finding_in_findings_tab(fid, window, cx);
                                });
                            } else {
                                entity_click.update(cx, |this, cx| {
                                    this.clear_pending_diff_scroll_targets();
                                    this.diff_state.update(cx, |state, cx| {
                                        state.scroll_to_line(marker_pos.clone(), cx);
                                    });
                                });
                            }
                        })
                })
                .decorations(overlays.decorations)
                .annotations(overlays.annotations)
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
            .min_w_0()
            .min_h_0()
            .size_full()
            .overflow_hidden()
            .when_some(focused_header, |el, h| el.child(h))
            .when_some(status_strip, |el, s| el.child(s))
            .child(if diff_files_count == 0 {
                div()
                    .flex_1()
                    .min_w_0()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(surface_card(palette).child(empty_state(
                        IconName::FileCode,
                        "No file selected",
                        "Select a changed file to inspect its diff.",
                        None,
                        palette,
                    )))
                    .into_any_element()
            } else {
                diff_el.into_any_element()
            })
            .into_any_element()
    }

    pub(super) fn build_diff_annotations(
        &self,
        detail: &ReviewDetail,
        visible_paths: &HashSet<&str>,
    ) -> Vec<DiffAnnotation> {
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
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
                    let view = cx.entity();
                    let cancel_view = view.clone();
                    return composer_card(
                        ComposerCardSpec {
                            title: None,
                            location: Some(loc.into()),
                            header_hint: None,
                            footer_hint: Some("Cmd/Ctrl+Enter".into()),
                            submit_id: "inline-composer-submit".into(),
                            submit_label: "Comment".into(),
                            submit_icon: Some(IconName::Send),
                            submit_variant: ActionVariant::Primary,
                            button_size: ActionSize::Row,
                            disabled: self.busy || self.is_switching_view(),
                            palette,
                        },
                        &composer.input,
                        Some(ComposerCancelSpec {
                            id: "inline-composer-cancel".into(),
                            label: "Cancel".into(),
                            on_click: Box::new(move |_, cx| {
                                cancel_view.update(cx, |this, cx| {
                                    this.cancel_inline_composer(cx);
                                });
                            }),
                        }),
                        move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.submit_inline_comment(window, cx);
                            });
                        },
                        window,
                        cx,
                    );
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
                        window,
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
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let sev = finding_severity_style(finding.severity, palette);
        let fid = finding.id;
        let view = cx.entity();
        surface_card(palette)
            .border_color(sev.border)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .p(px(10.))
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(tone_badge(sev.label, sev.into()))
                                    .when(!finding.reviewer.is_empty(), |el| {
                                        el.child(tone_badge(
                                            finding.reviewer.clone(),
                                            palette.ai_tone(),
                                        ))
                                    })
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_size(px(Metrics::TYPE_DESC))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child(finding.title.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .debug_selector(move || format!("inline-finding-tab-{fid}"))
                                    .child(action_button(
                                        ActionButtonSpec {
                                            id: SharedString::from(format!(
                                                "inline-finding-tab-{fid}"
                                            )),
                                            label: Some("Inspect in Findings".into()),
                                            icon: None,
                                            variant: ActionVariant::Ghost,
                                            size: ActionSize::Row,
                                            disabled: false,
                                            tooltip: None,
                                            palette,
                                        },
                                        move |window, cx| {
                                            view.update(cx, |this, cx| {
                                                this.open_finding_in_findings_tab(fid, window, cx);
                                            });
                                        },
                                    )),
                            ),
                    )
                    .when(!finding.body_md.trim().is_empty(), |el| {
                        el.child(markdown_view(
                            SharedString::from(format!("inline-finding-body-{fid}")),
                            finding.body_md.clone(),
                            self.mermaid_plugin.clone(),
                            palette,
                        ))
                    }),
            )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(path: &str, viewed: bool) -> ReviewFileMeta {
        ReviewFileMeta {
            id: 1,
            path: path.to_string(),
            change_type: pb::FileChangeType::Modified,
            language: "rust".to_string(),
            added_lines: 1,
            viewed,
            ..Default::default()
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    struct TreeEntrySummary {
        id: &'static str,
        label: &'static str,
    }

    #[derive(Debug, PartialEq, Eq)]
    struct OwnedTreeEntry {
        id: String,
        label: String,
    }

    fn collect_tree_ids_and_labels(items: &[TreeItem]) -> Vec<OwnedTreeEntry> {
        let mut out = Vec::new();
        for item in items {
            out.push(OwnedTreeEntry {
                id: item.id.to_string(),
                label: item.label.to_string(),
            });
            out.extend(collect_tree_ids_and_labels(&item.children));
        }
        out
    }

    #[test]
    fn build_file_tree_compaction_and_ids_table() {
        struct Case {
            name: &'static str,
            paths: &'static [&'static str],
            expected: &'static [TreeEntrySummary],
        }

        let cases = [
            Case {
                name: "single-child chain compacts directory label and path while keeping file id",
                paths: &["a/b/c/main.rs"],
                expected: &[
                    TreeEntrySummary {
                        id: "dir:a/b/c",
                        label: "a/b/c",
                    },
                    TreeEntrySummary {
                        id: "file:a/b/c/main.rs",
                        label: "main.rs",
                    },
                ],
            },
            Case {
                name: "compaction stops at branching directory",
                paths: &["src/ui/review/a.rs", "src/ui/other/b.rs"],
                expected: &[
                    TreeEntrySummary {
                        id: "dir:src/ui",
                        label: "src/ui",
                    },
                    TreeEntrySummary {
                        id: "dir:src/ui/other",
                        label: "other",
                    },
                    TreeEntrySummary {
                        id: "file:src/ui/other/b.rs",
                        label: "b.rs",
                    },
                    TreeEntrySummary {
                        id: "dir:src/ui/review",
                        label: "review",
                    },
                    TreeEntrySummary {
                        id: "file:src/ui/review/a.rs",
                        label: "a.rs",
                    },
                ],
            },
            Case {
                name: "direct file at parent stops compaction",
                paths: &["src/lib.rs", "src/ui/a.rs"],
                expected: &[
                    TreeEntrySummary {
                        id: "dir:src",
                        label: "src",
                    },
                    TreeEntrySummary {
                        id: "dir:src/ui",
                        label: "ui",
                    },
                    TreeEntrySummary {
                        id: "file:src/ui/a.rs",
                        label: "a.rs",
                    },
                    TreeEntrySummary {
                        id: "file:src/lib.rs",
                        label: "lib.rs",
                    },
                ],
            },
            Case {
                name: "root file stays top-level without directory wrapper",
                paths: &["Cargo.toml"],
                expected: &[TreeEntrySummary {
                    id: "file:Cargo.toml",
                    label: "Cargo.toml",
                }],
            },
        ];

        for case in cases {
            let owned: Vec<ReviewFileMeta> = case.paths.iter().map(|p| meta(p, false)).collect();
            let refs: Vec<&ReviewFileMeta> = owned.iter().collect();
            let items = build_file_tree_items(&refs);
            let actual = collect_tree_ids_and_labels(&items);
            let expected: Vec<OwnedTreeEntry> = case
                .expected
                .iter()
                .map(|entry| OwnedTreeEntry {
                    id: entry.id.to_string(),
                    label: entry.label.to_string(),
                })
                .collect();
            assert_eq!(actual, expected, "case: {}", case.name);
        }
    }

    #[test]
    fn compute_folder_indicators_rollup_table() {
        let files = [
            meta("src/ui/review/a.rs", false),
            meta("src/ui/review/b.rs", true),
            meta("src/lib.rs", false),
        ];
        let refs: Vec<&ReviewFileMeta> = files.iter().collect();
        let mut counts = TreeCounts::default();
        counts
            .finding_counts
            .insert("src/ui/review/a.rs".to_string(), 2);
        counts
            .open_comment_counts
            .insert("src/ui/review/b.rs".to_string(), 3);
        counts
            .open_comment_counts
            .insert("src/lib.rs".to_string(), 1);

        struct Case {
            name: &'static str,
            dir: &'static str,
            expected: FolderIndicator,
        }

        let cases = [
            Case {
                name: "rolls up findings and comments to root dir",
                dir: "src",
                expected: FolderIndicator {
                    findings: 2,
                    open_comments: 4,
                },
            },
            Case {
                name: "rolls up compacted nested chain prefixes",
                dir: "src/ui/review",
                expected: FolderIndicator {
                    findings: 2,
                    open_comments: 3,
                },
            },
        ];

        let map = compute_folder_indicators(&refs, &counts);
        for case in cases {
            assert_eq!(
                map.get(case.dir).copied().unwrap_or_default(),
                case.expected,
                "case: {}",
                case.name
            );
        }
    }

    #[test]
    fn build_diff_gutter_markers_and_decorations_table() {
        use crate::api::{ReviewComment, ReviewCommentThread, ReviewRevision};

        let visible_meta = meta("src/lib.rs", false);
        let detail = ReviewDetail {
            revision: ReviewRevision {
                revision: 2,
                ..Default::default()
            },
            comments: vec![
                ReviewCommentThread {
                    root: ReviewComment {
                        id: 20,
                        revision: 2,
                        file_path: "src/lib.rs".to_string(),
                        side: pb::CommentSide::After,
                        start_line: 4,
                        end_line: 4,
                        author: pb::CommentAuthor::Human,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                },
                ReviewCommentThread {
                    root: ReviewComment {
                        id: 21,
                        revision: 1,
                        file_path: "src/lib.rs".to_string(),
                        side: pb::CommentSide::After,
                        start_line: 8,
                        end_line: 8,
                        author: pb::CommentAuthor::Agent,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                },
                ReviewCommentThread {
                    root: ReviewComment {
                        id: 22,
                        revision: 2,
                        file_path: "src/lib.rs".to_string(),
                        side: pb::CommentSide::General,
                        start_line: 1,
                        end_line: 1,
                        author: pb::CommentAuthor::Human,
                        ..Default::default()
                    },
                    replies: Vec::new(),
                },
            ],
            ..Default::default()
        };

        let audit = ReviewAuditDetail {
            findings: vec![
                ReviewFinding {
                    id: 10,
                    file_path: "src/lib.rs".to_string(),
                    side: pb::CommentSide::After,
                    start_line: 4,
                    end_line: 7,
                    severity: pb::FindingSeverity::High,
                    title: "Missing bounds check".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 11,
                    file_path: "src/lib.rs".to_string(),
                    side: pb::CommentSide::After,
                    start_line: 12,
                    end_line: 12,
                    severity: pb::FindingSeverity::Low,
                    title: "Dismissed item".to_string(),
                    triage_status: pb::FindingTriageStatus::Dismissed,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 12,
                    file_path: "src/hidden.rs".to_string(),
                    side: pb::CommentSide::Before,
                    start_line: 2,
                    end_line: 3,
                    severity: pb::FindingSeverity::Medium,
                    title: "Filtered out file".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    ..Default::default()
                },
                ReviewFinding {
                    id: 13,
                    file_path: "src/lib.rs".to_string(),
                    side: pb::CommentSide::Before,
                    start_line: 15,
                    end_line: 16,
                    severity: pb::FindingSeverity::Medium,
                    title: "Medium warning".to_string(),
                    triage_status: pb::FindingTriageStatus::Confirmed,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let visible_paths = HashSet::from([visible_meta.path.as_str()]);
        let markers = build_diff_gutter_markers(&detail, Some(&audit), &visible_paths);
        assert_eq!(markers.len(), 2);
        assert_eq!(markers[0].id(), &ElementId::from(("gutter-finding", 10u64)));
        assert_eq!(
            markers[0].label().as_ref(),
            "Finding: Missing bounds check\nComment by human"
        );
        assert_eq!(markers[0].position().line(), 4);
        assert_eq!(markers[0].position().side(), DiffSide::Modified);
        assert_eq!(markers[1].label().as_ref(), "Finding: Medium warning");
        assert_eq!(markers[1].position().side(), DiffSide::Original);

        let palette = ThemePalette::for_mode(gpui_component::ThemeMode::Dark);
        let decs = build_diff_decorations(Some(&audit), &visible_paths, palette);
        assert_eq!(decs.len(), 2);
        assert_eq!(decs[0].range().start(), 4);
        assert_eq!(decs[0].range().end(), 7);
        assert_eq!(decs[0].range().side(), DiffSide::Modified);
        assert_eq!(decs[0].background(), Some(palette.danger_bg));
        assert_eq!(decs[1].range().start(), 15);
        assert_eq!(decs[1].range().end(), 16);
        assert_eq!(decs[1].range().side(), DiffSide::Original);
        assert_eq!(decs[1].background(), Some(palette.warn_bg));
    }
}
