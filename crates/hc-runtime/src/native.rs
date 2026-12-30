//! A single direct connection to a phone in the signed-in account.
//! The dispatcher owns the binding. Old sessions cannot publish UI events
//! or persist a decision after account change, logout or disconnect.
use super::{
    AppEvent, DiscoveryUiSnapshot,
    transfer::{FileKind, Offer, Progress},
};
use hc_account::personal::{
    Identity,
    cloud::interconnect::{self, PhoneBinding},
};
use mi_lan::{
    ConnectOptions, Session,
    discovery::DeviceEndpoint,
    features::mishare::{FileInfo, MiShare, TransferEvent, TransferTask},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LanState {
    Connecting,
    Connected,
    Offline,
    Failed,
}

impl LanState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connected => "互传已连接",
            Self::Connecting => "正在连接设备",
            Self::Offline => "设备已断开",
            Self::Failed => "无线连接失败，请检查设备互联与账号",
        }
    }
}

pub mod cast;
#[cfg(windows)]
mod miplay;
mod recent;
pub(super) mod recent_cache;
pub use recent::RecentDock;
#[cfg(windows)]
mod wifi;

#[cfg(windows)]
fn bound_adapter(
    local: std::net::Ipv4Addr,
    interfaces: &[hc_discovery::LocalInterface],
) -> Option<(hc_discovery::InterfaceKind, u32)> {
    if !hc_discovery::is_eligible_ipv4(local) {
        return None;
    }
    let mut matches = interfaces
        .iter()
        .filter(|nic| nic.ipv4_addrs.contains(&local));
    let nic = matches.next()?;
    let index = nic.id.strip_prefix("if")?.parse().ok()?;
    (matches.next().is_none() && index != 0).then_some((nic.kind, index))
}

#[cfg(windows)]
pub(super) async fn lan_options(
    local_ip: std::net::Ipv4Addr,
    name: &str,
    share: bool,
    timeout: Duration,
) -> ConnectOptions {
    use hc_discovery::InterfaceKind;
    let adapter = hc_discovery::enumerate_active_interfaces()
        .ok()
        .and_then(|interfaces| bound_adapter(local_ip, &interfaces));
    let ethernet = matches!(adapter, Some((InterfaceKind::Ethernet, _)));
    let radio = match adapter {
        Some((InterfaceKind::Wifi, index)) => wifi::verify(wifi::Check::Connected(index)).await,
        Some((InterfaceKind::Ethernet, _)) => wifi::verify(wifi::Check::All).await,
        _ => wifi::State::Unknown,
    };
    ConnectOptions {
        ethernet_ip: ethernet.then_some(local_ip),
        wifi_ip: (!ethernet && matches!(radio, wifi::State::Station(_))).then_some(local_ip),
        wifi_channel: match radio {
            wifi::State::Station(channel) => channel,
            _ => None,
        },
        device_name: name.to_owned(),
        wlan_off_confirmed: radio == wifi::State::Off,
        desktop_radios: mi_lan::session::DesktopRadios {
            wlan: radio.wlan(),
            bluetooth: None,
        },
        // A zero capability message was rejected with 36018 on Xiaomi 14.
        // Describe verified hardware separately from usable transport roles.
        wifi_capabilities: if share { wifi::detect().await } else { None },
        publish_notifications: false,
        prefer_p2p_upgrade: false,
        p2p_device_address: None,
        publish_mishare: share,
        timeout,
        ..Default::default()
    }
}

pub(super) enum Command {
    #[cfg(windows)]
    RefreshAudio,
    Recent(String),
    Cast(String, cast::Request),
    Send(Vec<PathBuf>),
    Cancel(String),
}
enum Update {
    Ui(AppEvent),
    Verified([u8; 32]),
    TransientFailure,
}

fn backoff(attempt: u8) -> Duration {
    Duration::from_secs((2u64 << attempt.min(4)).min(30))
}
type Feed = mpsc::Sender<Update>;
struct Link {
    id: String,
    local_ip: std::net::Ipv4Addr,
    peer: hc_core::PeerRecord,
    commands: mpsc::Sender<Command>,
    updates: mpsc::Receiver<Update>,
    stop: watch::Sender<bool>,
    waiting: bool,
    connected: bool,
    task: Option<Offer>,
}
impl Drop for Link {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

mod clipboard;
pub(super) type ClipboardPreference = watch::Receiver<Option<[u8; 16]>>;
pub(super) type ClipboardSync = (ClipboardPreference, crate::clipboard_history::History);

#[derive(Default)]
pub(super) struct Manager {
    clipboard: Option<ClipboardSync>,
    dir: PathBuf,
    binding: Option<PhoneBinding>,
    user: Option<Identity>,
    link: Option<Link>,
    reconnect: Option<Instant>,
    failures: u8,
    queued: std::collections::VecDeque<AppEvent>,
}
impl Manager {
    pub(super) fn new(clipboard: ClipboardSync) -> Self {
        Self {
            clipboard: Some(clipboard),
            ..Default::default()
        }
    }
    pub(super) fn interface_ip(&self) -> Option<std::net::Ipv4Addr> {
        self.link.as_ref().map(|link| link.local_ip)
    }
    pub(super) fn switch(
        &mut self,
        root: &Path,
        snap: &DiscoveryUiSnapshot,
        id: String,
    ) -> Result<(), &'static str> {
        if self.link.as_ref().is_some_and(|l| l.id != id) {
            if self.transfer_busy() {
                return Err("设备正忙");
            }
            if !snap.can_connect(&id) {
                return Err("设备未连接");
            }
            if let Some(event) = self.close() {
                self.queued.push_back(event);
            }
        }
        self.connect(root, snap, id, None)
    }
    pub(super) fn reset(&mut self) {
        *self = Self {
            dir: std::mem::take(&mut self.dir),
            clipboard: self.clipboard.take(),
            ..Default::default()
        };
    }
    pub(super) async fn shutdown(&mut self) {
        self.reset();
        #[cfg(windows)]
        miplay::wait_for_shutdown().await;
    }
    pub(super) fn renew(&mut self, user: &Identity) {
        // Keep the existing link's own authorization deadline. The next
        // connection still validates the peer and obtains a fresh LAN grant.
        if let Some(profile) = user.cloud_profile()
            && self.user.as_ref().and_then(Identity::cloud_profile) == Some(profile)
        {
            self.user = Some(user.clone());
        }
    }
    pub(super) fn activate(&mut self, root: &Path, user: Option<Identity>) {
        self.reset();
        self.binding = user
            .as_ref()
            .and_then(|user| PhoneBinding::load(root, user));
        self.user = user;
        self.reconnect = Some(Instant::now());
        if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
            report(if self.binding.is_some() {
                "paired"
            } else {
                "no_saved_peer"
            });
        }
    }
    // Restore from our local binding as soon as the account is verified. A
    // network check of this PC's registration may finish much later or fail.
    pub(super) fn cached_recent(root: &Path, user: &Identity) -> Option<AppEvent> {
        let binding = PhoneBinding::load(root, user)?;
        let key = recent_cache::scope(user, &binding)?;
        let dock = recent_cache::load(root, &key)?;
        cast::trace("recent_cache_restored");
        Some(AppEvent::Recent(
            binding.discovery_id(),
            Some(recent::RecentDock(dock, 0)),
        ))
    }
    pub(super) fn accepts_cached_peer(&self, id: &str) -> bool {
        self.user.is_none()
            || self
                .binding
                .as_ref()
                .is_some_and(|b| b.discovery_id() == id)
    }
    fn recent_identity(&self) -> Option<(String, [u8; 32])> {
        let binding = self.binding.as_ref()?;
        Some((
            binding.discovery_id(),
            recent_cache::scope(self.user.as_ref()?, binding)?,
        ))
    }
    pub(super) async fn cache_event(&self, root: &Path, event: &AppEvent) {
        if let AppEvent::Recent(id, Some(recent::RecentDock(dock, revision))) = event
            && *revision != 0
            && dock.entries.len() > 1
            && let Some((bound, key)) = self.recent_identity()
            && &bound == id
        {
            let path = root.to_owned();
            let view = dock.clone();
            if let Ok(Some(())) =
                tokio::task::spawn_blocking(move || recent_cache::save(&path, &key, &view)).await
            {
                cast::trace("recent_cache_saved");
            } else {
                cast::trace("recent_cache_save_failed");
            }
        }
    }
    pub(super) fn directory(&mut self, dir: PathBuf) -> Option<AppEvent> {
        if self.dir == dir {
            return None;
        }
        self.dir = dir;
        self.reconnect = Some(Instant::now());
        self.close()
    }
    pub(super) fn ready(&self) -> bool {
        self.active() || !self.queued.is_empty()
    }
    pub(super) fn cancel_waiting(&mut self) -> Option<AppEvent> {
        let link = self.link.as_ref()?;
        if link.task.as_ref().is_some_and(|t| !t.incoming) {
            self.answer(Command::Cancel(link.task.as_ref()?.id.clone()));
            return None;
        }
        if !link.waiting {
            return None;
        }
        let id = link.id.clone();
        self.close();
        Some(AppEvent::SendFailed(id, "已取消发送。"))
    }
    pub(super) fn active(&self) -> bool {
        self.link.is_some()
    }
    pub(super) fn transfer_busy(&self) -> bool {
        self.link
            .as_ref()
            .is_some_and(|l| l.task.is_some() || l.waiting)
    }
    pub(super) fn disconnect(&mut self, id: &str, root: &Path) -> Option<AppEvent> {
        if self.link.as_ref().is_some_and(|link| link.id != id) {
            return None;
        }
        self.binding = None;
        self.reconnect = None;
        recent_cache::clear(root);
        let removed = PhoneBinding::forget(root);
        if !removed {
            self.queued
                .push_back(AppEvent::Unavailable("无法清除自动连接记录。"));
        }
        self.close()
    }
    fn close(&mut self) -> Option<AppEvent> {
        let mut link = self.link.take()?;
        if link.task.is_some() || link.waiting {
            self.queued
                .push_back(AppEvent::Lan(link.id.clone(), LanState::Offline));
        }
        if let Some(task) = link.task.take() {
            if link.waiting {
                self.queued
                    .push_back(AppEvent::SendFailed(link.id.clone(), "设备已断开。"));
            }
            return Some(AppEvent::Finished(task, "传输中断", None));
        }
        if link.waiting {
            return Some(AppEvent::SendFailed(
                link.id.clone(),
                "设备连接中断，未能发送。",
            ));
        }
        Some(AppEvent::Lan(link.id.clone(), LanState::Offline))
    }
    pub(super) fn answer(&self, cmd: Command) -> bool {
        self.link
            .as_ref()
            .is_some_and(|link| link.commands.try_send(cmd).is_ok())
    }

    pub(super) fn resume_network(&mut self) {
        // Only shorten an existing transport retry. Do not re-enable retries
        // after an explicit disconnect or a rejected phone identity.
        if self.reconnect.is_some() && self.binding.is_some() {
            self.reconnect = Some(Instant::now());
            self.failures = 0;
        }
        #[cfg(windows)]
        if self.link.as_ref().is_some_and(|link| link.connected) {
            self.answer(Command::RefreshAudio);
        }
    }

    // Phones can stop advertising immediately after joining Networking.
    // Keep the authenticated peer addressable until the session closes.
    // Do not use a new announcement as the identity of a live link.
    pub(super) fn retain_connected(&mut self, snap: &mut DiscoveryUiSnapshot) {
        // New local interface inventory, not a disappearing peer beacon, is
        // what invalidates the bound socket. A new session must verify the
        // pinned phone again. Never replay an interrupted send on a new NIC.
        if self.link.as_ref().is_some_and(|link| {
            snap.no_network
                || (snap.running && snap.bindings.lost(&link.peer.interface_id, link.local_ip))
        }) {
            if let Some(event) = self.close() {
                self.queued.push_front(event);
            }
            self.reconnect = Some(Instant::now());
            return;
        }
        let Some(link) = self
            .link
            .as_ref()
            .filter(|l| l.connected && !l.updates.is_closed())
        else {
            return;
        };
        let mut verified = link.peer.clone();
        verified.state = hc_core::PeerCapabilityState::SessionConnected;
        if let Some(slot) = snap.peers.iter_mut().find(|p| p.internal_key == link.id) {
            *slot = verified;
        } else {
            snap.peers.push(verified);
        }
    }
    pub(super) fn retry_paired(&mut self, id: &str) {
        if !self.active()
            && self
                .binding
                .as_ref()
                .is_some_and(|b| b.discovery_id() == id)
        {
            self.failures = 0;
            self.reconnect = Some(Instant::now());
        }
    }
    pub(super) fn reconnect(&mut self, root: &Path, snap: &DiscoveryUiSnapshot) {
        if self.active() || self.reconnect.is_none_or(|at| Instant::now() < at) {
            return;
        }
        let Some(id) = self.binding.as_ref().map(PhoneBinding::discovery_id) else {
            return;
        };
        if snap.can_connect(&id) {
            let _ = self.connect(root, snap, id, None);
        }
    }

    pub(super) fn connect(
        &mut self,
        root: &Path,
        snap: &DiscoveryUiSnapshot,
        id: String,
        files: Option<Vec<PathBuf>>,
    ) -> Result<(), &'static str> {
        let Some(user) = self.user.clone().filter(|v| v.cloud_profile().is_some()) else {
            return Err("请先在设备互联中验证账号并登记本机。");
        };
        if let Some(link) = &mut self.link {
            if link.id != id {
                return Err("请先断开当前设备。");
            }
            if let Some(paths) = files {
                if link.waiting || link.task.is_some() {
                    return Err("请先处理当前传输任务。");
                }
                link.commands
                    .try_send(Command::Send(paths))
                    .map_err(|_| "连接已中断，请稍后再试。")?;
                link.waiting = true;
            }
            return Ok(());
        }
        let Some(endpoint) = snap.routes.get(&id) else {
            return Err("请在手机或平板上开启互联，并连接到同一网络。");
        };
        let peer = snap
            .real_devices()
            .into_iter()
            .find(|p| p.internal_key == id)
            .cloned()
            .ok_or("该设备已离线。")?;
        let (tx, rx) = mpsc::channel(8);
        let (stop, cancelled) = watch::channel(false);
        let (events, updates) = mpsc::channel(32);
        let waiting = files.is_some();
        if let Some(files) = files {
            tx.try_send(Command::Send(files))
                .map_err(|_| "提交文件失败。")?;
        }
        let pinned = self.binding.as_ref().filter(|b| b.discovery_id() == id);
        let local_ip = endpoint.local_ip;
        let connection = Connection {
            user,
            root: root.to_path_buf(),
            endpoint,
            dir: self.dir.clone(),
            expected: pinned.map(PhoneBinding::expected_phone),
            events,
            commands: rx,
            clipboard: self.clipboard.clone(),
            cancelled,
        };
        tokio::spawn(connection.run());
        self.reconnect = None;
        self.link = Some(Link {
            id,
            local_ip,
            peer,
            commands: tx,
            updates,
            waiting,
            connected: false,
            task: None,
            stop,
        });
        Ok(())
    }
    pub(super) async fn next(&mut self, root: &Path) -> AppEvent {
        if let Some(event) = self.queued.pop_front() {
            return event;
        }
        let link = self.link.as_mut().expect("active link");
        let id = link.id.clone();
        match link.updates.recv().await {
            Some(Update::Verified(verified)) => {
                let Some(user) = &self.user else {
                    return AppEvent::Lan(id, LanState::Failed);
                };
                if self
                    .binding
                    .as_ref()
                    .is_none_or(|b| b.expected_phone() != verified || b.discovery_id() != id)
                {
                    if self
                        .binding
                        .as_ref()
                        .is_some_and(|b| b.expected_phone() != verified)
                    {
                        recent_cache::clear(root);
                    }
                    self.binding = PhoneBinding::new(user, &id, verified);
                }
                link.connected = true;
                self.failures = 0;
                if let Some(binding) = &self.binding
                    && !binding.save(root, user)
                {
                    self.queued
                        .push_back(AppEvent::Unavailable("已连接，但无法记住这台设备。"));
                }
                AppEvent::Lan(id, LanState::Connected)
            }
            Some(Update::Ui(event)) => {
                match &event {
                    AppEvent::Offer(o) | AppEvent::Started(o) => {
                        link.task = Some(o.clone());
                        if !o.incoming {
                            link.waiting = false;
                        }
                    }
                    AppEvent::SendFailed(..) => link.waiting = false,
                    AppEvent::Finished(..) => link.task = None,
                    _ => {}
                }
                event
            }
            ended @ (Some(Update::TransientFailure) | None) => {
                let connected = link.connected;
                let failure = link.task.is_some() || link.waiting;
                // Never replay a transfer or retry an authentication rejection.
                // Only a pinned device may be retried after a transport error.
                if connected
                    || (ended.is_some()
                        && self
                            .binding
                            .as_ref()
                            .is_some_and(|b| b.discovery_id() == id))
                {
                    self.reconnect = Some(Instant::now() + backoff(self.failures));
                    self.failures = self.failures.saturating_add(1);
                }
                let event = self.close().unwrap();
                if !connected && !failure {
                    return AppEvent::Lan(id, LanState::Failed);
                }
                event
            }
        }
    }
}

struct Connection {
    user: Identity,
    root: PathBuf,
    endpoint: DeviceEndpoint,
    dir: PathBuf,
    expected: Option<[u8; 32]>,
    events: Feed,
    commands: mpsc::Receiver<Command>,
    clipboard: Option<ClipboardSync>,
    cancelled: watch::Receiver<bool>,
}
struct Guard(TransferTask);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
struct Active {
    offer: Offer,
    task: Guard,
    since: Instant,
    last_progress: u64,
}

fn offer(endpoint: &DeviceEndpoint, incoming: bool, name: &str, count: usize, bytes: u64) -> Offer {
    Offer {
        id: format!("lan-{}", hc_storage::new_id()),
        device: endpoint.instance.clone(),
        peer: endpoint.name.clone(),
        count,
        bytes,
        incoming,
        file_kind: FileKind::of(name),
    }
}
async fn outgoing(endpoint: &DeviceEndpoint, paths: &[PathBuf]) -> Option<Offer> {
    if paths.is_empty() || paths.len() > 1024 {
        return None;
    }
    let mut bytes = 0u64;
    for path in paths {
        let info = tokio::fs::symlink_metadata(path).await.ok()?;
        if !info.is_file() || path.file_name()?.to_str()?.is_empty() {
            return None;
        }
        bytes = bytes.checked_add(info.len())?;
    }
    Some(offer(
        endpoint,
        false,
        paths.first()?.file_name()?.to_str()?,
        paths.len(),
        bytes,
    ))
}
// Optional local verification of the real app. Never format events, paths,
// endpoint addresses, account details, offers or identities.
fn report(stage: &'static str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout().lock(), "hc_lan {stage}");
}

#[cfg(windows)]
async fn bluetooth_enabled() -> Option<bool> {
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(|| {
            let _apartment = hc_nearby::Apartment::enter().ok()?;
            hc_nearby::capabilities()
                .ok()
                .map(|(enabled, _, _)| enabled)
        }),
    )
    .await
    .ok()?
    .ok()?
}

#[cfg(windows)]
async fn refresh_desktop(session: &Session, check: bool) {
    use mi_lan::session::{DesktopRadios, SessionEvent, WlanState};
    let mut events = session.events();
    // The first update follows CAST registration. Phones which open their own
    // channel can still discover the receiver even if opening ours times out.
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(event) = events.recv().await {
            if matches!(event, SessionEvent::Phase(ref s) if s == "cast: authenticated channel ready") {
                break;
            }
        }
    }).await;
    drop(events);
    let mut previous = None;
    loop {
        let (wifi, bluetooth) = tokio::join!(wifi::verify(wifi::Check::All), bluetooth_enabled());
        let radios = DesktopRadios {
            wlan: wifi.wlan(),
            bluetooth,
        };
        if previous != Some(radios) && session.sync_desktop(radios).await.is_ok() {
            previous = Some(radios);
            if check {
                report(match radios.wlan {
                    WlanState::Connected => "desktop_wlan_connected",
                    WlanState::Disconnected => "desktop_wlan_disconnected",
                    WlanState::Off => "desktop_wlan_off",
                    WlanState::Unknown => "desktop_wlan_unknown",
                });
                report(match bluetooth {
                    Some(true) => "desktop_bluetooth_on",
                    Some(false) => "desktop_bluetooth_off",
                    None => "desktop_bluetooth_unknown",
                });
            }
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn observe(events: &mut tokio::sync::broadcast::Receiver<mi_lan::session::SessionEvent>) {
    use mi_lan::session::SessionEvent;
    use tokio::sync::broadcast::error::RecvError;
    loop {
        match events.recv().await {
            Ok(SessionEvent::Phase(name)) => match name.as_str() {
                "cast: authenticated channel ready" => report("cast_channel_ready"),
                "desktop: device sync queued" => report("desktop_sync_queued"),
                "desktop: shared channel requested" => report("shared_requested"),
                "desktop: shared authenticated" => report("shared_authenticated"),
                "desktop: shared transport starting" => report("shared_transport_starting"),
                s if s.starts_with("desktop: shared close ") => {
                    if let Ok(code) = s["desktop: shared close ".len()..].parse::<u32>() {
                        use std::io::Write;
                        let _ = writeln!(std::io::stdout().lock(), "hc_lan shared_close_{code}");
                    }
                }
                "desktop: metadata ready" => report("desktop_metadata_ready"),
                "desktop: metadata requested" => report("desktop_metadata_requested"),
                "desktop: waiting metadata ack" => report("desktop_metadata_waiting_ack"),
                "desktop: metadata ack accepted" => report("desktop_metadata_ack"),
                "desktop: metadata handshake timeout" => report("desktop_metadata_timeout"),
                "desktop: metadata replied" => report("desktop_metadata_replied"),
                "desktop: shared handshake timeout" => report("shared_handshake_timeout"),
                "desktop: waiting shared ack" => report("shared_waiting_ack"),
                "desktop: shared ack accepted" => report("shared_ack_accepted"),
                "desktop: shared channel ready" => report("shared_ready"),
                "desktop: shared channel active" => report("shared_active"),
                "desktop: shared channel closed" => report("shared_closed"),
                "inbound unsupported distributed audio" => report("unlisted_dist_audio_requested"),
                "inbound unsupported database" => report("unlisted_database_requested"),
                "inbound unsupported trust service" => report("unlisted_trust_requested"),
                "inbound unsupported fusion" => report("unlisted_fusion_requested"),
                "inbound unsupported synergy" => report("unlisted_synergy_requested"),
                "inbound unsupported service" => report("unlisted_service_requested"),
                "networking: device sync accepted" => report("device_sync_accepted"),
                "networking: device sync rejected" => report("device_sync_rejected"),
                "clipboard: sync enabled" => report("clip_open"),
                "clipboard: invalid request" => report("clip_request_invalid"),
                "clipboard: content request failed" => report("clip_request_failed"),
                "clipboard: opening phone content service" => report("clip_fetch"),
                "clipboard: unsupported frame" => report("clip_frame_unknown"),
                "clipboard: peer published" => report("clip_peer_copy"),
                "clipboard: served file" => report("clip_file_sent"),
                s if s.starts_with("clipboard: published sequence=") => report("clip_published"),
                s if s.starts_with("clipboard: phone requested text") => {
                    report("clip_text_requested")
                }
                s if s.starts_with("clipboard: phone requested file info") => {
                    report("clip_info_requested")
                }
                s if s.starts_with("clipboard: phone requested file content") => {
                    report("clip_file_requested")
                }
                s if s.starts_with("clipboard: content channel established") => {
                    report("clip_fetch_open")
                }
                s if s.starts_with("clipboard: fetched full content") => report("clip_fetched"),
                "rx transfer via ethernet" => report("wired_transfer"),
                "rx transfer via wifi station" => report("wifi_transfer"),
                "rx requested LAN" => report("requested_lan"),
                "rx requested P2P" => report("requested_p2p"),
                "rx requested other" => report("requested_other"),
                "rx waiting transfer ack" => report("waiting_transfer_ack"),
                "rx port before transfer ack" => report("port_before_ack"),
                "rx transfer ack timeout" => report("transfer_ack_timeout"),
                "rx transfer ack accepted" => report("transfer_ack_accepted"),
                "rx transfer ack rejected" => report("transfer_ack_rejected"),
                "rx transfer ack with upgrade" => report("transfer_ack_with_upgrade"),
                "rx LAN endpoint confirmed" => report("lan_endpoint_verified"),
                "rx sdk ready" => report("channel_ready"),
                "rx close code=36018" => report("phone_declined_link"),
                "rx close code=15066" => report("phone_closed_15066"),
                "rx port queued" => report("port_queued"),
                "rx port extension present" => report("port_extension_present"),
                "rx port extension absent" => report("port_extension_absent"),
                "rx control queues empty" => report("control_queues_empty"),
                "rx control queues pending" => report("control_queues_pending"),
                "rx control queues unknown" => report("control_queues_unknown"),
                "rx sdk timeout valid=false message=false foreign=false malformed=false" => {
                    report("channel_timeout_no_packet")
                }
                s if s.starts_with("rx sdk timeout ") => report("channel_timeout"),
                _ => {}
            },
            Err(RecvError::Closed) => std::future::pending::<()>().await,
            _ => {}
        }
    }
}

fn auto_receive(
    verified: [u8; 32],
    current: Option<[u8; 32]>,
    signed_in: bool,
    cancelled: bool,
    dir: &Path,
) -> bool {
    signed_in && !cancelled && Some(verified) == current && dir.is_absolute()
}

fn incoming(endpoint: &DeviceEndpoint, files: &[FileInfo]) -> Option<Offer> {
    if files.len() > 1024 {
        return None;
    }
    let total = files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.size))?;
    Some(offer(
        endpoint,
        true,
        &files.first()?.name,
        files.len(),
        total,
    ))
}

enum ConnectFailure {
    Transient,
    Stop,
}

#[cfg(any(windows, test))]
fn retry_io(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        kind,
        TimedOut
            | Interrupted
            | AddrNotAvailable
            | NetworkDown
            | NetworkUnreachable
            | HostUnreachable
            | ConnectionRefused
            | ConnectionReset
            | ConnectionAborted
            | NotConnected
            | BrokenPipe
    )
}

impl Connection {
    async fn ui(&self, event: AppEvent) {
        let _ = self.events.send(Update::Ui(event)).await;
    }
    #[cfg(windows)]
    async fn establish(&self, name: &str) -> Result<Session, ConnectFailure> {
        let profile = self.user.cloud_profile().ok_or(ConnectFailure::Stop)?;
        let mut stopped = self.cancelled.clone();
        let service = tokio::select! {
            _=stopped.wait_for(|v|*v)=>return Err(ConnectFailure::Stop),
            result=interconnect::from_signed_in_profile(&self.root,profile)=>result.map_err(|e| match e {
                hc_account::oidc::Failure::Network => ConnectFailure::Transient,
                _ => ConnectFailure::Stop,
            })?,
        };
        let account = service
            .lan_account(&self.root, self.expected, self.user.deadline())
            .map_err(|_| ConnectFailure::Stop)?;
        let (mut opts, bluetooth) = tokio::join!(
            lan_options(self.endpoint.local_ip, name, true, Duration::from_secs(25)),
            bluetooth_enabled()
        );
        opts.market_name = Some(name.to_owned());
        opts.desktop_radios.bluetooth = bluetooth;
        // Only this signed-in client serves CAST. Discovery probes and
        // transfer-only clients must not create another receiver on the phone.
        opts.enable_pc_cast();
        opts.publish_clipboard = self
            .clipboard
            .as_ref()
            .is_some_and(|(pref, _)| *pref.borrow() == Some(*profile.as_bytes()));
        if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
            report(if account.device_type() == 4 {
                "standard_pc"
            } else {
                "generic_notebook"
            });
            report("cast_advertised");
            report(
                match (opts.ethernet_ip, opts.wifi_ip, opts.wlan_off_confirmed) {
                    (Some(_), None, true) => "wired_wlan_off",
                    (Some(_), None, false) => "wired",
                    (None, Some(_), _) => "wifi_station",
                    _ => "lan",
                },
            );
        }
        Session::connect_cancellable(&account, &self.endpoint, opts, self.cancelled.clone())
            .await
            .map_err(|err| {
                if err.is::<tokio::time::error::Elapsed>()
                    || err
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| retry_io(e.kind()))
                {
                    ConnectFailure::Transient
                } else {
                    ConnectFailure::Stop
                }
            })
    }
    #[cfg(not(windows))]
    async fn establish(&self, _: &str) -> Result<Session, ConnectFailure> {
        Err(ConnectFailure::Stop)
    }

    async fn run(mut self) {
        let id = self.endpoint.instance.clone();
        let check = std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1");
        if check {
            report("connecting");
        }
        self.ui(AppEvent::Lan(id, LanState::Connecting)).await;
        let name = super::computer_name();
        let result = self.establish(&name).await;
        let Ok(session) = result else {
            if matches!(result, Err(ConnectFailure::Transient)) {
                let _ = self.events.send(Update::TransientFailure).await;
            }
            if check {
                report("connection_failed");
            }
            return;
        };
        if let Some(peer) = session.account().verified_device()
            && self.expected.is_none_or(|expected| expected == peer)
            && self.user.cloud_profile().is_some()
            && self.events.send(Update::Verified(peer)).await.is_ok()
        {
            let share = MiShare::new(session.clone(), name);
            let mut stopped = self.cancelled.clone();
            if check {
                report(if self.expected == Some(peer) {
                    "bound_phone_verified"
                } else {
                    "new_phone_verified"
                });
            }
            let mut diagnostics = session.events();
            if check {
                let (fusion, cast, shared) = session.peer_desktop_services();
                report(if shared {
                    "phone_shared_advertised"
                } else {
                    "phone_shared_unlisted"
                });
                report(if fusion {
                    "phone_fusion_advertised"
                } else {
                    "phone_fusion_unlisted"
                });
                report(if cast {
                    "phone_cast_advertised"
                } else {
                    "phone_cast_unlisted"
                });
            }
            #[cfg(windows)]
            let desktop = refresh_desktop(&session, check);
            #[cfg(not(windows))]
            let desktop = std::future::pending::<()>();
            let sync = clipboard::run(
                &session,
                self.user.clone(),
                peer,
                self.root.join("cache/clipboard-v1"),
                self.clipboard.take(),
                self.cancelled.clone(),
            );
            tokio::select! {biased;
                _=stopped.wait_for(|v|*v)=>{},
                _=self.serve(&session,&share,peer,check)=>{},
                _=sync=>{},
                _=desktop=>{},
                _=observe(&mut diagnostics),if check=>{},
            }
        }
        let _ = session.close().await;
    }

    async fn serve(&mut self, session: &Session, share: &MiShare, verified: [u8; 32], check: bool) {
        let mut ticker = tokio::time::interval(Duration::from_millis(120));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut active: Option<Active> = None;
        let mut receiver: Option<Guard> = None;
        let mut recent: Option<recent::Subscription> = None;
        let mut casts = tokio::task::JoinSet::new();
        let audio_route = cast::audio::Route::default();
        // Ownership follows the verified phone connection, across all cast windows.
        #[cfg(windows)]
        let audio_receiver = miplay::start(
            self.root.clone(),
            self.endpoint.local_ip,
            self.endpoint.ip,
            audio_route.clone(),
            self.events.clone(),
        );
        let mut screens = std::collections::HashSet::new();
        let mut phone_events = session.events();
        let mut pending_phone: Option<(Instant, mi_lan::session::Channel)> = None;
        let mut last_activation: Option<Instant> = None;
        let listener = session.maintain_phone_cast();
        tokio::pin!(listener);
        let mut listening = true;
        let mut selection = recent::Selection::default();
        let mut retry = Instant::now();
        let (tx, mut offers) = mpsc::channel::<(Vec<FileInfo>, oneshot::Sender<bool>)>(1);
        loop {
            if session.is_closed() || self.user.cloud_profile().is_none() {
                return;
            }
            if pending_phone
                .as_ref()
                .is_some_and(|(at, _)| at.elapsed() >= cast::PHONE_REQUEST_TTL)
            {
                if check {
                    report("cast_phone_window_expired");
                }
                pending_phone = None;
            }
            if receiver.is_none()
                && self.dir.is_absolute()
                && Instant::now() >= retry
                && active.as_ref().is_none_or(|a| !a.offer.incoming)
            {
                let tx = tx.clone();
                let approve = Arc::new(move |files: &[FileInfo]| {
                    let (answer, receive) = oneshot::channel();
                    let _ = tx.try_send((files.to_vec(), answer));
                    receive
                });
                receiver = Some(Guard(share.receive_files_with_confirm(
                    self.dir.clone(),
                    true,
                    Some(approve),
                )));
                if check {
                    report("receiver_started");
                }
            }
            tokio::select! {
                _=&mut listener,if listening=>{listening=false;},
                event=phone_events.recv()=> {
                    use mi_lan::session::SessionEvent;
                    use tokio::sync::broadcast::error::RecvError;
                    let incoming = match event {
                        Ok(SessionEvent::MirrorRequested(incoming)) => incoming,
                        Err(RecvError::Closed) => return,
                        _ => continue,
                    };
                    let received = incoming.received_at();
                    if check { report("cast_phone_prepare"); }
                    if session.account().verified_device()!=Some(verified)
                        || *self.cancelled.borrow() || received.elapsed() >= cast::PHONE_REQUEST_TTL
                        || pending_phone.is_some()
                        || last_activation.is_some_and(|t| t.elapsed()<Duration::from_millis(600)) {
                        continue;
                    }
                    let already_open = screens.contains(&None);
                    if !already_open && casts.len() >= 3 {
                        self.ui(AppEvent::Unavailable("请先关闭一个投屏窗口。")).await;
                        continue;
                    }
                    // Reply on the initiating channel before dispatching a window
                    // creation to the UI. The lease buffers frames during startup.
                    let Ok(Ok(lease))=tokio::time::timeout(Duration::from_secs(1),session.accept_phone_cast(incoming)).await else {
                        if check { report("cast_phone_ack_failed"); }
                        continue;
                    };
                    if *self.cancelled.borrow() || session.is_closed()
                        || self.user.cloud_profile().is_none() || session.account().verified_device()!=Some(verified)
                        || received.elapsed()>=cast::PHONE_REQUEST_TTL {continue}
                    if check { report("cast_phone_ack"); }
                    last_activation=Some(Instant::now());
                    if !already_open {
                        pending_phone=Some((received,lease));
                    }
                    if check { report("cast_phone_request"); }
                    self.ui(AppEvent::MirrorRequested(self.endpoint.instance.clone(),received)).await;
                }
                reply=async{recent.as_mut()?.updates.recv().await},if recent.is_some()=>{
                    if let Some((dock,apps))=reply{
                        selection=apps;
                        self.ui(AppEvent::Recent(self.endpoint.instance.clone(),Some(dock))).await;
                    }else{
                        recent=None;
                    }
                }
                result=casts.join_next(),if !casts.is_empty()=>{
                    if let Some(Ok(package))=result{screens.remove(&package);}
                    if casts.is_empty(){screens.clear();}
                    if let Some(w)=&recent{w.refresh();}
                },
                command=self.commands.recv()=>match command {
                    None=>return,
                    #[cfg(windows)]
                    Some(Command::RefreshAudio)=>{
                        if !*self.cancelled.borrow() && session.account().verified_device()==Some(verified) {
                            audio_receiver.refresh();
                        }
                    }
                    Some(Command::Cast(id,request))=>{
                        if self.endpoint.instance!=id || *self.cancelled.borrow() || session.account().verified_device()!=Some(verified) {
                            request.fail("设备连接已变化，请重新选择。");
                        }else if let Some(at)=request.phone_request
                            && (request.index!=0 || at.elapsed()>=cast::PHONE_REQUEST_TTL
                                || pending_phone.as_ref().map(|(t,_)|*t)!=Some(at)){
                            request.fail("手机投屏请求已失效。");
                        }else if casts.len()>=3{
                            request.fail("请先关闭一个投屏窗口。");
                        }else{
                            let package=selection.package(request.revision,request.index);
                            if request.index!=0 && package.is_none(){
                                request.fail("最近应用已变化，请刷新后重新选择。");
                            }else{
                                if !screens.insert(package.clone()){
                                    request.fail("这个窗口已经打开。");
                                    continue;
                                }
                                let phone=if request.index==0 {pending_phone.take().map(|(_,lease)|lease)} else {None};
                                let route=audio_route.clone();
                                let session=session.clone();
                                casts.spawn(async move{
                                    cast::run(session,request,package.clone(),phone,route).await;
                                    package
                                });
                            }
                        }
                    }
                    Some(Command::Recent(id))=>{
                        if self.endpoint.instance==id {
                            if let Some(w)=&recent {w.refresh();}
                            else{recent=Some(recent::subscribe(session.clone(),self.endpoint.name.clone()));}
                        }
                    }
                    Some(Command::Send(paths))=>{
                        let id=self.endpoint.instance.clone();
                        if active.is_some(){self.ui(AppEvent::SendFailed(id,"请先处理当前传输任务。")).await;continue}
                        let Some(o)=outgoing(&self.endpoint,&paths).await else{
                            self.ui(AppEvent::SendFailed(id,"无法读取文件或文件数量超出限制。")).await;continue
                        };
                        self.ui(AppEvent::Started(o.clone())).await;
                        active=Some(Active{offer:o,task:Guard(share.send_files(paths)),since:Instant::now(),last_progress:0});
                    }
                    Some(Command::Cancel(id))=>{
                        if let Some(job)=active.as_ref().filter(|v|v.offer.id==id){job.task.0.cancel();}
                    }
                },
                Some((files,answer))=offers.recv()=>{
                    if answer.is_closed(){continue}
                    if active.is_some(){let _=answer.send(false);continue}
                    let Some(o)=incoming(&self.endpoint,&files) else{let _=answer.send(false);continue};
                    let Some(task)=receiver.take() else{let _=answer.send(false);continue};
                    // Only this session's authenticated, same-account phone can send.
                    // Recheck after queuing and fail closed on logout, peer or folder change.
                    let allowed = auto_receive(
                        verified,session.account().verified_device(),
                        self.user.cloud_profile().is_some(),*self.cancelled.borrow(),&self.dir,
                    );
                    if answer.send(allowed).is_err() || !allowed {continue}
                    if check {report("auto_accepted");}
                    self.ui(AppEvent::Started(o.clone())).await;
                    active=Some(Active{offer:o,task,since:Instant::now(),last_progress:0});
                },
                _=ticker.tick()=>{
                    if receiver.as_ref().is_some_and(|t|matches!(t.0.state(),TransferEvent::Cancelled|TransferEvent::Failed(_)|TransferEvent::Complete(_))){
                        receiver=None;retry=Instant::now()+Duration::from_millis(800);
                    }
                    let Some(job)=active.as_mut() else{continue};
                    let o=&job.offer;
                    let mut files = None;
                    let status=match job.task.0.state(){
                        TransferEvent::Progress{transferred,total,..} if transferred>job.last_progress && transferred<=total && total==o.bytes=>{
                            let progress=Progress{id:o.id.clone(),done:transferred,bytes:total,bytes_per_second:(transferred as f64/job.since.elapsed().as_secs_f64().max(0.001)) as u64};
                            if self.events.try_send(Update::Ui(AppEvent::Progress(progress))).is_ok(){job.last_progress=transferred;}
                            continue
                        }
                        TransferEvent::Complete(summary) if summary.files.len()==o.count && summary.bytes==o.bytes=>{
                            if o.incoming {
                                files = crate::transfer::ReceivedFiles::from_paths(summary.files.iter().map(|file| &file.path));
                            }
                            "已完成"
                        },
                        TransferEvent::Complete(_)|TransferEvent::Failed(_)=>"传输失败",
                        TransferEvent::Cancelled=>"已取消",
                        _=>continue,
                    };
                    let received=status=="已完成"&&o.incoming;
                    if check && o.incoming {report(if received {"received"} else {"incomplete"});}
                    self.ui(AppEvent::Finished(o.clone(),status,files)).await;
                    active=None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_transient_network_failures_only_with_capped_backoff() {
        use std::io::ErrorKind::*;
        assert!(retry_io(NetworkUnreachable));
        assert!(retry_io(TimedOut));
        assert!(!retry_io(PermissionDenied));
        assert!(!retry_io(InvalidData));
        assert_eq!(
            [0, 1, 2, 3, 4, 255].map(|n| backoff(n).as_secs()),
            [2, 4, 8, 16, 30, 30]
        );
    }
    fn adapter(
        index: u32,
        kind: hc_discovery::InterfaceKind,
        ip: std::net::Ipv4Addr,
    ) -> hc_discovery::LocalInterface {
        hc_discovery::LocalInterface {
            id: format!("if{index}"),
            kind,
            ipv4_addrs: vec![ip],
            all_addrs: vec![ip.into()],
        }
    }

    #[test]
    fn adapter_selection_requires_a_unique_source_on_the_actual_route() {
        use hc_discovery::InterfaceKind::{Ethernet, Wifi};
        let wired = endpoint().local_ip;
        let wireless = [192, 168, 1, 4].into();
        let mut nics = vec![adapter(4, Wifi, wireless), adapter(2, Ethernet, wired)];
        assert_eq!(bound_adapter(wireless, &nics), Some((Wifi, 4)));
        assert_eq!(bound_adapter(wired, &nics), Some((Ethernet, 2)));
        assert_eq!(bound_adapter(endpoint().ip, &nics), None);
        nics.push(adapter(3, Ethernet, wireless));
        assert_eq!(bound_adapter(wireless, &nics), None);
    }
    fn endpoint() -> DeviceEndpoint {
        DeviceEndpoint {
            ip: [192, 168, 1, 2].into(),
            local_ip: [192, 168, 1, 3].into(),
            port: 12345,
            instance: "abc".into(),
            name: "phone".into(),
            device_type: 1,
        }
    }
    #[tokio::test]
    async fn metadata_is_not_a_send_and_cannot_accept_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let files = ["中文.txt", "照片.jpg"].map(|name| dir.path().join(name));
        for file in &files {
            std::fs::write(file, b"data").unwrap();
        }
        let manifest = outgoing(&endpoint(), &files).await.unwrap();
        assert!(!manifest.incoming);
        assert_eq!((manifest.count, manifest.bytes), (2, 8));
        assert!(
            outgoing(&endpoint(), &[dir.path().to_owned()])
                .await
                .is_none()
        );
        let mut manager = Manager::default();
        assert!(
            manager
                .connect(
                    dir.path(),
                    &DiscoveryUiSnapshot::default(),
                    "abc".into(),
                    Some(files.to_vec())
                )
                .is_err()
        );
        assert!(!manager.active());
    }
    #[test]
    fn auto_receive_requires_current_authenticated_session() {
        let dir = std::env::temp_dir();
        let allowed =
            |peer, signed, cancelled| auto_receive([1; 32], peer, signed, cancelled, &dir);
        assert!(allowed(Some([1; 32]), true, false));
        assert!(!allowed(Some([2; 32]), true, false));
        assert!(!allowed(None, true, false));
        assert!(!allowed(Some([1; 32]), false, false));
        assert!(!allowed(Some([1; 32]), true, true));
        assert!(!auto_receive(
            [1; 32],
            Some([1; 32]),
            true,
            false,
            Path::new("relative")
        ));
    }

    #[test]
    fn empty_or_overflowing_manifest_cannot_be_accepted() {
        let file = |bytes| FileInfo {
            name: "file".into(),
            size: bytes,
            id: "id".into(),
            hash: String::new(),
            mime_type: String::new(),
        };
        assert!(incoming(&endpoint(), &[]).is_none());
        assert!(incoming(&endpoint(), &[file(u64::MAX), file(1)]).is_none());
        assert_eq!(incoming(&endpoint(), &[file(7)]).unwrap().bytes, 7);
    }
    #[tokio::test]
    async fn interrupted_transfer_finishes_once_then_updates_link() {
        check_interruption(Interruption::Closed).await;
    }

    #[tokio::test]
    async fn switching_from_ethernet_to_wifi_reconnects_without_resending() {
        check_interruption(Interruption::Switched).await;
    }

    #[tokio::test]
    async fn losing_all_interfaces_withdraws_the_session() {
        check_interruption(Interruption::Offline).await;
    }

    #[test]
    fn resume_does_not_create_a_retry_after_disconnect() {
        let mut manager = Manager::default();
        manager.resume_network();
        assert!(manager.reconnect.is_none());
        assert!(!manager.active());
    }

    enum Interruption {
        Closed,
        Switched,
        Offline,
    }

    async fn check_interruption(kind: Interruption) {
        let (commands, mut rx) = mpsc::channel(1);
        let (feed, updates) = mpsc::channel(2);
        let (stop, stopped) = watch::channel(false);
        let task = offer(&endpoint(), false, "file", 1, 10);
        let mut manager = Manager {
            link: Some(Link {
                id: "abc".into(),
                local_ip: endpoint().local_ip,
                peer: hc_core::PeerRecord {
                    internal_key: "abc".into(),
                    display_name: Some("phone".into()),
                    mobile_kind: Some(hc_core::MobileKind::Phone),
                    source: hc_core::EvidenceSource::RealNetwork,
                    interface_id: "if1".into(),
                    last_seen_ms: 7,
                    state: hc_core::PeerCapabilityState::DeviceInformationAvailable,
                    mirror_available: false,
                },
                commands,
                updates,
                stop,
                waiting: false,
                connected: true,
                task: Some(task.clone()),
            }),
            ..Default::default()
        };
        let mut snap = DiscoveryUiSnapshot::default();
        manager.retain_connected(&mut snap);
        assert_eq!(
            snap.real_devices()[0].state,
            hc_core::PeerCapabilityState::SessionConnected
        );
        snap.peers[0].display_name = Some("replacement".into());
        manager.retain_connected(&mut snap);
        assert_eq!(snap.real_devices().len(), 1);
        assert_eq!(
            snap.real_devices()[0].display_name.as_deref(),
            Some("phone")
        );
        let mut fresh = DiscoveryUiSnapshot::default();
        #[cfg(windows)]
        {
            manager.resume_network();
            assert!(matches!(rx.try_recv(), Ok(Command::RefreshAudio)));
            assert!(!*stopped.borrow());
            assert!(manager.reconnect.is_none());
        }
        if matches!(kind, Interruption::Switched) {
            use crate::discovery::ActiveBindings;
            use hc_discovery::InterfaceKind::{Ethernet, Wifi};
            let radios = [
                adapter(2, Wifi, [192, 168, 1, 44].into()),
                adapter(1, Ethernet, endpoint().local_ip),
            ];
            snap.running = true;
            snap.bindings = ActiveBindings::from_interfaces(&radios);
            manager.retain_connected(&mut snap);
            assert!(!*stopped.borrow());
            fresh.running = true;
            fresh.bindings = ActiveBindings::from_interfaces(&radios[..1]);
        } else if matches!(kind, Interruption::Offline) {
            fresh.no_network = true;
        } else {
            drop(feed);
        }
        manager.retain_connected(&mut fresh);
        if !matches!(kind, Interruption::Closed) {
            assert!(manager.reconnect.is_some());
            assert!(!manager.active());
        }
        assert!(fresh.real_devices().is_empty());
        let root = Path::new("test");
        assert_eq!(
            manager.next(root).await,
            AppEvent::Finished(task, "传输中断", None)
        );
        assert!(*stopped.borrow());
        assert_eq!(
            manager.next(root).await,
            AppEvent::Lan("abc".into(), LanState::Offline)
        );
        assert!(!manager.ready());
    }
}
