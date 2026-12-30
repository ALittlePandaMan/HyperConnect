//! All phone surfaces resolve artwork by the model, independently of the
//! selected device, its display alias, list index or pairing state.
use super::*;
use gpui::RenderImage;
use hc_account::personal::cloud::find::DeviceCard;
use hc_runtime::device_art::{Artwork, EDGE, Model, Request};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

const LIMIT: usize = 16;
const BUILTIN: &str = "Xiaomi 14";

#[derive(Default)]
pub(super) struct PhoneArt {
    entries: BTreeMap<Model, Entry>,
    waiting: RefCell<VecDeque<Model>>,
    active: Option<(Model, Request)>,
    next_start: Option<Instant>,
}
struct Entry {
    image: Option<Arc<RenderImage>>,
    name: String,
    used: Cell<Instant>,
    retry: Option<Instant>,
}

impl PhoneArt {
    fn remember(&self, model: &Model) {
        let mut waiting = self.waiting.borrow_mut();
        if waiting.len() < LIMIT
            && !waiting.contains(model)
            && !self.active.as_ref().is_some_and(|(key, _)| key == model)
        {
            waiting.push_back(model.clone());
        }
    }

    fn image(
        &self,
        model: Option<&Model>,
        kind: Option<hc_core::MobileKind>,
        height: f32,
    ) -> gpui::AnyElement {
        let Some(model) = model else {
            return if kind == Some(hc_core::MobileKind::Tablet) {
                unknown_tablet(height)
            } else {
                unknown_phone(height)
            };
        };
        if model.name() == BUILTIN {
            return phone_illustration(height, None);
        }
        let tablet = self
            .name(model)
            .split_whitespace()
            .any(|part| part == "Pad");
        let fallback = || {
            if tablet {
                unknown_tablet(height)
            } else {
                unknown_phone(height)
            }
        };
        if let Some(entry) = self.entries.get(model) {
            entry.used.set(Instant::now());
            if let Some(image) = &entry.image {
                if tablet {
                    return gpui::img(image.clone())
                        .size(px(height))
                        .flex_shrink_0()
                        .object_fit(gpui::ObjectFit::Contain)
                        .into_any_element();
                }
                return phone_illustration(height, Some(image.clone()));
            }
            if entry.retry.is_some_and(|when| Instant::now() < when) {
                return fallback();
            }
        }
        self.remember(model);
        fallback()
    }

    pub fn poll(&mut self, backend: &Backend, window: &mut Window) -> bool {
        let now = Instant::now();
        let mut changed = false;
        if let Some((model, task)) = &self.active {
            let Some(result) = task.poll() else {
                return false;
            };
            let model = model.clone();
            self.active = None;
            let entry = match result {
                Some(Artwork { bgra, display_name }) => {
                    let image = image::RgbaImage::from_raw(EDGE, EDGE, bgra).map(|pixels| {
                        Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                            pixels
                        )]))
                    });
                    Entry {
                        image,
                        name: display_name,
                        used: Cell::new(now),
                        retry: None,
                    }
                }
                None => Entry {
                    image: None,
                    name: model.name().into(),
                    used: Cell::new(now),
                    retry: Some(now + Duration::from_secs(300)),
                },
            };
            if let Some(old) = self.entries.insert(model, entry).and_then(|e| e.image) {
                let _ = window.drop_image(old);
            }
            changed = true;
        }
        if self.next_start.is_some_and(|when| now < when) {
            return changed;
        }
        if let Some(key) = self.waiting.get_mut().pop_front() {
            if self.entries.len() >= LIMIT && !self.entries.contains_key(&key) {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.used.get())
                    .filter(|(_, e)| now.duration_since(e.used.get()) > Duration::from_secs(10))
                    .map(|(k, _)| k.clone())
                else {
                    return changed;
                };
                if let Some(image) = self.entries.remove(&oldest).and_then(|e| e.image) {
                    let _ = window.drop_image(image);
                }
            }
            self.active = Some((key.clone(), backend.request_phone_art(key)));
            self.next_start = Some(now + Duration::from_millis(500));
        }
        changed
    }

    pub fn clear(&mut self, window: &mut Window) {
        for image in std::mem::take(&mut self.entries)
            .into_values()
            .filter_map(|e| e.image)
        {
            let _ = window.drop_image(image);
        }
        *self = Self::default();
    }

    pub fn name<'a>(&'a self, model: &'a Model) -> &'a str {
        self.entries
            .get(model)
            .map_or(model.name(), |entry| entry.name.as_str())
    }

    pub fn card_model(device: &DeviceCard) -> Option<Model> {
        if device.audio {
            return None;
        }
        device
            .model
            .as_deref()
            .and_then(Model::from_field)
            .or_else(|| Model::from_label(&device.label))
    }

    pub fn card_image(&self, device: &DeviceCard, scale: f32) -> gpui::AnyElement {
        if device.audio {
            return earbuds_icon(scale);
        }
        self.image(Self::card_model(device).as_ref(), None, 40. * scale)
    }

    pub fn card_title(&self, device: &DeviceCard) -> String {
        let model = Self::card_model(device);
        self.caption(&device.label, model.as_ref())
    }

    pub fn caption(&self, label: &str, model: Option<&Model>) -> String {
        let Some(key) = model else {
            return label.into();
        };
        let name = self.name(key);
        if label == key.name()
            || matches!(
                label,
                "小米手机" | "手机" | "小米设备" | "平板" | "小米平板"
            )
        {
            name.to_owned()
        } else if Model::from_label(label).as_ref() == Some(key) || label.ends_with(name) {
            label.into()
        } else {
            format!("{label} · {name}")
        }
    }
}

impl HyperConnectApp {
    pub(super) fn phone_model(&self, label: Option<&str>) -> Option<Model> {
        let label = label?;
        // A nickname can be useful locally but must never enter a network request.
        let mut matches = self
            .find_devices
            .iter()
            .flat_map(|view| &view.0.devices)
            .filter(|device| !device.audio && device.label == label);
        if let Some(one) = matches.next()
            && matches.next().is_none()
            && let Some(model) = PhoneArt::card_model(one)
        {
            return Some(model);
        }
        Model::from_label(label)
    }

    pub(super) fn phone_image(
        &self,
        model: Option<&Model>,
        kind: Option<hc_core::MobileKind>,
        height: f32,
    ) -> gpui::AnyElement {
        self.phone_art.image(model, kind, height)
    }
}
