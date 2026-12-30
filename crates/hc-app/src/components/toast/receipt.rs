//! Desktop mode of the global Toast. The main window can stay hidden in the tray.
use super::Toast;
use crate::{components::flyout, *};
use gpui::{AnyWindowHandle, RenderImage, WindowHandle};
use hc_runtime::transfer::{FileKind, Offer, ReceivedFiles};
use std::{collections::VecDeque, sync::Arc};

const WIDTH: f32 = 328.;
const HEIGHT: f32 = 135.;
const LIFETIME: Duration = Duration::from_secs(7);

#[derive(Clone)]
struct Notice {
    offer: Offer,
    files: Option<ReceivedFiles>,
}

impl Notice {
    fn title(&self) -> String {
        let Some(files) = &self.files else {
            return "收到文件请求".into();
        };
        let unit = match files.kind {
            FileKind::Picture => "张照片",
            FileKind::Video => "个视频",
            _ => "个文件",
        };
        format!("已成功接收{}{unit}", self.offer.count)
    }

    fn sender(&self) -> String {
        let name: String = self
            .offer
            .peer
            .chars()
            .filter(|c| {
                !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .take(40)
            .collect();
        let name = name.trim();
        if name.is_empty() {
            "来自我的设备".into()
        } else {
            format!("来自“{name}”")
        }
    }

    fn single(&self) -> Option<&ReceivedFiles> {
        self.files.as_ref().filter(|_| self.offer.count == 1)
    }

    fn valid(&self, pending: Option<&Offer>) -> bool {
        self.files.is_some() || pending == Some(&self.offer)
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Notice>,
    active: Option<WindowHandle<Card>>,
    opening: bool,
}

impl Toast {
    pub(crate) fn received(&mut self, offer: Offer, files: ReceivedFiles) {
        self.receipts.pending.push_back(Notice {
            offer,
            files: Some(files),
        });
    }

    pub(crate) fn transfer_request(&mut self, offer: Offer) {
        self.receipts
            .pending
            .push_front(Notice { offer, files: None });
    }

    pub(crate) fn clear_transfers(&mut self, cx: &mut App) {
        self.receipts.pending.clear();
        if let Some(handle) = self.receipts.active.take() {
            let _ = handle.update(cx, |_, w, _| w.remove_window());
        }
    }
}

impl HyperConnectApp {
    pub(crate) fn poll_transfer_toasts(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.state.system_notification_enabled {
            self.toast.clear_transfers(cx);
            return;
        }
        let pending = self.state.pending.as_ref();
        let queue = &mut self.toast.receipts;
        if let Some(handle) = queue.active {
            if handle
                .update(cx, |card, w, cx| {
                    let now = Instant::now();
                    if !card.notice.valid(pending)
                        || (!card.hovered && !card.busy && now >= card.until)
                    {
                        w.remove_window();
                    } else if card.toast.expire(now) {
                        cx.notify();
                    }
                })
                .is_ok()
            {
                return;
            }
            queue.active = None;
        }
        if queue.pending.is_empty()
            || queue.opening
            || self.toast.confirming()
            || self.clipboard_panel.is_open(cx)
        {
            return;
        }
        let queue = &mut self.toast.receipts;
        queue.pending.retain(|n| n.valid(pending));
        let Some(notice) = queue.pending.front().cloned() else {
            return;
        };
        let Some(options) = flyout::options(cx, WIDTH, HEIGHT, false) else {
            return;
        };
        let id = notice.offer.id.clone();
        let owner = Window::window_handle(window);
        let font = self.font_family.clone();
        let p = ThemePalette::for_mode(self.state.theme);
        queue.opening = true;
        let opening = cx.open_window(options, move |w, cx| {
            cx.new(|cx| Card::new(notice, owner, font, p, w, cx))
        });
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let _ = this.update(cx, |app, cx| {
                let queue = &mut app.toast.receipts;
                queue.opening = false;
                let Some(index) = queue.pending.iter().position(|n| n.offer.id == id) else {
                    if let Ok(handle) = opened {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
                    return;
                };
                let notice = queue.pending.remove(index).unwrap();
                match opened {
                    Ok(handle)
                        if app.state.system_notification_enabled
                            && notice.valid(app.state.pending.as_ref()) =>
                    {
                        queue.active = Some(handle);
                        #[cfg(windows)]
                        if app.state.notification_sound_enabled {
                            use windows_sys::Win32::{
                                System::Diagnostics::Debug::MessageBeep,
                                UI::WindowsAndMessaging::MB_ICONINFORMATION,
                            };
                            // SAFETY: only plays the user's configured information sound.
                            unsafe {
                                MessageBeep(MB_ICONINFORMATION);
                            }
                        }
                    }
                    Ok(handle) => {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
                    Err(_) => {
                        app.toast.show(notice.title());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

struct Card {
    notice: Notice,
    owner: AnyWindowHandle,
    font: SharedString,
    palette: ThemePalette,
    preview: Option<Arc<RenderImage>>,
    until: Instant,
    hovered: bool,
    busy: bool,
    toast: Toast,
}

impl Card {
    fn new(
        notice: Notice,
        owner: AnyWindowHandle,
        font: SharedString,
        palette: ThemePalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.set_window_title("小米互传");
        flyout::resize_from_bottom(window, px(HEIGHT), cx);
        if let Some(files) = notice.files.clone().filter(|f| f.kind == FileKind::Picture) {
            cx.spawn(async move |this, cx| {
                let pixels = cx
                    .background_executor()
                    .spawn(async move { files.thumbnail() })
                    .await;
                if let Some(mut pixels) = pixels {
                    for pixel in pixels.pixels_mut() {
                        pixel.0.swap(0, 2);
                    }
                    let _ = this.update(cx, |card, cx| {
                        card.preview = Some(Arc::new(RenderImage::new(smallvec::smallvec![
                            image::Frame::new(pixels)
                        ])));
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        Self {
            notice,
            owner,
            font,
            palette,
            preview: None,
            until: Instant::now() + LIFETIME,
            hovered: false,
            busy: false,
            toast: Toast::default(),
        }
    }

    fn view_request(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(owner) = self.owner.downcast::<HyperConnectApp>() {
            let _ = owner.update(cx, |app, w, cx| {
                if !self.notice.valid(app.state.pending.as_ref()) || app.toast.confirming() {
                    return;
                }
                if app.state.page == NavPage::Notes {
                    app.request_cloud_save(false, cx);
                }
                app.state.page = NavPage::MiShare;
                app.state.show_devices = false;
                app.state.mobile_nav_overlay = false;
                set_window_visibility(w, true);
                cx.notify();
            });
        }
        window.remove_window();
    }

    fn open(&mut self, file: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(files) = &self.notice.files else {
            return self.view_request(w, cx);
        };
        if file && self.notice.single().is_none() {
            return;
        }
        let path = if file { &files.first } else { &files.directory }.clone();
        let bytes = self.notice.offer.bytes;
        let kind = files.kind;
        let handle = Window::window_handle(w);
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let metadata = std::fs::symlink_metadata(&path).ok()?;
                    if !path.is_absolute() {
                        return None;
                    }
                    if file {
                        if !metadata.is_file() || metadata.len() != bytes {
                            return None;
                        }
                    } else if !metadata.is_dir() {
                        return None;
                    }
                    Some(path)
                })
                .await;
            let _ = handle.update(cx, |_, w, cx| {
                if let Some(path) = result {
                    // Do not execute an unknown attachment or a shell shortcut.
                    if file && kind == FileKind::File {
                        cx.reveal_path(&path);
                    } else {
                        cx.open_with_system(&path);
                    }
                    w.remove_window();
                } else {
                    let _ = this.update(cx, |card, cx| {
                        card.busy = false;
                        card.until = Instant::now() + LIFETIME;
                        card.toast.show(if file {
                            "文件已移动或更改"
                        } else {
                            "找不到接收文件夹"
                        });
                        cx.notify();
                    });
                }
            });
        })
        .detach();
    }

    fn attachment(&self) -> gpui::Div {
        let p = self.palette;
        let kind = self
            .notice
            .files
            .as_ref()
            .map_or(self.notice.offer.file_kind, |f| f.kind);
        let image = match &self.preview {
            Some(img) => gpui::img(img.clone())
                .size_full()
                .object_fit(gpui::ObjectFit::Cover)
                .rounded(px(11.))
                .into_any_element(),
            None => share_attachment(kind).into_any_element(),
        };
        div()
            .relative()
            .size(px(48.))
            .flex_shrink_0()
            .flex()
            .justify_center()
            .items_center()
            .child(image)
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .right_0()
                    .size(px(16.))
                    .rounded(px(5.))
                    .bg(rgb(p.accent))
                    .border_1()
                    .border_color(rgb(p.surface))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon_mishare(0xffffff).size(px(12.))),
            )
    }
}

impl Render for Card {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let single = self.notice.single().is_some();
        let action = |id, label: &'static str, file: bool| {
            let secondary = single && !file;
            let muted = if p.is_dark { p.text_muted } else { 0xbdbdbd };
            control(id, p)
                .h_full()
                .flex()
                .items_center()
                .text_color(rgb(if secondary { muted } else { p.accent }))
                .hover(move |s| s.text_color(rgb(if secondary { p.accent } else { 0x0d6fff })))
                .on_click(cx.listener(move |card, _, w, cx| card.open(file, w, cx)))
                .child(label)
        };
        let right = if self.notice.files.is_some() {
            "存储位置查看"
        } else {
            "查看请求"
        };
        div()
            .id("transfer-toast")
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(rgb(p.surface))
            .rounded(px(16.))
            .px(px(16.))
            .font_family(self.font.clone())
            .text_size(px(14.))
            .font_weight(FontWeight::MEDIUM)
            .flex()
            .flex_col()
            .on_hover(cx.listener(|card, hovered: &bool, _, _| {
                card.hovered = *hovered;
                card.until = Instant::now() + LIFETIME;
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .flex_1()
                    .min_h_0()
                    .pr(px(12.))
                    .child(self.attachment())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(if p.is_dark {
                                        p.text_primary
                                    } else {
                                        0x555555
                                    }))
                                    .line_height(px(20.))
                                    .child(self.notice.title()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(rgb(p.section_header))
                                    .font_weight(FontWeight::NORMAL)
                                    .text_size(px(12.))
                                    .line_height(px(18.))
                                    .child(self.notice.sender()),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(51.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(p.border_subtle))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(12.))
                    .when(single, |d| d.child(action("open-received", "打开", true)))
                    .child(action("show-received", right, false)),
            )
            .child(
                control("close-transfer-toast", p)
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .size(px(28.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(rgb(p.surface_hover)))
                    .on_click(|_, w, _| w.remove_window())
                    .child(tinted_svg(SVG_WIN_CLOSE, 18., p.text_secondary)),
            )
            .children(
                self.toast
                    .render_at(WIDTH, 22., None, cx, |card| &mut card.toast),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn photo(first: PathBuf, count: usize) -> Notice {
        Notice {
            offer: Offer {
                id: count.to_string(),
                device: "phone".into(),
                peer: "我的Xiaomi 14".into(),
                incoming: true,
                count,
                bytes: 1,
                file_kind: FileKind::Picture,
            },
            files: Some(ReceivedFiles {
                directory: first.parent().unwrap().to_owned(),
                first,
                kind: FileKind::Picture,
            }),
        }
    }

    #[test]
    fn only_a_single_completed_file_can_be_opened() {
        let mut n = photo("folder/photo (1).png".into(), 1);
        assert_eq!(n.title(), "已成功接收1张照片");
        assert_eq!(n.sender(), "来自“我的Xiaomi 14”");
        assert!(n.single().unwrap().first.ends_with("photo (1).png"));
        n.offer.count = 3;
        assert_eq!(n.title(), "已成功接收3张照片");
        assert!(n.single().is_none());
        n.files = None;
        assert!(!n.valid(None));
        assert!(n.valid(Some(&n.offer)));
        assert!(n.single().is_none());
    }

    #[test]
    #[ignore = "isolated interactive GPUI test using temporary preview files"]
    fn desktop_receipt_actions_are_right_aligned() {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
        let (tx, rx) = mpsc::channel();
        application()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                let font = resolve_preferred_font(cx);
                cx.spawn(async move |cx| {
                    let mut ok = true;
                    for count in [1, 3] {
                        let root = tempfile::tempdir().unwrap();
                        let path = root.path().join("demo.png");
                        std::fs::write(&path, include_bytes!("../../../assets/mi/mirror.png"))
                            .unwrap();
                        let notice = photo(path, count);
                        let font = font.clone();
                        let open = cx.update(|cx| {
                            let options = flyout::options(cx, WIDTH, HEIGHT, false).unwrap();
                            cx.open_window(options, move |w, cx| {
                                let owner = Window::window_handle(w);
                                cx.new(|cx| {
                                    Card::new(
                                        notice,
                                        owner,
                                        font,
                                        ThemePalette::for_mode(ThemeMode::Light),
                                        w,
                                        cx,
                                    )
                                })
                            })
                        });
                        let handle = open.await.unwrap();
                        cx.background_executor()
                            .timer(Duration::from_millis(1200))
                            .await;
                        ok &= handle
                            .update(cx, |card, w, _| {
                                let view = w.viewport_size();
                                println!(
                                    "count={count} viewport={view:?} thumbnail={} active={}",
                                    card.preview.is_some(),
                                    w.is_window_active()
                                );
                                card.preview.is_some()
                                    && f32::from(view.width - px(WIDTH)).abs() < 2.
                                    && f32::from(view.height - px(HEIGHT)).abs() < 2.
                            })
                            .unwrap_or(false);
                        // Remove the fixture before clicking so no external app can launch.
                        root.close().unwrap();
                        for (x, expected) in [
                            (28., None),
                            (202., (count == 1).then_some("文件已移动或更改")),
                            (270., Some("找不到接收文件夹")),
                        ] {
                            let position = point(px(x), px(110.));
                            AnyWindowHandle::from(handle)
                                .update(cx, |_, w, cx| {
                                    w.dispatch_event(
                                        PlatformInput::MouseMove(MouseMoveEvent {
                                            position,
                                            ..Default::default()
                                        }),
                                        cx,
                                    );
                                    w.dispatch_event(
                                        PlatformInput::MouseDown(MouseDownEvent {
                                            button: MouseButton::Left,
                                            position,
                                            click_count: 1,
                                            ..Default::default()
                                        }),
                                        cx,
                                    );
                                    w.dispatch_event(
                                        PlatformInput::MouseUp(MouseUpEvent {
                                            button: MouseButton::Left,
                                            position,
                                            click_count: 1,
                                            ..Default::default()
                                        }),
                                        cx,
                                    );
                                })
                                .unwrap();
                            cx.background_executor()
                                .timer(Duration::from_millis(120))
                                .await;
                            ok &= handle
                                .update(cx, |card, _, _| {
                                    let got = card
                                        .toast
                                        .current
                                        .as_ref()
                                        .map(|(message, _)| message.as_ref());
                                    println!("count={count} x={x} result={got:?}");
                                    got == expected
                                })
                                .unwrap_or(false);
                        }
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    }
                    let _ = tx.send(ok);
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        assert!(rx.recv().unwrap());
    }
}
