//! Shared placement for the clipboard and desktop notifications.
use crate::*;
pub(crate) const MARGIN: f32 = 12.;

pub(crate) fn bounds(area: Bounds<gpui::Pixels>, width: f32, height: f32) -> Bounds<gpui::Pixels> {
    let w = f32::from(area.size.width);
    let h = f32::from(area.size.height);
    let width = width.min((w - 2. * MARGIN).max(1.));
    let height = height.min((h - 2. * MARGIN).max(1.));
    Bounds::new(
        point(
            area.origin.x + px((w - MARGIN - width).max(0.)),
            area.origin.y + px((h - MARGIN - height).max(0.)),
        ),
        size(px(width), px(height)),
    )
}

pub(crate) fn options(cx: &App, width: f32, height: f32, focus: bool) -> Option<WindowOptions> {
    let primary = cx.primary_display()?;
    Some(WindowOptions {
        display_id: Some(primary.id()),
        window_bounds: Some(WindowBounds::Windowed(bounds(
            primary.visible_bounds(),
            width,
            height,
        ))),
        // An opaque GPUI surface clears to white behind the rounded root.
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        titlebar: None,
        kind: gpui::WindowKind::PopUp,
        is_resizable: false,
        is_minimizable: false,
        is_movable: false,
        focus,
        ..Default::default()
    })
}

// Windows adds WS_CAPTION to GPUI's default overlapped popup. Even with
// the title bar hidden, DWM draws a white line across the transparent corners.
// Use the client rectangle as the entire popup, anchored at its bottom edge.
#[cfg(windows)]
pub(crate) fn resize_from_bottom(window: &mut Window, height: gpui::Pixels, cx: &mut App) {
    use windows_sys::Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{
            GWL_STYLE, GetClientRect, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOACTIVATE,
            SWP_NOZORDER, SetWindowLongW, SetWindowPos, WS_CAPTION, WS_POPUP,
        },
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    let hwnd = raw.hwnd.get() as HWND;
    let target = (f32::from(height) * window.scale_factor()).round() as i32;
    let mut client = RECT::default();
    // SAFETY: hwnd is the current GPUI popup. Only change its window style
    // and preserve its client coordinates, activation and topmost state.
    unsafe {
        if GetClientRect(hwnd, &mut client) == 0 || client.right <= 0 || client.bottom <= 0 {
            return;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let popup = (style & !WS_CAPTION) | WS_POPUP;
        if style == popup && (client.bottom - target).abs() <= 1 {
            return;
        }
        let mut anchor = POINT {
            x: client.left,
            y: client.bottom,
        };
        if ClientToScreen(hwnd, &mut anchor) == 0 {
            return;
        }
        let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
        if style != popup {
            if SetWindowLongW(hwnd, GWL_STYLE, popup as i32) == 0 {
                return;
            }
            flags |= SWP_FRAMECHANGED;
        }
        if SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            anchor.x,
            anchor.y - target,
            client.right - client.left,
            target,
            flags,
        ) != 0
        {
            // WM_SIZE runs while GPUI already holds this window for an update.
            window.bounds_changed(cx);
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn resize_from_bottom(window: &mut Window, height: gpui::Pixels, _cx: &mut App) {
    window.resize(size(window.viewport_size().width, height));
}
