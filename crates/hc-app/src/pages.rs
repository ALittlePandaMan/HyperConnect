use super::*;
type Ui = HyperConnectApp;
impl Ui {
    fn render_gallery_action_icon(action: GalleryAction, color: u32) -> gpui::AnyElement {
        match action {
            GalleryAction::Import => icon_gallery_upload(color).into_any_element(),
            GalleryAction::AddToAlbum => icon_gallery_add_album(color).into_any_element(),
            GalleryAction::CreateAlbum => icon_gallery_create_album(color).into_any_element(),
            GalleryAction::Download => icon_gallery_download(color).into_any_element(),
            GalleryAction::Delete => icon_gallery_trash(color).into_any_element(),
            GalleryAction::Recover => icon_gallery_recover(color).into_any_element(),
            GalleryAction::Refresh => icon_gallery_refresh(color).into_any_element(),
        }
    }

    fn render_gallery_scope_icon(scope: GalleryScope, color: u32) -> gpui::AnyElement {
        match scope {
            GalleryScope::Photos => icon_gallery_scope_photos(color).into_any_element(),
            GalleryScope::Albums => icon_gallery_scope_albums(color).into_any_element(),
            GalleryScope::Videos => icon_gallery_scope_videos(color).into_any_element(),
            GalleryScope::RecentlyDeleted => icon_gallery_scope_trash(color).into_any_element(),
            GalleryScope::Transfers => icon_gallery_download(color).into_any_element(),
        }
    }

    pub(super) fn render_gallery(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if let Some(preview) = self.gallery_preview(p, layout, cx) {
            return preview;
        }
        let scope = self.state.gallery_scope;
        let pad_x = layout.page_inset;
        let visible = |a: GalleryAction| {
            !layout.compact_main
                || match a {
                    GalleryAction::Refresh => true,
                    GalleryAction::Import => self.gallery.selection_key().is_none(),
                    GalleryAction::Download => self.gallery.selection_key().is_some(),
                    _ => false,
                }
        };
        let album = (scope == GalleryScope::Albums)
            .then(|| self.gallery.album_name())
            .flatten();
        let actions = if album.is_some() {
            GalleryScope::Photos.actions()
        } else {
            scope.actions()
        };
        let overflow = actions.iter().any(|a| !visible(*a));
        let render_action = |item: GalleryAction, in_menu: bool, cx: &mut Context<Self>| {
            let label = match item {
                GalleryAction::Import => "上传照片",
                GalleryAction::Download
                    if self
                        .gallery
                        .selection_key()
                        .is_some_and(|k| self.gallery.is_video(k)) =>
                {
                    "下载视频"
                }
                GalleryAction::Download => "下载原图",
                GalleryAction::AddToAlbum => "添加到相册",
                GalleryAction::CreateAlbum => "新建相册",
                GalleryAction::Recover => "恢复照片",
                GalleryAction::Refresh => "刷新",
                GalleryAction::Delete => "移入最近删除",
            };
            let disabled = if !self.gallery.enabled() || self.gallery.show_loading() {
                Some("正在加载云相册")
            } else if !self.gallery.can_act() {
                Some("请等待相册操作完成")
            } else if matches!(
                item,
                GalleryAction::Download
                    | GalleryAction::Delete
                    | GalleryAction::Recover
                    | GalleryAction::AddToAlbum
            ) && self.gallery.selection_key().is_none()
            {
                Some(self.gallery.selection_hint())
            } else {
                None
            };
            let color = if disabled.is_some() {
                icon_ink(p)
            } else {
                toolbar_ink(p)
            };
            let id = ("gallery-act", item as usize);
            let button = if let Some(reason) = disabled {
                disabled_icon(id, format!("{label} · {reason}"), p)
            } else {
                icon_button(id, label, p).on_click(cx.listener(move |this, _, _, cx| {
                    this.state.gallery_more_open = false;
                    this.state.gallery_scope_menu_open = false;
                    this.use_gallery_action(item, cx);
                    cx.notify();
                }))
            };
            button
                .child(Self::render_gallery_action_icon(item, color))
                .when(in_menu, |b| {
                    b.w_full()
                        .justify_start()
                        .px(px(MD))
                        .gap(px(SM))
                        .text_sm()
                        .text_color(rgb(color))
                        .child(label)
                })
        };
        div()
            .id("gallery-root")
            .size_full()
            .relative()
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .on_click(cx.listener(|this, _, _, cx| {
                if this.state.gallery_scope_menu_open || this.state.gallery_more_open {
                    this.state.gallery_scope_menu_open = false;
                    this.state.gallery_more_open = false;
                    cx.notify();
                }
            }))
            .child(
                page_header(pad_x)
                    .children(album.map(|_| {
                        icon_button("back-albums", "返回相册", p)
                            .child(icon_gallery_back(toolbar_ink(p)))
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.browse_gallery(GalleryScope::Albums, None, cx)
                            }))
                    }))
                    .child(
                        scope_trigger(
                            "gallery-scope-btn",
                            album.unwrap_or_else(|| scope.label_zh()).to_owned(),
                            p,
                        )
                        .aria_label("切换相册分类")
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.gallery_more_open = false;
                            this.state.gallery_scope_menu_open =
                                !this.state.gallery_scope_menu_open;
                            cx.notify();
                        })),
                    )
                    .children(album.map(|_| div().flex_1()))
                    .child(
                        tools()
                            .gap(px(0.))
                            .children(
                                actions
                                    .iter()
                                    .copied()
                                    .filter(|a| visible(*a))
                                    .map(|a| render_action(a, false, cx)),
                            )
                            .children(overflow.then(|| {
                                icon_button("gallery-more-actions", "更多操作", p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.state.gallery_scope_menu_open = false;
                                        this.state.gallery_more_open =
                                            !this.state.gallery_more_open;
                                        cx.notify();
                                    }))
                                    .child(icon_more_horiz(toolbar_ink(p)))
                            })),
                    ),
            )
            .child(self.render_gallery_body(p, layout, window, cx))
            .children(self.render_album_menu(p, layout, cx))
            .children((overflow && self.state.gallery_more_open).then(|| {
                popover("gallery-actions-menu", 184., p)
                    .right(px(theme::HEADER_ACTION_END))
                    .children(
                        actions
                            .iter()
                            .copied()
                            .filter(|a| !visible(*a))
                            .map(|a| render_action(a, true, cx)),
                    )
            }))
            .children(self.state.gallery_scope_menu_open.then(|| {
                let menu = scope_menu("gallery-scope-menu", pad_x, layout, p).children(
                    GalleryScope::ALL.into_iter().map(|item| {
                        scope_row(("gallery-scope-opt", item as usize), item == scope, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.browse_gallery(item, None, cx);
                            }))
                            .child(Self::render_gallery_scope_icon(item, toolbar_ink(p)))
                            .child(item.label_zh())
                    }),
                );
                self.scope_overlay(menu, cx, |app| app.state.gallery_scope_menu_open = false)
            }))
            .into_any_element()
    }
    fn login_button(p: ThemePalette, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        control("page-login-cta", p)
            .w_full()
            .flex_shrink_0()
            .bg(rgb(p.accent))
            .hover(|s| s.bg(rgb(0x1f6fe5)))
            .flex()
            .items_center()
            .justify_center()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(0xffffff))
            .on_click(cx.listener(|this, _, _, cx| this.open_qr_login_dialog(cx)))
            .child("登录小米账号")
    }

    pub(super) fn render_cloud_login(
        &self,
        page: NavPage,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (art, title, description) = match page {
            NavPage::Gallery => (
                gallery_empty_icon().into_any_element(),
                "云相册",
                "跨设备照片统一管理，随时取用",
            ),
            NavPage::Notes => (
                notes_login_icon().into_any_element(),
                "云笔记",
                "跨设备同步笔记，随时记录、无缝接续",
            ),
            NavPage::FindDevice => (
                find_login_icon().into_any_element(),
                "查找设备",
                "查看小米设备位置，还可以让设备响铃",
            ),
            _ => unreachable!("only cloud pages use the cloud sign-in view"),
        };
        div()
            .size_full()
            .bg(rgb(p.surface))
            .px(px(24.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size(px(80.))
                    .overflow_hidden()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(art),
            )
            .child(
                div()
                    .mt(px(24.))
                    .text_size(px(17.))
                    .line_height(px(22.))
                    .text_color(rgb(if p.is_dark { p.text_primary } else { 0x000000 }))
                    .child(title),
            )
            .child(
                div()
                    .mt(px(4.))
                    .text_center()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(rgb(p.text_secondary))
                    .child(description),
            )
            .child(
                Self::login_button(p, cx)
                    .mt(px(64.))
                    .max_w(px(316.))
                    .h(px(40.))
                    .rounded(px(12.))
                    .text_size(px(14.)),
            )
    }

    fn interconnect_intro(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let slide_idx = self.state.interconnect_carousel_index % INTERCONNECT_INTRO_SLIDES.len();
        let (slide_title, slide_desc) = INTERCONNECT_INTRO_SLIDES[slide_idx];
        let intro = div()
            .w_full()
            .max_w(px(458.))
            .flex()
            .flex_col()
            .items_center()
            .child(interconnect_intro_illustration(
                slide_idx,
                layout.compact_main || layout.compact_height,
            ))
            .child(
                div()
                    .w_full()
                    .max_w(px(352.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(17.))
                            .line_height(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text_primary))
                            .child(slide_title),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .min_h(px(36.))
                            .text_color(rgb(p.text_secondary))
                            .child(slide_desc),
                    ),
            );
        let dots = (0..INTERCONNECT_INTRO_SLIDES.len()).map(|i| {
            let active = i == slide_idx;
            control(("ic-slide-dot", i), p)
                .w(px(14.))
                .h(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(SM))
                .aria_label(INTERCONNECT_INTRO_SLIDES[i].0)
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(rgb(match (p.is_dark, active) {
                            (false, true) => 0x595959,
                            (false, false) => 0xcacaca,
                            (true, true) => p.text_primary,
                            (true, false) => p.border,
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.state.interconnect_carousel_index = i;
                    cx.notify();
                }))
        });
        scroll_area(
            &self.scrolls.ic_empty,
            p.is_dark,
            div()
                .id("ic-empty-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .track_scroll(&self.scrolls.ic_empty.handle)
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .my_auto()
                        .flex_shrink_0()
                        .px(px(if layout.compact_main { 16. } else { 32. }))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(intro)
                        .child(
                            div()
                                .mt(px(if layout.compact_height { 28. } else { 66. }))
                                .flex()
                                .items_center()
                                .children(dots),
                        )
                        .child(
                            Self::login_button(p, cx)
                                .mt(px(4.))
                                .max_w(px(320.))
                                .h(px(48.))
                                .rounded_full()
                                .text_size(px(17.)),
                        ),
                ),
        )
    }

    pub(super) fn render_interconnect(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let page = div().size_full().bg(rgb(p.canvas_bg)).flex().flex_col();
        if !self.state.login.signed_in() {
            return page
                .child(page_header(layout.page_inset).child(title("设备互联", p)))
                .child(self.interconnect_intro(p, layout, cx))
                .into_any_element();
        }
        let mut mobile = self.state.discovery.mobile_devices();
        let linked = self.desktop.phone();
        let selected = self
            .state
            .lan
            .as_ref()
            .filter(|(_, s)| {
                matches!(
                    s,
                    hc_runtime::LanState::Connected | hc_runtime::LanState::Connecting
                )
            })
            .map(|(id, _)| id.as_str())
            .or(self.desktop.cached_peer())
            .or(self.state.target.as_deref());
        // An unrelated beacon must never become the target of a cached phone's
        // reconnect link, even if it is the only phone currently advertising.
        let peer = match selected {
            Some(id) => mobile.find(|d| d.internal_key == id),
            None => mobile.next(),
        };
        let peer_label = peer.and_then(|d| d.display_name.as_deref());
        let device_label = linked.or(peer_label);
        let model = if peer.is_none() && linked.is_none() {
            self.account_phone()
                .and_then(phone_art::PhoneArt::card_model)
        } else {
            self.phone_model(device_label)
        };
        let heading = model
            .as_ref()
            .map(|model| self.phone_art.name(model))
            .or(device_label)
            .unwrap_or("设备互联")
            .to_owned();
        let phone_height = 118. * 664. / 800.;
        let hero_to_dock_gap = if layout.compact_height { 36. } else { 118. };
        let lan = self
            .state
            .lan
            .as_ref()
            .filter(|(id, _)| peer.is_none_or(|d| d.internal_key == *id))
            .map(|(_, status)| *status);

        let target = peer
            .map(|v| v.internal_key.clone())
            .or_else(|| selected.map(str::to_owned));
        let connection = self.connection_line(lan, target, p, cx);
        let page = page.child(
            stacked_header(layout.page_inset - SM)
                .child(
                    control("ic-device-switcher-btn", p)
                        .min_w_0()
                        .max_w_full()
                        .h(px(BUTTON))
                        .px(px(SM))
                        .rounded(px(SM))
                        .flex()
                        .items_center()
                        .gap(px(SM))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.open_devices();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(24.))
                                .line_height(px(32.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text_primary))
                                .child(heading),
                        )
                        .child(icon_chevron_down(toolbar_ink(p))),
                )
                .child(connection),
        );
        let connected = lan == Some(hc_runtime::LanState::Connected);
        page
            // Center the phone and dock as a group within the available space.
            .child(scroll_area(
                &self.scrolls.ic_connected,
                p.is_dark,
                div()
                    .id("ic-connected-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scrolls.ic_connected.handle)
                    .px(px(if layout.compact_main { 16. } else { 24. }))
                    .py(px(16.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().flex_1().min_h_0())
                    .child(
                        div()
                            .h(px(phone_height))
                            .w(px(200.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .rounded(px(6.))
                                    .shadow(vec![BoxShadow {
                                        color: rgba(if p.is_dark {
                                            0x00000059
                                        } else {
                                            0x00000024
                                        })
                                        .into(),
                                        offset: point(px(0.), px(20.)),
                                        blur_radius: px(32.),
                                        spread_radius: px(0.),
                                        inset: false,
                                    }])
                                    .child(self.phone_image(model.as_ref(), peer.and_then(|d| d.mobile_kind), phone_height)),
                            ),
                    )
                    .when(connected, |area| {
                        area.child(div().h(px(hero_to_dock_gap)).flex_shrink_0())
                            .child(self.render_desktop(p, layout, cx))
                    })
                    .child(div().flex_1().min_h_0()),
            ))
            .into_any_element()
    }
}
