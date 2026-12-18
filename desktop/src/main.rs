fn main() -> anyhow::Result<()> {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("krakozhia_desktop=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .try_init();

    gpui_platform::application()
        .with_assets(gpui_kit_assets::Assets)
        .run(|cx| {
            if let Err(err) = krakozhia_desktop::theme::register_bundled_fonts(cx) {
                eprintln!("font init error: {err:#}");
                cx.quit();
                return;
            }
            gpui_component::init(cx);
            if let Err(err) = krakozhia_desktop::theme::apply_theme(
                krakozhia_desktop::theme::ThemePreference::Dark,
                None,
                cx,
            ) {
                eprintln!("theme init error: {err:#}");
            }
            cx.quit();
        });
    Ok(())
}
