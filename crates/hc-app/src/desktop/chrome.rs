//! Native sizing applies before Windows commits the new rect. This subclass
//! belongs only to the GPUI projection window, never the main window.
use super::*;
use hc_mirror::desktop::Badge;
use std::cell::Cell;
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, GetWindowSubclass, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const ID: usize = 0x48435253;
struct Chrome {
    video: Cell<(u32, u32)>,
    progress: Cell<BarProgress>,
    moving: Cell<bool>,
    pending: Cell<Option<Layout>>,
    restore: Cell<Option<RECT>>,
    icons: [HICON; 2],
}
impl Drop for Chrome {
    fn drop(&mut self) {
        for icon in self.icons {
            if !icon.is_null() {
                // SAFETY: only handles created by icon(), never a shared resource.
                unsafe {
                    DestroyIcon(icon);
                }
            }
        }
    }
}
fn hwnd(w: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(w).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
        _ => None,
    }
}

fn png(badge: &Badge) -> Option<Vec<u8>> {
    use image::ImageEncoder;
    let mut pixels = badge.bgra.clone();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let mut bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut bytes)
        .write_image(
            &pixels,
            badge.edge,
            badge.edge,
            image::ExtendedColorType::Rgba8,
        )
        .ok()?;
    Some(bytes)
}
fn icon(data: &[u8], edge: i32) -> HICON {
    // SAFETY: data is an embedded image or a locally re-encoded 96px PNG.
    unsafe { CreateIconFromResourceEx(data.as_ptr(), data.len() as u32, 1, 0x30000, edge, edge, 0) }
}
pub(super) fn attach(w: &Window, badge: Option<&Badge>) {
    let Some(h) = hwnd(w) else { return };
    let image = badge.and_then(png);
    let png = image
        .as_deref()
        .unwrap_or(include_bytes!("../../assets/mi/mirror.png"));
    let icons = [icon(png, 32), icon(png, 64)];
    let state = Box::into_raw(Box::new(Chrome {
        video: Cell::new((0, 0)),
        progress: Cell::new(BarProgress::default()),
        moving: Cell::new(false),
        pending: Cell::new(None),
        restore: Cell::new(None),
        icons,
    }));
    // SAFETY: GPUI constructs this HWND on its foreground thread. WM_NCDESTROY
    // takes ownership of this single allocation on successful installation.
    unsafe {
        if SetWindowSubclass(h, Some(procedure), ID, state as usize) == 0 {
            drop(Box::from_raw(state));
            return;
        }
        for (index, value) in icons.into_iter().enumerate() {
            if !value.is_null() {
                SendMessageW(h, WM_SETICON, index, value as isize);
            }
        }
    }
    if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
        println!("hc_lan cast_sizing_attached");
        if image.is_some() && icons.iter().all(|icon| !icon.is_null()) {
            println!("hc_lan cast_app_icon");
        }
    }
}
// Resizing in Render reenters GPUI's Windows resize callback while the
// drawable is borrowed. Post a single coalesced resize to the HWND instead.
const APPLY_FRAME: u32 = WM_APP + 0x3a1;
#[derive(Clone, Copy, Default)]
struct Layout {
    progress: BarProgress,
    size: Option<(f32, f32)>,
    toggle: bool,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Insets {
    top: i32,
    bottom: i32,
}
impl Insets {
    fn new(progress: BarProgress, scale: f32) -> Self {
        Self {
            top: (TOP * progress.top * scale).round() as i32,
            bottom: (BOTTOM * progress.bottom * scale).round() as i32,
        }
    }
    fn height(self) -> i32 {
        self.top + self.bottom
    }
}
fn with_chrome<T>(window: &Window, f: impl FnOnce(HWND, &Chrome) -> T) -> Option<T> {
    let h = hwnd(window)?;
    let mut ptr = 0;
    // SAFETY: queried on the owning thread. Callbacks only inspect cells and
    // enqueue work. They never invoke nested window destruction.
    unsafe {
        if GetWindowSubclass(h, Some(procedure), ID, &mut ptr) == 0 || ptr == 0 {
            return None;
        }
        Some(f(h, &*(ptr as *const Chrome)))
    }
}
pub(super) fn zoomed(window: &Window) -> bool {
    with_chrome(window, |_, c| c.restore.get().is_some()).unwrap_or(false)
}

pub(super) fn pinned(window: &Window) -> bool {
    // The HWND owns the state, including changes made by other window tools.
    hwnd(window)
        .is_some_and(|h| unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST != 0 })
}

pub(super) fn toggle_pin(window: &Window) -> bool {
    let Some(h) = hwnd(window) else { return false };
    let top = !pinned(window);
    let order = if top { HWND_TOPMOST } else { HWND_NOTOPMOST };
    // SAFETY: this is the projection HWND from the current GPUI callback.
    // Don't resize, activate, or change the position of the owner.
    let ok = unsafe {
        SetWindowPos(
            h,
            order,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
    ok != 0 && pinned(window) == top
}

pub(super) fn toggle_zoom(window: &Window) {
    with_chrome(window, request_zoom);
}
fn request_zoom(h: HWND, c: &Chrome) {
    // Keep the latest layout when a maximization request and a bar update
    // arrive before the same posted Windows message.
    let progress = c
        .pending
        .get()
        .map_or_else(|| c.progress.get(), |pending| pending.progress);
    enqueue(
        h,
        c,
        Layout {
            progress,
            toggle: true,
            size: None,
        },
    );
}
fn enqueue(h: HWND, c: &Chrome, mut next: Layout) {
    if let Some(old) = c.pending.get() {
        next.toggle |= old.toggle;
        next.size = next.size.or(old.size);
    } else {
        // SAFETY: this private message carries no pointers or external data.
        if unsafe { PostMessageW(h, APPLY_FRAME, 0, 0) } == 0 {
            return;
        }
    }
    c.pending.set(Some(next));
}
pub(super) fn moving(w: &Window) -> bool {
    with_chrome(w, |_, c| c.moving.get()).unwrap_or(false)
}
pub(super) fn insets(w: &Window) -> (f32, f32) {
    with_chrome(w, |_, c| {
        let scale = w.scale_factor();
        let actual = Insets::new(c.progress.get(), scale);
        (actual.top as f32 / scale, actual.bottom as f32 / scale)
    })
    .unwrap_or_default()
}
pub(super) fn update(
    w: &Window,
    video: (u32, u32),
    progress: BarProgress,
    size: Option<(f32, f32)>,
) {
    with_chrome(w, |h, c| {
        c.video.set(video);
        let scale = w.scale_factor();
        let actual = Insets::new(c.progress.get(), scale);
        let next = Insets::new(progress, scale);
        if size.is_some() || actual != next || c.pending.get().is_some() {
            enqueue(
                h,
                c,
                Layout {
                    progress,
                    size,
                    toggle: false,
                },
            );
        }
    });
}
fn fit(rect: RECT, ratio: f64, frame: (i32, i32), bars: Insets, max_bars: Insets) -> RECT {
    let avail_w = (rect.right - rect.left - frame.0).max(1);
    let avail_h = (rect.bottom - rect.top - frame.1 - max_bars.height()).max(1);
    let height = (avail_h as f64).min(avail_w as f64 / ratio);
    let width = (height * ratio).round() as i32 + frame.0;
    let full_h = height.round() as i32 + frame.1 + max_bars.height();
    let left = rect.left + (rect.right - rect.left - width) / 2;
    let top = rect.top + (rect.bottom - rect.top - full_h) / 2 + max_bars.top - bars.top;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + full_h - max_bars.height() + bars.height(),
    }
}

fn place(h: HWND, c: &Chrome, layout: Layout) {
    let mut old = RECT::default();
    let mut client = RECT::default();
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: run only on the owner thread with a valid projection HWND.
    let scale = unsafe {
        if IsIconic(h) != 0
            || GetWindowRect(h, &mut old) == 0
            || GetClientRect(h, &mut client) == 0
            || GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info) == 0
        {
            return;
        }
        GetDpiForWindow(h).max(96) as f32 / 96.
    };
    let work = info.rcWork;
    let frame = (
        old.right - old.left - client.right,
        old.bottom - old.top - client.bottom,
    );
    let before = Insets::new(c.progress.get(), scale);
    let after = Insets::new(layout.progress, scale);
    let full = Insets::new(BarProgress::SHOWN, scale);
    let (vw, vh) = c.video.get();
    let ratio = if vw > 0 && vh > 0 {
        vw as f64 / vh as f64
    } else {
        client.right.max(1) as f64 / (client.bottom - before.height()).max(1) as f64
    };
    let mut base = old;
    base.top += before.top;
    base.bottom -= before.bottom;
    if layout.toggle {
        if let Some(saved) = c.restore.take() {
            base = saved;
        } else {
            c.restore.set(Some(base));
        }
    }
    let next = if c.restore.get().is_some() {
        fit(work, ratio, frame, after, full)
    } else {
        let (w, h) = layout
            .size
            .map(|(w, h)| ((w * scale).round() as i32, (h * scale).round() as i32))
            .unwrap_or_else(|| {
                let height = base.bottom - base.top - frame.1;
                let width = if layout.toggle {
                    (height as f64 * ratio).round() as i32
                } else {
                    base.right - base.left - frame.0
                };
                (width, height)
            });
        let width = w + frame.0;
        let height = h + frame.1;
        if width > work.right - work.left || height + full.height() > work.bottom - work.top {
            fit(work, ratio, frame, after, full)
        } else {
            let left = (base.left + (base.right - base.left - width) / 2)
                .clamp(work.left, work.right - width);
            let top = (base.top + (base.bottom - base.top - height) / 2)
                .clamp(work.top + full.top, work.bottom - height - full.bottom);
            RECT {
                left,
                top: top - after.top,
                right: left + width,
                bottom: top + height + after.bottom,
            }
        }
    };
    c.progress.set(layout.progress);
    if (old.left, old.top, old.right, old.bottom) != (next.left, next.top, next.right, next.bottom)
    {
        // SAFETY: no reference to the subclass data is used after dispatch.
        unsafe {
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                next.left,
                next.top,
                next.right - next.left,
                next.bottom - next.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}
fn constrain(
    r: &mut RECT,
    edge: u32,
    ratio: f64,
    frame: (i32, i32),
    minimum: f64,
    work: (i32, i32),
) {
    let dw = frame.0 as f64;
    let dh = frame.1 as f64;
    let proposed_w = r.right as f64 - r.left as f64 - dw;
    let proposed_h = r.bottom as f64 - r.top as f64 - dh;
    let height = match edge {
        WMSZ_LEFT | WMSZ_RIGHT => proposed_w / ratio,
        WMSZ_TOP | WMSZ_BOTTOM => proposed_h,
        // Project a corner drag onto the line w = ratio * h.
        _ => (ratio * proposed_w + proposed_h) / (1. + ratio * ratio),
    };
    let h = height
        .min((work.0 as f64 - dw) / ratio)
        .min(work.1 as f64 - dh)
        .max(minimum)
        .max(minimum / ratio);
    let w = (h * ratio + dw).round() as i32;
    let h = (h + dh).round() as i32;
    if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
        r.left = r.right.saturating_sub(w);
    } else {
        r.right = r.left.saturating_add(w);
    }
    if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
        r.top = r.bottom.saturating_sub(h);
    } else {
        r.bottom = r.top.saturating_add(h);
    }
}

unsafe extern "system" fn procedure(
    h: HWND,
    msg: u32,
    wp: usize,
    lp: isize,
    id: usize,
    ptr: usize,
) -> isize {
    // SAFETY: WM_SIZING supplies a writable RECT for this call. All other
    // messages are forwarded, preserving GPUI's normal window procedure.
    unsafe {
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(h, Some(procedure), id);
            let result = DefSubclassProc(h, msg, wp, lp);
            drop(Box::from_raw(ptr as *mut Chrome));
            return result;
        }
        let c = &*(ptr as *const Chrome);
        if msg == APPLY_FRAME {
            if let Some(layout) = c.pending.take()
                && !c.moving.get()
            {
                place(h, c, layout)
            }
            return 0;
        }
        if (msg == WM_SYSCOMMAND && wp as u32 & 0xfff0 == SC_MAXIMIZE)
            || (msg == WM_NCLBUTTONDBLCLK && wp == HTCAPTION as usize)
        {
            request_zoom(h, c);
            return 0;
        }
        if msg == WM_ENTERSIZEMOVE {
            c.moving.set(true);
            c.restore.set(None);
        }
        if msg == WM_EXITSIZEMOVE {
            c.moving.set(false);
        }
        if msg == WM_SIZING && lp != 0 && (1..=8).contains(&wp) {
            let video = (*(ptr as *const Chrome)).video.get();
            let mut outer = RECT::default();
            let mut client = RECT::default();
            if video.0 > 0
                && video.1 > 0
                && GetWindowRect(h, &mut outer) != 0
                && GetClientRect(h, &mut client) != 0
            {
                let extra = Insets::new(c.progress.get(), GetDpiForWindow(h) as f32 / 96.).height();
                let frame = (
                    outer.right - outer.left - client.right,
                    outer.bottom - outer.top - client.bottom + extra,
                );
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let work =
                    if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info)
                        != 0
                    {
                        (
                            info.rcWork.right - info.rcWork.left,
                            info.rcWork.bottom - info.rcWork.top,
                        )
                    } else {
                        (32768, 32768)
                    };
                let minimum = 160. * GetDpiForWindow(h).max(96) as f64 / 96.;
                constrain(
                    &mut *(lp as *mut RECT),
                    wp as u32,
                    video.0 as f64 / video.1 as f64,
                    frame,
                    minimum,
                    work,
                );
                return 1;
            }
        }
        DefSubclassProc(h, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a Windows desktop and D3D11"]
    fn hidden_projection_chrome_preserves_client_area() {
        struct Probe(Projection, cast::Request);
        impl Render for Probe {
            fn render(&mut self, w: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let _ = &self.1;
                self.0.message(w.is_window_hovered())
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        application()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                let bounds = Bounds::centered(None, size(px(400.), px(300.)), cx);
                let pending = cx.open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        titlebar: Some(gpui::TitlebarOptions {
                            appears_transparent: true,
                            ..Default::default()
                        }),
                        show: false,
                        focus: false,
                        ..Default::default()
                    },
                    |window, cx| {
                        attach(window, None);
                        let (viewer, request) = cast::display(1, 0);
                        let owner = Window::window_handle(window);
                        cx.new(|cx| {
                            Probe(
                                Projection {
                                    owner,
                                    peer: "Test".into(),
                                    pending_navigation: None,
                                    phone: "Test".into(),
                                    app: false,
                                    bars: Default::default(),
                                    auto_hide: Default::default(),
                                    focus: cx.focus_handle(),
                                    epoch: 0,
                                    decoded: (0, 0),
                                    viewer,
                                    image: None,
                                    finished: None,
                                    video: (400, 300),
                                    pressed: None,
                                    wheel: 0.,
                                    fit_pending: false,
                                },
                                request,
                            )
                        })
                    },
                );
                cx.spawn(async move |cx| {
                    if let Ok(handle) = pending.await {
                        let mut sizes = Vec::new();
                        for (top, bottom, toggle) in [
                            (0., 0., false),
                            (0.25, 0., false),
                            (0., 0.5, false),
                            (1., 1., false),
                            (1., 1., true),
                            (0.5, 0., false),
                            (0., 0., false),
                            (0., 1., false),
                            (1., 0., true),
                            (0., 0., false),
                        ] {
                            let progress = BarProgress { top, bottom };
                            let first = sizes.is_empty();
                            handle
                                .update(cx, |_, w, _| {
                                    update(w, (400, 300), progress, first.then_some((400., 300.)));
                                    if toggle {
                                        toggle_zoom(w);
                                    }
                                })
                                .unwrap();
                            // Pump the actual HWND message queue, including the GPUI
                            // WM_SIZE handler, before measuring the resulting viewport.
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(64))
                                .await;
                            sizes.push(
                                handle
                                    .update(cx, |_, w, _| {
                                        let mut rect = RECT::default();
                                        // SAFETY: the test HWND remains valid during update.
                                        unsafe {
                                            GetClientRect(hwnd(w).unwrap(), &mut rect);
                                        }
                                        let scale = w.scale_factor();
                                        let bars = Insets::new(progress, scale).height();
                                        let view = viewport(w);
                                        (
                                            rect.right,
                                            rect.bottom - bars,
                                            zoomed(w),
                                            (view.0 * scale).round() as i32,
                                            (view.1 * scale).round() as i32 - bars,
                                        )
                                    })
                                    .unwrap(),
                            );
                        }
                        handle.update(cx, |_, w, _| toggle_zoom(w)).unwrap();
                        cx.background_executor()
                            .timer(Duration::from_millis(64))
                            .await;
                        handle
                            .update(cx, |probe, w, cx| {
                                let h = hwnd(w).unwrap();
                                // Reproduce a shell resize during a drag from the maximized window.
                                unsafe {
                                    SendMessageW(h, WM_ENTERSIZEMOVE, 0, 0);
                                    let mut r = RECT::default();
                                    assert_ne!(GetWindowRect(h, &mut r), 0);
                                    SetWindowPos(
                                        h,
                                        std::ptr::null_mut(),
                                        0,
                                        0,
                                        r.right - r.left,
                                        r.bottom - r.top + 120,
                                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                                    );
                                    SendMessageW(h, WM_EXITSIZEMOVE, 0, 0);
                                }
                                assert!(!zoomed(w));
                                probe.0.bars.insets = insets(w);
                                probe.0.fit_video(w, cx, false, BarProgress::default());
                            })
                            .unwrap();
                        cx.background_executor()
                            .timer(Duration::from_millis(64))
                            .await;
                        let restored = handle
                            .update(cx, |_, w, _| {
                                let (width, height) = viewport(w);
                                (width * 3. - height * 4.).abs()
                            })
                            .unwrap();
                        let _ = tx.send((sizes, restored));
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        let (sizes, restored) = rx.recv().unwrap();
        for (i, &(w, h, zoom, vw, vh)) in sizes.iter().enumerate() {
            assert_eq!(zoom, (4..8).contains(&i), "{sizes:?}");
            assert_eq!((w, h), (vw, vh), "{sizes:?}");
            assert!((w * 3 - h * 4).abs() <= 4, "{sizes:?}");
            assert_eq!(sizes[i], sizes[if zoom { 4 } else { 0 }], "{sizes:?}");
        }
        assert!(sizes[4].0 >= sizes[0].0);
        assert!(restored <= 4., "client aspect after drag: {restored}");
    }
    #[test]
    fn zoom_fits_visible_monitor_at_all_animation_steps() {
        let work = RECT {
            left: -1920,
            top: 40,
            right: 0,
            bottom: 1080,
        };
        for ratio in [9. / 20., 4. / 3., 16. / 9.] {
            for scale in [1., 1.25, 1.5, 2.] {
                let full = Insets::new(BarProgress::SHOWN, scale);
                let mut content = None;
                for step in 0..=16 {
                    let bars = Insets::new(
                        BarProgress {
                            top: step as f32 / 16.,
                            bottom: (16 - step) as f32 / 16.,
                        },
                        scale,
                    );
                    let r = fit(work, ratio, (4, 4), bars, full);
                    assert!(
                        r.left >= work.left
                            && r.top >= work.top
                            && r.right <= work.right
                            && r.bottom <= work.bottom
                    );
                    let size = (r.left, r.top + bars.top, r.right, r.bottom - bars.bottom);
                    assert_eq!(*content.get_or_insert(size), size);
                    assert!(
                        ((size.2 - size.0 - 4) as f64 - ratio * (size.3 - size.1 - 4) as f64).abs()
                            < 1.1
                    );
                }
            }
        }
    }
    #[test]
    fn every_resize_edge_preserves_client_aspect_and_opposite_corner() {
        for ratio in [0.45, 2.22222, 4. / 3., 16. / 9.] {
            for edge in 1..=8 {
                let mut r = RECT {
                    left: 87,
                    right: 478,
                    top: 61,
                    bottom: 1238,
                };
                constrain(&mut r, edge, ratio, (4, 47), 240., (1920, 1200));
                let w = (r.right - r.left - 4) as f64;
                let h = (r.bottom - r.top - 47) as f64;
                assert!((w - ratio * h).abs() <= 1.7 && w >= 240. && h >= 240.);
                if matches!(edge, 1 | 4 | 7) {
                    assert_eq!(r.right, 478)
                } else {
                    assert_eq!(r.left, 87)
                }
                if matches!(edge, 3..=5) {
                    assert_eq!(r.bottom, 1238)
                } else {
                    assert_eq!(r.top, 61)
                }
            }
        }
    }
    #[test]
    fn projection_icon_is_loadable() {
        let bytes = include_bytes!("../../assets/mi/mirror.png");
        let i = icon(bytes, 32);
        assert!(!i.is_null());
        unsafe {
            DestroyIcon(i);
        }
    }
}
