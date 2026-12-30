//! A QR code is a local discovery hint. Even a valid datagram cannot
//! authorize anything. Only our existing same-account LAN handshake can.
use super::{AppCommand, Backend, DiscoveryUiSnapshot};
use hc_account::{login::LoginCode, personal::Identity};
use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};
use tokio::{net::UdpSocket, sync::watch};

#[derive(Clone)]
pub enum State {
    Waiting,
    Code(LoginCode),
    Confirming {
        id: String,
        until: std::time::Instant,
    },
    Failed,
    Expired,
}
pub struct Invite(watch::Receiver<State>, bool);
pub struct Request(watch::Sender<State>);
impl Invite {
    pub fn state(&self) -> State {
        match self.0.borrow().clone() {
            State::Confirming { until, .. } if std::time::Instant::now() >= until => State::Expired,
            state => state,
        }
    }
    pub fn confirms(&self, peer: &str) -> bool {
        matches!(&*self.0.borrow(), State::Confirming { id, until }
            if id == peer && std::time::Instant::now() < *until)
    }
    pub fn changed(&mut self) -> bool {
        let state = self.0.borrow_and_update();
        let expired = matches!(&*state, State::Confirming { until, .. }
            if std::time::Instant::now() >= *until);
        let redraw = state.has_changed() || self.1 != expired;
        self.1 = expired;
        redraw
    }
}
impl Request {
    pub(super) fn open(&self) -> bool {
        !self.0.is_closed()
    }
    pub(super) fn fail(&self) {
        self.0.send_replace(State::Failed);
    }
}
impl Backend {
    pub fn request_invite(&self) -> Invite {
        let (tx, rx) = watch::channel(State::Waiting);
        if !self.send(AppCommand::DeviceInvite(Request(tx.clone()))) {
            tx.send_replace(State::Failed);
        }
        Invite(rx, false)
    }
}

// Windows 2.0.6.644 MiSmartShareDLL!QrCodeConnectMgr (RVA 0x232300).
// Only the registered device identifier, hashed account identity, local route
// and actual registered type are displayed. SSID is optional on a wired PC.
fn join_code(device: &str, account: &str, ip: Ipv4Addr, port: u16, kind: u32) -> Option<LoginCode> {
    if !ip.is_private()
        || port < 1024
        || !matches!(kind, 4 | 21)
        || ![device, account]
            .iter()
            .all(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let mut uri = reqwest::Url::parse(
        "https://cn.interconnectapi.micloud.xiaomi.net/mic/redirect/v1/milink/joinNetworking",
    )
    .ok()?;
    let address = format!(r#"[{{"t":"ip","ip":"{ip}","port":{port}}}]"#);
    uri.query_pairs_mut()
        .append_pair("deviceId", device)
        .append_pair("SSID", "")
        .append_pair("UID", account)
        .append_pair("address", &address)
        .append_pair("deviceType", &kind.to_string());
    LoginCode::encode(uri.as_str()).ok()
}

#[cfg(windows)]
async fn prepare(
    root: PathBuf,
    user: &Identity,
    bound: Option<Ipv4Addr>,
    snap: DiscoveryUiSnapshot,
) -> Option<(LoginCode, UdpSocket, Ipv4Addr)> {
    use hc_account::personal::cloud::interconnect;
    use hc_discovery::InterfaceKind;
    let local = bound
        .or_else(|| {
            snap.real_devices()
                .into_iter()
                .find_map(|p| snap.routes.get(&p.internal_key).map(|route| route.local_ip))
        })
        .or_else(|| {
            let interfaces = hc_discovery::enumerate_active_interfaces().ok()?;
            [InterfaceKind::Ethernet, InterfaceKind::Wifi]
                .into_iter()
                .find_map(|kind| {
                    interfaces
                        .iter()
                        .filter(|nic| nic.kind == kind)
                        .flat_map(|nic| nic.ipv4_addrs.iter().copied())
                        .find(|ip| ip.is_private())
                })
        })?;
    let service = interconnect::from_signed_in_profile(&root, user.cloud_profile()?)
        .await
        .ok()?;
    let pc = service.lan_account(&root, None, user.deadline()).ok()?;
    let socket = UdpSocket::bind((local, 0)).await.ok()?;
    let code = join_code(
        &pc.full_id(),
        &pc.account_id(),
        local,
        socket.local_addr().ok()?.port(),
        pc.device_type(),
    )?;
    Some((code, socket, local))
}
#[cfg(not(windows))]
async fn prepare(
    _: PathBuf,
    _: &Identity,
    _: Option<Ipv4Addr>,
    _: DiscoveryUiSnapshot,
) -> Option<(LoginCode, UdpSocket, Ipv4Addr)> {
    None
}

pub(super) async fn listen(
    req: Request,
    root: PathBuf,
    user: Identity,
    bound: Option<Ipv4Addr>,
    mut updates: watch::Receiver<DiscoveryUiSnapshot>,
) -> Option<(Request, String)> {
    let snap = updates.borrow().clone();
    let prepared = tokio::select! {
        _=req.0.closed()=>return None,
        result=tokio::time::timeout(Duration::from_secs(15),prepare(root,&user,bound,snap))=>result.ok().flatten()
    };
    let Some((code, socket, local)) = prepared else {
        req.fail();
        return None;
    };
    req.0.send_replace(State::Code(code));
    let deadline = user
        .deadline()
        .min(std::time::Instant::now() + Duration::from_secs(180));
    let mut packet = [0; 2048];
    let mut hint = None;
    loop {
        tokio::select! {
            biased;
            _=req.0.closed()=>return None,
            _=tokio::time::sleep_until(deadline.into())=>{req.0.send_replace(State::Expired);return None},
            result=updates.changed()=>if result.is_err(){return None},
            result=socket.recv_from(&mut packet)=>{
                let Ok((len,SocketAddr::V4(sender)))=result else{req.fail();return None};
                if !sender.ip().is_private()||*sender.ip()==local||!mi_lan::transport::kcp::is_valid_kcp_datagram(&packet[..len]) || packet[4]!=81 {continue;}
                hint=Some(*sender.ip());
            }
        }
        let Some(source) = hint else { continue };
        let snap = updates.borrow();
        // Never use an unverified source port, or auto-select a peer just
        // because it was the only device in the discovery list.
        let mut matches = snap
            .real_devices()
            .into_iter()
            .filter_map(|p| snap.routes.get(&p.internal_key))
            .filter(|route| route.ip == source && route.local_ip == local);
        if let Some(route) = matches.next()
            && matches.next().is_none()
        {
            req.0.send_replace(State::Confirming {
                id: route.instance.clone(),
                until: deadline.min(std::time::Instant::now() + Duration::from_secs(30)),
            });
            return Some((req, route.instance));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_is_scoped_to_the_matching_device_and_expires_once() {
        let (tx, rx) = watch::channel(State::Waiting);
        let mut invite = Invite(rx, false);
        let now = std::time::Instant::now();
        tx.send_replace(State::Confirming {
            id: "selected".into(),
            until: now + Duration::from_secs(30),
        });
        assert!(invite.changed());
        assert!(!invite.confirms("other"));
        assert!(invite.confirms("selected"));
        tx.send_replace(State::Confirming {
            id: "selected".into(),
            until: now,
        });
        assert!(invite.changed());
        assert!(!invite.changed());
        assert!(!invite.confirms("selected"));
        assert!(matches!(invite.state(), State::Expired));
    }
    #[test]
    fn invite_requires_an_enrolled_identity_and_private_route() {
        let id = "A".repeat(64);
        let owner = "B".repeat(64);
        let lan = Ipv4Addr::new(192, 168, 1, 25);
        assert!(join_code(&id, &owner, lan, 50000, 21).is_some());
        assert!(join_code(&id, "12345", lan, 50000, 21).is_none());
        assert!(join_code(&id, &owner, Ipv4Addr::LOCALHOST, 50000, 21).is_none());
        assert!(join_code(&id, &owner, lan, 0, 21).is_none());
    }
    #[cfg(windows)]
    #[ignore = "requires own signed-in registered PC and active LAN, no phone interaction"]
    #[tokio::test]
    async fn invite_on_registered_pc() {
        use hc_account::personal::cloud::interconnect::ServiceSession;
        let root = hc_storage::data_dir().unwrap();
        let user = ServiceSession::resume_registered(&root)
            .await
            .unwrap()
            .current_identity(&root)
            .unwrap();
        let (code, _, _) = prepare(root, &user, None, DiscoveryUiSnapshot::default())
            .await
            .unwrap();
        assert!(code.width() > 20);
    }
}
