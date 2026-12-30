//! Background mDNS discovery worker wrapping `hc-discovery`.
//!
//! Runs completely off the GPUI UI thread, uses recoverable socket timeouts
//! (zero busy-wait polling), filters local-self vs remote origins strictly,
//! keeps default logs/UI redacted, and stops cleanly on application exit.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::windows::io::{AsRawSocket, FromRawSocket};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use hc_core::{EvidenceSource, MobileKind, PeerRecord};
use hc_discovery::cache::classify_packet_origin;
use hc_discovery::{
    InterfaceKind, LYRA_MDNS_SERVICE, LocalInterface, MAX_MDNS_PACKET_BYTES, MDNS_GROUP_V4,
    MDNS_PORT, PacketOrigin, QueryMode, RecordLevelCache, build_ptr_query,
    enumerate_active_interfaces, parse_dns_packet,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryUiSnapshot {
    pub running: bool,
    /// A successful enumeration with zero adapters, distinct from a socket restart.
    pub(crate) no_network: bool,
    pub iface_count: usize,
    pub packets: usize,
    pub queries: usize,
    pub responses: usize,
    pub self_responses: usize,
    pub remote_responses: usize,
    pub unknown_origin_responses: usize,
    pub parse_errors: usize,
    pub oversized_dropped: usize,
    pub recoverable_recv_errors: usize,
    pub send_failures: usize,
    pub lyra_type_enum: usize,
    pub generic_dns_sd: usize,
    pub last_error: Option<String>,
    pub peers: Vec<PeerRecord>,
    pub(crate) routes: Routes,
    pub(crate) bindings: ActiveBindings,
}
#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct ActiveBindings(Vec<(String, Ipv4Addr)>);

impl std::fmt::Debug for ActiveBindings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ActiveBindings")
            .field(&self.0.len())
            .finish()
    }
}
impl ActiveBindings {
    pub(super) fn from_interfaces(interfaces: &[LocalInterface]) -> Self {
        Self(
            interfaces
                .iter()
                .flat_map(|nic| nic.ipv4_addrs.iter().map(|&ip| (nic.id.clone(), ip)))
                .collect(),
        )
    }
    pub(super) fn lost(&self, id: &str, local: Ipv4Addr) -> bool {
        !self.0.is_empty() && !self.0.iter().any(|(nic, ip)| nic == id && *ip == local)
    }
}

// Rank only endpoints validated on their own receiving interface. Never
// combine another adapter's TXT, address or port with the preferred route.
fn route_priority(kind: InterfaceKind) -> u8 {
    match kind {
        InterfaceKind::Ethernet => 3,
        InterfaceKind::Wifi => 2,
        InterfaceKind::Other => 1,
    }
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(crate) struct Routes(std::collections::BTreeMap<String, mi_lan::discovery::DeviceEndpoint>);
impl std::fmt::Debug for Routes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Routes").field(&self.0.len()).finish()
    }
}
impl Routes {
    pub(crate) fn get(&self, id: &str) -> Option<mi_lan::discovery::DeviceEndpoint> {
        self.0.get(id).cloned()
    }
    fn rebuild(
        &mut self,
        peers: &mut [PeerRecord],
        instances: &[hc_discovery::InstanceSnapshot],
        interfaces: &[LocalInterface],
        observed: &std::collections::BTreeMap<(String, String, Ipv4Addr), Instant>,
        choose_local: impl Fn(&[Ipv4Addr], Ipv4Addr) -> Option<Ipv4Addr>,
    ) {
        use sha2::{Digest, Sha256};
        self.0.clear();
        let mut best = std::collections::BTreeMap::new();
        for s in instances {
            if s.origin != PacketOrigin::Remote {
                continue;
            }
            let hc_discovery::AppDataStatus::Valid { parsed, .. } = &s.app_data else {
                continue;
            };
            let mut ports = parsed.tlvs.iter().filter_map(|t| match t {
                hc_discovery::AppDataTlv::PortCandidate { port, .. } => Some(*port),
                _ => None,
            });
            let Some(port) = ports
                .next()
                .flatten()
                .filter(|&v| v >= 1024 && v != 5353 && ports.next().is_none())
            else {
                continue;
            };
            let device_type = u32::from(parsed.header.byte2_raw);
            if !mi_lan::discovery::mobile_peer(device_type) {
                continue;
            }
            let id = format!("{:x}", Sha256::digest(s.instance_key.as_bytes()));
            let Some(peer) = peers
                .iter_mut()
                .find(|p| p.is_real_device() && p.internal_key == id)
            else {
                continue;
            };
            let Some(iface) = interfaces.iter().find(|i| i.id == s.interface_id) else {
                continue;
            };
            let mut ips = s.ipv4_addrs.iter().copied().filter(|ip| {
                observed.contains_key(&(s.interface_id.clone(), s.instance_key.clone(), *ip))
            });
            let Some(ip) = ips.next() else { continue };
            if ips.next().is_some() {
                continue;
            }
            let Some(local_ip) = choose_local(&iface.ipv4_addrs, ip) else {
                continue;
            };
            let rank = (
                route_priority(iface.kind),
                s.last_seen,
                std::cmp::Reverse(iface.id.clone()),
            );
            if best.get(&id).is_some_and(|previous| *previous >= rank) {
                continue;
            }
            best.insert(id.clone(), rank);
            peer.interface_id.clone_from(&iface.id);
            peer.mobile_kind = Some(if device_type == 2 {
                MobileKind::Tablet
            } else {
                MobileKind::Phone
            });
            peer.display_name = instance_label(&s.app_data)
                .or_else(|| (device_type == 2).then(|| "小米平板".to_string()));
            peer.state = s.state;
            self.0.insert(
                id.clone(),
                mi_lan::discovery::DeviceEndpoint {
                    local_ip,
                    ip,
                    port,
                    device_type,
                    instance: id,
                    name: peer
                        .display_name
                        .clone()
                        .unwrap_or_else(|| "小米手机".to_owned()),
                },
            );
        }
    }
}

impl DiscoveryUiSnapshot {
    pub fn can_connect(&self, id: &str) -> bool {
        self.routes.0.contains_key(id)
    }
    /// Strictly filters to non-local real-network peers only.
    pub fn real_devices(&self) -> Vec<&PeerRecord> {
        self.peers.iter().filter(|p| p.is_real_device()).collect()
    }
    pub fn mobile_devices(&self) -> impl Iterator<Item = &PeerRecord> {
        self.peers
            .iter()
            .filter(|p| p.is_real_device() && p.mobile_kind.is_some())
    }
}

// Limit active discovery to the only service this worker can consume.
const TARGET_SERVICES: &[&str] = &[LYRA_MDNS_SERVICE];
fn query_interval(backoff: u8, known: bool) -> Duration {
    Duration::from_secs(if known {
        15
    } else {
        [1, 2, 4, 6, 6][usize::from(backoff.min(4))]
    })
}

#[cfg(windows)]
#[link(name = "ws2_32")]
unsafe extern "system" {
    fn socket(af: i32, sock_type: i32, protocol: i32) -> usize;
    fn bind(s: usize, addr: *const u8, namelen: i32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn closesocket(s: usize) -> i32;
}

const SOL_SOCKET: i32 = 0xffff;
const SO_REUSEADDR: i32 = 0x0004;
const IPPROTO_IP: i32 = 0;
const IP_MULTICAST_IF: i32 = 9;
const AF_INET: i32 = 2;

#[cfg(windows)]
fn check_setsockopt(
    raw: usize,
    level: i32,
    optname: i32,
    val: *const u8,
    len: i32,
    label: &str,
) -> io::Result<()> {
    // SAFETY: `val` points to `len` readable bytes for the duration of the call.
    let rc = unsafe { setsockopt(raw, level, optname, val, len) };
    if rc != 0 {
        return Err(io::Error::other(format!(
            "setsockopt({label}) failed: {}",
            io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn bind_shared_mdns_socket(
    interfaces: &[LocalInterface],
) -> io::Result<(UdpSocket, Vec<LocalInterface>)> {
    let _init = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))?;
    // SAFETY: Winsock initialized by `_init`; socket descriptor uniquely owned by `UdpSocket`.
    let sock = unsafe {
        let s = socket(AF_INET, 2, 17);
        if s == !0usize {
            return Err(io::Error::last_os_error());
        }
        let one: i32 = 1;
        if let Err(err) = check_setsockopt(
            s,
            SOL_SOCKET,
            SO_REUSEADDR,
            (&one as *const i32).cast(),
            4,
            "SO_REUSEADDR",
        ) {
            closesocket(s);
            return Err(err);
        }
        let mut sin = [0u8; 16];
        sin[0..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
        sin[2..4].copy_from_slice(&MDNS_PORT.to_be_bytes());
        sin[4..8].copy_from_slice(&Ipv4Addr::UNSPECIFIED.octets());
        if bind(s, sin.as_ptr(), 16) != 0 {
            let err = io::Error::last_os_error();
            closesocket(s);
            return Err(err);
        }
        UdpSocket::from_raw_socket(s as _)
    };

    let mut joined = Vec::new();
    for iface in interfaces {
        let mut ok_addrs = Vec::new();
        for &ip in &iface.ipv4_addrs {
            if sock.join_multicast_v4(&MDNS_GROUP_V4, &ip).is_ok() {
                ok_addrs.push(ip);
            }
        }
        if !ok_addrs.is_empty() {
            joined.push(LocalInterface {
                kind: iface.kind,
                id: iface.id.clone(),
                ipv4_addrs: ok_addrs,
                all_addrs: iface.all_addrs.clone(),
            });
        }
    }
    if joined.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "没有可用于加入 mDNS 组播的活跃 IPv4 网卡",
        ));
    }
    Ok((sock, joined))
}

#[cfg(windows)]
fn send_queries_best_effort(
    sock: &UdpSocket,
    interfaces: &[LocalInterface],
    mode: QueryMode,
    tx_base: u16,
) -> (usize, usize) {
    let group = SocketAddrV4::new(MDNS_GROUP_V4, MDNS_PORT);
    let mut ok = 0usize;
    let mut fail = 0usize;
    for (if_idx, iface) in interfaces.iter().enumerate() {
        for &ip in &iface.ipv4_addrs {
            let octs = ip.octets();
            if check_setsockopt(
                sock.as_raw_socket() as usize,
                IPPROTO_IP,
                IP_MULTICAST_IF,
                octs.as_ptr(),
                4,
                "IP_MULTICAST_IF",
            )
            .is_err()
            {
                fail += 1;
                continue;
            }
            let mut iface_ok = true;
            for (svc_idx, svc) in TARGET_SERVICES.iter().enumerate() {
                let tx_id = tx_base.wrapping_add((if_idx * 16 + svc_idx) as u16);
                if let Ok(pkt) = build_ptr_query(tx_id, svc, mode) {
                    if sock.send_to(&pkt, group).is_err() {
                        iface_ok = false;
                    }
                } else {
                    iface_ok = false;
                }
            }
            if iface_ok {
                ok += 1;
            } else {
                fail += 1;
            }
        }
    }
    (ok, fail)
}

type RecvMsg = windows_sys::Win32::Networking::WinSock::LPFN_WSARECVMSG;
fn enable_pktinfo(socket: &UdpSocket) -> io::Result<RecvMsg> {
    use windows_sys::Win32::Networking::WinSock as w;
    let raw = socket.as_raw_socket() as usize;
    let mut call: RecvMsg = None;
    let mut size = 0;
    let on = 1i32;
    check_setsockopt(
        raw,
        IPPROTO_IP,
        w::IP_PKTINFO,
        (&on as *const i32).cast(),
        4,
        "IP_PKTINFO",
    )?;
    // SAFETY: synchronous call, both the GUID and pointer-sized result remain alive.
    let rc = unsafe {
        w::WSAIoctl(
            raw,
            w::SIO_GET_EXTENSION_FUNCTION_POINTER,
            std::ptr::from_ref(&w::WSAID_WSARECVMSG).cast(),
            16,
            (&mut call as *mut RecvMsg).cast(),
            std::mem::size_of::<RecvMsg>() as u32,
            &mut size,
            std::ptr::null_mut(),
            None,
        )
    };
    if rc != 0 || call.is_none() {
        return Err(io::Error::last_os_error());
    }
    Ok(call)
}
fn read_packet(
    sock: &UdpSocket,
    call: RecvMsg,
    buf: &mut [u8],
) -> io::Result<(usize, IpAddr, u32)> {
    use windows_sys::Win32::Networking::WinSock as w;
    let mut control = [0usize; 32];
    let mut src = w::SOCKADDR_IN::default();
    let mut data = w::WSABUF {
        len: buf.len() as u32,
        buf: buf.as_mut_ptr(),
    };
    let mut msg = w::WSAMSG {
        name: std::ptr::from_mut(&mut src).cast(),
        namelen: size_of::<w::SOCKADDR_IN>() as i32,
        lpBuffers: &mut data,
        dwBufferCount: 1,
        Control: w::WSABUF {
            len: size_of_val(&control) as u32,
            buf: control.as_mut_ptr().cast(),
        },
        dwFlags: 0,
    };
    let mut len = 0;
    let recv = call.ok_or_else(|| io::Error::other("WSARecvMsg unavailable"))?;
    // SAFETY: pointers in WSAMSG point into this stack frame or the unique caller buffer. No overlapped I/O.
    if unsafe {
        recv(
            sock.as_raw_socket() as usize,
            &mut msg,
            &mut len,
            std::ptr::null_mut(),
            None,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let n = msg.Control.len as usize;
    let mut idx = 0;
    if n >= size_of::<w::CMSGHDR>() + size_of::<w::IN_PKTINFO>() && n <= size_of_val(&control) {
        // SAFETY: the aligned storage has a full header and packet info, and we check its type and length.
        unsafe {
            let hdr = control.as_ptr().cast::<w::CMSGHDR>();
            if (*hdr).cmsg_level == IPPROTO_IP
                && (*hdr).cmsg_type == w::IP_PKTINFO
                && (*hdr).cmsg_len <= n
                && (*hdr).cmsg_len >= size_of::<w::CMSGHDR>() + size_of::<w::IN_PKTINFO>()
            {
                idx = (*hdr.add(1).cast::<w::IN_PKTINFO>()).ipi_ifindex;
            }
        }
    }
    // SAFETY: IPv4-only socket, sockaddr_in is initialized even for malformed packets.
    let ip = unsafe { Ipv4Addr::from(src.sin_addr.S_un.S_addr.to_ne_bytes()) };
    Ok((len as usize, IpAddr::V4(ip), idx))
}
fn instance_label(data: &hc_discovery::AppDataStatus) -> Option<String> {
    if let hc_discovery::AppDataStatus::Valid { parsed, .. } = data {
        parsed
            .raw_name_candidate()
            .and_then(|s| std::str::from_utf8(s).ok())
            .map(|s| {
                s.trim()
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(48)
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
    } else {
        None
    }
}

fn collect_peers(instances: &[hc_discovery::InstanceSnapshot], start: Instant) -> Vec<PeerRecord> {
    use sha2::{Digest, Sha256};
    let mut peers = std::collections::BTreeMap::<String, PeerRecord>::new();
    for inst in instances {
        if inst.origin != PacketOrigin::Remote {
            continue;
        }
        let key = format!("{:x}", Sha256::digest(inst.instance_key.as_bytes()));
        let label = instance_label(&inst.app_data);
        let peer = PeerRecord {
            internal_key: key.clone(),
            display_name: label,
            mobile_kind: None,
            state: inst.state,
            source: EvidenceSource::RealNetwork,
            interface_id: inst.interface_id.clone(),
            last_seen_ms: inst.last_seen.saturating_duration_since(start).as_millis() as u64,
            mirror_available: false,
        };
        if peers
            .get(&key)
            .is_none_or(|old| (peer.state, peer.last_seen_ms) > (old.state, old.last_seen_ms))
        {
            peers.insert(key, peer);
        }
    }
    peers.into_values().collect()
}
pub struct DiscoveryWorker {
    stop: Arc<AtomicBool>,
    refresh: Arc<AtomicBool>,
    rebind: Arc<AtomicBool>,
    shared: Arc<Mutex<DiscoveryUiSnapshot>>,
    handle: Option<JoinHandle<()>>,
    next_restart: Instant,
}

impl DiscoveryWorker {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let refresh = Arc::new(AtomicBool::new(false));
        let rebind = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(DiscoveryUiSnapshot {
            running: true,
            ..Default::default()
        }));

        let t_stop = stop.clone();
        let t_refresh = refresh.clone();
        let t_rebind = rebind.clone();
        let t_shared = shared.clone();

        let handle = thread::Builder::new()
            .name("hc-discovery".into())
            .spawn(move || {
                while !t_stop.load(Ordering::Acquire) {
                    t_refresh.store(false, Ordering::Release);
                    t_rebind.store(false, Ordering::Release);
                    run_worker(&t_stop, &t_refresh, &t_rebind, &t_shared);
                    for _ in 0..20 {
                        if t_stop.load(Ordering::Acquire) || t_refresh.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })
            .ok();
        if handle.is_none()
            && let Ok(mut snap) = shared.lock()
        {
            snap.running = false;
            snap.last_error = Some("无法启动发现线程".into());
        }
        Self {
            stop,
            refresh,
            rebind,
            shared,
            handle,
            next_restart: Instant::now() + Duration::from_secs(5),
        }
    }

    // Socket/interface failures already retry inside the thread. Only replace
    // the worker if the thread itself failed to spawn or exited unexpectedly.
    pub(super) fn ensure_running(&mut self) {
        if !self.stop.load(Ordering::Acquire)
            && self.handle.as_ref().is_none_or(JoinHandle::is_finished)
            && Instant::now() >= self.next_restart
        {
            *self = Self::start();
        }
    }

    pub fn trigger_refresh(&self) {
        self.refresh.store(true, Ordering::Release);
    }

    pub(super) fn rebind(&self) {
        // After sleep the IP can be unchanged while multicast membership was lost.
        self.rebind.store(true, Ordering::Release);
        self.trigger_refresh();
    }

    pub fn snapshot(&self) -> DiscoveryUiSnapshot {
        self.shared.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        if let Ok(mut s) = self.shared.lock() {
            s.running = false;
        }
    }
}

impl Drop for DiscoveryWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn run_worker(
    stop: &AtomicBool,
    refresh: &AtomicBool,
    rebind: &AtomicBool,
    shared: &Mutex<DiscoveryUiSnapshot>,
) {
    let all_ifaces = match enumerate_active_interfaces() {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => {
            if let Ok(mut s) = shared.lock() {
                *s = DiscoveryUiSnapshot {
                    no_network: true,
                    last_error: Some("未找到活跃的非回环 IPv4 网卡".into()),
                    ..Default::default()
                };
            }
            return;
        }
        Err(err) => {
            if let Ok(mut s) = shared.lock() {
                s.running = false;
                s.last_error = Some(format!("枚举网卡失败：{err}"));
            }
            return;
        }
    };

    let mut observed = std::collections::BTreeMap::<(String, String, Ipv4Addr), Instant>::new();
    let local_addrs: Vec<IpAddr> = all_ifaces
        .iter()
        .flat_map(|i| i.all_addrs.iter().copied())
        .collect();

    let (sock, active_ifaces) = match bind_shared_mdns_socket(&all_ifaces) {
        Ok(v) => v,
        Err(err) => {
            if let Ok(mut s) = shared.lock() {
                s.running = false;
                s.last_error = Some(format!("绑定 mDNS 端口失败：{err}"));
            }
            return;
        }
    };
    let recv = match enable_pktinfo(&sock).and_then(|p| {
        sock.set_read_timeout(Some(Duration::from_millis(180)))?;
        Ok(p)
    }) {
        Ok(f) => f,
        Err(_) => {
            if let Ok(mut s) = shared.lock() {
                s.running = false;
                s.last_error = Some("无法读取网络接口信息".into());
            }
            return;
        }
    };
    let mut next_net_check = Instant::now() + Duration::from_secs(4);
    let _ = sock.set_multicast_ttl_v4(255);

    let mut snap = DiscoveryUiSnapshot {
        running: true,
        iface_count: active_ifaces.len(),
        bindings: ActiveBindings::from_interfaces(&all_ifaces),
        ..Default::default()
    };
    let (_, fail0) = send_queries_best_effort(&sock, &active_ifaces, QueryMode::Qm5353, 1);
    snap.send_failures += fail0;
    if let Ok(mut s) = shared.lock() {
        *s = snap.clone();
    }

    let start = Instant::now();
    let mut last_query = Instant::now();
    let mut backoff = 0u8;
    let mut buf = vec![0u8; MAX_MDNS_PACKET_BYTES + 1];
    let mut cache = RecordLevelCache::default();
    let mut dirty = false;
    let mut last_publish = Instant::now();
    let mut tx_seq: u16 = 100;

    while !stop.load(Ordering::Acquire) {
        let manual = refresh.swap(false, Ordering::AcqRel);
        if rebind.load(Ordering::Acquire) {
            refresh.store(true, Ordering::Release);
            break;
        }
        if manual || last_query.elapsed() >= query_interval(backoff, !snap.peers.is_empty()) {
            backoff = if manual { 0 } else { backoff.saturating_add(1) };
            let mode = if snap.peers.is_empty() && tx_seq & 16 == 0 {
                QueryMode::Qu5353
            } else {
                QueryMode::Qm5353
            };
            let (_, fail) = send_queries_best_effort(&sock, &active_ifaces, mode, tx_seq);
            tx_seq = tx_seq.wrapping_add(16);
            snap.send_failures += fail;
            last_query = Instant::now();
            dirty = true;
        }

        if Instant::now() >= next_net_check {
            next_net_check = Instant::now() + Duration::from_secs(4);
            if let Ok(current) = enumerate_active_interfaces()
                && current != all_ifaces
            {
                refresh.store(true, Ordering::Release);
                break;
            }
            let before_expiry = observed.len();
            let now = Instant::now();
            observed.retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(125));
            dirty |= observed.len() != before_expiry;
        }
        if cache.evict_expired(Instant::now()) > 0 {
            dirty = true;
        }
        if dirty && last_publish.elapsed() >= Duration::from_millis(250) {
            let now = Instant::now();
            cache.evict_expired(now);
            snap.lyra_type_enum = cache.lyra_type_enum_count();
            snap.generic_dns_sd = cache.generic_dns_sd_count();
            let known = !snap.peers.is_empty();
            let instances = cache.lyra_instances(now);
            snap.peers = collect_peers(&instances, start);
            snap.routes.rebuild(
                &mut snap.peers,
                &instances,
                &active_ifaces,
                &observed,
                mi_lan::discovery::choose_local,
            );
            if known && snap.peers.is_empty() {
                backoff = 0;
            }
            if let Ok(mut s) = shared.lock() {
                *s = snap.clone();
            }
            dirty = false;
            last_publish = now;
        }
        match read_packet(&sock, recv, &mut buf) {
            Ok((n, src, ifindex)) => {
                snap.packets += 1;
                dirty = true;
                if n > MAX_MDNS_PACKET_BYTES {
                    snap.oversized_dropped += 1;
                    continue;
                }
                match parse_dns_packet(&buf[..n]) {
                    Ok(pkt) => {
                        if !pkt.is_response {
                            snap.queries += 1;
                            // A phone may open MiPlay just as it wakes. Prompt
                            // normal Lyra discovery, never trust the query as a
                            // phone identity or send it a receiver advertisement.
                            if pkt.queries_mi_connect
                                && last_query.elapsed() >= Duration::from_secs(2)
                                && classify_packet_origin(Some(src), &local_addrs)
                                    == PacketOrigin::Remote
                                && ifindex != 0
                                && active_ifaces.iter().any(|i| i.id == format!("if{ifindex}"))
                            {
                                refresh.store(true, Ordering::Release);
                            }
                            continue;
                        }
                        snap.responses += 1;
                        let origin = classify_packet_origin(Some(src), &local_addrs);
                        match origin {
                            PacketOrigin::LocalSelf => snap.self_responses += 1,
                            PacketOrigin::Remote => snap.remote_responses += 1,
                            PacketOrigin::Unknown => snap.unknown_origin_responses += 1,
                        }
                        let iface_id = format!("if{ifindex}");
                        if ifindex == 0 || !active_ifaces.iter().any(|i| i.id == iface_id) {
                            continue;
                        }
                        if origin == PacketOrigin::Remote
                            && let IpAddr::V4(ip) = src
                        {
                            for record in &pkt.records {
                                if !record.is_in_class()
                                    || !record.name.is_lyra_instance()
                                    || !matches!(
                                        &record.data,
                                        hc_discovery::ParsedRecordData::Txt(_)
                                    )
                                {
                                    continue;
                                }
                                let key = (
                                    iface_id.clone(),
                                    record.name.canonical_lowercase().to_lossy_dotted(),
                                    ip,
                                );
                                if record.ttl == 0 {
                                    observed.remove(&key);
                                } else if observed.len() < 256 || observed.contains_key(&key) {
                                    observed.insert(key, Instant::now());
                                }
                            }
                        }
                        cache.ingest(&iface_id, origin, &pkt, Instant::now());
                    }
                    Err(_) => {
                        snap.parse_errors += 1;
                    }
                }
            }
            Err(e) if e.raw_os_error() == Some(10040) => {
                snap.oversized_dropped += 1;
                dirty = true;
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock
                    || e.kind() == io::ErrorKind::TimedOut
                    || e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                snap.recoverable_recv_errors += 1;
                dirty = true;
            }
            Err(e) => {
                snap.last_error = Some(format!("接收错误：{e}"));
                break;
            }
        }
    }

    snap.running = false;
    snap.peers.clear();
    snap.routes.0.clear();
    if let Ok(mut s) = shared.lock() {
        *s = snap;
    }
}

#[cfg(test)]
mod phone_check;
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dual_lan_uses_one_complete_observation_and_falls_back_to_wifi() {
        let start = Instant::now();
        let key = "test._lyra-mdns._udp.local".to_string();
        let peer_ip = Ipv4Addr::new(192, 168, 2, 80);
        let adapter = |id: &str, kind, host| LocalInterface {
            id: id.into(),
            kind,
            ipv4_addrs: vec![Ipv4Addr::new(192, 168, 2, host)],
            all_addrs: vec![],
        };
        let nics = [
            adapter("if2", InterfaceKind::Ethernet, 2),
            adapter("if3", InterfaceKind::Wifi, 3),
        ];
        let sample = |index: usize, port_low| {
            let bytes = [0, 0, 1, 0, 0, 0, 0, 1, 1, 128, 10, 3, 1, 0x31, port_low];
            hc_discovery::InstanceSnapshot {
                interface_id: nics[index].id.clone(),
                instance_key: key.clone(),
                origin: PacketOrigin::Remote,
                last_seen: start + Duration::from_secs(index as u64),
                state: hc_core::PeerCapabilityState::DeviceInformationAvailable,
                srv_port: None,
                ipv4_addrs: vec![peer_ip],
                ipv6_addrs: vec![],
                app_data: hc_discovery::AppDataStatus::Valid {
                    segment_count: 1,
                    decoded_len: bytes.len(),
                    parsed: hc_discovery::decode_appdata(&bytes).unwrap(),
                },
            }
        };
        let mut samples = [sample(0, 0x22), sample(1, 0x33)];
        let seen = |i: usize| (nics[i].id.clone(), key.clone(), peer_ip);
        let mut observed = std::collections::BTreeMap::from([(seen(0), start), (seen(1), start)]);
        let pick = |samples: &[hc_discovery::InstanceSnapshot], observed: &_| {
            let mut peers = collect_peers(samples, start);
            assert_eq!(peers.len(), 1);
            let mut routes = Routes::default();
            routes.rebuild(&mut peers, samples, &nics, observed, |ips, remote| {
                ips.iter()
                    .copied()
                    .find(|&ip| mi_lan::discovery::on_link(ip, remote, [255, 255, 255, 0].into()))
            });
            let p = &peers[0];
            routes
                .get(&p.internal_key)
                .map(|ep| (p.interface_id.clone(), ep.local_ip, ep.port))
        };
        for _ in 0..2 {
            assert_eq!(
                pick(&samples, &observed),
                Some(("if2".into(), nics[0].ipv4_addrs[0], 0x3122))
            );
            samples.reverse();
        }
        observed.remove(&seen(0));
        assert_eq!(
            pick(&samples, &observed),
            Some(("if3".into(), nics[1].ipv4_addrs[0], 0x3133))
        );
        for ty in [2, 4, 21, 0, 1] {
            for instance in &mut samples {
                if let hc_discovery::AppDataStatus::Valid { parsed, .. } = &mut instance.app_data {
                    parsed.header.byte2_raw = ty;
                }
            }
            let mut peers = collect_peers(&samples, start);
            let mut routes = Routes::default();
            routes.rebuild(&mut peers, &samples, &nics, &observed, |ips, _| {
                ips.first().copied()
            });
            assert_eq!(
                peers[0].mobile_kind,
                match ty {
                    1 => Some(MobileKind::Phone),
                    2 => Some(MobileKind::Tablet),
                    _ => None,
                }
            );
            let endpoint = routes.get(&peers[0].internal_key);
            assert_eq!(
                endpoint.map(|ep| ep.device_type),
                matches!(ty, 1 | 2).then_some(u32::from(ty))
            );
        }
        observed.clear();
        assert_eq!(pick(&samples, &observed), None);
    }
    #[tokio::test]
    #[ignore = "manual Xiaomi 14 LAN test; generated fixtures only on explicit opt-in"]
    async fn registered_xiaomi14_wireless() {
        let snap = phone_check::discover().await;
        let roundtrip = std::env::var("HC_TEST_FILE").as_deref() == Ok("roundtrip");
        let return_only = std::env::var("HC_TEST_FILE").as_deref() == Ok("return-only");
        let route = match std::env::var("HC_TEST_FILE").as_deref() {
            Ok("wifi-suite") => Some(InterfaceKind::Wifi),
            Ok("wired-suite") => Some(InterfaceKind::Ethernet),
            _ => None,
        };
        let targets = snap
            .routes
            .0
            .values()
            .filter(|dev| {
                let name = dev.name.to_lowercase().replace(' ', "");
                name.ends_with("xiaomi14") || name.ends_with("小米14")
            })
            .collect::<Vec<_>>();
        println!(
            "discovery interfaces={} real={} routes={} candidates={}",
            snap.iface_count,
            snap.real_devices().len(),
            snap.routes.0.len(),
            targets.len()
        );
        if std::env::var("HC_TEST_CONNECT").as_deref() != Ok("xiaomi14") {
            return;
        }
        assert_eq!(targets.len(), 1, "need one visible matching device");
        let root = hc_storage::data_dir().unwrap();
        let service =
            hc_account::personal::cloud::interconnect::ServiceSession::resume_registered(&root)
                .await
                .unwrap();
        use hc_account::personal::cloud::interconnect::PhoneBinding;
        let user = service.current_identity(&root).unwrap();
        let current = PhoneBinding::load(&root, &user);
        if route.is_some() {
            let pinned = current
                .as_ref()
                .expect("LAN test requires an existing binding");
            assert!(
                pinned.discovery_id() == targets[0].instance,
                "unexpected phone"
            );
            assert!(std::env::var_os("HC_TEST_BIND_PHONE").is_none());
        }
        let expected = current.as_ref().map(PhoneBinding::expected_phone);
        let signer = service
            .lan_account(&root, expected, user.deadline())
            .unwrap();
        assert!(matches!(signer.device_type(), 4 | 21));
        println!("pc_type={}", signer.device_type());
        let opts = crate::native::lan_options(
            targets[0].local_ip,
            &crate::computer_name(),
            roundtrip || return_only || route.is_some(),
            Duration::from_secs(25),
        )
        .await;
        println!(
            "ethernet={} wifi_station={} wlan_off_confirmed={} wifi_message={} gc={} prefer_p2p={}",
            opts.ethernet_ip.is_some(),
            opts.wifi_ip.is_some(),
            opts.wlan_off_confirmed,
            opts.wifi_capabilities.is_some(),
            opts.wifi_capabilities
                .is_some_and(mi_lan::WifiCapabilities::supports_gc),
            opts.prefer_p2p_upgrade
        );
        if let Some(kind) = route {
            let local = Some(targets[0].local_ip);
            let correct = match kind {
                InterfaceKind::Wifi => opts.wifi_ip == local && opts.ethernet_ip.is_none(),
                InterfaceKind::Ethernet => opts.ethernet_ip == local && opts.wifi_ip.is_none(),
                InterfaceKind::Other => false,
            };
            assert!(correct && !opts.prefer_p2p_upgrade, "unexpected test route");
        }
        let result = mi_lan::Session::connect(&signer, targets[0], opts).await;
        let session = match result {
            Ok(session) => session,
            Err(e) => {
                let text = format!("{e:#}").to_lowercase();
                let phase = [
                    "timed out",
                    "bind local",
                    "physical",
                    "phone subject",
                    "different account",
                    "wrong physical",
                    "phone issuer",
                    "invalid phone",
                    "certificate",
                    "challenge",
                    "signature",
                    "auth",
                    "networking",
                    "kcp",
                    "closed",
                ]
                .into_iter()
                .find(|s| text.contains(s))
                .unwrap_or("unclassified");
                println!(
                    "lan stage={phase} verified_peer={}",
                    signer.verified_device().is_some()
                );
                panic!("wireless connection not ready")
            }
        };
        assert!(session.account().verified_device().is_some());
        println!("lan stage=verified_networking");
        if std::env::var("HC_TEST_BIND_PHONE").as_deref() == Ok("remember") {
            let binding = PhoneBinding::new(
                &user,
                &targets[0].instance,
                session.account().verified_device().unwrap(),
            )
            .unwrap();
            if current
                .as_ref()
                .is_none_or(|c| c.discovery_id() != binding.discovery_id())
            {
                assert!(binding.save(&root, &user));
            }
            let restored = PhoneBinding::load(&root, &user).unwrap();
            assert!(restored.expected_phone() == binding.expected_phone());
            println!("phone_pin=verified existing={}", current.is_some());
        }
        let ok = if route.is_some() {
            assert!(session.account().verified_device() == expected && expected.is_some());
            phone_check::lan_suite::run(&session).await
        } else {
            !(roundtrip || return_only) || phone_check::roundtrip(&session, return_only).await
        };
        let _ = session.close().await;
        assert!(ok, "wireless round trip incomplete");
    }

    #[test]
    fn bound_initial_retry_frequency() {
        assert_eq!(
            (0..6)
                .map(|i| query_interval(i, false).as_secs())
                .collect::<Vec<_>>(),
            [1, 2, 4, 6, 6, 6]
        );
        assert_eq!(query_interval(0, true).as_secs(), 15);
    }
}
