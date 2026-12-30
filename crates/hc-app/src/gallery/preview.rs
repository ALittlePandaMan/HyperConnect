use super::*;

const INFO:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="black" fill="none" stroke-linecap="round" stroke-width="1.6"><circle cx="12" cy="12" r="9.3"/><path d="M12 11v6m0-10v.5"/></svg>"#;
const ROTATE:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="black" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="1.6"><rect x="3" y="6" width="14" height="14" rx="3"/><path d="M21 10q0-8-9-8m2-1-2 1.5 2 2"/></svg>"#;
const NEXT:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="black" stroke-width="1.7" fill="none" stroke-linecap="round"><path d="M8 3l9 9-9 9"/></svg>"#;
const PREV:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" stroke="black" stroke-width="1.7" fill="none" stroke-linecap="round"><path d="M16 3l-9 9 9 9"/></svg>"#;

impl GalleryView {
    pub(super) fn stop_video(&mut self) {
        self.video_pending = None;
        #[cfg(windows)]
        {
            self.player = None;
        }
    }
}

impl HyperConnectApp {
    pub(crate) fn present_gallery_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.page != NavPage::Gallery
            || !self.state.login.signed_in()
            || self.gallery.preview.is_none()
        {
            self.gallery.stop_video();
            return;
        }
        #[cfg(windows)]
        {
            let selected = self.gallery.selection_key();
            let Some(player) = &mut self.gallery.player else {
                return;
            };
            if selected != Some(player.key) {
                self.gallery.stop_video();
                return;
            }
            player.poll();
            if player.status.failed {
                self.gallery.stop_video();
                self.toast
                    .show("视频播放失败，请检查网络或系统解码器后重试");
                return;
            }
            if !player.paused && !player.status.ended {
                window.request_animation_frame();
            }
            if let Some((w, h, pixels)) = player.status.frame.take() {
                self.gallery.drop_original(window, cx);
                self.gallery.original = GalleryView::render_image(w, h, pixels);
            }
        }
    }

    fn launch_gallery_video(&mut self, key: u64, cx: &mut Context<Self>) {
        if !self.state.login.signed_in()
            || self.gallery.preview.is_none()
            || self.gallery.selection_key() != Some(key)
            || !self.gallery.can_act()
        {
            return;
        }
        self.request_gallery(AppCommand::Gallery(GalleryCommand::Play(key)), cx);
        if self.gallery.busy || self.gallery.deferred.is_some() {
            self.gallery.video_pending = Some(key);
        }
    }

    pub(super) fn open_photo(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery.can_act() {
            return;
        }
        let Some(photo) = self.gallery.photos.get(index) else {
            return;
        };
        let key = photo.key;
        let video = photo.video_seconds.is_some();
        self.gallery.stop_video();
        self.gallery.drop_original(window, cx);
        self.gallery.details = false;
        self.gallery.advance = false;
        self.gallery.preview = Some(index);
        self.gallery.checked.clear();
        self.gallery.checked.insert(key);
        self.state.gallery_more_open = false;
        self.state.gallery_scope_menu_open = false;
        if video {
            self.launch_gallery_video(key, cx);
        } else if self.state.gallery_scope != GalleryScope::RecentlyDeleted {
            self.request_gallery(AppCommand::PreviewGalleryPhoto(key), cx);
        }
        cx.notify();
    }

    fn rotate_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = &self.gallery.original else {
            return;
        };
        let size = image.size(0);
        let Some(bytes) = image.as_bytes(0) else {
            return;
        };
        let Some(data) =
            RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, bytes.to_vec())
        else {
            return;
        };
        let turned = image::imageops::rotate270(&data);
        self.gallery.drop_original(window, cx);
        self.gallery.original = Some(Arc::new(RenderImage::new(smallvec![Frame::new(turned)])));
        cx.notify();
    }

    pub(crate) fn gallery_preview(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let index = self.gallery.preview?;
        let photo = self.gallery.photos.get(index)?;
        let ink = toolbar_ink(p);
        let image = self.gallery.original.as_ref().or(photo.image.as_ref());
        let time = photo_time(photo.taken);
        let date = time
            .as_ref()
            .map(|z| {
                if z.year() == jiff::Zoned::now().year() {
                    format!("{}月{}日", z.month(), z.day())
                } else {
                    format!("{}年{}月{}日", z.year(), z.month(), z.day())
                }
            })
            .unwrap_or_else(|| "日期未知".into());
        let clock = time
            .map(|z| format!("{:02}:{:02}", z.hour(), z.minute()))
            .unwrap_or_default();
        let header = page_header((layout.page_inset - 8.).max(4.))
            .gap(px(6.))
            .child(
                icon_button("gallery-close-preview", "返回照片", p)
                    .size(px(40.))
                    .child(icon_gallery_back(ink))
                    .on_click(cx.listener(|app, _, w, cx| {
                        if matches!(
                            app.gallery.deferred,
                            Some(
                                AppCommand::PreviewGalleryPhoto(_)
                                    | AppCommand::Gallery(GalleryCommand::Play(_))
                            )
                        ) {
                            app.gallery.deferred = None;
                        }
                        app.gallery.stop_video();
                        app.gallery.preview = None;
                        app.gallery.advance = false;
                        app.gallery.details = false;
                        app.gallery.drop_original(w, cx);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(17.))
                            .line_height(px(24.))
                            .child(date),
                    )
                    .child(
                        div()
                            .text_color(rgb(p.text_secondary))
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .child(clock),
                    ),
            )
            .child(
                tools()
                    .gap(px(0.))
                    .child(
                        icon_button("photo-info", "信息", p)
                            .child(tinted_svg(INFO, 20., ink))
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.gallery.details = true;
                                app.scrolls
                                    .gallery_details
                                    .handle
                                    .set_offset(point(px(0.), px(0.)));
                                cx.notify();
                            })),
                    )
                    .when(
                        self.state.gallery_scope != GalleryScope::RecentlyDeleted
                            && photo.video_seconds.is_none(),
                        |tools| {
                            tools.child(
                                icon_button("photo-rotate", "向左旋转", p)
                                    .child(tinted_svg(ROTATE, 20., ink))
                                    .when(self.gallery.original.is_none(), |s| s.opacity(0.35))
                                    .on_click(
                                        cx.listener(|app, _, w, cx| app.rotate_preview(w, cx)),
                                    ),
                            )
                        },
                    )
                    .when_else(
                        self.state.gallery_scope == GalleryScope::RecentlyDeleted,
                        |tools| {
                            tools.child(
                                icon_button("photo-recover", "恢复", p)
                                    .child(icon_gallery_recover(ink))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.use_gallery_action(GalleryAction::Recover, cx)
                                    })),
                            )
                        },
                        |tools| {
                            tools
                                .child(
                                    icon_button(
                                        "photo-download",
                                        if photo.video_seconds.is_some() {
                                            "下载视频"
                                        } else {
                                            "下载原图"
                                        },
                                        p,
                                    )
                                    .when(!self.gallery.can_act(), |s| s.opacity(0.35))
                                    .child(icon_gallery_download(ink))
                                    .on_click(cx.listener(
                                        |app, _, _, cx| {
                                            app.use_gallery_action(GalleryAction::Download, cx)
                                        },
                                    )),
                                )
                                .child(
                                    icon_button("photo-delete", "移入最近删除", p)
                                        .when(!self.gallery.can_act(), |s| s.opacity(0.35))
                                        .child(icon_gallery_trash(ink))
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            app.use_gallery_action(GalleryAction::Delete, cx)
                                        })),
                                )
                        },
                    ),
            );
        let nav = |next: bool, cx: &mut Context<Self>| {
            let (id, label, svg) = if next {
                ("photo-next", "下一张", NEXT)
            } else {
                ("photo-prev", "上一张", PREV)
            };
            let margin = if layout.compact_main { 12. } else { 44. };
            control(id, p)
                .aria_label(label)
                .size(px(if layout.compact_main { 44. } else { 60. }))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .absolute()
                .when(next, |s| s.right(px(margin)))
                .when(!next, |s| s.left(px(margin)))
                .bg(rgba(if p.is_dark { 0x222222af } else { 0xffffffaa }))
                .hover(move |s| s.bg(rgb(p.surface)))
                .child(tinted_svg(svg, 24., p.text_muted))
                .on_click(cx.listener(move |app, _, w, cx| {
                    if next && index + 1 == app.gallery.photos.len() {
                        app.gallery.advance = true;
                        app.gallery.retry_at = None;
                    } else if let Some(pos) = if next {
                        index.checked_add(1)
                    } else {
                        index.checked_sub(1)
                    } {
                        app.open_photo(pos, w, cx);
                    }
                }))
        };
        Some(
            div()
                .size_full()
                .relative()
                .bg(rgb(p.surface))
                .flex()
                .flex_col()
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .relative()
                        .group("preview-content")
                        .overflow_hidden()
                        .children(
                            (image.is_none() && (!photo.attempted || !self.gallery.can_act()))
                                .then(|| skeleton("gallery-preview-loading", p, div().size_full())),
                        )
                        .children(
                            (image.is_none() && photo.attempted && self.gallery.can_act())
                                .then(|| icon_gallery_sized(48.)),
                        )
                        .children(image.map(|src| {
                            img(ImageSource::Render(src.clone()))
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                        }))
                        .children(
                            photo
                                .video_seconds
                                .is_some()
                                .then(|| self.video_overlay(photo.key, p, cx)),
                        )
                        .children((index > 0).then(|| nav(false, cx)))
                        .children(
                            (index + 1 < self.gallery.photos.len() || self.gallery.more)
                                .then(|| nav(true, cx)),
                        ),
                )
                .into_any_element(),
        )
    }
}

pub(super) fn photo_time(t: u64) -> Option<jiff::Zoned> {
    if t == 0 {
        return None;
    }
    let millis = if t < 10_000_000_000 { t * 1000 } else { t };
    jiff::Timestamp::from_millisecond(i64::try_from(millis).ok()?)
        .ok()
        .map(|v| v.to_zoned(jiff::tz::TimeZone::system()))
}

fn video_loading() -> gpui::AnyElement {
    div()
        .absolute()
        .w(px(116.))
        .h(px(84.))
        .rounded(px(10.))
        .bg(rgba(0x1c1c1ca6))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.))
        .text_color(rgb(0xffffff))
        .text_size(px(16.))
        .line_height(px(21.))
        .child(
            div()
                .relative()
                .size(px(26.))
                .rounded_full()
                .border_2()
                .border_color(rgb(0xffffff))
                .child(
                    div()
                        .absolute()
                        .size(px(5.))
                        .rounded_full()
                        .bg(rgb(0xffffff))
                        .with_animation(
                            "gallery-buffering",
                            Animation::new(Duration::from_millis(950))
                                .repeat()
                                .with_max_fps(30.),
                            |s, t| {
                                let theta = (t - 0.35) * std::f32::consts::TAU;
                                s.left(px(8.5 + theta.cos() * 6.5))
                                    .top(px(8.5 + theta.sin() * 6.5))
                            },
                        ),
                ),
        )
        .child("正在加载...")
        .into_any_element()
}

impl HyperConnectApp {
    fn video_overlay(&self, key: u64, p: ThemePalette, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.gallery.video_pending == Some(key) {
            return video_loading();
        }
        #[cfg(windows)]
        if let Some(player) = &self.gallery.player {
            if player.status.waiting {
                return video_loading();
            }
            let status = &player.status;
            let play = player.paused || status.ended;
            let progress = (status.position / status.duration.max(0.01)).clamp(0., 1.) as f32;
            let seek_bounds = std::rc::Rc::new(std::cell::Cell::new(None));
            let bounds = seek_bounds.clone();
            const PAUSE:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="black"><rect x="4" y="3" width="4" height="14" rx="1"/><rect x="12" y="3" width="4" height="14" rx="1"/></svg>"#;
            const MUTE:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linejoin="round"><path d="M2 9h4l6-5v16l-6-5H2zM16 9l6 6m0-6l-6 6"/></svg>"#;
            const SOUND:&[u8]=br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2" stroke-linejoin="round"><path d="M2 9h4l6-5v16l-6-5H2zM16 8q4 4 0 8m3-11q7 7 0 14"/></svg>"#;
            let button = |id: &'static str| {
                div()
                    .id(id)
                    .cursor_pointer()
                    .size(px(32.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(rgba(0xffffff22)))
            };
            return div()
                .absolute()
                .bottom(px(16.))
                .w(gpui::relative(0.88))
                .max_w(px(560.))
                .h(px(46.))
                .rounded(px(14.))
                .bg(rgba(0x111111b8))
                .px(px(10.))
                .gap(px(8.))
                .flex()
                .items_center()
                .text_color(rgb(0xffffff))
                .text_size(px(12.))
                .when(!play, |s| {
                    s.opacity(0.)
                        .group_hover("preview-content", |s| s.opacity(1.))
                })
                .child(
                    button("video-toggle")
                        .aria_label(if play { "播放" } else { "暂停" })
                        .child(if play {
                            icon_video_play().into_any_element()
                        } else {
                            tinted_svg(PAUSE, 20., 0xffffff).into_any_element()
                        })
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(player) = &mut app.gallery.player {
                                player.toggle();
                                cx.notify();
                            }
                        })),
                )
                .child(duration_label(status.position as u32))
                .child(
                    div()
                        .on_children_prepainted(move |children, _, _| {
                            bounds.set(children.first().copied())
                        })
                        .id("video-time")
                        .cursor_pointer()
                        .h(px(26.))
                        .flex_1()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h(px(4.))
                                .w_full()
                                .rounded_full()
                                .bg(rgba(0xffffff55))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(progress))
                                        .rounded_full()
                                        .bg(rgb(0xffffff)),
                                ),
                        )
                        .on_click(cx.listener(move |app, event: &gpui::ClickEvent, w, cx| {
                            if let Some(b) = seek_bounds.get()
                                && let Some(player) = &app.gallery.player
                            {
                                let x = f32::from(event.position().x - b.origin.x)
                                    / f32::from(b.size.width).max(1.);
                                player.seek(x as f64);
                                w.request_animation_frame();
                                cx.notify();
                            }
                        })),
                )
                .child(duration_label(status.duration as u32))
                .child(
                    button("video-mute")
                        .aria_label(if player.muted {
                            "取消静音"
                        } else {
                            "静音"
                        })
                        .child(tinted_svg(
                            if player.muted { MUTE } else { SOUND },
                            19.,
                            0xffffff,
                        ))
                        .on_click(cx.listener(|app, _, _, cx| {
                            if let Some(player) = &mut app.gallery.player {
                                player.mute();
                                cx.notify();
                            }
                        })),
                )
                .into_any_element();
        }
        control("play-video", p)
            .absolute()
            .rounded_full()
            .bg(rgba(0x00000088))
            .size(px(50.))
            .flex()
            .items_center()
            .justify_center()
            .aria_label("播放视频")
            .child(icon_video_play())
            .on_click(cx.listener(move |app, _, _, cx| app.launch_gallery_video(key, cx)))
            .into_any_element()
    }
}
