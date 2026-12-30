use super::*;
use gpui::{RenderImage, img};
use std::sync::Arc;
#[derive(Default)]
pub(super) struct AccountCard {
    name: Option<String>,
    avatar: Option<Arc<RenderImage>>,
}
impl AccountCard {
    pub(super) fn clear(&mut self, window: &mut Window) {
        self.name = None;
        if let Some(previous) = self.avatar.take() {
            let _ = window.drop_image(previous);
        }
    }
    pub(super) fn update(
        &mut self,
        card: hc_account::personal::cloud::profile::Profile,
        window: &mut Window,
    ) {
        use hc_account::personal::cloud::profile::AVATAR_SIDE;
        self.clear(window);
        self.name = card.name;
        self.avatar = card
            .avatar_bgra
            .and_then(|pixels| image::RgbaImage::from_raw(AVATAR_SIDE, AVATAR_SIDE, pixels))
            .map(|pixels| {
                Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
                    pixels
                )]))
            });
        if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1")
            && self.name.is_some()
            && self.avatar.is_some()
        {
            println!("hc_lan account_card_ready");
        }
    }
}
impl HyperConnectApp {
    pub(super) fn account_avatar(&self) -> gpui::AnyElement {
        if self.state.login.signed_in()
            && let Some(avatar) = &self.account_card.avatar
        {
            return img(avatar.clone())
                .size(px(32.))
                .rounded_full()
                .flex_shrink_0()
                .into_any_element();
        }
        avatar_circle(32.).into_any_element()
    }
    pub(super) fn account_name(&self) -> SharedString {
        let login = &self.state.login;
        if login.signed_in()
            && let Some(name) = &self.account_card.name
        {
            return name.clone().into();
        }
        if login.pending() {
            "小米账号".into()
        } else {
            login.label().into()
        }
    }
    pub(super) fn render_titlebar(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        maximized: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let vw = layout.viewport_width;
        let vh = layout.viewport_height;
        let caption_ink = if p.is_dark { p.icon_default } else { 0x202124 };
        div()
            .w_full()
            .h(px(theme::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(p.topbar_bg))
            .border_b_1()
            .border_color(rgb(p.topbar_border))
            .flex()
            .flex_row()
            .items_center()
            .child(
                div().pl(px(MD)).child(
                    icon_button(
                        "sidebar-toggle",
                        if !layout.nav_collapsed || layout.show_nav_overlay {
                            "收起菜单栏"
                        } else {
                            "展开菜单栏"
                        },
                        p,
                    )
                    .rounded(px(SM))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.toggle_sidebar_for_viewport(vw, vh);
                        cx.notify();
                    }))
                    .child(icon_sidebar_toggle(if p.is_dark {
                        0xe6e6e6
                    } else {
                        0x262626
                    })),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                div()
                    .h_full()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .id("win-min")
                            .aria_label("最小化")
                            .w(px(44.))
                            .h_full()
                            .window_control_area(WindowControlArea::Min)
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tinted_svg(SVG_WIN_MIN, 22., caption_ink)),
                    )
                    .child(
                        div()
                            .id("win-max")
                            .aria_label(if maximized { "还原" } else { "最大化" })
                            .w(px(44.))
                            .h_full()
                            .window_control_area(WindowControlArea::Max)
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(tinted_svg(
                                if maximized {
                                    SVG_WIN_RESTORE
                                } else {
                                    SVG_WIN_MAX
                                },
                                22.,
                                caption_ink,
                            )),
                    )
                    .child(window_close_button("win-close", 44., caption_ink, p)),
            )
    }

    pub(super) fn render_nav_item(
        &self,
        p: ThemePalette,
        page: NavPage,
        label: &'static str,
        icon: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.state.page == page;
        control(label, p)
            .w_full()
            .h(px(32.))
            .flex_shrink_0()
            .pl(px(8.))
            .pr(px(10.))
            .rounded(px(SM))
            .when(active, |row| row.bg(rgb(p.accent_soft)))
            .text_color(rgb(if active {
                p.accent_text
            } else {
                toolbar_ink(p)
            }))
            .text_size(px(14.))
            .line_height(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .hover(move |s| {
                if active {
                    s
                } else {
                    s.bg(rgba(if p.is_dark { 0xffffff1a } else { 0x0000000f }))
                }
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.flush(false);
                if !active && this.state.page == NavPage::Notes {
                    this.request_cloud_save(false, cx);
                }
                this.state.page = page;
                if !active
                    && this.state.login.signed_in()
                    && matches!(page, NavPage::MiShare | NavPage::Interconnect)
                {
                    // Solicits an immediate update without clearing the live peer cache.
                    this.backend.send(AppCommand::RefreshDiscovery);
                }
                this.state.show_devices = false;
                if !active {
                    this.state.reset_share_selection();
                }
                this.state.note_menu = false;
                this.gallery.close_menu();
                this.state.gallery_scope_menu_open = false;
                this.state.gallery_more_open = false;
                if page == NavPage::Notes {
                    this.refresh_notes_on_open(cx);
                    this.enter_notes_page(window, cx);
                }
                this.state.mobile_nav_overlay = false;
                cx.notify();
            }))
            .child(
                div()
                    .size(px(NAV_ICON))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            )
            .child(label)
    }

    pub(super) fn render_sidebar(
        &self,
        p: ThemePalette,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ic_col = |page: NavPage| {
            if self.state.page == page {
                p.accent
            } else {
                toolbar_ink(p)
            }
        };

        div()
            .w(px(200.))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(p.sidebar_bg))
            .border_r_1()
            .border_color(rgb(p.sidebar_border))
            .px(px(10.5))
            .pt(px(7.5))
            .pb(px(10.))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .id("sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(6.))
                    .child(self.render_nav_item(
                        p,
                        NavPage::Interconnect,
                        "设备互联",
                        icon_interconnect(ic_col(NavPage::Interconnect)),
                        cx,
                    ))
                    .child(self.render_nav_item(
                        p,
                        NavPage::MiShare,
                        "小米互传",
                        icon_mishare(ic_col(NavPage::MiShare)),
                        cx,
                    ))
                    .child(
                        div()
                            .px(px(8.))
                            .pt(px(11.))
                            .pb(px(6.))
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(p.section_header))
                            .child("云服务"),
                    )
                    .child(self.render_nav_item(
                        p,
                        NavPage::Gallery,
                        "相册",
                        icon_gallery(scale),
                        cx,
                    ))
                    .child(self.render_nav_item(p, NavPage::Notes, "笔记", icon_notes(scale), cx))
                    .child(self.render_nav_item(
                        p,
                        NavPage::FindDevice,
                        "查找设备",
                        icon_find_device(scale),
                        cx,
                    )),
            )
            .child(
                control("account-auth-entry", p)
                    .w_full()
                    .h(px(50.))
                    .flex_shrink_0()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgba(if p.is_dark { 0xffffff1a } else { 0x0000000f })))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.state.mobile_nav_overlay = false;
                        this.open_qr_login_dialog(cx);
                    }))
                    .child(self.account_avatar())
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(toolbar_ink(p)))
                            .min_w_0()
                            .truncate()
                            .child(if self.state.login.signed_in() {
                                self.account_name()
                            } else {
                                "登录小米账号".into()
                            }),
                    ),
            )
    }
}
