//! Decode verified HEIF/AVIF originals with the installed Windows imaging codecs.
use super::{Error, GalleryImage, Path};
use windows::{
    Win32::{
        Foundation::GENERIC_READ,
        Graphics::Imaging::*,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
    },
    core::HSTRING,
};

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: constructed once for each successful initialization, on this worker.
        unsafe { CoUninitialize() }
    }
}

pub(super) fn decode(path: &Path) -> Result<GalleryImage, Error> {
    // SAFETY: all COM objects stay on the blocking worker and drop before its
    // apartment. The output slice covers exactly stride * height bytes.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .map_err(|_| Error::Format)?;
        let _apartment = Apartment;
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| Error::Format)?;
        let decoder = factory
            .CreateDecoderFromFilename(
                &HSTRING::from(path.as_os_str()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|_| Error::Format)?;
        let frame = decoder.GetFrame(0).map_err(|_| Error::Format)?;
        let (mut width, mut height) = (0, 0);
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|_| Error::Format)?;
        if width == 0
            || height == 0
            || width.max(height) > 12000
            || u64::from(width) * u64::from(height) > 32_000_000
        {
            return Err(Error::Format);
        }
        let side = width.max(height);
        let source = if side > 2560 {
            width = (width * 2560 / side).max(1);
            height = (height * 2560 / side).max(1);
            let scaler = factory.CreateBitmapScaler().map_err(|_| Error::Format)?;
            scaler
                .Initialize(&frame, width, height, WICBitmapInterpolationModeFant)
                .map_err(|_| Error::Format)?;
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &scaler)
        } else {
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)
        }
        .map_err(|_| Error::Format)?;
        let mut bgra = vec![0; (width * height * 4) as usize];
        source
            .CopyPixels(std::ptr::null(), width * 4, &mut bgra)
            .map_err(|_| Error::Format)?;
        Ok(GalleryImage {
            width,
            height,
            bgra,
        })
    }
}
