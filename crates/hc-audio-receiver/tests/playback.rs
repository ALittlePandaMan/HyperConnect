#![cfg(windows)]
use hc_audio_receiver::{
    control::{Frame, Protection},
    player::{Player, StreamToken},
};
use std::{
    io::{self, Cursor, Write},
    net::Ipv4Addr,
};

/// No LAN listener is created in these tests. The application boundary is
/// exercised with a local fixture and explicitly excluded from production.
struct TestPeer;
impl Protection for TestPeer {
    fn negotiate(&mut self, phone: Ipv4Addr, msg: Frame, _: &mut dyn Write) -> io::Result<bool> {
        assert!(phone.is_loopback());
        assert_eq!(msg.code, 0xff01);
        Ok(true)
    }
    fn open(&mut self, f: Frame) -> io::Result<Frame> {
        Ok(f)
    }
    fn seal(&mut self, f: Frame) -> io::Result<Frame> {
        Ok(f)
    }
}
fn message(code: u16, data: &[u8]) -> Frame {
    Frame {
        code,
        sequence: 101,
        payload: data.to_vec(),
    }
}
fn endpoint() -> hc_audio_receiver::Endpoint {
    hc_audio_receiver::Endpoint {
        phone: Ipv4Addr::LOCALHOST,
        local: Ipv4Addr::LOCALHOST,
        interface_mac: [2, 1, 1, 1, 1, 1],
        instance: "hc-lab".into(),
        id_hash: *b"abc",
        computer_name: "本地测试".into(),
    }
}
fn open() -> (Player<TestPeer>, StreamToken) {
    let mut player = Player::new(&endpoint(), TestPeer).unwrap();
    let mut responses = vec![];
    player
        .command(message(0xff01, b""), &mut responses)
        .unwrap();
    let token = player
        .command(
            message(0, b"wfd://127.0.0.1:7236?mirrorMode=1"),
            &mut responses,
        )
        .unwrap()
        .unwrap();
    assert_eq!(token.peer().port(), 7236);
    (player, token)
}

fn negotiation() -> String {
    let params = |seq: u8, body: &str| {
        format!(
            "SET_PARAMETER * RTSP/1.0\r\nCSeq: {seq}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    };
    let mut v =
        String::from("OPTIONS * RTSP/1.0\r\nCSeq: 7\r\n\r\nRTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n");
    v += &params(
        8,
        "wfd_audio_codecs: AAC 00000001 00\r\nwfd_client_rtp_ports: RTP/AVP/TCP\r\n",
    );
    v += &params(9, "wfd_trigger_method: SETUP\r\n");
    v += "RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: demo;timeout=60\r\n\r\n";
    v += "RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n";
    v
}

#[test]
#[ignore = "requires a Windows shared audio endpoint"]
fn prebuffer_to_wasapi_followed_by_reconnect() {
    let ts = include_bytes!("fixtures/silence.mpegts");
    assert!(ts.len().is_multiple_of(188));
    let mut media = vec![b'$', 0];
    media.extend(((12 + ts.len()) as u16).to_be_bytes());
    media.extend([0x80, 33]);
    media.extend([0; 10]);
    media.extend(ts);

    let (mut player, token) = open();
    let (mut replies, mut rtsp) = (vec![], vec![]);
    for part in media.chunks(29) {
        player.media(&token, part, &mut replies).unwrap();
    }
    assert!(replies.is_empty());
    assert_eq!(player.activity().unwrap().rendered_samples, 0);
    for part in negotiation().as_bytes().chunks(7) {
        player.rtsp(&token, part, &mut rtsp, &mut replies).unwrap();
    }
    assert!(
        String::from_utf8(rtsp)
            .unwrap()
            .contains("PLAY rtsp://127.0.0.1:7236/")
    );
    let stats = player.activity().unwrap();
    eprintln!("{stats:?}");
    assert!(stats.rendered_samples >= 4096);
    assert_eq!(stats.peak, 0);
    let mut notifications = Cursor::new(replies);
    for key in ["first-audiopcm", "state"] {
        let record = Frame::read_from(&mut notifications).unwrap();
        assert_eq!(record.code, 34);
        assert_eq!(&record.payload[1..key.len() + 1], key.as_bytes());
    }
    assert_eq!(
        notifications.position(),
        notifications.get_ref().len() as u64
    );
    player.command(message(0x1a, &[]), &mut vec![]).unwrap();
    assert!(!player.closed());
    player.command(message(2, &[]), &mut vec![]).unwrap();
    assert!(player.closed());
    assert!(player.media(&token, &media, &mut vec![]).is_err());
    let (mut second, active) = open();
    assert!(second.media(&token, &media, &mut vec![]).is_err());
    assert!(!second.closed());
    assert!(second.media(&active, &[0; 65537], &mut vec![]).is_err());
    assert!(second.closed());
}

#[test]
#[ignore = "writes only the separate Windows test process session level, then restores it"]
fn phone_level_round_trip() {
    let (mut player, _) = open();
    let read = |p: &mut Player<TestPeer>| {
        let mut out = vec![];
        p.command(message(14, &[]), &mut out).unwrap();
        let data = Frame::read_from(&out[..]).unwrap().payload;
        u32::from_be_bytes(data[1..].try_into().unwrap())
    };
    let old = read(&mut player);
    let probe = if old == 35 { 30u32 } else { 35 };
    player
        .command(message(12, &probe.to_be_bytes()), &mut vec![])
        .unwrap();
    let changed = read(&mut player);
    player
        .command(message(12, &old.to_be_bytes()), &mut vec![])
        .unwrap();
    assert_eq!(read(&mut player), old);
    assert_eq!(changed, probe);
}

#[test]
fn local_tcp_query_matches_discovery_identity() {
    use std::net::TcpStream;
    use std::time::Duration;
    let ep = endpoint();
    let mut listener = hc_audio_receiver::Receiver::loopback(ep.clone()).unwrap();
    let mut phone = TcpStream::connect((ep.local, listener.ports().unwrap().1)).unwrap();
    phone
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut wire = Vec::new();
    message(0xff01, b"").write_to(&mut wire).unwrap();
    message(0x1e, b"").write_to(&mut wire).unwrap();
    message(0x1a, b"").write_to(&mut wire).unwrap();
    for part in wire.chunks(5) {
        phone.write_all(part).unwrap()
    }
    let mut pc = (0..100)
        .find_map(|_| {
            let result = listener.poll().unwrap();
            if result.is_none() {
                std::thread::sleep(Duration::from_millis(2))
            }
            result
        })
        .unwrap();
    let mut player = Player::new(&ep, TestPeer).unwrap();
    for _ in 0..3 {
        let msg = Frame::read_from(&mut pc).unwrap();
        assert!(player.command(msg, &mut pc).unwrap().is_none());
    }
    let descriptor = Frame::read_from(&mut phone).unwrap();
    assert_eq!(descriptor.code, 0x1f);
    assert_eq!(descriptor.payload, ep.device_info().unwrap());
    assert_eq!(Frame::read_from(&mut phone).unwrap().code, 0x1b);
    assert!(player.activity().is_none());
}
