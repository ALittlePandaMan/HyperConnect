//! Narrow Windows BLE discovery for user-initiated nearby sharing.
use std::{sync::mpsc, time::Instant};
use windows::{
    Devices::{
        Bluetooth::{Advertisement::*, BluetoothAdapter},
        Radios::RadioState,
    },
    Foundation::TypedEventHandler,
    Storage::Streams::DataReader,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::GUID,
};
pub const MTA: GUID = GUID::from_u128(0x00003331_0000_1000_8000_008123456789);
pub const SHARE: u16 = 0x038f;
pub struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl Apartment {
    pub fn enter() -> windows::core::Result<Self> {
        // SAFETY: initialized and dropped on this non-Send worker only.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self(Default::default()))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}
pub fn capabilities() -> windows::core::Result<(bool, bool, bool)> {
    let a = BluetoothAdapter::GetDefaultAsync()?.join()?;
    Ok((
        a.GetRadioAsync()?.join()?.State()? == RadioState::On,
        a.IsCentralRoleSupported()?,
        a.IsPeripheralRoleSupported()?,
    ))
}
pub struct Ad {
    pub received: Instant,
    pub addr: u64,
    pub rssi: i16,
    pub mta: bool,
    pub mi: Vec<u8>,
}
pub struct Scan {
    w: BluetoothLEAdvertisementWatcher,
    id: i64,
    pub events: mpsc::Receiver<Ad>,
}
impl Scan {
    pub fn start() -> windows::core::Result<Self> {
        let w = BluetoothLEAdvertisementWatcher::new()?;
        w.SetScanningMode(BluetoothLEScanningMode::Active)?;
        let (tx, events) = mpsc::sync_channel(64);
        let id = w.Received(&TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, ev| {
            let Some(ev) = ev.as_ref() else { return Ok(()) };
            let ad = ev.Advertisement()?;
            let mta = ad.ServiceUuids()?.into_iter().any(|u| u == MTA);
            let mut mi = vec![];
            for item in ad.GetManufacturerDataByCompanyId(SHARE)? {
                let buf = item.Data()?;
                if (5..=64).contains(&buf.Length()?) {
                    let r = DataReader::FromBuffer(&buf)?;
                    mi.resize(buf.Length()? as usize, 0);
                    r.ReadBytes(&mut mi)?;
                    if mi.get(1..4) == Some(&[0x11, 0, 0x11]) {
                        break;
                    }
                    mi.clear();
                }
            }
            if mta || !mi.is_empty() {
                let _ = tx.try_send(Ad {
                    rssi: ev.RawSignalStrengthInDBm()?,
                    addr: ev.BluetoothAddress()?,
                    mta,
                    mi,
                    received: Instant::now(),
                });
            }
            Ok(())
        }))?;
        let scan = Self { w, id, events };
        scan.w.Start()?;
        Ok(scan)
    }
    pub fn active(&self) -> bool {
        self.w.Status().ok() == Some(BluetoothLEAdvertisementWatcherStatus::Started)
    }
}
impl Drop for Scan {
    fn drop(&mut self) {
        let _ = self.w.Stop();
        let _ = self.w.RemoveReceived(self.id);
    }
}

use anyhow::{Result, ensure};
pub mod share;
pub struct Broadcast(BluetoothLEAdvertisementPublisher);
impl Broadcast {
    pub fn advertise(data: &[u8]) -> Result<Self> {
        ensure!(data.len() <= 24, "advertisement too long");
        let adv = BluetoothLEAdvertisement::new()?;
        let writer = windows::Storage::Streams::DataWriter::new()?;
        writer.WriteBytes(data)?;
        adv.ManufacturerData()?
            .Append(&BluetoothLEManufacturerData::Create(
                SHARE,
                &writer.DetachBuffer()?,
            )?)?;
        let publisher = Self(BluetoothLEAdvertisementPublisher::Create(&adv)?);
        publisher.0.Start()?;
        Ok(publisher)
    }
    pub fn live(&self) -> Result<bool> {
        let state = self.0.Status()?;
        ensure!(
            state != BluetoothLEAdvertisementPublisherStatus::Aborted,
            "broadcast unavailable"
        );
        Ok(state == BluetoothLEAdvertisementPublisherStatus::Started)
    }
}
impl Drop for Broadcast {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}
