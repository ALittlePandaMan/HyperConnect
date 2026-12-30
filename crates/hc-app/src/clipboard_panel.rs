//! A non-modal, primary-display flyout. It never synthesizes Ctrl+V.
use super::*;
use components::flyout;
use gpui::{FocusHandle, RenderImage, WindowHandle};
use hc_runtime::clipboard_history::{History, Preview};
use std::{collections::BTreeMap, sync::Arc};

const WIDTH: f32 = 328.;
const MAX_HEIGHT: f32 = 568.;
const RADIUS: f32 = 16.;
const HEADER: f32 = 47.;
const EMPTY_BODY: f32 = 76.;
const CARD_BODY: f32 = 74.5;
const PHONE_FOOTER: f32 = 42.;
const GAP: f32 = 11.5;
const LIST_PADDING: f32 = 12.;
#[cfg(test)]
use components::flyout::MARGIN;
const PHONE: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><path d="M4 1.2H8Q9 1.2 9 2.2V9.8Q9 10.8 8 10.8H4Q3 10.8 3 9.8V2.2Q3 1.2 4 1.2ZM5 9.1H7" fill="none" stroke="black" stroke-width="0.85" stroke-linecap="round"/></svg>"#;

fn content_height(cards: &[Preview]) -> f32 {
    let body = if cards.is_empty() {
        EMPTY_BODY
    } else {
        let phone_rows = cards.iter().filter(|card| card.from_phone).count();
        CARD_BODY * cards.len() as f32
            + PHONE_FOOTER * phone_rows as f32
            + GAP * (cards.len() - 1) as f32
            + LIST_PADDING
    };
    // Include both one-pixel borders. Round up to avoid clipping fractional rows.
    (2. + HEADER + body).ceil()
}

fn panel_bounds(area: Bounds<gpui::Pixels>, cards: &[Preview]) -> Bounds<gpui::Pixels> {
    flyout::bounds(area, WIDTH, content_height(cards).min(MAX_HEIGHT))
}

fn options(cx: &App, cards: &[Preview]) -> Option<WindowOptions> {
    flyout::options(cx, WIDTH, content_height(cards).min(MAX_HEIGHT), true)
}

#[derive(Default)]
pub(super) struct Controller {
    history: Option<History>,
    version: (u64, u64),
    window: Option<WindowHandle<Panel>>,
    opening: bool,
    registered: bool,
    retry: Option<Instant>,
}

impl Controller {
    pub(crate) fn is_open(&self, cx: &App) -> bool {
        self.opening || self.window.is_some_and(|w| w.read(cx).is_ok())
    }
}

impl HyperConnectApp {
    pub(super) fn poll_clipboard_panel(&mut self, cx: &mut Context<Self>) {
        let profile = match &self.state.login {
            hc_account::login::Status::Personal(user) => {
                user.cloud_profile().map(|id| *id.as_bytes())
            }
            _ => None,
        };
        let panel = &mut self.clipboard_panel;
        panel.history = self.backend.poll_clipboard_history(profile);
        let enabled = panel.history.is_some();
        if let Some(tray) = &self._tray
            && enabled != panel.registered
            && panel.retry.is_none_or(|at| Instant::now() >= at)
        {
            if tray.clipboard_shortcut(enabled) {
                panel.registered = enabled;
                panel.retry = None;
            } else {
                if panel.retry.is_none() && enabled {
                    self.toast
                        .show("Alt+V 暂时不可用，请检查是否有其他应用占用该快捷键。");
                    cx.notify();
                }
                panel.retry = Some(Instant::now() + Duration::from_secs(15));
            }
        }
        let version = panel
            .history
            .as_ref()
            .map(History::version)
            .unwrap_or_default();
        if version != panel.version {
            let previous = std::mem::replace(&mut panel.version, version);
            if let Some(handle) = panel.window {
                if previous.0 != version.0 {
                    panel.window = None;
                    let _ = handle.update(cx, |_, w, _| w.remove_window());
                } else if handle
                    .update(cx, |view, w, cx| {
                        view.reload(w, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    panel.window = None;
                }
            }
        }
    }

    pub(super) fn toggle_clipboard_panel(&mut self, cx: &mut Context<Self>) {
        let panel = &mut self.clipboard_panel;
        if panel.opening {
            return;
        }
        if let Some(handle) = panel.window.take()
            && handle.update(cx, |_, w, _| w.remove_window()).is_ok()
        {
            return;
        }
        let Some(history) = panel.history.clone() else {
            return;
        };
        let generation = panel.version.0;
        let Some(options) = options(cx, &history.previews(generation)) else {
            return;
        };
        let font = self.font_family.clone();
        let palette = ThemePalette::for_mode(self.state.theme);
        panel.opening = true;
        let pending = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Panel::new(history, generation, font, palette, window, cx))
        });
        cx.spawn(async move |this, cx| {
            let opened = pending.await;
            let _ = this.update(cx, |app, cx| {
                let state = &mut app.clipboard_panel;
                state.opening = false;
                if let Ok(handle) = opened {
                    if state.version.0 == generation {
                        state.window = Some(handle);
                        let _ = handle.update(cx, |view, w, cx| {
                            view.reload(w, cx);
                            w.activate_window();
                            cx.notify();
                        });
                    } else {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
                }
            });
        })
        .detach();
    }
}

struct Panel {
    history: History,
    generation: u64,
    font: SharedString,
    palette: ThemePalette,
    focus: FocusHandle,
    cards: Vec<Preview>,
    images: BTreeMap<u64, Arc<RenderImage>>,
    busy: bool,
    toast: toast::Toast,
}

impl Panel {
    fn new(
        history: History,
        generation: u64,
        font: SharedString,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.set_window_title("剪贴板");
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.observe_window_activation(window, |_, w, _| {
            if !w.is_window_active() {
                w.remove_window();
            }
        })
        .detach();
        cx.on_release(|this: &mut Self, cx| {
            for image in std::mem::take(&mut this.images).into_values() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut result = Self {
            history,
            generation,
            font,
            palette,
            focus,
            cards: Vec::new(),
            images: BTreeMap::new(),
            busy: false,
            toast: Default::default(),
        };
        result.reload(window, cx);
        result
    }
    fn reload(&mut self, window: &mut Window, cx: &mut App) {
        self.set_cards(self.history.previews(self.generation), window, cx);
    }

    fn set_cards(&mut self, cards: Vec<Preview>, window: &mut Window, cx: &mut App) {
        self.cards = cards;
        self.prepare_images(window);
        if let Some(display) = cx.primary_display() {
            let target = panel_bounds(display.visible_bounds(), &self.cards);
            flyout::resize_from_bottom(window, target.size.height, cx);
        }
    }
    fn prepare_images(&mut self, window: &mut Window) {
        self.images.retain(|id, image| {
            if self.cards.iter().any(|e| e.id == *id) {
                true
            } else {
                let _ = window.drop_image(image.clone());
                false
            }
        });
        for card in &self.cards {
            if let Some(thumbnail) = &card.thumbnail {
                self.images.entry(card.id).or_insert_with(|| {
                    let mut pixels = thumbnail.as_ref().clone();
                    for pixel in pixels.pixels_mut() {
                        pixel.0.swap(0, 2);
                    }
                    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                        pixels
                    )]))
                });
            }
        }
    }
    fn copy(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.toast.clear();
        let history = self.history.clone();
        let handle = Window::window_handle(window);
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move { history.restore(id) })
                .await;
            let _ = handle.update(cx, |_, w, cx| {
                if ok {
                    w.remove_window();
                } else {
                    let _ = this.update(cx, |view, cx| {
                        view.busy = false;
                        view.toast.show("复制失败，请重试");
                        cx.spawn(async move |weak, cx| {
                            cx.background_executor().timer(toast::LIFETIME).await;
                            let _ = weak.update(cx, |view, cx| {
                                if view.toast.expire(Instant::now()) {
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }
    fn card(&self, entry: &Preview, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = self.palette;
        let id = entry.id;
        let thumb = self.images.get(&id);
        let mut body = div()
            .h(px(CARD_BODY))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(10.));
        if let Some(img) = thumb {
            body = body.child(
                div()
                    .size(px(42.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .overflow_hidden()
                    .bg(rgb(if p.is_dark { 0x3a3a3a } else { 0xf1f1f1 }))
                    .child(
                        gpui::img(img.clone())
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    ),
            );
        } else if entry.file_count > 0 {
            body = body.child(
                div()
                    .size(px(42.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(share_attachment(hc_runtime::transfer::FileKind::of(
                        &entry.label,
                    ))),
            );
        }
        body = body.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(15.))
                .line_height(px(22.))
                .child(entry.label.clone()),
        );
        if entry.file_count > 1 {
            body = body.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(rgb(p.text_secondary))
                    .child(format!("共 {} 项", entry.file_count)),
            );
        }
        div()
            .id(("clipboard-card", id))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .px(px(16.))
            .rounded(px(16.))
            .cursor_pointer()
            .bg(rgb(if p.is_dark { 0x323232 } else { 0xfafafa }))
            .hover(move |s| s.bg(rgb(if p.is_dark { 0x404040 } else { 0xffffff })))
            .active(move |s| s.bg(rgb(p.surface_hover)))
            .shadow(vec![BoxShadow {
                color: rgba(0x0000000b).into(),
                offset: point(px(0.), px(5.)),
                blur_radius: px(19.),
                spread_radius: px(0.),
                inset: false,
            }])
            .on_click(cx.listener(move |panel, _, window, cx| panel.copy(id, window, cx)))
            .child(body)
            .when(entry.from_phone, |card| {
                card.child(
                    div()
                        .h(px(PHONE_FOOTER))
                        .w_full()
                        .flex()
                        .items_center()
                        .border_t_1()
                        .border_color(rgb(if p.is_dark { 0x535353 } else { 0xd5d5d5 }))
                        .text_size(px(10.))
                        .text_color(rgb(p.text_muted))
                        .child(tinted_svg(PHONE, 11., p.text_muted))
                        .child("来自我的手机"),
                )
            })
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let list = if self.cards.is_empty() {
            empty_state("当前剪贴板无内容", p)
                .text_size(px(14.))
                .into_any_element()
        } else {
            div()
                .id("clipboard-entries")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .px(px(LIST_PADDING))
                .pb(px(LIST_PADDING))
                .flex()
                .flex_col()
                .gap(px(GAP))
                .children(self.cards.iter().map(|card| self.card(card, cx)))
                .into_any_element()
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(self.font.clone())
            .bg(rgb(if p.is_dark { 0x232323 } else { 0xf1f1f1 }))
            .text_color(rgb(p.text_primary))
            .border_1()
            .border_color(rgb(if p.is_dark { 0x4f4f4f } else { 0xbbbbbb }))
            .rounded(px(RADIUS))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, key: &gpui::KeyDownEvent, w, _| {
                if key.keystroke.key == "escape" {
                    w.remove_window()
                }
            }))
            .child(
                div()
                    .h(px(HEADER))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl(px(13.))
                    .pr(px(7.))
                    .text_size(px(14.))
                    .text_color(rgb(if p.is_dark { 0xd6d6d6 } else { 0x525252 }))
                    .child("剪贴板")
                    .child(
                        div()
                            .id("clipboard-close")
                            .size(px(32.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .rounded_full()
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .on_click(|_, w, _| w.remove_window())
                            .child(tinted_svg(SVG_WIN_CLOSE, 22., p.text_primary)),
                    ),
            )
            .child(list)
            .children(
                self.toast
                    .render_at(WIDTH, HEADER, None, cx, |panel| &mut panel.toast),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "interactive Windows preview with generated sample rows and no clipboard access"]
    fn isolated_clipboard_preview() {
        let (tx, rx) = mpsc::channel();
        application()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                let config = options(cx, &[]).unwrap();
                let font = resolve_preferred_font(cx);
                let pending = cx.open_window(config, move |window, cx| {
                    cx.new(|cx| {
                        let panel = Panel::new(
                            History::default(),
                            0,
                            font,
                            ThemePalette::for_mode(ThemeMode::Light),
                            window,
                            cx,
                        );
                        window.set_window_title("HC-RS Clipboard Preview");
                        panel
                    })
                });
                cx.spawn(async move |cx| {
                    let handle = pending.await.unwrap();
                    let image = Arc::new(
                        image::load_from_memory(include_bytes!("../assets/mi/mirror.png"))
                            .unwrap()
                            .into_rgba8(),
                    );
                    let mut ok = true;
                    for count in [0, 1, 4, 12, 0] {
                        let cards = (0..count)
                            .map(|i| {
                                let mut row = fixture(i);
                                if i < 2 {
                                    row.file_count = 1;
                                    row.thumbnail = Some(image.clone());
                                    row.label = format!("{i:013}.bmp");
                                }
                                row
                            })
                            .collect();
                        if handle
                            .update(cx, |panel, w, cx| {
                                panel.set_cards(cards, w, cx);
                                cx.notify();
                            })
                            .is_err()
                        {
                            ok = false;
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(900))
                            .await;
                        ok &= handle
                            .update(cx, |panel, w, cx| {
                                let expected = panel_bounds(
                                    cx.primary_display().unwrap().visible_bounds(),
                                    &panel.cards,
                                )
                                .size;
                                let actual = w.viewport_size();
                                println!("rows={count} target={expected:?} viewport={actual:?}");
                                panel.images.len() == count.min(2) as usize
                                    && (f32::from(actual.width - expected.width)).abs() < 2.
                                    && (f32::from(actual.height - expected.height)).abs() < 2.
                            })
                            .unwrap_or(false);
                    }
                    let _ = tx.send(ok);
                    let _ = handle.update(cx, |_, w, _| w.remove_window());
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        assert!(rx.recv().unwrap());
    }

    fn fixture(i: u64) -> Preview {
        Preview {
            id: i + 1,
            label: if i == 2 {
                "这是一条很长的剪贴板记录，用来检查省略效果".to_owned()
            } else {
                format!("剪贴板测试 {}", i + 1)
            },
            from_phone: i == 3,
            file_count: 0,
            thumbnail: None,
        }
    }

    #[test]
    fn grows_with_rows_and_accounts_for_phone_labels() {
        let area = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(800.)));
        let height = |rows| f32::from(panel_bounds(area, rows).size.height);
        let cards: Vec<_> = (0..20).map(fixture).collect();
        assert_eq!(height(&[]), 125.);
        assert_eq!(height(&cards[..1]), 136.);
        assert_eq!(height(&cards[3..4]) - height(&cards[..1]), PHONE_FOOTER);
        assert_eq!(height(&cards[..4]), 436.);
        assert_eq!(height(&cards), MAX_HEIGHT);
    }

    #[test]
    fn stays_in_the_primary_work_area() {
        let cards: Vec<_> = (0..20).map(fixture).collect();
        for (x, y, w, h) in [
            (0., 0., 1280., 700.),
            (60., 48., 700., 500.),
            (-880., 0., 300., 450.),
        ] {
            let area = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
            for rows in [&cards[..0], &cards[..1], &cards[..4], &cards[..]] {
                let panel = panel_bounds(area, rows);
                assert!(panel.origin.x >= area.origin.x + px(MARGIN));
                assert!(panel.origin.y >= area.origin.y + px(MARGIN));
                assert_eq!(panel.origin.x + panel.size.width, px(x + w - MARGIN));
                assert_eq!(panel.origin.y + panel.size.height, px(y + h - MARGIN));
            }
        }
    }
}
