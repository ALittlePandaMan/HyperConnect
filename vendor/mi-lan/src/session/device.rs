//! Local device identity and published Networking services (pure-Rust ECDSA).
use super::{ConnectOptions, MEDIUM_LAN, MEDIUM_LAN1, random_key};
use crate::common::epoch_ms;
use crate::protocol::messages::device::{
    DeviceCredential, DeviceService, NetworkDevice, PhysicalDevice, device_group, device_service,
};
use crate::protocol::messages::lyra::PhysicalFrame;
use crate::{Result, identity::Account};
pub(super) fn physical_device(
    account: &Account,
    name: &str,
    device_type: u32,
    supported_medium: u64,
    wifi_proto: Option<Vec<u8>>,
) -> PhysicalDevice {
    // Hardware capabilities do not imply a usable P2P carrier. This LAN-only
    // client cannot switch adapters in response to a phone's transfer offer.
    PhysicalDevice {
        short_id: Some(account.short_id().into_bytes()),
        version: Some(1),
        account_id: Some(account.account_id().as_bytes()[..4].to_vec()),
        device_type: Some(device_type as u64),
        name: Some(name.into()),
        supported_medium: Some(supported_medium),
        wifi_proto,
    }
}

const MEDIUM_ETHERNET: u64 = 0x2000;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum WlanState {
    #[default]
    Unknown,
    Off,
    Disconnected,
    Connected,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesktopRadios {
    pub wlan: WlanState,
    pub bluetooth: Option<bool>,
}

impl DesktopRadios {
    // TrustedDeviceInfoFrame, micont_rtm 0x622638 / 0x6226a8. The radio
    // state is independent of the interface used by the active connection.
    pub(super) fn apply(self, device: &mut NetworkDevice) {
        if self.wlan != WlanState::Unknown {
            device.wifi_switch = Some(if self.wlan == WlanState::Off { 2 } else { 1 });
            device.wifi_connect_status = Some(if self.wlan == WlanState::Connected {
                1
            } else {
                2
            });
        }
        device.ble_switch = self.bluetooth.map(|on| if on { 1 } else { 2 });
        device.lyra_switch = Some(1);
    }
}

impl ConnectOptions {
    /// Initial four-byte Windows receiver record used by LyraCastMgr::InitCastService
    /// in MiSmartShareDLL 6.0.2.47. Do not mix this with the mobile defaults.
    pub fn enable_pc_cast(&mut self) {
        self.publish_cast = true;
        self.capabilities = crate::protocol::capabilities::CastCapabilities {
            raw: [1, 0, 0x40, 1],
            support_screen_permission_prompt: None,
            support_text_paste: None,
            ..Default::default()
        };
    }

    // Keep the transport in the LAN group. PhysicalSync identifies the adapter.
    pub(super) fn local_medium(&self, local: std::net::Ipv4Addr, medium: u64) -> u64 {
        if medium != MEDIUM_LAN || local.is_unspecified() {
            return medium;
        }
        match (self.ethernet_ip == Some(local), self.wifi_ip == Some(local)) {
            (true, false) => MEDIUM_ETHERNET,
            (false, true) => MEDIUM_LAN1,
            _ => medium,
        }
    }

    fn wlan_status(&self, local: std::net::Ipv4Addr) -> Option<u32> {
        match self.local_medium(local, MEDIUM_LAN) {
            MEDIUM_LAN1 if !self.wlan_off_confirmed => Some(1),
            MEDIUM_ETHERNET if self.wlan_off_confirmed => Some(2),
            _ => None,
        }
    }
}

pub(super) fn physical_sync(
    account: &Account,
    options: &ConnectOptions,
    local: std::net::Ipv4Addr,
    transport_medium: u64,
) -> PhysicalFrame {
    let medium = options.local_medium(local, transport_medium);
    let channel = options
        .wifi_channel
        .filter(|_| options.wifi_ip == Some(local));
    PhysicalFrame::sync_request_on_channel(
        epoch_ms(),
        // The supported-medium mask is a group mask (micont_rtm 0x3210b0).
        // Ethernet and WLAN are sub-media of the same LAN group.
        physical_device(
            account,
            &options.device_name,
            account.device_type,
            if matches!(medium, MEDIUM_ETHERNET | MEDIUM_LAN1) {
                MEDIUM_LAN
            } else {
                MEDIUM_LAN | medium
            },
            options.wifi_capabilities.map(|radio| match medium {
                MEDIUM_ETHERNET | MEDIUM_LAN1 | MEDIUM_LAN if radio.supports_gc() => {
                    radio.pc_hardware_proto()
                }
                _ => radio.physical_proto(),
            }),
        ),
        medium,
        channel,
    )
}

fn advertised_services(options: &ConnectOptions) -> Vec<DeviceService> {
    let mut services = Vec::new();
    if options.publish_cast {
        services.push(device_service(
            "com.xiaomi.mirror",
            "cast",
            options.capabilities.encode().to_vec(),
        ));
        // PersistentServiceManager advertises empty data on Windows. The
        // phone's own counterpart advertises [1] and initiates the LAN link.
        services.push(device_service(
            "com.milink.service",
            "shared_channel",
            vec![],
        ));
        // HardwareService v1 only returns an empty inventory. There is no
        // device association, capture or mobile notification service.
        services.push(device_service(
            "com.milink.service",
            "distributedHardware",
            b"1".to_vec(),
        ));
        services.push(device_service(
            "com.milink.service",
            "publicMetadataVersion",
            vec![0, 0],
        ));
    }
    if options.publish_mishare {
        // MiSmartShareDLL 2.0.6.644, StartServerFoundTask (0xd2676..0xd2743).
        // This PC has no separate legacy MiDrop ID (bytes 2..4). The transfer
        // listener stays registered internally and is not a discovery record.
        services.push(device_service(
            "pcmanager",
            "miLyraShare",
            vec![0, 0, 0, 0, 0, 0, 0, 1],
        ));
    }
    if options.publish_clipboard {
        services.push(device_service("pcmanager", "universalClipboard", vec![1]));
    }
    services
}

pub(super) fn network_device(
    account: &Account,
    o: &ConnectOptions,
    local_ip: std::net::Ipv4Addr,
) -> Result<NetworkDevice> {
    let nonce = random_key();
    let sig = account.sign_network(&nonce)?;
    let group = device_group(DeviceCredential {
        nonce: Some(nonce),
        certificate: Some(account.certificate()),
        signature: Some(sig),
    });
    let mut device = NetworkDevice {
        name: Some(o.device_name.clone()),
        market_name: o.market_name.clone(),
        device_type: Some(account.device_type as u64),
        full_id: Some(account.full_id().into_bytes()),
        account_id: Some(account.account_id().into_bytes()),
        service_version: None,
        // RepoImpl::InitDeviceInfo 0x63917c, frame serializer 0x621eab.
        os: cfg!(windows).then_some(3),
        services: advertised_services(o),
        group: Some(group),
        region: o.build_region.clone(),
        supported_medium: Some(
            if matches!(
                o.local_medium(local_ip, MEDIUM_LAN),
                MEDIUM_ETHERNET | MEDIUM_LAN1
            ) {
                MEDIUM_LAN
            } else {
                MEDIUM_LAN | MEDIUM_LAN1
            },
        ),
        short_id: Some(account.short_id()),
        lan_port: None,
        wifi_switch: o.wlan_status(local_ip),
        wifi_connect_status: o.wlan_status(local_ip),
        lan_ip: (!local_ip.is_unspecified()).then(|| local_ip.to_string().into_bytes()),
        ..Default::default()
    };
    if o.publish_cast {
        o.desktop_radios.apply(&mut device);
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_radios_do_not_change_the_lan_route_or_replace_services() {
        let mut opts = ConnectOptions::default();
        opts.enable_pc_cast();
        let mut dev = NetworkDevice {
            services: advertised_services(&opts),
            lan_ip: Some(b"192.0.2.21".to_vec()),
            ..Default::default()
        };
        for (wlan, expected) in [
            (WlanState::Unknown, (None, None)),
            (WlanState::Disconnected, (Some(1), Some(2))),
            (WlanState::Connected, (Some(1), Some(1))),
            (WlanState::Off, (Some(2), Some(2))),
        ] {
            DesktopRadios {
                wlan,
                bluetooth: Some(true),
            }
            .apply(&mut dev);
            assert_eq!((dev.wifi_switch, dev.wifi_connect_status), expected);
            assert_eq!((dev.ble_switch, dev.lyra_switch), (Some(1), Some(1)));
            assert_eq!(dev.lan_ip(), b"192.0.2.21");
            assert_eq!(dev.services, advertised_services(&opts));
        }
    }
    #[test]
    fn pc_advertisement_is_separate_from_transfer_listener() {
        assert!(
            advertised_services(&ConnectOptions {
                publish_mishare: false,
                ..Default::default()
            })
            .is_empty()
        );
        let entries = advertised_services(&ConnectOptions::default());
        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.app(), "pcmanager");
        assert_eq!(entry.name(), "miLyraShare");
        assert_eq!(entry.data(), &[0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(entry.status(), 1);
        assert!(super::super::INCOMING.contains(&crate::protocol::service::PC_MISHARE_TRANSFER));
    }

    #[test]
    fn clipboard_is_visible_only_by_opt_in_and_does_not_replace_sharing() {
        assert!(!ConnectOptions::default().publish_clipboard);
        for share in [false, true] {
            let entries = advertised_services(&ConnectOptions {
                publish_mishare: share,
                publish_clipboard: true,
                ..Default::default()
            });
            assert_eq!(entries.len(), 1 + usize::from(share));
            let last = entries.last().unwrap();
            assert_eq!(
                format!("{}:{}", last.app(), last.name()),
                crate::protocol::service::CLIPBOARD_LOCAL
            );
            assert_eq!(last.data(), &[1]);
            assert_eq!(last.status(), 1);
        }
    }

    #[test]
    fn cast_is_opt_in_with_own_capabilities_and_no_extra_device() {
        let mut opts = ConnectOptions {
            publish_clipboard: true,
            ..Default::default()
        };
        opts.enable_pc_cast();
        let services = advertised_services(&opts);
        assert_eq!(services.len(), 6);
        let cast = &services[0];
        assert_eq!(
            format!("{}:{}", cast.app(), cast.name()),
            crate::protocol::service::CAST
        );
        assert_eq!(cast.data(), [1, 0, 0x40, 1]);
        assert_eq!(cast.status(), 1);
        let shared = &services[1];
        assert_eq!(
            format!("{}:{}", shared.app(), shared.name()),
            crate::protocol::service::SHARED_CHANNEL
        );
        assert!(shared.data().is_empty());
        assert_eq!(shared.status(), 1);
        assert_eq!(services[2].name(), "distributedHardware");
        assert_eq!(services[2].data(), b"1");
        assert_eq!(services[3].name(), "publicMetadataVersion");
        assert_eq!(services[3].data(), [0, 0]);
        assert_eq!(services[4].name(), "miLyraShare");
        assert_eq!(services[5].name(), "universalClipboard");
    }

    #[test]
    fn ethernet_follows_bound_address_only() {
        let local = [192, 0, 2, 8].into();
        let other = [192, 0, 2, 9].into();
        let mut opts = ConnectOptions::default();
        assert_eq!(opts.local_medium(local, MEDIUM_LAN), MEDIUM_LAN);
        opts.ethernet_ip = Some(local);
        assert_eq!(opts.wlan_status(local), None);
        opts.wlan_off_confirmed = true;
        assert_eq!(opts.wlan_status(local), Some(2));
        assert_eq!(opts.wlan_status(other), None);
        assert_eq!(opts.local_medium(local, MEDIUM_LAN), MEDIUM_ETHERNET);
        assert_eq!(opts.local_medium(other, MEDIUM_LAN), MEDIUM_LAN);
        assert_eq!(
            opts.local_medium(local, crate::session::MEDIUM_P2P),
            crate::session::MEDIUM_P2P
        );
    }

    #[test]
    fn wifi_is_a_bound_lan_station_not_direct_or_a_second_ethernet() {
        let local = [192, 0, 2, 8].into();
        let other = [192, 0, 2, 9].into();
        let mut opts = ConnectOptions {
            wifi_ip: Some(local),
            ..Default::default()
        };
        assert_eq!(opts.local_medium(local, MEDIUM_LAN), MEDIUM_LAN1);
        assert_eq!(opts.wlan_status(local), Some(1));
        assert_eq!(opts.wlan_status(other), None);
        assert_eq!(opts.local_medium(other, MEDIUM_LAN), MEDIUM_LAN);
        assert_eq!(
            opts.local_medium(local, crate::session::MEDIUM_P2P),
            crate::session::MEDIUM_P2P
        );
        opts.ethernet_ip = Some(local);
        assert_eq!(opts.local_medium(local, MEDIUM_LAN), MEDIUM_LAN);
        assert_eq!(opts.wlan_status(local), None);
    }
}
