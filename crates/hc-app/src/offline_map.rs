//! The map never accesses a URL. World projection, clipping and lookup use
//! the selected offline file only. No device information is written to disk.
use super::*;
use hc_offline_map::{Feature, Kind, Scene, View};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Cache {
    requested: Option<View>,
    task: Option<gpui::Task<()>>,
    data: Option<Arc<Scene>>,
    error: Option<&'static str>,
}
impl Cache {
    pub fn request(&mut self, path: PathBuf, view: View, cx: &mut Context<HyperConnectApp>) {
        if self.requested.is_some_and(|last| last.contains(view)) {
            return;
        }
        let target = view.padded(154.);
        self.requested = Some(target);
        self.error = None;
        self.task = Some(cx.spawn(async move |weak, cx| {
            // Coalesce wheel and resize bursts. Dropping the view cancels publication.
            cx.background_executor()
                .timer(Duration::from_millis(65))
                .await;
            let result = cx
                .background_executor()
                .spawn(async move { hc_offline_map::load(&path, target) })
                .await;
            let _ = weak.update(cx, |app, cx| {
                let slot = &mut app.find_map.cache;
                if slot.requested != Some(target) {
                    return;
                }
                match result {
                    Ok(scene) => {
                        slot.error = scene
                            .features
                            .is_empty()
                            .then_some("当前区域暂无离线地图数据");
                        slot.data = Some(Arc::new(scene));
                    }
                    Err(err) => {
                        slot.data = None;
                        slot.error = Some(match err.kind() {
                            std::io::ErrorKind::NotFound => "未找到本地地图包",
                            std::io::ErrorKind::Unsupported => "地图坐标系与设备位置不匹配",
                            _ => "离线地图读取失败，请检查地图包",
                        });
                    }
                }
                cx.notify();
            });
        }));
    }
    pub fn visible(&self, view: View) -> Option<Arc<Scene>> {
        self.data
            .as_ref()
            .filter(|s| s.view.zoom == view.zoom && s.view.datum == view.datum)
            .cloned()
    }
    pub fn message(&self) -> Option<&'static str> {
        self.error
    }
}

fn road_width(k: Kind, z: u8) -> f32 {
    let width = match k {
        Kind::Arterial => 19.,
        Kind::Road => 13.,
        Kind::Street => 7.0,
        Kind::Stream => 5.,
        Kind::Rail => 3.,
        _ => 2.6,
    };
    (width * 2f32.powf((z as f32 - 18.) * 0.68)).clamp(1.1, 36.)
}
fn paint_feature(
    window: &mut Window,
    origin: gpui::Point<gpui::Pixels>,
    f: &Feature,
    width: f32,
    color: u32,
    dy: f32,
) {
    let mut builder = if width == 0. {
        gpui::PathBuilder::fill()
    } else {
        gpui::PathBuilder::stroke(px(width))
    };
    let Some((&first, rest)) = f.points.split_first() else {
        return;
    };
    let at = |(x, y): (f32, f32)| origin + point(px(x), px(y + dy));
    builder.move_to(at(first));
    for &p in rest {
        builder.line_to(at(p))
    }
    if width == 0. {
        builder.close()
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, rgb(color));
    }
}

fn paint(scene: &Scene, origin: gpui::Point<gpui::Pixels>, p: ThemePalette, window: &mut Window) {
    use Kind::*;
    let dark = p.is_dark;
    let z = scene.view.zoom;
    let stroke = if dark { 0x343e4f } else { 0xd5dbe2 };
    // Land, water, building walls, building roofs and finally connected roads.
    for f in &scene.features {
        let fill = match f.kind {
            District => {
                if dark {
                    0x282b32
                } else {
                    0xf2eee4
                }
            }
            Campus => {
                if dark {
                    0x2b3037
                } else {
                    0xf6f1e5
                }
            }
            Green => p.map_park,
            Water => p.map_water,
            Stream => {
                paint_feature(window, origin, f, road_width(f.kind, z), p.map_water, 0.);
                continue;
            }
            Building => {
                if z >= 17 {
                    paint_feature(
                        window,
                        origin,
                        f,
                        0.,
                        if dark { 0x1a202b } else { 0xc6cfd9 },
                        (z - 16) as f32 * 1.65,
                    );
                }
                p.map_block
            }
            _ => continue,
        };
        paint_feature(window, origin, f, 0., fill, 0.);
    }
    for border in [true, false] {
        for f in &scene.features {
            if !matches!(f.kind, Path | Street | Road | Arterial | Rail) {
                continue;
            }
            let width = road_width(f.kind, z);
            let color = if border {
                stroke
            } else if f.kind == Rail {
                if dark { 0x626775 } else { 0xc0c3cb }
            } else if f.kind == Arterial && z <= 15 {
                if dark { 0x645740 } else { 0xffe6aa }
            } else {
                p.map_road
            };
            paint_feature(
                window,
                origin,
                f,
                width + if border { 1.8 } else { 0. },
                color,
                0.,
            );
        }
    }
}

type LabelBox = (f32, f32, f32, f32);
fn intersects(a: LabelBox, b: LabelBox) -> bool {
    a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
}

fn label_position(f: &Feature, offset: (f32, f32), size: (f32, f32)) -> Option<(f32, f32)> {
    let mut best = None;
    let mut distance = f32::MAX;
    let (dx, dy) = offset;
    if f.kind.area() {
        let mut min = (f32::MAX, f32::MAX);
        let mut max = (f32::MIN, f32::MIN);
        for &(x, y) in &f.points {
            min = (min.0.min(x), min.1.min(y));
            max = (max.0.max(x), max.1.max(y));
        }
        if f.kind == Kind::Building && max.0 - min.0 < 35. {
            return None;
        }
        return Some(((min.0 + max.0) * 0.5 + dx, (min.1 + max.1) * 0.5 + dy));
    }
    for &(x, y) in &f.points {
        let (x, y) = (x + dx, y + dy);
        let d = (x - size.0 * 0.62).abs() + (y - size.1 * 0.5).abs();
        if d < distance {
            distance = d;
            best = Some((x, y))
        }
    }
    best
}

pub(super) fn render(
    scene: Arc<Scene>,
    view: View,
    p: ThemePalette,
    mut blocked: Vec<LabelBox>,
) -> gpui::Div {
    let offset = scene.view.offset(view);
    let shapes = scene.clone();
    let mut layer = div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .bg(rgb(if p.is_dark { 0x242831 } else { 0xf7f4ed }))
        .child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    paint(
                        &shapes,
                        bounds.origin + point(px(offset.0), px(offset.1)),
                        p,
                        window,
                    )
                },
            )
            .size_full(),
        );
    let mut names = std::collections::HashSet::new();
    // Use GPUI shaping so local CJK fonts and DPI settings apply to labels.
    for f in scene.features.iter().rev() {
        if names.len() >= 44 {
            break;
        }
        if f.name.is_empty() || names.contains(f.name.as_str()) || f.name.chars().count() > 21 {
            continue;
        }
        let Some((x, y)) = label_position(f, offset, (view.width, view.height)) else {
            continue;
        };
        let w = f
            .name
            .chars()
            .map(|ch| if ch.is_ascii() { 6.5 } else { 11.5 })
            .sum::<f32>()
            + 10.;
        let rect = (x - w * 0.5 - 4., y - 12., x + w * 0.5 + 4., y + 12.);
        if rect.0 < 2.
            || rect.2 > view.width - 3.
            || rect.1 < 3.
            || rect.3 > view.height - 22.
            || blocked.iter().any(|&b| intersects(b, rect))
        {
            continue;
        }
        blocked.push(rect);
        names.insert(f.name.as_str());
        let color = match f.kind {
            Kind::Water | Kind::Stream => {
                if p.is_dark {
                    0x8cc8ed
                } else {
                    0x447ca1
                }
            }
            Kind::Green => {
                if p.is_dark {
                    0x93be83
                } else {
                    0x427543
                }
            }
            Kind::Campus | Kind::Place => {
                if p.is_dark {
                    0xc6b1ea
                } else {
                    0x7f609f
                }
            }
            _ => {
                if p.is_dark {
                    0xb4bdcc
                } else {
                    0x636b75
                }
            }
        };
        layer = layer.child(
            div()
                .absolute()
                .left(px(x - w * 0.5))
                .top(px(y - 8.))
                .w(px(w))
                .text_center()
                .whitespace_nowrap()
                .overflow_hidden()
                .rounded(px(4.))
                .bg(rgba(if p.is_dark { 0x1d2330c9 } else { 0xffffffc0 }))
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(rgb(color))
                .child(f.name.clone()),
        );
    }
    layer
}
