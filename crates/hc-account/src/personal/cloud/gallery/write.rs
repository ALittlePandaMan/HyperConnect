use super::{SessionClient, Transport, media_url, original::Error};
use crate::oidc::Failure;
use hc_cloud::gallery::catalog::Photo;
use hc_core::sanitize_file_name;
use md5::Md5;
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};
use sha1::{Digest, Sha1};
use std::{
    io::SeekFrom,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const IMAGE_ROOT: &str = "/mic/gallery/pc/v3/user/full";
const DELETE_PATH: &str = "/mic/gallery/pc/v3/user/full/image/batchdelete";
const BLOCK_SIZE: usize = 4 * 1024 * 1024;
const MAX_UPLOAD: u64 = 128 * 1024 * 1024;

fn upload_node(raw: &str) -> Option<url::Url> {
    let mut node = media_url(raw).or_else(|| {
        raw.strip_prefix("http://")
            .and_then(|base| media_url(&format!("https://{base}")))
    })?;
    let base = node.path().trim_end_matches('/');
    if !base.ends_with("/upload_block_chunk") {
        let path = format!("{base}/upload_block_chunk");
        node.set_path(&path);
    }
    Some(node)
}

fn decimal(value: &str) -> Result<&str, Error> {
    if value.is_empty()
        || value.len() > 32
        || value.starts_with('0')
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(Error::Metadata);
    }
    Ok(value)
}

fn decimal_value(raw: &RawValue) -> Result<String, Error> {
    let value = raw.get();
    let value = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(value);
    decimal(value).map(str::to_owned)
}

#[derive(Deserialize)]
struct Deleted<'a> {
    #[serde(default, borrow)]
    succ: Vec<Changed<'a>>,
    #[serde(default)]
    fail: Vec<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Changed<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
}

pub(super) async fn delete(
    scope: &SessionClient,
    transport: &Transport,
    photo: &Photo,
) -> Result<(), Error> {
    scope.verify_privacy(transport).await?;
    let id = decimal(photo.id())?;
    let tag = decimal(photo.tag().ok_or(Error::Metadata)?)?;
    // Keep the exact decimal representation. The service compares the tag
    // and moves this version of the selected photo into Recently Deleted.
    let content = format!(r#"[{{"id":{id},"tag":{tag}}}]"#);
    let reply = scope
        .resource(
            transport,
            "gallery_delete",
            Method::POST,
            DELETE_PATH,
            &[("content", &content)],
        )
        .await?;
    let result: Deleted<'_> = decode_delete(&reply)?;
    if !result.fail.is_empty() || result.succ.len() != 1 || decimal_value(result.succ[0].id)? != id
    {
        return Err(Error::Service(Failure::CloudUnavailable));
    }
    Ok(())
}

// Borrow exact identifiers from a reply even when larger than a machine integer.
fn decode_delete(reply: &[u8]) -> Result<Deleted<'_>, Error> {
    #[derive(Deserialize)]
    struct Ack<'a> {
        code: i32,
        #[serde(borrow)]
        data: Option<Deleted<'a>>,
    }
    let ack: Ack<'_> = serde_json::from_slice(reply).map_err(|_| Error::Metadata)?;
    match ack.code {
        0 => ack.data.ok_or(Error::Metadata),
        11009 => Err(Error::Service(Failure::VerificationRequired)),
        401 | 403 => Err(Error::Service(Failure::Denied)),
        _ => Err(Error::Service(Failure::CloudUnavailable)),
    }
}

#[derive(Serialize)]
struct LocalBlock {
    size: usize,
    sha1: String,
    md5: String,
}
#[derive(Deserialize)]
struct UploadBegin {
    content: UploadContent,
    #[serde(rename = "fileExists")]
    #[serde(default, deserialize_with = "service_flag")]
    exists: Option<bool>,
    #[serde(rename = "isDuplicated")]
    #[serde(default, deserialize_with = "service_flag")]
    duplicate: Option<bool>,
    kss: Option<Kss>,
    #[serde(rename = "encryptInfo")]
    protection: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct UploadContent {
    id: Box<RawValue>,
    #[serde(rename = "fileExists")]
    #[serde(default, deserialize_with = "service_flag")]
    exists: Option<bool>,
    #[serde(rename = "isDuplicated")]
    #[serde(default, deserialize_with = "service_flag")]
    duplicate: Option<bool>,
    #[serde(rename = "encryptInfo")]
    protection: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize)]
struct Kss {
    node_urls: Vec<String>,
    #[serde(default)]
    file_meta: String,
    block_metas: Vec<RemoteBlock>,
}

#[derive(Deserialize)]
struct RemoteBlock {
    #[serde(default, deserialize_with = "service_flag")]
    is_existed: Option<bool>,
    block_meta: String,
}

// KSS sends 0/1 for block reuse. Some versions use JSON booleans.
fn service_flag<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<bool>, D::Error> {
    match Option::<Value>::deserialize(de)? {
        None => Ok(None),
        Some(Value::Bool(flag)) => Ok(Some(flag)),
        Some(Value::Number(n)) if n.as_u64() == Some(0) => Ok(Some(false)),
        Some(Value::Number(n)) if n.as_u64() == Some(1) => Ok(Some(true)),
        _ => Err(serde::de::Error::custom("invalid upload flag")),
    }
}

#[derive(Deserialize)]
struct BlockAck {
    commit_meta: String,
}

#[derive(Deserialize)]
struct Receipt {
    content: Box<RawValue>,
}

pub(super) struct Upload {
    pub id: String,
    pub checksum: String,
    pub size: u64,
    pub duplicate: bool,
    pub content: Box<RawValue>,
}

pub(super) async fn upload(
    scope: &SessionClient,
    transport: &Transport,
    media: &Client,
    path: &Path,
    album: &str,
) -> Result<Upload, Error> {
    scope.verify_privacy(transport).await?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| sanitize_file_name(name).ok())
        .ok_or(Error::Format)?;
    let mut source = tokio::fs::File::open(path)
        .await
        .map_err(|_| Error::Storage)?;
    let details = source.metadata().await.map_err(|_| Error::Storage)?;
    if !details.is_file() || !(1..=MAX_UPLOAD).contains(&details.len()) {
        return Err(Error::Format);
    }
    let mut head = [0; 32];
    let n = source.read(&mut head).await.map_err(|_| Error::Storage)?;
    let mime = match image::guess_format(&head[..n]) {
        Ok(image::ImageFormat::Jpeg) => "image/jpeg",
        Ok(image::ImageFormat::Png) => "image/png",
        Ok(image::ImageFormat::WebP) => "image/webp",
        _ => return Err(Error::Format),
    };
    source
        .seek(SeekFrom::Start(0))
        .await
        .map_err(|_| Error::Storage)?;
    let temp = tempfile::tempfile().map_err(|_| Error::Storage)?;
    let mut snapshot = tokio::fs::File::from_std(temp);
    let mut buffer = vec![0; BLOCK_SIZE];
    let mut hash = Sha1::new();
    let mut local = Vec::new();
    let mut remaining = details.len();
    while remaining != 0 {
        let size = remaining.min(BLOCK_SIZE as u64) as usize;
        source
            .read_exact(&mut buffer[..size])
            .await
            .map_err(|_| Error::Storage)?;
        let data = &buffer[..size];
        snapshot.write_all(data).await.map_err(|_| Error::Storage)?;
        hash.update(data);
        local.push(LocalBlock {
            size,
            sha1: format!("{:x}", Sha1::digest(data)),
            md5: format!("{:x}", Md5::digest(data)),
        });
        remaining -= size as u64;
    }
    drop(source);
    snapshot
        .seek(SeekFrom::Start(0))
        .await
        .map_err(|_| Error::Storage)?;
    let stamp = details
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0);
    // The caller has selected an existing cloud album, or Camera for Photos.
    let album = decimal(album)?;
    let checksum = format!("{:x}", hash.finalize());
    let payload = json!({
        "content":{
            "type":"image","groupId":album,"fileName":name,"mimeType":mime,"size":details.len(),
            "sha1":checksum,"dateModified":stamp,"dateTaken":stamp,
            "description":""
        },
        "block_infos":local
    });
    let body = payload.to_string();
    let reply = scope
        .resource(
            transport,
            "upload_create",
            Method::POST,
            IMAGE_ROOT,
            &[
                ("data", &body),
                ("isClientUploadThumbnail", "false"),
                ("withThumbnail", "true"),
            ],
        )
        .await?;
    let grant: UploadBegin = match super::super::access::parse(&reply) {
        Ok(grant) => grant,
        Err(error) => {
            #[derive(Deserialize)]
            struct Status {
                code: i32,
            }
            if let Ok(status) = serde_json::from_slice::<Status>(&reply) {
                println!("micloud stage=upload_plan code={}", status.code);
            }
            return Err(error.into());
        }
    };
    println!("micloud stage=upload_plan result=received");
    if grant.protection.is_some() || grant.content.protection.is_some() {
        return Err(Error::Service(Failure::VerificationRequired));
    }
    let id = decimal_value(&grant.content.id)?;
    if [
        grant.exists,
        grant.duplicate,
        grant.content.exists,
        grant.content.duplicate,
    ]
    .into_iter()
    .any(|flag| flag == Some(true))
    {
        let receipt: Receipt = super::super::access::parse(&reply)?;
        return Ok(Upload {
            id,
            checksum,
            size: details.len(),
            duplicate: grant.duplicate == Some(true) || grant.content.duplicate == Some(true),
            content: receipt.content,
        });
    }
    drop(reply);
    let plan = grant.kss.ok_or(Error::Metadata)?;
    let node = plan.node_urls.iter().find_map(|raw| upload_node(raw));
    let Some(node) = node else {
        println!("micloud stage=upload_plan result=storage_unavailable");
        return Err(Error::Metadata);
    };
    if plan.file_meta.len() > 8192 || local.len() != plan.block_metas.len() {
        println!("micloud stage=upload_plan result=invalid_blocks");
        return Err(Error::Metadata);
    }
    let mut committed = Vec::with_capacity(local.len());
    for (block, meta) in local.into_iter().zip(plan.block_metas) {
        if meta.block_meta.is_empty() || meta.block_meta.len() > 8192 {
            return Err(Error::Metadata);
        }
        snapshot
            .read_exact(&mut buffer[..block.size])
            .await
            .map_err(|_| Error::Storage)?;
        let commit = if meta.is_existed == Some(true) {
            meta.block_meta
        } else {
            let mut url = node.clone();
            url.query_pairs_mut()
                .append_pair("chunk_pos", "0")
                .append_pair("file_meta", &plan.file_meta)
                .append_pair("block_meta", &meta.block_meta);
            let mut response = media
                .post(url)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(buffer[..block.size].to_vec())
                .timeout(Duration::from_secs(90))
                .send()
                .await
                .map_err(|_| Error::Service(Failure::Network))?;
            println!(
                "micloud stage=upload_chunk http={}",
                response.status().as_u16()
            );
            if response.status() != StatusCode::OK {
                return Err(Error::Service(Failure::CloudUnavailable));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| Error::Service(Failure::Network))?
            {
                if body.len() + chunk.len() > 64 * 1024 {
                    return Err(Error::Metadata);
                }
                body.extend_from_slice(&chunk);
            }
            let ack: BlockAck = serde_json::from_slice(&body).map_err(|_| Error::Metadata)?;
            ack.commit_meta
        };
        if commit.is_empty() || commit.len() > 8192 {
            return Err(Error::Metadata);
        }
        committed.push(json!({"commit_meta":commit}));
    }
    scope.verify_privacy(transport).await?;
    let mut payload = payload;
    let mut receipt = json!({"commit_metas":committed});
    if !plan.file_meta.is_empty() {
        receipt["file_meta"] = plan.file_meta.into();
    }
    payload["kss"] = receipt;
    let finalized = payload.to_string();
    let endpoint = format!("{IMAGE_ROOT}/{id}/storage");
    let reply = scope
        .resource(
            transport,
            "upload_commit",
            Method::POST,
            &endpoint,
            &[
                ("data", &finalized),
                ("exifProcess", "true"),
                ("withThumbnail", "true"),
            ],
        )
        .await?;
    let receipt: Receipt = super::super::access::parse(&reply)?;
    Ok(Upload {
        id,
        checksum,
        size: details.len(),
        duplicate: false,
        content: receipt.content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kss_numeric_flags_are_not_booleans_only() {
        for (flag, expected) in [("0", false), ("1", true), ("false", false), ("true", true)] {
            let row: RemoteBlock =
                serde_json::from_str(&format!(r#"{{"is_existed":{flag},"block_meta":"ok"}}"#))
                    .unwrap();
            assert_eq!(row.is_existed, Some(expected));
        }
        assert!(
            serde_json::from_str::<RemoteBlock>(r#"{"is_existed":7,"block_meta":"ok"}"#).is_err()
        );
    }

    #[test]
    fn upload_node_uses_the_block_endpoint_over_tls() {
        let url = upload_node("http://test.micloud.xiaomi.net/upload/?session=fixture").unwrap();
        assert_eq!(
            url.as_str(),
            "https://test.micloud.xiaomi.net/upload/upload_block_chunk?session=fixture"
        );
        let exact = upload_node("https://test.xiaomi.net/upload_block_chunk").unwrap();
        assert_eq!(exact.path(), "/upload_block_chunk");
        assert!(upload_node("https://test.xiaomi.net.evil.invalid/upload").is_none());
    }

    #[test]
    fn batch_delete_receipt_preserves_exact_photo_ids() {
        let ack =
            decode_delete(br#"{"code":0,"data":{"succ":[{"id":18446744073709551632}],"fail":[]}}"#)
                .unwrap();
        assert_eq!(
            decimal_value(ack.succ[0].id).unwrap(),
            "18446744073709551632"
        );
        assert!(matches!(
            decode_delete(br#"{"code":11009}"#),
            Err(Error::Service(Failure::VerificationRequired))
        ));
    }
}
