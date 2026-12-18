use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Task, Window, div, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::notification::NotificationType;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, h_flex, v_flex,
};

use crate::api::{ConnectionConfig, GrpcClient, ServerMeta, normalize_grpc_url};
use crate::state::{
    DesktopSettings, cli_config_candidates, delete_api_token, import_cli_config_from_paths,
    keychain_service_url, write_api_token,
};
use crate::theme::{GruvboxPalette, ThemePreference};

use super::push_toast;

/// Intents and connection lifecycle notifications emitted from `SettingsView` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    ConnectionEdited,
    CommitConnection {
        cfg: ConnectionConfig,
        meta: ServerMeta,
    },
    TokenCleared,
    SetTheme(ThemePreference),
    AddRepoMapping {
        slug: String,
        path: String,
    },
    RemoveRepoMapping {
        slug: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectionOp {
    Idle,
    TestingAndSaving,
    ClearingToken,
}

/// Interactive Connection, Theme, and Repository Mapping settings view.
pub struct SettingsView {
    pub(crate) saved_grpc_url: String,
    active_theme: ThemePreference,
    repo_map: BTreeMap<String, String>,
    settings_path_display: String,
    pub(crate) has_saved_token: bool,
    op: ConnectionOp,
    user_edited_connection: bool,
    pub(crate) last_status: Option<Result<String, String>>,
    pub(crate) grpc_url_input: Entity<InputState>,
    pub(crate) token_input: Entity<InputState>,
    pub(crate) repo_key_input: Entity<InputState>,
    pub(crate) repo_path_input: Entity<InputState>,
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
        let repo_key_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Repo slug (e.g. rustatian/krakozhia)")
        });
        let repo_path_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Local path (e.g. /Users/valery/projects/...)")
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
            repo_map: settings.repo_map.clone(),
            settings_path_display: settings_path.display().to_string(),
            has_saved_token,
            op: ConnectionOp::Idle,
            user_edited_connection: false,
            last_status: None,
            grpc_url_input,
            token_input,
            repo_key_input,
            repo_path_input,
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
        self.repo_map = settings.repo_map.clone();
        cx.notify();
    }

    /// Clears repository mapping draft inputs after `AppShell` persists the new map.
    pub(crate) fn clear_repo_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.repo_key_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.repo_path_input
            .update(cx, |input, cx| input.set_value("", window, cx));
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
        self.repo_map = settings.repo_map.clone();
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
                cx.emit(SettingsEvent::CommitConnection { cfg, meta });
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

    fn add_repo_mapping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slug = self.repo_key_input.read(cx).value().trim().to_string();
        let path = self.repo_path_input.read(cx).value().trim().to_string();
        if slug.is_empty() || path.is_empty() {
            push_toast(
                window,
                NotificationType::Warning,
                "Repository slug and local path are both required",
                cx,
            );
            return;
        }
        cx.emit(SettingsEvent::AddRepoMapping { slug, path });
    }

    fn remove_repo_mapping(&mut self, slug: &str, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::RemoveRepoMapping {
            slug: slug.to_string(),
        });
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let settings_path_display = self.settings_path_display.clone();
        let active_theme = self.active_theme;
        let busy = self.is_busy();
        let testing = self.op == ConnectionOp::TestingAndSaving;
        let clearing = self.op == ConnectionOp::ClearingToken;

        struct BannerStyle {
            bg: gpui::Hsla,
            border: gpui::Hsla,
            fg: gpui::Hsla,
            text: String,
        }

        let status_banner = self.last_status.as_ref().map(|status| {
            let banner = match status {
                Ok(msg) => BannerStyle {
                    bg: palette.ok_bg,
                    border: palette.ok_border,
                    fg: palette.ok,
                    text: msg.clone(),
                },
                Err(msg) => BannerStyle {
                    bg: palette.danger_bg,
                    border: palette.danger_border,
                    fg: palette.danger,
                    text: msg.clone(),
                },
            };
            div()
                .p(px(10.))
                .rounded(px(7.))
                .border_1()
                .border_color(banner.border)
                .bg(banner.bg)
                .text_sm()
                .text_color(banner.fg)
                .child(banner.text)
        });

        let theme_buttons = [
            ThemePreference::Dark,
            ThemePreference::Light,
            ThemePreference::System,
        ]
        .into_iter()
        .map(|pref| {
            let selected = pref == active_theme;
            let button = Button::new(("theme-pref", pref as usize))
                .small()
                .label(pref.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.request_theme(pref, cx);
                }));
            if selected {
                button.primary()
            } else {
                button.outline()
            }
        });

        let repo_rows = self.repo_map.iter().map(|(slug, local_path)| {
            let slug_owned = slug.clone();
            let path_owned = local_path.clone();
            let row_id = format!("remove-repo-{slug}");
            h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .p(px(8.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .border_1()
                .border_color(palette.border)
                .child(
                    h_flex()
                        .items_center()
                        .gap_3()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(slug_owned.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.fg_muted)
                                .truncate()
                                .child(path_owned),
                        ),
                )
                .child(
                    Button::new(gpui::SharedString::from(row_id))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::Close))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_repo_mapping(&slug_owned, cx);
                        })),
                )
        });

        v_flex()
            .w_full()
            .max_w(px(820.))
            .gap(px(18.))
            .child(
                v_flex()
                    .p(px(18.))
                    .rounded(px(10.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(14.))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                v_flex()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(palette.fg)
                                            .child("gRPC Server Connection"),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(palette.fg_muted)
                                            .child("Tokens stay in macOS Keychain; only non-secret settings save to disk."),
                                    ),
                            )
                            .child(
                                div()
                                    .px(px(8.))
                                    .py(px(2.))
                                    .rounded(px(999.))
                                    .border_1()
                                    .border_color(if self.has_saved_token {
                                        palette.ok_border
                                    } else {
                                        palette.warn_border
                                    })
                                    .bg(if self.has_saved_token {
                                        palette.ok_bg
                                    } else {
                                        palette.warn_bg
                                    })
                                    .text_xs()
                                    .text_color(if self.has_saved_token {
                                        palette.ok
                                    } else {
                                        palette.warn
                                    })
                                    .child(if self.has_saved_token {
                                        "Keychain token saved"
                                    } else {
                                        "Token missing"
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.fg_muted)
                                    .child("gRPC Endpoint URL"),
                            )
                            .child(Input::new(&self.grpc_url_input).disabled(busy)),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(palette.fg_muted)
                                    .child("API Bearer Token"),
                            )
                            .child(Input::new(&self.token_input).disabled(busy)),
                    )
                    .when_some(status_banner, |el, banner| el.child(banner))
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("settings-test-save")
                                            .primary()
                                            .small()
                                            .disabled(busy)
                                            .loading(testing)
                                            .label("Test & Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.test_and_save(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("settings-import-cli")
                                            .outline()
                                            .small()
                                            .disabled(busy)
                                            .label("Import from CLI config")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.import_from_cli(window, cx);
                                            })),
                                    ),
                            )
                            .child(
                                Button::new("settings-clear-token")
                                    .danger()
                                    .small()
                                    .disabled(busy)
                                    .loading(clearing)
                                    .label("Clear Token")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_token(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .p(px(18.))
                    .rounded(px(10.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(12.))
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(palette.fg)
                            .child("Appearance"),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.fg_muted)
                                    .child("Gruvbox Medium theme preset"),
                            )
                            .child(h_flex().gap_2().children(theme_buttons)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.fg_subtle)
                            .child(format!("Settings file: {settings_path_display}")),
                    ),
            )
            .child(
                v_flex()
                    .p(px(18.))
                    .rounded(px(10.))
                    .bg(palette.surface)
                    .border_1()
                    .border_color(palette.border)
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(palette.fg)
                                    .child("Local Repository Paths"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette.fg_muted)
                                    .child("Map GitHub owner/repo slugs to local checkouts for Open in Zed links."),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().child(Input::new(&self.repo_key_input)))
                            .child(div().flex_1().child(Input::new(&self.repo_path_input)))
                            .child(
                                Button::new("settings-add-repo")
                                    .outline()
                                    .small()
                                    .icon(Icon::new(IconName::Plus))
                                    .label("Add")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_repo_mapping(window, cx);
                                    })),
                            ),
                    )
                    .children(repo_rows),
            )
    }
}
