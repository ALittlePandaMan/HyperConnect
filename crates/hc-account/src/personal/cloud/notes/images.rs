use crate::{
    oidc::Failure,
    personal::cloud::{
        SessionClient,
        access::{self, NOTE_FILE_COMMIT, NOTE_FILE_DOWNLOAD, NOTE_FILE_UPLOAD, Transport},
        gallery::media_url,
    },
};
use hc_cloud::notes::images::Attachment;
use image::{
    DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder,
    imageops::FilterType,
};
use md5::Md5;
use reqwest::{Client, Method, Response};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use sha1::{Digest, Sha1};
use std::{io::Cursor, sync::Arc, time::Duration};
use zeroize::Zeroizing;

const KIND: &str = "note_img";
const BLOCK_SIZE: usize = 4 * 1024 * 1024;
const MAX_IMAGE: usize = 20 * 1024 * 1024;
const MAX_INPUT: usize = 24 * 1024 * 1024;

pub struct NoteImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

fn decode(bytes: &[u8]) -> Result<DynamicImage, Failure> {
    if bytes.is_empty() || bytes.len() > MAX_INPUT {
        return Err(Failure::Invalid);
    }
    let format = image::guess_format(bytes).map_err(|_| Failure::Invalid)?;
    if !matches!(
        format,
        ImageFormat::Jpeg
            | ImageFormat::Png
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Gif
    ) {
        return Err(Failure::Invalid);
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(160 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| Failure::Invalid)?;
    let orientation = decoder.orientation().map_err(|_| Failure::Invalid)?;
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| Failure::Invalid)?;
    img.apply_orientation(orientation);
    Ok(img)
}

fn display(img: DynamicImage) -> Arc<NoteImage> {
    let img = if img.width().max(img.height()) > 2048 {
        img.resize(2048, 2048, FilterType::Triangle)
    } else {
        img
    };
    let (width, height) = (img.width(), img.height());
    let mut bgra = img.into_rgba8().into_raw();
    for pixel in bgra.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(NoteImage {
        width,
        height,
        bgra,
    })
}

pub(super) fn prepare(bytes: Vec<u8>) -> Result<(Vec<u8>, Arc<NoteImage>), Failure> {
    let mut image = decode(&bytes)?;
    if image.width().max(image.height()) > 4096 {
        image = image.resize(4096, 4096, FilterType::Lanczos3);
    }
    for quality in [90, 81, 72, 64, 56, 48, 40, 32, 24] {
        let mut output = Vec::new();
        JpegEncoder::new_with_quality(&mut output, quality)
            .encode_image(&image)
            .map_err(|_| Failure::Invalid)?;
        if output.len() <= MAX_IMAGE {
            let preview = display(decode(&output)?);
            return Ok((output, preview));
        }
    }
    Err(Failure::Invalid)
}

fn media() -> Result<Client, Failure> {
    Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| Failure::Network)
}

async fn read(mut response: Response, max: usize) -> Result<Vec<u8>, Failure> {
    match response.status().as_u16() {
        200 => (),
        401 | 403 => return Err(Failure::Denied),
        _ => return Err(Failure::CloudUnavailable),
    }
    if response.content_length().is_some_and(|n| n > max as u64) {
        return Err(Failure::Invalid);
    }
    let mut output = Vec::new();
    while let Some(bytes) = response.chunk().await.map_err(|_| Failure::Network)? {
        if output.len().saturating_add(bytes.len()) > max {
            return Err(Failure::Invalid);
        }
        output.extend_from_slice(&bytes);
    }
    Ok(output)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grant {
    file_id: Option<Box<RawValue>>,
    upload_id: Option<Box<RawValue>>,
    kss: Option<UploadPlan>,
    encrypt_info: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct UploadPlan {
    file_meta: String,
    node_urls: Vec<String>,
    block_metas: Vec<BlockPlan>,
    secure_key: Option<ScopedKey>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct ScopedKey(String);

impl Drop for ScopedKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

#[derive(Deserialize)]
struct BlockPlan {
    block_meta: String,
    is_existed: Option<Value>,
}

#[derive(Deserialize)]
struct BlockAck {
    commit_meta: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    file_id: Box<RawValue>,
}

fn scalar(raw: &RawValue) -> String {
    serde_json::from_str(raw.get()).unwrap_or_else(|_| raw.get().to_owned())
}

fn valid_meta(meta: &str) -> bool {
    !meta.is_empty() && meta.len() <= 8192
}

fn storage_url(raw: &str) -> Option<reqwest::Url> {
    media_url(raw).or_else(|| {
        raw.strip_prefix("http://")
            .and_then(|base| media_url(&format!("https://{base}")))
    })
}

fn block_node(raw: &str) -> Option<reqwest::Url> {
    let mut node = storage_url(raw)?;
    let base = node.path().trim_end_matches('/');
    if !base.ends_with("/upload_block_chunk") {
        node.set_path(&format!("{base}/upload_block_chunk"));
    }
    Some(node)
}

async fn upload_blocks(bytes: &[u8], plan: &UploadPlan) -> Result<Vec<Value>, Failure> {
    if plan.block_metas.len() != bytes.len().div_ceil(BLOCK_SIZE) || !valid_meta(&plan.file_meta) {
        return Err(Failure::Invalid);
    }
    let node = plan
        .node_urls
        .iter()
        .find_map(|u| block_node(u))
        .ok_or(Failure::Invalid)?;
    let client = media()?;
    let mut commits = Vec::with_capacity(plan.block_metas.len());
    for (data, block) in bytes.chunks(BLOCK_SIZE).zip(&plan.block_metas) {
        if !valid_meta(&block.block_meta) {
            return Err(Failure::Invalid);
        }
        let existing = match block.is_existed.as_ref() {
            None => false,
            Some(value) => value
                .as_bool()
                .or_else(|| match value.as_u64() {
                    Some(0) => Some(false),
                    Some(1) => Some(true),
                    _ => None,
                })
                .ok_or(Failure::Invalid)?,
        };
        let commit = if existing {
            block.block_meta.clone()
        } else {
            let mut url = node.clone();
            url.query_pairs_mut()
                .append_pair("chunk_pos", "0")
                .append_pair("file_meta", &plan.file_meta)
                .append_pair("block_meta", &block.block_meta);
            let mut data = data.to_vec();
            transform_block(&mut data, plan.secure_key.as_ref())?;
            let response = client
                .post(url)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(data)
                .send()
                .await
                .map_err(|_| Failure::Network)?;
            let reply = read(response, 64 * 1024).await?;
            let ack: BlockAck = serde_json::from_slice(&reply).map_err(|_| Failure::Invalid)?;
            ack.commit_meta
        };
        if !valid_meta(&commit) {
            return Err(Failure::Invalid);
        }
        commits.push(json!({"commit_meta":commit}));
    }
    Ok(commits)
}

pub(super) async fn upload(
    session: &SessionClient,
    transport: &Transport,
    digest: String,
    bytes: &[u8],
) -> Result<Attachment, Failure> {
    session.verify_privacy(transport).await?;
    let checksum = format!("{:x}", Sha1::digest(bytes));
    let mime_type = "image/jpeg";
    let request = json!({
        "storage":{"filename":digest,"size":bytes.len(),"sha1":checksum,"mimeType":mime_type},
        "type":KIND
    })
    .to_string();
    let blocks: Vec<_> = bytes
        .chunks(BLOCK_SIZE)
        .map(|block| {
            json!({
                "size":block.len(),
                "sha1":format!("{:x}",Sha1::digest(block)),
                "md5":format!("{:x}",Md5::digest(block))
            })
        })
        .collect();
    let kss = json!({"block_infos":blocks}).to_string();
    let response = session
        .resource(
            transport,
            "notes_image_upload",
            Method::POST,
            NOTE_FILE_UPLOAD,
            &[("request", &request), ("kss", &kss)],
        )
        .await?;
    let grant: Grant = access::parse(&response)?;
    if grant.encrypt_info.is_some() {
        return Err(Failure::VerificationRequired);
    }
    let file_id = if let Some(id) = grant.file_id {
        scalar(&id)
    } else {
        let upload_id = grant.upload_id.ok_or(Failure::Invalid)?;
        if !valid_meta(upload_id.get()) {
            return Err(Failure::Invalid);
        }
        let plan = grant.kss.ok_or(Failure::Invalid)?;
        let commits = upload_blocks(bytes, &plan).await?;
        session.verify_privacy(transport).await?;
        let commit = json!({"storage":{
            "uploadId":upload_id,"size":bytes.len(),"sha1":checksum,
            "kss":{"file_meta":plan.file_meta,"commit_metas":commits}
        }})
        .to_string();
        let response = session
            .resource(
                transport,
                "notes_image_commit",
                Method::POST,
                NOTE_FILE_COMMIT,
                &[("commit", &commit)],
            )
            .await?;
        let receipt: Receipt = access::parse(&response)?;
        scalar(&receipt.file_id)
    };
    let attachment = Attachment {
        digest,
        file_id,
        mime_type: mime_type.into(),
        file_size: bytes.len() as u64,
        other: Default::default(),
    };
    if !attachment.valid() {
        return Err(Failure::Invalid);
    }
    Ok(attachment)
}

#[derive(Deserialize)]
struct Download {
    storage: DownloadStorage,
    #[serde(rename = "encryptInfo")]
    protection: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct DownloadStorage {
    kss: DownloadPlan,
    size: Option<u64>,
    sha1: Option<String>,
    #[serde(rename = "encryptInfo")]
    protection: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct DownloadPlan {
    blocks: Vec<DownloadBlock>,
    secure_key: Option<ScopedKey>,
}

#[derive(Deserialize)]
struct DownloadBlock {
    urls: Vec<String>,
    size: Option<u64>,
    sha1: Option<String>,
    #[serde(rename = "encryptedSha1")]
    protected: Option<String>,
}

fn matches_checksum(expected: Option<&str>, bytes: &[u8]) -> bool {
    expected
        .filter(|s| !s.is_empty())
        .is_none_or(|h| format!("{:x}", Sha1::digest(bytes)).eq_ignore_ascii_case(h))
}

pub(super) async fn download(
    session: &SessionClient,
    transport: &Transport,
    item: &Attachment,
) -> Result<Arc<NoteImage>, Failure> {
    if !item.valid() || !item.image() || item.file_size > MAX_IMAGE as u64 {
        return Err(Failure::Invalid);
    }
    session.verify_privacy(transport).await?;
    let response = session
        .resource(
            transport,
            "notes_image_read",
            Method::GET,
            NOTE_FILE_DOWNLOAD,
            &[("fileId", &item.file_id), ("type", KIND)],
        )
        .await?;
    let manifest: Download = access::parse(&response)?;
    let storage = manifest.storage;
    if manifest.protection.is_some()
        || storage.protection.is_some()
        || storage
            .kss
            .blocks
            .iter()
            .any(|b| b.protected.as_ref().is_some_and(|s| !s.is_empty()))
    {
        return Err(Failure::VerificationRequired);
    }
    if !(1..=32).contains(&storage.kss.blocks.len()) {
        return Err(Failure::Invalid);
    }
    let client = media()?;
    let mut bytes = Vec::new();
    for block in storage.kss.blocks {
        let url = block
            .urls
            .iter()
            .find_map(|u| storage_url(u))
            .ok_or(Failure::Invalid)?;
        let reply = client.get(url).send().await.map_err(|_| Failure::Network)?;
        let mut data = read(reply, MAX_IMAGE - bytes.len()).await?;
        transform_block(&mut data, storage.kss.secure_key.as_ref())?;
        if block.size.is_some_and(|size| size != data.len() as u64)
            || !matches_checksum(block.sha1.as_deref(), &data)
        {
            return Err(Failure::Invalid);
        }
        bytes.extend_from_slice(&data);
    }
    if storage.size.is_some_and(|size| size != bytes.len() as u64)
        || (item.file_size > 0 && item.file_size != bytes.len() as u64)
        || !matches_checksum(storage.sha1.as_deref(), &bytes)
    {
        return Err(Failure::Invalid);
    }
    tokio::task::spawn_blocking(move || decode(&bytes).map(display))
        .await
        .map_err(|_| Failure::Invalid)?
}

// The signed file grant can include a scoped KSS transport key. End-to-end
// encrypted attachments require their own service permissions.
fn transform_block(bytes: &mut [u8], key: Option<&ScopedKey>) -> Result<(), Failure> {
    let Some(key) = key.map(|s| s.0.as_str()).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if !(10..=512).contains(&key.len()) {
        return Err(Failure::Invalid);
    }
    let key = Zeroizing::new(hex::decode(key).map_err(|_| Failure::Invalid)?);
    platform_stream(bytes, &key)
}

#[cfg(windows)]
fn platform_stream(bytes: &mut [u8], key: &[u8]) -> Result<(), Failure> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Security::Cryptography::*;

    let mut algorithm = null_mut();
    let mut cipher = null_mut();
    let mut written = 0;
    let len = u32::try_from(bytes.len()).map_err(|_| Failure::Invalid)?;
    // SAFETY: The handles are owned by this call and the buffers are valid
    // throughout the in-place BCrypt operation.
    unsafe {
        if BCryptOpenAlgorithmProvider(&mut algorithm, BCRYPT_RC4_ALGORITHM, null(), 0) < 0 {
            return Err(Failure::Invalid);
        }
        let generated = BCryptGenerateSymmetricKey(
            algorithm,
            &mut cipher,
            null_mut(),
            0,
            key.as_ptr(),
            key.len() as u32,
            0,
        );
        let result = if generated >= 0 {
            let status = BCryptEncrypt(
                cipher,
                bytes.as_ptr(),
                len,
                null(),
                null_mut(),
                0,
                bytes.as_mut_ptr(),
                len,
                &mut written,
                0,
            );
            BCryptDestroyKey(cipher);
            status
        } else {
            generated
        };
        BCryptCloseAlgorithmProvider(algorithm, 0);
        if result < 0 || written != len {
            return Err(Failure::Invalid);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn platform_stream(_: &mut [u8], _: &[u8]) -> Result<(), Failure> {
    Err(Failure::CloudUnavailable)
}
