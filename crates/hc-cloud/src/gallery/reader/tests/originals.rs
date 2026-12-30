use super::*;
use sha1::{Digest, Sha1};
use std::{fs, ops::ControlFlow};

// Large enough to require multiple reads; no media fixture on disk.
fn sample() -> Vec<u8> {
    let pixels = ImageBuffer::from_fn(360, 360, |x: u32, y: u32| {
        let p = (x + 360 * y).wrapping_mul(2654435761);
        let n = p.rotate_left(p % 31).to_le_bytes();
        Rgb([n[0], n[1], n[2]])
    });
    let mut result = Cursor::new(vec![]);
    pixels.write_to(&mut result, ImageFormat::Png).unwrap();
    assert!(result.get_ref().len() > 65536);
    result.into_inner()
}

fn setup(
    name: &str,
    original: &[u8],
    body: Vec<u8>,
) -> (GalleryReader<Offline>, Photo, Rc<Events>) {
    let events = Rc::new(Events::default());
    let mut source = Offline::new(Case::Normal, &events);
    source.original = body;
    let mut reader = GalleryReader::new(source).unwrap();
    let response = serde_json::to_vec(&json!({"code":0,"data":{
        "syncTag":2,"syncExtraInfo":"","lastPage":true,
        "content":[{"id":"25","groupId":1,"status":"custom","type":"image",
            "fileName":name, "size":original.len().to_string(),
            "sha1":format!("{:x}",Sha1::digest(original))}]
    }}))
    .unwrap();
    reader
        .catalog
        .apply_response(&reader.catalog.request(), &response)
        .unwrap();
    let photo = reader.photos().unwrap()[0].clone();
    (reader, photo, events)
}

#[test]
fn original_preserves_bytes_progress_and_existing_file() {
    let directory = tempfile::tempdir().unwrap();
    let data = sample();
    let name = "小米 14 🌅.png";
    let (mut reader, photo, events) = setup(name, &data, data.clone());
    let target = directory.path().join(name);
    let mut last = 0;
    let result = reader
        .download_original(&photo, directory.path(), |n, total| {
            assert_eq!(total, data.len() as u64);
            assert!(n >= last && n - last <= 65536);
            if n == total {
                fs::write(&target, b"other file").unwrap();
            }
            last = n;
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(last, data.len() as u64);
    assert_eq!(result, directory.path().join("小米 14 🌅 (1).png"));
    assert_eq!(fs::read(result).unwrap(), data);
    assert_eq!(fs::read(target).unwrap(), b"other file");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    assert_eq!(events.originals.get(), 1);
}

#[test]
fn wrong_length_checksum_or_image_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let data = sample();
    let mut wrong = data.clone();
    wrong[30] ^= 1;
    let mut extra = data.clone();
    extra.push(0);
    for bytes in [wrong, extra, data[..data.len() - 1].to_vec()] {
        let (mut reader, photo, _) = setup("图.png", &data, bytes);
        assert_eq!(
            reader.download_original(&photo, dir.path(), |_, _| ControlFlow::Continue(())),
            Err(DownloadError::Integrity)
        );
    }
    let error_page = b"<html>Account login required</html>";
    let (mut reader, photo, _) = setup("图.png", error_page, error_page.to_vec());
    assert_eq!(
        reader.download_original(&photo, dir.path(), |_, _| ControlFlow::Continue(())),
        Err(DownloadError::Integrity)
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn cancellation_and_revocation_remove_partial_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = sample();
    for revoke in [false, true] {
        let (mut reader, photo, events) = setup("照片.png", &data, data.clone());
        let result = reader.download_original(&photo, dir.path(), |n, _| {
            if n > 0 {
                if !revoke {
                    return ControlFlow::Break(());
                }
                events.stopped.set(Some(AccessError::Revoked));
            }
            ControlFlow::Continue(())
        });
        assert_eq!(
            result,
            Err(if revoke {
                DownloadError::Read(ReadError::Access(AccessError::Revoked))
            } else {
                DownloadError::Cancelled
            })
        );
        assert_eq!(events.originals.get(), 1);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}

#[test]
fn invalid_name_and_old_snapshot_stop_before_request() {
    let dir = tempfile::tempdir().unwrap();
    for bad in ["../escaped.png", "NUL.png", "a.png:alt", "照片.png.exe"] {
        let (mut reader, photo, events) = setup(bad, b"x", vec![]);
        assert!(matches!(
            reader.download_original(&photo, dir.path(), |_, _| ControlFlow::Continue(())),
            Err(DownloadError::Destination | DownloadError::Metadata)
        ));
        assert_eq!(events.originals.get(), 0);
    }
    let (_, old, _) = setup("新图.png", b"x", vec![]);
    let (mut reader, _, events) = setup("新图.png", b"x", vec![]);
    assert_eq!(
        reader.download_original(&old, dir.path(), |_, _| ControlFlow::Continue(())),
        Err(DownloadError::Read(ReadError::Gallery(GalleryError::Stale)))
    );
    assert_eq!(events.originals.get(), 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}
