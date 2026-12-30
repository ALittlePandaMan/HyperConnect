//! Stage an explicit edit to a single existing cloud Markdown note. No
//! code here scans local notebooks, creates remote documents or sends data.
use super::*;
use hc_cloud::notes::delta::update_tag;
use hc_cloud::notes::images::{Attachment, attachments, set_attachments};

/// Fixed snapshot for a single update. Never log the note or cursor.
pub struct PendingEdit {
    session: Uuid,
    remote: String,
    local: String,
    revision: u64,
    entry: NoteEntry,
    review: bool,
}

impl PendingEdit {
    pub fn needs_confirmation(&self) -> bool {
        self.review
    }

    pub fn remote_id(&self) -> &str {
        &self.remote
    }
    pub fn base_tag(&self) -> &str {
        &self.entry.sync_tag
    }
    pub fn title(&self) -> &str {
        &self.entry.title
    }
    pub fn content(&self) -> &str {
        &self.entry.body
    }
    pub fn folder_id(&self) -> &str {
        &self.entry.folder_id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn source_fields(&self) -> &serde_json::Map<String, serde_json::Value> {
        &self.entry.extra
    }
}

pub fn can_edit_snapshot(data: &Snapshot, local: &str) -> bool {
    editable(data, local).is_ok()
}

fn editable<'a>(data: &'a Snapshot, local: &str) -> Result<(&'a NoteEntry, &'a str, u64)> {
    let book = &data.profile.notebook;
    let remote = book.remote_ids.get(local).context("该笔记不属于此云账号")?;
    let note = data
        .notes
        .iter()
        .find(|entry| entry.id == local)
        .context("找不到指定的云笔记")?;
    ensure!(
        note.kind.is_writable_markdown()
            && note.folder_id != "2"
            && !book.deleted.contains_key(local)
            && !book.conflicts.contains_key(local),
        "笔记只读或已删除"
    );
    // An update must not strip attachments or advanced content.
    let extra = &note.extra;
    ensure!(
        book.attachments.get(local).is_none_or(Vec::is_empty) && supported_fields(extra),
        "暂不修改带其他附件或子笔记的云笔记"
    );
    Ok((
        note,
        remote,
        book.revisions.get(local).copied().unwrap_or(0),
    ))
}

pub(super) fn supported_fields(extra: &serde_json::Map<String, serde_json::Value>) -> bool {
    extra
        .get("setting")
        .is_none_or(|s| s.is_object() || s.is_null())
        && extra
            .get("subNotes")
            .is_none_or(|v| v.is_null() || v.as_str() == Some(""))
        && attachments(extra).is_ok_and(|items| items.values().all(Attachment::image))
}

// The phone prefers extraInfo.title over subject. Keep all other cloud fields.
pub(super) fn sync_title(note: &mut NoteEntry) -> Result<()> {
    if let Some(serde_json::Value::String(info)) = note.extra.get_mut("extraInfo")
        && !info.is_empty()
    {
        let mut fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(info).map_err(|_| anyhow::anyhow!("不支持的笔记元数据"))?;
        fields.insert("title".into(), note.title.clone().into());
        *info = serde_json::to_string(&fields)?;
    }
    Ok(())
}

impl Replica {
    /// Store the selected document first. Require both the version last
    /// displayed in the editor and its local revision to still be current.
    pub fn edit_markdown(
        &mut self,
        local: &str,
        base_tag: &str,
        revision: u64,
        title: String,
        body: String,
    ) -> Result<PendingEdit> {
        self.edit_markdown_with_images(local, base_tag, revision, title, body, &[])
    }

    pub fn edit_markdown_with_images(
        &mut self,
        local: &str,
        base_tag: &str,
        revision: u64,
        title: String,
        body: String,
        new_images: &[Attachment],
    ) -> Result<PendingEdit> {
        let mut data = self.snapshot()?;
        let (note, remote, current) = editable(&data, local)?;
        ensure!(
            note.sync_tag == base_tag && current == revision,
            "云笔记在编辑后已变化，请重新加载"
        );
        ensure!(note.title != title || note.body != body, "内容未变更");
        ensure!(
            revision < u64::MAX && title.len() <= MAX_NOTE && body.len() <= MAX_NOTE,
            "超出笔记限制"
        );
        let remote = remote.to_owned();
        if !data.profile.notebook.dirty.contains(local) {
            let base = note.clone();
            data.profile
                .notebook
                .edit_bases
                .insert(local.to_owned(), base);
        }
        let note = data
            .notes
            .iter_mut()
            .find(|n| n.id == local)
            .context("笔记缺失")?;
        note.apply_markdown_edit(title, body)?;
        let mut images = attachments(&note.extra)?;
        for image in new_images {
            ensure!(image.valid() && image.image(), "不支持的图片附件");
            if let Some(previous) = images.get(&image.digest) {
                ensure!(previous.file_id == image.file_id, "图片附件已变更");
            } else {
                images.insert(image.digest.clone(), image.clone());
            }
        }
        set_attachments(&mut note.extra, &images)?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        note.extra
            .insert("modifyDate".into(), u64::try_from(now)?.into());
        sync_title(note)?;
        let entry = note.clone();
        let book = &mut data.profile.notebook;
        book.revisions.insert(local.to_owned(), revision + 1);
        book.dirty.insert(local.to_owned());
        self.db.commit(&data)?;
        Ok(PendingEdit {
            session: self.session,
            local: local.into(),
            remote,
            entry,
            revision: revision + 1,
            review: data.profile.notebook.review.contains(local),
        })
    }

    /// Resume only the explicitly selected cloud note after a restart.
    pub fn pending_edit(&self, local: &str) -> Result<PendingEdit> {
        let data = self.snapshot()?;
        let (entry, remote, revision) = editable(&data, local)?;
        ensure!(
            data.profile.notebook.dirty.contains(local),
            "此笔记没有待同步修改"
        );
        Ok(PendingEdit {
            session: self.session,
            local: local.into(),
            remote: remote.into(),
            entry: entry.clone(),
            revision,
            review: data.profile.notebook.review.contains(local),
        })
    }

    /// When a response is lost the user may already have typed more. An
    /// exact echo of this request is a known intermediate version.
    pub fn remember_submission(&mut self, sent: &PendingEdit) {
        if sent.session == self.session {
            self.submission = Some(sent.entry.clone());
        }
    }

    /// A late response may acknowledge the old body but must never mark a
    /// later edit as sent. Only the matching account, ID and base tag qualify.
    pub fn acknowledge(&mut self, sent: &PendingEdit, response: &[u8]) -> Result<()> {
        ensure!(sent.session == self.session, "过期的笔记提交结果");
        let tag = update_tag(response, &sent.remote)?;
        ensure!(newer_tag(&tag, sent.base_tag()), "笔记写入未返回新版本");
        let mut data = self.snapshot()?;
        let (note, remote, revision) = editable(&data, &sent.local)?;
        ensure!(
            remote == sent.remote
                && note.sync_tag == sent.base_tag()
                && data.profile.notebook.dirty.contains(&sent.local)
                && revision >= sent.revision,
            "笔记提交结果与当前版本不符"
        );
        let row = data
            .notes
            .iter_mut()
            .find(|n| n.id == sent.local)
            .context("笔记缺失")?;
        row.sync_tag = tag;
        data.profile.notebook.review.remove(&sent.local);
        if revision == sent.revision {
            data.profile.notebook.dirty.remove(&sent.local);
            data.profile.notebook.edit_bases.remove(&sent.local);
        } else {
            let mut base = sent.entry.clone();
            base.sync_tag.clone_from(&row.sync_tag);
            data.profile
                .notebook
                .edit_bases
                .insert(sent.local.clone(), base);
        }
        self.db.commit(&data)?;
        self.submission = None;
        Ok(())
    }
}
