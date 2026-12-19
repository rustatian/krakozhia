use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Anchor, AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    DocumentItem, GrpcClient, RecordLinkItem, RelatedRecordsResult, relative_time_label,
};
use crate::pb;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::UrlHandler;
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, DropdownButtonSpec, Metrics, SelectMenuOption,
    SelectMenuSpec, action_button, copy_button, empty_state, error_panel, neutral_badge,
    pane_header, select_menu, surface_card, tone_badge,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::now_unix_secs;

use super::{open_safe_markdown_link, render_related_records_card};

/// Events emitted from `DocumentView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentViewEvent {
    Navigate(AppRoute),
    OpenExternalUrl(String),
}

impl EventEmitter<DocumentViewEvent> for DocumentView {}

fn latest_doc_activity_seq(state: &WorkspaceState, document_id: &str) -> u64 {
    state
        .recent_activity
        .iter()
        .filter(|entry| {
            entry.kind == pb::WorkspaceActivityKind::Document && entry.target_id == document_id
        })
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0)
}

/// Revisioned Markdown document viewer with `merman` diagrams and graph/semantic links.
pub struct DocumentView {
    document_id: String,
    pub(crate) selected_revision: i32,
    pub(crate) detail: Option<DocumentItem>,
    pub(crate) links: Vec<RecordLinkItem>,
    pub(crate) related: RelatedRecordsResult,
    pub(crate) loading: bool,
    pub(crate) error: Option<String>,
    connected: bool,
    load_generation: u64,
    connection_generation: u64,
    last_activity_seq: u64,
    mermaid_plugin: MermaidMarkdownPlugin,
    workspace_store: Option<Entity<WorkspaceStore>>,
    load_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DocumentView {
    /// Initializes the document viewer for `document_id` at the latest revision.
    pub fn new(document_id: String, connected: bool, cx: &mut Context<Self>) -> Self {
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = Vec::new();
        let initial_seq = workspace_store
            .as_ref()
            .map(|ws| latest_doc_activity_seq(&ws.read(cx).state, &document_id))
            .unwrap_or(0);
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        let mut view = Self {
            document_id,
            selected_revision: 0,
            detail: None,
            links: Vec::new(),
            related: RelatedRecordsResult::default(),
            loading: false,
            error: None,
            connected,
            load_generation: 0,
            connection_generation: 0,
            last_activity_seq: initial_seq,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            workspace_store,
            load_task: None,
            _subscriptions: subscriptions,
        };
        if connected {
            view.reload(true, cx);
        }
        view
    }

    /// Returns the document ID handled by this view.
    pub fn document_id(&self) -> &str {
        &self.document_id
    }

    /// Returns the loaded document title for window breadcrumbs.
    pub fn document_title(&self) -> Option<&str> {
        self.detail
            .as_ref()
            .map(|d| d.title.trim())
            .filter(|t| !t.is_empty())
    }

    /// Resets cached document state on endpoint/credential changes and reloads if connected.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.detail = None;
        self.links.clear();
        self.related = RelatedRecordsResult::default();
        self.loading = false;
        self.error = None;
        self.connected = connected;
        self.last_activity_seq = self
            .workspace_store
            .as_ref()
            .map(|ws| latest_doc_activity_seq(&ws.read(cx).state, &self.document_id))
            .unwrap_or(0);
        if connected {
            self.reload(true, cx);
        } else {
            cx.notify();
        }
    }

    /// Drops active RPC tasks when gRPC disconnects or fails authentication.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.loading = false;
        self.connected = false;
        cx.notify();
    }

    /// Reloads document details after connection recovery when missing or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.load_task.is_none() && (self.error.is_some() || self.detail.is_none()) {
            self.reload(self.detail.is_none(), cx);
        }
    }

    pub(crate) fn select_revision(&mut self, revision: i32, cx: &mut Context<Self>) {
        if self.error.is_none()
            && (self.selected_revision == revision
                || self
                    .detail
                    .as_ref()
                    .is_some_and(|d| d.revision == revision && revision > 0))
        {
            return;
        }
        self.selected_revision = revision;
        self.reload(true, cx);
    }

    fn reload(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if show_spinner && self.detail.is_none() {
            self.loading = true;
        }
        self.error = None;

        struct DocumentFetchCalls {
            doc: crate::api::RpcCall<crate::api::DocumentFetchResult>,
            links: crate::api::RpcCall<Vec<RecordLinkItem>>,
            related: crate::api::RpcCall<RelatedRecordsResult>,
        }

        let id = self.document_id.clone();
        let rev = self.selected_revision;
        let calls = cx.read_global::<GrpcClient, _>(|client, _| DocumentFetchCalls {
            doc: client.get_document(id.clone(), rev),
            links: client.list_links(pb::RecordKind::Doc, id.clone()),
            related: client.find_related(pb::RecordKind::Doc, id, 1, 12),
        });

        self.load_task = Some(cx.spawn(async move |view, cx| {
            let doc_res = calls.doc.recv().await;
            let links_res = calls.links.recv().await;
            let related_res = calls.related.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match doc_res {
                    Ok(fetched) => match fetched.document {
                        Some(doc) => {
                            this.detail = Some(doc);
                            this.error = None;
                            match links_res {
                                Ok(links) => this.links = links,
                                Err(err) => tracing::warn!(
                                    document_id = %this.document_id,
                                    "list_links failed: {err}"
                                ),
                            }
                            match related_res {
                                Ok(related) => this.related = related,
                                Err(err) => tracing::warn!(
                                    document_id = %this.document_id,
                                    "find_related failed: {err}"
                                ),
                            }
                        }
                        None => {
                            this.error = Some(format!(
                                "Expected full document payload for '{}', received '{}'.",
                                this.document_id, fetched.kind
                            ));
                        }
                    },
                    Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_workspace_changed(&mut self, ws: &Entity<WorkspaceStore>, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        let next_seq = latest_doc_activity_seq(&ws.read(cx).state, &self.document_id);
        if next_seq <= self.last_activity_seq {
            return;
        }
        self.last_activity_seq = next_seq;
        let viewing_latest = self.selected_revision == 0
            || self
                .detail
                .as_ref()
                .is_some_and(|d| d.revision == d.current_revision);
        if viewing_latest {
            self.reload(false, cx);
        }
    }

    pub(crate) fn navigate(&self, route: AppRoute, cx: &mut Context<Self>) {
        cx.emit(DocumentViewEvent::Navigate(route));
    }

    fn open_external_url(&self, url: String, cx: &mut Context<Self>) {
        cx.emit(DocumentViewEvent::OpenExternalUrl(url));
    }
}

impl gpui::Render for DocumentView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let entity = cx.entity();

        let nav_handler: NavigateHandler = {
            let entity = entity.clone();
            Rc::new(move |route, _window, cx| {
                entity.update(cx, |this, cx| this.navigate(route, cx));
            })
        };
        let url_handler: UrlHandler = {
            Rc::new(move |url, _window, cx| {
                entity.update(cx, |this, cx| this.open_external_url(url, cx));
            })
        };

        let header = self.render_header(now, palette, cx);
        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .max_w(px(1080.))
            .gap(px(Metrics::SECTION_GAP));

        if let Some(err) = &self.error {
            body = body.child(error_panel("doc-view-error", err.clone(), palette, None));
        } else if !self.connected {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Connect to Krakozhia in Settings to load documents.",
                None,
                palette,
            )));
        } else if self.loading && self.detail.is_none() {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::FileText,
                "Loading document",
                "Fetching document content and graph links...",
                None,
                palette,
            )));
        }

        if let Some(doc) = &self.detail {
            let active_rev = if doc.revision > 0 {
                doc.revision
            } else {
                doc.current_revision
            };
            if doc.current_revision > 0 && active_rev > 0 && active_rev < doc.current_revision {
                let latest_rev = doc.current_revision;
                let view_jump = cx.entity();
                body = body.child(
                    h_flex()
                        .id("doc-historical-banner")
                        .debug_selector(|| "doc-historical-banner".to_string())
                        .w_full()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .px(px(12.))
                        .py(px(10.))
                        .rounded(px(Metrics::RADIUS_MD))
                        .bg(palette.warn_bg)
                        .border_1()
                        .border_color(palette.warn_border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.warn)
                                .child(format!(
                                    "Viewing historical revision r{active_rev} of r{latest_rev}."
                                )),
                        )
                        .child(action_button(
                            ActionButtonSpec {
                                id: "doc-jump-latest".into(),
                                label: Some(format!("View r{latest_rev} (latest)").into()),
                                icon: None,
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Row,
                                disabled: false,
                                tooltip: None,
                                palette,
                            },
                            move |_window, cx| {
                                view_jump.update(cx, |this, cx| this.select_revision(0, cx));
                            },
                        )),
                );
            }

            if !doc.summary.trim().is_empty() {
                body = body.child(
                    surface_card(palette)
                        .px(px(14.))
                        .py(px(12.))
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_muted)
                        .child(doc.summary.clone()),
                );
            }

            let markdown_content = if doc.content_md.trim().is_empty() {
                "_Document has no Markdown content._".to_string()
            } else {
                doc.content_md.clone()
            };
            body = body.child(
                surface_card(palette).p(px(20.)).child(
                    TextView::markdown(
                        SharedString::from(format!("doc-markdown-{}-r{}", doc.id, doc.revision)),
                        markdown_content,
                    )
                    .plugin(self.mermaid_plugin.clone())
                    .selectable(true)
                    .on_link_click(open_safe_markdown_link),
                ),
            );

            if let Some(related_card) = render_related_records_card(
                "doc-related",
                "Linked records & semantic neighbors",
                &self.links,
                &self.related,
                palette,
                nav_handler,
                url_handler,
            ) {
                body = body.child(related_card);
            }
        }

        v_flex()
            .id("document-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("document-view-scroll")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_x_hidden()
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .p(px(Metrics::PAGE_EDGE))
                    .child(body),
            )
    }
}

impl DocumentView {
    fn render_header(&self, now: i64, palette: ThemePalette, cx: &Context<Self>) -> AnyElement {
        let title = self
            .detail
            .as_ref()
            .map(|d| d.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or(&self.document_id)
            .to_string();

        let subtitle = self.detail.as_ref().map(|doc| {
            SharedString::from(format!(
                "{} · updated {}",
                doc.id,
                relative_time_label(doc.updated_at, now)
            ))
        });

        let revision_picker = self
            .detail
            .as_ref()
            .filter(|d| d.current_revision > 1)
            .map(|doc| {
                let current_rev = doc.current_revision;
                let active_rev = if doc.revision > 0 {
                    doc.revision
                } else {
                    current_rev
                };
                let entity = cx.entity();
                let target_revs: Vec<i32> = (1..=current_rev)
                    .rev()
                    .map(|rev| if rev == current_rev { 0 } else { rev })
                    .collect();
                let options: Vec<SelectMenuOption> = (1..=current_rev)
                    .rev()
                    .map(|rev| {
                        let opt = SelectMenuOption::new(format!("r{rev}"), rev == active_rev);
                        if rev == current_rev {
                            opt.with_detail("latest")
                        } else {
                            opt
                        }
                    })
                    .collect();
                select_menu(
                    SelectMenuSpec::new(
                        DropdownButtonSpec {
                            id: "doc-revision-select".into(),
                            label: format!("r{active_rev} / r{current_rev}").into(),
                            icon: None,
                            size: ActionSize::Standard,
                            disabled: false,
                            tooltip: Some("Switch document revision".into()),
                            palette,
                        },
                        options,
                    )
                    .anchor(Anchor::TopRight)
                    .min_width(170.0),
                    move |idx, _, cx| {
                        if let Some(&target_rev) = target_revs.get(idx) {
                            entity.update(cx, |this, cx| {
                                this.select_revision(target_rev, cx);
                            });
                        }
                    },
                )
            });

        let right_actions = h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(8.))
            .when_some(revision_picker, |el, picker| el.child(picker))
            .when_some(self.detail.as_ref(), |el, doc| {
                el.child(
                    copy_button(
                        "doc-copy-md",
                        doc.content_md.clone(),
                        ActionSize::Standard,
                        palette,
                    )
                    .tooltip("Copy Markdown"),
                )
            })
            .into_any_element();

        let view_proj = cx.entity();

        v_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .px(px(Metrics::PAGE_EDGE))
            .py(px(8.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .gap(px(6.))
            .child(pane_header(
                title,
                subtitle,
                None,
                Some(right_actions),
                palette,
            ))
            .when_some(self.detail.as_ref(), |el, doc| {
                let project = doc.project.clone();
                let rev = if doc.revision > 0 {
                    doc.revision
                } else {
                    doc.current_revision
                };
                el.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .pb(px(4.))
                        .items_center()
                        .flex_wrap()
                        .gap(px(6.))
                        .when(!project.trim().is_empty(), |row| {
                            let proj = project.clone();
                            let view_proj = view_proj.clone();
                            row.child(action_button(
                                ActionButtonSpec {
                                    id: "doc-project-link".into(),
                                    label: Some(proj.clone().into()),
                                    icon: Some(IconName::FolderGit2),
                                    variant: ActionVariant::Secondary,
                                    size: ActionSize::Row,
                                    disabled: false,
                                    tooltip: None,
                                    palette,
                                },
                                move |_window, cx| {
                                    view_proj.update(cx, |this, cx| {
                                        this.navigate(AppRoute::Project { name: proj.clone() }, cx);
                                    });
                                },
                            ))
                        })
                        .when(!doc.doc_type.trim().is_empty(), |row| {
                            row.child(neutral_badge(doc.doc_type.clone(), palette))
                        })
                        .child(
                            tone_badge(
                                format!("r{rev}/{}", doc.current_revision),
                                ToneStyle {
                                    bg: palette.info_bg,
                                    border: palette.info_border,
                                    fg: palette.info,
                                },
                            )
                            .font_family(MONO_FONT),
                        )
                        .when(!doc.source_agent.trim().is_empty(), |row| {
                            row.child(
                                tone_badge(
                                    doc.source_agent.clone(),
                                    ToneStyle {
                                        bg: palette.ai_bg,
                                        border: palette.ai_border,
                                        fg: palette.ai,
                                    },
                                )
                                .font_family(MONO_FONT),
                            )
                        })
                        .children(
                            doc.tags
                                .iter()
                                .map(|tag| neutral_badge(tag.clone(), palette)),
                        ),
                )
            })
            .into_any_element()
    }
}
