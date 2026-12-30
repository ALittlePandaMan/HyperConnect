use super::{
    GalleryImage, GalleryOperation, GalleryPage, GalleryPhoto, NEXT_PHOTO_HANDLE, SessionClient,
    THUMB_BATCH, THUMB_SIDE, Transport, fetch_thumbnail, media_url, original::Error,
};
use crate::oidc::Failure;
use hc_cloud::gallery::catalog::{MediaInfo, decode_thumbnail};
use reqwest::{Client, Method};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::value::RawValue;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::atomic::Ordering,
};

const LIST_PATH: &str = "/mic/gallery/pc/v3/user/full/deleted/list";
const RECOVER_PATH: &str = "/mic/gallery/pc/v3/user/full/image/batchrecovery";
const PAGE_LIMIT: &str = "100";
const MAX_ROWS: usize = 500;

/// Recently Deleted has its own cursor and selection handles. The photo
/// timeline is refreshed separately after a restore.
#[derive(Default)]
pub(super) struct Bin {
    next_tag: Option<String>,
    seen: HashSet<String>,
    rows: HashMap<u64, Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    sync_tag: Box<RawValue>,
    last_page: bool,
    content: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: Box<RawValue>,
    tag: Option<Box<RawValue>>,
    group_id: Option<Box<RawValue>>,
    #[serde(rename = "type")]
    kind: Option<String>,
    status: Option<Box<RawValue>>,
    file_name: Option<String>,
    size: Option<Box<RawValue>>,
    sha1: Option<String>,
    exif_info: Option<Box<RawValue>>,
    delete_time: Option<Box<RawValue>>,
    sort_time: Option<Box<RawValue>>,
    date_taken: Option<Box<RawValue>>,
    duration: Option<Box<RawValue>>,
    #[serde(default)]
    is_hidden: bool,
    encrypt_info: Option<IgnoredAny>,
    thumbnail_info: Option<Thumbnail>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thumbnail {
    data: Option<String>,
    encrypt_info: Option<IgnoredAny>,
}

#[derive(PartialEq, Eq)]
struct Entry {
    id: String,
    tag: Option<String>,
    taken: u64,
    name: String,
    seconds: Option<u32>,
    info: MediaInfo,
    sha1: Option<String>,
    thumbnail: Option<reqwest::Url>,
}

fn scalar(raw: &RawValue) -> &str {
    let text = raw.get();
    text.strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(text)
}

fn decimal(raw: &RawValue) -> Result<&str, Error> {
    let value = scalar(raw);
    if !(1..=40).contains(&value.len())
        || !value.bytes().all(|c| c.is_ascii_digit())
        || (value.len() != 1 && value.starts_with('0'))
    {
        return Err(Error::Metadata);
    }
    Ok(value)
}

fn positive(raw: &RawValue) -> Option<&str> {
    decimal(raw).ok().filter(|value| *value != "0")
}

fn number(raw: Option<&RawValue>) -> u64 {
    raw.and_then(positive)
        .and_then(|value| value.parse().ok())
        .unwrap_or_default()
}

impl Row {
    fn entry(self, id: String) -> Option<Entry> {
        let status = self.status.as_deref().map(scalar);
        let deleted = number(self.delete_time.as_deref());
        if self.is_hidden
            || self.encrypt_info.is_some()
            || matches!(self.group_id.as_deref().map(scalar), Some("0" | "1000"))
            || !matches!(self.kind.as_deref(), Some("image" | "video"))
            || matches!(status, Some("2" | "purged"))
            || (deleted == 0 && !matches!(status, Some("1" | "deleted")))
        {
            return None;
        }
        let taken = [
            deleted,
            number(self.sort_time.as_deref()),
            number(self.date_taken.as_deref()),
        ]
        .into_iter()
        .find(|&time| time != 0)
        .unwrap_or_default();
        let name = self
            .file_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "照片".to_owned())
            .chars()
            .filter(|c| !c.is_control())
            .take(160)
            .collect();
        let seconds = (self.kind.as_deref() == Some("video"))
            .then(|| u32::try_from(number(self.duration.as_deref())).unwrap_or_default());
        let thumbnail = self
            .thumbnail_info
            .filter(|thumb| thumb.encrypt_info.is_none())
            .and_then(|thumb| media_url(&thumb.data?));
        Some(Entry {
            id,
            tag: self.tag.as_deref().and_then(positive).map(str::to_owned),
            taken,
            name,
            seconds,
            info: MediaInfo::from_cloud(
                number(self.date_taken.as_deref()),
                Some(number(self.size.as_deref())),
                self.exif_info.as_deref(),
            ),
            sha1: self.sha1,
            thumbnail,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recovery {
    succ_list: Vec<Recovered>,
    #[serde(default)]
    fail: Vec<IgnoredAny>,
}

#[derive(Deserialize)]
struct Recovered {
    id: Box<RawValue>,
}

fn verify_recovery(reply: &[u8], id: &str) -> Result<(), Error> {
    let result: Recovery = super::super::access::parse(reply)?;
    if !result.fail.is_empty()
        || result.succ_list.len() != 1
        || decimal(&result.succ_list[0].id)? != id
    {
        return Err(Failure::CloudUnavailable.into());
    }
    Ok(())
}

impl Bin {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn contains(&self, key: u64) -> bool {
        self.rows.contains_key(&key)
    }

    pub(super) fn video(&self, key: u64) -> Result<super::original::Original<'_>, Error> {
        let entry = self
            .rows
            .get(&key)
            .filter(|e| e.seconds.is_some())
            .ok_or(Error::Metadata)?;
        super::original::Original::video(
            &entry.id,
            &entry.name,
            entry.info.file_size,
            entry.sha1.as_deref(),
        )
    }

    pub(super) async fn read(
        &mut self,
        scope: &SessionClient,
        transport: &Transport,
        append: bool,
    ) -> Result<GalleryPage, Error> {
        let cursor = if append {
            self.next_tag.as_deref().ok_or(Error::Metadata)?
        } else {
            "0"
        };
        scope.verify_privacy(transport).await?;
        let reply = scope
            .resource(
                transport,
                "gallery_trash",
                Method::GET,
                LIST_PATH,
                &[("syncTag", cursor), ("limit", PAGE_LIMIT)],
            )
            .await?;
        let page: Page = super::super::access::parse(&reply)?;
        self.apply(page, append)
    }

    fn apply(&mut self, page: Page, append: bool) -> Result<GalleryPage, Error> {
        let next = decimal(&page.sync_tag)?;
        if page.content.len() > MAX_ROWS
            || (!page.last_page && (next == "0" || (append && self.seen.contains(next))))
        {
            return Err(Error::Metadata);
        }
        let mut changes = BTreeMap::new();
        for row in page.content {
            let id = positive(&row.id).ok_or(Error::Metadata)?.to_owned();
            changes.insert(id.clone(), row.entry(id));
        }
        if !append {
            self.clear();
        }
        let mut existing: HashMap<_, _> = self
            .rows
            .iter()
            .map(|(&key, entry)| (entry.id.clone(), key))
            .collect();
        let mut photos = Vec::new();
        for (id, entry) in changes {
            if let Some(key) = existing.remove(&id) {
                if self.rows.get(&key) == entry.as_ref() {
                    continue;
                }
                self.rows.remove(&key);
            }
            if let Some(entry) = entry {
                let key = NEXT_PHOTO_HANDLE.fetch_add(1, Ordering::Relaxed);
                photos.push(GalleryPhoto {
                    key,
                    name: entry.name.clone(),
                    taken: entry.taken,
                    info: entry.info.clone(),
                    video_seconds: entry.seconds,
                });
                self.rows.insert(key, entry);
            }
        }
        let mut order: Vec<_> = self.rows.keys().copied().collect();
        order.sort_unstable_by_key(|key| {
            let timestamp = self.rows[key].taken;
            let millis = if timestamp < 10_000_000_000 {
                timestamp * 1000
            } else {
                timestamp
            };
            std::cmp::Reverse((millis, *key))
        });
        self.next_tag = (!page.last_page).then(|| {
            self.seen.insert(next.to_owned());
            next.to_owned()
        });
        Ok(GalleryPage {
            order,
            photos,
            albums: Vec::new(),
            append,
            has_next: self.next_tag.is_some(),
            next_ready: None,
        })
    }

    pub(super) async fn recover(
        &mut self,
        scope: &SessionClient,
        transport: &Transport,
        key: u64,
    ) -> Result<(), Error> {
        let entry = self.rows.get(&key).ok_or(Error::Metadata)?;
        let tag = entry.tag.as_deref().ok_or(Error::Metadata)?;
        let id = &entry.id;
        let content = format!(r#"[{{"id":{id},"tag":{tag}}}]"#);
        scope.verify_privacy(transport).await?;
        let reply = scope
            .resource(
                transport,
                "gallery_recover",
                Method::POST,
                RECOVER_PATH,
                &[("content", &content)],
            )
            .await?;
        verify_recovery(&reply, id)?;
        self.rows.remove(&key);
        Ok(())
    }

    pub(super) async fn thumbnails(&self, media: &Client, keys: &[u64]) -> GalleryOperation {
        let mut results = Vec::new();
        for batch in keys[..keys.len().min(THUMB_BATCH)].chunks(4) {
            let mut active = tokio::task::JoinSet::new();
            for &key in batch {
                let url = self.rows.get(&key).and_then(|row| row.thumbnail.clone());
                if let Some(url) = url {
                    let client = media.clone();
                    active.spawn(async move {
                        let thumbnail = match fetch_thumbnail(client, url).await {
                            Some(bytes) => tokio::task::spawn_blocking(move || thumbnail(bytes))
                                .await
                                .ok()
                                .flatten(),
                            None => None,
                        };
                        (key, thumbnail)
                    });
                } else {
                    results.push((key, None));
                }
            }
            while let Some(result) = active.join_next().await {
                if let Ok(result) = result {
                    results.push(result);
                }
            }
        }
        GalleryOperation::Thumbnails(results)
    }
}

fn thumbnail(bytes: Vec<u8>) -> Option<GalleryImage> {
    let ((width, height), bgra) = decode_thumbnail(&bytes).ok()?;
    let side = width.max(height);
    if side <= THUMB_SIDE {
        return Some(GalleryImage {
            width,
            height,
            bgra,
        });
    }
    let pixels = image::RgbaImage::from_raw(width, height, bgra)?;
    let thumbnail = image::imageops::thumbnail(
        &pixels,
        (THUMB_SIDE * width / side).max(1),
        (THUMB_SIDE * height / side).max(1),
    );
    Some(GalleryImage {
        width: thumbnail.width(),
        height: thumbnail.height(),
        bgra: thumbnail.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "manual: read header and tail of a signed-in Recently Deleted video"]
    async fn live_trash_video() {
        let (cloud, _) = super::super::live_fixture().await;
        let mut bin = Bin::default();
        let page = bin
            .read(&cloud.service, &cloud.transport, false)
            .await
            .unwrap();
        let index = page
            .order
            .iter()
            .position(|&key| bin.video(key).is_ok())
            .expect("expected a playable video in Recently Deleted");
        let key = page.order[index];
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let (_stop, rx) = tokio::sync::watch::channel(false);
        let video = super::super::original::video(
            &cloud.service,
            &cloud.transport,
            &client,
            bin.video(key).unwrap(),
            rx,
        )
        .await
        .unwrap();
        assert_eq!(video.size, bin.rows[&key].info.file_size.unwrap());
        let ok = tokio::task::spawn_blocking(move || {
            video.read_at(0, 32).is_some_and(|b| b.len() == 32)
                && video
                    .read_at(video.size - 32, 64)
                    .is_some_and(|b| b.len() == 32)
        })
        .await
        .unwrap();
        assert!(ok);
        assert!(bin.contains(key));
        println!("check trash_video_index={index} verified_start_and_end=true");
    }

    #[test]
    fn play_uses_current_video_handle_and_keeps_capture_time_separate() {
        let mut bin = Bin::default();
        let page = r#"{"syncTag":1,"lastPage":true,"content":[
            {"id":10,"type":"video","deleteTime":99,"dateTaken":"42","fileName":"test.mp4","size":"200","sha1":"0123456789012345678901234567890123456789","exifInfo":{"imageWidth":1920,"imageLength":1080,"orientation":8}},
            {"id":11,"type":"image","deleteTime":98},
            {"id":12,"type":"video","deleteTime":97,"fileName":"bad.mp4","size":23},
            {"id":13,"type":"video","deleteTime":96,"encryptInfo":{}}
        ]}"#;
        let result = bin
            .apply(serde_json::from_str(page).unwrap(), false)
            .unwrap();
        assert_eq!(result.photos.len(), 3);
        let key = result.order[0];
        assert_eq!(bin.rows[&key].info.date_taken, 42);
        assert_eq!(bin.rows[&key].info.rotation, Some(270));
        assert_eq!(bin.rows[&key].taken, 99);
        assert!(bin.video(key).is_ok());
        assert!(bin.video(result.order[1]).is_err());
        assert!(bin.video(result.order[2]).is_err());
        bin.clear();
        assert!(bin.video(key).is_err());
    }

    #[test]
    fn trash_cursor_and_revised_handles_follow_server_pages() {
        let mut bin = Bin::default();
        let first = r#"{"syncTag":10,"lastPage":false,"content":[
            {"id":9007199254740993,"tag":"92","type":"image","status":"deleted","deleteTime":1700000000},
            {"id":"94","tag":"95","type":"video","status":1,"deleteTime":"1699000000000","duration":72},
            {"id":"96","tag":"97","type":"image","status":2,"deleteTime":1700000001},
            {"id":"98","type":"image","status":"deleted","isHidden":true}
        ]}"#;
        let first = bin
            .apply(serde_json::from_str(first).unwrap(), false)
            .unwrap();
        let old_key = first.order[0];
        assert_eq!(first.order.len(), 2);
        assert_eq!(bin.rows[&old_key].id, "9007199254740993");
        assert_eq!(bin.rows[&first.order[1]].seconds, Some(72));
        let repeated = r#"{"syncTag":10,"lastPage":false,"content":[]}"#;
        assert!(
            bin.apply(serde_json::from_str(repeated).unwrap(), true)
                .is_err()
        );
        assert!(bin.contains(old_key));
        let next = r#"{"syncTag":11,"lastPage":true,"content":[
            {"id":9007199254740993,"tag":"101","type":"image","status":"deleted","deleteTime":1700000000}
        ]}"#;
        let last = bin
            .apply(serde_json::from_str(next).unwrap(), true)
            .unwrap();
        assert!(!last.has_next);
        assert_eq!(last.photos.len(), 1);
        assert_eq!(last.order[1], first.order[1]);
        assert!(!bin.contains(old_key));
        assert_eq!(bin.rows[&last.order[0]].tag.as_deref(), Some("101"));
    }

    #[test]
    fn recovery_requires_success_for_the_exact_server_id() {
        let id = "9007199254740993";
        assert!(
            verify_recovery(
                br#"{"code":0,"data":{"succList":[{"id":9007199254740993}],"fail":[]}}"#,
                id
            )
            .is_ok()
        );
        for body in [
            br#"{"code":0,"data":{"succList":[{"id":"9007199254740992"}]}}"#.as_slice(),
            br#"{"code":0,"data":{"succList":[{"id":"9007199254740993"}],"fail":[{}]}}"#,
            br#"{"code":0,"data":{"succ":[{"id":9007199254740993}]}}"#,
        ] {
            assert!(verify_recovery(body, id).is_err());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "manual: reads the existing signed-in cloud recycle bin"]
    async fn live_trash_read() {
        let (cloud, _) = super::super::live_fixture().await;
        let mut bin = Bin::default();
        let page = bin
            .read(&cloud.service, &cloud.transport, false)
            .await
            .unwrap();
        if page.has_next {
            assert!(
                bin.read(&cloud.service, &cloud.transport, true)
                    .await
                    .unwrap()
                    .append
            );
        }
        if let Some(&key) = page.order.iter().find(|&&key| {
            bin.rows.get(&key).is_some_and(|entry| {
                entry.name.starts_with("HC-check-") && entry.thumbnail.is_some()
            })
        }) {
            let media = Client::builder()
                .https_only(true)
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(12))
                .build()
                .unwrap();
            let result = bin.thumbnails(&media, &[key]).await;
            assert!(
                matches!(result, GalleryOperation::Thumbnails(thumbs) if thumbs.iter().any(|&(k, ref image)| key == k && image.is_some()))
            );
            println!("check trash_thumbnail=true");
        } else {
            println!("check trash_thumbnail=unavailable");
        }
    }
}
