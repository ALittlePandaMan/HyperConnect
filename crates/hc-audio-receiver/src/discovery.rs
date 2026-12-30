//! One DNS-SD instance per installation. The host supplies the stable
//! identifier and the current adapter after verifying the account session.
use base64::{Engine, engine::general_purpose::STANDARD};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
};

const MDNS: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const SERVICE: &str = "_mi-connect._udp.local";
const IN: u16 = 1;
const ANY: u16 = 255;

#[derive(Clone, Debug)]
pub struct Endpoint {
    pub local: Ipv4Addr,
    pub phone: Ipv4Addr,
    pub interface_mac: [u8; 6],
    /// Short, persistent, opaque discovery identifier. Never an account token.
    pub instance: String,
    pub id_hash: [u8; 3],
    pub computer_name: String,
}

fn valid_host(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_broadcast() && !ip.is_multicast() && ip.octets()[0] != 0
}

impl Endpoint {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if !valid_host(self.local)
            || !valid_host(self.phone)
            || self.local.is_loopback() != self.phone.is_loopback()
            || (self.local == self.phone && !self.local.is_loopback())
            || self.instance.is_empty()
            || self.instance.len() > 48
            || !self
                .instance
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
            || self.interface_mac == [0; 6]
            || self.interface_mac[0] & 1 != 0
            || self.computer_name.trim().is_empty()
            || self.computer_name.len() > 120
            || self.computer_name.chars().any(char::is_control)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid receiver endpoint",
            ));
        }
        Ok(())
    }
}

/// Cache only the public DNS records. All sends go directly to the paired phone.
pub(crate) struct Discovery {
    udp: UdpSocket,
    endpoint: Endpoint,
    service: String,
    host: String,
    control_port: u16,
    phone_port: u16,
}

impl Discovery {
    pub(crate) fn new(endpoint: Endpoint, control_port: u16, port: u16) -> io::Result<Self> {
        let local = endpoint.local;
        let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
        let bind = if local.is_loopback() {
            local
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        if !local.is_loopback() {
            sock.set_reuse_address(true)?;
        }
        sock.bind(&SocketAddrV4::new(bind, port).into())?;
        if !local.is_loopback() {
            sock.join_multicast_v4(&MDNS, &local)?;
            sock.set_multicast_if_v4(&local)?;
            sock.set_multicast_ttl_v4(255)?;
        }
        sock.set_ttl_v4(255)?;
        sock.set_nonblocking(true)?;
        Ok(Self {
            udp: sock.into(),
            service: format!("{}.{SERVICE}", endpoint.instance),
            host: format!("{}.local", endpoint.instance),
            endpoint,
            control_port,
            phone_port: port,
        })
    }

    pub(crate) fn port(&self) -> io::Result<u16> {
        Ok(self.udp.local_addr()?.port())
    }

    pub(crate) fn announce(&self, online: bool) -> io::Result<()> {
        if self.phone_port == 0 {
            return Ok(());
        }
        self.udp.send_to(
            &self.records(if online { 120 } else { 0 }, None),
            (self.endpoint.phone, self.phone_port),
        )?;
        Ok(())
    }

    pub(crate) fn answer(&self) -> io::Result<bool> {
        let mut buf = [0; 4096];
        let (n, addr) = self.udp.recv_from(&mut buf)?;
        if addr.ip() != self.endpoint.phone || addr.port() == 0 {
            return Ok(false);
        }
        let Some(query) = self.match_query(&buf[..n]) else {
            return Ok(false);
        };
        // Legacy DNS requests use the caller's query ID and short cache lifetime.
        let legacy = addr.port() != 5353;
        let packet = self.records(if legacy { 10 } else { 120 }, legacy.then_some(query));
        self.udp.send_to(&packet, addr)?;
        Ok(true)
    }

    fn match_query(&self, buf: &[u8]) -> Option<Query> {
        let mut p = 0;
        let id = read_u16(buf, &mut p)?;
        if read_u16(buf, &mut p)? & 0xf80f != 0 {
            return None;
        }
        let count = read_u16(buf, &mut p)?;
        if !(1..=32).contains(&count) || buf.len() < 12 {
            return None;
        }
        p = 12;
        let mut selected = None;
        for _ in 0..count {
            let qname = read_name(buf, &mut p)?;
            let qtype = read_u16(buf, &mut p)?;
            let qclass = read_u16(buf, &mut p)? & 0x7fff;
            if !matches!(qclass, IN | ANY) {
                continue;
            }
            let applicable = (qname.eq_ignore_ascii_case(SERVICE) && matches!(qtype, 12 | ANY))
                || (qname.eq_ignore_ascii_case(&self.service) && matches!(qtype, 16 | 33 | ANY))
                || (qname.eq_ignore_ascii_case(&self.host) && matches!(qtype, 1 | ANY));
            if applicable && selected.is_none() {
                selected = Some(Query {
                    id,
                    qname,
                    qtype,
                    qclass,
                })
            }
        }
        selected
    }

    fn records(&self, ttl: u32, query: Option<Query>) -> Vec<u8> {
        let ep = &self.endpoint;
        let mut b = Vec::with_capacity(512);
        let unique = if query.is_some() { IN } else { IN | 0x8000 };
        for field in [
            query.as_ref().map_or(0, |q| q.id),
            0x8400,
            u16::from(query.is_some()),
            4,
            0,
            0,
        ] {
            b.extend(field.to_be_bytes());
        }
        if let Some(q) = query {
            name(&mut b, &q.qname);
            b.extend(q.qtype.to_be_bytes());
            b.extend(q.qclass.to_be_bytes());
        }
        let mut ptr = vec![];
        name(&mut ptr, &self.service);
        record(&mut b, SERVICE, 12, IN, ttl, &ptr);
        let mut srv = vec![0; 4];
        srv.extend(56666u16.to_be_bytes());
        name(&mut srv, &self.host);
        record(&mut b, &self.service, 33, unique, ttl, &srv);
        let [hi, lo] = self.control_port.to_be_bytes();
        let mut txt = Vec::new();
        for entry in [
            "version=196608".to_owned(),
            "apps=[5]".to_owned(),
            "flags=CgE=".to_owned(),
            format!("name={}", ep.computer_name),
            format!("idHash={}", STANDARD.encode(ep.id_hash)),
            "dev=4".to_owned(),
            "sec=2".to_owned(),
            format!(
                "appsData={}",
                STANDARD.encode([0x81, 0, 4, 4, 0x83, hi, lo])
            ),
            format!("mac={}", STANDARD.encode(ep.interface_mac)),
        ] {
            txt.push(entry.len() as u8);
            txt.extend(entry.bytes());
        }
        record(&mut b, &self.service, 16, unique, ttl, &txt);
        record(&mut b, &self.host, 1, unique, ttl, &ep.local.octets());
        b
    }
}

struct Query {
    id: u16,
    qname: String,
    qtype: u16,
    qclass: u16,
}
fn name(out: &mut Vec<u8>, s: &str) {
    for label in s.split('.') {
        out.push(label.len() as u8);
        out.extend(label.bytes());
    }
    out.push(0);
}
fn record(out: &mut Vec<u8>, owner: &str, kind: u16, class: u16, ttl: u32, data: &[u8]) {
    name(out, owner);
    out.extend(kind.to_be_bytes());
    out.extend(class.to_be_bytes());
    out.extend(ttl.to_be_bytes());
    out.extend((data.len() as u16).to_be_bytes());
    out.extend(data);
}
fn read_u16(input: &[u8], p: &mut usize) -> Option<u16> {
    let v = u16::from_be_bytes(input.get(*p..*p + 2)?.try_into().ok()?);
    *p += 2;
    Some(v)
}
fn read_name(input: &[u8], p: &mut usize) -> Option<String> {
    let mut at = *p;
    let mut resume = None;
    let mut out = String::new();
    // DNS pointers must refer to an earlier occurrence. Bound both expansion
    // and traversal even when a malicious sender chains overlapping labels.
    for _ in 0..128 {
        let n = *input.get(at)?;
        if n == 0 {
            *p = resume.unwrap_or(at + 1);
            return Some(out);
        }
        if n & 0xc0 == 0xc0 {
            let to = (((n & 63) as usize) << 8) | *input.get(at + 1)? as usize;
            if to < 12 || to >= at {
                return None;
            }
            resume.get_or_insert(at + 2);
            at = to;
            continue;
        }
        if n > 63 {
            return None;
        }
        at += 1;
        let data = input.get(at..at + n as usize)?;
        if data.contains(&b'.') {
            return None;
        }
        if !out.is_empty() {
            out.push('.')
        }
        out.push_str(std::str::from_utf8(data).ok()?);
        if out.len() > 253 {
            return None;
        }
        at += n as usize;
    }
    None
}

/// Public device properties returned to a phone *after* mutual authentication.
/// The discovery category and the PC identity in GetDeviceInfo are distinct.
impl Endpoint {
    pub fn device_info(&self) -> io::Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = vec![0; 3];
        for (name, value) in [
            ("name", self.computer_name.as_str()),
            ("model", "HyperConnect"),
            ("deviceType", "3"),
            ("support", "audio"),
            ("mirrorMode", "2"),
        ] {
            bytes.push(name.len() as u8);
            bytes.extend(name.as_bytes());
            bytes.push(12);
            bytes.extend((value.len() as u16).to_be_bytes());
            bytes.extend(value.as_bytes());
        }
        let size = (bytes.len() - 3) as u32;
        bytes[..3].copy_from_slice(&size.to_be_bytes()[1..]);
        Ok(bytes)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn withdrawal_only_expires_our_records() {
        let endpoint = Endpoint {
            local: Ipv4Addr::LOCALHOST,
            phone: Ipv4Addr::LOCALHOST,
            interface_mac: [2, 3, 4, 5, 6, 7],
            instance: "test-pc".into(),
            id_hash: *b"abc",
            computer_name: "Work PC".into(),
        };
        let discovery = Discovery::new(endpoint, 8899, 0).unwrap();
        for ttl in [0, 120] {
            let records = discovery.records(ttl, None);
            assert!(discovery.match_query(&records).is_none());
            let mut p = 12;
            for ty in [12, 33, 16, 1] {
                let owner = read_name(&records, &mut p).unwrap();
                assert_eq!(
                    owner,
                    match ty {
                        12 => SERVICE,
                        1 => "test-pc.local",
                        _ => "test-pc._mi-connect._udp.local",
                    }
                );
                assert_eq!(read_u16(&records, &mut p), Some(ty));
                let class = read_u16(&records, &mut p).unwrap();
                assert_eq!(class, if ty == 12 { 1 } else { 0x8001 });
                assert_eq!(records[p..p + 4], ttl.to_be_bytes());
                p += 4;
                let size = read_u16(&records, &mut p).unwrap();
                p += usize::from(size);
            }
            assert_eq!(p, records.len());
        }
    }
    /// Passive interoperability check. No responses or identity announcements.
    /// Skip when the operator has not specified a physical test adapter.
    #[test]
    #[ignore = "requires HC_OBSERVE_IPV4 on the authorized test LAN"]
    fn observe_phone_queries() {
        use std::time::{Duration, Instant};
        let Ok(address) = std::env::var("HC_OBSERVE_IPV4") else {
            return;
        };
        let local: Ipv4Addr = address.parse().unwrap();
        let filter = std::env::var("HC_PHONE_IPV4")
            .ok()
            .map(|s| s.parse::<Ipv4Addr>().unwrap());
        let seconds = std::env::var("HC_OBSERVE_SECONDS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30)
            .clamp(1, 180);
        let discovery = Discovery::new(
            Endpoint {
                local,
                phone: Ipv4Addr::LOCALHOST,
                interface_mac: [2, 0, 0, 0, 0, 1],
                instance: "unused-local-only".into(),
                id_hash: *b"abc",
                computer_name: "Unpublished".into(),
            },
            0,
            5353,
        )
        .unwrap();
        let mut buf = [0; 65535];
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut count = 0usize;
        let mut matching = 0usize;
        eprintln!("Listening for Mi Connect discovery questions only. No advertisements.");
        while Instant::now() < end {
            match discovery.udp.recv_from(&mut buf) {
                Ok((n, from)) => {
                    if from.ip() == local || filter.is_some_and(|peer| from.ip() != peer) {
                        continue;
                    }
                    count += 1;
                    if let Some(q) = discovery.match_query(&buf[..n])
                        && q.qname.eq_ignore_ascii_case(SERVICE)
                    {
                        matching += 1;
                        if matching == 1 {
                            eprintln!("First matching discovery question, type={}", q.qtype);
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15))
                }
                Err(e) => panic!("mDNS receive failed: {e}"),
            }
        }
        eprintln!("Remote datagrams: {count}, matching service questions: {matching}");
        assert!(matching > 0, "no matching question in this interval");
    }
    #[test]
    fn compressed_names_are_bounded() {
        let mut b = vec![0; 12];
        b.extend(b"\x02pc\x05local\0\xc0\x0c");
        let mut cursor = 12;
        assert_eq!(read_name(&b, &mut cursor).as_deref(), Some("pc.local"));
        assert_eq!(read_name(&b, &mut cursor).as_deref(), Some("pc.local"));
        assert_eq!(cursor, b.len());
        for tail in [
            b"\xc0\x0c".as_slice(),
            b"\xc0",
            b"\x01x\xc0\x0c",
            b"\xff",
            b"\x02p",
        ] {
            b.truncate(12);
            b.extend(tail);
            assert!(read_name(&b, &mut 12).is_none());
        }
    }
}
