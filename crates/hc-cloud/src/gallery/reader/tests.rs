use super::*;
use image::{ImageBuffer, ImageFormat, Rgb};
use serde_json::json;
use std::{cell::Cell, io::Cursor, rc::Rc, time::Duration};

mod originals;

// Local responses only. No real hosts, identity material, request signing,
// profile access or device identifiers.
#[derive(Default)]
struct Events {
    stopped: Cell<Option<AccessError>>,
    pages: Cell<usize>,
    thumbnails: Cell<usize>,
    originals: Cell<usize>,
}

#[derive(Default)]
enum Case {
    #[default]
    Normal,
    IdentityOnly,
    Unverified,
    MissingConsent,
    ConsentUnavailable,
    Revoked,
    DeviceCheck,
    Unsupported,
    Expired,
    DuringPage,
    DuringThumbnail,
    Denied,
    ProtectionChanged,
}

struct Offline {
    events: Rc<Events>,
    case: Case,
    generation: Uuid,
    original: Vec<u8>,
}

impl Offline {
    fn new(case: Case, events: &Rc<Events>) -> Self {
        Self {
            events: events.clone(),
            case,
            generation: Uuid::new_v4(),
            original: Vec::new(),
        }
    }
}

impl OriginalSource for Offline {
    type Body = Cursor<Vec<u8>>;
    fn original(&mut self, _: &Photo) -> Result<Self::Body, ReadError> {
        self.events.originals.set(self.events.originals.get() + 1);
        Ok(Cursor::new(std::mem::take(&mut self.original)))
    }
}

#[test]
fn preview_is_distinct_from_grid_thumbnail_and_original() {
    let (mut reader, events, photo) = first(Case::Normal);
    for _ in 0..2 {
        assert_eq!(reader.thumbnail(&photo).unwrap().width, 1);
        assert_eq!(reader.preview(&photo).unwrap().width, 3);
    }
    assert_eq!(events.thumbnails.get(), 2);
    assert_eq!(events.originals.get(), 0);
    events.stopped.set(Some(AccessError::Revoked));
    assert_eq!(
        reader.preview(&photo).err(),
        Some(AccessError::Revoked.into())
    );
    assert_eq!(events.thumbnails.get(), 2);
}

impl GallerySource for Offline {
    fn access(&self) -> Result<Access, AccessError> {
        if let Some(reason) = self.events.stopped.get() {
            return Err(reason);
        }
        if matches!(self.case, Case::IdentityOnly) {
            return Err(AccessError::NoGrant);
        }
        Ok(Access {
            generation: self.generation,
            expires_at: if matches!(self.case, Case::Expired) {
                Instant::now()
            } else {
                Instant::now() + Duration::from_secs(60)
            },
            gallery_supported: !matches!(self.case, Case::Unsupported),
            remote_consent: match self.case {
                Case::Revoked => Some(false),
                Case::ConsentUnavailable => None,
                _ => Some(true),
            },
            local_consent: !matches!(self.case, Case::MissingConsent),
            verification_required: match self.case {
                Case::DeviceCheck => Some(true),
                Case::Unverified => None,
                _ => Some(false),
            },
        })
    }

    fn page(&mut self, req: &PageRequest) -> Result<Vec<u8>, ReadError> {
        let i = self.events.pages.get();
        self.events.pages.set(i + 1);
        if i == 1 {
            match self.case {
                // The replacement account also has access. Its responses
                // still cannot be committed to the old reader.
                Case::DuringPage => self.generation = Uuid::new_v4(),
                Case::Denied => return Err(AccessError::Revoked.into()),
                Case::ProtectionChanged => return Ok(br#"{"code":11009}"#.to_vec()),
                _ => {}
            }
        }
        assert_eq!(req.sync_tag(), i.to_string());
        assert_eq!(req.sync_extra_info(), if i == 0 { "" } else { "offset" });
        Ok(serde_json::to_vec(&json!({"code":0,"data":{
            "syncTag":i+1,"syncExtraInfo":"offset","lastPage":i>0,
            "content":[{"id":i+1,"groupId":1,"status":"custom","type":"image",
                "dateTaken":100+i,"thumbnailInfo":{"data":"fixture"},
                "bigThumbnailInfo":{"data":"larger fixture"}}]
        }}))
        .unwrap())
    }

    fn thumbnail(&mut self, _: &Photo, size: ThumbnailSize) -> Result<Vec<u8>, ReadError> {
        self.events.thumbnails.set(self.events.thumbnails.get() + 1);
        if matches!(self.case, Case::DuringThumbnail) {
            self.events
                .stopped
                .set(Some(AccessError::VerificationRequired));
        }
        let mut data = Cursor::new(Vec::new());
        let width = if size == ThumbnailSize::Large { 3 } else { 1 };
        ImageBuffer::from_pixel(width, 1, Rgb([10u8, 20, 30]))
            .write_to(&mut data, ImageFormat::Png)
            .unwrap();
        Ok(data.into_inner())
    }
}

#[test]
fn identity_alone_and_incomplete_checks_never_start_io() {
    for (case, reason) in [
        (Case::IdentityOnly, AccessError::NoGrant),
        (Case::Unverified, AccessError::Unknown),
        (Case::ConsentUnavailable, AccessError::Unknown),
        (Case::Revoked, AccessError::Revoked),
        (Case::MissingConsent, AccessError::ConsentRequired),
        (Case::Unsupported, AccessError::Unsupported),
        (Case::DeviceCheck, AccessError::VerificationRequired),
        (Case::Expired, AccessError::Expired),
    ] {
        let events = Rc::new(Events::default());
        let result = GalleryReader::new(Offline::new(case, &events));
        assert_eq!(result.err(), Some(reason));
        assert_eq!(events.pages.get() + events.thumbnails.get(), 0);
    }
}

fn first(case: Case) -> (GalleryReader<Offline>, Rc<Events>, Photo) {
    let events = Rc::new(Events::default());
    let mut reader = GalleryReader::new(Offline::new(case, &events)).unwrap();
    assert_eq!(reader.next_page(), Ok(Progress::More));
    let photo = reader.photos().unwrap()[0].clone();
    (reader, events, photo)
}

#[test]
fn two_pages_and_one_thumbnail_then_revocation_on_cache_hit() {
    let (mut reader, events, photo) = first(Case::Normal);
    assert_eq!(reader.next_page(), Ok(Progress::Complete));
    assert_eq!(reader.photos().unwrap().len(), 2);
    for _ in 0..2 {
        assert_eq!(reader.thumbnail(&photo).unwrap().bgra, [30, 20, 10, 255]);
    }
    events.stopped.set(Some(AccessError::Revoked));
    assert_eq!(
        reader.thumbnail(&photo).err(),
        Some(AccessError::Revoked.into())
    );
    assert!(reader.catalog.newest_first().is_empty());
    assert_eq!(events.thumbnails.get(), 1);
    assert_eq!(events.pages.get(), 2);
}

#[test]
fn rejects_late_success_after_account_switch_or_verification_change() {
    let (mut reader, _, _) = first(Case::DuringPage);
    assert_eq!(reader.next_page(), Err(AccessError::Expired.into()));
    assert!(reader.catalog.newest_first().is_empty());
    let (mut reader, _, photo) = first(Case::DuringThumbnail);
    assert_eq!(
        reader.thumbnail(&photo).err(),
        Some(AccessError::VerificationRequired.into())
    );
    assert!(reader.catalog.newest_first().is_empty());
}

#[test]
fn same_photo_id_in_different_sessions_cannot_trigger_a_download() {
    let (mut old, _, snapshot) = first(Case::Normal);
    old.disconnect();
    assert_eq!(old.next_page(), Err(AccessError::Expired.into()));
    let (mut next, events, _) = first(Case::Normal);
    assert_eq!(
        next.thumbnail(&snapshot).err(),
        Some(GalleryError::Stale.into())
    );
    assert_eq!(events.thumbnails.get(), 0);
}

#[test]
fn terminal_failures_drop_source_without_automatic_replay() {
    for (case, reason) in [
        (
            Case::ProtectionChanged,
            ReadError::Gallery(GalleryError::AccessChanged),
        ),
        (Case::Denied, ReadError::Access(AccessError::Revoked)),
    ] {
        let (mut reader, events, photo) = first(case);
        reader.thumbnail(&photo).unwrap();
        assert_eq!(reader.next_page(), Err(reason));
        assert!(reader.catalog.newest_first().is_empty());
        assert!(reader.thumbnail(&photo).is_err());
        assert!(reader.next_page().is_err());
        assert_eq!(events.pages.get(), 2);
        assert_eq!(events.thumbnails.get(), 1);
    }
}
