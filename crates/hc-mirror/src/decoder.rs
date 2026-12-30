//! Enumerate registered decoders on demand without opening any media stream.
pub mod audio;
pub mod video;
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::{GUID, Result},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decoder {
    Hardware,
    Standard,
    Missing,
}
impl Decoder {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hardware => "硬件",
            Self::Standard => "常规",
            Self::Missing => "未发现",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inventory {
    pub h264: Decoder,
    pub hevc: Decoder,
}
fn available(codec: GUID, flags: MFT_ENUM_FLAG) -> Result<bool> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec,
    };
    let mut elements = std::ptr::null_mut();
    let mut n = 0;
    // SAFETY: MF is initialized on this thread. MFTEnumEx allocates n owned
    // activation interfaces in a CoTaskMem array. Neither pointers nor interfaces escape.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            None,
            &mut elements,
            &mut n,
        )?;
        if !elements.is_null() {
            for i in 0..n as usize {
                std::ptr::drop_in_place(elements.add(i));
            }
            CoTaskMemFree(Some(elements.cast()));
        }
    }
    Ok(n > 0)
}
fn classify(codec: GUID) -> Result<Decoder> {
    if available(codec, MFT_ENUM_FLAG_HARDWARE)? {
        return Ok(Decoder::Hardware);
    }
    if available(codec, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT)? {
        return Ok(Decoder::Standard);
    }
    Ok(Decoder::Missing)
}
/// Call on a dedicated MTA thread, outside the GPUI render loop.
pub fn inspect() -> Result<Inventory> {
    // SAFETY: Each successful init, including S_FALSE, has a matching shutdown
    // on the same thread. No transform or decoder is activated.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let result = MFStartup(MF_VERSION, MFSTARTUP_LITE).and_then(|_| {
            let inventory = classify(MFVideoFormat_H264)
                .and_then(|h264| classify(MFVideoFormat_HEVC).map(|hevc| Inventory { h264, hevc }));
            MFShutdown()?;
            inventory
        });
        CoUninitialize();
        result
    }
}
#[test]
fn windows_decoder_inventory() {
    let result = inspect().unwrap();
    println!("registered Windows decoders {result:?}");
}
