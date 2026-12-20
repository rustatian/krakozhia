use gpui::{AppContext as _, QuitMode, WindowBounds, WindowOptions, px, size};
use gpui_component::ActiveTheme as _;
use gpui_component::WindowExt as _;
use gpui_component::notification::{Notification, NotificationType};
use krakozhia_desktop::api::GrpcClient;
use krakozhia_desktop::assets::DesktopAssets;
use krakozhia_desktop::macos_window::configure_resize_layer;
use krakozhia_desktop::state::{DesktopSettings, default_settings_path};
use krakozhia_desktop::theme::{ThemePalette, apply_theme, register_bundled_fonts};
use krakozhia_desktop::ui::{AppShell, bind_keys, install_menus};

fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("krakozhia_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .try_init();

    let settings_path = default_settings_path()?;
    let (settings, settings_warning) = match DesktopSettings::load_from(&settings_path) {
        Ok(settings) => (settings, None),
        Err(err) => {
            tracing::error!(
                "failed to load settings from {}: {err}",
                settings_path.display()
            );
            (
                DesktopSettings::default(),
                Some(format!(
                    "Settings file could not be read; using defaults ({err})"
                )),
            )
        }
    };
    let grpc_client = GrpcClient::new()?;

    let (url_tx, url_rx) = async_channel::unbounded::<String>();
    let app = gpui_platform::application()
        .with_assets(DesktopAssets)
        .with_quit_mode(QuitMode::LastWindowClosed);
    app.on_open_urls(move |urls| {
        for raw_url in urls {
            let _ = url_tx.send_blocking(raw_url);
        }
    });

    app.run(move |cx| {
        if let Err(err) = register_bundled_fonts(cx) {
            tracing::error!("failed to register bundled fonts: {err:#}");
            cx.quit();
            return;
        }
        gpui_component::init(cx);
        bind_keys(cx);
        install_menus(cx);

        if let Err(err) = apply_theme(settings.theme, None, cx) {
            tracing::error!("failed to apply theme: {err:#}");
        }
        cx.set_global(grpc_client);

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(820.)), cx)),
            window_min_size: Some(size(px(900.), px(620.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: None,
                appears_transparent: true,
                traffic_light_position: Some(gpui::point(px(12.), px(12.))),
            }),
            app_owns_titlebar_drag: true,
            ..Default::default()
        };

        let open_task = cx.open_window(window_options, move |window, cx| {
            let shell =
                cx.new(|cx| AppShell::new(settings, settings_path, Some(url_rx), window, cx));
            let palette = ThemePalette::for_mode(cx.theme().mode);
            configure_resize_layer(window, palette.bg_deep.into());
            let root = cx.new(|cx| gpui_component::Root::new(shell, window, cx));
            if let Some(warning) = settings_warning {
                window.defer(cx, move |window, cx| {
                    window.push_notification(
                        Notification::new()
                            .with_type(NotificationType::Warning)
                            .message(warning),
                        cx,
                    );
                });
            }
            root
        });

        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                tracing::error!("failed to open main window: {err:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    });

    Ok(())
}
