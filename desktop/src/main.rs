use gpui::{AppContext as _, WindowBounds, WindowOptions, px, size};
use krakozhia_desktop::api::GrpcClient;
use krakozhia_desktop::state::{DesktopSettings, default_settings_path};
use krakozhia_desktop::theme::{apply_theme, register_bundled_fonts};
use krakozhia_desktop::ui::{AppShell, bind_keys, install_menus};

fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("krakozhia_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .try_init();

    let settings_path = default_settings_path()?;
    let settings = DesktopSettings::load_from(&settings_path)?;
    let grpc_client = GrpcClient::new()?;

    let (url_tx, url_rx) = async_channel::unbounded::<String>();
    let app = gpui_platform::application().with_assets(gpui_kit_assets::Assets);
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
            ..gpui_component::TitleBar::window_options()
        };

        let open_task = cx.open_window(window_options, move |window, cx| {
            let shell =
                cx.new(|cx| AppShell::new(settings, settings_path, Some(url_rx), window, cx));
            cx.new(|cx| gpui_component::Root::new(shell, window, cx))
        });

        cx.spawn(async move |_| {
            if let Err(err) = open_task.await {
                tracing::error!("failed to open main window: {err:#}");
            }
        })
        .detach();
    });

    Ok(())
}
