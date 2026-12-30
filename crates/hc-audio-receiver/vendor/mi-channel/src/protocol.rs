//! HyperConnect adapter for the command interface required by MiAirPlay.
//! Only one complete record is submitted on each outgoing write.
use std::fmt;
#[derive(Debug)]
pub struct ProtocolError(pub String);
impl fmt::Display for ProtocolError {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.write_str(&self.0)
    }
}
impl std::error::Error for ProtocolError {}

#[derive(Debug, Clone, Copy)]
#[repr(u16)]
pub enum Command {
    SafetyInfo = 0x1400,
    SafetyInfoAck = 0x1401,
    SafetyAuth = 0x1402,
    SafetyAuthAck = 0x1403,
    OpenAck = 1,
    PauseAck = 5,
    ResumeAck = 7,
    SetVolumeAck = 13,
    GetVolumeAck = 15,
    GetPositionAck = 17,
    SetMediaInfoAck = 19,
    GetMediaInfoAck = 21,
    HeartbeatAck = 27,
    GetStateAck = 29,
    GetDeviceInfoAck = 31,
    Notify = 34,
    GetMirrorModeAck = 53,
    SetPlaySourceAck = 65,
    SetPositionAck = 87,
    SetLocalDeviceInfoAck = 89,
    SetMediaStateAck = 95,
    CapabilityAck = 0x417,
}
impl Command {
    pub fn from_u16(n: u16) -> Option<Self> {
        use Command::*;
        [
            OpenAck,
            PauseAck,
            ResumeAck,
            SetVolumeAck,
            GetVolumeAck,
            GetPositionAck,
            SetMediaInfoAck,
            GetMediaInfoAck,
            HeartbeatAck,
            GetStateAck,
            GetDeviceInfoAck,
            Notify,
            GetMirrorModeAck,
            SetPlaySourceAck,
            SetPositionAck,
            SetLocalDeviceInfoAck,
            SetMediaStateAck,
            CapabilityAck,
        ]
        .into_iter()
        .find(|c| *c as u16 == n)
    }
}
#[derive(Clone, Debug)]
pub struct CommandFrame {
    pub command: u16,
    pub sequence: u16,
    pub payload: Vec<u8>,
}
#[derive(Default)]
pub struct CommandFrameBuffer {
    _private: (),
}
impl CommandFrameBuffer {
    pub fn feed(&mut self, packet: &[u8]) -> Result<Vec<CommandFrame>, ProtocolError> {
        if packet.len() < 9
            || packet[0] != 36
            || packet.len() > 65545
            || u32::from_be_bytes(packet[5..9].try_into().unwrap()) as usize != packet.len() - 9
        {
            return Err(ProtocolError("invalid local command frame".into()));
        }
        Ok(vec![CommandFrame {
            command: u16::from_be_bytes([packet[1], packet[2]]),
            sequence: u16::from_be_bytes([packet[3], packet[4]]),
            payload: packet[9..].to_vec(),
        }])
    }
}
pub fn encode_command(cmd: Command, seq: u16, data: &[u8]) -> Result<Vec<u8>, ProtocolError> {
    if data.len() > 65536 {
        return Err(ProtocolError("outbound message too large".into()));
    }
    let mut encoded = Vec::with_capacity(9 + data.len());
    encoded.push(36);
    encoded.extend((cmd as u16).to_be_bytes());
    encoded.extend(seq.to_be_bytes());
    encoded.extend((data.len() as u32).to_be_bytes());
    encoded.extend(data);
    Ok(encoded)
}
