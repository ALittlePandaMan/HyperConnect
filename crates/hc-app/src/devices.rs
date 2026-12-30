//! Device switching, discovery and invitation share a single modal surface.
use super::*;
use hc_runtime::{LanState, PcStatus, invite};

#[derive(Default)]
pub(super) enum View {
    #[default]
    List,
    Manage,
    Connect(String),
    Search {
        started: Instant,
        responses: usize,
    },
    Scan {
        help: bool,
        invite: Option<invite::Invite>,
    },
}

fn scan_hint(p: ThemePalette, cx: &mut Context<HyperConnectApp>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(rgb(p.text_secondary))
        .child("未搜索到小米设备？可尝试")
        .child(
            control("scan-add", p)
                .pl(px(4.))
                .text_color(rgb(p.accent))
                .child("扫码添加")
                .on_click(cx.listener(|app, _, _, cx| app.scan_device(false, cx))),
        )
}

impl HyperConnectApp {
    pub(super) fn pc_profile(&self) -> Option<[u8; 16]> {
        let hc_account::login::Status::Personal(user) = &self.state.login else {
            return None;
        };
        user.cloud_profile().map(|id| *id.as_bytes())
    }

    pub(super) fn request_pc_setup(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.pc_profile() else {
            return;
        };
        let expected = self.state.pc_identity;
        if expected.can_retry() {
            self.command(AppCommand::CheckPcIdentity, cx);
            return;
        }
        let Some(action) = expected.action() else {
            return;
        };
        let prompt = if expected == PcStatus::Legacy {
            "将在当前小米账号新增标准电脑登记，保留原登记。投屏和音频会中断，升级后将尝试重连已配对设备。"
        } else {
            "将这台电脑添加到当前小米账号。连接同账号手机后，可从融合设备中心投屏、用小米妙播播放声音。"
        };
        self.confirm(prompt, action, false, cx, move |app, cx| {
            if app.pc_profile() == Some(profile) && app.state.pc_identity == expected {
                app.command(AppCommand::RegisterPc { profile, expected }, cx);
            } else {
                app.toast.show("账号或本机登记状态已变化，请重新检查。");
            }
        });
    }

    pub(super) fn update_pc_status(
        &mut self,
        status: PcStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = std::mem::replace(&mut self.state.pc_identity, status);
        if status == PcStatus::Upgrading {
            self.desktop.reset(window);
            self.state.lan = None;
        }
        if status.registered()
            && self.state.show_devices
            && self.state.page == NavPage::Interconnect
            && let View::Connect(id) = &self.device_view
        {
            // Continue exactly the user's selection, only while that dialog is open.
            self.select_phone(Some(id.clone()), cx);
        }
        if previous == PcStatus::Upgrading && status == PcStatus::Registered {
            self.toast.show("已升级本机登记，将尝试重连已配对设备。");
        } else if previous == PcStatus::Upgrading && status == PcStatus::Legacy {
            self.toast.show("升级未完成，已恢复原登记。");
        } else if previous == PcStatus::Registering && status == PcStatus::Registered {
            self.toast.show("本机登记成功。");
        } else if status.can_retry() && (previous != PcStatus::Idle || self.state.show_devices) {
            self.toast.show(status.label());
        }
    }

    pub(super) fn close_devices(&mut self) {
        self.state.show_devices = false;
        self.device_view = View::List;
    }
    pub(super) fn open_devices(&mut self) {
        if !self.state.login.signed_in() {
            return self.close_devices();
        }
        self.device_view = View::List;
        self.state.show_devices = true;
        if self.state.discovery.mobile_devices().next().is_none()
            && self.desktop.phone().is_none()
            && self.account_phones().next().is_none()
        {
            self.search_devices();
        }
    }
    fn search_devices(&mut self) {
        self.state.show_devices = true;
        self.device_view = View::Search {
            started: Instant::now(),
            responses: self.state.discovery.responses,
        };
        self.backend.send(AppCommand::RefreshDiscovery);
    }
    fn scan_device(&mut self, help: bool, cx: &mut Context<Self>) {
        if !self.state.login.signed_in() {
            self.close_devices();
            self.open_qr_login_dialog(cx);
            return;
        }
        self.state.show_devices = true;
        self.device_view = View::Scan { help, invite: None };
        self.poll_devices();
        cx.notify();
    }
    pub(super) fn poll_devices(&mut self) -> bool {
        if !self.state.show_devices || self.state.page != NavPage::Interconnect {
            self.device_view = View::List;
            return false;
        }
        match &mut self.device_view {
            View::Manage if self.state.lan.is_none() && self.state.pc_identity.registered() => {
                self.device_view = View::List;
                true
            }
            View::List | View::Manage | View::Connect(_) => false,
            View::Search { started, responses } => {
                let elapsed = started.elapsed();
                let discovered = self.state.discovery.mobile_devices().next().is_some();
                if elapsed >= Duration::from_secs(10)
                    || discovered
                        && elapsed >= Duration::from_millis(1200)
                        && (self.state.discovery.responses != *responses
                            || elapsed >= Duration::from_secs(3))
                {
                    self.device_view = View::List;
                    return true;
                }
                false
            }
            View::Scan { invite, .. } => {
                if self.state.pc_identity.registered() && invite.is_none() {
                    *invite = Some(self.backend.request_invite());
                    return true;
                }
                let Some(qr) = invite else { return false };
                if let Some((id, LanState::Connected)) = &self.state.lan
                    && qr.confirms(id)
                {
                    self.close_devices();
                    return true;
                }
                qr.changed()
            }
        }
    }
    fn select_phone(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(key) = id.as_ref()
            && self.desktop.cached_peer() == Some(key)
            && !self.state.discovery.can_connect(key)
            && !matches!(&self.state.lan, Some((active,LanState::Connected | LanState::Connecting)) if active==key)
        {
            self.backend.send(AppCommand::RetryPaired(key.clone()));
        }
        let Some(id) = id.filter(|id| {
            self.state.discovery.can_connect(id)
                || matches!(&self.state.lan,Some((active,LanState::Connected)) if active==id)
        }) else {
            self.search_devices();
            cx.notify();
            return;
        };
        if !self.state.login.signed_in() {
            self.close_devices();
            self.open_qr_login_dialog(cx);
            return;
        }
        if !self.state.pc_identity.registered() {
            self.state.show_devices = true;
            self.device_view = View::Connect(id);
            if self.state.pc_identity == PcStatus::Failed {
                self.command(AppCommand::CheckPcIdentity, cx);
            }
            cx.notify();
            return;
        }
        self.state.target = Some(id.clone());
        self.alias_input.update(cx, |input, cx| {
            input.set_text(
                self.state
                    .data
                    .prefs
                    .aliases
                    .get(&id)
                    .cloned()
                    .unwrap_or_default(),
                cx,
            )
        });
        self.close_devices();
        if !matches!(&self.state.lan,Some((active,LanState::Connected|LanState::Connecting)) if *active==id)
        {
            self.command(AppCommand::SelectDevice(id), cx);
        }
        cx.notify()
    }
    pub(super) fn connection_line(
        &self,
        status: Option<LanState>,
        id: Option<String>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let line = div()
            .flex()
            .pl(px(SM))
            .items_center()
            .h(px(22.))
            .text_size(px(15.))
            .line_height(px(22.))
            .text_color(rgb(p.text_secondary));
        let pc = self.state.pc_identity;
        if !pc.registered()
            && let Some(action) = pc.action()
        {
            return line.child(
                control("ic-setup-pc", p)
                    .text_color(rgb(p.accent))
                    .child(action)
                    .on_click(cx.listener(|app, _, _, cx| app.request_pc_setup(cx))),
            );
        }
        if matches!(
            pc,
            PcStatus::Registering | PcStatus::Upgrading | PcStatus::Checking
        ) {
            return line.child(pc.label());
        }
        let line = match status {
            Some(LanState::Connected) => line
                .gap(px(5.))
                .child(icon_lan_wifi(p.text_secondary))
                .child("局域网连接"),
            Some(LanState::Connecting) => line.child("正在连接"),
            _ => line
                .child("未连接，")
                .child(
                    control("connect-help", p)
                        .text_color(rgb(p.accent))
                        .child("查看连接帮助")
                        .on_click(cx.listener(|app, _, _, cx| app.scan_device(true, cx))),
                )
                .child(div().px(px(3.)).child("或"))
                .child(
                    control("connect-again", p)
                        .text_color(rgb(p.accent))
                        .child("重新连接")
                        .on_click(
                            cx.listener(move |app, _, _, cx| app.select_phone(id.clone(), cx)),
                        ),
                ),
        };
        line.when(pc == PcStatus::Legacy, |line| {
            line.child(
                control("ic-upgrade-pc", p)
                    .ml(px(10.))
                    .text_color(rgb(p.accent))
                    .child("启用融合设备中心")
                    .on_click(cx.listener(|app, _, _, cx| app.request_pc_setup(cx))),
            )
        })
    }

    fn device_rows(&self, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let mut rows = Vec::new();
        for peer in self.state.discovery.mobile_devices() {
            rows.push((
                Some(peer.internal_key.clone()),
                peer.display_name.as_deref(),
                self.phone_model(peer.display_name.as_deref()),
                peer.mobile_kind,
            ));
        }
        if rows.is_empty() {
            if let Some(label) = self.desktop.phone() {
                rows.push((
                    self.desktop.cached_peer().map(str::to_owned),
                    Some(label),
                    self.phone_model(Some(label)),
                    None,
                ));
            } else {
                rows.extend(self.account_phones().map(|device| {
                    (
                        None,
                        Some(device.label.as_str()),
                        phone_art::PhoneArt::card_model(device),
                        None,
                    )
                }));
            }
        }
        let empty = rows.is_empty();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("devices")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(20.))
                    .when(!empty, |d| d.pt(px(16.)).pb(px(8.)))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(empty.then(|| empty_state("暂无设备", p)))
                    .children(
                        rows.into_iter()
                            .enumerate()
                            .map(|(i, (id, label, model, kind))| {
                                let status = self
                                    .state
                                    .lan
                                    .as_ref()
                                    .filter(|(active, _)| Some(active) == id.as_ref())
                                    .map(|(_, s)| *s);
                                let connected = status == Some(LanState::Connected);
                                let name = self
                                    .phone_art
                                    .caption(label.unwrap_or("小米设备"), model.as_ref());
                                control(("device", i), p)
                                    .w_full()
                                    .h(px(64.))
                                    .flex_shrink_0()
                                    .rounded(px(14.))
                                    .bg(rgb(if p.is_dark { p.surface_muted } else { 0xf5f5f5 }))
                                    .hover(move |s| s.bg(rgb(p.surface_hover)))
                                    .flex()
                                    .items_center()
                                    .px(px(14.))
                                    .gap(px(12.))
                                    .when(status.is_some(), |row| {
                                        row.on_mouse_down(
                                            gpui::MouseButton::Right,
                                            cx.listener(|app, _, _, cx| {
                                                cx.stop_propagation();
                                                app.device_view = View::Manage;
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.select_phone(id.clone(), cx)
                                    }))
                                    .child(
                                        div()
                                            .w(px(32.))
                                            .flex_shrink_0()
                                            .flex()
                                            .justify_center()
                                            .child(self.phone_image(model.as_ref(), kind, 34.)),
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
                                                    .text_size(px(13.))
                                                    .line_height(px(19.))
                                                    .text_color(rgb(p.text_primary))
                                                    .child(name),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .line_height(px(16.))
                                                    .text_color(rgb(p.text_secondary))
                                                    .child(match status {
                                                        Some(LanState::Connected) => "已连接",
                                                        Some(LanState::Connecting) => "连接中...",
                                                        _ => "未连接",
                                                    }),
                                            ),
                                    )
                                    .when(connected, |d| {
                                        d.child(
                                            div()
                                                .size(px(20.))
                                                .flex_shrink_0()
                                                .rounded_full()
                                                .bg(rgb(p.accent))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon_check(0xffffff)),
                                        )
                                    })
                            }),
                    ),
            )
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(p.border_subtle))
                    .px(px(20.))
                    .py(px(14.))
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .child(scan_hint(p, cx))
                    .child(
                        control("search-again", p)
                            .px(px(16.))
                            .h(px(28.))
                            .rounded_full()
                            .bg(rgb(if p.is_dark { p.surface_muted } else { 0xf2f2f2 }))
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .flex()
                            .items_center()
                            .text_size(px(13.))
                            .text_color(rgb(p.text_secondary))
                            .font_weight(FontWeight::MEDIUM)
                            .child("重新搜索")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.search_devices();
                                cx.notify()
                            })),
                    ),
            )
    }

    fn search_body(p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        div()
            .flex_1()
            .min_h_0()
            .px(px(20.))
            .flex()
            .flex_col()
            .text_size(px(13.))
            .line_height(px(19.))
            .text_color(rgb(p.text_secondary))
            .child("1. 请确保小米手机或平板已升级至 Hyper OS 3")
            .child("2. 与电脑均处于同一网络，登录同一小米账号")
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(
                        gpui::img(desktop::searching_animation())
                            .id("device-search-dots")
                            .size(px(52.)),
                    )
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x999999))
                            .child("正在搜索..."),
                    ),
            )
            .child(
                div()
                    .h(px(66.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(scan_hint(p, cx)),
            )
    }

    fn scan_body(
        &self,
        p: ThemePalette,
        h: f32,
        w: f32,
        qr: Option<&invite::Invite>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let compact = h < 490. || w < 405.;
        let side = (h - 205.).min(232.).min(w - 50.).max(124.);
        let body = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .w_full()
            .flex_shrink_0()
            .h(px(if compact { side + 12. } else { side + 32. }));
        let message = |s: &'static str| {
            div()
                .text_size(px(14.))
                .text_color(rgb(p.text_secondary))
                .child(s)
        };
        let body = match qr.map(invite::Invite::state) {
            Some(invite::State::Code(code)) => body.child(
                div()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .child(Self::code_square(&code, side)),
            ),
            Some(invite::State::Confirming { .. }) => body.child(message("正在确认设备绑定")),
            None if let Some(label) = self.state.pc_identity.action() => {
                body.child(action("register-pc", label, p, cx, Self::request_pc_setup))
            }
            Some(status @ (invite::State::Failed | invite::State::Expired)) => body.child(
                control("retry-add-qr", p)
                    .text_color(rgb(p.accent))
                    .text_size(px(14.))
                    .child(if matches!(status, invite::State::Expired) {
                        "二维码已过期，点击刷新"
                    } else {
                        "二维码生成失败，点击重试"
                    })
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let View::Scan { invite, .. } = &mut app.device_view {
                            *invite = None;
                        }
                        app.poll_devices();
                        cx.notify()
                    })),
            ),
            _ => body.child(
                gpui::img(desktop::searching_animation())
                    .id("scan-progress")
                    .size(px(52.)),
            ),
        };
        div().flex_1().min_h_0().child(div().id("scan-body").size_full().overflow_y_scroll().px(px(20.)).pb(px(20.)).flex().flex_col()
            .pt(px(if compact{0.}else{(h-467.).max(0.)})).text_size(px(13.)).line_height(px(20.)).text_color(rgb(p.text_secondary))
            .child(body)
            .child(div().flex_shrink_0().child("请确保小米设备在附近，已升级至小米澎湃OS 3 及以上，并与本机登录相同小米账号、连接相同网络。打开小米设备的“相机”，扫描二维码添加设备。"))
            .child(div().flex_shrink_0().mt(px(20.)).child("同步手机通知、传手机照片等 AI 跨设备能力，需将手机升级至小米澎湃 OS 4 及以上。")))
    }

    pub(super) fn device_dialog(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let w = (layout.viewport_width - 32.).clamp(300., 480.);
        let h = (layout.viewport_height - 48.).clamp(320., 540.);
        let (title, body) = match &self.device_view {
            View::Manage | View::Connect(_) => (
                "我的设备",
                div()
                    .px(px(20.))
                    .py(px(12.))
                    .children(self.pairing_settings(p, cx)),
            ),
            View::List => ("我的设备", self.device_rows(p, cx)),
            View::Search { .. } => ("添加设备", Self::search_body(p, cx)),
            View::Scan { help, invite } => (
                if *help {
                    "连接帮助"
                } else {
                    "扫码添加设备"
                },
                self.scan_body(p, h, w, invite.as_ref(), cx),
            ),
        };
        self.keyboard
            .overlay(Layer::Devices, "ic-device-modal-scrim")
            .absolute()
            .inset_0()
            .bg(rgba(p.overlay_scrim))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|app, _, _, cx| {
                app.close_devices();
                cx.notify()
            }))
            .child(
                div()
                    .id("ic-device-modal-panel")
                    .occlude()
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(DIALOG_RADIUS))
                    .bg(rgb(p.surface))
                    .overflow_hidden()
                    .shadow(vec![BoxShadow {
                        color: rgba(0x00000024).into(),
                        offset: point(px(0.), px(20.)),
                        blur_radius: px(60.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(56.))
                            .flex_shrink_0()
                            .pl(px(20.))
                            .pr(px(16.))
                            .pt(px(10.))
                            .when(
                                matches!(
                                    self.device_view,
                                    View::Manage
                                        | View::Connect(_)
                                        | View::Scan { help: false, .. }
                                ),
                                |d| {
                                    d.child(
                                        control("devices-back", p)
                                            .size(px(20.))
                                            .mr(px(12.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .aria_label("返回")
                                            .child(icon_chevron_left(p.text_primary))
                                            .on_click(cx.listener(|app, _, _, cx| {
                                                app.device_view = View::List;
                                                cx.notify()
                                            })),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(20.))
                                    .line_height(px(28.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(p.text_primary))
                                    .child(title),
                            )
                            .child(
                                icon_button("ic-device-modal-close", "关闭", p)
                                    .size(px(32.))
                                    .group("dialog-close")
                                    .child(icon_detail_close(p.text_secondary).size(px(16.)))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        cx.stop_propagation();
                                        app.close_devices();
                                        cx.notify()
                                    })),
                            ),
                    )
                    .child(body),
            )
    }

    pub(super) fn pairing_settings(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if !self.state.login.signed_in() {
            return None;
        }
        let pc = self.state.pc_identity;
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(px(13.))
            .text_color(rgb(p.text_secondary));
        if !pc.registered() {
            if !pc.can_retry() {
                panel = panel.child(pc.label());
            }
            if let Some(label) = pc.action() {
                panel = panel.child(action("pc-repair", label, p, cx, Self::request_pc_setup));
            }
            return Some(panel);
        }
        let (key, _) = self.state.lan.clone()?;
        if self.state.target.as_ref() == Some(&key) {
            let id = key.clone();
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.alias_input.clone()))
                    .child(action(
                        "save-alias",
                        "保存备注",
                        p,
                        cx,
                        move |app, cx| {
                            let alias = app
                                .alias_input
                                .read(cx)
                                .text()
                                .trim()
                                .chars()
                                .take(64)
                                .collect::<String>();
                            let aliases = &mut app.state.data.prefs.aliases;
                            if alias.is_empty() {
                                aliases.remove(&id);
                            } else {
                                aliases.insert(id.clone(), alias);
                            }
                            app.commit(cx);
                        },
                    )),
            );
        }
        Some(
            panel.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("已配对设备")
                    .child(
                        action_face(control("device-forget", p), p)
                            .hover(move |s| s.bg(rgb(p.accent_soft)).text_color(rgb(p.accent_text)))
                            .child("断开并忘记")
                            .on_click(cx.listener(move |app, _, window, cx| {
                                cx.stop_propagation();
                                if app.try_command(AppCommand::DisconnectDevice(key.clone()), cx) {
                                    app.desktop.reset(window);
                                    app.state.target = None;
                                    app.state.lan = None;
                                }
                            })),
                    ),
            ),
        )
    }
}
