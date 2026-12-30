use super::*;
use gpui::MouseButton;
use hc_account::personal::cloud::find::{DeviceCard, FindView};
use hc_cloud::find_device::Sound;
use hc_offline_map::{Datum, View, project, world_size};
use hc_runtime::FindCommand;
use hc_storage::MapLayer;

mod detail;

const PANEL_RADIUS: f32 = 24.;
const PANEL_PADDING_Y: f32 = 12.;

impl HyperConnectApp {
    pub(super) fn send_find(&mut self, cmd: FindCommand, cx: &mut Context<Self>) {
        if !self.backend.send(AppCommand::ControlFind(cmd)) {
            self.toast.show("后台繁忙，请稍后再试。");
        }
        cx.notify();
    }

    pub(super) fn render_find_device(
        &mut self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use hc_account::login::Status;
        use hc_account::oidc::Failure;
        let view = self.find_devices.as_ref().map(|v| &*v.0);
        let reconnect = matches!(self.state.find_auth, Status::Failed(Failure::Network));
        let prompt =
            if view.is_some() || self.state.find_auth.pending() || self.state.find_auth.signed_in()
            {
                None
            } else if reconnect {
                Some(("查找设备暂时无法连接。相册和笔记不受影响。", "重新连接"))
            } else if matches!(
                self.state.find_auth,
                Status::Failed(Failure::VerificationRequired)
            ) {
                Some(("小米要求确认本次查找设备请求。", "安全验证"))
            } else if matches!(self.state.find_auth, Status::Failed(Failure::Denied)) {
                Some(("查找设备授权未通过，请核对当前账号。", "验证账号"))
            } else {
                Some(("当前登录未能恢复查找设备权限。", "验证查找设备"))
            };
        let devices = view.map_or(&[][..], |v| v.devices.as_slice());
        let width = layout.viewport_width - layout.nav_width;
        let height = layout.viewport_height - 48.;
        let card_w = layout.find_card_width;
        let collapsed = self.find_map.collapsed;
        let compact = width < 640.;
        // On narrow windows reserve a strip for the scale and attribution.
        let bottom_inset = if compact { 36. } else { 16. };
        let available = if compact {
            height * 0.53
        } else {
            height - 100.
        };
        let max_card_h = available.min(PANEL_MAX_HEIGHT);
        let (pin_x, pin_y) = map_anchor(width, height, card_w);
        let center = self
            .find_map
            .selected
            .and_then(|k| devices.get(k))
            .filter(|d| d.point.is_some())
            .or_else(|| devices.iter().find(|d| d.point.is_some()));
        let crs = center.and_then(|d| d.coordinate_type.as_deref());
        let layer = &self.state.data.prefs.map_layer;
        let vector = matches!(layer, MapLayer::Guangdong | MapLayer::Package(_));
        let online = matches!(layer, MapLayer::OpenStreetMap);
        let scale = Zoom::for_layer(layer);
        let z = self.find_map.level(scale);
        let datum = crs.and_then(Datum::for_device);
        // Use the same transform for every pin and for the map centre.
        let osm = online && datum.is_some();
        let position = |d: &DeviceCard| {
            if osm {
                let source = d.coordinate_type.as_deref().and_then(Datum::for_device)?;
                Some(hc_offline_map::wgs84(source, d.point?))
            } else if d.coordinate_type.as_deref() == crs {
                d.point
            } else {
                None
            }
        };
        let pos = center.and_then(position);
        let world = world_size(z);
        let (pan_x, pan_y) = self.find_map.pan;
        let (pin_x, pin_y) = (pin_x + pan_x, pin_y + pan_y);
        let desired = pos
            .zip(if osm { Some(Datum::Wgs84) } else { datum })
            .filter(|_| vector || osm)
            .map(|((lat, lon), datum)| {
                let (u, v) = project(lat, lon);
                View {
                    left: u - pin_x as f64 / world,
                    top: v - pin_y as f64 / world,
                    width,
                    height,
                    zoom: z,
                    datum,
                }
            });
        let online_layer = match desired.filter(|_| osm) {
            Some(area) => Some(self.online_map.render(area, &self.backend, window, cx)),
            None => {
                self.online_map.clear(window);
                None
            }
        };
        if let Some(area) = desired.filter(|_| vector) {
            let path = match layer {
                MapLayer::Package(path) => path.clone(),
                _ => std::env::current_exe()
                    .ok()
                    .and_then(|file| file.parent().map(|dir| dir.join("maps/guangdong.hcmap")))
                    .unwrap_or_default(),
            };
            self.find_map.cache.request(path, area, cx);
        } else {
            self.find_map.cache = Default::default();
        }
        let map = &self.find_map;
        let scene = desired.and_then(|area| map.cache.visible(area));
        let status = if online_layer.is_some() {
            self.online_map.message()
        } else if (vector || online) && pos.is_some() && desired.is_none() {
            Some("当前坐标系不受支持，显示位置网格")
        } else {
            map.cache.message()
        };
        if status != map.last_notice {
            if let Some(message) = status {
                self.toast
                    .map_error(message, osm && self.online_map.can_retry());
            }
            self.find_map.last_notice = status;
        }
        let map = &self.find_map;
        let legend = match layer {
            _ if pos.is_none() => "暂无位置",
            MapLayer::Xyz(_) => "离线 XYZ",
            MapLayer::OpenStreetMap if osm => "© OpenStreetMap contributors",
            _ if scene
                .as_ref()
                .is_some_and(|scene| !scene.features.is_empty()) =>
            {
                "© OpenStreetMap contributors"
            }
            _ => "位置网格",
        };
        let sidebar = layout.viewport_width - width;
        let ink = icon_ink(p);
        let detail = map.detail.and_then(|i| devices.get(i));
        let card_h = if detail.is_some() {
            158.
        } else {
            panel_height(devices.len(), prompt.is_some(), max_card_h)
        };
        let card_bottom = height - bottom_inset;
        let surface = rgba(if p.is_dark { 0x222630f9 } else { 0xfafafaf9 });
        let toggle = |cx: &mut Context<Self>| {
            let (id, label, icon) = if collapsed {
                (
                    "find-show-list",
                    "展开设备列表",
                    icon_chevron_right_sized(ink, TOOL_ICON),
                )
            } else {
                ("find-hide-list", "收起设备列表", icon_chevron_left(ink))
            };
            icon_button(id, label, p)
                .size(px(32.))
                .on_click(cx.listener(|app, _, _, cx| {
                    app.find_map.toggle_panel();
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(icon)
        };
        let card = if collapsed {
            div()
                .absolute()
                .left_0()
                .bottom(px(bottom_inset))
                .occlude()
                .w(px(36.))
                .h(px(46.))
                .rounded_r(px(14.))
                .bg(surface)
                .shadow_md()
                .flex()
                .items_center()
                .justify_center()
                .child(toggle(cx))
        } else {
            let panel = div()
                .absolute()
                .left(px(12.))
                .bottom(px(bottom_inset))
                .w(px(card_w))
                .h(px(card_h))
                .max_h(px(max_card_h))
                .rounded(px(PANEL_RADIUS))
                .bg(surface)
                .shadow(vec![BoxShadow {
                    color: rgba(0x00000029).into(),
                    offset: point(px(0.), px(6.)),
                    blur_radius: px(22.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .occlude()
                .overflow_hidden()
                .flex()
                .flex_col()
                .py(px(PANEL_PADDING_Y));
            if let Some(device) = detail {
                panel.child(self.render_device_detail(device, p, cx))
            } else {
                panel
                    .child(
                        div()
                            .pl(px(20.))
                            .pr(px(12.))
                            .h(px(36.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(20.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ink))
                                    .child("设备"),
                            )
                            .children(view.is_some().then(|| {
                                icon_button("reload-devices", "刷新设备", p)
                                    .size(px(32.))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.send_find(FindCommand::Reload, cx)
                                    }))
                                    .child(icon_gallery_refresh(p.text_muted))
                            }))
                            .child(toggle(cx)),
                    )
                    .child(scrollbar::scroll_area_with_bottom_inset(
                        &self.scrolls.find_card,
                        p.is_dark,
                        PANEL_RADIUS - PANEL_PADDING_Y,
                        div()
                            .id("find-card-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scrolls.find_card.handle)
                            .pt(px(6.))
                            .px(px(12.))
                            .children(view.map(|v| self.render_device_cards(v, p, cx)))
                            .children(prompt.map(|(hint, label)| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.))
                                    .px(px(6.))
                                    .pt(px(6.))
                                    .child(find_empty_icon())
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .items_start()
                                            .gap(px(10.))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(rgb(p.text_secondary))
                                                    .child(hint),
                                            )
                                            .child(action(
                                                "find-login",
                                                label,
                                                p,
                                                cx,
                                                move |app, cx| {
                                                    if reconnect {
                                                        if app
                                                            .backend
                                                            .send(AppCommand::RetryFindAccess)
                                                        {
                                                            app.state.find_auth =
                                                                Status::Requesting;
                                                        } else {
                                                            app.toast
                                                                .show("后台繁忙，请稍后再试。");
                                                        }
                                                        cx.notify();
                                                    } else {
                                                        app.begin_login(
                                                            AppCommand::BeginFindLogin,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            )),
                                    )
                            })),
                    ))
            }
        };
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(p.map_bg))
            .children(pos.is_none().then(|| map_placeholder(p)))
            .children(pos.map(|(lat, lon)| {
                let (u, v) = project(lat, lon);
                let circumference =
                    40_075_016.686 * lat.clamp(-85.05112878, 85.05112878).to_radians().cos();
                let mut base = div().absolute().inset_0().overflow_hidden();
                let mut background = div()
                    .id("find-map-surface")
                    .absolute()
                    .inset_0()
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|app, e: &gpui::MouseDownEvent, _, _| {
                            app.find_map.drag = Some(e.position);
                        }),
                    )
                    .on_mouse_move(cx.listener(|app, e: &gpui::MouseMoveEvent, _, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            app.find_map.drag = None;
                            return;
                        }
                        if let Some(old) = app.find_map.drag {
                            let (dx, dy) = (
                                f32::from(e.position.x - old.x),
                                f32::from(e.position.y - old.y),
                            );
                            app.find_map.pan.0 += dx;
                            app.find_map.pan.1 += dy;
                            app.find_map.drag = Some(e.position);
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|app, _, _, _| app.find_map.drag = None),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|app, _, _, _| app.find_map.drag = None),
                    )
                    .on_scroll(cx.listener(move |app, e: &gpui::ScrollEvent, _, cx| {
                        let dy = f32::from(e.delta.pixel_delta(px(26.)).y);
                        app.find_map.wheel += dy;
                        if app.find_map.wheel.abs() >= 22. {
                            let step = app.find_map.wheel.signum() as i8;
                            app.find_map.wheel = 0.;
                            app.find_map.zoom_by(
                                step,
                                scale,
                                (
                                    f32::from(e.position.x) - sidebar - pin_x + pan_x,
                                    f32::from(e.position.y) - 48. - pin_y + pan_y,
                                ),
                            );
                            cx.notify()
                        }
                        cx.stop_propagation();
                    }));
                if let Some(tiles) = online_layer {
                    background = background.child(tiles);
                } else if let (Some(data), Some(area)) =
                    (scene.as_ref().filter(|s| !s.features.is_empty()), desired)
                {
                    let blocked = vec![
                        if collapsed {
                            (0., card_bottom - 46., 36., card_bottom)
                        } else {
                            (12., card_bottom - card_h, 12. + card_w, card_bottom)
                        },
                        (width - 65., 0., width, 64.),
                        (pin_x - 36., pin_y - 36., pin_x + 36., pin_y + 36.),
                    ];
                    background =
                        background.child(offline_map::render(data.clone(), area, p, blocked));
                } else if let MapLayer::Xyz(folder) = layer {
                    let left = pin_x as f64 - world * u;
                    let top = pin_y as f64 - world * v;
                    let n = 1i64 << z;
                    let x0 = (-left / 256.).floor() as i64;
                    let y0 = (-top / 256.).floor() as i64;
                    for x in x0..=x0 + (width / 256.).ceil().min(32.) as i64 {
                        for y in y0..=y0 + (height / 256.).ceil().min(24.) as i64 {
                            if !(0..n).contains(&y) {
                                continue;
                            }
                            let tile = folder
                                .join(z.to_string())
                                .join(x.rem_euclid(n).to_string())
                                .join(format!("{y}.png"));
                            background = background.child(
                                gpui::img(tile)
                                    .absolute()
                                    .left(px((left + x as f64 * 256.).round() as f32))
                                    .top(px((top + y as f64 * 256.).round() as f32))
                                    .size(px(256.)),
                            );
                        }
                    }
                } else {
                    let line = || {
                        div()
                            .absolute()
                            .bg(rgba(if p.is_dark { 0xffffff14 } else { 0x738eaa2b }))
                    };
                    let step = 84.;
                    for i in 0..=(width / step).ceil() as usize {
                        background = background.child(
                            line()
                                .left(px(pin_x.rem_euclid(step) + i as f32 * step))
                                .w(px(1.))
                                .h_full(),
                        );
                    }
                    for j in 0..=(height / step).ceil() as usize {
                        background = background.child(
                            line()
                                .top(px(pin_y.rem_euclid(step) + j as f32 * step))
                                .h(px(1.))
                                .w_full(),
                        );
                    }
                }
                base = base.child(background);
                let factor = world;
                let pins = devices.iter().enumerate();
                let is_center =
                    |(_, d): &(usize, &DeviceCard)| center.is_some_and(|c| std::ptr::eq(c, *d));
                for (i, d) in pins
                    .clone()
                    .filter(|item| !is_center(item))
                    .chain(pins.filter(is_center))
                {
                    let Some((a, b)) = position(d) else { continue };
                    let (du, dv) = project(a, b);
                    let x = pin_x + (((du - u + 0.5).rem_euclid(1.) - 0.5) * factor) as f32;
                    let y = pin_y + ((dv - v) * factor) as f32;
                    if x < 0. || x > width || y < 0. || y > height {
                        continue;
                    }
                    base = base.child(
                        control(("device-marker", i), p)
                            .absolute()
                            .left(px(x - 28.))
                            .top(px(y - 28.))
                            .size(px(56.))
                            .rounded_full()
                            .bg(rgb(p.surface))
                            .shadow_lg()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .aria_label(self.phone_art.card_title(d))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.find_map.open_device(i, true);
                                cx.notify();
                            }))
                            .child(self.phone_art.card_image(d, 1.)),
                    );
                }
                let resolution = circumference / factor;
                let (meters, bar) = scale_bar(resolution);
                base.child(
                    div()
                        .absolute()
                        .bottom(px(8.))
                        .when(compact, |e| e.left(px(16.)))
                        .when(!compact, |e| e.right(px(202.)))
                        .w(px(bar))
                        .bg(rgba(if p.is_dark { 0x222630ab } else { 0xffffffca }))
                        .border_b_1()
                        .border_color(rgb(ink))
                        .text_center()
                        .text_size(px(11.))
                        .child(if meters >= 1000. {
                            format!("{:.0}千米", meters / 1000.)
                        } else {
                            format!("{meters:.0}米")
                        }),
                )
            }))
            .child(card)
            .child(
                div()
                    .absolute()
                    .id("map-credit")
                    .when(legend.starts_with('©'), |e| {
                        e.cursor_pointer().on_click(|_, _, cx| {
                            cx.open_url("https://www.openstreetmap.org/copyright")
                        })
                    })
                    .bottom(px(4.))
                    .right(px(9.))
                    .px(px(5.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .bg(rgba(if p.is_dark { 0x222630df } else { 0xffffffdc }))
                    .text_size(px(11.))
                    .text_color(rgb(p.text_secondary))
                    .child(legend),
            )
            .into_any_element()
    }

    fn render_device_cards(
        &self,
        view: &FindView,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cards = view.devices.iter().enumerate().map(|(idx, device)| {
            let located = device.point.is_some();
            let place = device
                .location
                .as_deref()
                .unwrap_or(if device.point.is_some() {
                    "已定位"
                } else {
                    "找不到位置"
                });
            let when = if device.location.is_some() || device.point.is_some() {
                relative_time(device.last_fix)
            } else {
                String::new()
            };
            let subtitle = format!("{place} {when}");
            let ink = if p.is_dark {
                p.text_secondary
            } else {
                0x666666
            };
            div()
                .id(("find-device", idx))
                .flex()
                .items_center()
                .gap(px(9.))
                .h(px(ROW_HEIGHT))
                .flex_shrink_0()
                .px(px(4.))
                .min_w_0()
                .tab_index(0)
                .cursor_pointer()
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.find_map.open_device(idx, located);
                    cx.notify();
                }))
                .child(
                    div()
                        .size(px(34.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(self.phone_art.card_image(device, 0.8)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(15.))
                                .line_height(px(21.))
                                .text_color(rgb(icon_ink(p)))
                                .child(self.phone_art.card_title(device)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .children(device.online.map(|online| {
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .flex_shrink_0()
                                        .bg(rgb(if online { 0x28ce4d } else { p.text_muted }))
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .truncate()
                                        .text_size(px(12.))
                                        .line_height(px(17.))
                                        .text_color(rgb(ink))
                                        .child(subtitle),
                                ),
                        ),
                )
                .child(icon_find_next(if p.is_dark { 0xb4b4b4 } else { 0x999999 }))
        });
        div().flex().flex_col().children(cards).children(
            view.devices
                .is_empty()
                .then(|| empty_state("当前账号没有返回可查看的设备。", p).min_h(px(ROW_HEIGHT))),
        )
    }
}

const ROW_HEIGHT: f32 = 56.;
// Two 12px insets, the fixed 36px header, then a 6px gap.
const PANEL_CHROME: f32 = PANEL_PADDING_Y * 2. + 36. + 6.;
const PANEL_MAX_HEIGHT: f32 = PANEL_CHROME + 5. * ROW_HEIGHT;

fn panel_height(count: usize, prompt: bool, limit: f32) -> f32 {
    let body = if prompt {
        106.
    } else {
        count.max(1) as f32 * ROW_HEIGHT
    };
    (PANEL_CHROME + body).min(limit).min(PANEL_MAX_HEIGHT)
}

// The device list is an overlay. Keep the camera independent of list height
// and visibility so folding it never invalidates the visible map tiles.
fn map_anchor(width: f32, height: f32, card: f32) -> (f32, f32) {
    if width < 640. {
        (width * 0.5, height * 0.22)
    } else {
        // Allow for the 12px inset, 28px pin radius and 12px clearance.
        ((width * 0.5).max(card + 52.), height * 0.5)
    }
}

#[derive(Clone, Copy)]
enum Zoom {
    Osm,
    Vector,
    Xyz,
}
impl Zoom {
    fn for_layer(layer: &MapLayer) -> Self {
        match layer {
            MapLayer::OpenStreetMap => Self::Osm,
            MapLayer::Guangdong | MapLayer::Package(_) => Self::Vector,
            _ => Self::Xyz,
        }
    }
    fn limits(self) -> (i8, i8, i8) {
        match self {
            Self::Osm => (18, 4, hc_runtime::osm::MAX_ZOOM as i8),
            // Bound dense city geometry in the fallback vector renderer.
            Self::Vector => (18, 14, 20),
            Self::Xyz => (19, 4, 22),
        }
    }
}

#[derive(Default)]
pub(super) struct MapState {
    selected: Option<usize>,
    detail: Option<usize>,
    zoom: i8,
    collapsed: bool,
    pan: (f32, f32),
    drag: Option<gpui::Point<gpui::Pixels>>,
    wheel: f32,
    pub(super) cache: offline_map::Cache,
    last_notice: Option<&'static str>,
}
impl MapState {
    fn level(&self, scale: Zoom) -> u8 {
        let (base, min, max) = scale.limits();
        (base + self.zoom).clamp(min, max) as u8
    }
    fn zoom_by(&mut self, delta: i8, scale: Zoom, anchor: (f32, f32)) {
        let before = self.level(scale);
        let (base, min, max) = scale.limits();
        self.zoom = (self.zoom + delta).clamp(min - base, max - base);
        let ratio = 2f32.powi(self.level(scale) as i32 - before as i32);
        self.pan.0 = anchor.0 + (self.pan.0 - anchor.0) * ratio;
        self.pan.1 = anchor.1 + (self.pan.1 - anchor.1) * ratio;
    }
    fn focus(&mut self, selection: Option<usize>) {
        self.selected = selection;
        self.drag = None;
        self.pan = (0., 0.);
        self.wheel = 0.;
    }
    fn open_device(&mut self, idx: usize, located: bool) {
        if located {
            self.focus(Some(idx));
        }
        self.collapsed = false;
        self.detail = Some(idx);
    }
    pub(super) fn reconcile(&mut self, previous: Option<&FindView>, next: &FindView) {
        // Device handles are scoped to the current list. A full reload may
        // change their order or invalidate them even when names match.
        let index = |i: usize| {
            let key = previous?.devices.get(i)?.key;
            next.devices.iter().position(|d| d.key == key)
        };
        self.detail = self.detail.and_then(index);
        let selected = self.selected.and_then(index);
        if self.selected.is_some() && selected.is_none() {
            self.focus(None);
        } else {
            self.selected = selected;
        }
    }
    fn toggle_panel(&mut self) {
        self.collapsed = !self.collapsed;
        self.drag = None;
    }
    pub(super) fn hide(&mut self) {
        self.drag = None;
        self.cache = Default::default();
        self.last_notice = None;
    }
    pub(super) fn reset_selection(&mut self) {
        self.detail = None;
        self.focus(None);
        self.cache = Default::default();
        self.last_notice = None;
    }
}
fn scale_bar(meters_per_pixel: f64) -> (f64, f32) {
    let target = meters_per_pixel * 65.;
    let base = 10f64.powf(target.log10().floor());
    let meters = base
        * if target / base >= 5. {
            5.
        } else if target / base >= 2. {
            2.
        } else {
            1.
        };
    (meters, (meters / meters_per_pixel) as f32)
}

fn relative_time(stamp: Option<u64>) -> String {
    let Some(t) = stamp.filter(|t| *t >= 1_000_000_000_000) else {
        return String::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let Some(age) = now.checked_sub(t / 1000) else {
        return String::new();
    };
    match age {
        0..=59 => "刚刚".into(),
        60..=3599 => format!("{}分钟前", age / 60),
        3600..=86399 => format!("{}小时前", age / 3600),
        _ => format!("{}天前", age / 86400),
    }
}

fn map_placeholder(p: ThemePalette) -> impl IntoElement {
    // Unlabelled illustration for the no-fix state only. Never place device pins on it.
    div()
        .absolute()
        .inset_0()
        .bg(rgb(if p.is_dark { 0x282b33 } else { 0xf5f1e9 }))
        .child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let xy = |&(x, y): &(f32, f32)| {
                        point(
                            bounds.left() + bounds.size.width * (x / 870.),
                            bounds.top() + bounds.size.height * (y / 652.),
                        )
                    };
                    let mut paint = |points: &[(f32, f32)], width: f32, color| {
                        let mut path = if width == 0. {
                            gpui::PathBuilder::fill()
                        } else {
                            gpui::PathBuilder::stroke(px(width))
                        };
                        path.move_to(xy(&points[0]));
                        for p in &points[1..] {
                            path.line_to(xy(p));
                        }
                        if width == 0. {
                            path.close();
                        }
                        if let Ok(geometry) = path.build() {
                            window.paint_path(geometry, rgb(color));
                        }
                    };
                    paint(
                        &[
                            (754., 0.),
                            (870., 0.),
                            (870., 652.),
                            (745., 652.),
                            (731., 550.),
                            (709., 441.),
                            (704., 352.),
                            (710., 269.),
                            (734., 134.),
                        ],
                        0.,
                        p.map_water,
                    );
                    paint(
                        &[
                            (703., 0.),
                            (743., 0.),
                            (735., 51.),
                            (725., 62.),
                            (705., 62.),
                        ],
                        0.,
                        p.map_park,
                    );
                    paint(
                        &[(0., 469.), (102., 419.), (119., 508.), (0., 537.)],
                        0.,
                        p.map_park,
                    );
                    let wall = if p.is_dark { 0x354052 } else { 0xc1ced8 };
                    for &(x, y, w, h, slope) in &[
                        (-20., 12., 334., 96., -0.24),
                        (180., 185., 124., 117., -0.24),
                        (314., 120., 102., 119., -0.24),
                        (395., 186., 86., 102., 0.14),
                        (606., 75., 70., 278., 0.14),
                        (567., 354., 73., 148., 0.14),
                        (524., 565., 82., 150., 0.14),
                        (315., 497., 137., 182., -0.22),
                        (93., 507., 165., 181., -0.22),
                    ] {
                        let a = (x, y);
                        let b = (x + w, y + slope * w);
                        let c = (x + w - slope * h, y + h + slope * w);
                        let d = (x - slope * h, y + h);
                        paint(
                            &[a, (a.0 - 10., a.1 + 16.), (d.0 - 10., d.1 + 16.), d],
                            0.,
                            wall,
                        );
                        paint(&[a, b, c, d], 0., p.map_block);
                    }
                    let roads: &[&[(f32, f32)]] = &[
                        &[(-10., 140.), (294., 68.), (534., 17.), (680., -2.)],
                        &[
                            (231., -15.),
                            (257., 65.),
                            (287., 163.),
                            (314., 320.),
                            (349., 462.),
                            (382., 666.),
                        ],
                        &[
                            (380., -10.),
                            (360., 4.),
                            (366., 49.),
                            (407., 210.),
                            (425., 305.),
                            (439., 319.),
                            (455., 321.),
                            (529., 308.),
                        ],
                        &[
                            (519., -12.),
                            (513., 17.),
                            (527., 162.),
                            (532., 269.),
                            (515., 385.),
                            (492., 447.),
                            (505., 477.),
                            (473., 665.),
                        ],
                        &[
                            (694., -16.),
                            (689., 87.),
                            (652., 353.),
                            (637., 482.),
                            (638., 676.),
                        ],
                        &[(655., 336.), (723., 306.)],
                        &[(636., 542.), (739., 558.)],
                        &[(-20., 540.), (258., 488.), (492., 447.)],
                    ];
                    for (width, color) in [
                        (14., if p.is_dark { 0x343b48 } else { 0xd4d9df }),
                        (11., p.map_road),
                    ] {
                        for road in roads {
                            paint(road, width, color);
                        }
                    }
                },
            )
            .size_full(),
        )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folding_keeps_device_zoom_and_pan_and_reclick_recenters() {
        let mut map = MapState::default();
        map.focus(Some(1));
        map.zoom = -2;
        map.pan = (30., 40.);
        map.toggle_panel();
        assert!(map.collapsed);
        assert_eq!(map_anchor(1100., 652., 352.), (550., 326.));
        map.toggle_panel();
        assert!(!map.collapsed);
        assert_eq!((map.selected, map.zoom, map.pan), (Some(1), -2, (30., 40.)));
        map.focus(Some(1));
        assert_eq!((map.selected, map.pan), (Some(1), (0., 0.)));
        map.focus(Some(2));
        assert_eq!(map.selected, Some(2));
    }

    #[test]
    fn panel_fits_short_lists_and_keeps_map_center_visible() {
        assert_eq!(panel_height(1, false, 480.), 122.);
        assert_eq!(panel_height(3, false, 480.), 234.);
        assert_eq!(panel_height(5, false, 480.), 346.);
        assert_eq!(panel_height(20, false, 480.), 346.);
        assert_eq!(panel_height(20, false, 250.), 250.);
        assert_eq!(panel_height(0, true, 480.), 172.);
        let (x, _) = map_anchor(640., 512., 352.);
        assert!(x - 28. > 364.);
        let (_, y) = map_anchor(480., 512., 352.);
        assert!(y + 28. < 512. - 36. - 512. * 0.53);
    }

    #[test]
    fn wheel_zoom_keeps_pointer_world_position_and_recenter_clears_pan() {
        let mut m = MapState {
            pan: (12., -30.),
            ..Default::default()
        };
        let origin = (80., 120.);
        let before = (origin.0 - m.pan.0, origin.1 - m.pan.1);
        m.zoom_by(1, Zoom::Vector, origin);
        assert_eq!(m.level(Zoom::Vector), 19);
        assert_eq!(
            (origin.0 - m.pan.0, origin.1 - m.pan.1),
            (2. * before.0, 2. * before.1)
        );
        m.zoom_by(-1, Zoom::Vector, origin);
        assert_eq!(m.pan, (12., -30.));
        m.focus(Some(2));
        assert_eq!(m.pan, (0., 0.));
        m.reset_selection();
        assert_eq!(m.selected, None);
        for _ in 0..20 {
            m.zoom_by(-1, Zoom::Vector, (0., 0.));
        }
        assert_eq!(m.level(Zoom::Vector), 14);
        for _ in 0..20 {
            m.zoom_by(1, Zoom::Vector, (0., 0.));
        }
        assert_eq!(m.level(Zoom::Vector), 20);
    }
    #[test]
    fn osm_zoom_is_bounded_by_the_provider() {
        let mut state = MapState::default();
        let scale = Zoom::for_layer(&MapLayer::default());
        assert_eq!(state.level(scale), 18);
        for _ in 0..22 {
            state.zoom_by(-1, scale, (0., 0.));
        }
        assert_eq!(state.level(scale), 4);
        for _ in 0..22 {
            state.zoom_by(1, scale, (0., 0.));
        }
        assert_eq!(state.level(scale), 19);
    }
    #[test]
    fn distance_bar_uses_current_scale() {
        for z in 10..=20 {
            let res = 40_075_016.686 * 23f64.to_radians().cos() / world_size(z);
            let (m, px) = scale_bar(res);
            assert!((20.0..=65.1).contains(&px));
            assert!((m / res - px as f64).abs() < 0.001);
        }
    }
    #[test]
    fn offline_projection_and_age() {
        assert_eq!(project(0., 0.), (0.5, 0.5));
        assert!(project(90., 180.).1.is_finite());
        assert!(project(31., 120.).1 < 0.5);
        assert_eq!(relative_time(Some(3)), "");
        assert_eq!(relative_time(Some(u64::MAX)), "");
    }
}
