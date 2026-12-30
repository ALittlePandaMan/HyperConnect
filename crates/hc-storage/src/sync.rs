//! Transactional, per-account cloud notes. Never enqueue a local notebook.
use super::*;
use hc_cloud::notes::{
    delta::{Delta, Page},
    is_positive_decimal_id, newer_tag,
};
use std::collections::HashSet;

mod edit;
mod reconcile;
#[cfg(test)]
mod roundtrip;
pub use edit::{PendingEdit, can_edit_snapshot};

pub enum Change {
    Put(NoteEntry),
    Delete { remote_id: String, stamp: String },
}

pub struct Replica {
    db: Store,
    account: String,
    session: Uuid,
    submission: Option<NoteEntry>,
    request: Uuid,
    seen: HashSet<(String, String)>,
}

/// A page can be submitted only to the replica and generation that issued it.
pub struct Pull {
    request: Uuid,
    tag: String,
    extra: String,
}
impl Pull {
    pub fn sync_tag(&self) -> &str {
        &self.tag
    }
    pub fn sync_extra_info(&self) -> &str {
        &self.extra
    }
}

impl Replica {
    pub fn open(root: &Path, account: Uuid) -> Result<Self> {
        ensure!(!account.is_nil(), "缺少云账号标识");
        let account = account.to_string();
        let db = Store::open(&root.join("replicas").join(&account))?;
        Ok(Self {
            db,
            account,
            session: Uuid::new_v4(),
            submission: None,
            request: Uuid::new_v4(),
            seen: HashSet::new(),
        })
    }
    fn check_owner(&self, book: &Notebook) -> Result<()> {
        ensure!(
            book.account.as_ref().is_none_or(|a| a == &self.account),
            "账号不匹配"
        );
        Ok(())
    }
    pub fn snapshot(&self) -> Result<Snapshot> {
        let data = self.db.load()?;
        self.check_owner(&data.profile.notebook)?;
        Ok(data)
    }

    pub fn checkpoint_draft(&mut self, uuid: &str, draft: Option<CloudDraft>) -> Result<()> {
        let mut data = self.snapshot()?;
        let book = &mut data.profile.notebook;
        ensure!(
            book.account.as_ref() == Some(&self.account),
            "请先同步云笔记"
        );
        ensure!(
            Uuid::parse_str(uuid).is_ok()
                && draft.as_ref().is_none_or(|d| d.uuid == uuid)
                && book.cloud_draft.as_ref().is_none_or(|d| d.uuid == uuid),
            "草稿不匹配"
        );
        book.cloud_draft = draft;
        self.db.commit(&data)
    }

    // Retire only the detached backup after reading back its new, independent
    // cloud note, including every attachment. Never modify the parent.
    pub fn finish_conflict_copy(&mut self, key: &str, tag: &str, remote: &str) -> Result<String> {
        let mut data = self.snapshot()?;
        let book = &data.profile.notebook;
        let parent = book.conflicts.get(key).context("副本不存在")?;
        let (created, _) = book
            .remote_ids
            .iter()
            .find(|(_, id)| *id == remote)
            .context("尚未同步新笔记")?;
        ensure!(
            created != parent
                && !book.remote_ids.contains_key(key)
                && !book.dirty.contains(created)
                && can_edit_snapshot(&data, created),
            "恢复目标无效"
        );
        let copy = data
            .notes
            .iter()
            .find(|n| n.id == key)
            .context("副本不存在")?;
        let saved = data
            .notes
            .iter()
            .find(|n| n.id == *created)
            .context("新笔记不存在")?;
        ensure!(
            copy.sync_tag == tag
                && saved.kind == copy.kind
                && saved.title == copy.title
                && saved.body == copy.body,
            "副本校验失败"
        );
        ensure!(reconcile::files_preserved(copy, saved), "副本附件校验失败");
        let created = created.clone();
        let book = &mut data.profile.notebook;
        book.conflicts.remove(key);
        book.timestamps.remove(key);
        book.attachments.remove(key);
        book.revisions.remove(key);
        if book.current.as_deref() == Some(key) {
            book.current = Some(created.clone());
        }
        data.notes.retain(|n| n.id != key);
        self.db.commit(&data)?;
        Ok(created)
    }

    pub fn pull(&self) -> Result<Pull> {
        let book = Store::read_profile(&self.db.db.begin_read()?)?.notebook;
        self.check_owner(&book)?;
        Ok(Pull {
            request: self.request,
            tag: book.cursor.unwrap_or_else(|| "0".into()),
            extra: book.cursor_extra,
        })
    }

    /// Only pass responses from the current authorized source. Returns the
    /// server's lastPage flag after both rows and continuation are durable.
    pub fn apply_response(&mut self, sent: &Pull, data: &[u8]) -> Result<bool> {
        ensure!(sent.request == self.request, "过期的笔记响应");
        let page = Page::decode(data)?;
        let mut state = self.snapshot()?;
        let book = &state.profile.notebook;
        ensure!(
            book.cursor.as_deref().unwrap_or("0") == sent.tag && book.cursor_extra == sent.extra,
            "笔记分页状态已变更"
        );
        let next = (page.tag, page.extra);
        let current = (sent.tag.clone(), sent.extra.clone());
        ensure!(
            (next.0.len(), &next.0) >= (current.0.len(), &current.0),
            "笔记同步版本回退"
        );
        if !page.last {
            ensure!(
                next != current && !self.seen.contains(&next) && self.seen.len() < 10000,
                "笔记分页未前进"
            );
        }
        for change in page.changes {
            merge(&mut state, change, self.submission.as_ref())?;
        }
        self.save_page(&mut state, next)?;
        if page.last {
            self.seen.clear();
        } else {
            self.seen.insert(current);
        }
        Ok(page.last)
    }

    fn save_page(&mut self, state: &mut Snapshot, next: (String, String)) -> Result<()> {
        let book = &mut state.profile.notebook;
        book.account = Some(self.account.clone());
        book.cursor = Some(next.0);
        book.cursor_extra = next.1;
        self.db.commit(state)?;
        if let Some(sent) = &self.submission
            && state
                .profile
                .notebook
                .edit_bases
                .get(&sent.id)
                .is_none_or(|base| base.sync_tag != sent.sync_tag)
        {
            self.submission = None;
        }
        self.request = Uuid::new_v4();
        Ok(())
    }

    /// Older normalized callers supply a cursor but no secondary marker.
    pub fn apply(
        &mut self,
        expected: Option<&str>,
        next: String,
        page: Vec<Change>,
    ) -> Result<Snapshot> {
        let mut data = self.snapshot()?;
        let book = &data.profile.notebook;
        ensure!(
            book.cursor.as_deref() == expected && book.cursor_extra.is_empty() && !next.is_empty(),
            "游标不匹配"
        );
        for change in page {
            match change {
                Change::Put(entry) => {
                    merge(&mut data, Delta::Put(entry), self.submission.as_ref())?
                }
                Change::Delete { remote_id, stamp } => {
                    remove(&mut data, &remote_id, None, Some(stamp))?
                }
            }
        }
        self.save_page(&mut data, (next, String::new()))?;
        self.seen.clear();
        Ok(data)
    }
}

fn find_note(data: &Snapshot, id: &str, tag: Option<&str>) -> Result<Option<String>> {
    ensure!(is_positive_decimal_id(id), "无效远程 ID");
    let book = &data.profile.notebook;
    let Some((local, _)) = book.remote_ids.iter().find(|(_, v)| v.as_str() == id) else {
        return Ok(None);
    };
    let note = data
        .notes
        .iter()
        .find(|n| n.id == *local)
        .context("笔记映射损坏")?;
    if let Some(t) = tag
        && !newer_tag(t, &note.sync_tag)
    {
        return Ok(None);
    }
    Ok(Some(local.clone()))
}

/// Keep a conflict copy detached from the remote ID and upload queue.
fn preserve(data: &mut Snapshot, local: &str, remote: Option<&NoteEntry>) -> Result<()> {
    let book = &mut data.profile.notebook;
    if !book.dirty.remove(local) {
        return Ok(());
    }
    book.edit_bases.remove(local);
    book.review.remove(local);
    let note = data
        .notes
        .iter()
        .find(|n| n.id == local)
        .context("修改的笔记缺失")?;
    if remote.is_some_and(|r| {
        r.title == note.title
            && r.body == note.body
            && r.folder_id == note.folder_id
            && r.kind == note.kind
            && reconcile::files_preserved(note, r)
    }) {
        return Ok(());
    }
    let mut copy = note.clone();
    copy.id = new_id();
    copy.title.push_str(" (冲突副本)");
    book.conflicts.insert(copy.id.clone(), local.to_owned());
    if let Some(files) = book.attachments.get(local).cloned() {
        book.attachments.insert(copy.id.clone(), files);
    }
    if let Some(time) = book.timestamps.get(local).cloned() {
        book.timestamps.insert(copy.id.clone(), time);
    }
    data.notes.push(copy);
    Ok(())
}

/// A move to a private folder is indistinguishable here from removal.
/// Keep only the tag for replay prevention, never the incoming private body.
fn remove(data: &mut Snapshot, id: &str, tag: Option<&str>, stamp: Option<String>) -> Result<()> {
    let local = find_note(data, id, tag)?;
    let book = &data.profile.notebook;
    if tag.is_some_and(|t| {
        book.removed_tags
            .get(id)
            .is_some_and(|prev| !newer_tag(t, prev))
    }) {
        return Ok(());
    }
    let Some(local) = local else {
        if let Some(t) = tag
            && !book.remote_ids.values().any(|v| v == id)
        {
            data.profile
                .notebook
                .removed_tags
                .insert(id.into(), t.into());
        }
        return Ok(());
    };
    preserve(data, &local, None)?;
    let book = &mut data.profile.notebook;
    if let Some(stamp) = stamp {
        if let Some(t) = tag {
            data.notes
                .iter_mut()
                .find(|n| n.id == local)
                .context("删除目标缺失")?
                .sync_tag = t.into();
        }
        book.deleted.insert(local, stamp);
    } else {
        if let Some(t) = tag {
            book.removed_tags.insert(id.into(), t.into());
        }
        book.remote_ids.remove(&local);
        book.deleted.remove(&local);
        book.revisions.remove(&local);
        book.timestamps.remove(&local);
        book.attachments.remove(&local);
        if book.current.as_deref() == Some(&local) {
            book.current = None;
        }
        data.notes.retain(|n| n.id != local);
    }
    Ok(())
}

fn merge(data: &mut Snapshot, change: Delta, submission: Option<&NoteEntry>) -> Result<()> {
    match change {
        Delta::Folder { id, tag, name } => {
            let book = &mut data.profile.notebook;
            if book
                .folder_tags
                .get(&id)
                .is_some_and(|old| !newer_tag(&tag, old))
            {
                return Ok(());
            }
            book.folder_tags.insert(id.clone(), tag);
            if let Some(title) = name {
                book.folders.insert(id, title);
            } else {
                book.folders.remove(&id);
            }
        }
        Delta::Deleted { id, tag, stamp } => remove(data, &id, Some(&tag), Some(stamp))?,
        Delta::Removed { id, tag } => remove(data, &id, Some(&tag), None)?,
        Delta::Put(mut entry) => {
            entry.validate_ids()?;
            let remote = entry.id.clone();
            if entry.folder_id == "2" {
                return remove(data, &remote, Some(&entry.sync_tag), None);
            }
            let book = &data.profile.notebook;
            if book
                .removed_tags
                .get(&remote)
                .is_some_and(|old| !newer_tag(&entry.sync_tag, old))
            {
                return Ok(());
            }
            let local = find_note(data, &remote, Some(&entry.sync_tag))?;
            if let Some(local) = local {
                entry.id = local.clone();
                if let Some((merged, review)) = reconcile::rebase(data, &entry, submission) {
                    let book = &mut data.profile.notebook;
                    if merged.title == entry.title && merged.body == entry.body {
                        // The cloud already contains all edits. Do not write an
                        // identical version and trigger another device's sync.
                        book.dirty.remove(&local);
                        book.edit_bases.remove(&local);
                        book.review.remove(&local);
                    } else {
                        if review {
                            book.review.insert(local.clone());
                        }
                        book.edit_bases.insert(local.clone(), entry);
                        entry = merged;
                    }
                } else {
                    preserve(data, &local, Some(&entry))?;
                }
                data.profile.notebook.deleted.remove(&local);
                let row = data
                    .notes
                    .iter_mut()
                    .find(|n| n.id == local)
                    .context("笔记缺失")?;
                *row = entry;
            } else if !book.remote_ids.values().any(|v| v == &remote) {
                let book = &mut data.profile.notebook;
                book.removed_tags.remove(&remote);
                entry.id = new_id();
                book.remote_ids.insert(entry.id.clone(), remote);
                data.notes.push(entry);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn create_checkpoint_survives_restart_and_is_account_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let account = Uuid::new_v4();
        let uuid = Uuid::new_v4().to_string();
        let draft = CloudDraft {
            uuid: uuid.clone(),
            folder: "0".into(),
            title: "草稿".into(),
            body: "测试正文".into(),
            images: Default::default(),
            receipt: Some(("123".into(), "456".into())),
        };
        let mut first = Replica::open(dir.path(), account).unwrap();
        first.apply(None, "1".into(), vec![]).unwrap();
        first.checkpoint_draft(&uuid, Some(draft.clone())).unwrap();
        drop(first);
        let mut reopened = Replica::open(dir.path(), account).unwrap();
        assert_eq!(
            reopened.snapshot().unwrap().profile.notebook.cloud_draft,
            Some(draft)
        );
        assert!(
            reopened
                .checkpoint_draft(&Uuid::new_v4().to_string(), None)
                .is_err()
        );
        assert!(
            Replica::open(dir.path(), Uuid::new_v4())
                .unwrap()
                .snapshot()
                .unwrap()
                .profile
                .notebook
                .cloud_draft
                .is_none()
        );
        reopened.checkpoint_draft(&uuid, None).unwrap();
        assert!(
            reopened
                .snapshot()
                .unwrap()
                .profile
                .notebook
                .cloud_draft
                .is_none()
        );
    }

    #[test]
    fn isolated_incremental_merge_and_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let mut replica = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
        let mut remote = fixture_note("标题".into(), "原文".into(), "0".into());
        let mut data = replica
            .apply(None, "1".into(), vec![Change::Put(remote.clone())])
            .unwrap();
        let id = data.notes[0].id.clone();
        assert_ne!(id, remote.id);
        data.notes[0].body = "本地修改".into();
        data.profile.notebook.modified(&id, Default::default());
        replica.db.commit(&data).unwrap();
        remote.sync_tag = "2".into();
        remote.body = "云端修改".into();
        let merged = replica
            .apply(Some("1"), "2".into(), vec![Change::Put(remote.clone())])
            .unwrap();
        assert_eq!(merged.notes[1].body, "本地修改");
        assert_eq!(merged.notes[0].body, "云端修改");
        assert!(replica.apply(Some("1"), "3".into(), vec![]).is_err());
        let mut invalid = remote.clone();
        invalid.id = "bad".into();
        assert!(
            replica
                .apply(
                    Some("2"),
                    "3".into(),
                    vec![
                        Change::Delete {
                            remote_id: remote.id,
                            stamp: "now".into()
                        },
                        Change::Put(invalid)
                    ]
                )
                .is_err()
        );
        assert!(
            replica
                .snapshot()
                .unwrap()
                .profile
                .notebook
                .deleted
                .is_empty()
        );
        assert!(
            Replica::open(dir.path(), Uuid::new_v4())
                .unwrap()
                .snapshot()
                .unwrap()
                .notes
                .is_empty()
        );
        assert!(
            Store::open(dir.path())
                .unwrap()
                .load()
                .unwrap()
                .notes
                .is_empty()
        );
    }
}
