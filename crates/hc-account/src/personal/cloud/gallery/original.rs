use super::{GalleryImage, SessionClient, Transport, media_url};
use crate::oidc::Failure;
use hc_cloud::gallery::catalog::Photo;
use hc_core::{sanitize_file_name, unique_destination_path};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops::FilterType};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;

const MAX_PREVIEW_FILE: u64 = 96 * 1024 * 1024;
const MAX_FILE: u64 = 2 * 1024 * 1024 * 1024;
const MAX_BLOCKS: usize = 512;

#[derive(Debug)]
pub(super) enum Error {
    Service(Failure),
    Format,
    Metadata,
    Integrity,
    Storage,
}

impl From<Failure> for Error {
    fn from(value: Failure) -> Self {
        Self::Service(value)
    }
}

impl Error {
    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Service(Failure::VerificationRequired) => "小米云服务要求额外验证。",
            Self::Service(Failure::Denied) => "当前云会话无权访问这张原图。",
            Self::Service(_) => "暂时无法读取云端原图。",
            Self::Format => "当前无法预览此格式或尺寸的原图，可尝试下载。",
            Self::Metadata => "云端缺少可核对的原图信息。",
            Self::Integrity => "原图校验失败，请刷新相册后重试",
            Self::Storage => "无法写入所选目录。",
        }
    }

    pub(super) fn invalidates_access(&self) -> bool {
        matches!(
            self,
            Self::Service(
                Failure::VerificationRequired | Failure::Denied | Failure::SessionExpired
            )
        )
    }
}

#[derive(Deserialize)]
struct Manifest {
    kss: Storage,
    #[serde(rename = "encryptInfo")]
    protection: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Storage {
    #[serde(default)]
    stat: Option<String>,
    blocks: Vec<Block>,
}

#[derive(Deserialize)]
struct Block {
    size: u64,
    sha1: Option<String>,
    url: Option<String>,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(rename = "encryptedSha1")]
    encrypted_checksum: Option<String>,
}

pub(super) struct Original<'a> {
    id: &'a str,
    video: bool,
    name: String,
    bytes: u64,
    sha1: &'a str,
}

fn valid_checksum(checksum: &str) -> bool {
    checksum.len() == 40 && checksum.bytes().all(|b| b.is_ascii_hexdigit())
}

impl<'a> Original<'a> {
    fn new(photo: &'a Photo, maximum: u64) -> Result<Self, Error> {
        Self::from_fields(
            photo.id(),
            photo.file_name(),
            photo.file_size(),
            photo.checksum(),
            photo.video_seconds().is_some(),
            maximum,
        )
    }

    pub(super) fn video(
        id: &'a str,
        name: &str,
        bytes: Option<u64>,
        sha1: Option<&'a str>,
    ) -> Result<Self, Error> {
        Self::from_fields(id, Some(name), bytes, sha1, true, 16 * 1024 * 1024 * 1024)
    }

    fn from_fields(
        id: &'a str,
        name: Option<&str>,
        bytes: Option<u64>,
        sha1: Option<&'a str>,
        video: bool,
        maximum: u64,
    ) -> Result<Self, Error> {
        let name = sanitize_file_name(name.ok_or(Error::Metadata)?).map_err(|_| Error::Metadata)?;
        let extension = Path::new(&name)
            .extension()
            .and_then(|s| s.to_str())
            .ok_or(Error::Format)?
            .to_ascii_lowercase();
        let supported = if video {
            matches!(
                extension.as_str(),
                "mp4" | "mov" | "3gp" | "m4v" | "webm" | "mkv"
            )
        } else {
            matches!(
                extension.as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "avif" | "heic" | "heif" | "gif"
            )
        };
        if !supported {
            return Err(Error::Format);
        }
        let bytes = bytes
            .filter(|n| (1..=maximum).contains(n))
            .ok_or(Error::Metadata)?;
        let sha1 = sha1
            .filter(|value| valid_checksum(value))
            .ok_or(Error::Metadata)?;
        Ok(Self {
            id,
            video,
            name,
            bytes,
            sha1,
        })
    }
}

fn verified_video_name(name: &str, head: &[u8]) -> Result<String, Error> {
    let ext = Path::new(name)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let valid = match ext.as_str() {
        "mp4" | "mov" | "3gp" | "m4v" => {
            head.get(4..8) == Some(b"ftyp")
                && !matches!(head.get(8..12), Some(b"heic" | b"heix" | b"mif1" | b"avif"))
        }
        "webm" | "mkv" => head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        _ => false,
    };
    valid.then(|| name.to_owned()).ok_or(Error::Format)
}

// Cloud originals can retain a .jpg display name after HEIF conversion.
// Only use a recognized image container, after checking every byte and digest.
fn verified_image_name(name: &str, head: &[u8]) -> Result<String, Error> {
    let path = Path::new(name);
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let actual = if head.get(4..8) == Some(b"ftyp")
        && matches!(
            head.get(8..12),
            Some(b"heic" | b"heix" | b"mif1" | b"hevc" | b"hevx")
        ) {
        "heic"
    } else {
        match image::guess_format(head) {
            Ok(ImageFormat::Jpeg) => "jpg",
            Ok(ImageFormat::Png) => "png",
            Ok(ImageFormat::WebP) => "webp",
            Ok(ImageFormat::Gif) => "gif",
            Ok(ImageFormat::Avif) => "avif",
            _ => return Err(Error::Format),
        }
    };
    if actual == ext || matches!((actual, ext.as_str()), ("jpg", "jpeg") | ("heic", "heif")) {
        Ok(name.to_owned())
    } else {
        let corrected = path.with_extension(actual);
        sanitize_file_name(corrected.to_str().ok_or(Error::Metadata)?).map_err(|_| Error::Metadata)
    }
}

async fn manifest(
    scope: &SessionClient,
    transport: &Transport,
    photo_info: &Original<'_>,
    max_blocks: usize,
) -> Result<Vec<Block>, Error> {
    scope.verify_privacy(transport).await?;
    let id = photo_info.id;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Metadata);
    }
    let path = format!("/mic/gallery/pc/v3/user/full/{id}/storage");
    let body = scope
        .resource(transport, "original", Method::GET, &path, &[])
        .await?;
    let manifest: Manifest = super::super::access::parse(&body)?;
    drop(body);
    if manifest.protection.is_some()
        || manifest
            .kss
            .blocks
            .iter()
            .any(|b| b.encrypted_checksum.as_ref().is_some_and(|s| !s.is_empty()))
    {
        return Err(Error::Service(Failure::VerificationRequired));
    }
    if manifest
        .kss
        .stat
        .as_deref()
        .is_some_and(|s| s != "OK" && s != "ok" && s != "0")
    {
        return Err(Error::Metadata);
    }
    let blocks = manifest.kss.blocks;
    if blocks.is_empty()
        || blocks.len() > max_blocks
        || blocks
            .iter()
            .try_fold(0u64, |total, b| total.checked_add(b.size))
            != Some(photo_info.bytes)
        || blocks.iter().any(|b| {
            b.size == 0
                || b.sha1
                    .as_deref()
                    .is_some_and(|s| !s.is_empty() && !valid_checksum(s))
        })
    {
        return Err(Error::Integrity);
    }
    Ok(blocks)
}

mod stream;
pub use stream::GalleryVideo;

async fn receive(
    scope: &SessionClient,
    transport: &Transport,
    media: &Client,
    photo_info: &Original<'_>,
    destination: Option<&Path>,
) -> Result<(NamedTempFile, String), Error> {
    let blocks = manifest(scope, transport, photo_info, MAX_BLOCKS).await?;
    let temp = match destination {
        Some(dir) if dir.is_absolute() && dir.is_dir() => NamedTempFile::new_in(dir),
        Some(_) => return Err(Error::Storage),
        None if photo_info.video => {
            let ext = Path::new(&photo_info.name)
                .extension()
                .and_then(|v| v.to_str())
                .ok_or(Error::Format)?;
            tempfile::Builder::new()
                .prefix("hc-video-")
                .suffix(&format!(".{ext}"))
                .tempfile()
        }
        None => NamedTempFile::new(),
    }
    .map_err(|_| Error::Storage)?;
    let output = temp.reopen().map_err(|_| Error::Storage)?;
    let mut output = tokio::fs::File::from_std(output);
    let mut checksum = Sha1::new();
    let mut prefix = Vec::with_capacity(32);
    for block in blocks {
        let url = block
            .url
            .iter()
            .chain(block.urls.iter())
            .find_map(|candidate| media_url(candidate))
            .ok_or(Error::Metadata)?;
        let mut response = media
            .get(url)
            .timeout(std::time::Duration::from_secs(90))
            .send()
            .await
            .map_err(|_| Error::Service(Failure::Network))?;
        if response.status() != StatusCode::OK {
            return Err(Error::Service(
                if matches!(
                    response.status(),
                    StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED
                ) {
                    Failure::Denied
                } else {
                    Failure::CloudUnavailable
                },
            ));
        }
        if response.content_length().is_some_and(|n| n != block.size) {
            return Err(Error::Integrity);
        }
        let mut bytes = 0u64;
        let mut hash = Sha1::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Error::Service(Failure::Network))?
        {
            bytes = bytes
                .checked_add(chunk.len() as u64)
                .filter(|n| *n <= block.size)
                .ok_or(Error::Integrity)?;
            prefix.extend_from_slice(&chunk[..chunk.len().min(32 - prefix.len())]);
            hash.update(&chunk);
            checksum.update(&chunk);
            output.write_all(&chunk).await.map_err(|_| Error::Storage)?;
        }
        if bytes != block.size
            || block.sha1.as_deref().is_some_and(|s| {
                !s.is_empty() && !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(s)
            })
        {
            return Err(Error::Integrity);
        }
    }
    if !format!("{:x}", checksum.finalize()).eq_ignore_ascii_case(photo_info.sha1) {
        return Err(Error::Integrity);
    }
    let name = if photo_info.video {
        verified_video_name(&photo_info.name, &prefix)?
    } else {
        verified_image_name(&photo_info.name, &prefix)?
    };
    output.sync_all().await.map_err(|_| Error::Storage)?;
    drop(output);
    Ok((temp, name))
}

pub(super) async fn download(
    scope: &SessionClient,
    transport: &Transport,
    media: &Client,
    photo: &Photo,
    directory: &Path,
) -> Result<PathBuf, Error> {
    let info = Original::new(photo, MAX_FILE)?;
    if !directory.is_absolute() {
        return Err(Error::Storage);
    }
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|_| Error::Storage)?;
    let (mut file, name) = receive(scope, transport, media, &info, Some(directory)).await?;
    scope.verify_privacy(transport).await?;
    for _ in 0..100 {
        let target = unique_destination_path(directory, &name).map_err(|_| Error::Storage)?;
        match file.persist_noclobber(&target) {
            Ok(_) => return Ok(target),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                file = error.file
            }
            Err(_) => return Err(Error::Storage),
        }
    }
    Err(Error::Storage)
}

pub(super) use stream::prepare as video;

pub(super) async fn preview(
    scope: &SessionClient,
    transport: &Transport,
    media: &Client,
    photo: &Photo,
) -> Result<GalleryImage, Error> {
    let info = Original::new(photo, MAX_PREVIEW_FILE)?;
    let (temp, name) = receive(scope, transport, media, &info, None).await?;
    let image = tokio::task::spawn_blocking(move || decode(temp, &name))
        .await
        .map_err(|_| Error::Format)??;
    scope.verify_privacy(transport).await?;
    Ok(image)
}

fn decode(temp: NamedTempFile, name: &str) -> Result<GalleryImage, Error> {
    #[cfg(windows)]
    if matches!(
        Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("heic" | "heif" | "avif")
    ) {
        // WIC opens the file without sharing write access. Close our write handle first.
        return wic::decode(&temp.into_temp_path());
    }
    let mut reader = ImageReader::open(temp.path())
        .map_err(|_| Error::Storage)?
        .with_guessed_format()
        .map_err(|_| Error::Format)?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(12000);
    limits.max_image_height = Some(12000);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| Error::Format)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > 32_000_000 {
        return Err(Error::Format);
    }
    let orientation = decoder.orientation().map_err(|_| Error::Format)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| Error::Format)?;
    image.apply_orientation(orientation);
    let image = if image.width() > 2560 || image.height() > 2560 {
        image.resize(2560, 2560, FilterType::Triangle)
    } else {
        image
    };
    let pixels = image.into_rgba8();
    let (width, height) = pixels.dimensions();
    let mut bgra = pixels.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2)
    }
    Ok(GalleryImage {
        width,
        height,
        bgra,
    })
}

#[cfg(windows)]
mod wic;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_extension_requires_a_matching_container() {
        let mp4 = b"\0\0\0\x18ftypisom";
        assert_eq!(verified_video_name("video.MP4", mp4).unwrap(), "video.MP4");
        assert!(verified_video_name("video.mp4", b"<html>").is_err());
        assert!(verified_video_name("video.exe", mp4).is_err());
        assert!(verified_video_name("video.mp4", b"\0\0\0\x18ftypheic").is_err());
    }

    #[test]
    fn verified_photos_use_the_actual_format_even_with_an_old_extension() {
        let heic = b"\0\0\0\x18ftypheic\0\0\0\0heicmif1";
        assert_eq!(
            verified_image_name("photo.jpg", heic).unwrap(),
            "photo.heic"
        );
        assert_eq!(verified_image_name("a.HEIF", heic).unwrap(), "a.HEIF");
        assert_eq!(
            verified_image_name("a.JPEG", b"\xff\xd8\xff\xe1").unwrap(),
            "a.JPEG"
        );
        assert!(matches!(
            verified_image_name("a.jpg", b"<html>"),
            Err(Error::Format)
        ));
    }
}
