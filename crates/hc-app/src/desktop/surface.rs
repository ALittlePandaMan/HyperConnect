//! Projection chrome. All controls here belong to the local GPUI window.
use super::*;
use cast::Navigation;
use image::AnimationDecoder;
use std::sync::OnceLock;

macro_rules! picture {
    ($name:literal) => {{
        static RESOURCE: OnceLock<Arc<RenderImage>> = OnceLock::new();
        img(RESOURCE
            .get_or_init(|| {
                decode_icon(include_bytes!(concat!(
                    "../../assets/mi/cast/",
                    $name,
                    ".png"
                )))
            })
            .clone())
    }};
}
pub(crate) fn animation() -> Arc<RenderImage> {
    static LOADING: OnceLock<Arc<RenderImage>> = OnceLock::new();
    LOADING
        .get_or_init(|| {
            let data = include_bytes!("../../assets/mi/cast/loading.gif");
            let decoder = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(data))
                .expect("loading GIF");
            let mut frames = decoder
                .into_frames()
                .collect_frames()
                .expect("loading frames");
            for frame in &mut frames {
                for pixel in frame.buffer_mut().pixels_mut() {
                    pixel.0.swap(0, 2);
                }
            }
            Arc::new(RenderImage::new(frames))
        })
        .clone()
}
impl Projection {
    pub(super) fn message(&self, locked: bool) -> impl IntoElement {
        let (icon, title, hint) = if let Some(error) = self.finished {
            (div().into_any_element(), "投屏已结束", error.to_owned())
        } else if locked {
            (
                picture!("error_lock@250").size(px(56.)).into_any_element(),
                "手机解锁",
                "手机已锁屏，请在手机端解锁屏幕".to_owned(),
            )
        } else {
            (
                img(animation())
                    .id("cast-wait")
                    .size(px(84.))
                    .mb(px(16.))
                    .into_any_element(),
                "正在连接",
                format!("请确保“{}”在附近，已开启蓝牙和WLAN", self.phone),
            )
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                picture!("back")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(gpui::ObjectFit::Fill),
            )
            .child(
                div()
                    .relative()
                    .px(px(15.))
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_center()
                    .child(icon)
                    .child(
                        div()
                            .mt(px(8.))
                            .text_size(px(18.))
                            .line_height(px(24.))
                            .text_color(rgb(0x3a3e45))
                            .child(title),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .text_color(rgb(0x6b6f77))
                            .child(hint),
                    ),
            )
    }
    pub(super) fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let max = chrome::zoomed(window);
        let pinned = chrome::pinned(window);
        let palette = ThemePalette::for_mode(ThemeMode::Light);
        let button =
            |id: &'static str, name: &'static str, control: WindowControlArea, image: gpui::Img| {
                div()
                    .id(id)
                    .aria_label(name)
                    .w(px(48.))
                    .h_full()
                    .when(id != "cast-max", |b| b.window_control_area(control))
                    .when(id == "cast-max", |b| {
                        b.on_click(|_, w, cx| {
                            cx.stop_propagation();
                            chrome::toggle_zoom(w)
                        })
                    })
                    .hover(move |s| s.bg(rgb(palette.surface_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(image.size(px(TOP)).flex_shrink_0())
            };
        div()
            .w_full()
            .h(px(TOP))
            .flex_shrink_0()
            .flex()
            .items_center()
            .bg(rgb(0xf8f8f8))
            .child(
                div()
                    .id("cast-pin")
                    .aria_label(if pinned {
                        "取消置顶"
                    } else {
                        "置顶投屏窗口"
                    })
                    .cursor_pointer()
                    .w(px(48.))
                    .h_full()
                    .hover(move |s| s.bg(rgb(palette.surface_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        if !chrome::toggle_pin(window)
                            && let Some(owner) = this.owner.downcast::<HyperConnectApp>()
                        {
                            let _ = owner.update(cx, |app, _, cx| {
                                app.toast.show("无法切换投屏窗口置顶状态。");
                                cx.notify();
                            });
                        }
                        cx.notify();
                    }))
                    .child(tinted_svg(
                        include_bytes!("../../assets/mi/cast/pin.svg"),
                        18.,
                        if pinned { 0x3478ff } else { 0x202124 },
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(button(
                "cast-min",
                "最小化",
                WindowControlArea::Min,
                picture!("mix_normal@300"),
            ))
            .child(button(
                "cast-max",
                if max { "还原" } else { "最大化" },
                WindowControlArea::Max,
                if max {
                    picture!("res_normal@300")
                } else {
                    picture!("max_normal@300")
                },
            ))
            .child(window_close_button("cast-close", 48., 0x202124, palette))
    }
    pub(super) fn navigation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = div()
            .w_full()
            .h(px(BOTTOM))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_around()
            .bg(rgb(0xf8f8f8));
        for (label, key, icon) in [
            ("最近任务", Navigation::Recents, picture!("menu_normal@300")),
            ("桌面", Navigation::Home, picture!("home_normal@300")),
            ("返回", Navigation::Back, picture!("back_normal@300")),
        ] {
            bar = bar.child(
                div()
                    .id(label)
                    .aria_label(label)
                    .w(px(70.))
                    .h(px(36.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .rounded(px(8.))
                    .hover(|s| s.bg(rgb(0xe8e8e8)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        this.navigate(key, cx)
                    }))
                    .child(icon.size(px(40.)).flex_shrink_0()),
            );
        }
        bar
    }
}

#[test]
fn connection_uses_a_real_loading_animation() {
    assert!(animation().frame_count() > 1);
}
