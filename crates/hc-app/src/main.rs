//! HyperConnect-RS formal GPUI Windows desktop client.
//!
mod assistant;
mod clipboard_panel;
mod cloud_notes;
mod components;
mod controls;
mod desktop;
mod devices;
mod find_device;
mod gallery;
mod icons;
mod mishare;
mod note_widgets;
mod offline_map;
mod online_map;
mod pages;
mod panels;
mod phone_art;
mod platform_win;
mod scrollbar;
mod settings;
mod shell;
mod state;
mod text_input;
mod theme;
#[cfg(feature = "local-check")]
mod ui_check;
use components::toast;

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use gpui::{
    App, Bounds, BoxShadow, Context, Entity, ExternalPaths, Focusable, FontWeight, Render,
    SharedString, Window, WindowBounds, WindowControlArea, WindowOptions, div, point, prelude::*,
    px, rgb, rgba, size,
};
use gpui_platform::application;
use hc_runtime::{AppCommand, AppEvent, Backend};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::Instant;

use controls::*;
use icons::*;
use note_widgets::*;
use platform_win::{
    SingleInstanceGuard, SystemTray, TrayCommand, open_external_uri, pick_folder_dialog,
};
use scrollbar::{AppScrollPanes, scroll_area};
use state::*;
use text_input::{AppTextInput, register_input_keybindings};
use theme::{BUTTON, DIALOG_RADIUS, LG, MD, NAV_ICON, SM, TOOL_ICON, ThemeMode, ThemePalette, XS};
const SINGLE_INSTANCE_MUTEX: &str = "Local\\HyperConnectRS.SingleInstance.v1";

#[derive(Debug, Default)]
struct AppCli {
    bench_idle_secs: Option<u64>,
    no_tray: bool,
    background: bool,
    login: bool,
    #[cfg(feature = "local-check")]
    check: bool,
}

fn parse_cli() -> Result<AppCli, String> {
    let mut cfg = AppCli::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bench-idle-secs" => {
                let v = args.next().ok_or("missing seconds for --bench-idle-secs")?;
                cfg.bench_idle_secs = Some(
                    v.parse::<u64>()
                        .map_err(|_| format!("invalid seconds `{v}`"))?
                        .clamp(1, 300),
                );
            }
            #[cfg(feature = "local-check")]
            "--check-notes" => {
                cfg.bench_idle_secs = Some(10);
                cfg.check = true;
            }
            "--login" => cfg.login = true,
            "--no-tray" => cfg.no_tray = true,
            "--background" => cfg.background = true,
            "--help" | "-h" => {
                return Err("usage: hc-app [--bench-idle-secs N] [--no-tray] [--background] [--login]".into());
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    #[cfg(feature = "local-check")]
    if cfg.check {
        if cfg.login {
            return Err("本地回归测试不得与真实扫码同时启动".into());
        }
        cfg.bench_idle_secs = Some(if settings_check() { 8 } else { 28 });
    }
    Ok(cfg)
}

#[cfg(feature = "local-check")]
fn settings_check() -> bool {
    std::env::var_os("HC_RS_CHECK_SETTINGS").is_some()
}

fn default_download_dir() -> PathBuf {
    // Respect the user's redirected Windows Downloads known folder.
    dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("Downloads"))
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(windows)]
fn set_window_visibility(window: &Window, show: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(h) = handle.as_raw()
    {
        let hwnd = h.hwnd.get() as *mut core::ffi::c_void;
        // SAFETY: valid HWND belonging to this GPUI window on the UI thread.
        unsafe {
            if show {
                ShowWindow(hwnd, SW_SHOW);
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            } else {
                ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

#[cfg(not(windows))]
fn set_window_visibility(_window: &Window, _show: bool) {}

fn has_misans_font(cx: &App) -> bool {
    cx.text_system()
        .all_font_names()
        .iter()
        .any(|n| n.to_ascii_lowercase().starts_with("misans"))
}

/// Loads the official public Xiaomi MiSans VF font from local `assets/fonts/MiSansVF.ttf`
/// via GPUI DirectWrite `add_fonts` when MiSans is not installed in Windows system fonts.
fn load_local_misans_font(cx: &App) {
    if has_misans_font(cx) {
        return;
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("assets").join("fonts"));
        if let Some(root) = exe_dir.parent().and_then(|p| p.parent()) {
            dirs.push(root.join("assets").join("fonts"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("assets").join("fonts"));
    }
    dirs.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts"));

    for dir in dirs {
        let vf = dir.join("MiSansVF.ttf");
        if let Ok(bytes) = std::fs::read(&vf)
            && cx
                .text_system()
                .add_fonts(vec![std::borrow::Cow::Owned(bytes)])
                .is_ok()
            && has_misans_font(cx)
        {
            return;
        }
    }
}

fn resolve_preferred_font(cx: &App) -> SharedString {
    load_local_misans_font(cx);
    let names = cx.text_system().all_font_names();
    for preferred in ["MiSans", "MiSans VF", "MiSans Regular"] {
        if let Some(hit) = names.iter().find(|n| n.eq_ignore_ascii_case(preferred)) {
            return hit.clone().into();
        }
    }
    if let Some(hit) = names
        .iter()
        .find(|n| n.to_ascii_lowercase().starts_with("misans"))
    {
        return hit.clone().into();
    }
    if let Some(hit) = names
        .iter()
        .find(|n| n.eq_ignore_ascii_case("Microsoft YaHei UI"))
    {
        return hit.clone().into();
    }
    ".SystemUIFont".into()
}

struct HyperConnectApp {
    keyboard: Keyboard,
    panels: panels::Panels,
    assistant: assistant::Assistant,
    state: AppDomainState,
    backend: Backend,
    dirty: Option<Instant>,
    saving: bool,
    save_failed: bool,
    toast: toast::Toast,
    checking_update: bool,
    tray_rx: Option<mpsc::Receiver<TrayCommand>>,
    _tray: Option<SystemTray>,
    clipboard_panel: clipboard_panel::Controller,
    alias_input: Entity<AppTextInput>,
    account_card: shell::AccountCard,
    device_view: devices::View,
    local_pc_name: String,
    font_family: SharedString,
    scrolls: AppScrollPanes,
    gallery: gallery::GalleryView,
    cloud_notes: cloud_notes::CloudNotes,
    restoring_cloud_login: bool,
    restore_retry_at: Option<Instant>,
    find_map: find_device::MapState,
    online_map: online_map::Layer,
    find_devices: Option<hc_runtime::FindUpdate>,
    desktop: desktop::Desktop,
    mirror_auto_hide: std::rc::Rc<std::cell::Cell<bool>>,
    phone_art: phone_art::PhoneArt,
    quitting: bool,
}
impl HyperConnectApp {
    fn new(
        cx: &mut Context<Self>,
        tray_rx: Option<mpsc::Receiver<TrayCommand>>,
        tray: Option<SystemTray>,
        backend: Backend,
        data: hc_storage::ClientProfile,
    ) -> Self {
        let state = AppDomainState::new(
            data,
            default_download_dir(),
            platform_win::startup_enabled(),
        );
        let _ = backend.send(AppCommand::ReceiveDirectory(state.download_dir.clone()));
        let p = ThemePalette::for_mode(state.theme);
        let font_family = resolve_preferred_font(cx);
        let alias_input = cx.new(|cx| AppTextInput::new(cx, "设备备注", p));
        let mut app = Self {
            keyboard: Keyboard::new(cx),
            panels: Default::default(),
            assistant: assistant::Assistant::new(p, cx),
            mirror_auto_hide: std::rc::Rc::new(std::cell::Cell::new(
                state.auto_hide_mirror_controls,
            )),
            state,
            backend,
            tray_rx,
            _tray: tray,
            clipboard_panel: Default::default(),
            alias_input,
            account_card: Default::default(),
            device_view: Default::default(),
            local_pc_name: hc_runtime::computer_name(),
            font_family,
            scrolls: Default::default(),
            gallery: Default::default(),
            cloud_notes: cloud_notes::CloudNotes::new(p, cx),
            restoring_cloud_login: false,
            restore_retry_at: None,
            find_map: Default::default(),
            online_map: Default::default(),
            find_devices: None,
            desktop: Default::default(),
            phone_art: Default::default(),
            quitting: false,
            dirty: None,
            saving: false,
            save_failed: false,
            toast: Default::default(),
            checking_update: false,
        };
        app.subscribe_note_images(cx);
        for input in [
            &app.cloud_notes.search,
            &app.cloud_notes.title,
            &app.cloud_notes.body,
        ] {
            cx.observe(input, |_, _, cx| cx.notify()).detach();
        }
        app
    }
    fn flush(&mut self, wait: bool) -> bool {
        if self.state.update_prefs() {
            self.dirty = Some(Instant::now());
        }
        if self.dirty.is_some() || self.save_failed || (wait && self.saving) {
            self.save_failed = self.backend.save(&self.state.data, wait).is_err();
            self.saving = !wait && !self.save_failed;
            self.toast.save_result(!self.save_failed);
            self.dirty = None;
        }
        !self.save_failed
    }
    fn commit(&mut self, cx: &mut Context<Self>) {
        self.dirty = Some(Instant::now());
        self.flush(false);
        cx.notify()
    }
    fn command(&mut self, c: AppCommand, cx: &mut Context<Self>) {
        self.try_command(c, cx);
    }
    fn try_command(&mut self, c: AppCommand, cx: &mut Context<Self>) -> bool {
        let sent = self.backend.send(c);
        if !sent {
            self.toast.show("后台繁忙，请稍后重试");
        }
        cx.notify();
        sent
    }
    fn shutdown_background(&mut self, cx: &mut Context<Self>) -> bool {
        if self.defer_cloud_exit(cx) {
            return false;
        }
        if !self.flush(true) {
            return false;
        }
        self.quitting = true;
        self.backend.stop();
        self._tray.take();
        true
    }
    fn poll_background(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mut changed = self.poll_desktop(window);
        if self.restore_retry_at.is_some_and(|at| Instant::now() >= at) {
            self.restore_retry_at = None;
            if !self.state.qr_login_modal_open
                && !self.state.cancel_login_requested
                && matches!(
                    self.state.login,
                    hc_account::login::Status::Failed(hc_account::oidc::Failure::Network)
                )
            {
                if self.backend.send(AppCommand::RestoreCloudLogin) {
                    self.restoring_cloud_login = true;
                    self.state.login = hc_account::login::Status::Requesting;
                    changed = true;
                } else {
                    self.restore_retry_at = Some(Instant::now() + Duration::from_secs(2));
                }
            }
        }
        changed |= self.toast.expire(Instant::now());
        changed |= self.state.expire_share_feedback(Instant::now());
        changed |= self.poll_devices();
        if window.is_visible() {
            changed |= self.phone_art.poll(&self.backend, window);
        }
        if self.state.cancel_login_requested && self.backend.send(AppCommand::CancelLogin) {
            self.state.cancel_login_requested = false;
            changed = true;
        }
        if self.state.cancel_find_requested && self.backend.send(AppCommand::CancelFindLogin) {
            self.state.cancel_find_requested = false;
        }
        if self.state.login.signed_in()
            && let Some(snap) = self.backend.snapshot()
        {
            changed |= self.state.discovery.running != snap.running
                || self.state.discovery.peers != snap.peers
                || self.state.discovery.last_error != snap.last_error
                || self.state.discovery.iface_count != snap.iface_count;
            // mDNS announcements expire and reappear. Discovery is silent.
            self.state.discovery = snap;
        }
        while let Some(event) = self.backend.event() {
            changed = true;
            let msg = match event {
                AppEvent::Offer(o) => {
                    self.state.reset_share_selection();
                    self.state.pending = Some(o.clone());
                    if !window.is_visible()
                        || !window.is_window_active()
                        || self.state.page != NavPage::MiShare
                    {
                        if self.state.system_notification_enabled {
                            self.toast.transfer_request(o);
                            continue;
                        }
                        "收到文件请求，请前往小米互传确认。"
                    } else {
                        continue;
                    }
                }
                AppEvent::Started(o) => {
                    self.state.reset_share_selection();
                    if !o.incoming {
                        self.state.share.submitting = false;
                    }
                    self.state.pending = None;
                    self.state.transfer = Some(o);
                    self.state.progress = None;
                    continue;
                }
                AppEvent::Progress(v) => {
                    if self.state.transfer.as_ref().is_some_and(|o| o.id == v.id) {
                        self.state.progress = Some(v)
                    }
                    continue;
                }
                AppEvent::SendFailed(device, reason) => {
                    self.state.share.submitting = false;
                    self.state.share.fail(Some(device), reason);
                    continue;
                }
                AppEvent::Finished(o, status, received) => {
                    let directory = received.as_ref().map(|files| files.directory.clone());
                    if !self.state.finish_share(&o, status, directory.clone()) {
                        continue;
                    }
                    // finish_share accepts only a matching, started job once.
                    if o.incoming
                        && status == "已完成"
                        && self.state.system_notification_enabled
                        && let Some(files) = received
                    {
                        self.toast.received(o.clone(), files);
                    }
                    let history = &mut self.state.data.history;
                    history.insert(
                        0,
                        hc_storage::HistoryEntry {
                            task: o.id,
                            summary: format!(
                                "{} · {} 项 · {}",
                                o.peer,
                                o.count,
                                format_bytes(o.bytes)
                            ),
                            status: status.into(),
                            time: platform_win::local_timestamp_pair().0,
                            directory,
                        },
                    );
                    history.truncate(200);
                    self.commit(cx);
                    let Some(notice) = self.state.share.global_notice(self.state.page) else {
                        continue;
                    };
                    notice
                }

                AppEvent::DecoderStatus(msg) => {
                    self.toast.show(msg);
                    continue;
                }
                AppEvent::Unavailable(t) => t,
                AppEvent::FindAuth(status) => {
                    if !self.state.login.signed_in() {
                        continue;
                    }
                    let status = status.at(Instant::now());
                    if status.signed_in() {
                        if self.state.find_login {
                            self.state.qr_login_modal_open = false;
                            self.state.find_login = false;
                        }
                    } else {
                        self.find_devices = None;
                        self.find_map.reset_selection();
                    }
                    let renew = self.state.renew_qr_on(true, &status);
                    if !renew
                        && self.state.find_login
                        && let hc_account::login::Status::Failed(error) = &status
                    {
                        self.toast.show(error.to_string());
                    }
                    self.state.find_auth = status;
                    if renew {
                        self.begin_login(AppCommand::BeginFindLogin, cx);
                    }
                    continue;
                }
                AppEvent::Find(view) => {
                    if !self.state.login.signed_in() || !self.state.find_auth.signed_in() {
                        continue;
                    }
                    if let Some(message) = view.0.status {
                        self.toast.show(message);
                    }
                    self.find_map.reconcile(
                        self.find_devices
                            .as_ref()
                            .map(|previous| previous.0.as_ref()),
                        &view.0,
                    );
                    self.find_devices = Some(view);
                    continue;
                }
                AppEvent::Gallery(state) => {
                    // Results from a cancelled session may already be in the UI queue.
                    if !self.state.login.signed_in() {
                        continue;
                    }
                    if let hc_runtime::GalleryState::Notes(notes) = state {
                        if self.handle_note_image(&notes, window, cx) {
                            continue;
                        }
                        if let Some(message) = self.cloud_notes.update(notes, cx) {
                            self.toast.show(message);
                        }
                        if self.state.page == NavPage::Notes {
                            self.enter_notes_page(window, cx);
                        }
                        continue;
                    }
                    if matches!(&state, hc_runtime::GalleryState::Page(p) if !p.append) {
                        self.scrolls
                            .gallery
                            .handle
                            .set_offset(point(px(0.), px(0.)));
                    }
                    let notice = self.gallery.update(state, window, cx);
                    if let Some(notice) = notice {
                        self.toast.show(notice);
                    }
                    if self.state.page == NavPage::Notes {
                        self.enter_notes_page(window, cx);
                    }
                    continue;
                }
                AppEvent::Profile(session, card) => {
                    if self.state.login == session && session.signed_in() {
                        self.account_card.update(card, window);
                    }
                    continue;
                }
                AppEvent::Login(status) => {
                    use hc_account::login::Status;
                    let status = status.at(Instant::now());
                    // Closing the dialog locally wins over any already queued callback.
                    if matches!(self.state.login, Status::SignedOut | Status::Cancelling)
                        && !matches!(status, Status::SignedOut)
                    {
                        continue;
                    }
                    if matches!(
                        status,
                        Status::Requesting | Status::Failed(_) | Status::SignedOut
                    ) {
                        if matches!(
                            status,
                            Status::Failed(hc_account::oidc::Failure::SessionExpired)
                        ) {
                            self.state.pending = None;
                        }
                        self.clear_cloud_views(window, cx);
                    }
                    if status.signed_in() && !self.state.login.signed_in() {
                        self.state.find_auth = Status::Requesting;
                        // Leave the underlying page (or already open settings) in place.
                        self.state.qr_login_modal_open = false;
                    }
                    let scan_after_restore = self.restoring_cloud_login
                        && self.state.qr_login_modal_open
                        && !status.pending()
                        && !status.signed_in();
                    // Windows may launch us before the adapter has a route. A rejected
                    // session, explicit sign-out or interactive login ends silent retries.
                    self.restore_retry_at = (self.restoring_cloud_login
                        && !scan_after_restore
                        && matches!(status, Status::Failed(hc_account::oidc::Failure::Network)))
                    .then(|| Instant::now() + Duration::from_secs(30));
                    if !status.pending() {
                        self.restoring_cloud_login = false;
                    }
                    let renew = self.state.renew_qr_on(false, &status);
                    if !renew
                        && !scan_after_restore
                        && self.state.qr_login_modal_open
                        && let Status::Failed(error) = &status
                    {
                        self.toast.show(error.to_string());
                    }
                    self.state.login = status;
                    if scan_after_restore || renew {
                        self.begin_login(AppCommand::BeginCloudLogin, cx);
                    }
                    continue;
                }
                AppEvent::MirrorRequested(device, received) => {
                    self.accept_phone_projection(&device, received, window, cx);
                    continue;
                }
                AppEvent::Recent(device, dock) => {
                    self.accept_recent(&device, dock, window);
                    continue;
                }
                AppEvent::Lan(id, status) => {
                    if self.state.login.signed_in() {
                        self.state.lan = Some((id, status));
                        self.poll_desktop(window);
                    }
                    continue;
                }
                AppEvent::PcIdentity(status) => {
                    if self.state.login.signed_in() {
                        self.update_pc_status(status, window, cx);
                    }
                    continue;
                }
                AppEvent::ProviderStatus(message) => {
                    self.state.checking_provider = false;
                    if self.state.auth_modal_open
                        && self.state.settings_tab == SettingsTab::MyAccount
                    {
                        self.toast.show(message);
                    }
                    continue;
                }
                AppEvent::SignedOut => {
                    self.state.interconnect_carousel_index = 0;
                    self.backend.set_clipboard_profile(None);
                    if self.state.data.prefs.clipboard_profile.take().is_some() {
                        self.commit(cx);
                    }
                    self.state.login = Default::default();
                    self.state.pending = None;
                    self.clear_cloud_views(window, cx);
                    continue;
                }
            };
            // A background transfer or network event must not insert a row
            // into the settings panel while the user is operating a switch.
            self.toast.show(msg);
        }
        changed |= self.poll_gallery(window, cx);
        if let Some(ok) = self.backend.saved() {
            self.save_failed = !ok;
            self.toast.save_result(ok);
            self.saving = false;
            changed = true;
        }
        if self.state.update_prefs() {
            self.dirty = Some(Instant::now());
        }
        if self
            .dirty
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.flush(false);
            changed = true;
        }
        self.poll_note_images(cx);
        self.poll_cloud_save(window, cx);
        self.poll_clipboard_panel(cx);
        self.poll_transfer_toasts(window, cx);
        while let Some(cmd) = self.tray_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match cmd {
                TrayCommand::ShowMainWindow => set_window_visibility(window, true),
                TrayCommand::ResumeNetwork => {
                    if self.restore_retry_at.is_some() {
                        self.restore_retry_at = Some(Instant::now());
                    }
                    self.backend.send(AppCommand::ResumeNetwork);
                }
                TrayCommand::ClipboardHistory => self.toggle_clipboard_panel(cx),
                TrayCommand::QuitApp => {
                    if self.shutdown_background(cx) {
                        cx.quit();
                        return false;
                    }
                    set_window_visibility(window, true);
                    changed = true;
                }
            }
        }
        if changed {
            cx.notify();
        }
        true
    }
    fn clear_cloud_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toast.cancel();
        self.toast.clear();
        self.toast.clear_transfers(cx);
        self.account_card.clear(window);
        self.state.discovery = Default::default();
        self.close_devices();
        self.state.target = None;
        self.alias_input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        self.desktop.reset(window);
        self.state.reset_share_selection();
        if self.state.find_login {
            self.state.qr_login_modal_open = false;
        }
        self.state.find_login = false;
        self.state.find_auth = Default::default();
        self.state.pc_identity = Default::default();
        self.state.lan = None;
        self.state.share.submitting = false;
        if self
            .state
            .transfer
            .as_ref()
            .is_some_and(|t| t.id.starts_with("lan-"))
        {
            self.state.transfer = None;
            self.state.progress = None;
        }
        if self
            .state
            .pending
            .as_ref()
            .is_some_and(|t| t.id.starts_with("lan-"))
        {
            self.state.pending = None;
        }
        self.state.cancel_find_requested = false;
        self.state.gallery_scope = GalleryScope::Photos;
        self.state.gallery_scope_menu_open = false;
        self.state.gallery_more_open = false;
        self.gallery
            .update(hc_runtime::GalleryState::SignedOut, window, cx);
        self.cloud_notes.clear(cx);
        self.assistant.clear(cx);
        self.online_map.clear(window);
        self.phone_art.clear(window);
        self.find_map = Default::default();
        self.find_devices = None;
    }
    fn open_qr_login_dialog(&mut self, cx: &mut Context<Self>) {
        if self.state.login.signed_in() {
            self.open_account_dialog(SettingsTab::MyAccount, false, cx);
        } else if self.restoring_cloud_login {
            // If the startup restore fails, honour the click without starting a second login.
            self.state.qr_login_modal_open = true;
        } else if !self.state.login.pending() {
            self.begin_login(AppCommand::BeginCloudLogin, cx);
        }
        cx.notify();
    }
    fn begin_login(&mut self, command: AppCommand, cx: &mut Context<Self>) {
        use hc_account::login::Status;
        let find = matches!(command, AppCommand::BeginFindLogin) && self.state.login.signed_in();
        if self.state.login.pending() || (self.state.login.signed_in() && !find) {
            return;
        }
        if find {
            if self.state.find_auth.pending()
                || self.state.find_auth.signed_in()
                || self.state.cancel_find_requested
            {
                return;
            }
            if self.backend.send(AppCommand::BeginFindLogin) {
                self.state.find_auth = Status::Requesting;
                self.state.find_login = true;
                self.state.qr_login_modal_open = true;
            } else {
                self.toast.show("后台繁忙，请稍后重试。");
            }
            cx.notify();
            return;
        }
        let command = if matches!(command, AppCommand::BeginFindLogin) {
            AppCommand::BeginCloudLogin
        } else {
            command
        };
        if !self.state.cancel_login_requested && self.backend.send(command) {
            self.state.qr_login_modal_open = true;
            self.state.find_login = false;
            self.state.login = Status::Requesting;
        } else {
            self.toast.show("后台繁忙，请稍后重试。");
        }
        cx.notify();
    }
    fn cancel_pending_login(&mut self, cx: &mut Context<Self>) {
        self.state.qr_login_modal_open = false;
        if self.state.find_login {
            self.state.find_login = false;
            if self.state.find_auth.pending() {
                self.state.cancel_find_requested = !self.backend.send(AppCommand::CancelFindLogin);
                self.state.find_auth = hc_account::login::Status::Cancelling;
            }
            cx.notify();
            return;
        }
        if self.state.login.pending()
            && !matches!(self.state.login, hc_account::login::Status::Cancelling)
        {
            self.state.cancel_login_requested = !self.backend.send(AppCommand::CancelLogin);
            self.state.login = hc_account::login::Status::Cancelling;
            cx.notify();
        }
    }
    fn open_account_dialog(&mut self, tab: SettingsTab, _expanded: bool, cx: &mut Context<Self>) {
        self.scrolls
            .settings_body
            .handle
            .set_offset(point(px(0.), px(0.)));
        self.state.settings_tab = tab;
        self.state.mobile_nav_overlay = false;
        self.state.auth_modal_open = true;
        cx.notify();
    }

    fn pick_folder_async(&mut self, is_cloud: bool, cx: &mut Context<Self>) {
        let title = if is_cloud {
            "选择云相册下载目录"
        } else {
            "选择小米互传接收文件夹"
        };
        cx.spawn(async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { pick_folder_dialog(title) })
                .await;
            if let Some(path) = picked {
                let _ = this.update(cx, |this, cx| {
                    if is_cloud {
                        this.state.data.prefs.gallery_download = Some(path);
                        this.commit(cx);
                    } else {
                        if !this
                            .backend
                            .send(AppCommand::ReceiveDirectory(path.clone()))
                        {
                            this.toast.show("暂时无法更换接收目录，请重试。");
                            cx.notify();
                            return;
                        }
                        this.state.download_dir = path;
                        this.commit(cx);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn open_external_uri_async(&mut self, uri: &'static str, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move { open_external_uri(uri) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !ok {
                    this.toast.show("无法打开系统设置");
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_external_drop(
        &mut self,
        paths: &ExternalPaths,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stage_for(self.state.drop_target(), paths.paths().to_vec(), cx)
    }
}
impl Render for HyperConnectApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ThemePalette::for_mode(self.state.theme);
        let vp = window.viewport_size();
        let vw: f32 = vp.width.into();
        let vh: f32 = vp.height.into();
        let layout = self.state.responsive_layout(vw, vh);
        let (dock, drawer, assistant) = self.panels.frame(
            !layout.nav_collapsed,
            layout.show_nav_overlay,
            self.state.assistant_open,
            window,
        );
        let layout = self
            .state
            .layout_for_nav(vw, vh, layout.nav_collapsed, 200. * dock);
        self.desktop.prepare_icons(layout.compact_main, window);
        self.present_gallery_video(window, cx);
        if self.state.page != NavPage::FindDevice {
            self.find_map.hide();
            self.online_map.clear(window);
        }
        if !layout.nav_collapsed && self.state.mobile_nav_overlay {
            self.state.mobile_nav_overlay = false;
        }

        if !layout.compact_main {
            self.state.gallery_more_open = false;
        }
        let media_info = self.state.page == NavPage::Gallery
            && self.state.login.signed_in()
            && self.gallery.show_details();
        self.keyboard.sync(
            &self.state,
            layout,
            self.toast.confirming(),
            media_info,
            window,
            cx,
        );
        self.keyboard
            .root()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(p.canvas_bg))
            .text_color(rgb(p.text_primary))
            .font_family(self.font_family.clone())
            .on_key_down(cx.listener(Self::handle_key))
            .child(self.render_titlebar(p, layout, window.is_maximized(), cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .overflow_hidden()
                    .flex()
                    .flex_row()
                    .children((layout.nav_width > 0.).then(|| {
                        div()
                            .w(px(layout.nav_width))
                            .h_full()
                            .flex_shrink_0()
                            .overflow_hidden()
                            .flex()
                            .justify_end()
                            .child(self.render_sidebar(p, window.scale_factor(), cx))
                    }))
                    .child(
                        div().flex_1().min_w_0().h_full().overflow_hidden().child(
                            match self.state.page {
                                page
                                @ (NavPage::Gallery | NavPage::Notes | NavPage::FindDevice)
                                    if !self.state.login.signed_in() =>
                                {
                                    self.render_cloud_login(page, p, cx).into_any_element()
                                }
                                NavPage::Interconnect => {
                                    self.render_interconnect(p, layout, cx).into_any_element()
                                }
                                NavPage::MiShare => {
                                    self.render_mishare(p, layout, cx).into_any_element()
                                }
                                NavPage::Gallery => self
                                    .render_gallery(p, layout, window, cx)
                                    .into_any_element(),
                                NavPage::Notes => {
                                    self.render_cloud_notes(p, layout, cx).into_any_element()
                                }
                                NavPage::FindDevice => self
                                    .render_find_device(p, layout, window, cx)
                                    .into_any_element(),
                            },
                        ),
                    )
                    .when(self.state.assistant_open || assistant > 0., |root| {
                        root.child(self.assistant_drawer(p, window.scale_factor(), assistant, cx))
                    })
                    .when(!self.state.assistant_open && assistant == 0., |root| {
                        root.child(self.assistant_toggle(p, window.scale_factor(), cx))
                    })
                    // Compact-viewport elevated left navigation overlay drawer
                    .children((layout.show_nav_overlay || drawer > 0.).then(|| {
                        self.keyboard
                            .overlay(Layer::Drawer, "mobile-nav-scrim")
                            .absolute()
                            .inset_0()
                            .bg(rgba((0x38 as f32 * drawer).round() as u32))
                            .flex()
                            .flex_row()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.mobile_nav_overlay = false;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .id("mobile-nav-drawer")
                                    .absolute()
                                    .left(px(-200. * (1. - drawer)))
                                    .w(px(200.))
                                    .h_full()
                                    .shadow(vec![BoxShadow {
                                        color: rgba(0x00000038).into(),
                                        offset: point(px(6.), px(0.)),
                                        blur_radius: px(24.),
                                        spread_radius: px(0.),
                                        inset: false,
                                    }])
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(self.render_sidebar(p, window.scale_factor(), cx)),
                            )
                    })),
            )
            .children(
                (self.state.show_devices && self.state.page == NavPage::Interconnect)
                    .then(|| self.device_dialog(p, layout, cx)),
            )
            .children(media_info.then(|| self.render_media_details(p, layout, cx)))
            .children(
                self.state
                    .auth_modal_open
                    .then(|| self.render_account_dialog(p, layout, cx)),
            )
            .children(
                self.state
                    .qr_login_modal_open
                    .then(|| self.render_qr_login_dialog(p, layout, cx)),
            )
            .children(self.render_toast(vw, cx))
            .children(self.render_confirmation(p, vw, cx))
            .children(self.keyboard.end_marker())
            .into_any_element()
    }
}

fn main() -> anyhow::Result<()> {
    let cli = match parse_cli() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };

    // The isolated notebook regression uses a temporary profile, no real
    // account, no tray and no discovery. Keep the running client's lock intact.
    let mutex = SINGLE_INSTANCE_MUTEX;
    #[cfg(feature = "local-check")]
    let mutex = if cli.check {
        "Local\\HyperConnectRS.NotebookCheck.v1"
    } else {
        mutex
    };
    let _instance_guard = SingleInstanceGuard::acquire(mutex);
    if _instance_guard.already_running() {
        #[cfg(windows)]
        if !cli.background && cli.bench_idle_secs.is_none() {
            platform_win::show_running();
        }
        eprintln!("HyperConnect-RS 已有实例在运行。");
        return Ok(());
    }

    let (tray_rx, tray) = if !cli.no_tray && cli.bench_idle_secs.is_none() {
        let (tx, rx) = mpsc::channel();
        let tray = SystemTray::spawn("HyperConnect-RS", tx);
        (Some(rx), tray)
    } else {
        (None, None)
    };

    // Bench profiles never load or change user notes.
    let bench = cli
        .bench_idle_secs
        .map(|_| tempfile::tempdir())
        .transpose()?;
    let root = match &bench {
        Some(d) => d.path().to_owned(),
        None => hc_storage::data_dir()?,
    };
    #[cfg(feature = "local-check")]
    let validate = cli.check;
    #[cfg(feature = "local-check")]
    let discover = !validate;
    #[cfg(not(feature = "local-check"))]
    let discover = true;
    let (backend, data) = if bench.is_some() && cli.login {
        let account_profile = hc_storage::data_dir()?;
        Backend::start_with_account_profile(&root, discover, &account_profile)?
    } else {
        Backend::start(&root, discover)?
    };
    application()
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx: &mut App| {
            register_input_keybindings(cx);
            let bounds = Bounds::centered(None, size(px(1300.), px(700.)), cx);
            let background = cli.background && tray.is_some() && !cli.login;
            let opening = cx.open_window(
                WindowOptions {
                    show: !background,
                    focus: !background,
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(WINDOW_MIN_WIDTH_PX), px(WINDOW_MIN_HEIGHT_PX))),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("HyperConnect-RS".into()),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    let view =
                        cx.new(|cx| HyperConnectApp::new(cx, tray_rx, tray, backend, data));
                    if cli.login {
                        view.update(cx, |this,cx| {
                            if std::env::var_os("HC_RS_CLOUD_QR").as_deref()
                                == Some(std::ffi::OsStr::new("micloud"))
                            {
                                this.state.page = NavPage::Gallery;
                                this.open_gallery_login(cx);
                            } else if std::env::var_os("HC_RS_CLOUD_QR").as_deref()
                                == Some(std::ffi::OsStr::new("i.mi.com"))
                            {
                                this.state.page = NavPage::FindDevice;
                                this.begin_login(AppCommand::BeginFindLogin,cx);
                            } else {
                                this.open_account_dialog(SettingsTab::MyAccount,false,cx);
                                this.open_qr_login_dialog(cx);
                            }
                        });
                    } else if cli.bench_idle_secs.is_none() {
                        view.update(cx, |this, cx| {
                            if this.backend.send(AppCommand::RestoreCloudLogin) {
                                this.restoring_cloud_login = true;
                                this.state.login = hc_account::login::Status::Requesting;
                                cx.notify();
                            }
                        });
                    }
                    let has_tray = view.read(cx)._tray.is_some();
                    let close_view = view.clone();
                    window.on_window_should_close(cx, move |window, cx| {
                        let (quitting, hide) = close_view.read_with(cx, |this, _| {
                            (this.quitting, this.state.minimize_to_tray && has_tray)
                        });
                        if quitting || !hide {
                            if !close_view.update(cx, |this, cx| {
                                let ok = this.shutdown_background(cx);
                                cx.notify();
                                ok
                            }) {
                                return false;
                            }
                            cx.quit();
                            true
                        } else {
                            if !close_view.update(cx, |this, cx| {
                                this.cancel_pending_login(cx);
                                this.request_cloud_save(false, cx);
                                let ok = this.flush(true);
                                cx.notify();
                                ok
                            }) {
                                return false;
                            }
                            set_window_visibility(window, false);
                            false
                        }
                    });

                    let poll_win = gpui::Window::window_handle(window);
                    let poll_view = view.clone();
                    cx.spawn(async move |cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(100))
                                .await;
                            let keep_going = poll_win
                                .update(cx, |_, window, cx| {
                                    poll_view
                                        .update(cx, |this, cx| this.poll_background(window, cx))
                                })
                                .unwrap_or(false);
                            if !keep_going {
                                break;
                            }
                        }
                    })
                    .detach();

                    #[cfg(feature="local-check")]
                    if cli.check{
                        let test_view=view.clone();
                        let handle=gpui::Window::window_handle(window);
                        cx.spawn(async move|cx|{
                            for stage in (if settings_check() {29} else {0})..32 {
                                let delay = match stage {22 => 2600, 2 | 19.. => 1000, _ => 330};
                                cx.background_executor().timer(Duration::from_millis(delay)).await;
                                handle.update(cx,|_,window,cx|{
                                    // Exercise the platform drag path without dropping or sending a file.
                                    if stage == 23 {
                                        let view = window.viewport_size();
                                        let layout = test_view.read(cx).state.responsive_layout(view.width.into(),view.height.into());
                                        let sidebar = layout.nav_width;
                                        let position = gpui::point((view.width + px(sidebar)) * 0.5,view.height * 0.56);
                                        window.dispatch_event(gpui::PlatformInput::FileDrop(gpui::FileDropEvent::Entered {
                                            position, paths: gpui::ExternalPaths(Default::default())
                                        }),cx);
                                    } else if stage == 24 {
                                        window.dispatch_event(gpui::PlatformInput::FileDrop(gpui::FileDropEvent::Exited),cx);
                                    }
                                    test_view.update(cx,|this,cx|this.exercise_ui(stage,window,cx))
                                }).unwrap();
                            }
                        }).detach();
                    }
                    if let Some(secs) = cli.bench_idle_secs {
                        let win_handle = gpui::Window::window_handle(window);
                        let bench_view = view.clone();
                        println!("hc_app_bench_ready mode=idle pid={}", std::process::id());
                        cx.spawn(async move |cx| {
                            cx.background_executor()
                                .timer(Duration::from_secs(secs))
                                .await;
                            let _ = win_handle.update(cx, |_, window, cx| {
                                println!("hc_app_bench_end mode=idle pid={}", std::process::id());
                                bench_view.update(cx, |this, cx| {
 if cli.login {
     let state=this.state.login.at(Instant::now());
     println!("login_check waiting={} signed_in={} failed={}",matches!(state,hc_account::login::Status::Waiting{..}),state.signed_in(),matches!(state,hc_account::login::Status::Failed(_)));
 }
 let d=&this.state.discovery;
 println!("discovery running={} interfaces={} response_count={} remote_count={} lyra_candidates={} receive_errors={} send_failures={} has_error={}",d.running,d.iface_count,d.responses,d.remote_responses,d.real_devices().len(),d.recoverable_recv_errors,d.send_failures,d.last_error.is_some());
 this.shutdown_background(cx)
});
                                window.remove_window();
                                cx.quit();
                            });
                        })
                        .detach();
                    }

                    view
                },
            );

            cx.spawn(async move |cx| {
                if let Err(err) = opening.await {
                    eprintln!("failed to open HyperConnect-RS window: {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });

    #[cfg(feature = "local-check")]
    if validate && !settings_check() {
        let db = hc_storage::Store::open(bench.as_ref().unwrap().path())?;
        let snapshot = db.load()?;
        assert!(snapshot.notes.is_empty());
        assert!(snapshot.profile.notebook.folders.is_empty());
        println!("isolated GPUI cloud notes check passed");
    }
    Ok(())
}
