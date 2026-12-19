use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_component::clipboard::Clipboard;
use gpui_component::dialog::AlertDialog;
use gpui_component::input::{InputEvent, Textarea, TextareaState};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::notification::NotificationType;
use gpui_component::tab::{Tab, TabBar};
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit_assets::IconName;
use tonic::Code;

use crate::api::{ApiError, GlobalInstructionsItem, GrpcClient, relative_time_label};
use crate::assets::{ICON_MICRO, lucide_icon};
use crate::pb;
use crate::state::{WorkspaceState, WorkspaceStore, WorkspaceStoreGlobal};
use crate::theme::{GruvboxPalette, MONO_FONT};
use crate::ui::mermaid::MermaidMarkdownPlugin;
use crate::ui::push_toast;
use crate::ui::review::badges::{now_unix_secs, tone_pill};

use super::{
    open_safe_markdown_link, render_empty_section, render_error_banner, render_section_card,
};

/// Display and editing modes for Global Instructions (`AGENTS.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstructionsMode {
    #[default]
    Rendered,
    Raw,
    Edit,
}

impl InstructionsMode {
    pub const ALL: [Self; 3] = [Self::Rendered, Self::Raw, Self::Edit];

    /// Short human-readable label for the segmented mode bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rendered => "Rendered",
            Self::Raw => "Raw",
            Self::Edit => "Edit",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|opt| *opt == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }
}

/// Returns true only when instructions loaded cleanly and point at the latest revision.
pub fn can_edit_instructions(has_load_error: bool, viewing_rev: i32, latest_rev: i32) -> bool {
    !has_load_error && !(viewing_rev > 0 && latest_rev > 0 && viewing_rev != latest_rev)
}

fn latest_instructions_activity_seq(state: &WorkspaceState) -> u64 {
    state
        .recent_activity
        .iter()
        .filter(|entry| {
            entry.kind == pb::WorkspaceActivityKind::Document
                && (entry.action == "instructions.saved" || entry.target_id == "AGENTS.md")
        })
        .map(|entry| entry.seq)
        .max()
        .unwrap_or(0)
}

/// Versioned Global Instructions (`AGENTS.md`) viewer and editor backed by gRPC.
pub struct InstructionsView {
    pub(crate) editor_state: Entity<TextareaState>,
    mermaid_plugin: MermaidMarkdownPlugin,
    pub(crate) loaded: Option<GlobalInstructionsItem>,
    loaded_content: String,
    pub(crate) viewing_revision: i32,
    pub(crate) latest_revision: i32,
    requested_revision: i32,
    mode: InstructionsMode,
    pub(crate) remote_update_available: bool,
    last_activity_seq: u64,
    pub(crate) loading: bool,
    pub(crate) saving: bool,
    pub(crate) error: Option<String>,
    pub(crate) save_error: Option<String>,
    pub(crate) notice: Option<String>,
    connected: bool,
    is_active: bool,
    stale: bool,
    load_generation: u64,
    connection_generation: u64,
    load_task: Option<Task<()>>,
    save_task: Option<Task<()>>,
    workspace_store: Option<Entity<WorkspaceStore>>,
    _subscriptions: Vec<Subscription>,
}

impl InstructionsView {
    /// Initializes the `AGENTS.md` instructions editor and subscribes to live save notifications.
    pub fn new(connected: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor_state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write global instructions in Markdown...")
                .auto_grow(12, 28)
        });
        let edit_sub = cx.subscribe(&editor_state, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let workspace_store = cx.try_global::<WorkspaceStoreGlobal>().map(|g| g.0.clone());
        let initial_seq = workspace_store
            .as_ref()
            .map(|ws| latest_instructions_activity_seq(&ws.read(cx).state))
            .unwrap_or(0);
        let mut subscriptions = vec![edit_sub];
        if let Some(ws) = &workspace_store {
            subscriptions.push(cx.observe_in(ws, window, |this, ws, window, cx| {
                this.on_workspace_changed(&ws, window, cx);
            }));
        }

        Self {
            editor_state,
            mermaid_plugin: MermaidMarkdownPlugin::new(),
            loaded: None,
            loaded_content: String::new(),
            viewing_revision: 0,
            latest_revision: 0,
            requested_revision: 0,
            mode: InstructionsMode::Rendered,
            remote_update_available: false,
            last_activity_seq: initial_seq,
            loading: false,
            saving: false,
            error: None,
            save_error: None,
            notice: None,
            connected,
            is_active: false,
            stale: false,
            load_generation: 0,
            connection_generation: 0,
            load_task: None,
            save_task: None,
            workspace_store,
            _subscriptions: subscriptions,
        }
    }

    /// Returns true when the Markdown editor contains unsubmitted local changes.
    pub fn has_unsaved_edits(&self, cx: &App) -> bool {
        self.loaded.is_some()
            && self.can_edit()
            && self.editor_state.read(cx).value().as_ref() != self.loaded_content
    }

    /// Returns true when the active view points at the latest revision with no load error.
    pub fn can_edit(&self) -> bool {
        can_edit_instructions(
            self.error.is_some(),
            self.viewing_revision,
            self.latest_revision,
        )
    }

    /// Returns the currently selected display/edit mode.
    pub fn mode(&self) -> InstructionsMode {
        self.mode
    }

    /// Switches between `Rendered`, `Raw`, and `Edit` views.
    pub fn set_mode(&mut self, mode: InstructionsMode, cx: &mut Context<Self>) {
        self.mode = mode;
        cx.notify();
    }

    /// Tracks active route state and loads latest instructions lazily when entering `/instructions`.
    pub fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active == active {
            return;
        }
        self.is_active = active;
        if active
            && self.connected
            && (self.loaded.is_none() || self.stale || self.error.is_some())
            && self.load_task.is_none()
        {
            if self.has_unsaved_edits(cx) {
                self.stale = false;
                self.remote_update_available = true;
                cx.notify();
                return;
            }
            self.stale = false;
            self.load_revision(self.requested_revision, true, window, cx);
        }
    }

    /// Clears cached revisions and reloads when active or marks state stale for lazy load.
    pub fn reset_for_connection(
        &mut self,
        connected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.save_task = None;
        self.loaded = None;
        self.loaded_content.clear();
        self.viewing_revision = 0;
        self.latest_revision = 0;
        self.requested_revision = 0;
        self.remote_update_available = false;
        self.loading = false;
        self.saving = false;
        self.error = None;
        self.save_error = None;
        self.notice = None;
        self.connected = connected;
        self.stale = connected && !self.is_active;
        self.last_activity_seq = self
            .workspace_store
            .as_ref()
            .map(|ws| latest_instructions_activity_seq(&ws.read(cx).state))
            .unwrap_or(0);
        self.editor_state
            .update(cx, |state, cx| state.set_value("", window, cx));
        if connected && self.is_active {
            self.load_revision(0, true, window, cx);
        } else {
            cx.notify();
        }
    }

    /// Drops active RPC tasks when disconnecting while preserving unsaved local edits.
    pub fn disconnect_for_connection(&mut self, cx: &mut Context<Self>) {
        self.load_generation = self.load_generation.wrapping_add(1);
        self.connection_generation = self.connection_generation.wrapping_add(1);
        self.load_task = None;
        self.save_task = None;
        self.loading = false;
        self.saving = false;
        self.connected = false;
        cx.notify();
    }

    /// Reloads latest revision after connection recovery while active if missing or stale.
    pub fn reload_if_needed_on_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connected = true;
        if self.is_active
            && (self.loaded.is_none() || self.stale || self.error.is_some())
            && self.load_task.is_none()
        {
            if self.has_unsaved_edits(cx) {
                self.stale = false;
                self.remote_update_available = true;
                cx.notify();
                return;
            }
            self.stale = false;
            self.load_revision(self.requested_revision, true, window, cx);
        }
    }

    /// Requests switching to `rev` (`0` = latest), confirming first if unsaved edits exist.
    pub fn select_revision(&mut self, rev: i32, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_edits(cx) {
            let weak = cx.entity().downgrade();
            window.open_alert_dialog(cx, move |alert: AlertDialog, _, _| {
                let weak = weak.clone();
                alert
                    .confirm()
                    .title("Discard unsaved AGENTS.md edits?")
                    .description("Switching instructions revisions discards your unsaved edits.")
                    .ok_text("Discard edits")
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text("Stay")
                    .on_ok(move |_, window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.load_revision(rev, true, window, cx);
                        });
                        true
                    })
            });
            return;
        }
        self.load_revision(rev, true, window, cx);
    }

    /// Loads revision `rev` (`0` = latest) from `KnowledgeService.GetGlobalInstructions`.
    pub fn load_revision(
        &mut self,
        rev: i32,
        show_spinner: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        let load_gen = self.load_generation;
        let conn_gen = self.connection_generation;
        self.requested_revision = rev;
        if show_spinner && self.loaded.is_none() {
            self.loading = true;
        }
        self.error = None;

        let call = cx.read_global::<GrpcClient, _>(|client, _| client.get_global_instructions(rev));
        self.load_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen || this.load_generation != load_gen {
                    return;
                }
                this.loading = false;
                this.load_task = None;
                match outcome {
                    Ok(fetched) => {
                        let silent_dirty = !show_spinner && this.has_unsaved_edits(cx);
                        this.error = None;
                        this.save_error = None;
                        this.stale = false;
                        if silent_dirty {
                            if fetched.instructions.revision > this.viewing_revision {
                                this.remote_update_available = true;
                            } else if fetched.instructions.revision == this.viewing_revision {
                                this.latest_revision = fetched.latest_revision;
                                if let Some(item) = &mut this.loaded {
                                    item.created_at = fetched.instructions.created_at;
                                }
                            }
                        } else {
                            this.latest_revision = fetched.latest_revision;
                            this.viewing_revision = fetched.instructions.revision;
                            this.loaded_content = fetched.instructions.content_md.clone();
                            this.loaded = Some(fetched.instructions);
                            this.remote_update_available = false;
                            let content = this.loaded_content.clone();
                            this.editor_state
                                .update(cx, |state, cx| state.set_value(content, window, cx));
                        }
                    }
                    Err(ApiError::Status {
                        code: Code::NotFound,
                        ..
                    }) if rev == 0 => {
                        this.latest_revision = 0;
                        this.viewing_revision = 0;
                        this.loaded_content.clear();
                        this.loaded = Some(GlobalInstructionsItem::default());
                        this.error = None;
                        this.save_error = None;
                        this.stale = false;
                        this.remote_update_available = false;
                        this.editor_state
                            .update(cx, |state, cx| state.set_value("", window, cx));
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

    /// Resets the editor buffer back to the loaded revision's Markdown text.
    pub fn reset_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let original = self.loaded_content.clone();
        self.editor_state
            .update(cx, |state, cx| state.set_value(original, window, cx));
        self.save_error = None;
        self.notice = None;
        if self.remote_update_available {
            self.remote_update_available = false;
            if self.is_active && self.connected {
                self.load_revision(0, false, window, cx);
                return;
            }
            self.stale = true;
        }
        cx.notify();
    }

    /// Saves the edited `AGENTS.md` content as a new revision via `KnowledgeService.SaveGlobalInstructions`.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connected || self.saving || !self.can_edit() {
            return;
        }
        self.load_generation = self.load_generation.wrapping_add(1);
        self.load_task = None;
        let content_md = self.editor_state.read(cx).value().to_string();
        let conn_gen = self.connection_generation;
        self.saving = true;
        self.save_error = None;
        self.notice = None;
        let call = cx.read_global::<GrpcClient, _>(|client, _| {
            client.save_global_instructions(content_md.clone(), "human".to_string())
        });
        self.save_task = Some(cx.spawn_in(window, async move |view, cx| {
            let outcome = call.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                if this.connection_generation != conn_gen {
                    return;
                }
                this.saving = false;
                this.save_task = None;
                match outcome {
                    Ok(saved) => {
                        if saved.unchanged {
                            this.notice = Some(
                                "Content matches current revision (no new revision created)."
                                    .to_string(),
                            );
                            push_toast(
                                window,
                                NotificationType::Info,
                                "No changes to AGENTS.md",
                                cx,
                            );
                        } else {
                            this.loaded_content = content_md;
                            this.viewing_revision = saved.revision;
                            this.latest_revision = saved.revision;
                            this.remote_update_available = false;
                            if let Some(item) = &mut this.loaded {
                                item.revision = saved.revision;
                                item.content_hash = saved.content_hash.clone();
                                item.content_md = this.loaded_content.clone();
                                item.source_agent = "human".to_string();
                            }
                            this.notice = Some(format!(
                                "Saved global instructions revision r{}.",
                                saved.revision
                            ));
                            push_toast(
                                window,
                                NotificationType::Success,
                                format!("Saved AGENTS.md r{}", saved.revision),
                                cx,
                            );
                            this.load_revision(0, false, window, cx);
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        this.save_error = Some(msg.clone());
                        push_toast(window, NotificationType::Error, msg, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn on_workspace_changed(
        &mut self,
        ws: &Entity<WorkspaceStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connected {
            return;
        }
        let next_seq = latest_instructions_activity_seq(&ws.read(cx).state);
        if next_seq <= self.last_activity_seq {
            return;
        }
        self.last_activity_seq = next_seq;
        if self.saving || self.loaded.is_none() {
            return;
        }
        if self.has_unsaved_edits(cx) {
            self.remote_update_available = true;
            cx.notify();
            return;
        }
        if !self.is_active {
            self.stale = true;
            return;
        }
        if self.can_edit() {
            self.load_revision(0, false, window, cx);
        }
    }
}

impl gpui::Render for InstructionsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let now = now_unix_secs();
        let can_edit = self.can_edit();
        let dirty = self.has_unsaved_edits(cx);
        let editor_value = self.editor_state.read(cx).value().to_string();
        let line_count = editor_value.lines().count();
        let char_count = editor_value.chars().count();
        let latest_rev = self.latest_revision;
        let viewing_rev = self.viewing_revision;

        let revision_picker = (latest_rev > 0).then(|| {
            let entity = cx.entity();
            let rev_label = if viewing_rev == latest_rev {
                format!("r{viewing_rev} (latest)")
            } else {
                format!("r{viewing_rev} / r{latest_rev}")
            };
            Button::new("instructions-rev-picker")
                .outline()
                .small()
                .label(rev_label)
                .dropdown_menu(move |mut menu, _, _| {
                    for rev in (1..=latest_rev).rev() {
                        let item_label = if rev == latest_rev {
                            format!("r{rev} (latest)")
                        } else {
                            format!("r{rev}")
                        };
                        let entity = entity.clone();
                        let target_rev = if rev == latest_rev { 0 } else { rev };
                        menu = menu.item(
                            PopupMenuItem::new(item_label)
                                .checked(rev == viewing_rev)
                                .on_click(move |_, window, cx| {
                                    entity.update(cx, |this, cx| {
                                        this.select_revision(target_rev, window, cx);
                                    });
                                }),
                        );
                    }
                    menu
                })
        });

        let mode_tabs = TabBar::new("instructions-mode-tabs")
            .small()
            .selected_index(self.mode.index())
            .on_click(cx.listener(|this, idx: &usize, _, cx| {
                this.set_mode(InstructionsMode::from_index(*idx), cx);
            }))
            .children(
                InstructionsMode::ALL
                    .into_iter()
                    .map(|mode| Tab::new().label(mode.label())),
            );

        let header = h_flex()
            .w_full()
            .px(px(20.))
            .py(px(12.))
            .bg(palette.surface)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(lucide_icon(IconName::ScrollText, px(18.), palette.accent))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("Global Instructions"),
                                    )
                                    .child(
                                        tone_pill(
                                            "AGENTS.md",
                                            palette.surface_2,
                                            palette.border,
                                            palette.aqua,
                                        )
                                        .font_family(MONO_FONT),
                                    )
                                    .when(dirty, |el| {
                                        el.child(tone_pill(
                                            "unsaved",
                                            palette.warn_bg,
                                            palette.warn_border,
                                            palette.warn,
                                        ))
                                    }),
                            )
                            .when_some(self.loaded.as_ref(), |el, item| {
                                el.child(
                                    div()
                                        .font_family(MONO_FONT)
                                        .text_xs()
                                        .text_color(palette.fg_muted)
                                        .child(format!(
                                            "r{} · {} · updated {}",
                                            item.revision,
                                            if item.source_agent.is_empty() {
                                                "system"
                                            } else {
                                                &item.source_agent
                                            },
                                            relative_time_label(item.created_at, now),
                                        )),
                                )
                            }),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.))
                    .when_some(revision_picker, |el, picker| el.child(picker))
                    .child(mode_tabs)
                    .when(self.loaded.is_some(), |el| {
                        el.child(
                            Clipboard::new("instructions-copy-md")
                                .value(editor_value.clone())
                                .tooltip("Copy AGENTS.md"),
                        )
                    }),
            );

        let mut body = v_flex().w_full().max_w(px(1080.)).gap(px(12.));

        if let Some(err) = &self.error {
            body = body.child(render_error_banner("instructions-view-error", err, palette));
        }
        if let Some(err) = &self.save_error {
            body = body.child(render_error_banner("instructions-save-error", err, palette));
        }
        if let Some(notice) = &self.notice {
            body = body.child(
                h_flex()
                    .id("instructions-notice")
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(palette.ok_bg)
                    .border_1()
                    .border_color(palette.ok_border)
                    .child(lucide_icon(IconName::Check, px(ICON_MICRO), palette.ok))
                    .child(div().text_xs().text_color(palette.ok).child(notice.clone())),
            );
        }
        if self.remote_update_available {
            body = body.child(
                h_flex()
                    .id("instructions-remote-update-banner")
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(palette.info_bg)
                    .border_1()
                    .border_color(palette.info_border)
                    .child(div().text_xs().text_color(palette.info).child(
                        "A newer AGENTS.md revision was saved remotely while you are editing.",
                    ))
                    .child(
                        Button::new("instructions-reload-latest")
                            .outline()
                            .xsmall()
                            .label("Load latest")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_revision(0, window, cx);
                            })),
                    ),
            );
        }
        if self.loaded.is_some() && !can_edit && latest_rev > 0 {
            body = body.child(
                h_flex()
                    .id("instructions-historical-banner")
                    .debug_selector(|| "instructions-historical-banner".to_string())
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(palette.warn_bg)
                    .border_1()
                    .border_color(palette.warn_border)
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.warn)
                            .child(format!(
                                "Viewing historical revision r{viewing_rev} of r{latest_rev}. Editing is locked until you switch back to latest."
                            )),
                    )
                    .child(
                        Button::new("instructions-view-latest")
                            .outline()
                            .xsmall()
                            .label(format!("Switch to r{latest_rev}"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_revision(0, true, window, cx);
                            })),
                    ),
            );
        }

        if !self.connected {
            body = body.child(render_section_card(
                "Connection Required",
                None,
                None,
                palette,
                render_empty_section(
                    "Connect to Krakozhia in Settings to view and edit AGENTS.md.",
                    palette,
                ),
            ));
        } else if self.loading && self.loaded.is_none() {
            body = body.child(render_section_card(
                "Loading Global Instructions",
                None,
                None,
                palette,
                render_empty_section("Fetching AGENTS.md revision history...", palette),
            ));
        } else if let Some(item) = &self.loaded {
            match self.mode {
                InstructionsMode::Rendered => {
                    let md = if editor_value.trim().is_empty() {
                        "_Global instructions are empty._".to_string()
                    } else {
                        editor_value
                    };
                    body = body.child(
                        v_flex()
                            .p(px(18.))
                            .rounded(px(8.))
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.border)
                            .child(
                                TextView::markdown(
                                    SharedString::from(format!(
                                        "instructions-md-r{}",
                                        item.revision
                                    )),
                                    md,
                                )
                                .plugin(self.mermaid_plugin.clone())
                                .selectable(true)
                                .on_link_click(open_safe_markdown_link),
                            ),
                    );
                }
                InstructionsMode::Raw => {
                    body = body.child(
                        div()
                            .p(px(14.))
                            .rounded(px(8.))
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.border)
                            .font_family(MONO_FONT)
                            .text_xs()
                            .text_color(palette.fg)
                            .child(editor_value),
                    );
                }
                InstructionsMode::Edit => {
                    body = body.child(
                        v_flex()
                            .p(px(14.))
                            .rounded(px(8.))
                            .bg(palette.surface)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(10.))
                            .child(
                                div().w_full().font_family(MONO_FONT).child(
                                    Textarea::new(&self.editor_state)
                                        .disabled(!can_edit || self.saving || self.loading),
                                ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .flex_wrap()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .font_family(MONO_FONT)
                                            .text_xs()
                                            .text_color(palette.fg_subtle)
                                            .child(format!(
                                                "r{} · {} lines · {} chars",
                                                item.revision, line_count, char_count
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .when(dirty, |el| {
                                                el.child(
                                                    Button::new("instructions-reset-draft")
                                                        .ghost()
                                                        .small()
                                                        .disabled(self.saving)
                                                        .label("Reset")
                                                        .on_click(cx.listener(
                                                            |this, _, window, cx| {
                                                                this.reset_draft(window, cx);
                                                            },
                                                        )),
                                                )
                                            })
                                            .child(
                                                Button::new("instructions-save")
                                                    .primary()
                                                    .small()
                                                    .disabled(
                                                        !can_edit || self.saving || self.loading,
                                                    )
                                                    .label(if self.saving {
                                                        "Saving..."
                                                    } else {
                                                        "Save new revision"
                                                    })
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.save(window, cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                            ),
                    );
                }
            }
        }

        v_flex()
            .id("instructions-view")
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .child(header)
            .child(
                div()
                    .id("instructions-view-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(20.))
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_edit_instructions_and_mode_table() {
        struct EditCase {
            load_err: bool,
            viewing: i32,
            latest: i32,
            want: bool,
        }
        let cases = [
            EditCase {
                load_err: false,
                viewing: 0,
                latest: 0,
                want: true,
            },
            EditCase {
                load_err: false,
                viewing: 5,
                latest: 5,
                want: true,
            },
            EditCase {
                load_err: false,
                viewing: 3,
                latest: 5,
                want: false,
            },
            EditCase {
                load_err: true,
                viewing: 5,
                latest: 5,
                want: false,
            },
        ];
        for case in cases {
            assert_eq!(
                can_edit_instructions(case.load_err, case.viewing, case.latest),
                case.want
            );
        }

        struct ModeCase {
            idx: usize,
            mode: InstructionsMode,
            label: &'static str,
        }
        let mode_cases = [
            ModeCase {
                idx: 0,
                mode: InstructionsMode::Rendered,
                label: "Rendered",
            },
            ModeCase {
                idx: 1,
                mode: InstructionsMode::Raw,
                label: "Raw",
            },
            ModeCase {
                idx: 2,
                mode: InstructionsMode::Edit,
                label: "Edit",
            },
        ];
        for case in mode_cases {
            let parsed = InstructionsMode::from_index(case.idx);
            assert_eq!(parsed, case.mode);
            assert_eq!(parsed.label(), case.label);
        }
    }
}
