//! Bounded Win32 clipboard operations for an opted-in, paired session.
use super::Payload;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbaImage};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{Cursor, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr::null_mut,
    sync::OnceLock,
};
use windows_sys::{
    Win32::{
        Foundation::{GlobalFree, HGLOBAL, HWND},
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW},
        System::{
            DataExchange::{
                CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats,
                GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
                OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{
                GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
            },
            Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_PRIVATEFIRST, CF_PRIVATELAST, CF_UNICODETEXT},
            WindowsProgramming::{DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE},
        },
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
    },
    core::w,
};

const MAX_TEXT: usize = 1024 * 1024;
const MAX_PATH_UNITS: usize = 32767;
const MAX_FILES: usize = 7;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_BATCH_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 8192 * 2048;
const MAX_IMAGE_SIDE: u32 = 8192;
const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
const DROP_HEADER: usize = 20;
const DIB_V5_HEADER: usize = 124;

struct RegisteredFormats {
    png: u32,
    ours: u32,
    exclude: u32,
    history: u32,
    cloud: u32,
    ignore: u32,
    password: u32,
    cut: u32,
}

fn formats() -> &'static RegisteredFormats {
    static FORMATS: OnceLock<RegisteredFormats> = OnceLock::new();
    FORMATS.get_or_init(|| {
        // SAFETY: each name is NUL terminated and the callback retains no pointer.
        unsafe {
            RegisteredFormats {
                png: RegisterClipboardFormatW(w!("PNG")),
                ours: RegisterClipboardFormatW(w!("HyperConnect-RS.PairedClipboard")),
                exclude: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
                password: RegisterClipboardFormatW(w!("KeePass Clipboard")),
                cut: RegisterClipboardFormatW(w!("Preferred DropEffect")),
            }
        }
    })
}

/// A fresh interactive Windows session can have sequence 0 and no formats.
pub fn sequence() -> u32 {
    // SAFETY: this API has no preconditions and returns only a sequence number.
    unsafe { GetClipboardSequenceNumber() }
}

/// Zero may also mean that read access was denied. Only trust it when we
/// could actually open an empty clipboard, never as a signal to send old data.
pub fn baseline() -> Option<u32> {
    let seq = sequence();
    if seq != 0 {
        return Some(seq);
    }
    let clipboard = Clipboard::open(null_mut())?;
    (sequence() == 0 && clipboard.empty()).then_some(0)
}

struct Clipboard;
impl Clipboard {
    fn open(owner: HWND) -> Option<Self> {
        // SAFETY: owner is null for reading or a live window on the current thread.
        for attempt in 0..6 {
            // SAFETY: no data is inspected until the lock is acquired. The
            // caller checks the expected sequence again while holding it.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Some(Self);
            }
            if attempt < 5 {
                std::thread::sleep(std::time::Duration::from_millis(8));
            }
        }
        None
    }

    fn empty(&self) -> bool {
        // SAFETY: this guard holds the clipboard open throughout the check.
        unsafe { CountClipboardFormats() == 0 }
    }

    fn block(&self, format: u32, limit: usize) -> Option<Vec<u8>> {
        self.with_bytes(format, |bytes| {
            (bytes.len() <= limit).then(|| bytes.to_vec())
        })?
    }

    fn with_bytes<T>(&self, format: u32, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
        if !available(format) {
            return None;
        }
        // SAFETY: self holds the open clipboard. All callers pass formats
        // whose contents are HGLOBAL, never GDI object handles.
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let len = GlobalSize(handle);
            if len == 0 || len > isize::MAX as usize {
                return None;
            }
            let data = GlobalLock(handle).cast::<u8>();
            if data.is_null() {
                return None;
            }
            let _lock = MemoryLock(handle);
            Some(read(std::slice::from_raw_parts(data, len)))
        }
    }

    fn eligible(&self, formats: &RegisteredFormats) -> bool {
        if [
            formats.ours,
            formats.exclude,
            formats.ignore,
            formats.password,
        ]
        .into_iter()
        .any(available)
        {
            return false;
        }
        for flag in [formats.history, formats.cloud] {
            if available(flag) && self.dword(flag) != Some(1) {
                return false;
            }
        }
        let mut current = 0;
        // SAFETY: self keeps the clipboard open for EnumClipboardFormats.
        loop {
            current = unsafe { EnumClipboardFormats(current) };
            if current == 0 {
                return true;
            }
            if (u32::from(CF_PRIVATEFIRST)..=u32::from(CF_PRIVATELAST)).contains(&current) {
                return false;
            }
        }
    }

    fn dword(&self, format: u32) -> Option<u32> {
        self.with_bytes(format, |b| read_u32(b, 0))?
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: only instantiated after an OpenClipboard succeeds.
        unsafe { CloseClipboard() };
    }
}

struct MemoryLock(HGLOBAL);
impl Drop for MemoryLock {
    fn drop(&mut self) {
        // SAFETY: one unlock for a successful GlobalLock.
        unsafe { GlobalUnlock(self.0) };
    }
}

fn available(format: u32) -> bool {
    // SAFETY: the API checks the current registration for this numeric format.
    format != 0 && unsafe { IsClipboardFormatAvailable(format) != 0 }
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_text(bytes: &[u8]) -> Option<String> {
    let wide: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .take(MAX_TEXT + 1)
        .map(|&word| u16::from_le_bytes(word))
        .take_while(|&w| w != 0)
        .collect();
    let end = wide.len().checked_mul(2)?;
    if wide.is_empty() || bytes.get(end..end + 2)? != [0, 0] {
        return None;
    }
    let value = String::from_utf16(&wide).ok()?;
    (value.len() <= MAX_TEXT).then_some(value)
}

fn decode_drop(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let offset = read_u32(bytes, 0)? as usize;
    let wide = read_u32(bytes, 16)?;
    if offset < DROP_HEADER || !offset.is_multiple_of(2) || wide == 0 {
        return None;
    }
    let names = bytes.get(offset..)?;
    let mut entry = Vec::new();
    let mut files = Vec::new();
    for &word in names.as_chunks::<2>().0 {
        let word = u16::from_le_bytes(word);
        if word == 0 {
            if entry.is_empty() {
                return (!files.is_empty()).then_some(files);
            }
            if files.len() == MAX_FILES {
                return None;
            }
            files.push(PathBuf::from(OsString::from_wide(&entry)));
            entry.clear();
        } else {
            if entry.len() >= MAX_PATH_UNITS {
                return None;
            }
            entry.push(word);
        }
    }
    None
}

fn encode_drop(files: &[PathBuf]) -> Option<Vec<u8>> {
    if files.is_empty() || files.len() > MAX_FILES {
        return None;
    }
    let mut bytes = vec![0; DROP_HEADER];
    bytes[0..4].copy_from_slice(&(DROP_HEADER as u32).to_le_bytes());
    bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
    for file in files {
        let path = file.as_os_str();
        let mut len = 0;
        for word in path.encode_wide() {
            if word == 0 || len == MAX_PATH_UNITS {
                return None;
            }
            bytes.extend_from_slice(&word.to_le_bytes());
            len += 1;
        }
        if len == 0 {
            return None;
        }
        bytes.extend_from_slice(&[0, 0]);
    }
    bytes.extend_from_slice(&[0, 0]);
    Some(bytes)
}

fn ordinary_component(part: &OsStr) -> bool {
    let Some(part) = part.to_str() else {
        return false;
    };
    if part.ends_with([' ', '.'])
        || part
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    // DOS device aliases can resolve even inside directory paths and with
    // filename extensions. Never open one as a clipboard file.
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|tail| {
            matches!(
                tail,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

fn local_drive(path: &Path) -> Option<u8> {
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let drive = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
        _ => return None,
    };
    if parts.next()? != Component::RootDir {
        return None;
    }
    let mut any = false;
    for part in parts {
        let Component::Normal(part) = part else {
            return None;
        };
        if !ordinary_component(part) {
            return None;
        }
        any = true;
    }
    any.then_some(drive)
}

fn checked_local_file(path: &Path) -> Option<u64> {
    let drive = local_drive(path)?;
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a valid, terminated drive root.
    let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
    if !matches!(
        drive_type,
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK | DRIVE_CDROM
    ) {
        return None;
    }
    // Walk from the root before accessing the file. Checking only the leaf
    // would follow a junction or a link in a parent directory first.
    let mut path_so_far = PathBuf::new();
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        path_so_far.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path_so_far).ok()?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        if components.peek().is_none() {
            return (metadata.is_file() && metadata.len() <= MAX_FILE_BYTES)
                .then_some(metadata.len());
        }
        if !metadata.is_dir() {
            return None;
        }
    }
    None
}

fn validate_files(files: &[PathBuf]) -> Option<()> {
    if files.len() > MAX_FILES {
        return None;
    }
    let mut total = 0u64;
    for entry in files {
        total = total.checked_add(checked_local_file(entry)?)?;
        if total > MAX_BATCH_BYTES {
            return None;
        }
    }
    Some(())
}

fn dimensions_ok(width: u32, height: u32) -> bool {
    (1..=MAX_IMAGE_SIDE).contains(&width)
        && (1..=MAX_IMAGE_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some((MAX_IMAGE_BYTES * 2) as u64);
    limits
}

fn decode_image(bytes: &[u8], format: ImageFormat) -> Option<RgbaImage> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if !dimensions_ok(width, height) {
        return None;
    }
    decoder.set_limits(limits()).ok()?;
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgba8())
}

fn decode_dib(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.len() > MAX_IMAGE_BYTES + 64 * 1024 {
        return None;
    }
    // V5 DIBs may reference a local or network color profile. Decode only the
    // inline pixels and never open a profile from clipboard-controlled paths.
    let header = read_u32(bytes, 0)? as usize;
    if header == DIB_V5_HEADER && matches!(read_u32(bytes, 56)?, 0x4c494e4b | 0x4d424544) {
        return None;
    }
    // Standalone BMP and packed V4/V5 clipboard bitmaps can position their
    // masks differently. Give the decoder an explicit pixel offset because
    // in a V4/V5 clipboard header the masks are already included in the header.
    let bmp;
    let decoder = if matches!(header, 108 | DIB_V5_HEADER) && read_u32(bytes, 16)? == 3 {
        let colors = read_u32(bytes, 32)? as usize;
        let offset = header.checked_add(colors.checked_mul(4)?)?;
        let _ = bytes.get(offset..)?;
        let mut data = Vec::with_capacity(bytes.len() + 14);
        data.extend_from_slice(b"BM");
        data.extend_from_slice(&((bytes.len() + 14) as u32).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&((offset + 14) as u32).to_le_bytes());
        data.extend_from_slice(bytes);
        bmp = data;
        image::codecs::bmp::BmpDecoder::new(Cursor::new(bmp.as_slice())).ok()?
    } else {
        image::codecs::bmp::BmpDecoder::new_without_file_header(Cursor::new(bytes)).ok()?
    };
    let (width, height) = decoder.dimensions();
    if !dimensions_ok(width, height) {
        return None;
    }
    Some(DynamicImage::from_decoder(decoder).ok()?.into_rgba8())
}

fn encode_dib(image: &RgbaImage) -> Option<Vec<u8>> {
    let (width, height) = image.dimensions();
    if !dimensions_ok(width, height) {
        return None;
    }
    let mut bytes = vec![0; DIB_V5_HEADER];
    let mut set = |offset, value: u32| {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    set(0, DIB_V5_HEADER as u32);
    set(4, width);
    set(8, (-(height as i32)) as u32);
    set(12, (32 << 16) | 1);
    set(16, 3); // BI_BITFIELDS
    set(20, image.as_raw().len() as u32);
    set(40, 0x00ff0000);
    set(44, 0x0000ff00);
    set(48, 0x000000ff);
    set(52, 0xff000000);
    set(56, 0x73524742); // LCS_sRGB
    set(108, 4); // LCS_GM_IMAGES
    let pixels = image.as_raw();
    bytes.reserve(pixels.len());
    for &[r, g, b, a] in pixels.as_chunks::<4>().0 {
        bytes.extend_from_slice(&[b, g, r, a]);
    }
    Some(bytes)
}

fn encode_png(image: &RgbaImage, writer: impl Write) -> Option<()> {
    use image::ImageEncoder;
    image::codecs::png::PngEncoder::new(writer)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .ok()
}

enum RawClipboard {
    Files(Vec<PathBuf>),
    Image { bytes: Vec<u8>, png: bool },
    Text(String),
}

fn read_clipboard(expected: u32) -> Option<(RawClipboard, u32)> {
    let formats = formats();
    // A read has no clipboard owner. The guard always unlocks before closing.
    let clipboard = Clipboard::open(null_mut())?;
    if expected == 0 || sequence() != expected || !clipboard.eligible(formats) {
        return None;
    }
    let raw = if available(u32::from(CF_HDROP)) {
        // File cut operations are intentionally local. Sync publishes a copy.
        if clipboard
            .dword(formats.cut)
            .is_some_and(|value| value & 2 != 0 && value & 1 == 0)
        {
            return None;
        }
        let files = clipboard.with_bytes(u32::from(CF_HDROP), decode_drop)??;
        RawClipboard::Files(files)
    } else if let Some(bytes) = clipboard.block(formats.png, MAX_IMAGE_BYTES) {
        RawClipboard::Image { bytes, png: true }
    } else if let Some(text) = clipboard
        .with_bytes(u32::from(CF_UNICODETEXT), read_text)
        .flatten()
    {
        // Text applications can advertise a bitmap of the selection as an
        // alternate format. Preserve editable text in that case.
        RawClipboard::Text(text)
    } else {
        let bytes = [CF_DIBV5, CF_DIB]
            .into_iter()
            .find_map(|format| clipboard.block(u32::from(format), MAX_IMAGE_BYTES + 64 * 1024))?;
        RawClipboard::Image { bytes, png: false }
    };
    Some((raw, sequence()))
}

/// Read the particular copy identified by the caller's sequence. Decoding
/// image bytes and accessing selected files are done after closing the clipboard.
pub fn read_if_changed(expected: u32, outbound_image_dir: &Path) -> Option<Payload> {
    let (raw, observed) = read_clipboard(expected)?;
    let mut payload = Payload::default();
    match raw {
        RawClipboard::Text(text) => payload.text = Some(text),
        RawClipboard::Files(files) => {
            validate_files(&files)?;
            payload.files = files;
        }
        RawClipboard::Image { bytes, png } => {
            let image = if png {
                decode_image(&bytes, ImageFormat::Png)?
            } else {
                decode_dib(&bytes)?
            };
            fs::create_dir_all(outbound_image_dir).ok()?;
            let mut temp = tempfile::Builder::new()
                .prefix("clipboard-")
                .suffix(".png")
                .tempfile_in(outbound_image_dir)
                .ok()?;
            encode_png(&image, temp.as_file_mut())?;
            if temp.as_file().metadata().ok()?.len() > MAX_FILE_BYTES || sequence() != observed {
                return None;
            }
            let (_, path) = temp.keep().ok()?;
            payload.files.push(path);
            return Some(payload);
        }
    }
    (sequence() == observed).then_some(payload)
}

struct OwnerWindow(HWND);
impl OwnerWindow {
    fn create() -> Option<Self> {
        // SAFETY: STATIC is a built-in system class. The hidden message window
        // remains owned by this thread through the synchronous write.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            None
        } else {
            Some(Self(hwnd))
        }
    }
}
impl Drop for OwnerWindow {
    fn drop(&mut self) {
        // SAFETY: this thread created and owns the window.
        unsafe { DestroyWindow(self.0) };
    }
}

struct WriteBlock {
    format: u32,
    handle: HGLOBAL,
}
impl WriteBlock {
    fn new(format: u32, bytes: &[u8]) -> Option<Self> {
        if format == 0 || bytes.is_empty() {
            return None;
        }
        // SAFETY: allocate exactly bytes.len() writable bytes. The lock guard
        // unlocks them before transfer to the clipboard.
        unsafe {
            let block = Self {
                format,
                handle: GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()),
            };
            if block.handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(block.handle).cast::<u8>();
            if ptr.is_null() {
                return None;
            }
            let _lock = MemoryLock(block.handle);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            Some(block)
        }
    }

    fn publish(mut self, _: &Clipboard) -> Option<()> {
        // SAFETY: the clipboard is owned by this thread's window and the
        // handle is movable, initialized and unlocked.
        if unsafe { SetClipboardData(self.format, self.handle) }.is_null() {
            return None;
        }
        self.handle = null_mut();
        Some(())
    }
}
impl Drop for WriteBlock {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: the OS takes ownership only after a successful write.
            unsafe { GlobalFree(self.handle) };
        }
    }
}

fn image_for_file(path: &Path) -> Option<RgbaImage> {
    let format = match path
        .extension()
        .and_then(OsStr::to_str)?
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::WebP,
        "bmp" => ImageFormat::Bmp,
        _ => return None,
    };
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    decode_image(&bytes, format)
}

/// Bounded thumbnail for a clipboard entry. Recheck the local path before
/// opening it, even if the drop list was validated earlier.
pub fn preview_image(path: &Path) -> Option<RgbaImage> {
    checked_local_file(path)?;
    let pixels = image_for_file(path)?;
    Some(
        DynamicImage::ImageRgba8(pixels)
            .thumbnail(96, 96)
            .into_rgba8(),
    )
}

/// Place the paired device's content on the clipboard if the user has not
/// copied something newer. Return our committed sequence for echo suppression.
pub fn write_if_unchanged(expected: u32, payload: &Payload) -> Option<u32> {
    write_if_unchanged_while(expected, payload, || true)
}

/// The last validation runs before the clipboard is emptied, after any disk
/// and image decoding work. The caller can reject a disconnected session.
pub fn write_if_unchanged_while(
    expected: u32,
    payload: &Payload,
    valid: impl Fn() -> bool,
) -> Option<u32> {
    if !valid() || sequence() != expected {
        return None;
    }
    let data = encode_blocks(payload)?;
    let owner = OwnerWindow::create()?;
    let clipboard = Clipboard::open(owner.0)?;
    if sequence() != expected || (expected == 0 && !clipboard.empty()) || !valid() {
        return None;
    }
    // SAFETY: open belongs to owner, a live window on the same thread.
    if unsafe { EmptyClipboard() } == 0 {
        return None;
    }
    // The privacy and echo markers are published before any content formats.
    for block in data {
        block.publish(&clipboard)?;
    }
    let written = sequence();
    // Windows can synthesize CF_TEXT or CF_DIB when CloseClipboard runs.
    // Only include those extra increments if our marker is still present.
    // A local copy made after release must be seen by the next poll.
    drop(clipboard);
    drop(owner);
    let committed = sequence();
    Some(if committed != written && available(formats().ours) {
        committed
    } else {
        written
    })
}

// Finish all fallible encodes and allocations before emptying the clipboard.
fn encode_blocks(payload: &Payload) -> Option<Vec<WriteBlock>> {
    validate_files(&payload.files)?;
    let formats = formats();
    let mut data = vec![
        WriteBlock::new(formats.ours, &[0; 4])?,
        WriteBlock::new(formats.exclude, &[0; 4])?,
    ];
    if let [file] = &payload.files[..]
        && let Some(image) = image_for_file(file)
    {
        let mut png = Vec::new();
        if encode_png(&image, &mut png).is_some() && png.len() <= MAX_IMAGE_BYTES {
            data.extend(WriteBlock::new(formats.png, &png));
        }
        data.push(WriteBlock::new(u32::from(CF_DIBV5), &encode_dib(&image)?)?);
    }
    if !payload.files.is_empty() {
        data.push(WriteBlock::new(
            u32::from(CF_HDROP),
            &encode_drop(&payload.files)?,
        )?);
    }
    if let Some(text) = &payload.text {
        if text.is_empty() || text.len() > MAX_TEXT || text.contains('\0') {
            return None;
        }
        let wide: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        data.push(WriteBlock::new(u32::from(CF_UNICODETEXT), &wide)?);
    }
    if data.len() == 2 {
        return None;
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "manual: writes generated, excluded fixtures only while the interactive clipboard starts empty"]
    fn live_empty_clipboard_inbound_formats() {
        assert_eq!(
            std::env::var("HC_TEST_EMPTY_CLIPBOARD").as_deref(),
            Ok("yes")
        );
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("HC-clip-image.png");
        let pixels = RgbaImage::from_fn(84, 56, |x, y| image::Rgba([x as u8, y as u8, 83, 255]));
        pixels.save(&image).unwrap();
        let file = dir.path().join("HC-clip-file.txt");
        fs::write(&file, b"HyperConnect-RS clipboard fixture").unwrap();
        let mut seq = baseline().expect("clipboard not available");
        {
            let cb = Clipboard::open(null_mut()).unwrap();
            assert!(cb.empty() && sequence() == seq, "clipboard in use");
        }
        println!("clip_check initial_zero={}", seq == 0);
        for (i, payload) in [
            Payload {
                text: Some("剪贴板测试 HC-RS 6829".into()),
                files: vec![],
            },
            Payload {
                text: None,
                files: vec![image],
            },
            Payload {
                text: None,
                files: vec![file],
            },
        ]
        .iter()
        .enumerate()
        {
            assert!(write_if_unchanged_while(seq, payload, || false).is_none());
            let previous = seq;
            seq = write_if_unchanged(seq, payload).expect("write failed");
            assert_ne!(seq, previous);
            let actual = sequence();
            assert_eq!(actual, seq, "sequence changed while committing the sample");
            assert!(write_if_unchanged(previous, payload).is_none());
            assert!(read_if_changed(actual, dir.path()).is_none());
            let cb = Clipboard::open(null_mut()).unwrap();
            assert!(
                sequence() == actual && available(formats().ours) && available(formats().exclude)
            );
            if i == 0 {
                let text = cb
                    .with_bytes(u32::from(CF_UNICODETEXT), read_text)
                    .flatten();
                assert!(text == payload.text);
            } else {
                let files = cb
                    .with_bytes(u32::from(CF_HDROP), decode_drop)
                    .flatten()
                    .unwrap();
                assert!(files == payload.files);
                if i == 1 {
                    let png = cb.block(formats().png, MAX_IMAGE_BYTES).unwrap();
                    assert!(decode_image(&png, ImageFormat::Png).as_ref() == Some(&pixels));
                    let dib = cb.block(u32::from(CF_DIBV5), MAX_IMAGE_BYTES).unwrap();
                    assert!(decode_dib(&dib).as_ref() == Some(&pixels));
                } else {
                    assert!(fs::read(&files[0]).unwrap() == b"HyperConnect-RS clipboard fixture");
                }
            }
            println!(
                "clip_check format={} verified=true echo_blocked=true sequence_stable={}",
                ["unicode", "png_dib_files", "files"][i],
                actual == seq
            );
            seq = actual;
        }
        let owner = OwnerWindow::create().unwrap();
        let _cb = Clipboard::open(owner.0).unwrap();
        if sequence() == seq && available(formats().ours) {
            // SAFETY: an unchanged test item is still current and we hold the lock.
            assert_ne!(unsafe { EmptyClipboard() }, 0);
        }
    }

    #[test]
    fn synthetic_windows_blocks_round_trip_without_opening_the_user_clipboard() {
        use windows_sys::Win32::UI::Shell::DragQueryFileW;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("测试.png");
        let pixels = RgbaImage::from_pixel(3, 4, image::Rgba([11, 22, 33, 255]));
        pixels.save(&file).unwrap();
        let thumb = preview_image(&file).unwrap();
        assert_eq!(thumb.width() * 4, thumb.height() * 3);
        let payload = Payload {
            text: Some("合成测试🧪".into()),
            files: vec![file.clone()],
        };
        let data = encode_blocks(&payload).unwrap();
        let formats = formats();
        assert_eq!(data[0].format, formats.ours);
        assert_eq!(data[1].format, formats.exclude);
        let block = |fmt| data.iter().find(|b| b.format == fmt).unwrap().handle;
        let read = |fmt| {
            let h = block(fmt);
            // SAFETY: private, initialized HGLOBALs, owned by data throughout the test.
            unsafe {
                let p = GlobalLock(h).cast::<u8>();
                assert!(!p.is_null());
                let _lock = MemoryLock(h);
                std::slice::from_raw_parts(p, GlobalSize(h)).to_vec()
            }
        };
        let drop = block(u32::from(CF_HDROP));
        let mut name = [0u16; 1024];
        // SAFETY: the shell reads a local HDROP and writes within name.
        let n = unsafe { DragQueryFileW(drop, 0, name.as_mut_ptr(), name.len() as u32) };
        assert_eq!(
            PathBuf::from(OsString::from_wide(&name[..n as usize])),
            file
        );
        assert_eq!(
            decode_drop(&read(u32::from(CF_HDROP))).unwrap(),
            payload.files
        );
        assert_eq!(read_text(&read(u32::from(CF_UNICODETEXT))), payload.text);
        assert_eq!(decode_dib(&read(u32::from(CF_DIBV5))).unwrap(), pixels);
        assert_eq!(
            decode_image(&read(formats.png), ImageFormat::Png).unwrap(),
            pixels
        );
        assert!(encode_blocks(&Payload::default()).is_none());
    }

    #[test]
    fn unicode_text_and_file_lists_have_bounded_terminators() {
        let text = "第一行\n🪟";
        let bytes: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(read_text(&bytes).as_deref(), Some(text));
        assert!(read_text(&bytes[..bytes.len() - 2]).is_none());
        assert!(read_text(&[0x00, 0xd8, 0x00, 0x00]).is_none());
        let files = [
            PathBuf::from(r"C:\临时\一.txt"),
            PathBuf::from(r"D:\临时\🪟.png"),
        ];
        let encoded = encode_drop(&files).unwrap();
        assert_eq!(decode_drop(&encoded).unwrap(), files);
        assert!(decode_drop(&encoded[..encoded.len() - 2]).is_none());
        let mut forged = encoded;
        forged[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(decode_drop(&forged).is_none());
    }

    #[test]
    fn remote_devices_streams_and_relative_paths_are_rejected() {
        for path in [
            r"\\server\share\note.txt",
            r"\\.\C:\temp\file.txt",
            r"C:note.txt",
            r"C:\temp\..\note.txt",
            r"C:\temp\note.txt:secret",
            r"C:\temp\COM1.txt",
            r"C:\temp\AUX .txt",
            r"C:\temp\trailing.",
            r"\note.txt",
            r"C:\",
        ] {
            assert_eq!(local_drive(Path::new(path)), None, "{path}");
        }
        assert_eq!(local_drive(Path::new(r"C:\temp\文件.txt")), Some(b'C'));
    }

    #[test]
    fn top_down_dib_preserves_rgba_and_rejects_bad_images() {
        let image = RgbaImage::from_raw(
            2,
            2,
            vec![
                31, 81, 191, 255, 72, 133, 62, 200, 49, 70, 91, 155, 3, 5, 13, 22,
            ],
        )
        .unwrap();
        let mut dib = encode_dib(&image).unwrap();
        assert_eq!(decode_dib(&dib), Some(image));
        assert!(decode_dib(&dib[..DIB_V5_HEADER + 4]).is_none());
        dib[56..60].copy_from_slice(&0x4c494e4bu32.to_le_bytes());
        assert!(decode_dib(&dib).is_none());
        assert!(!dimensions_ok(8192, 8192));
    }
}
