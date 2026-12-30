//! Only a live LAN peer supplies a transfer target. An account device name
//! is never a pairing credential.
use super::*;
use gpui::{Animation, AnimationExt};
use hc_account::personal::cloud::find::DeviceCard;
use hc_runtime::device_art::Model;
use hc_runtime::transfer::FileKind;
use phone_art::PhoneArt;

#[derive(Default)]
pub(super) struct ShareUi {
    pub(super) submitting: bool,
    pub(super) result: Option<Feedback>,
    generation: u64,
    destination: Option<(String, FileKind)>,
    drag: Option<String>,
    preparing: bool,
    choose_until: Option<Instant>,
}
pub(super) struct Feedback {
    device: Option<String>,
    title: &'static str,
    notice: &'static str,
    detail: String,
    directory: Option<PathBuf>,
    until: Instant,
    complete: bool,
    kind: hc_runtime::transfer::FileKind,
}
impl ShareUi {
    pub(super) fn fail(&mut self, device: Option<String>, reason: &str) {
        self.result = Some(Feedback {
            device,
            title: "发送失败",
            notice: "发送失败",
            detail: reason.into(),
            directory: None,
            until: Instant::now() + Duration::from_secs(8),
            complete: false,
            kind: Default::default(),
        });
    }
    pub(super) fn finish(
        &mut self,
        o: &hc_runtime::transfer::Offer,
        status: &'static str,
        directory: Option<PathBuf>,
    ) {
        let complete = status == "已完成";
        let title = match (complete, o.incoming) {
            (true, true) => "接收完成",
            (true, false) => "发送完成",
            (false, _) if status.contains("取消") => "传输已取消",
            (false, true) if status.contains("拒绝") => "已拒绝",
            (false, false) if status.contains("拒绝") => "对方已拒绝",
            (false, true) => "接收失败",
            (false, false) => "发送失败",
        };
        let prefix = if o.incoming {
            "发送设备"
        } else {
            "接收设备"
        };
        self.result = Some(Feedback {
            device: Some(o.device.clone()),
            kind: o.file_kind,
            title,
            notice: status,
            detail: format!("{prefix}：{}", o.peer),
            directory,
            until: Instant::now() + Duration::from_secs(3),
            complete,
        });
    }
    fn completed(&self, target: Option<&str>) -> bool {
        self.result
            .as_ref()
            .is_some_and(|r| r.complete && target.is_some() && r.device.as_deref() == target)
    }
    // Successful transfers already have a device tile and a history entry.
    // Keep them from adding a persistent footer to unrelated pages.
    pub(super) fn global_notice(&self, page: NavPage) -> Option<&'static str> {
        let result = self.result.as_ref()?;
        (page != NavPage::MiShare && !result.complete).then_some(result.notice)
    }
}
impl AppDomainState {
    pub(super) fn finish_share(
        &mut self,
        offer: &hc_runtime::transfer::Offer,
        status: &'static str,
        directory: Option<PathBuf>,
    ) -> bool {
        // A request can time out before Started. A pending request can never
        // complete successfully until the runtime actually starts the job.
        if self.transfer.as_ref() != Some(offer)
            && (self.transfer.is_some()
                || status == "已完成"
                || self.pending.as_ref() != Some(offer))
        {
            return false;
        }
        self.share.finish(offer, status, directory);
        self.pending = None;
        self.transfer = None;
        self.progress = None;
        true
    }

    pub(super) fn reset_share_selection(&mut self) {
        self.share.generation = self.share.generation.wrapping_add(1);
        self.share.preparing = false;
        self.share.choose_until = None;
        self.share.drag = None;
        self.share.destination = None;
        self.staged_files.clear();
        self.share.result = None;
    }
    pub(super) fn expire_share_feedback(&mut self, now: Instant) -> bool {
        if self.share.choose_until.is_some_and(|until| now >= until) {
            self.reset_share_selection();
            return true;
        }
        if self.share.result.as_ref().is_some_and(|r| now >= r.until) {
            self.share.result = None;
            return true;
        }
        false
    }
    fn share_busy(&self) -> bool {
        self.share.preparing
            || self.share.submitting
            || self.transfer.is_some()
            || self.pending.is_some()
    }
    /// Never turn a file dropped on empty space into a future automatic send.
    fn prepare_send(
        &mut self,
        target: Option<String>,
        batch: Vec<StagedOutgoingFile>,
    ) -> Option<AppCommand> {
        if batch.is_empty() || self.share_busy() {
            return None;
        }
        self.reset_share_selection();
        if let Some(file) = batch
            .iter()
            .find(|f| !f.safe_name_ok || f.size_bytes.is_none())
        {
            self.share.fail(
                target,
                if file.is_dir {
                    "暂不支持发送文件夹，请仅选择文件"
                } else if !file.safe_name_ok {
                    "文件名不受支持。"
                } else {
                    "无法读取文件，请重新选择。"
                },
            );
            return None;
        }
        let mut peers = self.discovery.mobile_devices();
        let Some(id) = target else {
            let discovered = peers.count();
            if discovered > 1 {
                self.staged_files = batch;
                self.share.choose_until = Some(Instant::now() + Duration::from_secs(60));
            } else {
                self.share.fail(
                    None,
                    if discovered == 0 {
                        "未发现在线设备，请检查设备互传和局域网。"
                    } else {
                        "尚未建立安全连接，请先配对设备。"
                    },
                );
            }
            return None;
        };
        if !peers.any(|peer| peer.internal_key == id) {
            self.share.fail(Some(id), "设备已离线，请重新选择。");
            return None;
        }
        self.share.destination = Some((id.clone(), FileKind::of(&batch[0].display_name)));
        self.share.submitting = true;
        Some(AppCommand::SendFiles(
            id,
            batch.into_iter().map(|f| f.path).collect(),
        ))
    }
}

impl HyperConnectApp {
    fn choose_for(&mut self, target: Option<String>, cx: &mut Context<Self>) {
        self.state.expire_share_feedback(Instant::now());
        if self.state.share_busy() {
            return;
        }
        if !self.state.staged_files.is_empty() && target.is_some() {
            let batch = std::mem::take(&mut self.state.staged_files);
            self.submit_files(target, batch, cx);
            return;
        }
        self.state.reset_share_selection();
        let generation = self.state.share.generation;
        self.state.share.preparing = true;
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async {
                    rfd::FileDialog::new()
                        .set_title("选择发送的文件")
                        .pick_files()
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.state.share.generation != generation {
                    return;
                }
                app.state.share.preparing = false;
                if let Some(files) = files {
                    app.stage_for(target, files, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn stage_for(
        &mut self,
        target: Option<String>,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || self.state.share_busy() {
            return;
        }
        self.state.reset_share_selection();
        if paths.len() > 1024 {
            self.state.share.fail(target, "一次最多发送 1024 个文件。");
            cx.notify();
            return;
        }
        let generation = self.state.share.generation;
        self.state.share.preparing = true;
        cx.spawn(async move |this, cx| {
            let batch = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let meta = std::fs::symlink_metadata(&path).ok();
                            let dir = meta.as_ref().is_some_and(|m| m.is_dir());
                            let size = meta.filter(|m| m.is_file()).map(|m| m.len());
                            StagedOutgoingFile::from_metadata(path, dir, size)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.state.share.generation != generation {
                    return;
                }
                app.state.share.preparing = false;
                app.submit_files(target, batch, cx)
            });
        })
        .detach();
    }
    fn submit_files(
        &mut self,
        target: Option<String>,
        batch: Vec<StagedOutgoingFile>,
        cx: &mut Context<Self>,
    ) {
        if let Some(cmd) = self.state.prepare_send(target.clone(), batch)
            && !self.backend.send(cmd)
        {
            self.state.share.submitting = false;
            self.state.share.fail(target, "后台繁忙，请稍后重试。");
        }
        cx.notify();
    }
    fn share_feedback(&self, p: ThemePalette, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let state = &self.state;
        let mut actions = div().flex().items_center().gap(px(XS));
        let mut fraction = None;
        let mut failed = false;
        let (title, detail) = if let Some(o) = state.pending.clone() {
            let id = o.id.clone();
            actions = actions
                .child(action("ms-accept", "接收", p, cx, move |app, cx| {
                    app.command(AppCommand::AcceptTransfer(id.clone()), cx)
                }))
                .child(action("ms-decline", "拒绝", p, cx, move |app, cx| {
                    app.command(AppCommand::RejectTransfer(o.id.clone()), cx)
                }));
            (
                format!("{} 发来 {} 项 · {}", o.peer, o.count, format_bytes(o.bytes)),
                "接收后，本次配对有效期间自动接收此设备的文件".into(),
            )
        } else if let Some(o) = state.transfer.clone() {
            let progress = state.progress.as_ref().filter(|v| v.id == o.id);
            let verb = if o.incoming { "接收" } else { "发送" };
            let unit = match o.file_kind {
                FileKind::Picture => "张照片",
                FileKind::Video => "个视频",
                _ => "个文件",
            };
            fraction = Some(progress.map_or(0., |v| ratio(v.done, v.bytes)));
            let detail = match progress {
                Some(v) if v.done > 0 => {
                    format!("{} / {}", format_bytes(v.done), format_bytes(v.bytes))
                }
                _ => format_bytes(o.bytes),
            };
            (format!("正在{verb} {} {unit}", o.count), detail)
        } else if !state.staged_files.is_empty() {
            actions = actions.child(action("ms-clear", "取消", p, cx, |app, cx| {
                app.state.reset_share_selection();
                cx.notify()
            }));
            (
                format!("已选 {} 项", state.staged_files.len()),
                "点击要接收文件的设备球".into(),
            )
        } else if state.share.submitting {
            actions = actions.child(
                action("ms-cancel-waiting", "取消发送", p, cx, |app, cx| {
                    app.command(AppCommand::CancelPendingSend, cx)
                })
                .h(px(24.))
                .rounded(px(7.))
                .px(px(10.))
                .text_size(px(12.)),
            );
            let name = state
                .share
                .destination
                .as_ref()
                .and_then(|(id, _)| state.discovery.peers.iter().find(|v| &v.internal_key == id))
                .and_then(|v| v.display_name.as_deref())
                .unwrap_or("小米设备");
            ("准备发送".into(), format!("接收设备：{name}"))
        } else {
            let r = state.share.result.as_ref()?;
            failed = !r.complete;
            if let Some(dir) = r.directory.clone() {
                actions = actions.child(action(
                    "ms-open-folder",
                    "打开文件夹",
                    p,
                    cx,
                    move |_, cx| {
                        Self::open_received_folder(dir.clone(), cx);
                    },
                ));
            }
            (r.title.into(), r.detail.clone())
        };
        let receiving = state.pending.is_some();
        let kind = state
            .pending
            .as_ref()
            .or(state.transfer.as_ref())
            .map(|o| o.file_kind)
            .or_else(|| state.share.result.as_ref().map(|r| r.kind))
            .unwrap_or_default();
        let kind = state
            .share
            .destination
            .as_ref()
            .filter(|_| state.share.submitting)
            .map_or(kind, |v| v.1);
        let width = if receiving { 400. } else { 264. };
        let header = div()
            .flex()
            .items_center()
            .w_full()
            .gap(px(12.))
            .child(
                div()
                    .size(px(32.))
                    .flex_shrink_0()
                    .child(share_attachment(kind)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(18.))
                            .text_color(rgb(if failed {
                                p.danger_text
                            } else {
                                p.text_primary
                            }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(rgb(p.text_secondary))
                            .when(!receiving && !failed, |d| d.truncate())
                            .child(detail),
                    ),
            )
            .child(actions);
        Some(
            div()
                .relative()
                .max_w_full()
                .w(px(width))
                .min_h(px(60.))
                .flex()
                .flex_col()
                .justify_center()
                .flex_shrink_0()
                .gap(px(7.))
                .rounded(px(12.))
                .bg(rgb(p.surface))
                .border_1()
                .border_color(rgb(p.border_subtle))
                .px(px(14.))
                .py(px(9.))
                .shadow(vec![BoxShadow {
                    color: rgba(0x00000021).into(),
                    offset: point(px(0.), px(8.)),
                    blur_radius: px(32.),
                    spread_radius: px(0.),
                    inset: false,
                }])
                .child(
                    div()
                        .absolute()
                        .bottom(px(-9.))
                        .left(gpui::relative(0.5))
                        .ml(px(-9.))
                        .child(tinted_svg(
                            include_bytes!("../assets/mi/share-pointer.svg"),
                            18.,
                            p.surface,
                        )),
                )
                .child(header)
                .children(
                    fraction
                        .zip(state.transfer.as_ref())
                        .map(|(fraction, offer)| {
                            let id = offer.id.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(5.))
                                        .bg(rgb(p.border_subtle))
                                        .rounded_full()
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_full()
                                                .bg(rgb(p.accent))
                                                .w(gpui::relative(fraction)),
                                        ),
                                )
                                .child(
                                    control("ms-stop", p)
                                        .size(px(16.))
                                        .aria_label("取消传输")
                                        .child(icon_detail_close(p.text_secondary).size(px(14.)))
                                        .on_click(cx.listener(move |app, _, _, cx| {
                                            app.command(AppCommand::CancelTransfer(id.clone()), cx)
                                        })),
                                )
                        }),
                ),
        )
    }
}

struct PhoneTile {
    target: Option<String>,
    model: Option<Model>,
    kind: Option<hc_core::MobileKind>,
    title: String,
    subtitle: String,
    hint: String,
}

impl AppDomainState {
    fn share_tiles(&self) -> Vec<PhoneTile> {
        // Keep the selected LAN identifier across the picker. A phone with
        // the same model as the cloud listing must still prove its identity.
        self.discovery
            .mobile_devices()
            .map(|peer| {
                let name = peer.display_name.as_deref().unwrap_or("附近设备");
                let alias = self.data.prefs.aliases.get(&peer.internal_key);
                let (title, subtitle) = if let Some(alias) = alias {
                    (alias.as_str(), name)
                } else if let Some((owner, model)) = name.rsplit_once('的')
                    && !owner.is_empty()
                    && !model.is_empty()
                {
                    (&name[..owner.len() + '的'.len_utf8()], model)
                } else {
                    (name, peer.state.label_zh())
                };
                let verified=matches!(&self.lan,Some((id,hc_runtime::LanState::Connected)) if id==&peer.internal_key);
                let title=if verified && alias.is_none(){"我的"}else{title};
                PhoneTile {
                    target: Some(peer.internal_key.clone()),
                    model: Model::from_label(name),
                    kind: peer.mobile_kind,
                    title: title.into(),
                    subtitle: subtitle.into(),
                    hint: format!("{name} · {}", peer.state.label_zh()),
                }
            })
            .collect()
    }
}

impl HyperConnectApp {
    pub(crate) fn open_received_folder(path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    path.is_absolute()
                        && path.is_dir()
                        && std::process::Command::new("explorer.exe")
                            .arg(path)
                            .spawn()
                            .is_ok()
                })
                .await;
            if !ok {
                let _ = this.update(cx, |app, cx| {
                    app.toast.show("无法打开文件所在目录");
                    cx.notify()
                });
            }
        })
        .detach();
    }

    pub(super) fn account_phones(&self) -> impl Iterator<Item = &DeviceCard> {
        let allowed = self.state.login.signed_in() && self.state.find_auth.signed_in();
        self.find_devices
            .iter()
            .flat_map(|view| &view.0.devices)
            .filter(move |d| allowed && !d.audio && (d.phone || PhoneArt::card_model(d).is_some()))
    }
    pub(super) fn account_phone(&self) -> Option<&DeviceCard> {
        let mut phones = self.account_phones();
        let phone = phones.next()?;
        phones.next().is_none().then_some(phone)
    }

    fn transfer_tiles(&self) -> Vec<PhoneTile> {
        if !self.state.login.signed_in() {
            return vec![];
        }
        let mut tiles = self.state.share_tiles();
        tiles.retain(|tile|tile.target.as_ref().is_some_and(|id| {
            matches!(&self.state.lan,Some((active,hc_runtime::LanState::Connected)) if id==active)
            || self.state.transfer.as_ref().or(self.state.pending.as_ref()).is_some_and(|offer|offer.device==*id)
            || self.state.share.result.as_ref().and_then(|r|r.device.as_ref())==Some(id)
        }));
        for tile in &mut tiles {
            let Some(target) = tile.target.as_ref() else {
                continue;
            };
            if tile.model.is_none() {
                tile.model = self
                    .state
                    .discovery
                    .peers
                    .iter()
                    .find(|p| &p.internal_key == target)
                    .and_then(|p| self.phone_model(p.display_name.as_deref()));
            }
            if let Some(model) = &tile.model
                && !tile.title.ends_with(self.phone_art.name(model))
            {
                tile.subtitle = self.phone_art.name(model).to_owned();
            }
        }
        tiles
    }

    pub(super) fn render_mishare(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let phones = self.transfer_tiles();
        let cols = layout.mishare_orb_cols;
        let mut feedback = self.share_feedback(p, cx);
        let state = &self.state;
        let offer = state.transfer.as_ref().or(state.pending.as_ref());
        let focused = offer
            .map(|v| v.device.as_str())
            .or_else(|| {
                state
                    .share
                    .destination
                    .as_ref()
                    .filter(|_| state.share.submitting)
                    .map(|v| v.0.as_str())
            })
            .or_else(|| {
                state
                    .share
                    .result
                    .as_ref()
                    .and_then(|r| r.device.as_deref())
            });
        let focus = phones
            .iter()
            .position(|tile| tile.target.as_deref() == focused)
            .unwrap_or(0);
        let dragging = cx.has_active_drag() && !state.share_busy();
        let rows = phones
            .chunks(cols)
            .enumerate()
            .map(|(row, phones)| {
                div()
                    .flex()
                    .flex_shrink_0()
                    .justify_center()
                    .gap(px(40.))
                    .children(phones.iter().enumerate().map(|(col, tile)| {
                        let i = row * cols + col;
                        let active = tile.target.as_deref() == focused;
                        let done = state.share.completed(tile.target.as_deref());
                        let busy = active && (state.share.submitting || state.transfer.is_some());
                        let drag = dragging && state.share.drag == tile.target;
                        let mode = if busy {
                            let f = state
                                .progress
                                .as_ref()
                                .filter(|v| offer.is_some_and(|o| o.id == v.id))
                                .map_or(0., |v| ratio(v.done, v.bytes));
                            TileMode::Transfer(f, offer.is_some_and(|v| v.incoming))
                        } else if drag {
                            TileMode::Drag
                        } else if done {
                            TileMode::Done
                        } else if active && state.share.result.is_some() {
                            TileMode::Failed
                        } else {
                            TileMode::Idle
                        };
                        let phone = self.phone_image(
                            tile.model.as_ref(),
                            tile.kind,
                            if drag { 38.64 } else { 36.8 },
                        );
                        let popup = if i == focus { feedback.take() } else { None };
                        div()
                            .relative()
                            .w(px(112.))
                            .h(px(138.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(phone_tile(i, tile, phone, mode, p, cx))
                            .children(popup.map(|bubble| {
                                div()
                                    .absolute()
                                    .bottom(gpui::relative(1.))
                                    .pb(px(9.))
                                    .w(px(if state.pending.is_some() { 400. } else { 264. }))
                                    .flex()
                                    .justify_center()
                                    .child(bubble)
                            }))
                    }))
            })
            .collect::<Vec<_>>();
        let compact = layout.compact_height;
        let empty = phones.is_empty();
        let zone = div()
            .id("mishare-drop-zone")
            .size_full()
            .bg(rgb(p.canvas_bg))
            .flex()
            .flex_col()
            .when(
                !empty && matches!(state.lan, Some((_, hc_runtime::LanState::Connected))),
                |d| d.on_drop(cx.listener(Self::on_external_drop)),
            )
            .child(
                stacked_header(layout.page_inset)
                    .child(
                        div()
                            .text_size(px(if compact { 22. } else { 28. }))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(px(BUTTON))
                            .text_color(rgb(p.text_primary))
                            .child("小米互传"),
                    )
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(22.))
                            .text_color(rgb(p.text_secondary))
                            .child("点击设备球选择或拖拽文件至设备球发送"),
                    ),
            );
        let zone = if empty {
            zone.child(
                div()
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .items_center()
                    .pt(px(10.))
                    .child(searching(p))
                    .children(feedback.map(|f| {
                        div()
                            .absolute()
                            .top(px(12.))
                            .flex()
                            .justify_center()
                            .w_full()
                            .child(f)
                    })),
            )
        } else {
            zone.child(scroll_area(
                &self.scrolls.mishare_center,
                p.is_dark,
                div()
                    .id("mishare-center-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scrolls.mishare_center.handle)
                    .px(px(16.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .my_auto()
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .pt(px(104.))
                            .pb(px(86.))
                            .gap(px(102.))
                            .children(rows),
                    ),
            ))
        };
        zone.child(
            div()
                .px(px(layout.page_inset))
                .pb(px(LG))
                .pt(px(XS))
                .flex()
                .items_center()
                .gap(px(SM))
                .child(icon_pc_small(p.text_secondary))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(rgb(p.text_secondary))
                        .child(format!("本机名称：{}", self.local_pc_name)),
                ),
        )
        .into_any_element()
    }
}

fn ratio(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.
    } else {
        done.min(total) as f32 / total as f32
    }
}

// Six expanding ripples, spaced 60 frames apart on a 495-frame, 60 Hz timeline.
// Use one small cached alpha mask and vary size/opacity, never animate the layout.
fn wave(t: f32, index: usize) -> (f32, f32) {
    let x = ((495. * t - 30. - index as f32 * 60.) / 180.).clamp(0., 1.);
    let k = x * x * (3. - 2. * x);
    (448. * 1656. / 2100. * 0.88 * k, 1. - k)
}
fn ripple(dark: bool) -> std::sync::Arc<gpui::RenderImage> {
    use std::sync::{Arc, OnceLock};
    static MASKS: [OnceLock<Arc<gpui::RenderImage>>; 2] = [OnceLock::new(), OnceLock::new()];
    MASKS[dark as usize]
        .get_or_init(|| {
            let color = if dark { 255 } else { 0 };
            let pixels = image::RgbaImage::from_fn(384, 384, |x, y| {
                let d = (x as f32 - 191.5).hypot(y as f32 - 191.5) / 192.;
                let alpha = if d < 1. {
                    (0.12 + 0.72 * d.powi(9)) * ((1. - d) * 140.).min(1.)
                } else {
                    0.
                };
                image::Rgba([color, color, color, (alpha * 255.) as u8])
            });
            Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(pixels)
            ]))
        })
        .clone()
}
fn searching(p: ThemePalette) -> gpui::Div {
    let mask = ripple(p.is_dark);
    div()
        .relative()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(4.))
        .child(
            div().absolute().size(px(448.)).with_animation(
                "ms-search-waves",
                Animation::new(Duration::from_millis(8250))
                    .repeat()
                    .with_max_fps(30.),
                move |d, t| {
                    d.children((0..6).filter_map(|i| {
                        let (size, alpha) = wave(t, i);
                        (size > 0.5 && alpha > 0.).then(|| {
                            gpui::img(mask.clone())
                                .absolute()
                                .top(px((448. - size) * 0.5))
                                .left(px((448. - size) * 0.5))
                                .size(px(size))
                                .opacity(alpha * if p.is_dark { 0.4 } else { 0.1 })
                        })
                    }))
                },
            ),
        )
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(21.))
                .text_color(rgb(p.text_secondary))
                .font_weight(FontWeight::MEDIUM)
                .child("正在搜索设备"),
        )
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(rgb(if p.is_dark { p.text_muted } else { 0x9da2af }))
                .child("请小米手机、平板打开互传，并连接相同网络"),
        )
}

#[derive(Clone, Copy)]
enum TileMode {
    Idle,
    Drag,
    Transfer(f32, bool),
    Done,
    Failed,
}

fn progress_ring(fraction: f32, p: ThemePalette) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            for (part, color) in [
                (1., rgba(0x3482ff29)),
                (fraction, rgba((p.accent << 8) | 255)),
            ] {
                if part <= 0. {
                    continue;
                }
                let mut path = gpui::PathBuilder::stroke(px(3.));
                let count = (160. * part).ceil() as usize;
                path.move_to(center + point(px(0.), px(-36.5)));
                for i in 1..=count {
                    let angle = std::f32::consts::TAU * part * i as f32 / count as f32;
                    path.line_to(center + point(px(angle.sin() * 36.5), px(-angle.cos() * 36.5)));
                }
                if let Ok(geometry) = path.build() {
                    window.paint_path(geometry, color);
                }
            }
        },
    )
    .absolute()
    .size(px(76.))
}

fn phone_tile(
    index: usize,
    tile: &PhoneTile,
    icon: gpui::AnyElement,
    mode: TileMode,
    p: ThemePalette,
    cx: &mut Context<HyperConnectApp>,
) -> gpui::AnyElement {
    let click = tile.target.clone();
    let drop_target = click.clone();
    let drag_target = click.clone();
    let done = matches!(mode, TileMode::Done);
    let dragging = matches!(mode, TileMode::Drag);
    let scale = if dragging { 1.05 } else { 1. };
    let (subtitle, ink) = match mode {
        TileMode::Idle => (tile.subtitle.as_str(), p.text_secondary),
        TileMode::Drag => ("将文件拖放到此区域发送", p.text_secondary),
        TileMode::Transfer(_, incoming) => (if incoming { "接收中" } else { "发送中" }, p.accent),
        TileMode::Done => ("已完成", p.accent),
        TileMode::Failed => ("传输失败", p.danger_text),
    };
    let label = div()
        .mt(px(2. * scale))
        .w_full()
        .text_center()
        .overflow_hidden()
        .h(px(18. * scale))
        .text_size(px(13. * scale))
        .line_height(px(18. * scale))
        .text_color(rgb(ink));
    let label = if dragging {
        label.relative().child(
            div()
                .absolute()
                .flex()
                .whitespace_nowrap()
                .children((0..2).map(|_| {
                    div()
                        .w(px(214.))
                        .flex_shrink_0()
                        .text_left()
                        .child("将文件拖放到此区域发送")
                }))
                .with_animation(
                    ("ms-marquee", index),
                    Animation::new(Duration::from_secs(4))
                        .repeat()
                        .with_max_fps(60.),
                    |d, t| d.left(px(-214. * ((t - 0.05) / 0.9).clamp(0., 1.))),
                ),
        )
    } else {
        label.truncate().child(subtitle.to_owned())
    };
    let face = div()
        .size(px(if done { 64. } else { 58. * scale }))
        .rounded_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(if done { p.accent } else { p.surface }))
        .shadow(vec![BoxShadow {
            color: rgba(if done {
                0x3482ff52
            } else if p.is_dark {
                0x0000004d
            } else {
                0x00000017
            })
            .into(),
            offset: point(px(0.), px(10.)),
            blur_radius: px(if done { 24. } else { 16. }),
            spread_radius: px(0.),
            inset: false,
        }])
        .child(if done {
            icon_share_check(0xffffff).into_any_element()
        } else {
            icon
        });
    let wait = match mode {
        TileMode::Transfer(f, _) => Some(progress_ring(f, p)),
        _ => None,
    };
    let enabled = !matches!(mode, TileMode::Transfer(..));
    let item = control(("ms-orb", index), p)
        .relative()
        .w(px(112. * scale))
        .py(px(8. * scale))
        .px(px(4. * scale))
        .flex_shrink_0()
        .rounded(px(18. * scale))
        .flex()
        .flex_col()
        .items_center()
        .aria_label(tile.title.clone())
        .aria_description(tile.hint.clone())
        .when(enabled && !dragging, |d| {
            d.hover(move |s| s.bg(rgba(if p.is_dark { 0xffffff0d } else { 0x00000008 })))
        })
        .when(dragging, |d| d.bg(rgba(0x3482ff0d)))
        .on_drag_move::<ExternalPaths>(cx.listener(
            move |app, event: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                let hover = event.bounds.contains(&event.event.position);
                let current = &mut app.state.share.drag;
                if hover && *current != drag_target {
                    *current = drag_target.clone();
                    cx.notify();
                } else if !hover && *current == drag_target {
                    *current = None;
                    cx.notify();
                }
            },
        ))
        .on_drop(cx.listener(move |app, paths: &ExternalPaths, _, cx| {
            cx.stop_propagation();
            app.state.share.drag = None;
            app.stage_for(drop_target.clone(), paths.paths().to_vec(), cx);
        }))
        .on_click(cx.listener(move |app, _, _, cx| {
            app.choose_for(click.clone(), cx);
            cx.notify();
        }))
        .child(
            div()
                .relative()
                .h(px(74. * scale))
                .mb(px(8. * scale))
                .flex()
                .items_center()
                .justify_center()
                .children(wait)
                .child(face),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .truncate()
                .text_size(px(15. * scale))
                .line_height(px(20. * scale))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.text_primary))
                .child(tile.title.clone()),
        )
        .child(label);
    let delay = index.min(8) as f32 * 55.;
    item.with_animation(
        ("ms-arrive", index),
        Animation::new(Duration::from_millis(260 + delay as u64)),
        move |d, t| {
            let phase = ((t * (260. + delay) - delay) / 260.).clamp(0., 1.);
            let ease = 1. - (1. - phase).powi(2);
            d.opacity(ease).left(px(16. * (1. - ease)))
        },
    )
    .into_any_element()
}

#[cfg(feature = "local-check")]
impl HyperConnectApp {
    // Runs exclusively in the isolated UI test (temporary storage, no account
    // or discovery worker). No paths, network commands or file operations.
    pub(super) fn exercise_device_views(&mut self, stage: u8, cx: &mut Context<Self>) {
        use hc_runtime::transfer::{Offer, Progress};
        let id = String::from("layout-fixture");
        match stage {
            19 => {
                self.set_theme(ThemeMode::Light, cx);
                self.state.auth_modal_open = false;
                self.state.page = NavPage::Interconnect;
                self.state.discovery.peers = vec![hc_core::PeerRecord {
                    internal_key: id.clone(),
                    display_name: Some("Xiaomi 14".into()),
                    mobile_kind: Some(hc_core::MobileKind::Phone),
                    state: hc_core::PeerCapabilityState::SessionConnected,
                    source: hc_core::EvidenceSource::RealNetwork,
                    interface_id: String::new(),
                    last_seen_ms: 0,
                    mirror_available: false,
                }];
                self.state.lan = Some((id, hc_runtime::LanState::Connected));
                self.open_devices();
            }
            20 => {
                self.device_view = devices::View::Search {
                    started: Instant::now(),
                    responses: 0,
                }
            }
            21 => {
                self.close_devices();
                self.state.page = NavPage::MiShare;
                self.state.lan = None;
            }
            22 => self.state.lan = Some((id, hc_runtime::LanState::Connected)),
            23 => {
                assert!(cx.has_active_drag());
                if self.state.login.signed_in() {
                    assert_eq!(self.state.share.drag.as_ref(), Some(&id));
                } else {
                    // Stale discovery and LAN data must not expose a drop target.
                    assert!(self.transfer_tiles().is_empty());
                    assert!(self.state.share.drag.is_none());
                }
            }
            24 => {
                assert!(!cx.has_active_drag());
                self.state.transfer = Some(Offer {
                    id: "layout".into(),
                    peer: "Xiaomi 14".into(),
                    device: id,
                    file_kind: FileKind::Text,
                    count: 1,
                    bytes: 90,
                    incoming: false,
                });
                self.state.progress = Some(Progress {
                    id: "layout".into(),
                    done: 60,
                    bytes: 90,
                    bytes_per_second: 30,
                });
            }
            25 => {
                let offer = self.state.transfer.clone().unwrap();
                assert!(self.state.finish_share(&offer, "已完成", None));
            }
            26 => {
                self.state.page = NavPage::Interconnect;
                self.state.lan = Some((id, hc_runtime::LanState::Offline));
                self.desktop.exercise_offline_dock();
            }
            27 => self.state.page = NavPage::Gallery,
            28 => self.state.page = NavPage::Notes,
            _ => unreachable!(),
        }
        println!("device_layout_stage={stage}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hc_core::{EvidenceSource, PeerCapabilityState, PeerRecord};

    fn state() -> AppDomainState {
        AppDomainState::new(Default::default(), PathBuf::new(), false)
    }

    fn peer(key: &str) -> PeerRecord {
        PeerRecord {
            internal_key: key.into(),
            display_name: Some("测试的Xiaomi 14".into()),
            mobile_kind: Some(hc_core::MobileKind::Phone),
            state: PeerCapabilityState::DeviceInformationAvailable,
            source: EvidenceSource::RealNetwork,
            interface_id: String::new(),
            last_seen_ms: 0,
            mirror_available: false,
        }
    }

    #[test]
    fn progress_is_bounded_and_each_wave_finishes_before_looping() {
        assert_eq!(ratio(6, 0), 0.);
        assert_eq!(ratio(5, 10), 0.5);
        assert_eq!(ratio(7, 6), 1.);
        for i in 0..6 {
            assert_eq!(wave(0., i).0, 0.);
            let (diameter, alpha) = wave((120. + 60. * i as f32) / 495., i);
            assert!((diameter - 155.).abs() < 1.);
            assert!((alpha - 0.5).abs() < 0.001);
        }
    }
    #[test]
    fn verified_lan_link_supplies_my_device_title_only_for_that_phone() {
        let mut app = state();
        app.discovery.peers.extend([peer("left"), peer("right")]);
        app.lan = Some(("right".into(), hc_runtime::LanState::Connected));
        let tiles = app.share_tiles();
        assert_ne!(tiles[0].title, "我的");
        assert_eq!(tiles[1].title, "我的");
        app.lan = Some(("right".into(), hc_runtime::LanState::Offline));
        assert_ne!(app.share_tiles()[1].title, "我的");
    }
    #[test]
    fn offline_cloud_profiles_are_not_transfer_destinations() {
        let mut app = state();
        for running in [false, true, false] {
            app.discovery.running = running;
            assert!(app.share_tiles().is_empty());
            assert!(app.drop_target().is_none());
        }
    }

    #[test]
    fn model_matching_does_not_turn_an_announcement_into_a_trusted_destination() {
        let mut app = state();
        app.discovery.peers.push(peer("first"));
        let tiles = app.share_tiles();
        assert_eq!(tiles.len(), 1);
        assert_ne!(tiles[0].title, "我的");
        assert_eq!(tiles[0].target.as_deref(), Some("first"));
        assert!(!app.discovery.peers[0].state.allows_file_transfer());
        app.discovery.peers[0].state = PeerCapabilityState::FileTransferCapable;
        assert_eq!(app.share_tiles()[0].target.as_deref(), Some("first"));
    }

    #[test]
    fn duplicate_models_keep_individual_targets_and_aliases() {
        let mut app = state();
        app.discovery.peers.extend([peer("one"), peer("two")]);
        app.data
            .prefs
            .aliases
            .insert("two".into(), "工作手机".into());
        let tiles = app.share_tiles();
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].subtitle, "Xiaomi 14");
        assert_eq!(tiles[0].target.as_deref(), Some("one"));
        assert_eq!(tiles[1].title, "工作手机");
        assert_eq!(tiles[1].target.as_deref(), Some("two"));
        assert!(app.drop_target().is_none());
    }

    fn batch() -> Vec<StagedOutgoingFile> {
        vec![StagedOutgoingFile::from_metadata(
            "照片.jpg".into(),
            false,
            Some(507),
        )]
    }
    #[test]
    fn pick_or_drop_dispatches_once_without_an_overlay() {
        let mut app = state();
        app.discovery.peers.push(peer("A"));
        let Some(AppCommand::SendFiles(id, files)) = app.prepare_send(app.drop_target(), batch())
        else {
            panic!()
        };
        assert_eq!(id, "A");
        assert_eq!(files, vec![PathBuf::from("照片.jpg")]);
        assert!(!app.show_devices && app.staged_files.is_empty());
        assert!(app.prepare_send(Some("A".into()), batch()).is_none());
        assert!(!app.share.completed(Some("A")));
    }
    #[test]
    fn waiting_for_a_choice_never_retargets_or_sends_on_discovery() {
        let mut app = state();
        app.discovery.peers.extend([peer("A"), peer("B")]);
        assert!(app.prepare_send(app.drop_target(), batch()).is_none());
        assert_eq!(app.staged_files.len(), 1);
        assert!(!app.show_devices);
        app.discovery.peers.remove(0);
        let files = std::mem::take(&mut app.staged_files);
        assert!(app.prepare_send(Some("A".into()), files).is_none());
        assert!(app.share.result.is_some());
        assert!(app.staged_files.is_empty());
        app.discovery.peers.push(peer("C"));
        assert!(app.prepare_send(None, batch()).is_none());
        assert!(app.expire_share_feedback(Instant::now() + Duration::from_secs(61)));
        assert!(app.staged_files.is_empty());
    }
    #[test]
    fn only_a_success_receipt_marks_the_corresponding_tile() {
        let mut app = state();
        let offer = hc_runtime::transfer::Offer {
            id: "1".into(),
            peer: "same".into(),
            device: "A".into(),
            file_kind: Default::default(),
            incoming: false,
            count: 1,
            bytes: 5,
        };
        assert!(!app.finish_share(&offer, "已完成", None));
        let incoming = hc_runtime::transfer::Offer {
            incoming: true,
            ..offer.clone()
        };
        app.pending = Some(incoming.clone());
        assert!(!app.finish_share(&incoming, "已完成", None));
        assert!(app.finish_share(&incoming, "已拒绝", None));
        for s in ["已拒绝", "传输失败", "已取消"] {
            app.transfer = Some(offer.clone());
            assert!(app.finish_share(&offer, s, None));
            assert!(!app.share.completed(Some("A")));
            assert_eq!(app.share.global_notice(NavPage::Interconnect), Some(s));
            assert_eq!(app.share.global_notice(NavPage::MiShare), None);
        }
        app.transfer = Some(incoming.clone());
        assert!(app.finish_share(&incoming, "已完成", None));
        assert_eq!(app.share.global_notice(NavPage::Interconnect), None);
        assert!(app.share.completed(Some("A")));
        app.transfer = Some(offer.clone());
        let mut stale = offer.clone();
        stale.id = "previous".into();
        assert!(!app.finish_share(&stale, "已完成", None));
        let mut wrong_device = offer.clone();
        wrong_device.device = "B".into();
        assert!(!app.finish_share(&wrong_device, "已完成", None));
        assert!(app.finish_share(&offer, "已完成", None));
        assert!(!app.finish_share(&offer, "已完成", None));
        assert_eq!(app.share.global_notice(NavPage::Interconnect), None);
        assert_eq!(app.share.global_notice(NavPage::Notes), None);
        assert!(app.share.completed(Some("A")));
        assert!(!app.share.completed(Some("B")));
        assert!(!app.share.completed(None));
        assert!(app.expire_share_feedback(Instant::now() + Duration::from_secs(6)));
        assert!(!app.share.completed(Some("A")));
    }
    #[test]
    fn mixed_invalid_batch_cannot_partially_send() {
        let mut app = state();
        app.discovery.peers.push(peer("first"));
        let mut files = batch();
        files.push(StagedOutgoingFile::from_metadata(
            "folder".into(),
            true,
            None,
        ));
        assert!(app.prepare_send(app.drop_target(), files).is_none());
        assert!(app.share.result.is_some() && !app.share.submitting);
        assert!(!app.show_devices && app.staged_files.is_empty());
    }
}
