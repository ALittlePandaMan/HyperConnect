#[derive(Debug, Clone, Copy, Default)]
pub struct WifiCapabilities {
    pub flags: u32,
}

impl WifiCapabilities {
    pub const SUPPORT_P2P_STATION_COEXIST: u32 = 1 << 6;
    pub const SUPPORT_P2P: u32 = 1 << 11;
    pub const SUPPORT_BAND_5G: u32 = 1 << 12;
    pub const SUPPORT_GO: u32 = 1 << 21;
    pub const SUPPORT_GC: u32 = 1 << 22;

    /// Standard PC Wi-Fi client profile capable of joining a phone SoftAP/GO as GC
    /// alongside an existing station or Ethernet connection.
    pub fn gc_capable() -> Self {
        Self {
            flags: Self::SUPPORT_P2P_STATION_COEXIST
                | Self::SUPPORT_P2P
                | Self::SUPPORT_BAND_5G
                | Self::SUPPORT_GO
                | Self::SUPPORT_GC,
        }
    }

    pub fn physical_proto(self) -> Vec<u8> {
        use prost::Message as _;
        crate::protocol::wire::lyra::WifiCapabilities {
            // Windows emits the enclosing field 10 even when the capability
            // value is zero, but omits fixed32 field 1 (micont_rtm 0x3651df).
            flags: (self.flags != 0).then_some(self.flags),
        }
        .encode_to_vec()
    }

    pub fn supports_gc(self) -> bool {
        self.flags & Self::SUPPORT_GC != 0
    }

    /// Windows PC hardware format, micont_rtm 2.0.6.644 0x7f927b.
    /// The driver GC and GO flags are not transport choices.
    pub(crate) fn pc_hardware_proto(self) -> Vec<u8> {
        const PC_PROFILE: u32 = 0x414;
        Self {
            flags: PC_PROFILE | (self.flags & Self::SUPPORT_BAND_5G),
        }
        .physical_proto()
    }
}

#[cfg(test)]
mod tests {
    use super::WifiCapabilities as Wifi;

    #[test]
    fn pc_profile_retains_band_without_driver_roles() {
        let mut radio = Wifi::gc_capable();
        assert_eq!(radio.pc_hardware_proto(), [0x0d, 0x14, 0x14, 0, 0]);
        assert!(radio.supports_gc());
        radio.flags &= !Wifi::SUPPORT_BAND_5G;
        assert_eq!(radio.pc_hardware_proto(), [0x0d, 0x14, 4, 0, 0]);
    }

    #[test]
    fn lan_only_omits_direct_flags_but_preserves_windows_submessage() {
        use crate::protocol::messages::device::PhysicalDevice;
        use prost::Message;
        let wifi = Wifi::default();
        assert!(!wifi.supports_gc());
        let dev = PhysicalDevice {
            wifi_proto: Some(wifi.physical_proto()),
            ..Default::default()
        };
        assert_eq!(dev.encode_to_vec(), [0x52, 0]);
        assert_eq!(
            PhysicalDevice::decode(&[0x52, 0][..]).unwrap().wifi_proto,
            Some(vec![])
        );
        assert!(Wifi::gc_capable().supports_gc());
        assert_eq!(Wifi::gc_capable().physical_proto().len(), 5);
    }
}
