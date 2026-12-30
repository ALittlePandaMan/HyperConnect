//! WFD sink. Negotiation adapted from HyperClix v1.1.0 (MIT, Copyright (c)
//! 2026 linglitel, see THIRD_PARTY_NOTICES.md). Only the verified peer is dialled.
use super::{audio, rtsp::*, trace, ts};
use anyhow::{Context, Result, ensure};
use hc_mirror::LatestFrame;
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    net::{TcpSocket, TcpStream, UdpSocket},
    sync::{Notify, mpsc},
    time::{Instant, timeout},
};

struct Sink {
    url: String,
    port: u16,
    sequence: u32,
    sent: BTreeMap<u32, String>,
    session: Option<String>,
    setup: bool,
    playing: bool,
    last_key: Option<Instant>,
}
impl Sink {
    fn parameters(&self, body: &str) -> String {
        let mut reply = String::new();
        // libmirror formats three codec bitmasks in PCM/AAC/AC3 order.
        // Use AAC at 48 kHz, as HyperClix does. HyperOS can advertise a
        // PCM PID yet send no payload on that PID on the LAN projection.
        for line in body.lines() {
            let name = line.split(':').next().unwrap_or_default().trim();
            let value = match name {
                "wfd_audio_codecs" => "AAC 00000001 00",
                "wfd_audio_codecs_v2" => "0 2 0",
                "wfd_video_formats" => {
                    "28 00 03 1f 00000020 00000000 00000000 00 0000 0000 00 none none"
                }
                "wfd_client_rtp_ports" => &format!("RTP/AVP/UDP;unicast {} 0 mode=play", self.port),
                "wfd_connector_type" => "05",
                "wfd_coupled_sink" => "00 none",
                "wfd_uibc_setting" => "disable",
                "wfd_content_protection"
                | "wfd_display_edid"
                | "wfd_uibc_capability"
                | "wfd_standby_resume_capability"
                | "wfd_3d_video_formats" => "none",
                _ => continue,
            };
            reply.push_str(&format!("{name}: {value}\r\n"));
            if reply.len() > 8192 {
                break;
            }
        }
        reply
    }
    async fn keyframe(&mut self, socket: &mut TcpStream) -> Result<()> {
        if !self.playing
            || self
                .last_key
                .is_some_and(|v| v.elapsed() < Duration::from_secs(1))
        {
            return Ok(());
        }
        self.last_key = Some(Instant::now());
        self.sequence = self.sequence.checked_add(1).context("sequence")?;
        rtsp_send(
            socket,
            &format!("SET_PARAMETER {} RTSP/1.0", self.url),
            &[
                ("CSeq", self.sequence.to_string()),
                ("Session", self.session.clone().context("no session")?),
            ],
            "wfd_idr_request\r\n",
        )
        .await
    }
    async fn handle(&mut self, socket: &mut TcpStream, m: RtspMessage) -> Result<bool> {
        let seq = m
            .headers
            .get("cseq")
            .context("missing sequence")?
            .parse::<u32>()?;
        let mut start = m.start.split_whitespace();
        match start.next().unwrap_or_default() {
            "RTSP/1.0" => {
                let Some(method) = self.sent.remove(&seq) else {
                    return Ok(true);
                };
                ensure!(start.next() == Some("200"), "RTSP rejected");
                if method == "SETUP" {
                    let id = m
                        .headers
                        .get("session")
                        .and_then(|v| v.split(';').next())
                        .context("missing session")?
                        .trim();
                    ensure!(
                        !id.is_empty()
                            && id.len() < 256
                            && id.bytes().all(|b| b.is_ascii_graphic()),
                        "invalid session"
                    );
                    self.session = Some(id.to_owned());
                    rtsp_request(
                        socket,
                        &mut self.sequence,
                        &mut self.sent,
                        "PLAY",
                        &self.url,
                        vec![("Session", id.to_owned())],
                    )
                    .await?;
                } else if method == "PLAY" {
                    trace("cast_play");
                    self.playing = true;
                    self.keyframe(socket).await?;
                }
            }
            "OPTIONS" => {
                rtsp_ok(
                    socket,
                    seq.to_string(),
                    &[(
                        "Public",
                        "org.wfa.wfd1.0, OPTIONS, GET_PARAMETER, SET_PARAMETER".into(),
                    )],
                    "",
                )
                .await?;
                if self.sequence == 0 {
                    rtsp_request(
                        socket,
                        &mut self.sequence,
                        &mut self.sent,
                        "OPTIONS",
                        "*",
                        vec![("Require", "org.wfa.wfd1.0".into())],
                    )
                    .await?;
                }
            }
            "GET_PARAMETER" => {
                rtsp_ok(socket, seq.to_string(), &[], &self.parameters(&m.body)).await?
            }
            "SET_PARAMETER" => {
                let mut trigger = None;
                for (k, v) in m.body.lines().filter_map(|l| l.split_once(':')) {
                    match k.trim() {
                        "wfd_presentation_URL" if !self.setup => {
                            let url = v.split_whitespace().next().context("empty url")?;
                            ensure!(
                                url.starts_with("rtsp://")
                                    && url.len() < 1024
                                    && url.bytes().all(|b| b.is_ascii_graphic()),
                                "invalid url"
                            );
                            self.url = url.into();
                        }
                        "wfd_audio_codecs_v2" => trace(
                            match (v.split_whitespace().next(), v.split_whitespace().nth(1)) {
                                (Some("0"), Some("1")) => "cast_audio_v2_pcm48",
                                (Some("1"), Some("1")) => "cast_audio_v2_aac48",
                                (Some("2"), _) => "cast_audio_v2_2",
                                _ => "cast_audio_v2_other",
                            },
                        ),
                        "wfd_audio_codecs" => trace(match v.split_whitespace().next() {
                            Some("AAC") => "cast_audio_legacy_aac",
                            Some("LPCM") => "cast_audio_legacy_lpcm",
                            Some("none") => "cast_audio_none",
                            _ => "cast_audio_other",
                        }),
                        "wfd_trigger_method" => trigger = Some(v.trim()),
                        _ => {}
                    }
                }
                rtsp_ok(socket, seq.to_string(), &[], "").await?;
                if trigger == Some("TEARDOWN") {
                    return Ok(false);
                }
                if trigger == Some("SETUP") && !self.setup {
                    self.setup = true;
                    trace("cast_setup");
                    rtsp_request(
                        socket,
                        &mut self.sequence,
                        &mut self.sent,
                        "SETUP",
                        &self.url,
                        vec![(
                            "Transport",
                            format!(
                                "RTP/AVP/UDP;unicast;client_port={}-{}",
                                self.port,
                                self.port + 1
                            ),
                        )],
                    )
                    .await?;
                }
            }
            method => {
                rtsp_ok(socket, seq.to_string(), &[], "").await?;
                if method == "TEARDOWN" {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

async fn pair(local: Ipv4Addr) -> Result<(UdpSocket, UdpSocket)> {
    for _ in 0..48 {
        let rtp = UdpSocket::bind((local, 0)).await?;
        let port = rtp.local_addr()?.port();
        if port % 2 == 0
            && let Ok(rtcp) = UdpSocket::bind((local, port + 1)).await
        {
            return Ok((rtp, rtcp));
        }
    }
    anyhow::bail!("RTP port pair unavailable")
}

pub(super) async fn receive(
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
    slot: Arc<LatestFrame>,
    audio: audio::Track,
    first_frame: Arc<Notify>,
    refresh: Arc<Notify>,
) -> &'static str {
    match stream(local, peer, port, slot, audio, first_frame, refresh).await {
        Ok(()) => "投屏已结束。",
        Err(_) => {
            trace("cast_video_failed");
            "未能接收投屏画面，请检查局域网连接和防火墙设置。"
        }
    }
}
async fn stream(
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
    slot: Arc<LatestFrame>,
    mut audio: audio::Track,
    first_frame: Arc<Notify>,
    refresh: Arc<Notify>,
) -> Result<()> {
    ensure!(
        !peer.is_unspecified()
            && !peer.is_multicast()
            && !peer.is_loopback()
            && !peer.is_broadcast()
            && local != peer,
        "peer"
    );
    let (rtp, rtcp) = pair(local).await?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SOL_SOCKET, setsockopt};
        // Absorb keyframe bursts while the RTSP handler is servicing the peer.
        let bytes = (2_i32 * 1024 * 1024).to_ne_bytes();
        // SAFETY: the socket and input buffer remain live through this call.
        if unsafe {
            setsockopt(
                rtp.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_RCVBUF,
                bytes.as_ptr(),
                4,
            )
        } != 0
        {
            trace("cast_default_receive_buffer");
        }
    }
    let tcp = TcpSocket::new_v4()?;
    tcp.bind((local, 0).into())?;
    let mut socket = timeout(Duration::from_secs(8), tcp.connect((peer, port).into())).await??;
    socket.set_nodelay(true)?;
    trace("cast_rtsp");
    let mut sink = Sink {
        url: format!("rtsp://{peer}:{port}/wfd1.0/streamid=0"),
        port: rtp.local_addr()?.port(),
        sequence: 0,
        sent: BTreeMap::new(),
        session: None,
        setup: false,
        playing: false,
        last_key: None,
    };
    let (tx, mut rx) = mpsc::channel(6);
    let generation = slot.reset(true);
    let (ready, mut first) = tokio::sync::oneshot::channel();
    let mut worker = tokio::task::spawn_blocking(move || {
        let mut ready = Some(ready);
        let result =
            hc_mirror::decoder::video::decode(std::iter::from_fn(|| rx.blocking_recv()), |frame| {
                if slot.publish(generation, frame).is_ok()
                    && let Some(ready) = ready.take()
                {
                    trace("cast_decoded");
                    let _ = ready.send(());
                }
            });
        if result.is_err() {
            trace("cast_decoder_failed")
        }
    });
    let mut control = vec![0; 16384];
    let mut pending = Vec::new();
    let mut packet = vec![0; 65536];
    let mut report = [0u8; 2048];
    let mut video = ts::Video::default();
    let mut seq = None::<u16>;
    let mut have_frame = false;
    let mut have_pes = false;
    let mut endpoint = None;
    let mut other_rtp = false;
    let mut other_port = false;
    let mut deadline = Instant::now() + Duration::from_secs(22);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _=&mut worker=>anyhow::bail!("decoder stopped"),
            _=refresh.notified()=>{
                // An unchanged desktop may not generate another picture after
                // unlocking. Request a fresh IDR, never reuse the locked frame.
                sink.keyframe(&mut socket).await?;
            }
            decoded=&mut first,if !have_frame=>{
                decoded?;
                have_frame=true;
                first_frame.notify_one();
            }
            _=tick.tick()=>{
                ensure!(Instant::now()<deadline,"no video");
                if !have_frame || video.recovering {sink.keyframe(&mut socket).await?;}
            }
            n=socket.read(&mut control)=>{
                let n=n?;
                if n==0 {return Ok(())}
                pending.extend_from_slice(&control[..n]);
                while let Some(msg)=parse_rtsp(&mut pending)?{
                    if !timeout(Duration::from_secs(4),sink.handle(&mut socket,msg)).await??{return Ok(())}
                }
                if sink.playing && have_frame{deadline=Instant::now()+Duration::from_secs(60);}
            }
            received=rtcp.recv_from(&mut report)=>{
                let (n,from)=received?;
                if from.ip()==IpAddr::V4(peer) && n>=8 && report[1]==200 {
                    let _=rtcp.send_to(&[0x80,201,0,1,0x48,0x43,0x52,0x53],from).await;
                }
            }
            received=rtp.recv_from(&mut packet)=>{
                let (n,from)=received?;
                if from.ip()!=IpAddr::V4(peer) || !sink.setup {continue}
                if endpoint.is_some_and(|addr|addr!=from) {
                    if !other_port {trace("cast_other_rtp_port");other_port=true;}
                    continue;
                }
                let Some((id,data))=ts::rtp(&packet[..n]) else {
                    if !other_rtp && n>=12 && packet[0]>>6==2 {
                        trace("cast_non_ts_rtp");other_rtp=true;
                    }
                    continue
                };
                if endpoint.is_none(){trace("cast_rtp");endpoint=Some(from);}
                if let Some(prev)=seq {
                    let gap=id.wrapping_sub(prev);
                    if gap==0 || gap>32768 {continue}
                    if gap!=1 {video.drop_partial();audio.drop_partial();}
                }
                seq=Some(id);
                if have_frame {deadline=Instant::now()+Duration::from_secs(60);}
                let recovering=video.recovering;
                for ts in data.as_chunks::<188>().0{
                    audio.push(ts);
                    if audio.is_audio_packet(ts) {continue;}
                    video.push(ts,|bytes|{
                        if !have_pes{trace("cast_pes");have_pes=true;}
                        tx.try_send(bytes).is_ok()
                    });
                }
                if std::mem::take(&mut video.lost) && video.recovering {
                    if !recovering {trace("cast_wait_for_idr");}
                    sink.keyframe(&mut socket).await?
                }
            }
        }
    }
}

#[test]
fn selects_one_native_audio_capability() {
    let sink = Sink {
        url: String::new(),
        port: 1234,
        sequence: 0,
        sent: BTreeMap::new(),
        session: None,
        setup: false,
        playing: false,
        last_key: None,
    };
    assert_eq!(
        sink.parameters("wfd_audio_codecs\r\nwfd_audio_codecs_v2\r\n"),
        "wfd_audio_codecs: AAC 00000001 00\r\nwfd_audio_codecs_v2: 0 2 0\r\n"
    );
    assert_eq!(
        sink.parameters("wfd_audio_codecs"),
        "wfd_audio_codecs: AAC 00000001 00\r\n"
    );
    assert!(!sink.parameters("wfd_client_rtp_ports").contains("audio"));
}
