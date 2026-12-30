use hc_audio_receiver::{Endpoint, Receiver};
use std::{
    io::Read,
    net::{Ipv4Addr, TcpStream, UdpSocket},
    time::Duration,
};

fn endpoint() -> Endpoint {
    Endpoint {
        local: Ipv4Addr::LOCALHOST,
        phone: Ipv4Addr::LOCALHOST,
        interface_mac: [2, 7, 8, 9, 10, 11],
        instance: "lab9t20013".into(),
        id_hash: *b"abC",
        computer_name: "测试电脑".into(),
    }
}
fn question() -> Vec<u8> {
    let mut q = vec![0x12, 0x34, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    q.extend(b"\x0b_mi-connect\x04_udp\x05local\0\0\x0c\x80\x01");
    q
}
fn client() -> UdpSocket {
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    udp
}
#[test]
fn discovery_and_tcp_use_same_listener() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut server = Receiver::loopback(endpoint()).unwrap();
    let (dns, ctrl) = server.ports().unwrap();
    let udp = client();
    udp.send_to(&question(), (Ipv4Addr::LOCALHOST, dns))
        .unwrap();
    let mut buf = [0; 1400];
    for _ in 0..4 {
        assert!(server.poll().unwrap().is_none());
        if let Ok(n) = udp.recv(&mut buf) {
            assert_eq!(&buf[..8], &[0x12, 0x34, 0x84, 0, 0, 1, 0, 4]);
            let [a, b] = ctrl.to_be_bytes();
            let txt = format!("appsData={}", STANDARD.encode([0x81, 0, 4, 4, 0x83, a, b]));
            for field in [
                &txt[..],
                "name=测试电脑",
                "dev=4",
                "apps=[5]",
                "mac=AgcICQoL",
            ] {
                assert!(buf[..n].windows(field.len()).any(|v| v == field.as_bytes()));
            }
            let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, ctrl)).unwrap();
            let mut accepted = None;
            for _ in 0..100 {
                accepted = server.poll().unwrap();
                if accepted.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(
                accepted.unwrap().peer_addr().unwrap(),
                tcp.local_addr().unwrap()
            );
            drop(server);
            let address = (Ipv4Addr::LOCALHOST, dns);
            for _ in 0..50 {
                match UdpSocket::bind(address) {
                    Ok(_) => return,
                    Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            UdpSocket::bind(address).unwrap();
            return;
        }
    }
    panic!("discovery response timed out")
}
#[test]
fn no_response_or_control_for_other_phone() {
    let mut ep = endpoint();
    ep.phone = Ipv4Addr::new(127, 0, 0, 2);
    let mut receiver = Receiver::loopback(ep).unwrap();
    let (dns, ctrl) = receiver.ports().unwrap();
    let udp = client();
    udp.send_to(&question(), (Ipv4Addr::LOCALHOST, dns))
        .unwrap();
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, ctrl)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    for _ in 0..10 {
        assert!(receiver.poll().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(2));
    }
    match stream.read(&mut [0; 1]) {
        Ok(0) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => {}
        other => panic!("foreign connection was not closed: {other:?}"),
    }
    assert!(udp.recv(&mut [0; 512]).is_err());
}
#[test]
fn malformed_identity_cannot_publish() {
    let mut ep = endpoint();
    ep.instance = "bad.local".to_owned();
    assert!(Receiver::loopback(ep).is_err());
    let mut ep = endpoint();
    ep.computer_name = "台".repeat(100);
    assert!(Receiver::loopback(ep).is_err());
    let mut ep = endpoint();
    ep.local = Ipv4Addr::new(10, 0, 0, 2);
    assert!(Receiver::loopback(ep).is_err());
}

#[test]
fn device_info_uses_byte_lengths_and_same_pc_name() {
    let ep = endpoint();
    let data = ep.device_info().unwrap();
    let len = u32::from_be_bytes([0, data[0], data[1], data[2]]) as usize;
    assert_eq!(len, data.len() - 3);
    let mut cursor = 3;
    let mut properties = std::collections::BTreeMap::new();
    while cursor < data.len() {
        let size = usize::from(data[cursor]);
        cursor += 1;
        let key = std::str::from_utf8(&data[cursor..cursor + size]).unwrap();
        cursor += size;
        assert_eq!(data[cursor], 12);
        let n = usize::from(u16::from_be_bytes([data[cursor + 1], data[cursor + 2]]));
        cursor += 3;
        properties.insert(key, std::str::from_utf8(&data[cursor..cursor + n]).unwrap());
        cursor += n;
    }
    assert_eq!(properties["name"], ep.computer_name);
    assert_eq!(properties["deviceType"], "3");
    assert_eq!(properties["mirrorMode"], "2");
}
