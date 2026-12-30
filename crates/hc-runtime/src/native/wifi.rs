//! Inspect the Windows WLAN radio separately from the active transport.
//! No scans, network identifiers, profile access or changes to the adapter.
use mi_lan::WifiCapabilities as Wifi;
use std::{os::windows::process::CommandExt, process::Command, time::Duration};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToIndex,
};
use windows_sys::Win32::NetworkManagement::WiFi::wlan_interface_state_connected;
use windows_sys::Win32::NetworkManagement::WiFi::{
    WLAN_INTERFACE_INFO_LIST, WLAN_PHY_RADIO_STATE, WLAN_RADIO_STATE, WlanCloseHandle,
    WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, dot11_radio_state_off,
    dot11_radio_state_on, wlan_interface_state_disconnected, wlan_intf_opcode_channel_number,
    wlan_intf_opcode_radio_state,
};

#[derive(Clone, Copy)]
pub(super) enum Check {
    All,
    Connected(u32),
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    #[default]
    Unknown,
    Off,
    Disconnected,
    Station(Option<u32>),
}

impl State {
    pub(super) fn wlan(self) -> mi_lan::session::WlanState {
        use mi_lan::session::WlanState;
        match self {
            Self::Unknown => WlanState::Unknown,
            Self::Off => WlanState::Off,
            Self::Disconnected => WlanState::Disconnected,
            Self::Station(_) => WlanState::Connected,
        }
    }
}

pub(super) async fn verify(check: Check) -> State {
    tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || query(check)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

fn disabled(phys: &[WLAN_PHY_RADIO_STATE]) -> bool {
    !phys.is_empty()
        && phys
            .iter()
            .all(|phy| phy.dot11SoftwareRadioState == dot11_radio_state_off)
}

fn disconnected_radio(phys: &[WLAN_PHY_RADIO_STATE]) -> State {
    if disabled(phys) {
        State::Off
    } else if phys.iter().any(|p| {
        p.dot11SoftwareRadioState == dot11_radio_state_on
            && p.dot11HardwareRadioState == dot11_radio_state_on
    }) {
        State::Disconnected
    } else {
        State::Unknown
    }
}

fn aggregate(radios: impl Iterator<Item = State>) -> State {
    radios
        .reduce(|a, b| match (a, b) {
            (State::Station(_), _) | (_, State::Station(_)) => State::Station(None),
            (State::Unknown, _) | (_, State::Unknown) => State::Unknown,
            (State::Off, State::Off) => State::Off,
            _ => State::Disconnected,
        })
        .unwrap_or_default()
}

fn query(check: Check) -> State {
    use std::ptr::{null, null_mut};
    let mut handle = null_mut();
    let mut version = 0;
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
    // SAFETY: all output pointers are initialized and writable. Each successful
    // allocation remains owned by wlanapi until the corresponding free below.
    unsafe {
        if WlanOpenHandle(2, null(), &mut version, &mut handle) != 0 {
            return State::Unknown;
        }
        if WlanEnumInterfaces(handle, null(), &mut list) != 0 || list.is_null() {
            WlanCloseHandle(handle, null());
            return State::Unknown;
        }
        let count = (*list).dwNumberOfItems as usize;
        // InterfaceInfo is the variable-size trailing array returned by Windows.
        let interfaces = (&raw const (*list).InterfaceInfo)
            .cast::<windows_sys::Win32::NetworkManagement::WiFi::WLAN_INTERFACE_INFO>(
        );
        let mut channel = None;
        let state = match check {
            _ if !(1..=64).contains(&count) => State::Unknown,
            Check::Connected(expected) => {
                let verified = expected != 0
                    && (0..count).any(|i| {
                        let nic = &*interfaces.add(i);
                        let mut luid = Default::default();
                        let mut index = 0;
                        if nic.isState != wlan_interface_state_connected
                            || ConvertInterfaceGuidToLuid(&nic.InterfaceGuid, &mut luid) != 0
                            || ConvertInterfaceLuidToIndex(&luid, &mut index) != 0
                            || index != expected
                        {
                            return false;
                        }
                        // Channel alone is optional. Never ask for SSID, BSSID or a scan.
                        let mut bytes = 0;
                        let mut data = null_mut();
                        if WlanQueryInterface(
                            handle,
                            &nic.InterfaceGuid,
                            wlan_intf_opcode_channel_number,
                            null(),
                            &mut bytes,
                            &mut data,
                            null_mut(),
                        ) == 0
                            && !data.is_null()
                        {
                            if bytes as usize == size_of::<u32>() {
                                let value = data.cast::<u32>().read_unaligned();
                                channel = (1..=233).contains(&value).then_some(value);
                            }
                            WlanFreeMemory(data);
                        }
                        true
                    });
                if verified {
                    State::Station(channel)
                } else {
                    State::Unknown
                }
            }
            Check::All => aggregate((0..count).map(|index| {
                let nic = &*interfaces.add(index);
                if nic.isState == wlan_interface_state_connected {
                    return State::Station(None);
                }
                if nic.isState != wlan_interface_state_disconnected {
                    return State::Unknown;
                }
                let mut bytes = 0;
                let mut ptr = null_mut();
                if WlanQueryInterface(
                    handle,
                    &nic.InterfaceGuid,
                    wlan_intf_opcode_radio_state,
                    null(),
                    &mut bytes,
                    &mut ptr,
                    null_mut(),
                ) != 0
                    || ptr.is_null()
                {
                    return State::Unknown;
                }
                // Validate the PHY count against both the documented array bound
                // and the returned byte count before accessing variable-length data.
                let offset = std::mem::offset_of!(WLAN_RADIO_STATE, PhyRadioState);
                let mut radio = State::Unknown;
                if bytes as usize >= offset {
                    let len = ptr.cast::<u32>().read() as usize;
                    if (1..=64).contains(&len)
                        && offset + len * size_of::<WLAN_PHY_RADIO_STATE>() <= bytes as usize
                    {
                        radio = disconnected_radio(std::slice::from_raw_parts(
                            ptr.byte_add(offset).cast(),
                            len,
                        ));
                    }
                };
                WlanFreeMemory(ptr);
                radio
            })),
        };
        WlanFreeMemory(list.cast());
        WlanCloseHandle(handle, null());
        state
    }
}

// Query capabilities separately from live adapter state. Do not infer a
// Direct role from an active WLAN or erase a radio when its switch is off.
pub(super) async fn detect() -> Option<Wifi> {
    static CAPS: tokio::sync::OnceCell<Wifi> = tokio::sync::OnceCell::const_new();
    detected_caps(&CAPS, || async {
        tokio::time::timeout(
            Duration::from_secs(4),
            tokio::task::spawn_blocking(hardware),
        )
        .await
        .ok()?
        .ok()?
    })
    .await
}

async fn detected_caps<F: Future<Output = Option<Wifi>>>(
    caps: &tokio::sync::OnceCell<Wifi>,
    probe: impl FnOnce() -> F,
) -> Option<Wifi> {
    caps.get_or_try_init(|| async { probe().await.ok_or(()) })
        .await
        .ok()
        .copied()
}

fn hardware() -> Option<Wifi> {
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemDirectoryW(buffer: *mut u16, size: u32) -> u32;
    }
    let mut buffer = [0u16; 512];
    // SAFETY: the buffer is writable for exactly the supplied number of UTF-16 units.
    let n = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    if n == 0 || n >= buffer.len() {
        return None;
    }
    let system = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..n]));
    let output = Command::new(system.join("netsh.exe"))
        .args(["wlan", "show", "wirelesscapabilities"])
        .creation_flags(0x08000000)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse(&String::from_utf8_lossy(&output.stdout))
}

fn parse(report: &str) -> Option<Wifi> {
    let mut flags = 0;
    let required = Wifi::SUPPORT_P2P | Wifi::SUPPORT_GC;
    for line in report.lines() {
        let Some((key, value)) = line.split_once([':', '：']) else {
            continue;
        };
        let key = key.trim();
        if key.starts_with("Interface name") || key.starts_with("接口名称") {
            if flags & required == required {
                break;
            }
            flags = 0;
        }
        if !matches!(value.trim(), "Supported" | "支持" | "已支持") {
            continue;
        }
        flags |= match key {
            "Wi-Fi Direct Device" | "Wi-Fi Direct 设备" => Wifi::SUPPORT_P2P,
            "Wi-Fi Direct Client" | "Wi-Fi Direct 客户端" => Wifi::SUPPORT_GC,
            "Wi-Fi Direct GO" => Wifi::SUPPORT_GO,
            "P2P GO on 5 GHz" | "5 GHz 上的 P2P GO" => Wifi::SUPPORT_BAND_5G,
            _ => 0,
        };
    }
    (flags & required == required).then_some(Wifi { flags })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn retry_transient_failure_and_cache_only_success() {
        let caps = tokio::sync::OnceCell::new();
        assert!(detected_caps(&caps, || async { None }).await.is_none());
        let radio = Wifi::gc_capable();
        let result = detected_caps(&caps, || async { Some(radio) })
            .await
            .unwrap();
        assert_eq!(result.flags, radio.flags);
        let saved = detected_caps(&caps, || async { None }).await.unwrap();
        assert_eq!(saved.flags, radio.flags);
    }

    #[test]
    fn accepts_only_verified_hardware_features() {
        let base = "Wi-Fi Direct Device : Supported\nWi-Fi Direct Client : Supported\n";
        assert!(parse("").is_none());
        assert!(parse(&base.replace("Client : Supported", "Client : Not Supported")).is_none());
        assert!(parse("Wi-Fi Direct Device : Supported\nInterface name : Next\nWi-Fi Direct Client : Supported").is_none());
        let flags = parse(&format!(
            "{base}Wi-Fi Direct GO : Supported\nP2P GO on 5 GHz : Supported"
        ))
        .unwrap()
        .flags;
        assert_eq!(
            flags,
            Wifi::SUPPORT_P2P | Wifi::SUPPORT_GC | Wifi::SUPPORT_GO | Wifi::SUPPORT_BAND_5G
        );
    }
    #[test]
    fn wired_route_can_have_an_enabled_or_connected_radio() {
        let on = WLAN_PHY_RADIO_STATE {
            dot11SoftwareRadioState: dot11_radio_state_on,
            dot11HardwareRadioState: dot11_radio_state_on,
            ..Default::default()
        };
        assert_eq!(disconnected_radio(&[on]), State::Disconnected);
        assert_eq!(disconnected_radio(&[]), State::Unknown);
        assert_eq!(
            aggregate([State::Off, State::Disconnected].into_iter()),
            State::Disconnected
        );
        assert_eq!(
            aggregate([State::Off, State::Unknown].into_iter()),
            State::Unknown
        );
        assert_eq!(
            aggregate([State::Unknown, State::Station(None)].into_iter()),
            State::Station(None)
        );
    }
    #[test]
    fn every_phy_must_report_software_off() {
        let off = WLAN_PHY_RADIO_STATE {
            dot11SoftwareRadioState: dot11_radio_state_off,
            ..Default::default()
        };
        assert!(disabled(&[off, off]));
        assert!(!disabled(&[]));
        assert!(!disabled(&[off, WLAN_PHY_RADIO_STATE::default()]));
        assert!(!disabled(&[
            off,
            WLAN_PHY_RADIO_STATE {
                dot11SoftwareRadioState: 1,
                ..off
            }
        ]));
    }
}
