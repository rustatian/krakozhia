use std::path::{Path, PathBuf};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render,
    Styled as _, Task, Window, div, px,
};
use gpui_component::WindowExt as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::notification::{Notification, NotificationType};
use gpui_component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex, v_flex};

use crate::api::{ConnectionConfig, GrpcClient, ServerMeta, normalize_grpc_url};
use crate::state::{
    DesktopSettings, delete_api_token, import_cli_config, import_cli_config_from_paths,
    write_api_token,
};
use crate::theme::{GruvboxPalette, ThemePreference, apply_theme};

/// Events emitted from `SettingsView` to `AppShell`.
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    SettingsUpdated(DesktopSettings),
    ConnectionSaved {
        settings: DesktopSettings,
        meta: ServerMeta,
    },
    TokenCleared,
}

/// Interactive Connection, Theme, and Repository Mapping settings view.
pub struct SettingsView {
    settings: DesktopSettings,
    settings_path: PathBuf,
    has_saved_token: bool,
    testing: bool,
    last_status: Option<Result<String, String>>,
    grpc_url_input: Entity<InputState>,
    token_input: Entity<InputState>,
    repo_key_input: Entity<InputState>,
    repo_path_input: Entity<InputState>,
    pending_task: Option<Task<()>>,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

fn push_toast(window: &mut Window, kind: NotificationType, message: &str, cx: &mut gpui::App) {
    window.push_notification(
        Notification::new()
            .with_type(kind)
            .message(message.to_string()),
        cx,
    );
}

impl SettingsView {
    /// Creates the settings form initialized with persisted non-secret settings.
    pub fn new(
        settings: DesktopSettings,
        settings_path: PathBuf,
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

        Self {
            settings,
            settings_path,
            has_saved_token,
            testing: false,
            last_status: None,
            grpc_url_input,
            token_input,
            repo_key_input,
            repo_path_input,
            pending_task: None,
        }
    }

    /// Populates the masked token input after async Keychain startup lookup.
    pub fn set_token_from_keychain(
        &mut self,
        token: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.has_saved_token = token.is_some();
        if let Some(value) = token {
            self.token_input
                .update(cx, |input, cx| input.set_value(value, window, cx));
        }
        cx.notify();
    }

    /// Synchronizes displayed theme preference when changed from titlebar or menu actions.
    pub fn sync_theme_preference(&mut self, pref: ThemePreference, cx: &mut Context<Self>) {
        self.settings.theme = pref;
        cx.notify();
    }

    /// Synchronizes displayed rail collapse state after a global toggle.
    pub fn sync_rail_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        self.settings.rail_collapsed = collapsed;
        cx.notify();
    }

    /// Returns the active gRPC URL input text.
    pub fn grpc_url_value(&self, cx: &gpui::App) -> String {
        self.grpc_url_input.read(cx).value().to_string()
    }

    /// Returns the active token input length without revealing any secret bytes.
    pub fn token_len(&self, cx: &gpui::App) -> usize {
        self.token_input.read(cx).value().trim().len()
    }

    /// Returns whether a Keychain token is recorded as present.
    pub fn has_saved_token(&self) -> bool {
        self.has_saved_token
    }

    /// Returns the most recent connection validation or import status banner.
    pub fn last_status(&self) -> Option<&Result<String, String>> {
        self.last_status.as_ref()
    }

    /// Imports URL and token from standard workstation CLI config locations.
    pub fn import_from_cli(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match import_cli_config() {
            Ok(imported) => self.apply_imported_config(imported, window, cx),
            Err(err) => {
                let message = err.to_string();
                self.last_status = Some(Err(message.clone()));
                push_toast(window, NotificationType::Error, &message, cx);
                cx.notify();
            }
        }
    }

    /// Imports URL and token from an explicit candidate path slice (used by automated tests).
    pub fn import_from_cli_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match import_cli_config_from_paths(paths) {
            Ok(imported) => self.apply_imported_config(imported, window, cx),
            Err(err) => {
                let message = err.to_string();
                self.last_status = Some(Err(message.clone()));
                push_toast(window, NotificationType::Error, &message, cx);
                cx.notify();
            }
        }
    }

    fn apply_imported_config(
        &mut self,
        imported: crate::state::ImportedCliConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.grpc_url_input.update(cx, |input, cx| {
            input.set_value(imported.grpc_url.clone(), window, cx);
        });
        self.token_input.update(cx, |input, cx| {
            input.set_value(imported.token, window, cx);
        });
        let summary = format!(
            "Imported CLI settings from {}",
            imported.source_path.display()
        );
        self.last_status = Some(Ok(summary.clone()));
        push_toast(window, NotificationType::Info, &summary, cx);
        cx.notify();
    }

    /// Validates connection settings via `OpsService.GetMeta`, then persists settings and Keychain token.
    pub fn test_and_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let grpc_url = self.grpc_url_input.read(cx).value().trim().to_string();
        let token = self.token_input.read(cx).value().trim().to_string();

        if let Err(err) = normalize_grpc_url(&grpc_url) {
            let message = err.to_string();
            self.last_status = Some(Err(message.clone()));
            push_toast(window, NotificationType::Error, &message, cx);
            cx.notify();
            return;
        }
        if token.is_empty() {
            let message = "API token is required".to_string();
            self.last_status = Some(Err(message.clone()));
            push_toast(window, NotificationType::Error, &message, cx);
            cx.notify();
            return;
        }

        self.testing = true;
        self.last_status = None;
        cx.notify();

        let cfg = ConnectionConfig { grpc_url, token };
        let rx = cx.global::<GrpcClient>().validate_connection(cfg.clone());
        let settings_path = self.settings_path.clone();

        self.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
            let validation = rx.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.testing = false;
                match validation {
                    Ok(Ok(meta)) => {
                        let save_keychain = write_api_token(&cfg.token, cx);
                        let next_settings = DesktopSettings {
                            grpc_url: cfg.grpc_url.clone(),
                            ..this.settings.clone()
                        };
                        if let Err(err) = next_settings.save_to(&settings_path) {
                            let message = err.to_string();
                            this.last_status = Some(Err(message.clone()));
                            push_toast(window, NotificationType::Error, &message, cx);
                            cx.notify();
                            return;
                        }
                        if let Err(err) = cx.global::<GrpcClient>().configure(&cfg) {
                            let message = err.to_string();
                            this.last_status = Some(Err(message.clone()));
                            push_toast(window, NotificationType::Error, &message, cx);
                            cx.notify();
                            return;
                        }

                        this.settings = next_settings.clone();
                        this.has_saved_token = true;
                        let success_msg = format!(
                            "Connected to Krakozhia {} (DB: {}, inference: {})",
                            meta.version, meta.database_status, meta.inference_status
                        );
                        this.last_status = Some(Ok(success_msg.clone()));
                        push_toast(window, NotificationType::Success, &success_msg, cx);
                        cx.emit(SettingsEvent::ConnectionSaved {
                            settings: next_settings,
                            meta,
                        });
                        cx.notify();

                        this.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
                            if let Err(err) = save_keychain.await {
                                let _ = view.update_in(cx, |this, window, cx| {
                                    let msg = format!("Keychain save warning: {err}");
                                    this.last_status = Some(Err(msg.clone()));
                                    push_toast(window, NotificationType::Warning, &msg, cx);
                                    cx.notify();
                                });
                            }
                        }));
                    }
                    Ok(Err(err)) => {
                        let message = err.to_string();
                        this.last_status = Some(Err(message.clone()));
                        push_toast(window, NotificationType::Error, &message, cx);
                        cx.notify();
                    }
                    Err(_) => {
                        let message = "Connection validation task closed unexpectedly".to_string();
                        this.last_status = Some(Err(message.clone()));
                        push_toast(window, NotificationType::Error, &message, cx);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Removes the saved API token from macOS Keychain and resets the active gRPC channel.
    pub fn clear_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.token_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.has_saved_token = false;
        cx.global::<GrpcClient>().disconnect();
        let delete_task = delete_api_token(cx);
        let msg = "Cleared API token and disconnected".to_string();
        self.last_status = Some(Ok(msg.clone()));
        push_toast(window, NotificationType::Info, &msg, cx);
        cx.emit(SettingsEvent::TokenCleared);
        cx.notify();

        self.pending_task = Some(cx.spawn_in(window, async move |view, cx| {
            if let Err(err) = delete_task.await {
                let _ = view.update_in(cx, |this, window, cx| {
                    let message = format!("Failed to remove Keychain entry: {err}");
                    this.last_status = Some(Err(message.clone()));
                    push_toast(window, NotificationType::Warning, &message, cx);
                    cx.notify();
                });
            }
        }));
    }

    /// Applies and persists a theme preference immediately.
    pub fn set_theme(
        &mut self,
        pref: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.theme = pref;
        if let Err(err) = apply_theme(pref, Some(window), cx) {
            push_toast(
                window,
                NotificationType::Error,
                &format!("Theme error: {err}"),
                cx,
            );
            return;
        }
        if let Err(err) = self.settings.save_to(&self.settings_path) {
            push_toast(
                window,
                NotificationType::Error,
                &format!("Failed to save theme: {err}"),
                cx,
            );
            return;
        }
        cx.emit(SettingsEvent::SettingsUpdated(self.settings.clone()));
        cx.notify();
    }

    /// Adds or updates a local repository checkout path mapping and saves `settings.json`.
    pub fn add_repo_mapping(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.repo_key_input.read(cx).value().trim().to_string();
        let path = self.repo_path_input.read(cx).value().trim().to_string();
        if key.is_empty() || path.is_empty() {
            push_toast(
                window,
                NotificationType::Warning,
                "Repository slug and local path are both required",
                cx,
            );
            return;
        }
        self.settings.repo_map.insert(key, path);
        if let Err(err) = self.settings.save_to(&self.settings_path) {
            push_toast(
                window,
                NotificationType::Error,
                &format!("Failed to save repository map: {err}"),
                cx,
            );
            return;
        }
        self.repo_key_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.repo_path_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(SettingsEvent::SettingsUpdated(self.settings.clone()));
        push_toast(
            window,
            NotificationType::Success,
            "Saved repository mapping",
            cx,
        );
        cx.notify();
    }

    /// Deletes a local repository checkout mapping by slug and saves `settings.json`.
    pub fn remove_repo_mapping(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.repo_map.remove(key);
        if let Err(err) = self.settings.save_to(&self.settings_path) {
            push_toast(
                window,
                NotificationType::Error,
                &format!("Failed to save repository map: {err}"),
                cx,
            );
            return;
        }
        cx.emit(SettingsEvent::SettingsUpdated(self.settings.clone()));
        cx.notify();
    }

    /// Returns the path of the non-secret settings file backing this view.
    pub fn settings_path(&self) -> &Path {
        &self.settings_path
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = GruvboxPalette::for_mode(cx.theme().mode);
        let settings_path_display = self.settings_path.display().to_string();
        let active_theme = self.settings.theme;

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
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_theme(pref, window, cx);
                }));
            if selected {
                button.primary()
            } else {
                button.outline()
            }
        });

        let repo_rows = self.settings.repo_map.iter().map(|(slug, local_path)| {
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
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_repo_mapping(&slug_owned, window, cx);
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
                            .child(Input::new(&self.grpc_url_input)),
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
                            .child(Input::new(&self.token_input)),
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
                                            .loading(self.testing)
                                            .label("Test & Save")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.test_and_save(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("settings-import-cli")
                                            .outline()
                                            .small()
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
