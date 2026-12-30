//! Read-only photo index for one account session. The caller supplies an
//! authorized JSON response, then plaintext thumbnails. No SSO, HTTP, disk
//! access or fallback to another application's cache occurs here.
use super::ByteBudgetThumbCache;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, HashSet},
    io::Cursor,
};
use thiserror::Error;
use uuid::Uuid;

const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 500;
const MAX_THUMB_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 2048;
const CACHE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GalleryError {
    #[error("invalid gallery page")]
    InvalidPage,
    #[error("gallery access needs to be rechecked")]
    AccessChanged,
    #[error("gallery service returned an error")]
    Service(i32),
    #[error("gallery pagination stopped progressing")]
    CursorLoop,
    #[error("discarded a stale gallery response")]
    Stale,
    #[error("thumbnail unavailable or protected")]
    Unavailable,
    #[error("invalid or oversized thumbnail")]
    InvalidThumbnail,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress {
    More,
    Complete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbnailSize {
    Small,
    Large,
}

impl ThumbnailSize {
    fn key(self, id: &str) -> String {
        match self {
            Self::Small => format!("s:{id}"),
            Self::Large => format!("l:{id}"),
        }
    }
}

/// Clone before dispatch. Do not log the opaque continuation data.
#[derive(Clone)]
pub struct PageRequest {
    revision: Uuid,
    tag: String,
    extra: String,
}

impl PageRequest {
    pub fn sync_tag(&self) -> &str {
        &self.tag
    }
    pub fn sync_extra_info(&self) -> &str {
        &self.extra
    }
}

/// Display metadata shared by the timeline and Recently Deleted. Never keep
/// the full EXIF object (which can include location or device identifiers).
#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct MediaInfo {
    pub date_taken: u64,
    pub file_size: Option<u64>,
    pub dimensions: Option<(u32, u32)>,
    pub rotation: Option<u16>,
    pub codec: Option<String>,
    pub bit_rate: Option<u64>,
}

impl MediaInfo {
    pub fn from_cloud(date_taken: u64, size: Option<u64>, exif: Option<&RawValue>) -> Self {
        let mut info = Self {
            date_taken,
            file_size: size.filter(|&n| n > 0),
            ..Default::default()
        };
        let Some(serde_json::Value::Object(fields)) =
            exif.and_then(|v| serde_json::from_str(v.get()).ok())
        else {
            return info;
        };
        let number = |name: &str| {
            let value = fields.get(name)?;
            value.as_u64().or_else(|| value.as_str()?.parse().ok())
        };
        let dimension = |name| u32::try_from(number(name)?).ok().filter(|&n| n > 0);
        info.dimensions = dimension("imageWidth").zip(dimension("imageLength"));
        info.rotation = match number("orientation") {
            Some(0 | 1 | 2) => Some(0),
            Some(3 | 4 | 180) => Some(180),
            Some(5 | 6 | 90) => Some(90),
            Some(7 | 8 | 270) => Some(270),
            _ => None,
        };
        info.codec = fields
            .get("codecName")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| (1..=48).contains(&s.len()) && !s.contains(char::is_control))
            .map(str::to_owned);
        info.bit_rate = number("bitRate").filter(|&n| n > 0);
        info
    }
}

/// A snapshot of a specific revision. An update or removal invalidates old
/// thumbnail work even when a new session contains the very same file ID.
#[derive(Clone, serde::Serialize, Deserialize)]
pub struct Photo {
    id: String,
    group: String,
    tag: Option<String>,
    #[serde(skip, default = "Uuid::new_v4")]
    revision: Uuid,
    info: MediaInfo,
    sort_time: u64,
    video_seconds: Option<u32>,
    thumbnail_urls: [Option<String>; 2],
    #[serde(skip)]
    dimensions: [Option<(u32, u32)>; 2],
    file_name: Option<String>,
    pub(super) sha1: Option<String>,
}

impl Photo {
    pub fn album_id(&self) -> &str {
        &self.group
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn tag(&self) -> Option<&str> {
        self.tag.as_deref()
    }
    pub fn checksum(&self) -> Option<&str> {
        self.sha1.as_deref()
    }
    pub fn date_taken(&self) -> u64 {
        self.info.date_taken
    }
    pub fn info(&self) -> &MediaInfo {
        &self.info
    }
    pub fn display_time(&self) -> u64 {
        if self.date_taken() != 0 {
            self.date_taken()
        } else {
            self.sort_time
        }
    }
    /// Some(0) denotes a video with no usable duration.
    pub fn video_seconds(&self) -> Option<u32> {
        self.video_seconds
    }
    pub fn has_thumbnail(&self) -> bool {
        self.supports(ThumbnailSize::Small)
    }
    pub fn supports(&self, size: ThumbnailSize) -> bool {
        self.thumbnail_url(size).is_some()
    }
    /// A service-provided media URL. Keep it in the authorized reader.
    pub fn thumbnail_url(&self, size: ThumbnailSize) -> Option<&str> {
        self.thumbnail_urls[size as usize].as_deref()
    }
    pub fn file_name(&self) -> Option<&str> {
        self.file_name.as_deref()
    }
    pub fn file_size(&self) -> Option<u64> {
        self.info.file_size
    }
}

pub struct Thumbnail<'a> {
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
}

pub struct PhotoCatalog {
    next: PageRequest,
    seen: HashSet<(String, String)>,
    photos: BTreeMap<String, Photo>,
    albums: BTreeMap<String, String>,
    thumbnails: ByteBudgetThumbCache,
}

impl Default for PhotoCatalog {
    fn default() -> Self {
        Self {
            next: PageRequest {
                revision: Uuid::new_v4(),
                tag: "0".into(),
                extra: String::new(),
            },
            seen: HashSet::new(),
            photos: BTreeMap::new(),
            albums: BTreeMap::new(),
            thumbnails: ByteBudgetThumbCache::new(CACHE_BYTES),
        }
    }
}

enum TimelineItem {
    Photo(Box<Photo>),
    Album(String),
    Removed,
}

fn timeline_item(
    raw: &RawValue,
    revision: Uuid,
    videos: bool,
) -> Result<(String, TimelineItem), GalleryError> {
    use GalleryError::InvalidPage;
    let row: Row = serde_json::from_str(raw.get()).map_err(|_| InvalidPage)?;
    let id = row.id.decimal()?;
    // Album rows, excluded groups, tombstones and encrypted media
    // must also evict any previously visible version of the same ID.
    if !row.status.active()?
        || row.delete_time.unwrap_or(0) != 0
        || row.is_hidden
        || row.encrypt_info.is_some()
    {
        return Ok((id, TimelineItem::Removed));
    }
    if videos && row.kind.as_deref() == Some("group") && !matches!(id.as_str(), "0" | "1000") {
        if let Some(name) = row.file_name.filter(|v| !v.trim().is_empty()) {
            return Ok((
                id,
                TimelineItem::Album(name.chars().filter(|c| !c.is_control()).take(160).collect()),
            ));
        }
        return Ok((id, TimelineItem::Removed));
    }
    if row.kind.as_deref() != Some("image") && !(videos && row.kind.as_deref() == Some("video")) {
        return Ok((id, TimelineItem::Removed));
    }
    let group = row.group_id.ok_or(InvalidPage)?.decimal()?;
    if matches!(group.as_str(), "0" | "1000") {
        return Ok((id, TimelineItem::Removed));
    }
    let photo = TimelineItem::Photo(Box::new(Photo {
        id: id.clone(),
        group,
        tag: row.tag.and_then(|v| v.decimal().ok()).filter(|t| t != "0"),
        revision,
        info: MediaInfo::from_cloud(
            row.date_taken.unwrap_or(0),
            row.size,
            row.exif_info.as_deref(),
        ),
        video_seconds: (row.kind.as_deref() == Some("video")).then(|| match row.duration {
            Some(Field::Number(n)) => u32::try_from(n).unwrap_or_default(),
            Some(Field::Text(t)) => t.parse().unwrap_or_default(),
            None => 0,
        }),
        sort_time: row.sort_time.or(row.date_taken).unwrap_or(0),
        thumbnail_urls: [row.thumbnail_info, row.big_thumbnail_info].map(|value| {
            value
                .filter(|thumb| thumb.encrypt_info.is_none())
                .and_then(|thumb| thumb.data)
                .filter(|url| !url.is_empty() && url.len() <= 8192)
        }),
        dimensions: [None; 2],
        file_name: row.file_name,
        sha1: row.sha1,
    }));
    Ok((id, photo))
}

impl PhotoCatalog {
    /// A complete, filtered index for the account worker. The serialized
    /// metadata contains transient thumbnail URLs and must be protected.
    pub fn snapshot(&self) -> Option<Vec<u8>> {
        if !self.seen.is_empty() || self.next.tag == "0" {
            return None;
        }
        serde_json::to_vec(&(&self.next.tag, &self.next.extra, &self.photos, &self.albums)).ok()
    }

    /// Only accepts the caller's authenticated snapshot. Start a fresh
    /// revision and do not restore any image buffers or selection handles.
    pub fn from_snapshot(bytes: &[u8]) -> Option<Self> {
        let (tag, extra, photos, albums): (
            String,
            String,
            BTreeMap<String, Photo>,
            BTreeMap<String, String>,
        ) = serde_json::from_slice(bytes).ok()?;
        if tag.is_empty()
            || tag == "0"
            || !tag.bytes().all(|b| b.is_ascii_digit())
            || extra.len() > 4096
            || photos
                .iter()
                .any(|(id, p)| id != p.id() || matches!(p.album_id(), "0" | "1000"))
        {
            return None;
        }
        Some(Self {
            next: PageRequest {
                revision: Uuid::new_v4(),
                tag,
                extra,
            },
            photos,
            albums,
            ..Self::default()
        })
    }

    pub fn request(&self) -> PageRequest {
        self.next.clone()
    }

    /// Drop displayed media before reading the next page, preserving its
    /// continuation and the pagination-loop checks.
    pub fn clear_rows(&mut self) {
        self.photos.clear();
        self.albums.clear();
        self.thumbnails.clear();
    }

    /// Reset on logout, identity change or loss of gallery access.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn newest_first(&self) -> Vec<&Photo> {
        let mut items: Vec<_> = self.photos.values().collect();
        items.sort_by_key(|p| std::cmp::Reverse(p.sort_time));
        items
    }

    pub fn albums(&self) -> &BTreeMap<String, String> {
        &self.albums
    }

    pub fn is_current(&self, snapshot: &Photo) -> bool {
        self.photos
            .get(snapshot.id())
            .is_some_and(|p| p.revision == snapshot.revision)
    }

    /// Merge a committed server row without advancing the list cursor. Use the
    /// same visibility rules as sync and invalidate only this photo's handles.
    pub fn record_upload(
        &mut self,
        content: &RawValue,
        expected_id: &str,
        size: u64,
        checksum: &str,
    ) -> Result<(), GalleryError> {
        let (id, item) = timeline_item(content, Uuid::new_v4(), false)?;
        let TimelineItem::Photo(item) = item else {
            return Err(GalleryError::Unavailable);
        };
        if id != expected_id
            || item.file_size() != Some(size)
            || !item
                .checksum()
                .is_some_and(|s| s.eq_ignore_ascii_case(checksum))
            || item.tag().is_none()
        {
            return Err(GalleryError::InvalidPage);
        }
        for size in [ThumbnailSize::Small, ThumbnailSize::Large] {
            self.thumbnails.remove(&size.key(&id));
        }
        self.photos.insert(id, *item);
        Ok(())
    }

    /// Remove exactly the version acknowledged by a successful deletion.
    pub fn remove_current(&mut self, snapshot: &Photo) {
        if self.is_current(snapshot) {
            self.photos.remove(snapshot.id());
            for size in [ThumbnailSize::Small, ThumbnailSize::Large] {
                self.thumbnails.remove(&size.key(snapshot.id()));
            }
        }
    }

    /// Check the service result before interpreting any payload as a page.
    /// Validate every record before changing the index, cache or watermark.
    pub fn apply_response(
        &mut self,
        request: &PageRequest,
        data: &[u8],
    ) -> Result<Progress, GalleryError> {
        self.apply_rows(request, data, false)
    }

    /// Include video covers on the media timeline, with the same visibility rules as photos.
    pub fn apply_timeline(
        &mut self,
        request: &PageRequest,
        data: &[u8],
    ) -> Result<Progress, GalleryError> {
        self.apply_rows(request, data, true)
    }

    fn apply_rows(
        &mut self,
        request: &PageRequest,
        data: &[u8],
        videos: bool,
    ) -> Result<Progress, GalleryError> {
        use GalleryError::{CursorLoop, InvalidPage, Stale};
        if request.revision != self.next.revision {
            return Err(Stale);
        }
        if data.len() > MAX_PAGE_BYTES {
            return Err(InvalidPage);
        }
        let reply: Response<'_> = serde_json::from_slice(data).map_err(|_| InvalidPage)?;
        match reply.code {
            0 => {}
            // The service reports a changed E2EE state. Stop displaying cached
            // plaintext while the caller rechecks access; never retry blindly.
            11009 => {
                self.clear();
                return Err(GalleryError::AccessChanged);
            }
            code => return Err(GalleryError::Service(code)),
        }
        let page: Page<'_> =
            serde_json::from_str(reply.data.ok_or(InvalidPage)?.get()).map_err(|_| InvalidPage)?;
        let tag = page.sync_tag.decimal()?;
        let extra = page.sync_extra_info;
        if page.content.len() > MAX_ROWS || extra.len() > 4096 {
            return Err(InvalidPage);
        }
        if !page.last_page
            && ((tag == request.tag && extra == request.extra)
                || self.seen.contains(&(tag.clone(), extra.clone()))
                || self.seen.len() >= 4096)
        {
            return Err(CursorLoop);
        }
        let mut changes = BTreeMap::new();
        for raw in page.content {
            let (id, photo) = timeline_item(raw, request.revision, videos)?;
            if changes.insert(id, photo).is_some() {
                return Err(InvalidPage);
            }
        }
        for (id, photo) in changes {
            for size in [ThumbnailSize::Small, ThumbnailSize::Large] {
                self.thumbnails.remove(&size.key(&id));
            }
            self.photos.remove(&id);
            self.albums.remove(&id);
            match photo {
                TimelineItem::Photo(photo) => {
                    self.photos.insert(id, *photo);
                }
                TimelineItem::Album(name) => {
                    self.albums.insert(id, name);
                }
                TimelineItem::Removed => {}
            }
        }
        self.next = PageRequest {
            revision: Uuid::new_v4(),
            tag,
            extra,
        };
        if page.last_page {
            self.seen.clear();
            Ok(Progress::Complete)
        } else {
            self.seen
                .insert((request.tag.clone(), request.extra.clone()));
            Ok(Progress::More)
        }
    }

    pub(super) fn has_thumbnail_cached(&self, photo: &Photo, size: ThumbnailSize) -> bool {
        self.is_current(photo) && self.thumbnails.entries.contains_key(&size.key(photo.id()))
    }

    /// Decode off the UI thread. This method never opens a remote connection.
    pub fn put_thumbnail(&mut self, snapshot: &Photo, data: &[u8]) -> Result<(), GalleryError> {
        self.put_image(snapshot, ThumbnailSize::Small, data)
    }

    pub(super) fn put_image(
        &mut self,
        snapshot: &Photo,
        size: ThumbnailSize,
        data: &[u8],
    ) -> Result<(), GalleryError> {
        let item = self
            .photos
            .get_mut(&snapshot.id)
            .filter(|current| current.revision == snapshot.revision)
            .ok_or(GalleryError::Stale)?;
        if !item.supports(size) {
            return Err(GalleryError::Unavailable);
        }
        let (dimensions, pixels) = decode_thumbnail(data)?;
        self.thumbnails.insert(size.key(&item.id), pixels);
        item.dimensions[size as usize] = Some(dimensions);
        Ok(())
    }

    pub fn thumbnail(&mut self, snapshot: &Photo) -> Option<Thumbnail<'_>> {
        self.image(snapshot, ThumbnailSize::Small)
    }

    pub(super) fn image(&mut self, snapshot: &Photo, size: ThumbnailSize) -> Option<Thumbnail<'_>> {
        let current = self
            .photos
            .get(&snapshot.id)
            .filter(|current| current.revision == snapshot.revision)?;
        let (width, height) = current.dimensions[size as usize]?;
        Some(Thumbnail {
            width,
            height,
            bgra: self.thumbnails.get(&size.key(&current.id))?,
        })
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Field {
    Text(String),
    Number(u64),
}

impl Field {
    fn decimal(self) -> Result<String, GalleryError> {
        match self {
            Self::Number(n) => Ok(n.to_string()),
            Self::Text(s)
                if (1..=40).contains(&s.len())
                    && s.bytes().all(|c| c.is_ascii_digit())
                    && (s == "0" || !s.starts_with('0')) =>
            {
                Ok(s)
            }
            _ => Err(GalleryError::InvalidPage),
        }
    }

    fn active(self) -> Result<bool, GalleryError> {
        match self {
            Self::Number(0) => Ok(true),
            Self::Number(1 | 2) => Ok(false),
            Self::Text(s) if s == "custom" => Ok(true),
            Self::Text(s) if matches!(s.as_str(), "deleted" | "purged") => Ok(false),
            _ => Err(GalleryError::InvalidPage),
        }
    }
}

fn unsigned<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Option::<Field>::deserialize(d)?
        .map(|value| match value {
            Field::Number(n) => Ok(n),
            Field::Text(s) => s.parse().map_err(serde::de::Error::custom),
        })
        .transpose()
}

#[derive(Deserialize)]
struct Response<'a> {
    code: i32,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<'a> {
    sync_tag: Field,
    #[serde(default)]
    sync_extra_info: String,
    last_page: bool,
    #[serde(borrow)]
    content: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: Field,
    exif_info: Option<Box<RawValue>>,
    status: Field,
    tag: Option<Field>,
    file_name: Option<String>,
    #[serde(default, deserialize_with = "unsigned")]
    size: Option<u64>,
    sha1: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    duration: Option<Field>,
    group_id: Option<Field>,
    #[serde(default, deserialize_with = "unsigned")]
    date_taken: Option<u64>,
    #[serde(default, deserialize_with = "unsigned")]
    sort_time: Option<u64>,
    #[serde(default, deserialize_with = "unsigned")]
    delete_time: Option<u64>,
    #[serde(default)]
    is_hidden: bool,
    encrypt_info: Option<IgnoredAny>,
    thumbnail_info: Option<ThumbInfo>,
    big_thumbnail_info: Option<ThumbInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThumbInfo {
    data: Option<String>,
    encrypt_info: Option<IgnoredAny>,
}

pub fn decode_thumbnail(bytes: &[u8]) -> Result<((u32, u32), Vec<u8>), GalleryError> {
    if bytes.len() > MAX_THUMB_BYTES {
        return Err(GalleryError::InvalidThumbnail);
    }
    let format = image::guess_format(bytes).map_err(|_| GalleryError::InvalidThumbnail)?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return Err(GalleryError::InvalidThumbnail);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(CACHE_BYTES as u64);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| GalleryError::InvalidThumbnail)?;
    let (w, h) = decoder.dimensions();
    if !(1..=MAX_SIDE).contains(&w)
        || !(1..=MAX_SIDE).contains(&h)
        || decoder.total_bytes() > CACHE_BYTES as u64
    {
        return Err(GalleryError::InvalidThumbnail);
    }
    let orientation = decoder
        .orientation()
        .map_err(|_| GalleryError::InvalidThumbnail)?;
    let mut decoded =
        DynamicImage::from_decoder(decoder).map_err(|_| GalleryError::InvalidThumbnail)?;
    decoded.apply_orientation(orientation);
    let pixels = decoded.into_rgba8();
    let size = pixels.dimensions();
    let mut bgra = pixels.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok((size, bgra))
}

#[cfg(test)]
mod tests;
