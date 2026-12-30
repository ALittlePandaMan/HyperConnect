//! Decode already-authorized cloud note results. Never log the source JSON.
//! Private and protected notes are not represented as ordinary Markdown.
use super::{NoteEntry, NoteKind, is_positive_decimal_id};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use thiserror::Error;

const PRIVATE_FOLDER: &str = "2";
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum SyncError {
    #[error("invalid cloud note data")]
    Invalid,
    #[error("cloud notes request failed ({0})")]
    Service(i32),
    #[error("note access must be verified again")]
    Protected,
    #[error("note changed on the server")]
    Conflict,
}

pub enum Delta {
    Put(NoteEntry),
    Deleted {
        id: String,
        tag: String,
        stamp: String,
    },
    Removed {
        id: String,
        tag: String,
    },
    Folder {
        id: String,
        tag: String,
        name: Option<String>,
    },
}

pub struct Page {
    pub tag: String,
    pub extra: String,
    pub last: bool,
    pub changes: Vec<Delta>,
}

fn parse<'a, T: Deserialize<'a>>(data: &'a str) -> Result<T, SyncError> {
    serde_json::from_str(data).map_err(|_| SyncError::Invalid)
}

// Read bare numeric JSON directly from the source to preserve large IDs.
fn decimal(field: &RawValue, zero: bool) -> Result<String, SyncError> {
    let txt = field.get();
    if txt.len() > 82 {
        return Err(SyncError::Invalid);
    }
    let s = if txt.starts_with('"') {
        parse::<String>(txt)?
    } else {
        txt.to_owned()
    };
    if s.len() > 80 || !(is_positive_decimal_id(&s) || zero && s == "0") {
        return Err(SyncError::Invalid);
    }
    Ok(s)
}

#[derive(Deserialize)]
struct Envelope<'a> {
    code: i32,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
}
fn payload(data: &[u8]) -> Result<&str, SyncError> {
    if data.len() > MAX_PAGE_BYTES {
        return Err(SyncError::Invalid);
    }
    let envelope: Envelope<'_> = serde_json::from_slice(data).map_err(|_| SyncError::Invalid)?;
    match envelope.code {
        0 => Ok(envelope.data.ok_or(SyncError::Invalid)?.get()),
        11009 => Err(SyncError::Protected),
        code => Err(SyncError::Service(code)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Batch<'a> {
    sync_tag: &'a RawValue,
    sync_extra_info: Option<String>,
    last_page: bool,
    #[serde(borrow)]
    entries: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    id: &'a RawValue,
    tag: &'a RawValue,
    #[serde(rename = "type")]
    kind: NoteKind,
    status: String,
    #[serde(borrow)]
    folder_id: Option<&'a RawValue>,
    #[serde(borrow)]
    delete_time: Option<&'a RawValue>,
    #[serde(borrow)]
    modify_date: Option<&'a RawValue>,
    #[serde(borrow)]
    encrypt_info: Option<&'a RawValue>,
    subject: Option<String>,
    content: Option<String>,
    extra_info: Option<String>,
}

fn decode_entry(raw: &RawValue) -> Result<Delta, SyncError> {
    let row: Entry<'_> = parse(raw.get())?;
    let id = decimal(row.id, false)?;
    let tag = decimal(row.tag, false)?;
    if !matches!(row.status.as_str(), "normal" | "purged" | "deleted") {
        return Err(SyncError::Invalid);
    }
    if row.kind == NoteKind::Folder {
        let visible = id != PRIVATE_FOLDER && row.status == "normal" && row.encrypt_info.is_none();
        return Ok(Delta::Folder {
            id,
            tag,
            name: if visible {
                Some(row.subject.ok_or(SyncError::Invalid)?)
            } else {
                None
            },
        });
    }
    let folder_id = row
        .folder_id
        .map(|f| decimal(f, true))
        .transpose()?
        .unwrap_or_else(|| "0".into());
    if folder_id == PRIVATE_FOLDER || row.status == "purged" {
        return Ok(Delta::Removed { id, tag });
    }
    if row.encrypt_info.is_some() {
        return Err(SyncError::Protected);
    }
    if row.status == "deleted" {
        let stamp = row
            .delete_time
            .or(row.modify_date)
            .map(|f| decimal(f, true))
            .transpose()?
            .unwrap_or_default();
        return Ok(Delta::Deleted { id, tag, stamp });
    }
    let note = decode_note(raw, row, id, tag, folder_id, false)?;
    Ok(Delta::Put(note))
}

fn decode_note(
    raw: &RawValue,
    row: Entry<'_>,
    id: String,
    tag: String,
    folder_id: String,
    allow_missing_body: bool,
) -> Result<NoteEntry, SyncError> {
    let title = row
        .extra_info
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| {
            v.get("title")?
                .as_str()
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        })
        .or(row.subject)
        .unwrap_or_default();
    let mut extra: serde_json::Map<String, Value> = parse(raw.get())?;
    for name in [
        "type",
        "subject",
        "content",
        "id",
        "tag",
        "folderId",
        "status",
        "deleteTime",
        "encryptInfo",
    ] {
        extra.remove(name);
    }
    // Flattened storage fields must never shadow normalized fields.
    if ["body", "title", "kind", "sync_tag", "folder_id"]
        .iter()
        .any(|k| extra.contains_key(*k))
    {
        return Err(SyncError::Invalid);
    }
    Ok(NoteEntry {
        id,
        sync_tag: tag,
        folder_id,
        kind: row.kind,
        title,
        body: match row.content {
            Some(body) => body,
            None if allow_missing_body => String::new(),
            None => return Err(SyncError::Invalid),
        },
        extra,
    })
}

pub struct DeletedPage {
    pub next: Option<String>,
    pub notes: Vec<(NoteEntry, Option<i64>)>,
}

impl DeletedPage {
    pub fn decode(data: &[u8]) -> Result<Self, SyncError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct DeletedBatch<'a> {
            #[serde(borrow)]
            sync_tag: Option<&'a RawValue>,
            last_page: bool,
            #[serde(borrow)]
            entries: Vec<&'a RawValue>,
        }
        let batch: DeletedBatch<'_> = parse(payload(data)?)?;
        if batch.entries.len() > MAX_ENTRIES {
            return Err(SyncError::Invalid);
        }
        let next = if batch.last_page {
            None
        } else {
            Some(decimal(batch.sync_tag.ok_or(SyncError::Invalid)?, true)?)
        };
        let mut notes = Vec::new();
        for raw in batch.entries {
            let row: Entry<'_> = parse(raw.get())?;
            let folder = row
                .folder_id
                .map(|field| decimal(field, true))
                .transpose()?
                .unwrap_or_else(|| "0".into());
            if folder == PRIVATE_FOLDER
                || row.encrypt_info.is_some()
                || row.kind == NoteKind::Folder
                || row.status == "purged"
            {
                continue;
            }
            if !matches!(row.status.as_str(), "normal" | "deleted") {
                return Err(SyncError::Invalid);
            }
            let id = decimal(row.id, false)?;
            let tag = decimal(row.tag, false)?;
            let deleted_at = row
                .delete_time
                .or(row.modify_date)
                .map(|field| decimal(field, true))
                .transpose()?
                .and_then(|stamp| stamp.parse().ok());
            notes.push((decode_note(raw, row, id, tag, folder, true)?, deleted_at));
        }
        Ok(Self { next, notes })
    }
}

impl Page {
    pub fn decode(data: &[u8]) -> Result<Self, SyncError> {
        let raw: Batch<'_> = parse(payload(data)?)?;
        let extra = raw.sync_extra_info.unwrap_or_default();
        if extra.len() > 4096 || raw.entries.len() > MAX_ENTRIES {
            return Err(SyncError::Invalid);
        }
        let tag = decimal(raw.sync_tag, true)?;
        let changes = raw
            .entries
            .into_iter()
            .map(decode_entry)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            tag,
            extra,
            last: raw.last_page,
            changes,
        })
    }
}

/// A new note/folder is only acknowledged with a server-assigned id and tag.
pub fn created_entry(data: &[u8]) -> Result<(String, String), SyncError> {
    #[derive(Deserialize)]
    struct Created<'a> {
        #[serde(borrow)]
        entry: Option<Entry<'a>>,
        conflict: Option<bool>,
        #[serde(borrow, rename = "conflictEntry")]
        conflict_entry: Option<&'a RawValue>,
    }
    #[derive(Deserialize)]
    struct Entry<'a> {
        #[serde(borrow)]
        id: &'a RawValue,
        #[serde(borrow)]
        tag: &'a RawValue,
    }
    let reply: Created<'_> = parse(payload(data)?)?;
    if reply.conflict == Some(true) || reply.conflict_entry.is_some() {
        return Err(SyncError::Conflict);
    }
    let entry = reply.entry.ok_or(SyncError::Invalid)?;
    Ok((decimal(entry.id, false)?, decimal(entry.tag, false)?))
}

/// Only an explicit success carrying a new version can clear a pending edit.
pub fn update_tag(data: &[u8], expected_id: &str) -> Result<String, SyncError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Ack<'a> {
        #[serde(borrow)]
        id: Option<&'a RawValue>,
        #[serde(borrow)]
        tag: Option<&'a RawValue>,
        conflict: Option<bool>,
        #[serde(borrow)]
        conflict_entry: Option<&'a RawValue>,
    }
    let ack: Ack<'_> = parse(payload(data)?)?;
    if ack.conflict == Some(true) || ack.conflict_entry.is_some() {
        return Err(SyncError::Conflict);
    }
    if let Some(id) = ack.id
        && decimal(id, false)? != expected_id
    {
        return Err(SyncError::Invalid);
    }
    decimal(ack.tag.ok_or(SyncError::Invalid)?, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleted_page_preserves_cursor_and_excludes_private_or_purged_notes() {
        let page = DeletedPage::decode(
            br#"{"code":0,"data":{"lastPage":false,"syncTag":9007199254740993,"entries":[
                {"id":8,"tag":7,"status":"deleted","type":"mdNote","deleteTime":"123","subject":"test"},
                {"id":9,"tag":8,"status":"deleted","type":"mdNote","folderId":2,"content":"private"},
                {"id":10,"tag":9,"status":"purged","type":"mdNote"}
            ]}}"#,
        )
        .unwrap();
        assert_eq!(page.next.as_deref(), Some("9007199254740993"));
        assert_eq!(page.notes.len(), 1);
        assert_eq!(page.notes[0].0.id, "8");
        assert_eq!(page.notes[0].1, Some(123));
        assert!(page.notes[0].0.body.is_empty());
    }

    #[test]
    fn creation_requires_a_nonconflicting_server_id_and_tag() {
        let reply = br#"{"code":0,"data":{"entry":{"id":90071992547409932145,"tag":"399"}}}"#;
        assert_eq!(
            created_entry(reply).unwrap(),
            ("90071992547409932145".into(), "399".into())
        );
        for invalid in [
            r#"{"code":0,"data":{"entry":{"id":1}}}"#,
            r#"{"code":0,"data":{"entry":{"tag":1}}}"#,
            r#"{"code":0,"data":{"entry":{"id":0,"tag":1}}}"#,
            r#"{"code":0,"data":{"entry":{"id":5,"tag":0}}}"#,
            r#"{"code":401,"data":{"entry":{"id":1,"tag":1}}}"#,
        ] {
            assert!(created_entry(invalid.as_bytes()).is_err());
        }
        assert_eq!(
            created_entry(br#"{"code":0,"data":{"conflict":true}}"#),
            Err(SyncError::Conflict)
        );
        assert_eq!(
            created_entry(br#"{"code":0,"data":{"entry":{"id":1,"tag":1},"conflictEntry":{}}}"#),
            Err(SyncError::Conflict)
        );
    }
}
