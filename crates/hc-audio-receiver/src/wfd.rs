//! Audio-only Wi-Fi Display negotiation over the phone's RTSP control socket.
use std::{
    io::{self, Write},
    net::SocketAddrV4,
};
const HEADER_LIMIT: usize = 8192;
const BODY_LIMIT: usize = 16384;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Phase {
    Waiting,
    Options,
    Configure,
    Setup,
    Play,
    Playing,
    Ended,
}

pub struct Wfd {
    buffer: Vec<u8>,
    phase: Phase,
    peer: SocketAddrV4,
    ready: bool,
    ports: Option<(u16, u16)>,
}
fn bad() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
struct Msg<'a> {
    method: &'a str,
    seq: u32,
    session: Option<&'a str>,
    body: &'a str,
    size: usize,
}

fn parse(data: &[u8]) -> io::Result<Option<Msg<'_>>> {
    let Some(i) = data.windows(4).position(|b| b == b"\r\n\r\n") else {
        return if data.len() > HEADER_LIMIT {
            Err(bad())
        } else {
            Ok(None)
        };
    };
    if i > HEADER_LIMIT {
        return Err(bad());
    }
    let header = std::str::from_utf8(&data[..i]).map_err(|_| bad())?;
    let mut lines = header.split("\r\n");
    let mut start = lines.next().ok_or_else(bad)?.split_ascii_whitespace();
    let method = start.next().ok_or_else(bad)?;
    let arg = start.next().ok_or_else(bad)?;
    if method == "RTSP/1.0" {
        if arg != "200" {
            return Err(bad());
        }
    } else if start.next() != Some("RTSP/1.0") {
        return Err(bad());
    }
    let (mut seq, mut len, mut session) = (None, None, None);
    for line in lines {
        let (key, value) = line.split_once(':').ok_or_else(bad)?;
        let v = value.trim();
        match key.to_ascii_lowercase().as_str() {
            "cseq" if seq.is_none() => seq = Some(v.parse::<u32>().map_err(|_| bad())?),
            "content-length" if len.is_none() => len = Some(v.parse::<usize>().map_err(|_| bad())?),
            "session" if session.is_none() => {
                let token = v.split(';').next().ok_or_else(bad)?;
                if token.is_empty()
                    || token.len() > 128
                    || !token
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                {
                    return Err(bad());
                }
                session = Some(token);
            }
            "cseq" | "content-length" | "session" | "transfer-encoding" => return Err(bad()),
            _ => {}
        }
    }
    let len = len.unwrap_or_default();
    if len > BODY_LIMIT {
        return Err(bad());
    }
    let size = i + 4 + len;
    if size > data.len() {
        return Ok(None);
    }
    let body = std::str::from_utf8(&data[i + 4..size]).map_err(|_| bad())?;
    Ok(Some(Msg {
        method,
        seq: seq.ok_or_else(bad)?,
        session,
        body,
        size,
    }))
}

impl Wfd {
    pub fn new(peer: SocketAddrV4) -> Self {
        Self {
            peer,
            buffer: vec![],
            phase: Phase::Waiting,
            ready: false,
            ports: None,
        }
    }
    pub fn set_ports(&mut self, image: u16, media: u16) -> io::Result<()> {
        if image == 0 || media == 0 || image == media || self.phase != Phase::Waiting {
            return Err(bad());
        }
        self.ports = Some((image, media));
        Ok(())
    }
    pub fn phase(&self) -> Phase {
        self.phase
    }
    pub fn push(&mut self, input: &[u8], out: &mut impl Write) -> io::Result<()> {
        for fragment in input.chunks(4096) {
            self.buffer.extend(fragment);
            while let Some(m) = parse(&self.buffer)? {
                if self.phase == Phase::Ended {
                    return Err(bad());
                }
                let id = m.seq;
                let mut reply = |extra: &str, body: &str| -> io::Result<()> {
                    write!(
                        out,
                        "RTSP/1.0 200 OK\r\nCSeq: {id}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                };
                match m.method {
                    "OPTIONS" => {
                        reply(
                            "Public: org.wfa.wfd1.0, OPTIONS, GET_PARAMETER, SET_PARAMETER, TEARDOWN\r\n",
                            "",
                        )?;
                        if self.phase == Phase::Waiting {
                            out.write_all(
                                b"OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nRequire: org.wfa.wfd1.0\r\n\r\n",
                            )?;
                            self.phase = Phase::Options;
                        }
                    }
                    "RTSP/1.0" => match (self.phase, id) {
                        (Phase::Options, 1) => self.phase = Phase::Configure,
                        (Phase::Setup, 2) => {
                            let sid = m.session.ok_or_else(bad)?;
                            write!(
                                out,
                                "PLAY rtsp://{}/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 3\r\nSession: {sid}\r\nRange: npt=now-\r\n\r\n",
                                self.peer
                            )?;
                            self.phase = Phase::Play;
                        }
                        (Phase::Play, 3) => self.phase = Phase::Playing,
                        _ => return Err(bad()),
                    },
                    "GET_PARAMETER" => {
                        let v2 = m.body.lines().any(|k| k.trim() == "wfd_audio_codecs_v2");
                        let mut body = String::new();
                        for key in m.body.lines().map(str::trim) {
                            match key {
                                "wfd_audio_codecs" if v2 => {}
                                "wfd_audio_codecs_v2" => {
                                    body.push_str("wfd_audio_codecs_v2: 15 3 3\r\n")
                                }
                                "wfd_video_formats"
                                | "wfd_video_bitrate"
                                | "wfd_video_enctype"
                                | "wfd_video_gamuttype"
                                | "wfd_current_video_info" => {
                                    body.push_str(key);
                                    body.push_str(": none\r\n");
                                }
                                "wfd_audio_codecs" => {
                                    body.push_str("wfd_audio_codecs: AAC 00000001 00\r\n")
                                }
                                "wfd_client_rtp_ports" => body.push_str(
                                    "wfd_client_rtp_ports: RTP/AVP/TCP;interleaved mode=play\r\n",
                                ),
                                _ => {}
                            }
                        }
                        reply(
                            if body.is_empty() {
                                ""
                            } else {
                                "Content-Type: text/parameters\r\n"
                            },
                            &body,
                        )?;
                    }
                    "SET_PARAMETER" => {
                        let mut trigger = None;
                        for (key, value) in m.body.lines().filter_map(|s| s.split_once(':')) {
                            let value = value.trim();
                            match key.trim() {
                                "wfd_audio_codecs_v2" => {
                                    let mut parts = value.split_whitespace();
                                    if !matches!(parts.next(), Some("15" | "1" | "2" | "3"))
                                        || parts.next().is_none()
                                    {
                                        return Err(io::ErrorKind::Unsupported.into());
                                    }
                                    self.ready = true;
                                }
                                "wfd_audio_codecs" => {
                                    if !value.split(',').any(|codec| {
                                        codec.split_whitespace().take(2).eq(["AAC", "00000001"])
                                    }) {
                                        return Err(io::ErrorKind::Unsupported.into());
                                    }
                                    self.ready = true;
                                }
                                "wfd_client_rtp_ports" if !value.starts_with("RTP/AVP/TCP") => {
                                    return Err(io::ErrorKind::Unsupported.into());
                                }
                                "wfd_trigger_method" => trigger = Some(value),
                                _ => {}
                            }
                        }
                        if trigger == Some("SETUP")
                            && (!self.ready || self.phase != Phase::Configure)
                        {
                            return Err(bad());
                        }
                        reply("", "")?;
                        match trigger {
                            Some("SETUP") => {
                                let extra = self
                                    .ports
                                    .map(|(image, media)| {
                                        format!(
                                            "MultiPort: image_port={image};multi_port={media}\r\n"
                                        )
                                    })
                                    .unwrap_or_default();
                                write!(
                                    out,
                                    "SETUP rtsp://{}/wfd1.0/streamid=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;interleaved=0-1\r\n{extra}\r\n",
                                    self.peer
                                )?;
                                self.phase = Phase::Setup;
                            }
                            Some("TEARDOWN") => self.phase = Phase::Ended,
                            _ => {}
                        }
                    }
                    "TEARDOWN" => {
                        reply("", "")?;
                        self.phase = Phase::Ended;
                    }
                    "TIME_OFFSET" => reply("", "")?,
                    _ => return Err(io::ErrorKind::Unsupported.into()),
                }
                self.buffer.drain(..m.size);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multi_port_v2_negotiation_with_fragmented_commands() {
        let mut conn = Wfd::new("127.0.0.1:7236".parse().unwrap());
        conn.set_ports(9931, 9932).unwrap();
        let mut output = vec![];
        let mut input = String::from(
            "OPTIONS * RTSP/1.0\r\nCSeq: 42\r\n\r\nRTSP/1.0 200 OK\r\nCSeq: 1\r\n\r\n",
        );
        for (seq, method, body) in [
            (
                43,
                "GET_PARAMETER",
                "wfd_audio_codecs\r\nwfd_audio_codecs_v2\r\nwfd_client_rtp_ports\r\n",
            ),
            (44, "SET_PARAMETER", "wfd_audio_codecs_v2: 15 3 3\r\n"),
            (45, "SET_PARAMETER", "wfd_trigger_method: SETUP\r\n"),
        ] {
            input.push_str(&format!(
                "{method} * RTSP/1.0\r\nCSeq: {seq}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ));
        }
        input.push_str("RTSP/1.0 200 OK\r\nCSeq: 2\r\nSession: session-2;timeout=60\r\n\r\nRTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n");
        for part in input.as_bytes().chunks(5) {
            conn.push(part, &mut output).unwrap();
        }
        let output = String::from_utf8(output).unwrap();
        assert_eq!(conn.phase(), Phase::Playing);
        assert!(output.contains("MultiPort: image_port=9931;multi_port=9932\r\n"));
        assert!(output.contains("wfd_audio_codecs_v2: 15 3 3\r\n"));
        assert!(!output.contains("wfd_audio_codecs: AAC"));
        assert!(output.contains("Session: session-2\r\n"));
    }

    #[test]
    fn bad_negotiation_never_starts_media() {
        for request in [
            "RTSP/1.0 200 OK\r\nCSeq: 3\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n",
            "OPTIONS * RTSP/1.0\r\nCSeq: 1\r\nContent-Length: 200000\r\n\r\n",
            "SET_PARAMETER * RTSP/1.0\r\nCSeq: 2\r\nContent-Length: 27\r\n\r\nwfd_trigger_method: SETUP\r\n",
        ] {
            let mut conn = Wfd::new("127.0.0.1:7236".parse().unwrap());
            assert!(
                conn.push(request.as_bytes(), &mut vec![]).is_err(),
                "{request}"
            );
            assert_eq!(conn.phase(), Phase::Waiting);
        }
    }
}
