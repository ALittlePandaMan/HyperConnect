//! The application's own data only. No account credentials or device endpoints.
use anyhow::{Context, Result, ensure};
use hc_cloud::notes::NoteEntry;
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
};
use uuid::Uuid;
const STATE: TableDefinition<&str, &[u8]> = TableDefinition::new("profile");
const NOTES: TableDefinition<&str, &[u8]> = TableDefinition::new("notes");
const VERSION: u32 = 1;
pub mod sync;
pub const MAX_NOTE: usize = 4 * 1024 * 1024;
pub fn data_dir() -> Result<PathBuf> {
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("缺少 LOCALAPPDATA")?);
    ensure!(root.is_absolute(), "本地数据目录无效");
    Ok(root.join("HyperConnect-RS"))
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MapLayer {
    #[default]
    OpenStreetMap,
    Guangdong,
    Grid,
    Xyz(PathBuf),
    Package(PathBuf),
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub map_layer: MapLayer,
    pub dark: bool,
    pub tray: bool,
    pub sidebar_collapsed: bool,
    pub download: Option<PathBuf>,
    pub gallery_download: Option<PathBuf>,
    pub notifications: bool,
    pub sound: bool,
    // Older builds wrote mirror_auto_hide=true even without a user choice.
    // Treat auto-hide as opt-in, including for existing profiles.
    #[serde(rename = "auto_hide_mirror_controls")]
    pub mirror_auto_hide: bool,
    /// Explicit opt-in, scoped to the verified local cloud profile.
    pub clipboard_profile: Option<[u8; 16]>,
    pub desktop_link: bool,
    pub sort_asc: bool,
    pub aliases: BTreeMap<String, String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            map_layer: MapLayer::default(),
            dark: false,
            tray: true,
            sidebar_collapsed: false,
            download: None,
            gallery_download: None,
            notifications: true,
            sound: true,
            mirror_auto_hide: false,
            clipboard_profile: None,
            desktop_link: false,
            sort_asc: false,
            aliases: BTreeMap::new(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub task: String,
    pub summary: String,
    pub status: String,
    pub time: String,
    pub directory: Option<PathBuf>,
}
/// A new cloud note has no server ID until the first write returns. Only
/// the account-specific replica may stage one, never the local notebook.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloudDraft {
    pub uuid: String,
    pub folder: String,
    pub title: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub images: BTreeMap<String, hc_cloud::notes::images::Attachment>,
    pub receipt: Option<(String, String)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Notebook {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud_draft: Option<CloudDraft>,
    pub folders: BTreeMap<String, String>,
    pub deleted: BTreeMap<String, String>,
    pub timestamps: HashMap<String, (String, String)>,
    pub current: Option<String>,
    pub attachments: BTreeMap<String, Vec<String>>,
    pub conflicts: BTreeMap<String, String>,
    pub remote_ids: BTreeMap<String, String>,
    pub revisions: BTreeMap<String, u64>,
    pub dirty: std::collections::BTreeSet<String>,
    /// Last acknowledged cloud version, kept only while a write is pending.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub edit_bases: BTreeMap<String, NoteEntry>,
    /// The working draft is still the original row. A competing edit to the
    /// same field requires consent against the latest cloud tag before upload.
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub review: std::collections::BTreeSet<String>,
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cursor_extra: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub folder_tags: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub removed_tags: BTreeMap<String, String>,
    pub account: Option<String>,
}
impl Notebook {
    pub fn modified(&mut self, id: &str, stamp: (String, String)) {
        let revision = self.revisions.entry(id.to_owned()).or_default();
        *revision = revision.saturating_add(1);
        if self.remote_ids.contains_key(id) {
            self.dirty.insert(id.to_owned());
        }
        self.timestamps.insert(id.to_owned(), stamp);
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Profile {
    pub prefs: Settings,
    pub notebook: Notebook,
    pub history: Vec<HistoryEntry>,
    pub order: Vec<String>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub profile: Profile,
    pub notes: Vec<NoteEntry>,
}
pub fn new_id() -> String {
    Uuid::new_v4().as_u128().to_string()
}
#[cfg(test)]
fn fixture_note(title: String, body: String, folder_id: String) -> NoteEntry {
    NoteEntry {
        id: new_id(),
        sync_tag: "1".into(),
        folder_id,
        kind: hc_cloud::notes::NoteKind::MdNote,
        title,
        body,
        extra: Default::default(),
    }
}
/// The desktop profile contains no note bodies or notebook index.
/// Cloud notes live in the account-scoped replica in sync.rs.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ClientProfile {
    pub prefs: Settings,
    pub history: Vec<HistoryEntry>,
}

pub struct Store {
    db: Database,
}
impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;
        let mut b = Database::builder();
        b.set_cache_size(4 * 1024 * 1024);
        let db = b.create(path.join("profile.redb"))?;
        let tx = db.begin_write()?;
        {
            let mut state = tx.open_table(STATE)?;
            let ver = state.get("version")?.map(|v| v.value().to_vec());
            match ver {
                None => {
                    state.insert("version", VERSION.to_le_bytes().as_slice())?;
                }
                Some(v) => ensure!(
                    v == VERSION.to_le_bytes(),
                    "本地数据库版本不受支持，请保留原文件并升级应用"
                ),
            }
            tx.open_table(NOTES)?;
        }
        tx.commit()?;
        Ok(Self { db })
    }
    pub fn load_client(&self) -> Result<ClientProfile> {
        let tx = self.db.begin_read()?;
        let table = tx.open_table(STATE)?;
        Ok(match table.get("profile")? {
            Some(v) => serde_json::from_slice(v.value())?,
            None => ClientProfile::default(),
        })
    }
    /// Preserve old notebook metadata and leave the notes table untouched.
    /// In particular, never commit an empty replica over a pre-upgrade profile.
    pub fn commit_client(&self, client: &ClientProfile) -> Result<()> {
        let tx = self.db.begin_write()?;
        {
            let mut table = tx.open_table(STATE)?;
            let mut stored: serde_json::Map<String, serde_json::Value> =
                match table.get("profile")? {
                    Some(value) => serde_json::from_slice(value.value())?,
                    None => Default::default(),
                };
            stored.insert("prefs".to_owned(), serde_json::to_value(&client.prefs)?);
            let history = &client.history[..client.history.len().min(200)];
            stored.insert("history".to_owned(), serde_json::to_value(history)?);
            table.insert("profile", serde_json::to_vec(&stored)?.as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }
    fn read_profile(tx: &redb::ReadTransaction) -> Result<Profile> {
        let t = tx.open_table(STATE)?;
        Ok(match t.get("profile")? {
            Some(v) => serde_json::from_slice(v.value())?,
            None => Profile::default(),
        })
    }
    pub fn load(&self) -> Result<Snapshot> {
        let tx = self.db.begin_read()?;
        let profile = Self::read_profile(&tx)?;
        let t = tx.open_table(NOTES)?;
        let mut notes = Vec::with_capacity(profile.order.len());
        for id in &profile.order {
            let entry: NoteEntry =
                serde_json::from_slice(t.get(id.as_str())?.context("笔记索引不完整")?.value())?;
            ensure!(&entry.id == id, "笔记标识不匹配");
            notes.push(entry);
        }
        Ok(Snapshot { profile, notes })
    }
    /// Updating the index and note rows in one commit also makes deletion recoverable.
    pub fn commit(&self, snapshot: &Snapshot) -> Result<()> {
        let tx = self.db.begin_write()?;
        let mut profile = snapshot.profile.clone();
        profile.order = snapshot.notes.iter().map(|n| n.id.clone()).collect();
        profile.history.truncate(200);
        let ids: std::collections::HashSet<_> = profile.order.iter().map(String::as_str).collect();
        ensure!(ids.len() == snapshot.notes.len(), "笔记 ID 冲突");
        {
            let mut state = tx.open_table(STATE)?;
            let mut table = tx.open_table(NOTES)?;
            for n in &snapshot.notes {
                ensure!(n.body.len() <= MAX_NOTE, "笔记超过 4 MiB");
                let v = serde_json::to_vec(n)?;
                if table.get(n.id.as_str())?.is_none_or(|b| b.value() != v) {
                    table.insert(n.id.as_str(), v.as_slice())?;
                }
            }
            table.retain(|k, _| ids.contains(k))?;
            state.insert("profile", serde_json::to_vec(&profile)?.as_slice())?;
        }
        tx.commit()?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mirror_controls_stay_visible_until_auto_hide_is_enabled() {
        assert!(!Settings::default().mirror_auto_hide);
        let mut prefs: Settings =
            serde_json::from_str(r#"{"mirror_auto_hide":true,"dark":true}"#).unwrap();
        assert!(!prefs.mirror_auto_hide);
        assert!(prefs.dark);
        prefs.mirror_auto_hide = true;
        let saved = serde_json::to_vec(&prefs).unwrap();
        assert_eq!(serde_json::from_slice::<Settings>(&saved).unwrap(), prefs);
    }
    #[test]
    fn legacy_settings_default_to_online_and_respect_saved_layers() {
        let previous: Settings = serde_json::from_str(r#"{"dark":true}"#).unwrap();
        assert!(previous.dark);
        assert_eq!(previous.map_layer, MapLayer::OpenStreetMap);
        for map_layer in [
            MapLayer::Grid,
            MapLayer::Guangdong,
            MapLayer::OpenStreetMap,
            MapLayer::Xyz("xyz".into()),
            MapLayer::Package("test.hcmap".into()),
        ] {
            let prefs = Settings {
                map_layer,
                ..Settings::default()
            };
            let data = serde_json::to_vec(&prefs).unwrap();
            assert_eq!(serde_json::from_slice::<Settings>(&data).unwrap(), prefs);
        }
    }
    #[test]
    fn old_device_label_is_ignored_without_losing_the_receive_folder() {
        let prefs: Settings =
            serde_json::from_str(r#"{"name":"old","download":"receive"}"#).unwrap();
        assert_eq!(prefs.download.as_deref(), Some(Path::new("receive")));
        assert!(serde_json::to_value(prefs).unwrap().get("name").is_none());
    }

    #[test]
    fn saving_desktop_preferences_preserves_legacy_notebook_and_rows() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut snapshot = store.load().unwrap();
        let entry = fixture_note("old".into(), "untouched".into(), "folder".into());
        snapshot.profile.notebook.current = Some(entry.id.clone());
        snapshot
            .profile
            .notebook
            .folders
            .insert("folder".into(), "old folder".into());
        snapshot.notes.push(entry);
        store.commit(&snapshot).unwrap();

        let mut client = store.load_client().unwrap();
        client.prefs.gallery_download = Some("gallery".into());
        store.commit_client(&client).unwrap();
        drop(store);
        let reopened = Store::open(dir.path()).unwrap();
        let after = reopened.load().unwrap();
        assert_eq!(after.notes, snapshot.notes);
        assert_eq!(after.profile.notebook, snapshot.profile.notebook);
        assert_eq!(reopened.load_client().unwrap(), client);
    }

    #[test]
    fn reopen_and_rollback() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let mut p = s.load().unwrap();
        let n = fixture_note("中文🙂".into(), "# 测试".into(), "0".into());
        p.profile.prefs.dark = true;
        p.profile
            .notebook
            .deleted
            .insert(n.id.clone(), "now".into());
        p.notes.push(n.clone());
        s.commit(&p).unwrap();
        p.notes.push(n.clone());
        assert!(s.commit(&p).is_err());
        drop(s);
        let s = Store::open(d.path()).unwrap();
        let p = s.load().unwrap();
        assert_eq!(p.notes, vec![n]);
        assert!(p.profile.prefs.dark);
        assert!(p.profile.notebook.deleted.contains_key(&p.notes[0].id));
    }
}
