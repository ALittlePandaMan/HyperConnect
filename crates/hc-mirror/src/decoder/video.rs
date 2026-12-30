//! Synchronous Windows H.264 decoder. All samples and COM objects stay on the worker.
use super::*;
use crate::Frame;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::E_INVALIDARG;

pub(super) struct Apartment;
impl Apartment {
    pub(super) fn start() -> Result<Self> {
        // SAFETY: caller keeps the guard on this thread until all MF objects drop.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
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

pub fn decode(input: impl Iterator<Item = Vec<u8>>, mut publish: impl FnMut(Frame)) -> Result<()> {
    // SAFETY: this function owns one MTA initialization on the calling thread.
    unsafe {
        let _apartment = Apartment::start()?;
        let transform: IMFTransform =
            CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        }
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        transform.SetInputType(0, &ty, 0)?;
        let mut format = output_type(&transform)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        for (index, packet) in input.enumerate() {
            if packet.is_empty() || packet.len() > 4 * 1024 * 1024 {
                return Err(E_INVALIDARG.into());
            }
            let sample = allocate(packet.len() as u32, Some(&packet))?;
            sample.SetSampleTime(index as i64 * 333_333)?;
            sample.SetSampleDuration(333_333)?;
            transform.ProcessInput(0, &sample, 0)?;
            loop {
                let info = transform.GetOutputStreamInfo(0)?;
                let mut out = MFT_OUTPUT_DATA_BUFFER::default();
                if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                    if info.cbSize == 0 || info.cbSize > 32 * 1024 * 1024 {
                        return Err(E_INVALIDARG.into());
                    }
                    out.pSample = ManuallyDrop::new(Some(allocate(info.cbSize, None)?));
                }
                let status = transform.ProcessOutput(0, std::slice::from_mut(&mut out), &mut 0);
                // windows-rs leaves these two owned fields to the caller even on error.
                let sample = ManuallyDrop::take(&mut out.pSample);
                drop(ManuallyDrop::take(&mut out.pEvents));
                match status {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        format = output_type(&transform)?
                    }
                    Err(e) => return Err(e),
                    Ok(()) => {
                        let Some(sample) = sample else { break };
                        let buf = sample.ConvertToContiguousBuffer()?;
                        let mut ptr = std::ptr::null_mut();
                        let mut len = 0;
                        buf.Lock(&mut ptr, None, Some(&mut len))?;
                        let frame = if ptr.is_null() {
                            None
                        } else {
                            nv12(std::slice::from_raw_parts(ptr, len as usize), format)
                        };
                        buf.Unlock()?;
                        publish(frame.ok_or(E_INVALIDARG)?);
                    }
                }
            }
        }
        let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    }
    Ok(())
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

#[derive(Clone, Copy)]
struct VideoFormat {
    coded: (usize, usize, usize),
    visible: Option<MFVideoArea>,
}

fn output_type(t: &IMFTransform) -> Result<VideoFormat> {
    // SAFETY: only accept NV12 from this decoder, never a format from the network.
    unsafe {
        for i in 0..64 {
            let ty = t.GetOutputAvailableType(0, i)?;
            if ty.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                t.SetOutputType(0, &ty, 0)?;
                let actual = t.GetOutputCurrentType(0)?;
                let size = actual.GetUINT64(&MF_MT_FRAME_SIZE)?;
                let w = (size >> 32) as usize;
                let h = size as u32 as usize;
                let stride = actual.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(w as u32) as usize;
                // The decoder can expose macroblock padding (e.g. 1088 for 1080).
                // Keep the coded height for locating UV, crop only the displayed pixels.
                let visible = [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE]
                    .into_iter()
                    .find_map(|key| {
                        let mut bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
                        let mut n = 0;
                        actual.GetBlob(&key, &mut bytes, Some(&mut n)).ok()?;
                        if n as usize != bytes.len() {
                            return None;
                        }
                        // SAFETY: repr(C) integer fields, blob length checked above.
                        let area = std::ptr::read_unaligned(bytes.as_ptr().cast::<MFVideoArea>());
                        (area.Area.cx > 0 && area.Area.cy > 0).then_some(area)
                    });
                return Ok(VideoFormat {
                    coded: (w, h, stride),
                    visible,
                });
            }
        }
    }
    Err(E_INVALIDARG.into())
}

fn nv12(data: &[u8], format: VideoFormat) -> Option<Frame> {
    let (w, h, stride) = format.coded;
    if w == 0
        || h == 0
        || w > 4096
        || h > 4096
        || (w | h) & 1 != 0
        || stride < w
        || stride > 8192
        || data.len() < stride * h * 3 / 2
    {
        return None;
    }
    let (luma, chroma) = data.split_at(stride * h);
    let (left, top, w, h) = if let Some(area) = format.visible {
        let x = usize::try_from(area.OffsetX.value).ok()?;
        let y = usize::try_from(area.OffsetY.value).ok()?;
        let width = usize::try_from(area.Area.cx).ok()?;
        let height = usize::try_from(area.Area.cy).ok()?;
        if width == 0 || height == 0 || x.checked_add(width)? > w || y.checked_add(height)? > h {
            return None;
        }
        (x, y, width, height)
    } else {
        (0, 0, w, h)
    };
    let mut bgra = vec![0; w * h * 4];
    for (y, row) in bgra.chunks_exact_mut(w * 4).enumerate() {
        let y = y + top;
        let uv = &chroma[y / 2 * stride..];
        let lum = &luma[y * stride..];
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x + left;
            let c = 298 * (lum[x] as i32 - 16) + 128;
            let u = uv[x & !1] as i32 - 128;
            let v = uv[x | 1] as i32 - 128;
            let byte = |n: i32| (n >> 8).clamp(0, 255) as u8;
            px.copy_from_slice(&[
                byte(c + 516 * u),
                byte(c - 100 * u - 208 * v),
                byte(c + 409 * v),
                255,
            ]);
        }
    }
    Some(Frame {
        width: w as u32,
        height: h as u32,
        bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aperture_skips_padded_rows_and_columns_without_shifting_chroma() {
        let mut area = MFVideoArea::default();
        area.OffsetX.value = 2;
        area.OffsetY.value = 1;
        area.Area.cx = 2;
        area.Area.cy = 2;
        let mut format = VideoFormat {
            coded: (6, 4, 8),
            visible: Some(area),
        };
        let mut bytes = [0; 48];
        bytes[10..12].fill(235);
        bytes[18..20].fill(16);
        bytes[34..36].fill(128);
        bytes[42..44].fill(128);
        let f = nv12(&bytes, format).unwrap();
        assert_eq!((f.width, f.height), (2, 2));
        assert_eq!(
            f.bgra,
            [
                255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 255
            ]
        );
        area.Area.cx = 5;
        format.visible = Some(area);
        assert!(nv12(&bytes, format).is_none());
    }

    #[test]
    fn nv12_pitch_and_bounds() {
        let bytes = [16, 235, 0, 0, 235, 16, 0, 0, 128, 128, 0, 0];
        assert_eq!(
            nv12(
                &bytes,
                VideoFormat {
                    coded: (2, 2, 4),
                    visible: None
                }
            )
            .unwrap()
            .bgra[..8],
            [0, 0, 0, 255, 255, 255, 255, 255]
        );
        assert!(
            nv12(
                &bytes[..9],
                VideoFormat {
                    coded: (2, 2, 4),
                    visible: None
                }
            )
            .is_none()
        );
        assert!(
            nv12(
                &bytes,
                VideoFormat {
                    coded: (usize::MAX, 2, 4),
                    visible: None
                }
            )
            .is_none()
        );
    }
    #[test]
    #[ignore = "requires a synthetic 320x240 red Annex B sample with AUD markers"]
    fn synthetic_decode() {
        let bytes = std::fs::read(std::env::var_os("HC_RS_TEST_H264").unwrap()).unwrap();
        let mut offsets: Vec<_> = bytes
            .windows(5)
            .enumerate()
            .filter_map(|(i, b)| (b == [0, 0, 0, 1, 9]).then_some(i))
            .collect();
        offsets.push(bytes.len());
        let mut n = 0;
        decode(
            offsets.windows(2).map(|w| bytes[w[0]..w[1]].to_vec()),
            |frame| {
                assert_eq!((frame.width, frame.height), (320, 240));
                assert!(frame.bgra[2] > 220 && frame.bgra[0] < 30);
                n += 1;
            },
        )
        .unwrap();
        assert!(n >= 4);
    }
}
