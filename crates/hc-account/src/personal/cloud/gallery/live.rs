use super::*;
use sha1::{Digest, Sha1};

async fn sample(
    reader: &mut Reader,
    cloud: &CloudSession,
    name: &str,
    checksum: &str,
) -> Option<u64> {
    cloud
        .service
        .verify_privacy(&cloud.transport)
        .await
        .unwrap();
    for page in 0..160 {
        let cursor = reader.catalog.request();
        let bytes = cloud
            .service
            .gallery_page(&cloud.transport, &cursor)
            .await
            .unwrap();
        let end = reader.catalog.apply_timeline(&cursor, &bytes).unwrap() == Progress::Complete;
        if end {
            reader.timeline(true);
            println!("check gallery_cursor_pages={}", page + 1);
            return reader.selection.iter().find_map(|(&key, photo)| {
                (photo.file_name() == Some(name) && photo.checksum() == Some(checksum))
                    .then_some(key)
            });
        }
    }
    panic!("incomplete gallery snapshot")
}

#[tokio::test]
#[ignore = "manual: uploads a unique generated PNG and moves only that verified sample to trash"]
async fn live_gallery_roundtrip() {
    let (cloud, key) = live_fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("HC-check-{key}.png");
    let path = dir.path().join(&name);
    let salt = key.as_bytes();
    let pixels = image::RgbImage::from_fn(384, 256, |x, y| {
        image::Rgb([x as u8, y as u8, salt[((x / 24) % 16) as usize]])
    });
    pixels.save(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let checksum = format!("{:x}", Sha1::digest(&bytes));
    let mut reader = Reader {
        catalog: PhotoCatalog::default(),
        filter: GalleryFilter::All,
        selection: HashMap::new(),
        more: false,
        media: Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap(),
    };
    let (s, t) = (&cloud.service, &cloud.transport);
    let mut found = sample(&mut reader, &cloud, &name, &checksum).await;
    let mut receipt_ok = true;
    if found.is_none() {
        let result = reader.operate(s, t, GalleryCommand::Import(path)).await;
        println!("check gallery_import={:?}", result.as_ref().map(|_| ()));
        let verified = matches!(result, Ok(GalleryOperation::Uploaded {ref page, key, duplicate:false})
            if page.order.contains(&key) && reader.selection.get(&key).is_some_and(|photo|photo.checksum()==Some(&checksum)));
        println!("check upload_receipt_matches={verified}");
        // Always perform the fresh read and cleanup, even on a malformed receipt.
        receipt_ok = verified;
        // Discard the local insertion so a server re-read must establish visibility.
        reader.catalog.clear_rows();
        reader.selection.clear();
        for _ in 0..3 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            found = sample(&mut reader, &cloud, &name, &checksum).await;
            if found.is_some() {
                break;
            }
        }
    }
    let id = found.expect("sample missing on fresh read");
    println!("check gallery_fresh_match=true");
    let thumbs = reader
        .operate(s, t, GalleryCommand::Thumbnails(vec![id]))
        .await;
    let thumb_ok = matches!(thumbs,Ok(GalleryOperation::Thumbnails(ref v)) if v.iter().any(|(k,data)| *k==id && data.is_some()));
    let preview = reader.operate(s, t, GalleryCommand::Preview(id)).await;
    let preview_ok = matches!(preview,Ok(GalleryOperation::Preview{ref image,..}) if image.width==384 && image.height==256);
    let temp = tempfile::tempdir().unwrap();
    let download = reader
        .operate(
            s,
            t,
            GalleryCommand::Download {
                key: id,
                directory: temp.path().to_owned(),
            },
        )
        .await;
    let download_ok = std::fs::read(temp.path().join(&name)).is_ok_and(|data| data == bytes);
    println!(
        "check thumbnail={thumb_ok} preview={preview_ok} download_identical={download_ok} errors={:?}/{:?}",
        preview.err(),
        download.err()
    );
    let deleted = write::delete(s, t, reader.selection.get(&id).unwrap()).await;
    println!("check gallery_delete={:?}", deleted.as_ref().map(|_| ()));
    if deleted.is_ok() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let gone = sample(&mut reader, &cloud, &name, &checksum)
        .await
        .is_none();
    println!("check gallery_fresh_after_delete_absent={gone}");
    assert!(gone && deleted.is_ok() && preview_ok && download_ok && thumb_ok && receipt_ok);
}
