//! A private, bounded list for the signed-in account. There is no on-disk
//! history index. Only bitmap copies own temporary files, never CF_HDROP paths.
use hc_clipboard::Payload;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_ENTRIES: usize = 20;
const MAX_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;
type Profile = [u8; 16];

#[derive(Clone)]
pub struct Preview {
    pub id: u64,
    pub label: String,
    pub from_phone: bool,
    pub file_count: usize,
    pub thumbnail: Option<Arc<image::RgbaImage>>,
}

pub(crate) struct CopyData {
    pub payload: Payload,
    // A bitmap has no source file. Retain the generated PNG while the card
    // or the sender needs it. File drops keep only the original local paths.
    staging: Option<tempfile::TempDir>,
}

struct Entry {
    preview: Preview,
    data: Arc<CopyData>,
    bytes: u64,
}

#[derive(Default)]
struct State {
    profile: Option<Profile>,
    generation: u64,
    revision: u64,
    entries: VecDeque<Entry>,
    sampled: Option<u32>,
    latest: Option<Arc<CopyData>>,
}

impl State {
    fn push(
        &mut self,
        data: Arc<CopyData>,
        from_phone: bool,
        thumbnail: Option<Arc<image::RgbaImage>>,
    ) {
        let payload = &data.payload;
        let first = payload.files.first();
        let label = if data.staging.is_some() {
            let time = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            format!("{}.png", time.as_millis())
        } else if let Some(path) = first {
            path.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else if let Some(value) = &payload.text {
            value
                .trim()
                .chars()
                .take(256)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
        } else {
            return;
        };
        if label.is_empty() {
            return;
        }
        let bytes = if data.staging.is_some() {
            first
                .and_then(|path| path.metadata().ok())
                .map_or(0, |m| m.len())
        } else {
            0
        };
        self.entries.retain(|old| {
            old.data.payload.text != payload.text || old.data.payload.files != payload.files
        });
        self.revision += 1;
        let preview = Preview {
            id: self.revision,
            label,
            from_phone,
            file_count: payload.files.len(),
            thumbnail,
        };
        self.entries.push_front(Entry {
            data,
            preview,
            bytes,
        });
        let mut used = 0;
        self.entries.truncate(MAX_ENTRIES);
        self.entries.retain(|entry| {
            used += entry.bytes;
            used <= MAX_SNAPSHOT_BYTES
        });
    }
}

#[derive(Default, Clone)]
pub struct History {
    state: Arc<Mutex<State>>,
    // The UI observer and LAN publisher can see the same sequence in either
    // order. Serialize reads on blocking workers and share one decoded copy.
    reader: Arc<Mutex<()>>,
    polling: Arc<AtomicBool>,
}

fn thumbnail(payload: &Payload) -> Option<Arc<image::RgbaImage>> {
    #[cfg(windows)]
    if let Some(first) = payload.files.first() {
        return hc_clipboard::preview_image(first).map(Arc::new);
    }
    None
}

impl History {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn version(&self) -> (u64, u64) {
        let s = self.state();
        (s.generation, s.revision)
    }
    pub fn previews(&self, generation: u64) -> Vec<Preview> {
        let s = self.state();
        if s.profile.is_none() || s.generation != generation {
            return Vec::new();
        }
        s.entries.iter().map(|e| e.preview.clone()).collect()
    }
    fn configure(&self, profile: Option<Profile>) -> Option<u64> {
        let mut s = self.state();
        if s.profile != profile {
            s.generation += 1;
            s.revision += 1;
            s.entries.clear();
            s.latest = None;
            s.profile = profile;
            // Enabling or changing accounts must not import the clipboard
            // that was on the desktop before this activation.
            s.sampled = profile.map(|_| hc_clipboard::sequence());
        }
        profile.map(|_| s.generation)
    }
    pub(crate) fn revoke(&self) {
        self.configure(None);
    }
    pub(crate) fn capture(&self, seq: u32, profile: Profile) -> Option<Arc<CopyData>> {
        let _guard = self.reader.lock().ok()?;
        let generation = {
            let s = self.state();
            if s.profile == Some(profile) && s.sampled == Some(seq) {
                return s.latest.clone();
            }
            s.generation
        };
        if seq == 0 || seq != hc_clipboard::sequence() {
            return None;
        }
        let dir = tempfile::Builder::new().prefix("copy-").tempdir().ok()?;
        let payload = hc_clipboard::read_if_changed(seq, dir.path());
        let sample = payload.map(|payload| {
            let generated = payload
                .files
                .first()
                .is_some_and(|f| f.parent() == Some(dir.path()));
            Arc::new(CopyData {
                payload,
                staging: generated.then_some(dir),
            })
        });
        let preview = sample.as_ref().and_then(|v| thumbnail(&v.payload));
        let mut s = self.state();
        if seq != hc_clipboard::sequence() || generation != s.generation {
            return None;
        }
        if s.profile == Some(profile) {
            s.sampled = Some(seq);
            s.latest = sample.clone();
            if let Some(data) = &sample {
                s.push(data.clone(), false, preview);
            }
        }
        sample
    }
    pub(crate) fn received(&self, profile: Profile, payload: Payload, written: u32) {
        let preview = thumbnail(&payload);
        let mut s = self.state();
        if s.profile != Some(profile) || hc_clipboard::sequence() != written {
            return;
        }
        s.sampled = Some(written);
        s.latest = None;
        s.push(
            Arc::new(CopyData {
                payload,
                staging: None,
            }),
            true,
            preview,
        );
    }
    /// Called on a background executor, after resolving the clicked stable ID.
    /// The Windows writer marks restorations as ours so they won't echo back.
    pub fn restore(&self, id: u64) -> bool {
        self.restore_with(id, |payload, valid| {
            hc_clipboard::write_if_unchanged_while(hc_clipboard::baseline()?, payload, valid)
        })
    }

    fn restore_with(
        &self,
        id: u64,
        write: impl FnOnce(&Payload, &dyn Fn() -> bool) -> Option<u32>,
    ) -> bool {
        let Some(data) = self
            .state()
            .entries
            .iter()
            .find(|e| e.preview.id == id)
            .map(|e| e.data.clone())
        else {
            return false;
        };
        let valid = || self.state().entries.iter().any(|e| e.preview.id == id);
        let Some(written) = write(&data.payload, &valid) else {
            return false;
        };
        let mut s = self.state();
        if let Some(i) = s.entries.iter().position(|e| e.preview.id == id)
            && hc_clipboard::sequence() == written
        {
            let item = s.entries.remove(i).unwrap();
            s.entries.push_front(item);
            s.sampled = Some(written);
            s.latest = None;
            s.revision += 1;
        }
        true
    }
}

impl super::Backend {
    /// The account must still be authenticated and match the opt-in. Local
    /// history keeps working when a paired phone temporarily goes offline.
    pub fn poll_clipboard_history(&self, signed_in: Option<Profile>) -> Option<History> {
        let history = &self.history;
        let profile = signed_in.filter(|id| Some(*id) == *self.clipboard.borrow());
        let generation = history.configure(profile)?;
        let seq = hc_clipboard::sequence();
        if seq != 0
            && history.state().sampled != Some(seq)
            && !history.polling.swap(true, Ordering::AcqRel)
        {
            let history = history.clone();
            self.runtime.spawn_blocking(move || {
                if history.version().0 == generation
                    && let Some(profile) = profile
                {
                    let _ = history.capture(seq, profile);
                }
                history.polling.store(false, Ordering::Release);
            });
        }
        Some(history.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn text(s: &str) -> Arc<CopyData> {
        Arc::new(CopyData {
            payload: Payload {
                text: Some(s.into()),
                ..Default::default()
            },
            staging: None,
        })
    }
    #[test]
    fn recent_first_dedup_cap_and_revocation() {
        let h = History::default();
        let g = h.configure(Some([1; 16])).unwrap();
        for i in 0..25 {
            h.state().push(text(&format!("test{i}")), false, None);
        }
        h.state().push(text("test6"), true, None);
        let cards = h.previews(g);
        assert_eq!(cards.len(), 20);
        assert!(cards[0].from_phone);
        assert_eq!(cards[0].label, "test6");
        assert_eq!(cards[1].label, "test24");
        assert_eq!(cards.last().unwrap().label, "test5");
        h.revoke();
        assert!(h.previews(g).is_empty());
        assert!(!h.restore(cards[0].id));
        let next = h.configure(Some([2; 16])).unwrap();
        h.state().push(text("a\nb"), false, None);
        assert_ne!(g, next);
        assert!(h.previews(g).is_empty());
        assert_eq!(h.previews(next)[0].label, "a b");
        assert_eq!(
            h.state()
                .entries
                .front()
                .unwrap()
                .data
                .payload
                .text
                .as_deref(),
            Some("a\nb")
        );
    }
    #[test]
    fn restore_uses_the_full_payload_and_checks_revocation_before_commit() {
        let h = History::default();
        let g = h.configure(Some([1; 16])).unwrap();
        let original = format!("  多行文字\n{}\r\n", "甲".repeat(512));
        h.state().push(text(&original), true, None);
        let card = h.previews(g).remove(0);
        assert_eq!(card.label.chars().count(), 256);
        h.state().push(text("another item"), false, None);
        assert!(h.restore_with(card.id, |payload, valid| {
            assert!(valid());
            assert_eq!(payload.text.as_deref(), Some(original.as_str()));
            Some(hc_clipboard::sequence())
        }));
        assert_eq!(h.previews(g)[0].id, card.id);
        assert!(!h.restore_with(card.id, |_, valid| {
            h.revoke();
            assert!(!valid());
            None
        }));
        assert!(h.previews(g).is_empty());
    }

    #[test]
    fn temporary_image_lives_until_the_last_user_releases_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.png");
        image::RgbaImage::new(10, 20).save(&path).unwrap();
        let data = Arc::new(CopyData {
            payload: Payload {
                text: None,
                files: vec![path.clone()],
            },
            staging: Some(dir),
        });
        let h = History::default();
        let g = h.configure(Some([1; 16])).unwrap();
        h.state()
            .push(data.clone(), false, thumbnail(&data.payload));
        let card = h.previews(g).remove(0);
        #[cfg(windows)]
        assert!(card.thumbnail.is_some());
        assert!(h.restore_with(card.id, |payload, valid| {
            assert!(valid());
            assert_eq!(image::open(&payload.files[0]).unwrap().height(), 20);
            Some(hc_clipboard::sequence())
        }));
        h.revoke();
        assert!(path.exists());
        drop(data);
        assert!(!path.exists());
    }

    #[test]
    fn file_groups_keep_names_without_removing_originals() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["1.txt", "2.txt"].map(|name| dir.path().join(name));
        for f in &paths {
            std::fs::write(f, b"sample").unwrap();
        }
        let h = History::default();
        let g = h.configure(Some([1; 16])).unwrap();
        let data = Arc::new(CopyData {
            payload: Payload {
                text: None,
                files: paths.to_vec(),
            },
            staging: None,
        });
        h.state().push(data, true, None);
        let card = h.previews(g).remove(0);
        assert_eq!(card.label, "1.txt");
        assert_eq!(card.file_count, 2);
        assert!(h.restore_with(card.id, |payload, valid| {
            assert!(valid());
            assert_eq!(payload.files, paths);
            Some(hc_clipboard::sequence())
        }));
        h.revoke();
        assert!(paths.iter().all(|p| p.is_file()));
    }
}
