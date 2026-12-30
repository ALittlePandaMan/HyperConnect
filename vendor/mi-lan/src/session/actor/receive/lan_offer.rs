//! Optional LAN carrier negotiation for inbound MiShare. The phone can only
//! select a port on the IP of the authenticated session, never another host.
use super::super::{LogicalConnection, PhysicalActor};
use crate::{
    protocol::{messages::upgrade, wire::lyra as pb},
    session::{LinkKind, MEDIUM_LAN, MEDIUM_LAN1, UpgradePhysicalParams},
    transport::{lan::PhysicalIo, local::bind_udp_to_local},
};
use prost::Message as _;
use std::{
    net::Ipv4Addr,
    sync::Arc,
    time::{Duration, Instant},
};

fn endpoint(frame: &[u8], peer: Ipv4Addr) -> Option<(u64, u16, Vec<u8>)> {
    if frame.len() > 4096 || peer.is_unspecified() || peer.is_multicast() || peer.is_loopback() {
        return None;
    }
    let packet = pb::LinkUpgradeFrame::decode(frame).ok()?;
    if packet.upgrade_type() != upgrade::UpgradeFrameKind::ServerAvailable as u64 {
        return None;
    }
    let available = packet.server_available?;
    let id = available.server_id?;
    let config = available.config?;
    let medium = config.medium();
    if !matches!(medium, MEDIUM_LAN | MEDIUM_LAN1)
        || config.wifi.is_some()
        || id.is_empty()
        || id.len() > 128
    {
        return None;
    }
    let lan = config.lan_kcp?;
    let port = u16::try_from(lan.port()).ok()?;
    (lan.ip().parse::<Ipv4Addr>().ok()? == peer && port >= 1024).then_some((medium, port, id))
}

impl PhysicalActor {
    // Called only for an encrypted Upgrade or successful encrypted ACK. The
    // existing actor commits the secondary link only after the encrypted
    // IntroductionAck. Its timeout/rejection path resumes the original link.
    pub(super) fn accept_lan_offer(&self, c: &LogicalConnection, frame: &[u8]) {
        if c.outgoing
            || !c.auth.complete()
            || c.physical != 0
            || c.closing
            || c.quick_peer_port.is_none()
            || c.sdk_port.is_some()
            || c.upgrade.query().and_then(upgrade::query_medium) != Some(MEDIUM_LAN)
            || c.upgrade.is_expired(Instant::now())
            || self.transport.kind() != LinkKind::Lan
            || self.secondary.is_some()
            || self.upgrade.is_some()
        {
            return;
        }
        let (local, peer) = self.route_for(0);
        let Some((medium, port, id)) = endpoint(frame, peer) else {
            return;
        };
        let full = c.full;
        let session = self.session.clone();
        self.phase("rx LAN endpoint confirmed");
        tokio::spawn(async move {
            let Ok(socket) = bind_udp_to_local(local).await else {
                return;
            };
            if session.is_closed() {
                return;
            }
            let tunnel_port = socket.local_addr().ok().map(|a| a.port());
            let introduction = upgrade::introduction(
                session.account().short_id().as_bytes(),
                &id,
                &local.to_string(),
                upgrade::UpgradeMedium::Lan,
            );
            let params = UpgradePhysicalParams {
                io: PhysicalIo {
                    socket: Arc::new(socket),
                    peer: (peer, port).into(),
                    incoming: None,
                },
                medium,
                full,
                introduction,
                tunnel_port,
                local,
                peer,
                timeout: Duration::from_secs(4),
            };
            let _ = session.upgrade_physical(params).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn offer(ip: &str, port: u32, medium: u64) -> Vec<u8> {
        pb::LinkUpgradeFrame {
            upgrade_type: Some(upgrade::UpgradeFrameKind::ServerAvailable as u64),
            server_available: Some(pb::ServerAvailable {
                server_id: Some(vec![1; 8]),
                config: Some(pb::MediumConfig {
                    medium: Some(medium),
                    lan_kcp: Some(pb::KcpEndpoint {
                        ip: Some(ip.to_owned()),
                        port: Some(port),
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }
        .encode_to_vec()
    }
    #[test]
    fn lan_endpoint_is_bound_to_the_authenticated_route() {
        let ip = "192.0.2.10";
        let peer = ip.parse().unwrap();
        for medium in [MEDIUM_LAN, MEDIUM_LAN1] {
            assert_eq!(
                endpoint(&offer(ip, 50001, medium), peer),
                Some((medium, 50001, vec![1; 8]))
            );
        }
        for packet in [
            offer("192.0.2.11", 50001, MEDIUM_LAN),
            offer(ip, 0, MEDIUM_LAN),
            offer(ip, 80, MEDIUM_LAN),
            offer(ip, 65536, MEDIUM_LAN),
            offer(ip, 50001, 32),
            upgrade::query(ip, upgrade::UpgradeMedium::Lan),
            vec![0; 4097],
        ] {
            assert!(endpoint(&packet, peer).is_none());
        }
    }
}
