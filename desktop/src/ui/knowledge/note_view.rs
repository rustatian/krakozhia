use std::rc::Rc;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, div, px,
};
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{GrpcClient, NoteItem, RecordLinkItem, RelatedRecordsResult, relative_time_label};
use crate::pb;
use crate::state::{AppRoute, WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{MONO_FONT, ThemePalette, ToneStyle};
use crate::ui::UrlHandler;
use crate::ui::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, action_button, copy_button, empty_state,
    error_panel, neutral_badge, pane_header, surface_card, tone_badge,
};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::rail::NavigateHandler;
use crate::ui::review::badges::now_unix_secs;

use super::{open_safe_markdown_link, render_related_records_card};

/// Events emitted from `NoteView` to `AppShell`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteViewEvent {
    Navigate(AppRoute),
    OpenExternalUrl(String),
}

impl EventEmitter<NoteViewEvent> for NoteView {}

fn latest_note_activity_seq(state: &WorkspaceState, note_id: &str) -> u64 {
    state
        .recent_activity
        .iter()
        .filter(|entry| {
            entry.kind == pb::WorkspaceActivityKind::Note
                && (entry.target_id == note_id || entry.target_id.is_empty())
        })
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0)
}

/// Memory note Markdown viewer with live update sync and graph links.
pub struct NoteView {
    note_id: String,
    pub(crate) note: Option<NoteItem>,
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

impl NoteView {
    /// Initializes the note viewer and begins loading the note when connected.
    pub fn new(note_id: String, connected: bool, cx: &mut Context<Self>) -> Self {
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let mut subscriptions = Vec::new();
        let initial_seq = workspace_store
            .as_ref()
            .map(|ws| latest_note_activity_seq(&ws.read(cx).state, &note_id))
            .unwrap_or(0);
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe(ws, |this, ws, cx| {
                this.on_workspace_changed(&ws, cx);
            }));
        }
        let mut view = Self {
            note_id,
            note: None,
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

    /// Returns the note ID handled by this view.
    pub fn note_id(&self) -> &str {
        &self.note_id
    }

    /// Returns the loaded note name for window breadcrumbs.
    pub fn note_name(&self) -> Option<&str> {
        self.note
            .as_ref()
            .map(|n| n.name.trim())
            .filter(|name| !name.is_empty())
    }

    /// Resets cached note state on endpoint/credential changes and reloads if connected.
    pub fn reset_for_connection(&mut self, connected: bool, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.note = None;
        self.links.clear();
        self.related = RelatedRecordsResult::default();
        self.loading = false;
        self.error = None;
        self.connected = connected;
        self.last_activity_seq = self
            .workspace_store
            .as_ref()
            .map(|ws| latest_note_activity_seq(&ws.read(cx).state, &self.note_id))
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

    /// Reloads note details after connection recovery when missing or errored.
    pub fn reload_if_needed_on_recovery(&mut self, cx: &mut Context<Self>) {
        self.connected = true;
        if self.load_task.is_none() && (self.error.is_some() || self.note.is_none()) {
            self.reload(self.note.is_none(), cx);
        }
    }

    fn reload(&mut self, show_spinner: bool, cx: &mut Context<Self>) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        if show_spinner && self.note.is_none() {
            self.loading = true;
        }
        self.error = None;

        struct NoteFetchCalls {
            note: crate::api::RpcCall<NoteItem>,
            links: crate::api::RpcCall<Vec<RecordLinkItem>>,
            related: crate::api::RpcCall<RelatedRecordsResult>,
        }

        let id = self.note_id.clone();
        let calls = cx.read_global::<GrpcClient, _>(|client, _| NoteFetchCalls {
            note: client.get_note(id.clone()),
            links: client.list_links(pb::RecordKind::Note, id.clone()),
            related: client.find_related(pb::RecordKind::Note, id, 1, 12),
        });

        self.load_task = Some(cx.spawn(async move |view, cx| {
            let note_res = calls.note.recv().await;
            let links_res = calls.links.recv().await;
            let related_res = calls.related.recv().await;
            let _ = view.update(cx, |this, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match note_res {
                    Ok(note) => {
                        this.note = Some(note);
                        this.error = None;
                        match links_res {
                            Ok(links) => this.links = links,
                            Err(err) => {
                                tracing::warn!(note_id = %this.note_id, "list_links failed: {err}")
                            }
                        }
                        match related_res {
                            Ok(related) => this.related = related,
                            Err(err) => {
                                tracing::warn!(note_id = %this.note_id, "find_related failed: {err}")
                            }
                        }
                    }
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
        let next_seq = latest_note_activity_seq(&ws.read(cx).state, &self.note_id);
        if next_seq <= self.last_activity_seq {
            return;
        }
        self.last_activity_seq = next_seq;
        self.reload(false, cx);
    }

    pub(crate) fn navigate(&self, route: AppRoute, cx: &mut Context<Self>) {
        cx.emit(NoteViewEvent::Navigate(route));
    }

    fn open_external_url(&self, url: String, cx: &mut Context<Self>) {
        cx.emit(NoteViewEvent::OpenExternalUrl(url));
    }
}

impl gpui::Render for NoteView {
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
            body = body.child(error_panel("note-view-error", err.clone(), palette, None));
        } else if !self.connected {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::Unplug,
                "Connection required",
                "Connect to Krakozhia in Settings to load notes.",
                None,
                palette,
            )));
        } else if self.loading && self.note.is_none() {
            body = body.child(surface_card(palette).child(empty_state(
                IconName::ScrollText,
                "Loading note",
                "Fetching note body and related records...",
                None,
                palette,
            )));
        }

        if let Some(note) = &self.note {
            let content_md = if note.content.trim().is_empty() {
                "_Note has no body content._".to_string()
            } else {
                note.content.clone()
            };
            body = body.child(
                surface_card(palette).p(px(20.)).child(
                    TextView::markdown(
                        SharedString::from(format!("note-markdown-{}", note.id)),
                        content_md,
                    )
                    .plugin(self.mermaid_plugin.clone())
                    .selectable(true)
                    .on_link_click(open_safe_markdown_link),
                ),
            );

            if let Some(related_card) = render_related_records_card(
                "note-related",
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
            .id("note-view")
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("note-view-scroll")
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

impl NoteView {
    fn render_header(&self, now: i64, palette: ThemePalette, cx: &Context<Self>) -> AnyElement {
        let heading = self
            .note
            .as_ref()
            .map(|n| n.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.note_id)
            .to_string();

        let subtitle = self.note.as_ref().map(|note| {
            let updated = relative_time_label(note.updated_at, now);
            if note.description.trim().is_empty() {
                SharedString::from(format!("{} · updated {updated}", note.id))
            } else {
                SharedString::from(format!(
                    "{} · {} · updated {updated}",
                    note.description.trim(),
                    note.id
                ))
            }
        });

        let right_actions = self.note.as_ref().map(|note| {
            copy_button(
                "note-copy-md",
                note.content.clone(),
                ActionSize::Standard,
                palette,
            )
            .tooltip("Copy Markdown")
            .into_any_element()
        });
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
            .child(pane_header(heading, subtitle, None, right_actions, palette))
            .when_some(self.note.as_ref(), |el, note| {
                let project = note.project.clone();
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
                                    id: "note-project-link".into(),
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
                        .when(!note.note_type.trim().is_empty(), |row| {
                            row.child(neutral_badge(note.note_type.clone(), palette))
                        })
                        .when(!note.source_agent.trim().is_empty(), |row| {
                            row.child(
                                tone_badge(
                                    note.source_agent.clone(),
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
                            note.tags
                                .iter()
                                .map(|tag| neutral_badge(tag.clone(), palette)),
                        ),
                )
            })
            .into_any_element()
    }
}
