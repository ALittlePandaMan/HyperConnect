//! Bind explicitly to the selected interface. No route or adapter changes.
use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
};
use tokio::net::{TcpSocket, UdpSocket};
pub async fn bind_udp_to_local(ip: Ipv4Addr) -> io::Result<UdpSocket> {
    UdpSocket::bind((ip, 0)).await
}
pub fn bind_tcp_to_local(ip: Ipv4Addr) -> io::Result<TcpSocket> {
    let s = TcpSocket::new_v4()?;
    s.bind(SocketAddr::from((ip, 0)))?;
    Ok(s)
}
pub fn interface_index_for_ipv4(ip: Ipv4Addr) -> Option<u32> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|i| i.ip() == ip)?
        .index
}
