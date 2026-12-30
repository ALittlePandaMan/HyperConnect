use std::net::Ipv4Addr;
/// The same Lyra type must be observed in discovery, physical sync and
/// the authenticated certificate. A model name never establishes identity.
pub fn mobile_peer(ty: u32) -> bool {
    matches!(ty, 1 | 2)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEndpoint {
    pub local_ip: Ipv4Addr,
    pub ip: Ipv4Addr,
    pub port: u16,
    pub name: String,
    pub device_type: u32,
    pub instance: String,
}
// This port never treats the LAN router as a phone hotspot.
pub fn is_peer_default_gateway(_: Ipv4Addr, _: Ipv4Addr) -> bool {
    false
}

/// A LAN endpoint must be announced by its own IPv4 sender on this
/// interface. Reject loopback, multicast, off-link and broadcast traffic.
pub fn on_link(local: Ipv4Addr, remote: Ipv4Addr, mask: Ipv4Addr) -> bool {
    let m = u32::from(mask);
    let a = u32::from(local);
    let b = u32::from(remote);
    remote != local
        && (remote.is_private() || remote.is_link_local())
        && m != 0
        && (!m).wrapping_add(1).is_power_of_two()
        && a & m == b & m
        && b & !m != 0
        && b & !m != !m
}
pub fn choose_local(candidates: &[Ipv4Addr], remote: Ipv4Addr) -> Option<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find_map(|iface| {
            if let if_addrs::IfAddr::V4(v4) = iface.addr
                && candidates.contains(&v4.ip)
                && on_link(v4.ip, remote, v4.netmask)
            {
                Some(v4.ip)
            } else {
                None
            }
        })
}
