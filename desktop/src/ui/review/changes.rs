use std::collections::{BTreeMap, HashMap, HashSet};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, ElementId, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::diff::{
    Diff, DiffAnnotation, DiffChangeIndicator, DiffDecoration, DiffGutterMarker,
    DiffHoverHighlight, DiffLinePosition, DiffLineRange, DiffMode, DiffSide,
};
use gpui_component::input::{Input, Textarea};
use gpui_component::list::ListItem;
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::text::TextView;
use gpui_component::tree::{TreeEntry, TreeItem, tree};
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    ReviewAuditDetail, ReviewDetail, ReviewFileMeta, ReviewFinding, is_actionable_finding,
};
use crate::assets::{FileTypeIcon, ICON_MICRO, ICON_ROW, lucide_icon};
use crate::pb;
use crate::state::ReviewFileCacheKey;
use crate::theme::{GruvboxPalette, MONO_FONT};

use super::badges::{
    file_change_style, finding_severity_style, now_unix_secs, status_pill, tone_pill,
};
use super::detail::ReviewDetailView;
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
    unviewed_files: usize,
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
    compare_mode: bool,
) -> HashMap<String, FolderIndicator> {
    let mut map: HashMap<String, FolderIndicator> = HashMap::new();
    for file in files {
        let findings = counts.finding_counts.get(&file.path).copied().unwrap_or(0);
        let open_comments = counts
            .open_comment_counts
            .get(&file.path)
            .copied()
            .unwrap_or(0);
        let unviewed = usize::from(!compare_mode && !file.viewed);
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
            entry.unviewed_files += unviewed;
        }
    }
    map
}

fn render_indent_guides(depth: usize, palette: GruvboxPalette) -> impl IntoElement {
    let guide_color = palette.border.opacity(0.6);
    h_flex()
        .items_center()
        .flex_shrink_0()
        .children((0..depth).map(move |_| {
            div()
                .w(px(12.))
                .h(px(20.))
                .flex()
                .items_center()
                .pl(px(5.))
                .child(div().w(px(1.)).h_full().bg(guide_color))
        }))
}

fn build_diff_gutter_markers(
    detail: &ReviewDetail,
    revision_audit: Option<&ReviewAuditDetail>,
    visible_files: &[&ReviewFileMeta],
) -> Vec<DiffGutterMarker> {
    let visible_paths: HashSet<&str> = visible_files.iter().map(|f| f.path.as_str()).collect();
    let viewed_rev = detail.revision.revision;
    let mut out = Vec::new();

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
            out.push(
                DiffGutterMarker::new(("gutter-finding", finding.id as u64), pos)
                    .with_label(format!("Finding: {}", finding.title)),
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
        out.push(
            DiffGutterMarker::new(("gutter-comment", root.id as u64), pos)
                .with_label(format!("Comment by {}", comment_author_label(root.author))),
        );
    }

    out
}

fn build_diff_decorations(
    revision_audit: Option<&ReviewAuditDetail>,
    visible_files: &[&ReviewFileMeta],
    palette: GruvboxPalette,
) -> Vec<DiffDecoration> {
    let Some(audit_detail) = revision_audit else {
        return Vec::new();
    };
    let visible_paths: HashSet<&str> = visible_files.iter().map(|f| f.path.as_str()).collect();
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
            pb::FindingSeverity::Critical | pb::FindingSeverity::High => {
                palette.danger_bg.opacity(0.35)
            }
            pb::FindingSeverity::Medium => palette.warn_bg.opacity(0.35),
            _ => palette.info_bg.opacity(0.28),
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
        self.children
            .into_values()
            .map(|child| match child {
                DirNodeChild::Dir(sub) => {
                    let compacted = compact_dir(sub);
                    let id = SharedString::from(format!("dir:{}", compacted.full_path));
                    let label = SharedString::from(compacted.name.clone());
                    TreeItem::new(id, label)
                        .expanded(true)
                        .children(compacted.into_tree_items())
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
                                this.files_pane_open = !this.files_pane_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("changes-mode-focused")
                            .xsmall()
                            .icon(IconName::FileCode)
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
                            .icon(IconName::Files)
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
                            .icon(IconName::Rows2)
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
                            .icon(IconName::Columns2)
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
                            .icon(IconName::UnfoldVertical)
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
        let folder_indicators = compute_folder_indicators(&filtered, &counts, compare_mode);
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
                                        .icon(lucide_icon(
                                            IconName::X,
                                            px(ICON_MICRO),
                                            palette.fg_muted,
                                        ))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.file_filter_input.update(cx, |input, cx| {
                                                input.clean(window, cx);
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
                                            .pl(px(6.))
                                            .pr(px(6.))
                                            .py(px(2.))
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
                                                            .gap(px(5.))
                                                            .child(render_indent_guides(
                                                                entry.depth(),
                                                                palette,
                                                            ))
                                                            .child(div().w(px(12.)).flex_shrink_0())
                                                            .child(
                                                                FileTypeIcon::for_path(path)
                                                                    .render(px(ICON_ROW), palette),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_xs()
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
                                                                row.child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap(px(2.))
                                                                        .child(lucide_icon(
                                                                            IconName::ShieldAlert,
                                                                            px(11.),
                                                                            palette.danger,
                                                                        ))
                                                                        .child(
                                                                            div()
                                                                                .text_xs()
                                                                                .font_family(
                                                                                    MONO_FONT,
                                                                                )
                                                                                .text_color(
                                                                                    palette.danger,
                                                                                )
                                                                                .child(
                                                                                    findings_n
                                                                                        .to_string(),
                                                                                ),
                                                                        ),
                                                                )
                                                            })
                                                            .when(comments_n > 0, |row| {
                                                                row.child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap(px(2.))
                                                                        .child(lucide_icon(
                                                                            IconName::MessageSquare,
                                                                            px(11.),
                                                                            palette.warn,
                                                                        ))
                                                                        .child(
                                                                            div()
                                                                                .text_xs()
                                                                                .font_family(
                                                                                    MONO_FONT,
                                                                                )
                                                                                .text_color(
                                                                                    palette.warn,
                                                                                )
                                                                                .child(
                                                                                    comments_n
                                                                                        .to_string(),
                                                                                ),
                                                                        ),
                                                                )
                                                            })
                                                            .when(is_viewed, |row| {
                                                                row.child(lucide_icon(
                                                                    IconName::Check,
                                                                    px(11.5),
                                                                    palette.ok,
                                                                ))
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
                                                                    .text_color(ch_style.fg)
                                                                    .child(ch_style.label),
                                                            ),
                                                    ),
                                            )
                                    } else {
                                        let dir_path = id_str.strip_prefix("dir:").unwrap_or(id_str);
                                        let ind = folder_indicators
                                            .get(dir_path)
                                            .copied()
                                            .unwrap_or_default();
                                        ListItem::new(SharedString::from(format!("tree-dir-{ix}")))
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
                                                                palette,
                                                            ))
                                                            .child(lucide_icon(
                                                                if entry.is_expanded() {
                                                                    IconName::ChevronDown
                                                                } else {
                                                                    IconName::ChevronRight
                                                                },
                                                                px(11.5),
                                                                palette.fg_subtle,
                                                            ))
                                                            .child(lucide_icon(
                                                                if entry.is_expanded() {
                                                                    IconName::FolderOpen
                                                                } else {
                                                                    IconName::Folder
                                                                },
                                                                px(ICON_ROW),
                                                                palette.fg_muted,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .text_xs()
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
                                                                row.child(
                                                                    h_flex()
                                                                        .items_center()
                                                                        .gap(px(2.))
                                                                        .child(lucide_icon(
                                                                            IconName::ShieldAlert,
                                                                            px(11.),
                                                                            palette.danger,
                                                                        ))
                                                                        .child(
                                                                            div()
                                                                                .text_xs()
                                                                                .font_family(
                                                                                    MONO_FONT,
                                                                                )
                                                                                .text_color(
                                                                                    palette.danger,
                                                                                )
                                                                                .child(
                                                                                    ind.findings
                                                                                        .to_string(),
                                                                                ),
                                                                        ),
                                                                )
                                                            })
                                                            .when(
                                                                ind.findings == 0
                                                                    && ind.open_comments > 0,
                                                                |row| {
                                                                    row.child(
                                                                        h_flex()
                                                                            .items_center()
                                                                            .gap(px(2.))
                                                                            .child(lucide_icon(
                                                                                IconName::MessageSquare,
                                                                                px(11.),
                                                                                palette.warn,
                                                                            ))
                                                                            .child(
                                                                                div()
                                                                                    .text_xs()
                                                                                    .font_family(
                                                                                        MONO_FONT,
                                                                                    )
                                                                                    .text_color(
                                                                                        palette.warn,
                                                                                    )
                                                                                    .child(
                                                                                        ind.open_comments
                                                                                            .to_string(),
                                                                                    ),
                                                                            ),
                                                                    )
                                                                },
                                                            )
                                                            .when(
                                                                ind.findings == 0
                                                                    && ind.open_comments == 0
                                                                    && ind.unviewed_files > 0
                                                                    && !compare_mode,
                                                                |row| {
                                                                    row.child(
                                                                        div()
                                                                            .size(px(6.))
                                                                            .rounded_full()
                                                                            .bg(palette
                                                                                .info
                                                                                .opacity(0.75)),
                                                                    )
                                                                },
                                                            ),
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
                                    .font_family(MONO_FONT)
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
                                        .when(current_viewed, |b| b.icon(IconName::Check))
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
                                    .icon(IconName::ChevronLeft)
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
                                    .icon(IconName::ChevronRight)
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
                                        .icon(IconName::RotateCcw)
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

        let (annotations, gutter_markers, decorations) = if compare_mode {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let revision_audit = self.revision_audit(detail);
            (
                self.build_diff_annotations(detail, &visible_files),
                build_diff_gutter_markers(detail, revision_audit, &visible_files),
                build_diff_decorations(revision_audit, &visible_files, palette),
            )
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
            .change_indicator(DiffChangeIndicator::Bars)
            .hover_highlight(DiffHoverHighlight::Both)
            .render_header_prefix(|diff_file, _window, cx| {
                let palette = GruvboxPalette::for_mode(cx.theme().mode);
                FileTypeIcon::for_path(diff_file.path()).render(px(ICON_ROW), palette)
            })
            .render_header_suffix(move |diff_file, _window, cx| {
                let path = diff_file.path().to_string();
                let view = entity_header.read(cx);
                let Some(detail) = &view.detail else {
                    return h_flex().into_any_element();
                };
                let palette = GruvboxPalette::for_mode(cx.theme().mode);
                let compare_mode = view.compare_revision > 0;
                let focused_mode = view.focused_mode;
                let diff_state = view.diff_state.clone();
                let meta = view
                    .active_files_meta(detail)
                    .iter()
                    .find(|f| f.path == path);
                let file_id = meta.map_or(0, |m| m.id);
                let viewed = meta.is_some_and(|m| m.viewed);
                let hunk_count = meta
                    .and_then(|m| {
                        view.file_cache
                            .peek(&view.cache_key_for_meta(detail, m))
                            .map(|entry| entry.hunk_count)
                    })
                    .unwrap_or(0);
                let busy = view.busy;
                let entity_view = entity_header.clone();

                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .when(hunk_count > 0, |el| {
                        let hunk_label = if hunk_count == 1 {
                            "1 hunk".to_string()
                        } else {
                            format!("{hunk_count} hunks")
                        };
                        let prev_state = diff_state.clone();
                        let next_state = diff_state.clone();
                        el.child(
                            div()
                                .text_xs()
                                .font_family(MONO_FONT)
                                .text_color(palette.fg_subtle)
                                .child(hunk_label),
                        )
                        .child(
                            Button::new(SharedString::from(format!("hdr-prev-hunk-{path}")))
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(
                                    IconName::ChevronUp,
                                    px(ICON_MICRO),
                                    palette.fg_muted,
                                ))
                                .tooltip("Previous change")
                                .on_click(move |_, _, cx| {
                                    prev_state.update(cx, |state, cx| state.previous_change(cx));
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("hdr-next-hunk-{path}")))
                                .ghost()
                                .xsmall()
                                .icon(lucide_icon(
                                    IconName::ChevronDown,
                                    px(ICON_MICRO),
                                    palette.fg_muted,
                                ))
                                .tooltip("Next change")
                                .on_click(move |_, _, cx| {
                                    next_state.update(cx, |state, cx| state.next_change(cx));
                                }),
                        )
                    })
                    .when(!compare_mode && !focused_mode && file_id > 0, |el| {
                        el.child(
                            Button::new(SharedString::from(format!("hdr-viewed-{file_id}")))
                                .xsmall()
                                .when(viewed, |b| b.icon(IconName::Check))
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
                .gutter_markers(gutter_markers)
                .render_gutter_marker(|marker, _window, cx| {
                    let palette = GruvboxPalette::for_mode(cx.theme().mode);
                    let label = marker.label().clone();
                    let (icon, color) = if label.as_ref().starts_with("Finding:") {
                        (IconName::ShieldAlert, palette.danger)
                    } else {
                        (IconName::MessageSquare, palette.warn)
                    };
                    Button::new(marker.id().clone())
                        .ghost()
                        .xsmall()
                        .icon(lucide_icon(icon, px(11.), color))
                        .tooltip(label)
                })
                .decorations(decorations)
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
                                        .font_family(MONO_FONT)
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
            compare_mode: bool,
            dir: &'static str,
            expected: FolderIndicator,
        }

        let cases = [
            Case {
                name: "normal mode rolls up findings comments and unviewed files to root dir",
                compare_mode: false,
                dir: "src",
                expected: FolderIndicator {
                    findings: 2,
                    open_comments: 4,
                    unviewed_files: 2,
                },
            },
            Case {
                name: "normal mode rolls up compacted nested chain prefixes",
                compare_mode: false,
                dir: "src/ui/review",
                expected: FolderIndicator {
                    findings: 2,
                    open_comments: 3,
                    unviewed_files: 1,
                },
            },
            Case {
                name: "compare mode zeroes unviewed_files indicator",
                compare_mode: true,
                dir: "src",
                expected: FolderIndicator {
                    findings: 2,
                    open_comments: 4,
                    unviewed_files: 0,
                },
            },
        ];

        for case in cases {
            let map = compute_folder_indicators(&refs, &counts, case.compare_mode);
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

        let visible = [&visible_meta];
        let markers = build_diff_gutter_markers(&detail, Some(&audit), &visible);
        assert_eq!(markers.len(), 3);
        assert_eq!(markers[0].label().as_ref(), "Finding: Missing bounds check");
        assert_eq!(markers[0].position().line(), 4);
        assert_eq!(markers[0].position().side(), DiffSide::Modified);
        assert_eq!(markers[1].label().as_ref(), "Finding: Medium warning");
        assert_eq!(markers[1].position().side(), DiffSide::Original);
        assert_eq!(markers[2].label().as_ref(), "Comment by human");
        assert_eq!(markers[2].position().line(), 4);

        let palette = GruvboxPalette::for_mode(gpui_component::ThemeMode::Dark);
        let decs = build_diff_decorations(Some(&audit), &visible, palette);
        assert_eq!(decs.len(), 2);
        assert_eq!(decs[0].range().start(), 4);
        assert_eq!(decs[0].range().end(), 7);
        assert_eq!(decs[0].range().side(), DiffSide::Modified);
        assert_eq!(decs[0].background(), Some(palette.danger_bg.opacity(0.35)));
        assert_eq!(decs[1].range().start(), 15);
        assert_eq!(decs[1].range().end(), 16);
        assert_eq!(decs[1].range().side(), DiffSide::Original);
        assert_eq!(decs[1].background(), Some(palette.warn_bg.opacity(0.35)));
    }
}
