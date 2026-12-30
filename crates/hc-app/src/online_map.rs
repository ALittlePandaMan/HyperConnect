//! GPUI rendering for a single interactive OSM viewport.
use super::*;
use gpui::{ImageSource, RenderImage, img};
use hc_offline_map::{View, world_size};
use hc_runtime::osm::{Failure, MAX_VISIBLE, Tile};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Default)]
pub(super) struct Layer {
    images: HashMap<Tile, Arc<RenderImage>>,
    requested: Vec<Tile>,
    pending: Option<gpui::Task<()>>,
    error: Option<Failure>,
    generation: u64,
}

struct Placement {
    tile: Tile,
    left: f32,
    top: f32,
}

// Round both edges on the *same* screen-pixel grid to avoid gaps at 125% DPI.
fn visible(view: View) -> Vec<Placement> {
    let world = world_size(view.zoom);
    let left = (view.left * world).round();
    let top = (view.top * world).round();
    let mut places = Vec::new();
    let x0 = (left / 256.).floor() as i64;
    let y0 = (top / 256.).floor() as i64;
    for y in y0..((top + view.height as f64) / 256.).ceil() as i64 {
        for x in x0..((left + view.width as f64) / 256.).ceil() as i64 {
            if let Some(tile) = Tile::at(view.zoom, x, y) {
                places.push(Placement {
                    tile,
                    left: (x as f64 * 256. - left) as f32,
                    top: (y as f64 * 256. - top) as f32,
                });
            }
        }
    }
    if places.len() > MAX_VISIBLE {
        places.sort_by_key(|p| distance(p, view));
        places.truncate(MAX_VISIBLE);
    }
    places
}
fn distance(p: &Placement, v: View) -> u32 {
    ((p.left + 128. - v.width * 0.60).abs() + (p.top + 128. - v.height * 0.5).abs()) as u32
}

impl Layer {
    pub fn clear(&mut self, window: &mut Window) {
        self.pending = None;
        self.requested.clear();
        self.error = None;
        for (_, image) in self.images.drain() {
            let _ = window.drop_image(image);
        }
    }
    pub fn retry(&mut self) {
        self.requested.clear();
        self.pending = None;
        self.error = None;
    }
    pub fn can_retry(&self) -> bool {
        self.pending.is_none() && self.error.is_some()
    }
    pub fn message(&self) -> Option<&'static str> {
        if self.pending.is_some() {
            return None;
        }
        self.error.map(|err| match err {
            Failure::Busy => "地图服务暂不可用",
            Failure::Unavailable => "地图加载不完整",
        })
    }
    pub fn render(
        &mut self,
        view: View,
        backend: &Backend,
        window: &mut Window,
        cx: &mut Context<HyperConnectApp>,
    ) -> gpui::Div {
        let places = visible(view);
        let mut seen = HashSet::new();
        let ids = places
            .iter()
            .map(|p| p.tile)
            .filter(|id| seen.insert(*id))
            .collect::<Vec<_>>();
        if ids != self.requested {
            self.pending = None;
            self.requested = ids;
            self.error = None;
            self.generation = self.generation.wrapping_add(1);
            let generation = self.generation;
            for (_, image) in self.images.extract_if(|id, _| !seen.contains(id)) {
                let _ = window.drop_image(image);
            }
            let mut order = places.iter().collect::<Vec<_>>();
            order.sort_by_key(|p| distance(p, view));
            let missing = order
                .into_iter()
                .map(|p| p.tile)
                .filter(|id| seen.remove(id) && !self.images.contains_key(id))
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                let mut batch = backend.visible_tiles(missing);
                self.pending = Some(cx.spawn(async move |weak, cx| {
                    while let Some((id, outcome)) = batch.next().await {
                        if weak
                            .update(cx, |app, cx| {
                                let layer = &mut app.online_map;
                                if layer.generation != generation || !layer.requested.contains(&id)
                                {
                                    return;
                                }
                                match outcome {
                                    Ok(tile) => {
                                        let frame = image::Frame::new(tile.bgra);
                                        let img =
                                            Arc::new(RenderImage::new(smallvec::smallvec![frame]));
                                        layer.images.insert(id, img);
                                    }
                                    Err(e) => layer.error = Some(e),
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    let _ = weak.update(cx, |app, cx| {
                        let layer = &mut app.online_map;
                        if layer.generation == generation {
                            layer.pending = None;
                            if layer.images.len() < layer.requested.len() {
                                layer.error.get_or_insert(Failure::Unavailable);
                            }
                            cx.notify();
                        }
                    });
                }));
            }
        }

        let scale = window.scale_factor();
        let snap = |x: f32| (x * scale).round() / scale;
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .children(places.into_iter().filter_map(|p| {
                let image = self.images.get(&p.tile)?.clone();
                let pad = hc_runtime::osm::GUTTER as f32;
                let w = snap(p.left + 256.) - snap(p.left);
                let h = snap(p.top + 256.) - snap(p.top);
                Some(
                    div()
                        .absolute()
                        .left(px(snap(p.left)))
                        .top(px(snap(p.top)))
                        .w(px(w))
                        .h(px(h))
                        .overflow_hidden()
                        .child(
                            img(ImageSource::Render(image))
                                .absolute()
                                .left(px(-pad))
                                .top(px(-pad))
                                .w(px(w + 2. * pad))
                                .h(px(h + 2. * pad))
                                .object_fit(gpui::ObjectFit::Fill),
                        ),
                )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hc_offline_map::Datum;
    #[test]
    fn only_visible_tiles_no_prefetch_even_at_tile_edges() {
        let v = View {
            zoom: 18,
            datum: Datum::Wgs84,
            left: 0.5,
            top: 0.5,
            width: 512.,
            height: 256.,
        };
        let places = visible(v);
        assert_eq!(places.len(), 2);
        assert_eq!(places[0].left, 0.);
        assert_eq!(places[1].left, 256.);
        assert_eq!(
            visible(View {
                left: 0.5 - 1. / world_size(18),
                ..v
            })
            .len(),
            3
        );
        assert_eq!(visible(View { top: -1., ..v }).len(), 0);
        assert_eq!(
            visible(View {
                width: 10000.,
                height: 8000.,
                ..v
            })
            .len(),
            MAX_VISIBLE
        );
    }
}
