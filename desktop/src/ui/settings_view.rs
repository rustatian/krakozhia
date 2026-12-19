use std::path::{Path, PathBuf};

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::notification::NotificationType;
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit_assets::IconName;

use crate::api::{ConnectionConfig, GrpcClient, ServerMeta, normalize_grpc_url};
use crate::assets::{ICON_ROW, lucide_icon};
use crate::state::{
    DesktopSettings, cli_config_candidates, delete_api_token, import_cli_config_from_paths,
    keychain_service_url, write_api_token,
};
use crate::theme::{MONO_FONT, ThemePalette, ThemePreference, ToneStyle};

use super::kit::{
    ActionButtonSpec, ActionSize, ActionVariant, Metrics, SegmentOption, action_button,
    error_panel, grouped_card, pane_header, section_header, segmented_control, setting_row,
    tone_badge,
};
use super::push_toast;

/// Intents and connection lifecycle notifications emitted from `SettingsView` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    ConnectionEdited,
    CommitConnection {
        cfg: ConnectionConfig,
        meta: Box<ServerMeta>,
    },
    TokenCleared,
    SetTheme(ThemePreference),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionOp {
    Idle,
    TestingAndSaving,
    ClearingToken,
}

/// Interactive Connection and Theme settings view.
pub struct SettingsView {
    pub(crate) saved_grpc_url: String,
    active_theme: ThemePreference,
    settings_path_display: String,
    pub(crate) has_saved_token: bool,
    op: ConnectionOp,
    user_edited_connection: bool,
    pub(crate) last_status: Option<Result<String, String>>,
    pub(crate) grpc_url_input: Entity<InputState>,
    pub(crate) token_input: Entity<InputState>,
    pending_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    /// Creates the settings form initialized from `AppShell`'s persisted settings.
    pub fn new(
        settings: &DesktopSettings,
        settings_path: &Path,
        has_saved_token: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_url = settings.grpc_url.clone();
        let grpc_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("grpcs://kb-grpc.lab.rustatian.me:9090")
                .default_value(initial_url)
        });
        let token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Bearer API token (stored in macOS Keychain)")
                .masked(true)
        });

        let url_sub = cx.subscribe_in(
            &grpc_url_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mark_connection_edited(cx);
                }
            },
        );
        let token_sub = cx.subscribe_in(
            &token_input,
            window,
            |this, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.mark_connection_edited(cx);
                }
            },
        );

        Self {
            saved_grpc_url: settings.grpc_url.clone(),
            active_theme: settings.theme,
            settings_path_display: settings_path.display().to_string(),
            has_saved_token,
            op: ConnectionOp::Idle,
            user_edited_connection: false,
            last_status: None,
            grpc_url_input,
            token_input,
            pending_task: None,
            _subscriptions: vec![url_sub, token_sub],
        }
    }

    fn is_busy(&self) -> bool {
        self.op != ConnectionOp::Idle
    }

    fn mark_connection_edited(&mut self, cx: &mut Context<Self>) {
        self.user_edited_connection = true;
        cx.emit(SettingsEvent::ConnectionEdited);
    }

    /// Returns true once the user or a form action modified connection fields.
    pub(crate) fn has_user_connection_edits(&self) -> bool {
        self.user_edited_connection
    }

    /// Populates the masked token input after async Keychain startup lookup unless already edited.
    pub fn set_token_from_keychain(
        &mut self,
        token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.user_edited_connection {
            return;
        }
        self.has_saved_token = token.is_some();
        if let Some(value) = token {
            self.token_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    /// Synchronizes displayed settings from the single-owner `AppShell`.
    pub(crate) fn sync_settings(&mut self, settings: &DesktopSettings, cx: &mut Context<Self>) {
        self.saved_grpc_url = settings.grpc_url.clone();
        self.active_theme = settings.theme;
        cx.notify();
    }

    /// Completes `test_and_save` after `AppShell` persists `settings.json` and configures `GrpcClient`.
    pub(crate) fn finish_save_succeeded(
        &mut self,
        settings: &DesktopSettings,
        meta: &ServerMeta,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.op = ConnectionOp::Idle;
        self.has_saved_token = true;
        self.saved_grpc_url = settings.grpc_url.clone();
        self.active_theme = settings.theme;
        let success_msg = format!(
            "Connected to Krakozhia {} (DB: {}, inference: {})",
            meta.version, meta.database_status, meta.inference_status
        );
        self.last_status = Some(Ok(success_msg.clone()));
        push_toast(window, NotificationType::Success, success_msg, cx);
        cx.notify();
    }

    /// Handles a persistence or client configuration failure after writing a new Keychain token.
    pub(crate) fn finish_save_failed(
        &mut self,
        error: String,
        prev_grpc_url: &str,
        attempted_grpc_url: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_error(error, window, cx);
        let different_key = keychain_service_url(prev_grpc_url).ok()
            != keychain_service_url(attempted_grpc_url).ok();
        if different_key {
            let delete_task = delete_api_token(attempted_grpc_url, cx);
            self.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
                let rollback_res = delete_task.await;
                let _ = view.update_in(cx, |this, window, cx| {
                    this.op = ConnectionOp::Idle;
                    if let Err(err) = rollback_res {
                        push_toast(
                            window,
                            NotificationType::Warning,
                            format!("Failed to roll back Keychain entry: {err}"),
                            cx,
                        );
                    }
                    cx.notify();
                });
            }));
            return;
        }
        self.has_saved_token = true;
        self.op = ConnectionOp::Idle;
        cx.notify();
    }

    fn show_error(&mut self, message: String, window: &mut Window, cx: &mut Context<Self>) {
        self.last_status = Some(Err(message.clone()));
        push_toast(window, NotificationType::Error, message, cx);
        cx.notify();
    }

    /// Imports URL and token from standard workstation CLI config locations.
    pub fn import_from_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.import_from_cli_paths(&cli_config_candidates(), window, cx);
    }

    /// Imports URL and token from an explicit candidate path slice.
    pub(crate) fn import_from_cli_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        match import_cli_config_from_paths(paths) {
            Ok(imported) => self.apply_imported_config(imported, window, cx),
            Err(err) => self.show_error(err.to_string(), window, cx),
        }
    }

    fn apply_imported_config(
        &mut self,
        imported: crate::state::ImportedCliConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grpc_url_input.update(cx, |input, cx| {
            input.set_value(imported.grpc_url, window, cx);
        });
        self.token_input.update(cx, |input, cx| {
            input.set_value(imported.token, window, cx);
        });
        self.mark_connection_edited(cx);
        let summary = format!(
            "Imported CLI settings from {}",
            imported.source_path.display()
        );
        self.last_status = Some(Ok(summary.clone()));
        push_toast(window, NotificationType::Info, summary, cx);
        cx.notify();
    }

    /// Validates connection settings via `OpsService.GetMeta`, then persists Keychain and settings.
    pub fn test_and_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let grpc_url = self.grpc_url_input.read(cx).value().trim().to_string();
        let token = self.token_input.read(cx).value().trim().to_string();

        if let Err(err) = normalize_grpc_url(&grpc_url) {
            self.show_error(err.to_string(), window, cx);
            return;
        }
        if token.is_empty() {
            self.show_error("API token is required".to_string(), window, cx);
            return;
        }

        self.op = ConnectionOp::TestingAndSaving;
        self.mark_connection_edited(cx);
        self.last_status = None;
        cx.notify();

        let cfg = ConnectionConfig { grpc_url, token };
        let validation_call = cx.global::<GrpcClient>().validate_connection(cfg.clone());

        self.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
            let meta = match validation_call.recv().await {
                Ok(meta) => meta,
                Err(err) => {
                    let _ = view.update_in(cx, |this, window, cx| {
                        this.op = ConnectionOp::Idle;
                        this.show_error(err.to_string(), window, cx);
                    });
                    return;
                }
            };

            let keychain_result =
                match cx.update(|_, cx| write_api_token(&cfg.grpc_url, &cfg.token, cx)) {
                    Ok(task) => task.await,
                    Err(err) => Err(err),
                };

            let _ = view.update_in(cx, |this, window, cx| {
                if let Err(err) = keychain_result {
                    this.op = ConnectionOp::Idle;
                    this.show_error(
                        format!("Failed to save API token to Keychain: {err}"),
                        window,
                        cx,
                    );
                    return;
                }
                cx.emit(SettingsEvent::CommitConnection {
                    cfg,
                    meta: Box::new(meta),
                });
            });
        }));
    }

    /// Removes the saved API token from macOS Keychain before disconnecting the active gRPC channel.
    pub fn clear_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        self.op = ConnectionOp::ClearingToken;
        self.mark_connection_edited(cx);
        self.last_status = None;
        cx.notify();

        let delete_task = if keychain_service_url(&self.saved_grpc_url).is_ok() {
            delete_api_token(&self.saved_grpc_url, cx)
        } else {
            Task::ready(Ok(()))
        };

        self.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
            let res = delete_task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.op = ConnectionOp::Idle;
                match res {
                    Ok(()) => {
                        this.token_input
                            .update(cx, |input, cx| input.set_value("", window, cx));
                        this.has_saved_token = false;
                        cx.global::<GrpcClient>().disconnect();
                        let msg = "Cleared API token and disconnected".to_string();
                        this.last_status = Some(Ok(msg.clone()));
                        push_toast(window, NotificationType::Info, msg, cx);
                        cx.emit(SettingsEvent::TokenCleared);
                    }
                    Err(err) => {
                        this.show_error(
                            format!("Failed to remove Keychain entry: {err}"),
                            window,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    fn request_theme(&mut self, pref: ThemePreference, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::SetTheme(pref));
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = ThemePalette::for_mode(cx.theme().mode);
        let settings_path_display = self.settings_path_display.clone();
        let active_theme = self.active_theme;
        let busy = self.is_busy();
        let testing = self.op == ConnectionOp::TestingAndSaving;
        let clearing = self.op == ConnectionOp::ClearingToken;

        let status_banner = self.last_status.as_ref().map(|status| match status {
            Ok(msg) => h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(10.))
                .rounded(px(Metrics::RADIUS_MD))
                .border_1()
                .border_color(palette.ok_border)
                .bg(palette.ok_bg)
                .child(lucide_icon(IconName::CircleCheck, px(ICON_ROW), palette.ok))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.ok)
                        .child(msg.clone()),
                )
                .into_any_element(),
            Err(msg) => error_panel("settings-status-error", msg.clone(), palette, None),
        });

        let token_badge = tone_badge(
            if self.has_saved_token {
                "Keychain token saved"
            } else {
                "Token missing"
            },
            if self.has_saved_token {
                ToneStyle {
                    bg: palette.ok_bg,
                    border: palette.ok_border,
                    fg: palette.ok,
                }
            } else {
                ToneStyle {
                    bg: palette.warn_bg,
                    border: palette.warn_border,
                    fg: palette.warn,
                }
            },
        );

        let view_save = cx.entity();
        let view_import = cx.entity();
        let view_clear = cx.entity();

        let mut connection_rows = vec![
            v_flex()
                .w_full()
                .min_w_0()
                .px(px(16.))
                .py(px(12.))
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_UI))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .child("gRPC endpoint URL"),
                )
                .child(Input::new(&self.grpc_url_input).disabled(busy))
                .into_any_element(),
            v_flex()
                .w_full()
                .min_w_0()
                .px(px(16.))
                .py(px(12.))
                .gap(px(6.))
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_UI))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(palette.fg)
                                .child("API bearer token"),
                        )
                        .child(
                            div()
                                .text_size(px(Metrics::TYPE_DESC))
                                .text_color(palette.fg_muted)
                                .child("Tokens stay in macOS Keychain; only non-secret settings save to disk."),
                        ),
                )
                .child(Input::new(&self.token_input).disabled(busy))
                .into_any_element(),
        ];

        if let Some(banner) = status_banner {
            connection_rows.push(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(16.))
                    .py(px(10.))
                    .child(banner)
                    .into_any_element(),
            );
        }

        connection_rows.push(
            h_flex()
                .w_full()
                .min_w_0()
                .px(px(16.))
                .py(px(12.))
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "settings-test-save".into(),
                                label: Some(
                                    if testing { "Testing..." } else { "Test & save" }.into(),
                                ),
                                icon: Some(IconName::Check),
                                variant: ActionVariant::Primary,
                                size: ActionSize::Standard,
                                disabled: busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view_save.update(cx, |this, cx| this.test_and_save(window, cx));
                            },
                        ))
                        .child(action_button(
                            ActionButtonSpec {
                                id: "settings-import-cli".into(),
                                label: Some("Import from CLI config".into()),
                                icon: Some(IconName::Download),
                                variant: ActionVariant::Secondary,
                                size: ActionSize::Standard,
                                disabled: busy,
                                tooltip: None,
                                palette,
                            },
                            move |window, cx| {
                                view_import.update(cx, |this, cx| this.import_from_cli(window, cx));
                            },
                        )),
                )
                .child(action_button(
                    ActionButtonSpec {
                        id: "settings-clear-token".into(),
                        label: Some(
                            if clearing {
                                "Clearing..."
                            } else {
                                "Clear token"
                            }
                            .into(),
                        ),
                        icon: Some(IconName::Trash),
                        variant: ActionVariant::Danger,
                        size: ActionSize::Standard,
                        disabled: busy,
                        tooltip: None,
                        palette,
                    },
                    move |window, cx| {
                        view_clear.update(cx, |this, cx| this.clear_token(window, cx));
                    },
                ))
                .into_any_element(),
        );

        let theme_prefs = [
            ThemePreference::Dark,
            ThemePreference::Light,
            ThemePreference::System,
        ];
        let selected_theme_idx = theme_prefs
            .iter()
            .position(|&p| p == active_theme)
            .unwrap_or(2);
        let view_theme = cx.entity();
        let theme_control = segmented_control(
            "settings-theme-pref",
            theme_prefs
                .into_iter()
                .map(|pref| SegmentOption::new(pref.label()))
                .collect(),
            selected_theme_idx,
            palette,
            move |idx, _window, cx| {
                if let Some(&pref) = theme_prefs.get(idx) {
                    view_theme.update(cx, |this, cx| this.request_theme(pref, cx));
                }
            },
        );

        let appearance_rows = vec![
            setting_row(
                "Theme",
                Some("Follows macOS appearance or forces OpenCode Light or Dark".into()),
                theme_control,
                palette,
            ),
            v_flex()
                .w_full()
                .min_w_0()
                .px(px(16.))
                .py(px(12.))
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(Metrics::TYPE_DESC))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(palette.fg_muted)
                        .child("Settings file"),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(MONO_FONT)
                        .text_size(px(Metrics::TYPE_DESC))
                        .text_color(palette.fg_subtle)
                        .child(settings_path_display),
                )
                .into_any_element(),
        ];

        v_flex()
            .w_full()
            .min_w_0()
            .max_w(px(820.))
            .gap(px(Metrics::SECTION_GAP))
            .child(pane_header(
                "Settings",
                Some("Server connection, Keychain credentials, and appearance".into()),
                None,
                None,
                palette,
            ))
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(Metrics::LABEL_GAP))
                    .child(section_header(
                        "gRPC server connection",
                        Some(token_badge.into_any_element()),
                        palette,
                    ))
                    .child(grouped_card(connection_rows, palette)),
            )
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(Metrics::LABEL_GAP))
                    .child(section_header("Appearance", None, palette))
                    .child(grouped_card(appearance_rows, palette)),
            )
    }
}
