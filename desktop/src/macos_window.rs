//! macOS AppKit and Core Animation helpers for resize-safe window rendering.

use gpui::{Rgba, Window};

/// Configures the macOS backing view and Metal layer to anchor stale drawables
/// at top-left during live resize instead of stretching them across the window.
#[cfg(target_os = "macos")]
pub fn configure_resize_layer(window: &Window, bg: Rgba) {
    use objc2_app_kit::NSViewLayerContentsPlacement;
    use objc2_quartz_core::kCAGravityTopLeft;

    with_appkit_view(window, |ns_view| {
        // Prevent AppKit from resetting the layer's contentsGravity back to resize.
        ns_view.setLayerContentsPlacement(NSViewLayerContentsPlacement::TopLeft);

        if let Some(layer) = ns_view.layer() {
            // SAFETY: kCAGravityTopLeft is an immutable Quartz Core constant string.
            layer.setContentsGravity(unsafe { kCAGravityTopLeft });

            // MacWindow::open does not always call setContentsScale before the root view builds,
            // and kCAGravityTopLeft relies on contentsScale matching the backing scale factor.
            let scale = f64::from(window.scale_factor());
            if scale > 0.0 && (layer.contentsScale() - scale).abs() > f64::EPSILON {
                layer.setContentsScale(scale);
            }
        }

        apply_background(ns_view, bg);
    });
}

/// Synchronizes the native macOS window and backing-layer backgrounds with the active theme.
#[cfg(target_os = "macos")]
pub fn sync_window_background(window: &Window, bg: Rgba) {
    with_appkit_view(window, |ns_view| {
        apply_background(ns_view, bg);
    });
}

#[cfg(target_os = "macos")]
fn with_appkit_view(window: &Window, f: impl FnOnce(&objc2_app_kit::NSView)) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(window_handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = window_handle.as_raw() else {
        return;
    };
    // SAFETY: `HasWindowHandle::window_handle` borrows the live `GPUIView` NSView
    // on the main thread for the duration of the handle's lifetime.
    let ns_view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
    f(ns_view);
}

#[cfg(target_os = "macos")]
fn apply_background(ns_view: &objc2_app_kit::NSView, bg: Rgba) {
    let ns_color = objc2_app_kit::NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(bg.r),
        f64::from(bg.g),
        f64::from(bg.b),
        1.0,
    );
    if let Some(ns_window) = ns_view.window() {
        ns_window.setBackgroundColor(Some(&ns_color));
    }
    if let Some(layer) = ns_view.layer() {
        layer.setBackgroundColor(Some(&ns_color.CGColor()));
    }
}

/// No-op on non-macOS targets.
#[cfg(not(target_os = "macos"))]
pub fn configure_resize_layer(_window: &Window, _bg: Rgba) {}

/// No-op on non-macOS targets.
#[cfg(not(target_os = "macos"))]
pub fn sync_window_background(_window: &Window, _bg: Rgba) {}
