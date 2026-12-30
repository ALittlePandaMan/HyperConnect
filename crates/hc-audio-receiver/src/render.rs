// Shared Windows backend from HyperConnect hc-mirror (MIT).
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::Result,
};
pub(super) struct Apartment;
impl Apartment {
    pub(super) fn start() -> Result<Self> {
        // SAFETY: caller keeps the guard on this thread until all MF objects drop.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
                CoUninitialize();
                return Err(e);
            }
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: created after both initializations, dropped after the decoder.
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}
pub(super) fn allocate(len: u32, data: Option<&[u8]>) -> Result<IMFSample> {
    // SAFETY: write at most the allocated length, then unlock before handing it to MF.
    unsafe {
        let sample = MFCreateSample()?;
        let buf = MFCreateMemoryBuffer(len)?;
        if let Some(data) = data {
            if data.len() != len as usize {
                return Err(E_INVALIDARG.into());
            }
            let mut ptr = std::ptr::null_mut();
            buf.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
            buf.Unlock()?;
            buf.SetCurrentLength(len)?;
        }
        sample.AddBuffer(&buf)?;
        Ok(sample)
    }
}
use std::{
    mem::ManuallyDrop,
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::E_INVALIDARG, Media::Audio::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aac {
    Adts,
    Loas,
}

/// Only the formats negotiated for stereo WFD are accepted.
pub struct Decoder {
    transform: IMFTransform,
    clock: i64,
    _guard: Apartment,
}

impl Decoder {
    pub fn new(payload: Aac) -> Result<Self> {
        let guard = Apartment::start()?;
        // SAFETY: the worker owns a COM apartment and keeps it until the transform drops.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSAACDecMFT, None, CLSCTX_INPROC_SERVER)?;
            let ty = MFCreateMediaType()?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            ty.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            ty.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            ty.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
            ty.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            let format = match payload {
                Aac::Adts => 1,
                Aac::Loas => 3,
            };
            ty.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, format)?;
            // HEAACWAVEINFO after WAVEFORMATEX, followed by AudioSpecificConfig
            // (AAC-LC, 48 kHz, two channels). The MFT needs this at SetInputType.
            ty.SetBlob(
                &MF_MT_USER_DATA,
                &[format as u8, 0, 0xfe, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x11, 0x90],
            )?;
            transform.SetInputType(0, &ty, 0)?;
            Self::configure(&transform)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                clock: 0,
                _guard: guard,
            })
        }
    }

    fn configure(transform: &IMFTransform) -> Result<()> {
        // SAFETY: select only S16 stereo 48 kHz as consumed by Output.
        unsafe {
            for n in 0..16 {
                let ty = transform.GetOutputAvailableType(0, n)?;
                if ty.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_PCM
                    && ty.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? == 16
                    && ty.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? == 48000
                    && ty.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? == 2
                {
                    transform.SetOutputType(0, &ty, 0)?;
                    return Ok(());
                }
            }
        }
        Err(E_INVALIDARG.into())
    }

    pub fn decode(
        &mut self,
        packet: &[u8],
        mut emit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        if !(3..=8194).contains(&packet.len()) {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: every COM buffer stays owned for the call. Copy output before
        // invoking user code so that no output buffer stays locked on playback.
        unsafe {
            let input = allocate(packet.len() as u32, Some(packet))?;
            let duration = 1024 * 10_000_000i64 / 48000;
            input.SetSampleTime(self.clock)?;
            input.SetSampleDuration(duration)?;
            self.clock += duration;
            self.transform.ProcessInput(0, &input, 0)?;
            for _ in 0..16 {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let mut buf = MFT_OUTPUT_DATA_BUFFER::default();
                if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    if info.cbSize > 65536 {
                        return Err(E_INVALIDARG.into());
                    }
                    buf.pSample = ManuallyDrop::new(Some(allocate(info.cbSize.max(8192), None)?));
                }
                let status =
                    self.transform
                        .ProcessOutput(0, std::slice::from_mut(&mut buf), &mut 0);
                let sample = ManuallyDrop::take(&mut buf.pSample);
                drop(ManuallyDrop::take(&mut buf.pEvents));
                match status {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        Self::configure(&self.transform)?
                    }
                    Err(e) => return Err(e),
                    Ok(()) => {
                        let Some(sample) = sample else { return Ok(()) };
                        let buffer = sample.ConvertToContiguousBuffer()?;
                        let mut ptr = std::ptr::null_mut();
                        let mut len = 0;
                        buffer.Lock(&mut ptr, None, Some(&mut len))?;
                        let data = if !ptr.is_null() && len <= 65536 && len.is_multiple_of(4) {
                            Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
                        } else {
                            None
                        };
                        buffer.Unlock()?;
                        if let Some(pcm) = data.filter(|d| !d.is_empty()) {
                            emit(&pcm)?;
                        }
                    }
                }
            }
        }
        Err(E_INVALIDARG.into())
    }
}

fn endpoint_id(device: &IMMDevice) -> Result<String> {
    // SAFETY: GetId returns a COM-allocated null-terminated string. Copy it
    // before freeing, including on UTF-16 conversion failure.
    unsafe {
        let ptr = device.GetId()?;
        let id = ptr.to_string();
        CoTaskMemFree(Some(ptr.0.cast()));
        id.map_err(|_| E_INVALIDARG.into())
    }
}

pub struct Output {
    devices: IMMDeviceEnumerator,
    device_id: String,
    next_check: Instant,
    render: IAudioRenderClient,
    client: IAudioClient,
    capacity: u32,
    running: bool,
    _guard: Apartment,
}
impl Output {
    pub fn open() -> Result<Self> {
        let guard = Apartment::start()?;
        // SAFETY: PCM fields describe 4-byte frames. Windows mixes/resamples
        // for the existing endpoint; never take exclusive device ownership.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let endpoint = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let device_id = endpoint_id(&endpoint)?;
            let client: IAudioClient = endpoint.Activate(CLSCTX_INPROC_SERVER, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 2,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 192000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                800_000,
                0,
                &format,
                None,
            )?;
            if let Ok(session) = client.GetService::<IAudioSessionControl>() {
                let _ =
                    session.SetDisplayName(windows::core::w!("HyperConnect-RS"), std::ptr::null());
            }
            let capacity = client.GetBufferSize()?;
            let render = client.GetService()?;
            Ok(Self {
                devices,
                device_id,
                next_check: Instant::now() + Duration::from_secs(1),
                render,
                client,
                capacity,
                running: false,
                _guard: guard,
            })
        }
    }
    pub fn play(&mut self, pcm: &[u8], cancelled: impl Fn() -> bool) -> Result<()> {
        if pcm.is_empty() || !pcm.len().is_multiple_of(4) || pcm.len() > 65536 {
            return Err(E_INVALIDARG.into());
        }
        if Instant::now() >= self.next_check {
            self.next_check = Instant::now() + Duration::from_secs(1);
            // SAFETY: checked on the worker that owns the COM apartment.
            let endpoint = unsafe { self.devices.GetDefaultAudioEndpoint(eRender, eConsole)? };
            if endpoint_id(&endpoint)? != self.device_id {
                *self = Self::open()?;
            }
        }
        let mut remaining = pcm;
        let deadline = Instant::now() + Duration::from_millis(150);
        // SAFETY: GetBuffer reserves exactly n complete frames. Always release
        // those frames before calling Start, sleeping, or testing cancellation.
        unsafe {
            while !remaining.is_empty() && !cancelled() {
                let queued = self.client.GetCurrentPadding()?;
                let n = self
                    .capacity
                    .saturating_sub(queued)
                    .min((remaining.len() / 4) as u32);
                if n == 0 || queued > 2400 {
                    if Instant::now() >= deadline {
                        return Err(E_INVALIDARG.into());
                    }
                    std::thread::sleep(Duration::from_millis(3));
                    continue;
                }
                let bytes = n as usize * 4;
                let ptr = self.render.GetBuffer(n)?;
                std::ptr::copy_nonoverlapping(remaining.as_ptr(), ptr, bytes);
                self.render.ReleaseBuffer(n, 0)?;
                remaining = &remaining[bytes..];
                if !self.running {
                    self.client.Start()?;
                    self.running = true;
                }
            }
        }
        Ok(())
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: the audio worker exclusively owns this shared-mode stream.
        unsafe {
            if self.running {
                let _ = self.client.Stop();
            }
            let _ = self.client.Reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decode_silent_aac() {
        // AAC-LC 48 kHz stereo silence. Run the decoder on multiple frames,
        // including its initial delay, without requiring a physical device.
        let packet = [
            0xff, 0xf1, 0x4c, 0x80, 0x01, 0xbf, 0xfc, 0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c,
        ];
        let mut d = Decoder::new(Aac::Adts).unwrap();
        let mut count = 0;
        for _ in 0..8 {
            d.decode(&packet, |pcm| {
                assert_eq!(pcm.len(), 4096);
                assert!(
                    pcm.as_chunks::<2>()
                        .0
                        .iter()
                        .all(|v| i16::from_le_bytes(*v).unsigned_abs() < 8)
                );
                count += 1;
                Ok(())
            })
            .unwrap();
        }
        assert!(count >= 5);
    }
    #[test]
    fn decode_silent_loas() {
        // Two frames from a local FFmpeg anullsrc fixture, first one carries StreamMuxConfig.
        let first = [
            0x56, 0xe0, 0x1e, 0x20, 0, 0x11, 0x90, 0x1f, 0xe0, 0xbe, 0xf0, 0x10, 2, 0x63, 0x0b,
            0xb3, 0x19, 0xb1, 0x99, 0x71, 0x91, 0xa1, 0x71, 0x89, 0x81, 0x80, 2, 0x11, 0, 0, 0, 1,
            0xc0,
        ];
        let next = [0x56, 0xe0, 8, 0x83, 0x10, 0x88, 0, 0, 0, 0x0e, 0];
        let mut d = Decoder::new(Aac::Loas).unwrap();
        let mut count = 0;
        for frame in
            std::iter::once(first.as_slice()).chain(std::iter::repeat_n(next.as_slice(), 7))
        {
            d.decode(frame, |pcm| {
                assert_eq!(pcm.len(), 4096);
                count += 1;
                Ok(())
            })
            .unwrap();
        }
        assert!(count >= 5);
    }
    #[test]
    #[ignore = "requires a Windows audio endpoint"]
    fn shared_mode_silence() {
        let mut out = Output::open().unwrap();
        for _ in 0..8 {
            out.play(&[0; 4096], || false).unwrap();
        }
    }
}

use crate::media::{Encoding, Media};
use std::io;

impl Output {
    /// Only the application's shared Windows audio session. A user-set mute
    /// is independent of level and is never cleared by a remote command.
    pub fn volume(&self) -> Result<u8> {
        // SAFETY: client and session belong to this worker's COM apartment.
        unsafe {
            let gain: ISimpleAudioVolume = self.client.GetService()?;
            Ok((gain.GetMasterVolume()?.clamp(0.0, 1.0) * 100.).round() as u8)
        }
    }

    pub fn set_volume(&self, percent: u8) -> Result<u8> {
        if percent > 100 {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: GetService selects the shared session for this stream.
        unsafe {
            let gain: ISimpleAudioVolume = self.client.GetService()?;
            gain.SetMasterVolume(f32::from(percent) / 100., std::ptr::null())?;
        }
        self.volume()
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Activity {
    pub decoded_samples: u64,
    pub peak: u16,
    pub rendered_samples: u64,
}

#[derive(Default)]
pub struct Pipeline {
    media: Media,
    decoder: Option<(Encoding, Decoder)>,
    activity: Activity,
}
impl Pipeline {
    pub fn activity(&self) -> Activity {
        self.activity
    }
    pub fn counters(&self) -> crate::media::Counters {
        self.media.counters()
    }
    /// For a new transport connection, use a fresh pipeline. Decode on a
    /// dedicated worker to keep COM interfaces and the output on one thread.
    pub fn decode(
        &mut self,
        data: &[u8],
        mut sink: impl FnMut(&[u8]) -> Result<()>,
    ) -> io::Result<()> {
        self.media.push(data, |fmt, packet| {
            if self.decoder.as_ref().is_none_or(|(old, _)| *old != fmt) {
                let payload = match fmt {
                    Encoding::Adts => Aac::Adts,
                    Encoding::Loas => Aac::Loas,
                };
                self.decoder = Some((fmt, Decoder::new(payload).map_err(io::Error::other)?));
            }
            self.decoder
                .as_mut()
                .unwrap()
                .1
                .decode(packet, |pcm| {
                    self.activity.decoded_samples += (pcm.len() / 4) as u64;
                    for bytes in pcm.as_chunks::<2>().0 {
                        let level = i16::from_le_bytes(*bytes).unsigned_abs();
                        self.activity.peak = self.activity.peak.max(level);
                    }
                    sink(pcm)
                })
                .map_err(io::Error::other)
        })
    }
    pub fn play(
        &mut self,
        data: &[u8],
        output: &mut Output,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<()> {
        let mut written = 0;
        let result = self.decode(data, |pcm| {
            if !cancelled() {
                output.play(pcm, &cancelled)?;
                if !cancelled() {
                    written += (pcm.len() / 4) as u64;
                }
            }
            Ok(())
        });
        self.activity.rendered_samples += written;
        result
    }
}
