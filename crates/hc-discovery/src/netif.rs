//! Safe active network interface enumeration using `windows-sys` ABI types
//! (replacing hand-written byte offsets flagged in Q06).

use std::io;
use std::net::{IpAddr, Ipv4Addr};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceKind {
    Ethernet,
    Wifi,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalInterface {
    pub id: String,
    pub kind: InterfaceKind,
    pub ipv4_addrs: Vec<Ipv4Addr>,
    pub all_addrs: Vec<IpAddr>,
}

pub fn is_eligible_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_loopback() && !ip.is_multicast()
}

#[cfg(windows)]
pub fn enumerate_active_interfaces() -> io::Result<Vec<LocalInterface>> {
    use std::net::Ipv6Addr;
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses, IF_TYPE_ETHERNET_CSMACD, IF_TYPE_IEEE80211, IP_ADAPTER_ADDRESSES_LH,
        IP_ADAPTER_UNICAST_ADDRESS_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6};

    let mut size: u32 = 16 * 1024;
    // Backing buffer of `u64` guarantees 8-byte alignment for `IP_ADAPTER_ADDRESSES_LH`.
    let mut words: Vec<u64> = vec![0; (size as usize).div_ceil(8)];

    for _ in 0..4 {
        let rc = unsafe {
            // SAFETY: `words` is 8-byte aligned and writable for `words.len() * 8 >= size` bytes.
            GetAdaptersAddresses(
                0, // AF_UNSPEC so we collect both IPv4 & IPv6 local addresses for self-origin checks.
                GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER,
                core::ptr::null_mut(),
                words.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut size,
            )
        };
        if rc == ERROR_BUFFER_OVERFLOW {
            words.resize((size as usize).div_ceil(8), 0);
            continue;
        }
        if rc != NO_ERROR {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }

        let buf_start = words.as_ptr() as usize;
        let buf_end = buf_start + (size as usize).min(words.len() * 8);
        let mut out = Vec::new();
        let mut ptr = words.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        let mut adapter_hops = 0usize;

        while !ptr.is_null() && adapter_hops < 256 {
            adapter_hops += 1;
            let addr = ptr as usize;
            let Some(struct_end) =
                addr.checked_add(core::mem::size_of::<IP_ADAPTER_ADDRESSES_LH>())
            else {
                break;
            };
            if addr < buf_start
                || struct_end > buf_end
                || !addr.is_multiple_of(core::mem::align_of::<IP_ADAPTER_ADDRESSES_LH>())
            {
                break;
            }
            // SAFETY: pointer lies within `[buf_start, buf_end)` and satisfies alignment.
            let adapter = unsafe { &*ptr };
            if adapter.OperStatus == IfOperStatusUp {
                let if_index = unsafe { adapter.Anonymous1.Anonymous.IfIndex };
                let mut ipv4_addrs = Vec::new();
                let mut all_addrs = Vec::new();
                let mut ua_ptr = adapter.FirstUnicastAddress;
                let mut ua_hops = 0usize;

                while !ua_ptr.is_null() && ua_hops < 256 {
                    ua_hops += 1;
                    let ua_addr = ua_ptr as usize;
                    let Some(ua_end) =
                        ua_addr.checked_add(core::mem::size_of::<IP_ADAPTER_UNICAST_ADDRESS_LH>())
                    else {
                        break;
                    };
                    if ua_addr < buf_start
                        || ua_end > buf_end
                        || !ua_addr
                            .is_multiple_of(core::mem::align_of::<IP_ADAPTER_UNICAST_ADDRESS_LH>())
                    {
                        break;
                    }
                    // SAFETY: `ua_ptr` is within `[buf_start, buf_end)`.
                    let ua = unsafe { &*ua_ptr };
                    let sa_ptr = ua.Address.lpSockaddr;
                    let sa_len = ua.Address.iSockaddrLength as isize;
                    if !sa_ptr.is_null() && sa_len > 0 {
                        let sa_addr = sa_ptr as usize;
                        if let Some(sa_end) = sa_addr.checked_add(sa_len as usize)
                            && sa_addr >= buf_start
                            && sa_end <= buf_end
                        {
                            // SAFETY: verified `sa_ptr..sa_end` is inside the adapter buffer.
                            let family = unsafe { (*sa_ptr).sa_family };
                            if family == AF_INET
                                && (sa_len as usize) >= core::mem::size_of::<SOCKADDR_IN>()
                                && sa_addr.is_multiple_of(core::mem::align_of::<SOCKADDR_IN>())
                            {
                                // SAFETY: bounds and alignment verified above.
                                let sin = unsafe { &*sa_ptr.cast::<SOCKADDR_IN>() };
                                let raw = unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes();
                                let ip = Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]);
                                all_addrs.push(IpAddr::V4(ip));
                                if is_eligible_ipv4(ip) && !ipv4_addrs.contains(&ip) {
                                    ipv4_addrs.push(ip);
                                }
                            } else if family == AF_INET6
                                && (sa_len as usize) >= core::mem::size_of::<SOCKADDR_IN6>()
                                && sa_addr.is_multiple_of(core::mem::align_of::<SOCKADDR_IN6>())
                            {
                                // SAFETY: bounds and alignment verified above.
                                let sin6 = unsafe { &*sa_ptr.cast::<SOCKADDR_IN6>() };
                                let bytes = unsafe { sin6.sin6_addr.u.Byte };
                                all_addrs.push(IpAddr::V6(Ipv6Addr::from(bytes)));
                            }
                        }
                    }
                    ua_ptr = ua.Next;
                }

                if !ipv4_addrs.is_empty() {
                    out.push(LocalInterface {
                        id: format!("if{if_index}"),
                        kind: match adapter.IfType {
                            IF_TYPE_ETHERNET_CSMACD => InterfaceKind::Ethernet,
                            IF_TYPE_IEEE80211 => InterfaceKind::Wifi,
                            _ => InterfaceKind::Other,
                        },
                        ipv4_addrs,
                        all_addrs,
                    });
                }
            }
            ptr = adapter.Next;
        }
        return Ok(out);
    }

    Err(io::Error::other(
        "GetAdaptersAddresses kept overflowing after retries",
    ))
}

#[cfg(not(windows))]
pub fn enumerate_active_interfaces() -> io::Result<Vec<LocalInterface>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "interface enumeration is currently implemented for Windows",
    ))
}
