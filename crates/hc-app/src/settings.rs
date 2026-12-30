use super::*;
use gpui::Div;

const CARD_RADIUS: f32 = 12.;

fn ink(p: ThemePalette, alpha: u32) -> gpui::Rgba {
    rgba(if p.is_dark { 0xffffff00 | alpha } else { alpha })
}
fn section(p: ThemePalette, title: &'static str) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.))
        .when(!title.is_empty(), |d| {
            d.child(
                div()
                    .pl(px(10.))
                    .text_color(ink(p, 0x99))
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .child(title),
            )
        })
}
fn card(p: ThemePalette) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .rounded(px(CARD_RADIUS))
        .overflow_hidden()
        .bg(ink(p, if p.is_dark { 15 } else { 10 }))
        .flex()
        .flex_col()
}
fn label(p: ThemePalette, title: &'static str, desc: Option<String>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(ink(p, 230))
                .truncate()
                .child(title),
        )
        .children(desc.map(|text| {
            div()
                .text_size(px(11.))
                .line_height(px(14.))
                .text_color(ink(p, 115))
                .child(text)
        }))
}
fn row(p: ThemePalette, title: &'static str, desc: Option<String>, divider: bool) -> Div {
    div()
        .w_full()
        .min_h(px(42.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(10.))
        .py(px(8.))
        .when(divider, |d| {
            d.border_b_1()
                .border_color(ink(p, if p.is_dark { 15 } else { 13 }))
        })
        .child(label(p, title, desc))
}
fn value(p: ThemePalette, text: impl Into<SharedString>) -> Div {
    div()
        .max_w(px(230.))
        .truncate()
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(ink(p, 115))
        .child(text.into())
}
fn settings_action(id: &'static str, label: &'static str, p: ThemePalette) -> gpui::Stateful<Div> {
    let (background, hover, pressed, text) = if p.is_dark {
        (p.accent_soft, 0x233961, 0x294673, 0x70b5ff)
    } else {
        (0xe1e9f6, 0xd2e2fa, 0xc4dafa, 0x0088ff)
    };
    control(id, p)
        .w(px(72.))
        .h(px(28.))
        .flex_shrink_0()
        .rounded(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(background))
        .hover(move |s| s.bg(rgb(hover)))
        .active(move |s| s.bg(rgb(pressed)))
        .text_color(rgb(text))
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}
fn link(
    p: ThemePalette,
    title: &'static str,
    desc: Option<&'static str>,
    index: usize,
    count: usize,
) -> gpui::Stateful<Div> {
    let last = index + 1 == count;
    // GPUI clips children to the card's bounds, so the hover fill needs its own corners.
    row(p, title, desc.map(str::to_owned), !last)
        .when(index == 0, |r| r.rounded_t(px(CARD_RADIUS)))
        .when(last, |r| r.rounded_b(px(CARD_RADIUS)))
        .id(title)
        .tab_index(0)
        .cursor_pointer()
        .hover(move |s| s.bg(ink(p, if p.is_dark { 15 } else { 9 })))
        .child(settings_arrow(p))
}

impl HyperConnectApp {
    fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.checking_update || self.toast.confirming() {
            return;
        }
        self.checking_update = true;
        cx.notify();
        let check = self.backend.check_for_update(env!("CARGO_PKG_VERSION"));
        cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |app, cx| {
                use hc_runtime::updates::Update;
                app.checking_update = false;
                match result {
                    Ok(Ok(Update::New(version))) => {
                        app.confirm(
                            format!("发现新版本 v{version}，前往 GitHub 查看更新说明并下载？"),
                            "查看更新",
                            false,
                            cx,
                            move |_, cx| cx.open_url(&format!(
                                "https://github.com/ALittlePandaMan/HyperConnect/releases/tag/v{version}"
                            )),
                        );
                    }
                    Ok(Ok(Update::Current)) => app.toast.show("当前已是最新版本"),
                    Ok(Ok(Update::Unpublished)) => app.toast.show("暂未发布正式版本"),
                    _ => app.toast.show("无法检查更新，请稍后重试"),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_theme(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.state.theme = mode;
        let palette = ThemePalette::for_mode(mode);
        self.assistant.set_theme(palette, cx);
        for input in [
            &self.cloud_notes.search,
            &self.cloud_notes.title,
            &self.cloud_notes.body,
            &self.alias_input,
        ] {
            input.update(cx, |i, cx| {
                i.set_palette(palette);
                cx.notify()
            });
        }
    }

    fn render_settings_switch(
        &self,
        id: &'static str,
        p: ThemePalette,
        checked: bool,
        disabled: bool,
        on_toggle: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let button = if disabled {
            div().id(id).opacity(0.45)
        } else {
            control(id, p).on_click(cx.listener(move |app, _, _, cx| {
                cx.stop_propagation();
                on_toggle(app, cx)
            }))
        };
        button
            .w(px(36.))
            .h(px(16.))
            .relative()
            .flex_shrink_0()
            .rounded_full()
            .bg(if checked {
                rgba(0x0d6fffff)
            } else {
                ink(p, if p.is_dark { 41 } else { 13 })
            })
            .child(
                div()
                    .absolute()
                    .left(px(if checked { 13.5 } else { 1.5 }))
                    .top(px(1.5))
                    .w(px(21.))
                    .h(px(13.))
                    .rounded_full()
                    .bg(rgb(0xffffff))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x00000016).into(),
                        offset: point(px(0.), px(0.)),
                        blur_radius: px(3.),
                        spread_radius: px(0.),
                        inset: false,
                    }]),
            )
    }

    fn render_settings_tab_my_account(&self, p: ThemePalette, cx: &mut Context<Self>) -> Div {
        let active = self.state.login.signed_in();
        let description = match &self.state.login {
            hc_account::login::Status::Personal(user) if active => Some(user.label()),
            hc_account::login::Status::SignedIn(user) if active => Some(user.label()),
            _ => None,
        };
        card(p).child(
            div()
                .min_h(px(56.))
                .px(px(10.))
                .py(px(10.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(self.account_avatar())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .truncate()
                                .child(self.account_name()),
                        )
                        .children(description.map(|text| {
                            div()
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .text_color(ink(p, 115))
                                .child(text)
                        })),
                )
                .child(
                    settings_action(
                        "dlg-account-action",
                        if active { "退出登录" } else { "登录" },
                        p,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        if this.state.login.signed_in() {
                            this.backend.set_clipboard_profile(None);
                            this.logout_after_cloud_save(cx)
                        } else {
                            this.open_qr_login_dialog(cx)
                        }
                    })),
                ),
        )
    }

    pub(super) fn render_qr_login_dialog(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body_bg = p.surface;
        let heading_col = p.text_primary;
        let sub_col = p.text_secondary;
        let qr_box = layout.qr_box_px;

        let status = if self.state.find_login {
            &self.state.find_auth
        } else {
            &self.state.login
        }
        .at(Instant::now());
        let caption = match &status {
            hc_account::login::Status::Waiting { .. } => "请在手机上核对并确认登录".to_owned(),
            hc_account::login::Status::Failed(_) => String::new(),
            _ if status.pending() => String::new(),
            _ => status.label().to_owned(),
        };
        self.keyboard
            .overlay(Layer::Login, "qr-login-scrim")
            .absolute()
            .inset_0()
            .bg(rgba(p.overlay_scrim))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.cancel_pending_login(cx);
                this.state.qr_login_modal_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("qr-login-card")
                    .w(px(layout.qr_modal_width))
                    .rounded(px(DIALOG_RADIUS))
                    .overflow_hidden()
                    .bg(rgb(body_bg))
                    .border_1()
                    .border_color(rgba(if p.is_dark { 0xffffff1f } else { 0x0000001a }))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x0000004d).into(),
                        offset: point(px(0.), px(16.)),
                        blur_radius: px(44.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .id("qr-login-body")
                            .w_full()
                            .relative()
                            .px(px(20.))
                            .pt(px(28.))
                            .pb(px(16.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(
                                icon_button("qr-login-close-btn", "关闭扫码登录", p)
                                    .absolute()
                                    .top(px(SM))
                                    .right(px(SM))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.cancel_pending_login(cx);
                                        this.state.qr_login_modal_open = false;
                                        cx.notify();
                                    }))
                                    .group("dialog-close")
                                    .child(dialog_close(p)),
                            )
                            .child(
                                div()
                                    .text_size(px(22.))
                                    .line_height(px(30.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(heading_col))
                                    .child(if self.state.find_login {
                                        "验证查找设备"
                                    } else {
                                        "扫码登录"
                                    }),
                            )
                            .child(
                                div()
                                    .mt(px(10.))
                                    .mb(px(14.))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(2.))
                                    .text_size(px(14.))
                                    .line_height(px(21.))
                                    .text_color(rgb(sub_col))
                                    .child(
                                        div()
                                            .text_center()
                                            .child("可使用小米手机或平板的「扫一扫」"),
                                    )
                                    .child(div().min_h(px(21.)).text_center().child(caption)),
                            )
                            .child(
                                div()
                                    .id("qr-login-code-box")
                                    .flex_shrink_0()
                                    .w(px(qr_box))
                                    .h(px(qr_box))
                                    .bg(rgb(0xffffff))
                                    .relative()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(self.render_login_code(p, &status, qr_box, cx)),
                            ),
                    ),
            )
    }

    pub(super) fn code_square(
        code: &hc_account::login::LoginCode,
        qr_box: f32,
    ) -> gpui::AnyElement {
        let code = code.clone();
        let n = code.width();
        let side = px(qr_box);
        gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                window.paint_quad(gpui::fill(bounds, rgb(0xffffff)));
                // Snap module edges in physical pixels, including at 125/150% DPI.
                let scale = window.scale_factor();
                let module = qr_box * scale / (n + 8) as f32;
                let edge = |v: usize| px(((v + 4) as f32 * module).round() / scale);
                for y in 0..n {
                    let mut x = 0;
                    while x < n {
                        if !code.dark(x, y) {
                            x += 1;
                            continue;
                        }
                        let start = x;
                        while x < n && code.dark(x, y) {
                            x += 1;
                        }
                        let origin = bounds.origin + point(edge(start), edge(y));
                        window.paint_quad(gpui::fill(
                            Bounds::new(origin, size(edge(x) - edge(start), edge(y + 1) - edge(y))),
                            rgb(0x000000),
                        ));
                    }
                }
            },
        )
        .flex_shrink_0()
        .size(side)
        .into_any_element()
    }
    fn render_login_code(
        &self,
        p: ThemePalette,
        status: &hc_account::login::Status,
        qr_box: f32,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use hc_account::login::Status;
        if let Status::Waiting { code, .. } = status {
            return Self::code_square(code, qr_box);
        }

        if matches!(status, Status::Failed(_)) {
            action("retry-login", "刷新二维码", p, cx, |this, cx| {
                let cmd = if this.state.find_login {
                    AppCommand::BeginFindLogin
                } else {
                    AppCommand::BeginCloudLogin
                };
                this.begin_login(cmd, cx)
            })
            .into_any_element()
        } else {
            div()
                .text_sm()
                .text_color(rgb(0x636878))
                .children((!status.pending()).then(|| status.label()))
                .into_any_element()
        }
    }
    fn settings_content(&self, p: ThemePalette, cx: &mut Context<Self>) -> Div {
        let stack = div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(20.));
        match self.state.settings_tab {
            SettingsTab::MyAccount => stack.child(self.render_settings_tab_my_account(p, cx)),
            SettingsTab::Interconnect => {
                let shortcuts = card(p).children(
                    [
                        ("最近任务", "Alt+R"),
                        ("回到桌面", "Alt+H"),
                        ("返回上一级", "Alt+B"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(i, (name, key))| row(p, name, None, i < 2).child(value(p, key))),
                );
                let profile = self.pc_profile();
                let pc = self.state.pc_identity;
                let sync = profile.is_some() && self.state.data.prefs.clipboard_profile == profile;
                stack
                    .when(profile.is_some(), |stack| {
                        let hint = if pc.registered() && !pc.can_enable() {
                            "在同一局域网连接同账号手机后，可从手机发起投屏或流转声音。"
                        } else if pc.can_retry() {
                            "检查当前小米账号下的本机登记。"
                        } else {
                            pc.label()
                        };
                        let mut item = row(p, "融合设备中心与小米妙播", Some(hint.into()), false);
                        if let Some(label) = pc.action() {
                            item = item.child(
                                settings_action("pc-setup", label, p)
                                    .on_click(cx.listener(|app, _, _, cx| app.request_pc_setup(cx))),
                            );
                        } else if pc.registered() {
                            item = item.child(value(p, "已登记"));
                        }
                        stack.child(section(p, "本机互联").child(card(p).child(item)))
                    })
                    .child(
                        section(p, "妙享桌面")
                            .child(card(p).child(
                                row(p, "自动隐藏标题栏和虚拟导航键", None, false).child(
                                    self.render_settings_switch(
                                        "mirror-auto-hide",
                                        p,
                                        self.state.auto_hide_mirror_controls,
                                        false,
                                        |app, cx| {
                                            app.state.auto_hide_mirror_controls =
                                                !app.state.auto_hide_mirror_controls;
                                            app.mirror_auto_hide
                                                .set(app.state.auto_hide_mirror_controls);
                                            app.commit(cx);
                                        },
                                        cx,
                                    ),
                                ),
                            ))
                            .child(shortcuts),
                    )
                    .child(
                        section(p, "小米互传").child(
                            card(p).child(
                                row(
                                    p,
                                    "接收文件夹",
                                    Some(self.state.download_dir.display().to_string()),
                                    false,
                                )
                                .child(
                                    settings_action("choose-receive-folder", "更改路径", p)
                                        .on_click(cx.listener(|app, _, _, cx| {
                                            app.pick_folder_async(false, cx)
                                        })),
                                ),
                            ),
                        ),
                    )
                    .child(
                        section(p, "内容同步").child(
                            card(p).child(
                                row(
                                    p,
                                    "跨设备剪贴板",
                                    Some(
                                        "将复制的文字、图片或文件，粘贴到已连接的小米手机、平板"
                                            .into(),
                                    ),
                                    false,
                                )
                                .child(
                                    self.render_settings_switch(
                                        "clipboard-sync",
                                        p,
                                        sync,
                                        false,
                                        |app, cx| {
                                            let profile = match &app.state.login {
                                                hc_account::login::Status::Personal(user) => {
                                                    user.cloud_profile().map(|id| *id.as_bytes())
                                                }
                                                _ => None,
                                            };
                                            if profile.is_none() {
                                                app.open_qr_login_dialog(cx);
                                                return;
                                            }
                                            let selected =
                                                &mut app.state.data.prefs.clipboard_profile;
                                            *selected =
                                                if *selected == profile { None } else { profile };
                                            app.backend.set_clipboard_profile(*selected);
                                            app.commit(cx);
                                        },
                                        cx,
                                    ),
                                ),
                            ),
                        ).child(
                            card(p).child(row(p, "剪贴板历史", None, false).child(value(p, "Alt+V"))),
                        ),
                    )
            }
            SettingsTab::General => {
                let notify = self.state.system_notification_enabled;
                stack
                    .child(
                        section(p, "常规").child(
                            card(p)
                                .child(
                                    row(
                                        p,
                                        "开机自启动",
                                        Some(
                                            "登录 Windows 后在托盘运行，自动连接已配对设备".into(),
                                        ),
                                        true,
                                    )
                                    .child(
                                        self.render_settings_switch(
                                            "sw-auto-launch",
                                            p,
                                            self.state.auto_launch_enabled,
                                            false,
                                            |app, cx| {
                                                let enable = !app.state.auto_launch_enabled;
                                                cx.spawn(async move |this, cx| {
                                                    let result = cx
                                                        .background_executor()
                                                        .spawn(async move {
                                                            platform_win::set_startup(enable)
                                                        })
                                                        .await;
                                                    let _ = this.update(cx, |this, cx| {
                                                        if result {
                                                            this.state.auto_launch_enabled = enable;
                                                        } else {
                                                            this.toast.show(
                                                            "Windows 未能更新当前用户的启动项。",
                                                        )
                                                        }
                                                        cx.notify()
                                                    });
                                                })
                                                .detach();
                                            },
                                            cx,
                                        ),
                                    ),
                                )
                                .child(row(p, "深色模式", None, true).child(
                                    self.render_settings_switch(
                                        "dark-ui",
                                        p,
                                        p.is_dark,
                                        false,
                                        |app, cx| {
                                            app.set_theme(
                                                if app.state.theme == ThemeMode::Dark {
                                                    ThemeMode::Light
                                                } else {
                                                    ThemeMode::Dark
                                                },
                                                cx,
                                            );
                                            app.commit(cx)
                                        },
                                        cx,
                                    ),
                                ))
                                .child(row(p, "关闭窗口时最小化到托盘", None, false).child(
                                    self.render_settings_switch(
                                        "tray",
                                        p,
                                        self.state.minimize_to_tray,
                                        self._tray.is_none(),
                                        |app, cx| {
                                            app.state.minimize_to_tray =
                                                !app.state.minimize_to_tray;
                                            app.commit(cx)
                                        },
                                        cx,
                                    ),
                                )),
                        ),
                    )
                    .child(
                        section(p, "通知").child(
                            card(p)
                                .child(row(p, "小米互传接收通知", None, true).child(
                                    self.render_settings_switch(
                                        "sw-sys-notif",
                                        p,
                                        notify,
                                        false,
                                        |app, cx| {
                                            app.state.system_notification_enabled =
                                                !app.state.system_notification_enabled;
                                            app.commit(cx)
                                        },
                                        cx,
                                    ),
                                ))
                                .child(row(p, "通知提示音", None, false).child(
                                    self.render_settings_switch(
                                        "sw-notif-sound",
                                        p,
                                        notify && self.state.notification_sound_enabled,
                                        !notify,
                                        |app, cx| {
                                            app.state.notification_sound_enabled =
                                                !app.state.notification_sound_enabled;
                                            app.commit(cx)
                                        },
                                        cx,
                                    ),
                                )),
                        ),
                    )
                    .child(
                        section(p, "关于").child(
                            card(p).child(
                                row(
                                    p,
                                    "客户端版本",
                                    Some(concat!("V", env!("CARGO_PKG_VERSION")).into()),
                                    false,
                                )
                                .child(settings_action(
                                    "check-updates",
                                    if self.checking_update { "检查中…" } else { "检查更新" },
                                    p,
                                ).on_click(cx.listener(|app, _, _, cx| app.check_updates(cx)))),
                            ),
                        ),
                    )
            }
            SettingsTab::CloudService => {
                let path = self.state.gallery_download_dir().display().to_string();
                stack.child(
                    section(p, "云相册").child(
                        card(p)
                            .child(row(p, "默认下载目录", Some(path), true).child(
                                settings_action("cloud-dir", "更改路径", p).on_click(
                                    cx.listener(|app, _, _, cx| app.pick_folder_async(true, cx)),
                                ),
                            ))
                            .child(
                                link(p, "云服务个人中心", None, 1, 2)
                                    .on_click(|_, _, cx| cx.open_url("https://i.mi.com/")),
                            ),
                    ),
                )
            }
            SettingsTab::Permissions => {
                let items = [
                    (
                        "访问位置",
                        "用于获取 WLAN 名称以判断设备是否处于同一局域网，查找设备或后台传输文件时会在“实时活动”中更新进度",
                        "ms-settings:privacy-location",
                    ),
                    (
                        "访问本地网络",
                        "用于在相同局域网下连接设备、传输文件、查看媒体数据和控制指令",
                        "ms-settings:network-status",
                    ),
                    (
                        "访问蓝牙",
                        "用于使用蓝牙搜索附近的设备",
                        "ms-settings:bluetooth",
                    ),
                ];
                let count = items.len();
                stack.child(card(p).children(items.into_iter().enumerate().map(
                    |(i, (title, desc, uri))| {
                        link(p, title, Some(desc), i, count).on_click(
                            cx.listener(move |app, _, _, cx| app.open_external_uri_async(uri, cx)),
                        )
                    },
                )))
            }
        }
    }
    pub(super) fn render_account_dialog(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.state.settings_tab;
        let compact = layout.modal_width < 600.;
        let inset = if compact { 12. } else { 24. };
        let mut nav = div()
            .id("settings-nav")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (i, group) in SettingsTab::GROUPS.iter().enumerate() {
            if i > 0 {
                nav = nav.child(
                    div()
                        .w_full()
                        .my(px(10.))
                        .flex_shrink_0()
                        .h(px(1.))
                        .bg(ink(p, if p.is_dark { 15 } else { 13 })),
                );
            }
            nav = nav.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .children(group.iter().copied().map(|tab| {
                        let selected = active == tab;
                        control(tab.label_zh(), p)
                            .w_full()
                            .flex_shrink_0()
                            .h(px(32.))
                            .pl(px(8.))
                            .pr(px(10.))
                            .rounded(px(8.))
                            .when(selected, |d| d.bg(ink(p, if p.is_dark { 20 } else { 15 })))
                            .when(!selected, |d| {
                                d.hover(move |h| h.bg(ink(p, if p.is_dark { 15 } else { 10 })))
                            })
                            .flex()
                            .items_center()
                            .text_size(px(14.))
                            .line_height(px(16.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(ink(
                                p,
                                match (selected, p.is_dark) {
                                    (true, true) => 255,
                                    (true, false) => 204,
                                    (false, true) => 166,
                                    (false, false) => 179,
                                },
                            ))
                            .child(tab.label_zh())
                            .on_click(cx.listener(move |app, _, _, cx| {
                                cx.stop_propagation();
                                if tab != SettingsTab::MyAccount {
                                    app.cancel_pending_login(cx)
                                }
                                app.open_account_dialog(tab, false, cx);
                            }))
                    })),
            );
        }
        let rail = div()
            .w(px(layout.modal_rail_width))
            .h_full()
            .flex_shrink_0()
            .rounded_l(px(DIALOG_RADIUS))
            .bg(rgb(p.dialog_sidebar_bg))
            .border_r_1()
            .border_color(ink(p, 15))
            .px(px(if compact { 8. } else { 12. }))
            .pt(px(40.))
            .pb(px(12.))
            .flex()
            .flex_col()
            .child(nav);
        let close = icon_button("close-account-dlg", "关闭设置", p)
            .absolute()
            .top(px(MD))
            .right(px(MD))
            .size(px(32.))
            .group("dialog-close")
            .child(dialog_close(p).size(px(22.)))
            .on_click(cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.cancel_pending_login(cx);
                app.state.auth_modal_open = false;
                cx.notify()
            }));
        let body = div()
            .relative()
            .min_w_0()
            .flex_1()
            .h_full()
            .pt(px(40.))
            .flex()
            .flex_col()
            .child(
                div()
                    .px(px(inset + 10.))
                    .h(px(40.))
                    .pb(px(8.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .text_size(px(20.))
                    .line_height(px(30.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.text_primary))
                    .child(active.label_zh()),
            )
            .child(scrollbar::scroll_area_with_bottom_inset(
                &self.scrolls.settings_body,
                p.is_dark,
                DIALOG_RADIUS,
                div()
                    .id("settings-scroll-pane")
                    .min_h_0()
                    .w_full()
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scrolls.settings_body.handle)
                    .pl(px(inset))
                    .pr(px(inset + 6.))
                    .pt(px(8.))
                    .pb(px(24.))
                    .flex()
                    .flex_col()
                    .child(self.settings_content(p, cx)),
            ))
            .child(close);
        self.keyboard
            .overlay(Layer::Settings, "account-dlg-scrim")
            .absolute()
            .inset_0()
            .bg(rgba(0x00000080))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|app, _, _, cx| {
                app.cancel_pending_login(cx);
                app.state.auth_modal_open = false;
                cx.notify()
            }))
            .child(
                div()
                    .id("account-dlg-card")
                    .w(px(layout.modal_width))
                    .h(px(layout.modal_height))
                    .rounded(px(DIALOG_RADIUS))
                    .bg(rgb(p.surface))
                    .overflow_hidden()
                    .shadow(vec![
                        BoxShadow {
                            color: rgba(0x0000002e).into(),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(0.),
                            spread_radius: px(1.),
                            inset: false,
                        },
                        BoxShadow {
                            color: rgba(0x00000059).into(),
                            offset: point(px(0.), px(16.)),
                            blur_radius: px(48.),
                            spread_radius: px(0.),
                            inset: false,
                        },
                    ])
                    .flex()
                    .flex_row()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(rail)
                    .child(body),
            )
    }
}

#[cfg(test)]
#[test]
#[ignore = "interactive GPUI settings test with an isolated profile"]
fn settings_scrollbar_respects_dialog_corner() {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    let root = tempfile::tempdir().unwrap();
    let (backend, data) = Backend::start(root.path(), false).unwrap();
    let (tx, rx) = mpsc::channel();
    application()
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx| {
            let bounds = Bounds::centered(None, size(px(900.), px(600.)), cx);
            let pending = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    ..Default::default()
                },
                move |_, cx| {
                    cx.new(|cx| {
                        let mut app = HyperConnectApp::new(cx, None, None, backend, data);
                        app.open_account_dialog(SettingsTab::Interconnect, false, cx);
                        app
                    })
                },
            );
            cx.spawn(async move |cx| {
                let handle = pending.await.unwrap();
                let mut ok = true;
                for inset in [8., DIALOG_RADIUS + 6.] {
                    cx.background_executor()
                        .timer(Duration::from_millis(450))
                        .await;
                    let scroll = handle
                        .update(cx, |app, _, _| app.scrolls.settings_body.handle.clone())
                        .unwrap();
                    let bottom = scroll.bounds().bottom_right();
                    let position = point(bottom.x - px(5.), bottom.y - px(inset));
                    handle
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
                    let max = f32::from(scroll.max_offset().y);
                    let offset = -f32::from(scroll.offset().y);
                    let expected = if inset < DIALOG_RADIUS { 0. } else { max };
                    println!("bottom inset={inset} offset={offset} maximum={max}");
                    ok &= max > 0. && (expected - offset).abs() < 1.;
                }
                let _ = tx.send(ok);
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = handle.update(cx, |app, w, _| {
                    app.backend.stop();
                    w.remove_window();
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert!(rx.recv().unwrap());
}
