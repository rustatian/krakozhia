use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::button::Button;
use gpui_component::clipboard::Clipboard;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{
    DocumentItem, GrpcClient, RecordLinkItem, RelatedRecordsResult, relative_time_label,
};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::UrlHandler;
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::{now_unix_secs, tone_pill};

use super::{
    open_safe_markdown_link, render_empty_section, render_error_banner,
    render_related_records_card, render_section_card,
};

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
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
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
        let mut body = v_flex().w_full().max_w(px(1080.)).gap(px(14.));

        if let Some(err) = &self.error {
            body = body.child(render_error_banner("doc-view-error", err, palette));
        } else if !self.connected {
            body = body.child(render_section_card(
                "Connection Required",
                None,
                None,
                palette,
                render_empty_section(
                    "Connect to Krakozhia in Settings to load documents.",
                    palette,
                ),
            ));
        } else if self.loading && self.detail.is_none() {
            body = body.child(render_section_card(
                "Loading Document",
                None,
                None,
                palette,
                render_empty_section("Fetching document content and graph links...", palette),
            ));
        }

        if let Some(doc) = &self.detail {
            let active_rev = if doc.revision > 0 {
                doc.revision
            } else {
                doc.current_revision
            };
            if doc.current_revision > 0 && active_rev > 0 && active_rev < doc.current_revision {
                let latest_rev = doc.current_revision;
                body = body.child(
                    h_flex()
                        .id("doc-historical-banner")
                        .debug_selector(|| "doc-historical-banner".to_string())
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(palette.warn_bg)
                        .border_1()
                        .border_color(palette.warn_border)
                        .child(div().text_xs().text_color(palette.warn).child(format!(
                            "Viewing historical revision r{active_rev} of r{latest_rev}."
                        )))
                        .child(
                            Button::new("doc-jump-latest")
                                .outline()
                                .xsmall()
                                .label(format!("View r{latest_rev} (latest)"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.select_revision(0, cx);
                                })),
                        ),
                );
            }

            if !doc.summary.trim().is_empty() {
                body = body.child(
                    div()
                        .p(px(12.))
                        .rounded(px(8.))
                        .bg(palette.surface)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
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
                v_flex()
                    .w_full()
                    .p(px(18.))
                    .rounded(px(8.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .child(
                        TextView::markdown(
                            SharedString::from(format!(
                                "doc-markdown-{}-r{}",
                                doc.id, doc.revision
                            )),
                            markdown_content,
                        )
                        .plugin(self.mermaid_plugin.clone())
                        .selectable(true)
                        .on_link_click(open_safe_markdown_link),
                    ),
            );

            if let Some(related_card) = render_related_records_card(
                "doc-related",
                "Linked Records & Semantic Neighbors",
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
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("document-view-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .child(body),
            )
    }
}

impl DocumentView {
    fn render_header(&self, now: i64, palette: GruvboxPalette, cx: &Context<Self>) -> AnyElement {
        let title = self
            .detail
            .as_ref()
            .map(|d| d.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or(&self.document_id)
            .to_string();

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
                Button::new("doc-revision-select")
                    .outline()
                    .xsmall()
                    .label(format!("r{active_rev} / r{current_rev}"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for rev in (1..=current_rev).rev() {
                            let label = if rev == current_rev {
                                format!("r{rev} (latest)")
                            } else {
                                format!("r{rev}")
                            };
                            let entity = entity.clone();
                            let target_rev = if rev == current_rev { 0 } else { rev };
                            menu = menu.item(
                                PopupMenuItem::new(label)
                                    .checked(rev == active_rev)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.select_revision(target_rev, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            });

        h_flex()
            .w_full()
            .px(px(20.))
            .py(px(12.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .items_start()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(lucide_icon(IconName::FileText, px(16.), palette.accent))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_lg()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child(title),
                            ),
                    )
                    .when_some(self.detail.as_ref(), |el, doc| {
                        let project = doc.project.clone();
                        let rev = if doc.revision > 0 {
                            doc.revision
                        } else {
                            doc.current_revision
                        };
                        el.child(
                            h_flex()
                                .items_center()
                                .flex_wrap()
                                .gap(px(6.))
                                .when(!project.trim().is_empty(), |row| {
                                    let proj = project.clone();
                                    row.child(
                                        Button::new("doc-project-link")
                                            .outline()
                                            .xsmall()
                                            .icon(lucide_icon(
                                                IconName::FolderGit2,
                                                px(ICON_MICRO),
                                                palette.info,
                                            ))
                                            .label(proj.clone())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.navigate(
                                                    AppRoute::Project { name: proj.clone() },
                                                    cx,
                                                );
                                            })),
                                    )
                                })
                                .when(!doc.doc_type.trim().is_empty(), |row| {
                                    row.child(tone_pill(
                                        doc.doc_type.clone(),
                                        palette.surface_2,
                                        palette.border,
                                        palette.fg_muted,
                                    ))
                                })
                                .child(
                                    tone_pill(
                                        format!("r{rev}/{}", doc.current_revision),
                                        palette.info_bg,
                                        palette.info_border,
                                        palette.info,
                                    )
                                    .font_family(MONO_FONT),
                                )
                                .when(!doc.source_agent.trim().is_empty(), |row| {
                                    row.child(
                                        tone_pill(
                                            doc.source_agent.clone(),
                                            palette.ai_bg,
                                            palette.ai_border,
                                            palette.ai,
                                        )
                                        .font_family(MONO_FONT),
                                    )
                                })
                                .children(doc.tags.iter().map(|tag| {
                                    tone_pill(
                                        tag.clone(),
                                        palette.bg,
                                        palette.border,
                                        palette.fg_subtle,
                                    )
                                }))
                                .child(
                                    div()
                                        .font_family(MONO_FONT)
                                        .text_xs()
                                        .text_color(palette.fg_subtle)
                                        .child(format!(
                                            "{} · updated {}",
                                            doc.id,
                                            relative_time_label(doc.updated_at, now)
                                        )),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.))
                    .when_some(revision_picker, |el, picker| el.child(picker))
                    .when_some(self.detail.as_ref(), |el, doc| {
                        el.child(
                            Clipboard::new("doc-copy-md")
                                .value(doc.content_md.clone())
                                .tooltip("Copy Markdown"),
                        )
                    }),
            )
            .into_any_element()
    }
}
