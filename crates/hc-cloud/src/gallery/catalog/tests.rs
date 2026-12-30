use super::*;
use image::{ImageBuffer, Rgb, Rgba};
use serde_json::{Value, json};

fn photo(id: &str) -> Value {
    json!({"id":id, "type":"image", "status":"custom", "groupId":1,
        "dateTaken":"42", "thumbnailInfo":{"data":"test-only"}})
}

#[test]
fn album_metadata_uses_the_media_cursor_and_respects_privacy_and_deletions() {
    let mut c = PhotoCatalog::default();
    let group = |id: &str| json!({"id":id,"type":"group","status":"custom","groupId":"0","fileName":"Trips"});
    let mut hidden = group("34");
    hidden["isHidden"] = json!(true);
    let mut private = group("35");
    private["encryptInfo"] = json!({});
    let mut item = photo("42");
    item["groupId"] = json!("33");
    c.apply_timeline(
        &c.request(),
        &page(
            "1",
            "",
            false,
            vec![group("33"), hidden, private, group("1000"), item],
        ),
    )
    .unwrap();
    assert_eq!(c.albums().len(), 1);
    assert_eq!(c.albums()["33"], "Trips");
    assert_eq!(c.newest_first()[0].album_id(), "33");
    c.apply_timeline(
        &c.request(),
        &page("2", "", true, vec![json!({"id":"33","status":"deleted"})]),
    )
    .unwrap();
    assert!(c.albums().is_empty());
    c.clear();
    assert!(c.newest_first().is_empty());
}

fn page(tag: &str, extra: &str, last: bool, rows: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"code":0,"data":{
        "syncTag":tag, "syncExtraInfo":extra, "lastPage":last, "content":rows}
    }))
    .unwrap()
}

fn png(width: u32) -> Vec<u8> {
    let image = ImageBuffer::from_pixel(width, 1, Rgba([240u8, 12, 7, 128]));
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn seeded() -> (PhotoCatalog, Photo) {
    let mut catalog = PhotoCatalog::default();
    catalog
        .apply_response(&catalog.request(), &page("1", "", true, vec![photo("1")]))
        .unwrap();
    let item = catalog.newest_first()[0].clone();
    (catalog, item)
}

#[test]
fn large_and_small_share_budget_and_both_expire_on_update() {
    let mut c = PhotoCatalog {
        thumbnails: ByteBudgetThumbCache::new(12),
        ..Default::default()
    };
    let mut row = photo("3");
    row["bigThumbnailInfo"] = json!({"data":"preview"});
    c.apply_response(&c.request(), &page("1", "", true, vec![row.clone()]))
        .unwrap();
    let old = c.newest_first()[0].clone();
    c.put_thumbnail(&old, &png(1)).unwrap();
    c.put_image(&old, ThumbnailSize::Large, &png(3)).unwrap();
    assert!(c.thumbnail(&old).is_none());
    assert_eq!(c.thumbnails.used_bytes(), 12);
    assert_eq!(c.image(&old, ThumbnailSize::Large).unwrap().width, 3);
    row["bigThumbnailInfo"]["encryptInfo"] = json!({});
    c.apply_response(&c.request(), &page("2", "", true, vec![row]))
        .unwrap();
    assert!(c.image(&old, ThumbnailSize::Large).is_none());
    assert_eq!(c.thumbnails.used_bytes(), 0);
    let new = c.newest_first()[0].clone();
    assert!(new.has_thumbnail());
    assert!(!new.supports(ThumbnailSize::Large));
    assert_eq!(
        c.put_image(&new, ThumbnailSize::Large, &png(1)),
        Err(GalleryError::Unavailable)
    );
}

#[test]
fn active_images_only_and_lossless_cursor() {
    let mut catalog = PhotoCatalog::default();
    let first = catalog.request();
    assert_eq!(first.sync_tag(), "0");
    let mut newest = photo("9007199254740993");
    newest["sortTime"] = json!(100);
    let data = page(
        "18446744073709551616",
        "more",
        false,
        vec![
            photo("1"),
            newest,
            json!({"id":2,"groupId":"0","type":"image","status":0}),
            json!({"id":3,"groupId":"1000","type":"image","status":0}),
            json!({"id":4,"groupId":1,"type":"video","status":"custom"}),
            json!({"id":5,"groupId":1,"type":"image","status":0,"isHidden":true}),
            json!({"id":6,"groupId":1,"type":"image","status":0,"encryptInfo":{}}),
            json!({"id":7,"groupId":1,"type":"image","status":0,"deleteTime":5}),
            json!({"id":8,"groupId":1,"type":"unknown","status":0}),
        ],
    );
    assert_eq!(catalog.apply_response(&first, &data), Ok(Progress::More));
    assert_eq!(
        catalog.apply_response(&first, &data),
        Err(GalleryError::Stale)
    );
    let next = catalog.request();
    assert_eq!(next.sync_tag(), "18446744073709551616");
    assert_eq!(next.sync_extra_info(), "more");
    let photos = catalog.newest_first();
    assert_eq!(photos.len(), 2);
    assert_eq!(photos[0].id(), "9007199254740993");
    assert_eq!(photos[0].date_taken(), 42);
    assert_eq!(photos[1].id(), "1");
    assert_eq!(
        catalog.apply_response(&next, &page(next.sync_tag(), "more", true, vec![])),
        Ok(Progress::Complete)
    );
}

#[test]
fn rejects_repeated_cursor_but_extra_can_advance() {
    let mut c = PhotoCatalog::default();
    for extra in ["a", "b"] {
        assert_eq!(
            c.apply_response(&c.request(), &page("0", extra, false, vec![])),
            Ok(Progress::More)
        );
    }
    for extra in ["a", "b", ""] {
        assert_eq!(
            c.apply_response(&c.request(), &page("0", extra, false, vec![photo("1")])),
            Err(GalleryError::CursorLoop)
        );
    }
    assert!(c.newest_first().is_empty());
    assert_eq!(c.request().sync_extra_info(), "b");
}

#[test]
fn invalid_page_never_commits_partial_deletion() {
    let (mut c, item) = seeded();
    c.put_thumbnail(&item, &png(1)).unwrap();
    let next = c.request();
    for bad in [photo("../x"), photo("1"), json!({"id":2,"status":"future"})] {
        let body = page("2", "", true, vec![json!({"id":1,"status":"deleted"}), bad]);
        assert_eq!(
            c.apply_response(&next, &body),
            Err(GalleryError::InvalidPage)
        );
    }
    for bad in [
        br#"{"code":0}"#.to_vec(),
        vec![b' '; MAX_PAGE_BYTES + 1],
        page(
            "2",
            "",
            true,
            (1..=MAX_ROWS + 1).map(|i| photo(&i.to_string())).collect(),
        ),
    ] {
        assert_eq!(
            c.apply_response(&next, &bad),
            Err(GalleryError::InvalidPage)
        );
    }
    assert_eq!(c.request().sync_tag(), "1");
    assert!(c.thumbnail(&item).is_some());
}

#[test]
fn replacement_deletion_and_logout_invalidate_outstanding_work() {
    for status in [json!(1), json!(2), json!("purged"), json!("deleted")] {
        let (mut c, old) = seeded();
        c.put_thumbnail(&old, &png(1)).unwrap();
        c.apply_response(&c.request(), &page("2", "", true, vec![photo("1")]))
            .unwrap();
        assert!(c.thumbnail(&old).is_none());
        assert_eq!(c.put_thumbnail(&old, &[]), Err(GalleryError::Stale));
        let current = c.newest_first()[0].clone();
        c.put_thumbnail(&current, &png(1)).unwrap();
        assert!(c.thumbnail(&old).is_none());
        c.apply_response(
            &c.request(),
            &page("3", "", true, vec![json!({"id":1,"status":status})]),
        )
        .unwrap();
        assert!(c.newest_first().is_empty());
        assert!(c.thumbnail(&current).is_none());
        assert_eq!(c.put_thumbnail(&current, &[]), Err(GalleryError::Stale));
    }
    let (mut c, item) = seeded();
    c.put_thumbnail(&item, &png(1)).unwrap();
    let next = c.request();
    c.clear();
    assert_eq!(c.thumbnails.used_bytes(), 0);
    let p = page("1", "", true, vec![photo("1")]);
    assert_eq!(c.apply_response(&next, &p), Err(GalleryError::Stale));
    c.apply_response(&c.request(), &p).unwrap();
    assert_eq!(c.put_thumbnail(&item, &[]), Err(GalleryError::Stale));
}

#[test]
fn no_decode_for_protected_or_missing_thumbnail() {
    for thumb in [
        Value::Null,
        json!({"data":"test-only","encryptInfo":{}}),
        json!({}),
    ] {
        let mut c = PhotoCatalog::default();
        let mut row = photo("1");
        row["thumbnailInfo"] = thumb;
        c.apply_response(&c.request(), &page("1", "", true, vec![row]))
            .unwrap();
        let item = c.newest_first()[0].clone();
        assert!(!item.has_thumbnail());
        assert_eq!(
            c.put_thumbnail(&item, &png(1)),
            Err(GalleryError::Unavailable)
        );
    }
}

#[test]
fn bounded_decode_produces_packed_bgra() {
    let (mut c, item) = seeded();
    for input in [
        vec![0; MAX_THUMB_BYTES + 1],
        b"not an image".to_vec(),
        png(MAX_SIDE + 1),
    ] {
        assert_eq!(
            c.put_thumbnail(&item, &input),
            Err(GalleryError::InvalidThumbnail)
        );
    }
    assert_eq!(c.thumbnails.used_bytes(), 0);
    c.put_thumbnail(&item, &png(1)).unwrap();
    let thumbnail = c.thumbnail(&item).unwrap();
    assert_eq!((thumbnail.width, thumbnail.height), (1, 1));
    assert_eq!(thumbnail.bgra, [7, 12, 240, 128]);
    for format in [ImageFormat::Jpeg, ImageFormat::WebP] {
        let image = ImageBuffer::from_pixel(3, 2, Rgb([230u8, 21, 5]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, format).unwrap();
        c.put_thumbnail(&item, bytes.get_ref()).unwrap();
        let thumbnail = c.thumbnail(&item).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (3, 2));
        assert!(thumbnail.bgra[2] > 210 && thumbnail.bgra[0] < 20);
        assert_eq!(c.thumbnails.used_bytes(), 3 * 2 * 4);
    }
}

#[test]
fn protection_change_drops_plaintext_and_invalidates_inflight_requests() {
    let (mut c, item) = seeded();
    c.put_thumbnail(&item, &png(1)).unwrap();
    let request = c.request();
    for code in [308, 10016] {
        let mut response: Value =
            serde_json::from_slice(&page("2", "", true, vec![photo("2")])).unwrap();
        response["code"] = json!(code);
        assert_eq!(
            c.apply_response(&request, &serde_json::to_vec(&response).unwrap()),
            Err(GalleryError::Service(code))
        );
        assert_eq!(c.request().sync_tag(), "1");
        assert_eq!(c.newest_first().len(), 1);
    }
    let mismatch = br#"{"code":11009,"data":{"unexpected":true}}"#;
    assert_eq!(
        c.apply_response(&request, mismatch),
        Err(GalleryError::AccessChanged)
    );
    assert!(c.newest_first().is_empty());
    assert_eq!(c.thumbnails.used_bytes(), 0);
    assert_eq!(
        c.apply_response(&request, mismatch),
        Err(GalleryError::Stale)
    );
    assert_eq!(c.put_thumbnail(&item, &[]), Err(GalleryError::Stale));
}

#[test]
fn timeline_keeps_only_public_video_covers() {
    let mut catalog = PhotoCatalog::default();
    let req = catalog.request();
    let data = page(
        "7",
        "",
        true,
        vec![
            json!({"id":1,"groupId":1,"type":"video","status":"custom","duration":"394","dateTaken":23,"size":"1234",
                "exifInfo":{"imageWidth":"1920","imageLength":1080,"orientation":"8","codecName":"h264","bitRate":20514970,"GPSLongitude":"private"}}),
            json!({"id":2,"groupId":1,"type":"video","status":"custom","isHidden":true}),
            json!({"id":3,"groupId":1,"type":"video","status":0,"encryptInfo":{}}),
            json!({"id":4,"groupId":1,"type":"video","status":0,"deleteTime":42}),
        ],
    );
    catalog.apply_timeline(&req, &data).unwrap();
    let rows = catalog.newest_first();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].video_seconds(), Some(394));
    assert_eq!(rows[0].display_time(), 23);
    let info = rows[0].info();
    assert_eq!(info.dimensions, Some((1920, 1080)));
    assert_eq!(info.rotation, Some(270));
    assert_eq!(info.codec.as_deref(), Some("h264"));
    assert_eq!(info.bit_rate, Some(20514970));
    assert_eq!(info.file_size, Some(1234));
    let snapshot = catalog.snapshot().unwrap();
    assert!(!String::from_utf8_lossy(&snapshot).contains("GPSLongitude"));
    let restored = PhotoCatalog::from_snapshot(&snapshot).unwrap();
    assert!(restored.newest_first()[0].info() == info);
}

#[test]
fn uploaded_rows_must_be_visible_and_verified_and_keep_the_sync_cursor() {
    let mut c = PhotoCatalog::default();
    let cursor = c.request();
    let mut item = json!({"type":"image","status":"custom","id":"41","tag":4,
        "size":8,"groupId":1,"sha1":"abc","fileName":"a.jpg"});
    let raw = serde_json::value::to_raw_value(&item).unwrap();
    assert!(c.record_upload(&raw, "42", 8, "abc").is_err());
    assert!(c.record_upload(&raw, "41", 8, "def").is_err());
    assert!(c.record_upload(&raw, "41", 7, "abc").is_err());
    item["isHidden"] = json!(true);
    assert!(
        c.record_upload(
            &serde_json::value::to_raw_value(&item).unwrap(),
            "41",
            8,
            "abc"
        )
        .is_err()
    );
    assert!(c.newest_first().is_empty());
    c.record_upload(&raw, "41", 8, "abc").unwrap();
    let before = c.newest_first()[0].clone();
    c.apply_timeline(&cursor, &page("2", "", true, vec![]))
        .unwrap();
    assert!(c.is_current(&before));
    c.record_upload(&raw, "41", 8, "abc").unwrap();
    assert_eq!(c.newest_first().len(), 1);
    assert!(!c.is_current(&before));
}

#[test]
fn snapshots_only_resume_completed_cursors_and_require_new_handles() {
    let mut index = PhotoCatalog::default();
    assert!(index.snapshot().is_none());
    let page = br#"{"code":0,"data":{"syncTag":"4","syncExtraInfo":"v","lastPage":false,"content":[
    {"id":"10","groupId":"1","type":"video","status":"custom","duration":5},
    {"id":"11","groupId":"1","type":"image","status":"custom","isHidden":true}]}}"#;
    index.apply_timeline(&index.request(), page).unwrap();
    assert!(index.snapshot().is_none());
    let end = br#"{"code":0,"data":{"syncTag":"6","lastPage":true,"content":[]}}"#;
    index.apply_timeline(&index.request(), end).unwrap();
    let mut resumed = PhotoCatalog::from_snapshot(&index.snapshot().unwrap()).unwrap();
    assert_eq!(resumed.request().sync_tag(), "6");
    assert_eq!(resumed.newest_first().len(), 1);
    assert!(!resumed.is_current(index.newest_first()[0]));
    let remove=br#"{"code":0,"data":{"syncTag":"7","lastPage":true,"content":[{"id":"10","status":"deleted"}]}}"#;
    resumed.apply_timeline(&resumed.request(), remove).unwrap();
    assert!(resumed.newest_first().is_empty());
}
