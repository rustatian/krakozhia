//! macOS AppKit and Core Animation helpers for resize-safe window rendering and edge handles.

use gpui::{CursorStyle, Rgba, Window};

/// Screen-space window edge or corner used by custom macOS resize handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowResizeEdge {
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl WindowResizeEdge {
    pub const ALL: [Self; 8] = [
        Self::Top,
        Self::Bottom,
        Self::Left,
        Self::Right,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    /// Returns the native resize cursor matching this window edge or corner.
    pub fn cursor(self) -> CursorStyle {
        match self {
            Self::Left | Self::Right => CursorStyle::ResizeLeftRight,
            Self::Top | Self::Bottom => CursorStyle::ResizeUpDown,
            Self::TopLeft | Self::BottomRight => CursorStyle::ResizeUpLeftDownRight,
            Self::TopRight | Self::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        }
    }
}

/// Window frame rectangle in AppKit bottom-left screen coordinates (`+X` right, `+Y` up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowFrameRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// Snapshot captured when a user starts dragging a window edge or corner resize handle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowResizeDrag {
    pub edge: WindowResizeEdge,
    pub start_mouse_x: f64,
    pub start_mouse_y: f64,
    pub start_frame: WindowFrameRect,
    pub min_w: f64,
    pub min_h: f64,
    pub visible_frame: Option<WindowFrameRect>,
}

/// Computes the next AppKit window frame for a resize drag while clamping to minimum bounds.
pub fn compute_resized_frame(
    drag: WindowResizeDrag,
    mouse_x: f64,
    mouse_y: f64,
) -> WindowFrameRect {
    let dx = mouse_x - drag.start_mouse_x;
    let dy = mouse_y - drag.start_mouse_y;
    let mut rect = drag.start_frame;

    match drag.edge {
        WindowResizeEdge::Right | WindowResizeEdge::TopRight | WindowResizeEdge::BottomRight => {
            rect.w = (drag.start_frame.w + dx).max(drag.min_w);
        }
        WindowResizeEdge::Left | WindowResizeEdge::TopLeft | WindowResizeEdge::BottomLeft => {
            let right = drag.start_frame.x + drag.start_frame.w;
            rect.w = (drag.start_frame.w - dx).max(drag.min_w);
            rect.x = right - rect.w;
        }
        WindowResizeEdge::Top | WindowResizeEdge::Bottom => {}
    }

    match drag.edge {
        WindowResizeEdge::Top | WindowResizeEdge::TopLeft | WindowResizeEdge::TopRight => {
            rect.h = (drag.start_frame.h + dy).max(drag.min_h);
            if let Some(vf) = drag.visible_frame {
                let max_h = (vf.y + vf.h - rect.y)
                    .max(drag.min_h)
                    .max(drag.start_frame.h);
                rect.h = rect.h.min(max_h);
            }
        }
        WindowResizeEdge::Bottom | WindowResizeEdge::BottomLeft | WindowResizeEdge::BottomRight => {
            let top = drag.start_frame.y + drag.start_frame.h;
            rect.h = (drag.start_frame.h - dy).max(drag.min_h);
            rect.y = top - rect.h;
        }
        WindowResizeEdge::Left | WindowResizeEdge::Right => {}
    }

    rect
}

/// Configures the macOS backing view and Metal layer to anchor stale drawables
/// at top-left during live resize so existing frames preserve their scale.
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

/// Captures the initial AppKit window frame and screen cursor position for an edge resize drag.
#[cfg(target_os = "macos")]
pub fn begin_window_resize(window: &Window, edge: WindowResizeEdge) -> Option<WindowResizeDrag> {
    let mut result = None;
    with_appkit_view(window, |ns_view| {
        let Some(ns_window) = ns_view.window() else {
            return;
        };
        let frame = ns_window.frame();
        let min = ns_window.minSize();
        let visible_frame = ns_window.screen().map(|screen| {
            let vf = screen.visibleFrame();
            WindowFrameRect {
                x: vf.origin.x,
                y: vf.origin.y,
                w: vf.size.width,
                h: vf.size.height,
            }
        });
        let mouse = objc2_app_kit::NSEvent::mouseLocation();
        result = Some(WindowResizeDrag {
            edge,
            start_mouse_x: mouse.x,
            start_mouse_y: mouse.y,
            start_frame: WindowFrameRect {
                x: frame.origin.x,
                y: frame.origin.y,
                w: frame.size.width,
                h: frame.size.height,
            },
            min_w: min.width,
            min_h: min.height,
            visible_frame,
        });
    });
    result
}

/// Updates the native AppKit window frame asynchronously after GPUI finishes input dispatch.
#[cfg(target_os = "macos")]
pub fn update_window_resize(
    window: &Window,
    drag: WindowResizeDrag,
    cx: &gpui::App,
) -> Option<gpui::Task<()>> {
    use objc2_app_kit::NSWindowStyleMask;
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    let mut task = None;
    with_appkit_view(window, |ns_view| {
        let Some(ns_window) = ns_view.window() else {
            return;
        };
        let mouse = objc2_app_kit::NSEvent::mouseLocation();
        let next = compute_resized_frame(drag, mouse.x, mouse.y);
        let cur = ns_window.frame();
        let changed = (cur.origin.x - next.x).abs() > 0.5
            || (cur.origin.y - next.y).abs() > 0.5
            || (cur.size.width - next.w).abs() > 0.5
            || (cur.size.height - next.h).abs() > 0.5;
        if changed {
            let next_rect = NSRect::new(NSPoint::new(next.x, next.y), NSSize::new(next.w, next.h));
            // Defer outside dispatch_event so AppKit resize callbacks can re-enter GPUI safely.
            task = Some(cx.foreground_executor().spawn(async move {
                if ns_window.isVisible()
                    && !ns_window
                        .styleMask()
                        .contains(NSWindowStyleMask::FullScreen)
                {
                    ns_window.setFrame_display(next_rect, true);
                }
            }));
        }
    });
    task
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

/// No-op on non-macOS targets.
#[cfg(not(target_os = "macos"))]
pub fn begin_window_resize(_window: &Window, _edge: WindowResizeEdge) -> Option<WindowResizeDrag> {
    None
}

/// No-op on non-macOS targets.
#[cfg(not(target_os = "macos"))]
pub fn update_window_resize(
    _window: &Window,
    _drag: WindowResizeDrag,
    _cx: &gpui::App,
) -> Option<gpui::Task<()>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_resized_frame_table() {
        struct Case {
            name: &'static str,
            edge: WindowResizeEdge,
            mouse_x: f64,
            mouse_y: f64,
            want: WindowFrameRect,
        }

        let start = WindowFrameRect {
            x: 100.0,
            y: 200.0,
            w: 1000.0,
            h: 700.0,
        };
        let cases = [
            Case {
                name: "right_expand",
                edge: WindowResizeEdge::Right,
                mouse_x: 1180.0,
                mouse_y: 500.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 200.0,
                    w: 1080.0,
                    h: 700.0,
                },
            },
            Case {
                name: "right_min_clamp",
                edge: WindowResizeEdge::Right,
                mouse_x: 600.0,
                mouse_y: 500.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 200.0,
                    w: 900.0,
                    h: 700.0,
                },
            },
            Case {
                name: "left_expand_anchors_right",
                edge: WindowResizeEdge::Left,
                mouse_x: 1020.0,
                mouse_y: 500.0,
                want: WindowFrameRect {
                    x: 20.0,
                    y: 200.0,
                    w: 1080.0,
                    h: 700.0,
                },
            },
            Case {
                name: "left_min_clamp_anchors_right",
                edge: WindowResizeEdge::Left,
                mouse_x: 1500.0,
                mouse_y: 500.0,
                want: WindowFrameRect {
                    x: 200.0,
                    y: 200.0,
                    w: 900.0,
                    h: 700.0,
                },
            },
            Case {
                name: "top_expand",
                edge: WindowResizeEdge::Top,
                mouse_x: 1100.0,
                mouse_y: 560.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 200.0,
                    w: 1000.0,
                    h: 760.0,
                },
            },
            Case {
                name: "top_min_clamp",
                edge: WindowResizeEdge::Top,
                mouse_x: 1100.0,
                mouse_y: 200.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 200.0,
                    w: 1000.0,
                    h: 620.0,
                },
            },
            Case {
                name: "bottom_expand_anchors_top",
                edge: WindowResizeEdge::Bottom,
                mouse_x: 1100.0,
                mouse_y: 440.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 140.0,
                    w: 1000.0,
                    h: 760.0,
                },
            },
            Case {
                name: "bottom_min_clamp_anchors_top",
                edge: WindowResizeEdge::Bottom,
                mouse_x: 1100.0,
                mouse_y: 900.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 280.0,
                    w: 1000.0,
                    h: 620.0,
                },
            },
            Case {
                name: "top_left_corner",
                edge: WindowResizeEdge::TopLeft,
                mouse_x: 1050.0,
                mouse_y: 540.0,
                want: WindowFrameRect {
                    x: 50.0,
                    y: 200.0,
                    w: 1050.0,
                    h: 740.0,
                },
            },
            Case {
                name: "top_right_corner",
                edge: WindowResizeEdge::TopRight,
                mouse_x: 1150.0,
                mouse_y: 540.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 200.0,
                    w: 1050.0,
                    h: 740.0,
                },
            },
            Case {
                name: "bottom_left_corner",
                edge: WindowResizeEdge::BottomLeft,
                mouse_x: 1050.0,
                mouse_y: 460.0,
                want: WindowFrameRect {
                    x: 50.0,
                    y: 160.0,
                    w: 1050.0,
                    h: 740.0,
                },
            },
            Case {
                name: "bottom_right_corner",
                edge: WindowResizeEdge::BottomRight,
                mouse_x: 1150.0,
                mouse_y: 460.0,
                want: WindowFrameRect {
                    x: 100.0,
                    y: 160.0,
                    w: 1050.0,
                    h: 740.0,
                },
            },
        ];

        for case in cases {
            let drag = WindowResizeDrag {
                edge: case.edge,
                start_mouse_x: 1100.0,
                start_mouse_y: 500.0,
                start_frame: start,
                min_w: 900.0,
                min_h: 620.0,
                visible_frame: None,
            };
            assert_eq!(
                compute_resized_frame(drag, case.mouse_x, case.mouse_y),
                case.want,
                "case {}",
                case.name
            );
        }

        let visible = WindowFrameRect {
            x: 0.0,
            y: 40.0,
            w: 1920.0,
            h: 960.0,
        };
        for edge in [
            WindowResizeEdge::Top,
            WindowResizeEdge::TopLeft,
            WindowResizeEdge::TopRight,
        ] {
            let drag = WindowResizeDrag {
                edge,
                start_mouse_x: 1100.0,
                start_mouse_y: 500.0,
                start_frame: start,
                min_w: 900.0,
                min_h: 620.0,
                visible_frame: Some(visible),
            };
            let resized = compute_resized_frame(drag, 1100.0, 900.0);
            assert_eq!(resized.y, start.y, "edge {edge:?} must keep bottom edge");
            assert_eq!(
                resized.h, 800.0,
                "edge {edge:?} must clamp top to visibleFrame"
            );
        }

        let taller = WindowFrameRect {
            x: 200.0,
            y: 200.0,
            w: 1200.0,
            h: 900.0,
        };
        let taller_drag = WindowResizeDrag {
            edge: WindowResizeEdge::Top,
            start_mouse_x: 1100.0,
            start_mouse_y: 500.0,
            start_frame: taller,
            min_w: 900.0,
            min_h: 620.0,
            visible_frame: Some(visible),
        };
        let unchanged = compute_resized_frame(taller_drag, 1100.0, 500.0);
        assert_eq!(unchanged.h, 900.0);
        let shrunk = compute_resized_frame(taller_drag, 1100.0, 450.0);
        assert_eq!(shrunk.h, 850.0);
    }
}
