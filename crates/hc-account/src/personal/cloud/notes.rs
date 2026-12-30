//! Authorized system Notes synchronization under the current cloud account.
use super::{SessionClient, access::Transport};
use crate::oidc::Failure;
use hc_cloud::notes::images::{Attachment, attachments, referenced_images, set_attachments};
use hc_storage::sync::{PendingEdit, Replica, can_edit_snapshot};
use reqwest::Method;
use serde_json::{Value, value::RawValue};
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::Arc,
};
use uuid::Uuid;

mod images;
mod resources;
pub use images::NoteImage;
pub use resources::TodoRow;

const FULL: &str = "/mic/note/pc/v3.1/user/full";
const UPDATE: &str = "/mic/note/pc/v3.1/user/note";

pub enum NotesCommand {
    PrepareImage {
        key: String,
        request: u64,
        bytes: Vec<u8>,
    },
    ReadImage {
        key: String,
        digest: String,
    },
    Pull,
    PullDeleted,
    Restore {
        key: String,
        tag: String,
    },
    PullTodos,
    CreateTodo(String),
    UpdateTodo {
        key: String,
        tag: String,
        text: Option<String>,
        finished: Option<bool>,
    },
    DeleteTodo {
        key: String,
        tag: String,
    },
    Trash {
        key: String,
        tag: String,
    },
    Create {
        uuid: String,
        title: String,
        body: String,
        folder: String,
    },
    Folder {
        name: String,
    },
    Edit {
        reconcile: bool,
        confirmed: bool,
        key: String,
        tag: String,
        revision: u64,
        title: String,
        body: String,
    },
}

impl NotesCommand {
    pub fn image_dispatch_error(&self, message: &'static str) -> Option<NotesState> {
        match self {
            Self::PrepareImage { key, request, .. } => Some(NotesState::ImageError {
                key: key.clone(),
                request: Some(*request),
                message,
            }),
            Self::ReadImage { key, .. } => Some(NotesState::ImageError {
                key: key.clone(),
                request: None,
                message,
            }),
            _ => None,
        }
    }

    pub(super) fn is_image_request(&self) -> bool {
        matches!(self, Self::PrepareImage { .. } | Self::ReadImage { .. })
    }
}

pub enum NotesState {
    ImagePrepared {
        key: String,
        request: u64,
        digest: String,
        image: Arc<NoteImage>,
    },
    ImageRead {
        key: String,
        digest: String,
        image: Arc<NoteImage>,
    },
    ImageError {
        key: String,
        request: Option<u64>,
        message: &'static str,
    },
    Loading,
    /// Re-submit the current editor contents once, pulling the cloud version first.
    Reconcile,
    Ready(NotesPage),
    Deleted {
        entries: Vec<NoteRow>,
        restored: bool,
    },
    Todos {
        entries: Vec<TodoRow>,
        notice: Option<&'static str>,
    },
    TodoAccessRequired,
    Error(&'static str),
    AccessRequired(&'static str),
}

#[derive(Clone)]
pub struct NoteRow {
    pub folder: String,
    pub deleted: bool,
    pub modified_ms: Option<i64>,
    pub key: String,
    pub tag: String,
    pub revision: u64,
    pub title: String,
    pub body: String,
    pub writable: bool,
    pub needs_confirmation: bool,
    pub pending: bool,
}

impl NoteRow {
    pub fn draft(folder: String) -> Self {
        Self {
            key: Uuid::new_v4().to_string(),
            folder,
            deleted: false,
            modified_ms: timestamp().ok().map(|v| v as i64),
            tag: String::new(),
            revision: 0,
            title: String::new(),
            body: String::new(),
            writable: true,
            needs_confirmation: false,
            pending: false,
        }
    }
}

pub struct NotesPage {
    pub unavailable: bool,
    pub folders: std::collections::BTreeMap<String, String>,
    pub created: Option<String>,
    pub entries: Vec<NoteRow>,
    pub recovered: Option<Box<NoteRow>>,
    pub has_more: bool,
    pub saved: bool,
}

pub(super) struct Reader {
    replica: Option<Replica>,
    resources: resources::Resources,
    pending_images: VecDeque<(String, Attachment)>,
    previews: BTreeMap<String, (String, Vec<u8>)>,

    root: PathBuf,
    account: Uuid,
}
impl Reader {
    pub(super) fn new(root: PathBuf, account: Uuid) -> Self {
        Self {
            replica: None,
            resources: resources::Resources::default(),
            pending_images: VecDeque::new(),
            previews: BTreeMap::new(),

            root,
            account,
        }
    }

    async fn replica(&mut self) -> Result<&mut Replica, Failure> {
        if self.replica.is_none() {
            let root = self.root.clone();
            let key = self.account;
            let replica = tokio::task::spawn_blocking(move || Replica::open(&root, key))
                .await
                .map_err(|_| Failure::Invalid)?
                .map_err(|_| Failure::Invalid)?;
            self.replica = Some(replica);
        }
        self.replica.as_mut().ok_or(Failure::Invalid)
    }

    async fn prepare_image(
        &mut self,
        key: &str,
        bytes: Vec<u8>,
    ) -> Result<(String, Arc<NoteImage>), Failure> {
        let replica = self.replica().await?;
        let snapshot = replica.snapshot().map_err(|_| Failure::Invalid)?;
        let book = &snapshot.profile.notebook;
        if book.account.is_none()
            || if snapshot.notes.iter().any(|n| n.id == key) {
                !can_edit_snapshot(&snapshot, key)
            } else {
                Uuid::parse_str(key).is_err()
                    || book
                        .cloud_draft
                        .as_ref()
                        .is_some_and(|draft| draft.uuid != key)
            }
        {
            return Err(Failure::Invalid);
        }
        // Prepare the preview locally. Allocate a cloud file only if the
        // image is still part of the document when the user saves.
        let (bytes, image) = tokio::task::spawn_blocking(move || images::prepare(bytes))
            .await
            .map_err(|_| Failure::Invalid)??;
        // Leaving the single editor flushes all referenced images. Removed
        // previews are useful for undo only until the next document opens.
        self.previews.retain(|_, (owner, _)| owner == key);
        let used: usize = self.previews.values().map(|(_, b)| b.len()).sum();
        if used + bytes.len() > 96 * 1024 * 1024 || self.previews.len() >= 256 {
            return Err(Failure::Invalid);
        }
        let digest = format!("img_{}.jpg", Uuid::new_v4().simple());
        self.previews
            .insert(digest.clone(), (key.to_owned(), bytes));
        Ok((digest, image))
    }

    async fn upload_referenced(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        key: &str,
        body: &str,
    ) -> Result<(), Failure> {
        for digest in referenced_images(body) {
            let Some((owner, bytes)) = self.previews.get(digest) else {
                continue;
            };
            if owner != key || self.pending_images.len() >= 256 {
                return Err(Failure::Invalid);
            }
            let item = images::upload(session, transport, digest.to_owned(), bytes).await?;
            self.pending_images.push_back((key.to_owned(), item));
            self.previews.remove(digest);
        }
        Ok(())
    }

    async fn read_image(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        key: &str,
        digest: &str,
    ) -> Result<Arc<NoteImage>, Failure> {
        let replica = self.replica().await?;
        let snapshot = replica.snapshot().map_err(|_| Failure::Invalid)?;
        let book = &snapshot.profile.notebook;
        let item = if let Some(note) = snapshot.notes.iter().find(|n| n.id == key) {
            if note.folder_id == "2"
                || book.deleted.contains_key(key)
                || !book.remote_ids.contains_key(key)
                || !referenced_images(&note.body).any(|id| id == digest)
            {
                return Err(Failure::Invalid);
            }
            attachments(&note.extra)
                .map_err(|_| Failure::Invalid)?
                .remove(digest)
        } else {
            book.cloud_draft
                .as_ref()
                .filter(|draft| draft.uuid == key)
                .and_then(|draft| draft.images.get(digest))
                .cloned()
        }
        .ok_or(Failure::Invalid)?;
        images::download(session, transport, &item).await
    }

    pub(super) async fn handle(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        command: NotesCommand,
    ) -> NotesState {
        match command {
            NotesCommand::PrepareImage {
                key,
                request,
                bytes,
            } => {
                return match self.prepare_image(&key, bytes).await {
                    Ok((digest, image)) => NotesState::ImagePrepared {
                        key,
                        request,
                        digest,
                        image,
                    },
                    Err(error) => NotesState::ImageError {
                        key,
                        request: Some(request),
                        message: image_failure(error, true),
                    },
                };
            }
            NotesCommand::ReadImage { key, digest } => {
                return match self.read_image(session, transport, &key, &digest).await {
                    Ok(image) => NotesState::ImageRead { key, digest, image },
                    Err(error) => NotesState::ImageError {
                        key,
                        request: None,
                        message: image_failure(error, false),
                    },
                };
            }
            _ => {}
        }
        if matches!(
            command,
            NotesCommand::PullTodos
                | NotesCommand::CreateTodo(_)
                | NotesCommand::UpdateTodo { .. }
                | NotesCommand::DeleteTodo { .. }
        ) && !session.can_access_todos()
        {
            return NotesState::TodoAccessRequired;
        }
        let verify = match &command {
            NotesCommand::Edit {
                key,
                reconcile: false,
                ..
            } => Some(key.clone()),
            _ => None,
        };
        let result = match command {
            NotesCommand::PullDeleted
            | NotesCommand::Restore { .. }
            | NotesCommand::PullTodos
            | NotesCommand::CreateTodo(_)
            | NotesCommand::UpdateTodo { .. }
            | NotesCommand::DeleteTodo { .. } => {
                self.resources.handle(session, transport, command).await
            }
            _ => self
                .sync(session, transport, command)
                .await
                .map(NotesState::Ready),
        };
        match result {
            Ok(state) => state,
            // A rejected tag can race with continued typing. Let the editor stage
            // those edits before pulling, without losing a pending navigation.
            Err(Failure::Invalid | Failure::CloudUnavailable | Failure::Network)
                if verify.as_deref().is_some_and(|key| {
                    self.replica
                        .as_ref()
                        .is_some_and(|r| r.pending_edit(key).is_ok())
                }) =>
            {
                NotesState::Reconcile
            }
            Err(err) => {
                let label = match err {
                    Failure::Denied => "本次会话无权访问云笔记。",
                    Failure::VerificationRequired => "小米云服务要求额外验证。",
                    Failure::Invalid => "笔记内容、版本或服务回执无法核对。请刷新后重试。",
                    _ => "云笔记暂时无法同步，请检查网络连接。",
                };
                if matches!(
                    err,
                    Failure::Denied | Failure::VerificationRequired | Failure::SessionExpired
                ) {
                    NotesState::AccessRequired(label)
                } else {
                    NotesState::Error(label)
                }
            }
        }
    }

    async fn sync(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        command: NotesCommand,
    ) -> Result<NotesPage, Failure> {
        // Stage local writes first so network loss during the privacy check
        // cannot discard a draft. Every remote operation still checks access.
        if !matches!(
            command,
            NotesCommand::Create { .. } | NotesCommand::Edit { .. }
        ) {
            session.verify_privacy(transport).await?;
        }
        self.replica().await?;
        if let NotesCommand::Edit {
            confirmed: true,
            key,
            tag,
            revision,
            title,
            body,
            ..
        } = &command
        {
            // A confirmation is for one already-staged edit, not authority
            // to stage anything else or reuse a previous approval.
            let pending = self
                .replica
                .as_ref()
                .ok_or(Failure::Invalid)?
                .pending_edit(key)
                .map_err(|_| Failure::Invalid)?;
            if !pending.needs_confirmation()
                || pending.base_tag() != tag
                || pending.revision() != *revision
                || pending.title() != title
                || pending.content() != body
            {
                return Err(Failure::Invalid);
            }
        }
        match &command {
            NotesCommand::Create {
                uuid: key, body, ..
            }
            | NotesCommand::Edit { key, body, .. } => {
                self.upload_referenced(session, transport, key, body)
                    .await?
            }
            _ => {}
        }
        let replica = self.replica.as_mut().ok_or(Failure::Invalid)?;
        let mut unavailable = false;
        let mut saved = false;
        let mut created = None;
        let mut folder_ack = None;
        let mut deleted = None;
        match &command {
            NotesCommand::Create {
                uuid,
                title,
                body,
                folder,
            } => {
                let snapshot = replica.snapshot().map_err(|_| Failure::Invalid)?;
                if folder != "0"
                    && (!snapshot.profile.notebook.folders.contains_key(folder) || folder == "2")
                {
                    return Err(Failure::Invalid);
                }
                let mut draft = match snapshot.profile.notebook.cloud_draft {
                    Some(d) if d.uuid == *uuid && d.folder == *folder => d,
                    Some(_) => return Err(Failure::Invalid),
                    None => hc_storage::CloudDraft {
                        uuid: uuid.clone(),
                        folder: folder.clone(),
                        title: title.clone(),
                        body: body.clone(),
                        images: staged_images(&self.pending_images, uuid, body),
                        receipt: None,
                    },
                };
                if draft.receipt.is_none() {
                    // Replay the same logical creation after a lost reply. Edits
                    // made during the write will follow with the returned tag.
                    let entry = wire_create_with_images(
                        uuid,
                        &draft.title,
                        &draft.body,
                        folder,
                        &draft.images,
                    )?;
                    replica
                        .checkpoint_draft(uuid, Some(draft.clone()))
                        .map_err(|_| Failure::Invalid)?;
                    session.verify_privacy(transport).await?;
                    let reply = session
                        .resource(
                            transport,
                            "notes_create",
                            Method::POST,
                            UPDATE,
                            &[("ckey", uuid), ("entry", &entry)],
                        )
                        .await?;
                    super::access::parse::<serde::de::IgnoredAny>(&reply)?;
                    draft.receipt = Some(
                        hc_cloud::notes::delta::created_entry(&reply)
                            .map_err(|_| Failure::Invalid)?,
                    );
                    replica
                        .checkpoint_draft(uuid, Some(draft))
                        .map_err(|_| Failure::Invalid)?;
                } else {
                    session.verify_privacy(transport).await?;
                }
            }
            NotesCommand::Trash { key, tag } => {
                let before = replica.snapshot().map_err(|_| Failure::Invalid)?;
                let book = &before.profile.notebook;
                if book.dirty.contains(key)
                    || !can_edit_snapshot(&before, key)
                    || !before
                        .notes
                        .iter()
                        .any(|n| &n.id == key && &n.sync_tag == tag)
                {
                    return Err(Failure::Invalid);
                }
                let remote = book.remote_ids.get(key).ok_or(Failure::Invalid)?;
                decimal(remote)?;
                decimal(tag)?;
                let path = format!("{FULL}/{remote}/delete");
                let ckey = Uuid::new_v4().to_string();
                let reply = session
                    .resource(
                        transport,
                        "notes_trash",
                        Method::POST,
                        &path,
                        &[("ckey", &ckey), ("tag", tag)],
                    )
                    .await?;
                super::access::parse::<serde::de::IgnoredAny>(&reply)?;
                let ack = hc_cloud::notes::delta::update_tag(&reply, remote)
                    .map_err(|_| Failure::Invalid)?;
                if !hc_cloud::notes::newer_tag(&ack, tag) {
                    return Err(Failure::Invalid);
                }
                deleted = Some(key.clone());
            }
            NotesCommand::Folder { name } => {
                let name = name.trim();
                if name.is_empty()
                    || name.chars().count() > 60
                    || name.chars().any(char::is_control)
                    || replica
                        .snapshot()
                        .map_err(|_| Failure::Invalid)?
                        .profile
                        .notebook
                        .folders
                        .values()
                        .any(|v| v == name)
                {
                    return Err(Failure::Invalid);
                }
                let entry = serde_json::json!({"type":"folder","status":0,"subject":name,"modifyDate":timestamp()?}).to_string();
                let ckey = Uuid::new_v4().to_string();
                let reply = session
                    .resource(
                        transport,
                        "notes_folder",
                        Method::POST,
                        "/mic/note/pc/v3.1/user/folder",
                        &[("ckey", &ckey), ("entry", &entry)],
                    )
                    .await?;
                super::access::parse::<serde::de::IgnoredAny>(&reply)?;
                folder_ack = Some(
                    hc_cloud::notes::delta::created_entry(&reply)
                        .map_err(|_| Failure::Invalid)?
                        .0,
                );
            }
            _ => {}
        }
        let mut rebased = false;
        let mut more_pages = false;
        if let NotesCommand::Edit {
            reconcile,
            confirmed,
            key,
            tag,
            revision,
            title,
            body,
        } = &command
        {
            let snapshot = replica.snapshot().map_err(|_| Failure::Invalid)?;
            let source = snapshot
                .notes
                .iter()
                .find(|n| n.id == *key)
                .ok_or(Failure::Invalid)?;
            let alias = client_uuid(&source.extra);
            let new_images = staged_images(&self.pending_images, key, body)
                .into_values()
                .chain(
                    alias
                        .as_deref()
                        .into_iter()
                        .flat_map(|id| staged_images(&self.pending_images, id, body).into_values()),
                )
                .collect::<Vec<_>>();
            verify_marker_sources(
                body,
                &attachments(&source.extra).map_err(|_| Failure::Invalid)?,
                &new_images,
            )?;
            let pending = match replica.pending_edit(key) {
                Ok(pending) if pending.base_tag() == tag && pending.revision() >= *revision => {
                    if pending.title() == title && pending.content() == body {
                        pending
                    } else {
                        replica
                            .edit_markdown_with_images(
                                key,
                                tag,
                                pending.revision(),
                                title.clone(),
                                body.clone(),
                                &new_images,
                            )
                            .map_err(|_| Failure::Invalid)?
                    }
                }
                _ => replica
                    .edit_markdown_with_images(
                        key,
                        tag,
                        *revision,
                        title.clone(),
                        body.clone(),
                        &new_images,
                    )
                    .map_err(|_| Failure::Invalid)?,
            };
            session.verify_privacy(transport).await?;
            // A previous request may have committed successfully even though
            // its response was lost. Pull first on retry, keeping the local
            // changes in the replica until the remote tag is reconciled.
            if *reconcile || pending.needs_confirmation() {
                let pull = pull_changes(replica, session, transport).await;
                // Pages commit separately. If a later request fails, surface
                // the already-merged version instead of retrying a stale tag.
                if let Err(err) = pull
                    && !matches!(err, Failure::Network | Failure::CloudUnavailable)
                {
                    return Err(err);
                }
                more_pages = pull != Ok(true);
                let after = replica.snapshot().map_err(|_| Failure::Invalid)?;
                let book = &after.profile.notebook;
                if !book.dirty.contains(key) {
                    unavailable = book.conflicts.iter().any(|(copy, parent)| {
                        parent == key && !snapshot.profile.notebook.conflicts.contains_key(copy)
                    });
                    saved = !unavailable
                        && after.notes.iter().any(|n| {
                            n.id == *key
                                && hc_cloud::notes::newer_tag(&n.sync_tag, tag)
                                && !book.deleted.contains_key(key)
                        });
                    if !saved && !unavailable {
                        return Err(Failure::Invalid);
                    }
                } else {
                    // The replica may have combined independent edits. Return
                    // the merged draft before submitting with its new tag.
                    rebased = after
                        .notes
                        .iter()
                        .any(|n| n.id == *key && n.sync_tag != *tag);
                    if !rebased && more_pages {
                        return Err(pull.err().unwrap_or(Failure::CloudUnavailable));
                    }
                }
            }
            if pending.needs_confirmation() && !confirmed {
                // A competing edit remains a single local working draft.
                rebased = true;
            }
            if !saved && !rebased && !unavailable {
                let entry = wire_edit(&pending, *confirmed)?;
                let path = format!("{UPDATE}/{}", pending.remote_id());
                let ckey = Uuid::new_v4().to_string();
                replica.remember_submission(&pending);
                let response = session
                    .resource(
                        transport,
                        "notes_update",
                        Method::POST,
                        &path,
                        &[("ckey", &ckey), ("entry", &entry)],
                    )
                    .await?;
                super::access::parse::<serde::de::IgnoredAny>(&response)?;
                replica
                    .acknowledge(&pending, &response)
                    .map_err(|_| Failure::Invalid)?;
                saved = true;
            }
            self.pending_images
                .retain(|(_, item)| !new_images.iter().any(|sent| sent.digest == item.digest));
        }
        let mut last = saved || rebased || unavailable;
        if !last {
            last = pull_changes(replica, session, transport).await?;
        }
        let snapshot = replica.snapshot().map_err(|_| Failure::Invalid)?;
        let book = &snapshot.profile.notebook;
        if let Some(key) = deleted
            && !book.deleted.contains_key(&key)
            && book.remote_ids.contains_key(&key)
        {
            return Err(Failure::Invalid);
        }
        let mut recovered = None;
        if let Some(draft) = &book.cloud_draft {
            let found = snapshot.notes.iter().find(|n| {
                let matches_id = if let Some((remote, tag)) = &draft.receipt {
                    book.remote_ids.get(&n.id) == Some(remote) && n.sync_tag == *tag
                } else {
                    // A server commit can precede a disconnect before receipt.
                    n.extra
                        .get("extraInfo")
                        .and_then(Value::as_str)
                        .and_then(|v| serde_json::from_str::<Value>(v).ok())
                        .is_some_and(|meta| meta["clientUuid"] == draft.uuid)
                };
                matches_id
                    && !book.deleted.contains_key(&n.id)
                    && n.title == draft.title
                    && n.body == draft.body
                    && n.folder_id == draft.folder
            });
            if let Some(note) = found {
                replica
                    .checkpoint_draft(&draft.uuid, None)
                    .map_err(|_| Failure::Invalid)?;
                created = Some(note.id.clone());
                for (owner, _) in self.previews.values_mut() {
                    if *owner == draft.uuid {
                        owner.clone_from(&note.id);
                    }
                }
                saved = true;
                self.pending_images
                    .retain(|(_, item)| !draft.images.contains_key(&item.digest));
            } else if matches!(command, NotesCommand::Create { .. }) {
                return Err(Failure::Invalid);
            } else {
                let mut row = NoteRow::draft(draft.folder.clone());
                row.key = draft.uuid.clone();
                row.title = draft.title.clone();
                row.body = draft.body.clone();
                row.pending = true;
                recovered = Some(Box::new(row));
            }
        }
        if folder_ack.is_some_and(|id| !book.folders.contains_key(&id)) {
            return Err(Failure::Invalid);
        }
        let entries = snapshot
            .notes
            .iter()
            .filter(|note| {
                book.remote_ids.contains_key(&note.id) && !book.conflicts.contains_key(&note.id)
            })
            .map(|note| NoteRow {
                key: note.id.clone(),
                folder: note.folder_id.clone(),
                deleted: book.deleted.contains_key(&note.id),
                modified_ms: note
                    .extra
                    .get("modifyDate")
                    .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                    .filter(|t| *t > 0),
                tag: note.sync_tag.clone(),
                revision: book.revisions.get(&note.id).copied().unwrap_or(0),
                title: note.title.clone(),
                body: note.body.clone(),
                writable: can_edit_snapshot(&snapshot, &note.id),
                needs_confirmation: book.review.contains(&note.id),
                pending: book.dirty.contains(&note.id),
            })
            .collect::<Vec<_>>();
        println!(
            "micloud stage=notes_view count={} complete={last}",
            entries.len()
        );
        Ok(NotesPage {
            unavailable,
            recovered,
            folders: book.folders.clone(),
            created,
            entries,
            has_more: !last || more_pages,
            saved,
        })
    }
}

fn decimal(s: &str) -> Result<Box<RawValue>, Failure> {
    if s.is_empty()
        || s.len() > 80
        || !s.bytes().all(|v| v.is_ascii_digit())
        || (s.len() > 1 && s.starts_with('0'))
    {
        return Err(Failure::Invalid);
    }
    RawValue::from_string(s.to_owned()).map_err(|_| Failure::Invalid)
}

fn timestamp() -> Result<u64, Failure> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Failure::Invalid)?
        .as_millis()
        .try_into()
        .map_err(|_| Failure::Invalid)
}

fn image_failure(error: Failure, upload: bool) -> &'static str {
    match error {
        Failure::Denied | Failure::SessionExpired => "当前小米云会话无权访问笔记图片",
        Failure::VerificationRequired => "笔记图片需要通过小米云验证",
        Failure::Invalid if upload => "无法处理这张图片，请检查格式和大小",
        _ if upload => "图片处理失败，请重试",
        _ => "无法读取笔记图片",
    }
}

fn client_uuid(fields: &serde_json::Map<String, Value>) -> Option<String> {
    let json: Value = serde_json::from_str(fields.get("extraInfo")?.as_str()?).ok()?;
    let uuid = json.get("clientUuid")?.as_str()?;
    Uuid::parse_str(uuid).ok()?;
    Some(uuid.to_owned())
}

fn staged_images(
    pending: &VecDeque<(String, Attachment)>,
    key: &str,
    body: &str,
) -> BTreeMap<String, Attachment> {
    referenced_images(body)
        .filter_map(|digest| {
            let (_, item) = pending
                .iter()
                .find(|(owner, item)| owner == key && item.digest == digest)?;
            Some((digest.to_owned(), item.clone()))
        })
        .collect()
}

fn verify_marker_sources(
    body: &str,
    existing: &BTreeMap<String, Attachment>,
    pending: &[Attachment],
) -> Result<(), Failure> {
    if referenced_images(body)
        .any(|id| !existing.contains_key(id) && !pending.iter().any(|a| a.digest == id))
    {
        Err(Failure::Invalid)
    } else {
        Ok(())
    }
}

#[cfg(test)]
fn wire_create(uuid: &str, title: &str, body: &str, folder: &str) -> Result<String, Failure> {
    wire_create_with_images(uuid, title, body, folder, &BTreeMap::new())
}

fn wire_create_with_images(
    uuid: &str,
    title: &str,
    body: &str,
    folder: &str,
    images: &BTreeMap<String, Attachment>,
) -> Result<String, Failure> {
    if Uuid::parse_str(uuid).is_err()
        || (title.trim().is_empty() && body.trim().is_empty())
        || title.len() > 4096
        || body.len() > 1024 * 1024
        || folder == "2"
        || decimal(folder).is_err()
    {
        return Err(Failure::Invalid);
    }
    let now = timestamp()?;
    verify_marker_sources(body, images, &[])?;
    let extra = serde_json::json!({"title":title,"clientUuid":uuid}).to_string();
    let mut entry = serde_json::json!({"type":"mdNote","subject":title,"content":body,
        "snippet":body.chars().take(200).collect::<String>(),"createDate":now,"modifyDate":now,
        "setting":{"stickyTime":0},"extraInfo":extra,"alertDate":0,"relationType":"","colorId":0});
    entry["folderId"] =
        serde_json::Value::from(folder.parse::<u64>().map_err(|_| Failure::Invalid)?);
    set_attachments(entry.as_object_mut().ok_or(Failure::Invalid)?, images)
        .map_err(|_| Failure::Invalid)?;
    Ok(entry.to_string())
}

async fn pull_changes(
    replica: &mut Replica,
    session: &SessionClient,
    transport: &Transport,
) -> Result<bool, Failure> {
    let mut last = false;
    for _ in 0..12 {
        if last {
            break;
        }
        let pull = replica.pull().map_err(|_| Failure::Invalid)?;
        let mut parameters = vec![("limit", "50"), ("syncTag", pull.sync_tag())];
        if !pull.sync_extra_info().is_empty() {
            parameters.push(("syncExtraInfo", pull.sync_extra_info()));
        }
        let response = session
            .resource(transport, "notes", Method::GET, FULL, &parameters)
            .await?;
        super::access::parse::<serde::de::IgnoredAny>(&response)?;
        last = replica.apply_response(&pull, &response).map_err(|err| {
            if err.downcast_ref::<hc_cloud::notes::delta::SyncError>()
                == Some(&hc_cloud::notes::delta::SyncError::Protected)
            {
                Failure::VerificationRequired
            } else {
                Failure::Invalid
            }
        })?;
    }
    Ok(last)
}

fn wire_edit(edit: &PendingEdit, confirmed: bool) -> Result<String, Failure> {
    if edit.needs_confirmation() != confirmed {
        return Err(Failure::Invalid);
    }
    let stamp = timestamp()?;
    let mut source = serde_json::Map::new();
    for key in [
        "setting",
        "alertDate",
        "relationType",
        "colorId",
        "createDate",
        "extraInfo",
    ] {
        if let Some(value) = edit.source_fields().get(key) {
            source.insert(key.into(), value.clone());
        }
    }
    let subject = edit.title();
    let content = edit.content();
    let snippet = content.chars().take(200).collect::<String>();
    let id = decimal(edit.remote_id())?;
    let tag = decimal(edit.base_tag())?;
    let folder = decimal(edit.folder_id())?;
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Edit<'a> {
        #[serde(rename = "type")]
        kind: &'static str,
        status: u8,
        subject: &'a str,
        content: &'a str,
        snippet: String,
        modify_date: u64,
        id: Box<RawValue>,
        tag: Box<RawValue>,
        folder_id: Box<RawValue>,
        #[serde(flatten)]
        source: serde_json::Map<String, Value>,
    }
    serde_json::to_string(&Edit {
        kind: "mdNote",
        status: 0,
        subject,
        content,
        snippet,
        modify_date: stamp,
        id,
        tag,
        folder_id: folder,
        source,
    })
    .map_err(|_| Failure::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn image_preview_is_local_until_the_save_references_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut reader = Reader::new(dir.path().to_owned(), Uuid::new_v4());
        reader
            .replica()
            .await
            .unwrap()
            .apply(None, "1".into(), vec![])
            .unwrap();
        let key = Uuid::new_v4().to_string();
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(12, 8)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let (digest, preview) = reader.prepare_image(&key, png.into_inner()).await.unwrap();
        assert_eq!((preview.width, preview.height), (12, 8));
        assert_eq!(reader.previews[&digest].0, key);
        assert!(reader.pending_images.is_empty());
        let snapshot = reader.replica().await.unwrap().snapshot().unwrap();
        assert!(snapshot.notes.is_empty() && snapshot.profile.notebook.cloud_draft.is_none());
    }

    #[test]
    fn a_competing_cloud_write_requires_explicit_approval_on_the_latest_tag() {
        let dir = tempfile::tempdir().unwrap();
        let mut replica = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
        let ingest = |replica: &mut Replica, tag: u64, text: &str| {
            let pull = replica.pull().unwrap();
            let data = serde_json::json!({"code":0, "data":{"syncTag":tag, "lastPage":true,
                "entries":[{"id":12,"type":"mdNote","tag":tag,"status":"normal","content":text}]
            }});
            replica
                .apply_response(&pull, &serde_json::to_vec(&data).unwrap())
                .unwrap();
        };
        ingest(&mut replica, 1, "原文");
        let id = replica.snapshot().unwrap().notes[0].id.clone();
        let first = replica
            .edit_markdown(&id, "1", 0, "".into(), "电脑".into())
            .unwrap();
        assert!(wire_edit(&first, true).is_err());
        ingest(&mut replica, 2, "手机");
        let pending = replica.pending_edit(&id).unwrap();
        assert!(wire_edit(&pending, false).is_err());
        let approved: Value = serde_json::from_str(&wire_edit(&pending, true).unwrap()).unwrap();
        assert_eq!(approved["tag"], 2);
        assert_eq!(approved["content"], "电脑");
    }

    #[test]
    fn new_notes_keep_title_folder_and_client_identity() {
        let key = Uuid::new_v4().to_string();
        let body = "云".repeat(240);
        let raw = wire_create(&key, "标题", &body, "9007199254740993").unwrap();
        let entry: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(entry["type"], "mdNote");
        assert_eq!(entry["folderId"], 9007199254740993_u64);
        assert_eq!(entry["subject"], "标题");
        assert_eq!(entry["content"], body);
        assert_eq!(entry["snippet"], "云".repeat(200));
        assert_eq!(entry["modifyDate"], entry["createDate"]);
        assert!(entry["createDate"].as_u64().unwrap() > 0);
        let extra: Value = serde_json::from_str(entry["extraInfo"].as_str().unwrap()).unwrap();
        assert_eq!(extra["title"], "标题");
        assert_eq!(extra["clientUuid"], key);
        assert!(wire_create(&key, "", " ", "0").is_err());
        assert!(wire_create(&key, "图文", "", "2").is_err());
        assert!(wire_create("bad", "正文", "", "0").is_err());
    }
}

#[cfg(all(windows, test))]
mod live;
