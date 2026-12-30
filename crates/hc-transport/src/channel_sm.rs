//! `ChannelProto` port-negotiation state machine matching `p1-protocol-facts.md` K01 & P07-P09.

use hc_protocol::{
    ChannelBusinessHeader, ChannelMsgKind, RequestOfPeerPort, RequestOfReleasePeerPort,
    ResponseOfPeerPort,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ChannelState {
    #[default]
    Idle,
    RequestSent,
    WaitingPeerPort,
    Ready {
        peer_port: u16,
    },
    TimedOut,
    Failed,
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelEvent {
    StartRequest { channel_id: i64, request_param: i64 },
    ReceivedResponse(ResponseOfPeerPort),
    Timeout,
    Release { channel_id: i64, param: i64 },
}

#[derive(Debug, Default)]
pub struct PortNegotiator {
    pub state: ChannelState,
    pending_id: Option<i64>,
}

impl PortNegotiator {
    pub fn new() -> Self {
        Self {
            state: ChannelState::Idle,
            pending_id: None,
        }
    }

    pub fn build_port_request_frame(
        &mut self,
        channel_id: i64,
        request_param: i64,
        meta_4: Option<Vec<u8>>,
        meta_5: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, hc_protocol::channel::ChannelHeaderError> {
        let req = RequestOfPeerPort {
            field_1: Some(channel_id),
            field_2: Some(1),
            field_3: Some(request_param),
            field_4: meta_4,
            field_5: meta_5,
            unknown_fields: Vec::new(),
        };
        let body = req.encode();
        let frame = ChannelBusinessHeader::zero_ext(ChannelMsgKind::Request).encode_frame(&body)?;
        self.state = ChannelState::WaitingPeerPort;
        self.pending_id = Some(channel_id);
        Ok(frame)
    }

    pub fn handle_server_port_request(
        &mut self,
        frame: &[u8],
        local_port: u16,
        server_id: i64,
        extra_7: Option<Vec<u8>>,
    ) -> Result<Vec<u8>, String> {
        let (hdr, body) = ChannelBusinessHeader::decode_frame(frame).map_err(|e| e.to_string())?;
        if hdr.kind != ChannelMsgKind::Request {
            return Err("expected Request header kind".into());
        }
        if local_port == 0 {
            self.state = ChannelState::Failed;
            return Err("refusing zero port response (K01/P08)".into());
        }
        let req = RequestOfPeerPort::decode(body).map_err(|e| e.to_string())?;
        let resp = ResponseOfPeerPort {
            field_1: req.field_1,
            field_2: Some(server_id),
            port_field_3: Some(i64::from(local_port)),
            field_4: Some(0),
            field_5: Some(1),
            field_6: Some(0),
            field_7: extra_7,
            unknown_fields: Vec::new(),
        };
        let out = ChannelBusinessHeader::zero_ext(ChannelMsgKind::Response)
            .encode_frame(&resp.encode())
            .map_err(|e| e.to_string())?;
        self.state = ChannelState::Ready {
            peer_port: local_port,
        };
        Ok(out)
    }

    pub fn handle_port_response_frame(&mut self, frame: &[u8]) -> Result<u16, String> {
        let (hdr, body) = ChannelBusinessHeader::decode_frame(frame).map_err(|e| e.to_string())?;
        if hdr.kind != ChannelMsgKind::Response {
            return Err("expected Response header kind".into());
        }
        let resp = ResponseOfPeerPort::decode(body).map_err(|e| e.to_string())?;
        if self.state != ChannelState::WaitingPeerPort
            || self.pending_id.is_none()
            || self.pending_id != resp.field_1
        {
            return Err("late or unrelated channel response".into());
        }
        let Some(port_i64) = resp.port_field_3 else {
            self.state = ChannelState::Failed;
            return Err("missing port field 3 in ResponseOfPeerPort".into());
        };
        let Ok(port) = u16::try_from(port_i64) else {
            self.state = ChannelState::Failed;
            return Err("port out of u16 range".into());
        };
        if port == 0 {
            self.state = ChannelState::Failed;
            return Err("peer returned zero port".into());
        }
        self.state = ChannelState::Ready { peer_port: port };
        Ok(port)
    }

    pub fn on_timeout(&mut self) {
        if matches!(
            self.state,
            ChannelState::RequestSent | ChannelState::WaitingPeerPort
        ) {
            self.state = ChannelState::TimedOut;
        }
    }

    pub fn build_release_frame(
        &mut self,
        channel_id: i64,
        param_2: i64,
        param_3: i64,
    ) -> Result<Vec<u8>, hc_protocol::channel::ChannelHeaderError> {
        let msg = RequestOfReleasePeerPort {
            field_1: Some(channel_id),
            field_2: Some(param_2),
            field_3: Some(param_3),
            unknown_fields: Vec::new(),
        };
        let frame =
            ChannelBusinessHeader::zero_ext(ChannelMsgKind::Request).encode_frame(&msg.encode())?;
        self.state = ChannelState::Released;
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_negotiation_happy_timeout_and_release() {
        let mut client = PortNegotiator::new();
        let mut server = PortNegotiator::new();
        let req = client
            .build_port_request_frame(42, 7, Some(b"a".to_vec()), Some(b"b".to_vec()))
            .unwrap();
        assert_eq!(client.state, ChannelState::WaitingPeerPort);

        let resp = server
            .handle_server_port_request(&req, 45001, 9, Some(b"cap".to_vec()))
            .unwrap();
        assert_eq!(server.state, ChannelState::Ready { peer_port: 45001 });

        let port = client.handle_port_response_frame(&resp).unwrap();
        assert_eq!(port, 45001);
        assert_eq!(client.state, ChannelState::Ready { peer_port: 45001 });

        let _rel = client.build_release_frame(42, 1, 0).unwrap();
        assert_eq!(client.state, ChannelState::Released);

        let mut timed = PortNegotiator::new();
        let _ = timed.build_port_request_frame(1, 0, None, None).unwrap();
        timed.on_timeout();
        assert_eq!(timed.state, ChannelState::TimedOut);
    }
}
