//! Cached tiles are visual only. Only the current phone can supply a launch revision.
mod chrome;
mod surface;
pub(super) use surface::animation as searching_animation;
const TOP: f32 = 40.;
const BOTTOM: f32 = 46.;
const REVEAL_EDGE: f32 = 12.;
use super::*;
use gpui::{RenderImage, img};
use hc_mirror::desktop::Dock;
use hc_runtime::cast;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Desktop {
    native_peer: Option<String>,
    main_display: Option<gpui::WindowHandle<Projection>>,
    opening_display: bool,
    generation: u64,
    dock: Option<Dock>,
    // The phone may explicitly report an empty live list. Hide old shortcuts
    // during that session, but keep its last usable snapshot for offline display.
    live_empty: bool,
    icons: Vec<Option<Arc<RenderImage>>>,
    next_read: Option<Instant>,
    focused: bool,
    edge: u32,
}
impl Desktop {
    #[cfg(feature = "local-check")]
    pub(super) fn exercise_offline_dock(&mut self) {
        use hc_mirror::desktop::{Badge, Entry};
        let mut entries = vec![Entry {
            name: "妙享桌面".into(),
            icon: None,
            enabled: true,
        }];
        for (name, data) in [
            (
                "相册",
                include_bytes!("../assets/mi/photos-88.png").as_slice(),
            ),
            (
                "笔记",
                include_bytes!("../assets/mi/notes-88.png").as_slice(),
            ),
            (
                "查找设备",
                include_bytes!("../assets/mi/find-88.png").as_slice(),
            ),
            (
                "助手",
                include_bytes!("../assets/mi/assistant-80.png").as_slice(),
            ),
        ] {
            let mut image = image::load_from_memory(data).unwrap().into_rgba8();
            for pixel in image.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            entries.push(Entry {
                name: name.into(),
                enabled: true,
                icon: Some(Badge {
                    edge: image.width(),
                    bgra: image.into_raw(),
                }),
            });
        }
        assert!(self.update_recent(
            Dock {
                phone: "Xiaomi 14".into(),
                entries
            },
            0
        ));
        self.edge = 0;
        assert_eq!(self.entries().len(), 5);
        assert_eq!(self.generation, 0);
    }

    pub fn phone(&self) -> Option<&str> {
        self.dock.as_ref().map(|d| d.phone.as_str())
    }
    pub(super) fn cached_peer(&self) -> Option<&str> {
        self.phone()?;
        self.native_peer.as_deref()
    }

    fn offline(&mut self) -> bool {
        let changed = self.generation != 0 || self.live_empty;
        self.generation = 0;
        self.live_empty = false;
        self.focused = false;
        self.next_read = None;
        changed
    }
    fn entries(&self) -> &[hc_mirror::desktop::Entry] {
        let entries = self.dock.as_ref().map_or(&[][..], |d| d.entries.as_slice());
        if self.live_empty {
            &entries[..entries.len().min(1)]
        } else {
            entries
        }
    }

    fn update_recent(&mut self, view: Dock, revision: u64) -> bool {
        if revision == 0 {
            // A slow disk read must not overwrite a newer live response.
            if self.generation != 0 || self.dock.as_ref().is_some_and(|d| d.entries.len() > 1) {
                return false;
            }
        } else {
            self.live_empty = view.entries.len() <= 1;
            self.generation = if self.live_empty { 0 } else { revision };
            if self.live_empty && self.dock.is_some() {
                return false;
            }
        }
        if self.dock.as_ref() == Some(&view) {
            return false;
        }
        self.dock = Some(view);
        true
    }

    fn release_icons(&mut self, window: &mut Window) {
        for icon in self.icons.drain(..).flatten() {
            let _ = window.drop_image(icon);
        }
        self.edge = 0;
    }
    pub(super) fn prepare_icons(&mut self, compact: bool, window: &mut Window) {
        let edge = (window.scale_factor() * if compact { 42. } else { 48. })
            .round()
            .clamp(32., 192.) as u32;
        if self.edge == edge {
            return;
        }
        self.release_icons(window);
        self.edge = edge;
        if let Some(dock) = &self.dock {
            self.icons = dock
                .entries
                .iter()
                .map(|e| app_badge(e.icon.as_ref()?, edge))
                .collect();
            if self.generation == 0
                && self.native_peer.is_some()
                && self.icons.len() > 1
                && self.icons[1..].iter().all(Option::is_some)
                && std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1")
            {
                println!("hc_lan recent_preview_icons_ready");
            }
        }
    }
    pub(super) fn reset(&mut self, window: &mut Window) {
        self.release_icons(window);
        *self = Self::default();
    }
}
impl HyperConnectApp {
    pub(super) fn accept_recent(
        &mut self,
        device: &str,
        dock: Option<hc_runtime::RecentDock>,
        window: &mut Window,
    ) {
        if !self.state.login.signed_in() {
            return;
        }
        let Some(hc_runtime::RecentDock(view, revision)) = dock else {
            if self.desktop.native_peer.as_deref() == Some(device) {
                self.desktop.next_read = Some(Instant::now() + Duration::from_secs(5));
            }
            return;
        };
        if revision == 0 {
            if self.desktop.generation != 0
                || self
                    .desktop
                    .native_peer
                    .as_deref()
                    .is_some_and(|id| id != device)
                || self.state.lan.as_ref().is_some_and(|(id, _)| id != device)
            {
                return;
            }
            self.desktop.native_peer = Some(device.to_owned());
        } else if !matches!(&self.state.lan,Some((id,hc_runtime::LanState::Connected)) if id==device)
            || self.desktop.native_peer.as_deref() != Some(device)
        {
            return;
        }
        if self.desktop.update_recent(view, revision) {
            self.desktop.release_icons(window);
        }
    }
    pub(super) fn poll_desktop(&mut self, window: &mut Window) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if !self.state.login.signed_in() {
            if self.desktop.native_peer.is_some() {
                self.desktop.reset(window);
                return true;
            }
            return false;
        }
        if let Some((id, status)) = &self.state.lan {
            if self
                .desktop
                .native_peer
                .as_ref()
                .is_some_and(|old| old != id)
            {
                self.desktop.reset(window);
                changed = true;
            }
            // Retain only the display cache for this phone. A stale revision
            // must never launch an app during a subsequent connection.
            if *status == hc_runtime::LanState::Connected {
                if self.desktop.native_peer.is_none() {
                    self.desktop.native_peer = Some(id.clone());
                    changed = true;
                }
                let focused = self.state.page == NavPage::Interconnect
                    && window.is_visible()
                    && window.is_window_active();
                if ((focused && !self.desktop.focused)
                    || self.desktop.next_read.is_none_or(|at| at <= now))
                    && self.backend.send(AppCommand::ReadRecentApps(id.clone()))
                {
                    self.desktop.next_read =
                        Some(now + Duration::from_secs(if focused { 10 } else { 30 }));
                }
                self.desktop.focused = focused;
            } else {
                changed |= self.desktop.offline();
            }
        } else {
            changed |= self.desktop.offline();
        }
        changed
    }
    pub(super) fn open_desktop_entry(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.page != NavPage::Interconnect {
            return;
        }
        self.open_projection(index, None, None, window, cx);
    }
    // A verified phone may open the same projection from another page or
    // from the tray. Never use the cached dock as proof of connectivity.
    pub(super) fn accept_phone_projection(
        &mut self,
        peer: &str,
        received: Instant,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if received.elapsed() < cast::PHONE_REQUEST_TTL
            && matches!(&self.state.lan,Some((id,hc_runtime::LanState::Connected)) if id==peer)
        {
            self.open_projection(0, None, Some(received), window, cx);
        }
    }
    fn open_projection(
        &mut self,
        index: usize,
        navigation: Option<cast::Navigation>,
        phone_request: Option<Instant>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, hc_runtime::LanState::Connected)) = &self.state.lan else {
            self.state.show_devices = true;
            cx.notify();
            return;
        };
        if self.desktop.native_peer.as_ref() != Some(id) || !self.state.login.signed_in() {
            return;
        }
        if index > 0 && self.desktop.generation == 0 {
            self.desktop.next_read = None;
            return;
        }
        if index == 0
            && let Some(handle) = self.desktop.main_display
            && handle
                .update(cx, |projection, window, cx| {
                    if projection.finished.is_some() || projection.peer != *id {
                        return false;
                    }
                    window.activate_window();
                    if let Some(key) = navigation {
                        projection.queue_navigation(key);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false)
        {
            return;
        }
        if index == 0 && std::mem::replace(&mut self.desktop.opening_display, true) {
            return;
        }
        let (viewer, request) = match phone_request {
            Some(received) => cast::phone_display(received),
            None => cast::display(self.desktop.generation, index),
        };
        let entry = self
            .desktop
            .dock
            .as_ref()
            .and_then(|dock| dock.entries.get(index));
        let icon = entry.and_then(|e| e.icon.clone());
        let title = entry
            .map(|e| e.name.clone())
            .unwrap_or_else(|| "妙享桌面".to_owned());
        let owner = Window::window_handle(window);
        let phone = self
            .phone_model(self.desktop.phone())
            .map(|model| self.phone_art.name(&model).to_owned())
            .or_else(|| self.desktop.phone().map(str::to_owned))
            .unwrap_or_else(|| "手机".into());
        let limit = work_area(window, cx);
        let app = index != 0;
        let initial = if app { 1.5 } else { 9. / 20. };
        let (w, h) = dimensions(initial, (0., if app { 686. } else { 754. }), false, limit);
        let bounds = Bounds::centered(window.display(cx).map(|d| d.id()), size(px(w), px(h)), cx);
        let auto_hide = self.mirror_auto_hide.clone();
        let peer = id.clone();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(160.), px(160.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(title.clone().into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title(&title);
                chrome::attach(window, icon.as_ref());
                cx.new(|cx| {
                    cx.on_release(|this: &mut Projection, cx| {
                        if let Some(previous) = this.image.take() {
                            cx.drop_image(previous, None);
                        }
                    })
                    .detach();
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    Projection {
                        owner,
                        peer,
                        pending_navigation: navigation,
                        phone,
                        app,
                        bars: BarMotion::new(auto_hide.get()),
                        auto_hide,
                        focus,
                        epoch: 0,
                        decoded: (0, 0),
                        viewer,
                        image: None,
                        finished: None,
                        video: (0, 0),
                        pressed: None,
                        wheel: 0.,
                        fit_pending: true,
                    }
                })
            },
        );
        let id = id.clone();
        cx.spawn(async move |this,cx|{
            let result=opened.await;
            let _=this.update(cx,|this,cx|{
                if !app { this.desktop.opening_display = false; }
                if let Ok(handle) = result {
                    if this.state.login.signed_in()
                        && phone_request.is_none_or(|t| t.elapsed()<cast::PHONE_REQUEST_TTL)
                        && matches!(&this.state.lan,Some((current,hc_runtime::LanState::Connected)) if current==&id){
                        if !app {
                            this.desktop.main_display = Some(handle);
                        }
                        if !this.backend.send(AppCommand::Cast(id,request)) {
                            let _=handle.update(cx,|_, window, _|window.remove_window());
                            this.toast.show("无法启动妙享桌面，请稍后重试。");
                            cx.notify();
                        }
                    }else{
                        let _=handle.update(cx,|_, window, _|window.remove_window());
                    }
                }else{
                    this.toast.show("无法打开妙享桌面窗口。");
                    cx.notify();
                }
            });
        }).detach();
    }
    pub(super) fn render_desktop(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let connected = matches!(&self.state.lan,Some((id,hc_runtime::LanState::Connected)) if Some(id)==self.desktop.native_peer.as_ref());
        let note = "打开设备屏幕或最近使用的应用";
        let compact = layout.compact_main;
        let size = if compact { 42. } else { 48. };
        let rendered = self.desktop.generation;
        let entries = self.desktop.entries();
        // Full-device projection is available independently of the recent-apps response.
        let count = entries.len().max(1);
        div()
            .w_full()
            .max_w(px(520.))
            .opacity(if connected { 1. } else { 0.5 })
            .min_h(px(if compact { 148. } else { 161. }))
            .flex_shrink_0()
            .rounded(px(20.))
            .bg(rgba(if p.is_dark { 0xffffff14 } else { 0xfffffff2 }))
            .flex()
            .flex_col()
            .child(
                div().px(px(16.)).pt(px(13.)).flex().items_center().child(
                    div()
                        .text_size(px(14.))
                        .line_height(px(19.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text_primary))
                        .child("妙享桌面"),
                ),
            )
            .child(
                div()
                    .px(px(16.))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(rgb(p.text_secondary))
                    .child(note),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .justify_between()
                    .px(px(if compact { 12. } else { 32. }))
                    .pt(px(if compact { 12. } else { 14. }))
                    .pb(px(12.))
                    .children((0..count).map(|index| {
                        let entry = entries.get(index);
                        let label = entry
                            .map(|e| e.name.clone())
                            .unwrap_or_else(|| "妙享桌面".into());
                        let available = entry.is_none_or(|e| e.enabled);
                        let icon_radius = px(size / 4.);
                        let icon = if index == 0 {
                            desktop_icon(size, self.desktop.edge)
                        } else if let Some(Some(icon)) = self.desktop.icons.get(index) {
                            div()
                                .size(px(size))
                                .rounded(icon_radius)
                                .overflow_hidden()
                                .child(img(icon.clone()).size_full())
                                .into_any_element()
                        } else {
                            div()
                                .size(px(size))
                                .rounded(icon_radius)
                                .bg(rgb(p.accent_soft))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(rgb(p.accent_text))
                                .text_size(px(20.))
                                .child(label.chars().take(1).collect::<String>())
                                .into_any_element()
                        };
                        let id = ("desktop-item", index);
                        let group = format!("desktop-hover-{index}");
                        let enabled = connected && (index == 0 || rendered != 0) && available;
                        let button = if !connected || index > 0 && rendered == 0 {
                            div().id(id).opacity(if connected { 1. } else { 0.6 })
                        } else if available {
                            control(id, p).group(group.clone()).on_click(cx.listener(
                                move |app, _, window, cx| {
                                    if rendered == app.desktop.generation {
                                        app.open_desktop_entry(index, window, cx)
                                    }
                                },
                            ))
                        } else {
                            div().id(id).opacity(0.5)
                        };
                        button
                            .w(px(64.))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.))
                            .aria_label(label.clone())
                            .child(div().relative().size(px(size)).child(icon).child(
                                div().absolute().inset_0().rounded(icon_radius).when(
                                    enabled,
                                    |el| {
                                        el.group_hover(group.clone(), move |s| {
                                            s.bg(rgba(if p.is_dark {
                                                0xffffff26
                                            } else {
                                                0x00000015
                                            }))
                                        })
                                    },
                                ),
                            ))
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .truncate()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .text_color(rgb(p.text_primary))
                                    .when(enabled, |el| {
                                        el.group_hover(group, move |s| {
                                            s.text_color(rgb(p.accent_text))
                                        })
                                    })
                                    .child(label),
                            )
                    })),
            )
    }
}

struct Projection {
    owner: gpui::AnyWindowHandle,
    peer: String,
    pending_navigation: Option<cast::Navigation>,
    phone: String,
    app: bool,
    bars: BarMotion,
    auto_hide: std::rc::Rc<std::cell::Cell<bool>>,
    focus: gpui::FocusHandle,
    epoch: u64,
    decoded: (u32, u32),
    viewer: cast::Viewer,
    image: Option<Arc<RenderImage>>,
    finished: Option<&'static str>,
    video: (u32, u32),
    pressed: Option<(gpui::MouseButton, (f32, f32))>,
    wheel: f32,
    fit_pending: bool,
}

fn viewport(window: &Window) -> (f32, f32) {
    let s = window.viewport_size();
    (s.width.into(), s.height.into())
}
fn work_area(window: &Window, cx: &App) -> (f32, f32) {
    window
        .display(cx)
        .map(|d| {
            let s = d.visible_bounds().size;
            (
                (f32::from(s.width) - 16.).max(160.),
                (f32::from(s.height) - TOP - BOTTOM - 20.).max(160.),
            )
        })
        .unwrap_or((1280., 754.))
}
#[derive(Clone, Copy, Default)]
struct BarProgress {
    top: f32,
    bottom: f32,
}
impl BarProgress {
    const SHOWN: Self = Self {
        top: 1.,
        bottom: 1.,
    };
}

#[derive(Default)]
struct BarMotion {
    progress: BarProgress,
    last: Option<Instant>,
    insets: (f32, f32),
}
impl BarMotion {
    fn new(auto_hide: bool) -> Self {
        Self {
            progress: if auto_hide {
                BarProgress::default()
            } else {
                BarProgress::SHOWN
            },
            ..Default::default()
        }
    }
    fn step(&mut self, (top, bottom): (bool, bool), now: Instant) -> BarProgress {
        let dt = self
            .last
            .replace(now)
            .map_or(0., |t| now.saturating_duration_since(t).as_secs_f32())
            .min(0.05);
        let step = |t: &mut f32, visible| {
            *t = (*t + if visible { dt / 0.18 } else { -dt / 0.16 }).clamp(0., 1.);
            *t * *t * (3. - 2. * *t)
        };
        BarProgress {
            top: step(&mut self.progress.top, top),
            bottom: step(&mut self.progress.bottom, bottom),
        }
    }
    fn hovered(&self, (w, h): (f32, f32), (x, y): (f32, f32)) -> (bool, bool) {
        if !(0. ..w).contains(&x) || !(0. ..h).contains(&y) {
            return (false, false);
        }
        // Native chrome grows outwards, so the original trigger strip remains
        // under the pointer while its bar slides into view.
        (
            y < self.insets.0 + REVEAL_EDGE,
            h - y <= self.insets.1 + REVEAL_EDGE,
        )
    }
    fn content(&self, (w, h): (f32, f32)) -> (f32, f32) {
        (w, (h - self.insets.0 - self.insets.1).max(0.))
    }
}
// The active app owns its canvas. Real dimensions may describe the *phone*
// behind a separate app screen, so never impose them on a different stream.
fn content_extent(app: bool, report: cast::DisplayStatus, decoded: (u32, u32)) -> (u32, u32) {
    let valid = |(w, h): (u32, u32)| w >= 64 && h >= 64 && w <= h * 5 && h <= w * 5;
    let requested = if valid(report.extent) {
        report.extent
    } else {
        report.real
    };
    if !valid(decoded) {
        return if valid(requested) { requested } else { (0, 0) };
    }
    if app && valid(requested) {
        let (w, h) = requested;
        let (dw, dh) = decoded;
        if (w * dh).abs_diff(h * dw) <= (w * dh) / 50 {
            return requested;
        }
    }
    decoded
}
fn dimensions(ratio: f32, viewport: (f32, f32), by_width: bool, limit: (f32, f32)) -> (f32, f32) {
    let h = if by_width {
        viewport.0 / ratio
    } else {
        viewport.1
    };
    let h = h
        .max(160.)
        .max(160. / ratio)
        .min(limit.0 / ratio)
        .min(limit.1);
    (h * ratio, h)
}
impl Projection {
    fn queue_navigation(&mut self, key: cast::Navigation) {
        if self.viewer.status().locked || self.finished.is_some() {
            return;
        }
        if self.image.is_some() {
            self.viewer.navigate(key);
        } else {
            self.pending_navigation = Some(key);
        }
    }
    fn navigate(&mut self, key: cast::Navigation, cx: &mut Context<Self>) {
        if self.viewer.status().locked || self.finished.is_some() || self.image.is_none() {
            return;
        }
        self.release(None);
        if !self.app || key == cast::Navigation::Back {
            self.viewer.navigate(key);
            return;
        }
        // The virtual app display supports Back only. Home and Recents
        // belong to display zero. Keep the app running in its own window.
        if let Some(owner) = self.owner.downcast::<HyperConnectApp>() {
            let _ = owner.update(cx, |app, window, cx| {
                if matches!(&app.state.lan, Some((id, hc_runtime::LanState::Connected)) if id == &self.peer) {
                    app.open_projection(0, Some(key), None, window, cx);
                }
            });
        }
    }
    fn position(&self, p: gpui::Point<gpui::Pixels>, window: &Window) -> Option<(f32, f32)> {
        let (x, y) = hc_mirror::map_touch(
            self.bars.content(viewport(window)),
            self.video,
            hc_mirror::Rotation::R0,
            (p.x.into(), f32::from(p.y) - self.bars.insets.0),
        )?;
        Some((
            x as f32 / self.video.0 as f32,
            y as f32 / self.video.1 as f32,
        ))
    }
    fn release(&mut self, pos: Option<(f32, f32)>) {
        if let Some((_, last)) = self.pressed.take() {
            self.viewer.lift(pos.unwrap_or(last));
        }
    }
    fn fit_video(&mut self, window: &Window, cx: &App, changed: bool, progress: BarProgress) {
        let (w, h) = self.bars.content(viewport(window));
        if chrome::moving(window) {
            self.fit_pending |= changed;
            return;
        }
        if w <= 0. || h <= 0. || window.is_fullscreen() {
            self.fit_pending = true;
            return;
        }
        let refit = std::mem::take(&mut self.fit_pending) || changed;
        let (width, height) = self.video;
        let ratio = width as f32 / height.max(1) as f32;
        let off_aspect = (w - h * ratio).abs() > (2. * ratio.max(1.)) / window.scale_factor();
        let target = ((refit || off_aspect) && width > 0 && height > 0).then(|| {
            let limit = work_area(window, cx);
            let height = if !changed {
                h.min(w / ratio)
            } else if ratio > 1. {
                (limit.0 * 0.8 / ratio).min(limit.1 * 0.95).min(720.)
            } else {
                754.
            };
            dimensions(ratio, (w, height), false, limit)
        });
        chrome::update(window, self.video, progress, target);
    }
}
impl Render for Projection {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.finished.is_none() {
            self.finished = self.viewer.finished();
        }
        let state = self.viewer.status();
        if self.finished.is_none() {
            window.request_animation_frame();
        }
        if self.finished.is_some() || state.locked || self.epoch != state.epoch {
            self.pending_navigation = None;
            self.epoch = state.epoch;
            self.release(None);
            self.wheel = 0.;
            self.viewer.take();
            if let Some(old) = self.image.take() {
                let _ = window.drop_image(old);
            }
        } else if let Some(frame) = self.viewer.take()
            && let Some(pixels) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra)
        {
            self.decoded = (frame.width, frame.height);
            if let Some(key) = self.pending_navigation.take() {
                self.viewer.navigate(key);
            }
            let next = Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                pixels
            )]));
            if let Some(old) = self.image.replace(next) {
                let _ = window.drop_image(old);
            } else if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
                println!("hc_lan cast_presented");
            }
        }
        let extent = content_extent(self.app, state, self.decoded);
        let changed = extent != self.video;
        if changed && std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
            let stage = match extent {
                (w, h) if w < h => "view_portrait",
                (w, h) if w > 0 && (w * 3).abs_diff(h * 4) <= 16 => "view_four_three",
                (w, h) if w > 0 && (w * 9).abs_diff(h * 16) <= 48 => "view_sixteen_nine",
                (w, h) if w > 0 && (w * 2).abs_diff(h * 3) <= 12 => "view_three_two",
                _ => "view_other_aspect",
            };
            println!("hc_lan {stage}");
        }
        if changed || !window.is_window_active() {
            self.release(None);
        }
        self.video = extent;
        let live = self.image.is_some();
        self.bars.insets = chrome::insets(window);
        let always = !self.auto_hide.get() || self.finished.is_some();
        let (at_top, at_bottom) = if chrome::moving(window) {
            (self.bars.insets.0 > 0., self.bars.insets.1 > 0.)
        } else if window.is_window_hovered() && self.pressed.is_none() {
            let point = window.mouse_position();
            self.bars
                .hovered(viewport(window), (point.x.into(), point.y.into()))
        } else {
            (false, false)
        };
        let targets = (always || at_top, live && (always || at_bottom));
        let progress = self.bars.step(targets, Instant::now());
        if (progress.top != if targets.0 { 1. } else { 0. })
            || (progress.bottom != if targets.1 { 1. } else { 0. })
        {
            window.request_animation_frame();
        }
        self.fit_video(
            window,
            cx,
            changed,
            if live {
                progress
            } else {
                BarProgress::default()
            },
        );
        let root = div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, window, cx| {
                let k = &event.keystroke;
                if k.key == "escape" && chrome::zoomed(window) {
                    chrome::toggle_zoom(window);
                    cx.stop_propagation();
                    return;
                }
                if !k.modifiers.alt
                    || k.modifiers.control
                    || k.modifiers.shift
                    || k.modifiers.platform
                    || app.image.is_none()
                {
                    return;
                }
                let key = match k.key.as_str() {
                    "r" => cast::Navigation::Recents,
                    "h" => cast::Navigation::Home,
                    "b" => cast::Navigation::Back,
                    _ => return,
                };
                app.navigate(key, cx);
                cx.stop_propagation();
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0xf8f8f8));
        if let Some(image) = self.image.clone() {
            let mut area = div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .bg(rgb(0x101114));
            for button in [gpui::MouseButton::Left, gpui::MouseButton::Right] {
                area = area
                    .on_mouse_down(
                        button,
                        cx.listener(move |app, e: &gpui::MouseDownEvent, window, _| {
                            if let Some(pos) = app.position(e.position, window)
                                && app.viewer.press(pos, button == gpui::MouseButton::Right)
                            {
                                app.pressed = Some((button, pos));
                            }
                        }),
                    )
                    .on_mouse_up(
                        button,
                        cx.listener(move |app, e: &gpui::MouseUpEvent, window, _| {
                            if app.pressed.is_some_and(|(b, _)| b == button) {
                                app.release(app.position(e.position, window));
                            }
                        }),
                    )
                    .on_mouse_up_out(
                        button,
                        cx.listener(move |app, _, _, _| {
                            if app.pressed.is_some_and(|(b, _)| b == button) {
                                app.release(None)
                            }
                        }),
                    );
            }
            let area = area
                .on_mouse_move(cx.listener(|app, e: &gpui::MouseMoveEvent, window, _| {
                    let Some((button, last)) = app.pressed else {
                        return;
                    };
                    if e.pressed_button != Some(button) {
                        app.release(None);
                        return;
                    }
                    if let Some(pos) = app.position(e.position, window)
                        && pos != last
                    {
                        app.viewer.motion(pos);
                        app.pressed = Some((button, pos));
                    }
                }))
                .on_scroll(cx.listener(|app, e: &gpui::ScrollEvent, window, _| {
                    if let Some(pos) = app.position(e.position, window) {
                        app.wheel += f32::from(e.delta.pixel_delta(px(26.)).y);
                        if app.wheel.abs() >= 16. {
                            app.viewer.wheel(pos, app.wheel > 0.);
                            app.wheel = 0.;
                        }
                    }
                }))
                .child(
                    img(image)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                );
            let (top, bottom) = self.bars.insets;
            root.when(top > 0., |r| {
                r.child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(top))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .w_full()
                                .child(self.title_bar(window, cx)),
                        ),
                )
            })
            .child(area)
            .when(bottom > 0., |r| {
                r.child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(bottom))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(div().absolute().top_0().w_full().child(self.navigation(cx))),
                )
            })
        } else {
            root.child(self.message(state.locked))
                .when(progress.top > 0., |r| {
                    r.child(
                        div()
                            .absolute()
                            .top(px((progress.top - 1.) * TOP))
                            .left_0()
                            .w_full()
                            .child(self.title_bar(window, cx)),
                    )
                })
        }
    }
}
#[test]
fn pinned_controls_start_fully_visible() {
    let mut motion = BarMotion::new(false);
    let now = Instant::now();
    let bars = motion.step((true, true), now);
    assert_eq!((bars.top, bars.bottom), (1., 1.));
}
#[test]
fn toolbar_animation_can_reverse_and_does_not_resize_video() {
    let mut motion = BarMotion::new(true);
    let base = Instant::now();
    assert_eq!(motion.step((true, false), base).top, 0.);
    let a = motion.step((true, false), base + Duration::from_millis(40));
    let b = motion.step((true, false), base + Duration::from_millis(80));
    let c = motion.step((false, true), base + Duration::from_millis(100));
    assert!(a.top > 0. && a.top < b.top && b.top < 1. && c.top < b.top && c.top > a.top);
    assert_eq!(b.bottom, 0.);
    assert!(c.bottom > 0.);
    motion.insets = (TOP, BOTTOM);
    assert_eq!(motion.content((400., 886.)), (400., 800.));
}
#[test]
fn projection_chrome_reveals_only_at_its_own_edge() {
    let mut motion = BarMotion::new(true);
    assert_eq!(motion.hovered((400., 800.), (200., 5.)), (true, false));
    assert_eq!(motion.hovered((400., 800.), (200., 400.)), (false, false));
    assert_eq!(motion.hovered((400., 800.), (200., 795.)), (false, true));
    motion.insets = (TOP, 0.);
    assert_eq!(motion.hovered((400., 840.), (200., 45.)), (true, false));
    assert_eq!(motion.hovered((400., 840.), (-1., 8.)), (false, false));
}
#[test]
fn offline_shortcuts_are_display_only_and_survive_empty_live_lists() {
    use hc_mirror::desktop::Entry;
    let dock = |names: &[&str]| Dock {
        phone: "Test".into(),
        entries: names
            .iter()
            .map(|&name| Entry {
                name: name.into(),
                enabled: true,
                icon: None,
            })
            .collect(),
    };
    let mut state = Desktop::default();
    let previous = dock(&["desktop", "app1", "app2", "app3", "app4"]);
    assert!(state.update_recent(previous.clone(), 0));
    assert_eq!(state.entries().len(), 5);
    assert_eq!(state.generation, 0);
    assert!(state.update_recent(dock(&["desktop", "new"]), 11));
    assert!(!state.update_recent(previous.clone(), 0));
    assert_eq!(state.entries()[1].name, "new");
    assert_eq!(state.generation, 11);
    assert!(!state.update_recent(dock(&["desktop"]), 12));
    assert_eq!(state.entries().len(), 1);
    assert_eq!(state.generation, 0);
    assert!(state.offline());
    assert_eq!(state.entries()[1].name, "new");
    assert!(!state.update_recent(previous, 0));
    assert!(!state.update_recent(dock(&["desktop", "new"]), 13));
    assert_eq!(state.generation, 13);
    assert!(state.offline());
    assert_eq!(state.generation, 0);
    assert_eq!(state.entries().len(), 2);
}
#[test]
fn independent_display_tracks_phone_negotiation_and_rotation() {
    for size in [(1080, 2400), (1440, 1080), (1920, 1080), (1080, 1920)] {
        let state = cast::DisplayStatus {
            extent: size,
            real: (1080, 2400),
            ..Default::default()
        };
        assert_eq!(content_extent(true, state, (0, 0)), size);
        assert_eq!(content_extent(true, state, size), size);
        assert_eq!(
            content_extent(true, state, (size.1, size.0)),
            (size.1, size.0)
        );
        assert_eq!(content_extent(false, state, (1080, 2400)), (1080, 2400));
    }
}
#[test]
fn video_fits_portrait_and_landscape_without_crop() {
    let portrait = dimensions(1080. / 2400., (396., 754.), false, (1280., 900.));
    assert!((portrait.0 - 339.3).abs() < 0.1);
    let wide = dimensions(2400. / 1080., (900., 610.), true, (720., 900.));
    assert!((wide.0 - 720.).abs() < 0.1 && (wide.1 - 324.).abs() < 0.1);
}
