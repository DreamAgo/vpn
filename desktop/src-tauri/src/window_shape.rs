//! Corner radius of the borderless transparent main window, matched to the
//! native window shadow on each platform.
//!
//! The popover card is drawn by CSS (`.app-shell`), but the shadow is drawn by
//! the OS. When their shapes differ, the shadow/border shows square or mismatched
//! corners outside the card. The radius chosen here is the single source of
//! truth: the frontend reads it (`window_corner_radius`) into `--window-radius`.
//!
//! - macOS: the content layer is masked to [`MACOS_RADIUS`]. For a non-opaque
//!   window AppKit derives the shadow from the content alpha, so the shadow follows
//!   the rounded card once recomputed after the first paint.
//! - Windows: the DWM shadow and 1px border follow the window frame, not the
//!   content. Windows 11 rounds that frame at a fixed 8px when asked; Windows 10
//!   cannot round it, so the card uses square corners there.
//! - Other platforms: no native shadow on this window; keep the CSS default.

/// Radius the frontend should use for `.app-shell`, in CSS pixels.
pub(crate) struct WindowRadius(pub(crate) f64);

#[cfg(target_os = "macos")]
const MACOS_RADIUS: f64 = 18.0;
/// Fixed radius DWM uses for `DWMWCP_ROUND` on Windows 11.
#[cfg(target_os = "windows")]
const WINDOWS11_RADIUS: f64 = 8.0;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const DEFAULT_RADIUS: f64 = 18.0;

/// Shape the main window so its native shadow matches the card. Main thread only
/// (called from `setup`). Returns the radius the card must use.
pub(crate) fn apply(window: &tauri::WebviewWindow) -> f64 {
    #[cfg(target_os = "macos")]
    {
        macos::round_corners(window, MACOS_RADIUS);
        MACOS_RADIUS
    }
    #[cfg(target_os = "windows")]
    {
        if windows::request_round_corners(window) {
            WINDOWS11_RADIUS
        } else {
            0.0
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = window;
        DEFAULT_RADIUS
    }
}

/// Recompute the native shadow from the painted content (macOS only; DWM shadows
/// do not depend on content). Safe to call from any thread.
pub(crate) fn refresh_shadow(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    macos::refresh_shadow(window);
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2::{msg_send, runtime::AnyObject};

    pub(super) fn round_corners(window: &tauri::WebviewWindow, radius: f64) {
        let Ok(ns_window) = window.ns_window() else {
            return;
        };
        let ns_window = ns_window.cast::<AnyObject>();
        if ns_window.is_null() {
            return;
        }
        // SAFETY: `ns_window` is the live NSWindow backing this Tauri window and this
        // runs on the main thread; all selectors are standard NSWindow/NSView/CALayer API.
        unsafe {
            let content: *mut AnyObject = msg_send![ns_window, contentView];
            if content.is_null() {
                return;
            }
            let _: () = msg_send![content, setWantsLayer: true];
            let layer: *mut AnyObject = msg_send![content, layer];
            if layer.is_null() {
                return;
            }
            let _: () = msg_send![layer, setCornerRadius: radius];
            let _: () = msg_send![layer, setMasksToBounds: true];
            let _: () = msg_send![ns_window, setHasShadow: true];
            let _: () = msg_send![ns_window, invalidateShadow];
        }
    }

    pub(super) fn refresh_shadow(window: &tauri::WebviewWindow) {
        let target = window.clone();
        let _ = window.run_on_main_thread(move || {
            let Ok(ns_window) = target.ns_window() else {
                return;
            };
            let ns_window = ns_window.cast::<AnyObject>();
            if !ns_window.is_null() {
                // SAFETY: live NSWindow, on the main thread.
                unsafe {
                    let _: () = msg_send![ns_window, invalidateShadow];
                }
            }
        });
    }
}

#[cfg(target_os = "windows")]
mod windows {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };

    /// Ask DWM to round the frame (and its shadow/border). Windows 10 rejects the
    /// attribute, in which case the frame stays square.
    pub(super) fn request_round_corners(window: &tauri::WebviewWindow) -> bool {
        let Ok(hwnd) = window.hwnd() else {
            return false;
        };
        let preference = DWMWCP_ROUND;
        // SAFETY: `hwnd` is this live window; the attribute value is a 4-byte
        // DWM_WINDOW_CORNER_PREFERENCE that outlives the call.
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd.0 as _,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&preference as *const i32).cast(),
                std::mem::size_of_val(&preference) as u32,
            )
        };
        result >= 0
    }
}
