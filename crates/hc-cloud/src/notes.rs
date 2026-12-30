//! Cloud Notes lossless data model: preserves raw string IDs/cursors (`syncId`
//! exceeding JS safe integer), unknown JSON fields, non-destructive conflict copies, and
//! strictly refuses lossy downgrade overwrites of legacy/hand/mindMap/unknown notes.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

pub mod delta;
pub mod images;

/// Compare canonical decimal tags without truncating through a machine integer.
pub fn newer_tag(candidate: &str, previous: &str) -> bool {
    is_positive_decimal_id(candidate)
        && is_positive_decimal_id(previous)
        && (candidate.len(), candidate) > (previous.len(), previous)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum NoteKind {
    MdNote,
    Note,
    MindMap,
    HandNote,
    Folder,
    Unknown(String),
}

impl From<String> for NoteKind {
    fn from(raw: String) -> Self {
        Self::from_wire(&raw)
    }
}
impl From<NoteKind> for String {
    fn from(kind: NoteKind) -> Self {
        match kind {
            NoteKind::MdNote => "mdNote".into(),
            NoteKind::Note => "note".into(),
            NoteKind::HandNote => "handNote".into(),
            NoteKind::MindMap => "mindMap".into(),
            NoteKind::Folder => "folder".into(),
            NoteKind::Unknown(s) => s,
        }
    }
}
impl NoteKind {
    pub fn from_wire(s: &str) -> Self {
        match s {
            "mdNote" => Self::MdNote,
            "note" => Self::Note,
            "mindMap" => Self::MindMap,
            "handNote" => Self::HandNote,
            "folder" => Self::Folder,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn is_writable_markdown(&self) -> bool {
        matches!(self, Self::MdNote)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NoteError {
    #[error("note id/syncTag must be a positive decimal string")]
    InvalidDecimalId,
    #[error("read-only note type {0:?} cannot be overwritten as Markdown")]
    ReadOnlyType(NoteKind),
    #[error("conflict detected between local version {local_tag} and remote version {remote_tag}")]
    ConflictPreserved {
        local_tag: String,
        remote_tag: String,
    },
}

pub fn is_positive_decimal_id(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteEntry {
    /// Kept as raw string (never truncated to f64 / i64).
    pub id: String,
    pub sync_tag: String,
    pub folder_id: String,
    pub kind: NoteKind,
    pub title: String,
    pub body: String,
    /// Unknown wire fields retained losslessly for round-trip safety.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl NoteEntry {
    pub fn validate_ids(&self) -> Result<(), NoteError> {
        if !is_positive_decimal_id(&self.id) || !is_positive_decimal_id(&self.sync_tag) {
            return Err(NoteError::InvalidDecimalId);
        }
        Ok(())
    }

    pub fn apply_markdown_edit(
        &mut self,
        new_title: String,
        new_body: String,
    ) -> Result<(), NoteError> {
        if !self.kind.is_writable_markdown() {
            return Err(NoteError::ReadOnlyType(self.kind.clone()));
        }
        self.title = new_title;
        self.body = new_body;
        Ok(())
    }

    /// Merge remote update without silently overwriting local edits.
    pub fn resolve_conflict_copy(&self, remote: &NoteEntry) -> Option<NoteEntry> {
        if self.sync_tag != remote.sync_tag
            && (self.body != remote.body
                || self.title != remote.title
                || self.folder_id != remote.folder_id
                || self.kind != remote.kind)
        {
            let mut copy = self.clone();
            copy.id = uuid::Uuid::new_v4().as_u128().to_string();
            copy.title = format!("{} (冲突副本)", self.title);
            return Some(copy);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_huge_decimal_id_unknown_fields_and_blocks_legacy_overwrite() {
        let json = r#"{
            "id": "99999999999999999999999991",
            "sync_tag": "12345678901234567890",
            "folder_id": "0",
            "kind": "note",
            "title": "旧版笔记",
            "body": "<xml/>",
            "futureServerField": {"nested": true}
        }"#;
        let mut entry: NoteEntry = serde_json::from_str(json).unwrap();
        entry.validate_ids().unwrap();
        assert!(matches!(
            entry.apply_markdown_edit("new".into(), "md".into()),
            Err(NoteError::ReadOnlyType(NoteKind::Note))
        ));
        let re_json = serde_json::to_string(&entry).unwrap();
        assert!(re_json.contains("99999999999999999999999991"));
        assert!(re_json.contains("futureServerField"));
    }

    #[test]
    fn creates_conflict_copy_on_divergent_sync_tags() {
        let local = NoteEntry {
            id: "100".into(),
            sync_tag: "1".into(),
            folder_id: "0".into(),
            kind: NoteKind::MdNote,
            title: "t".into(),
            body: "local".into(),
            extra: Map::new(),
        };
        let mut remote = local.clone();
        remote.sync_tag = "2".into();
        remote.body = "remote".into();
        let copy = local.resolve_conflict_copy(&remote).unwrap();
        assert!(copy.title.contains("冲突副本"));
        copy.validate_ids().unwrap();
        assert_ne!(copy.id, local.id);
    }
    #[test]
    fn unknown_type_preserved() {
        let wire = r#""newFutureType""#;
        let kind: NoteKind = serde_json::from_str(wire).unwrap();
        assert!(!kind.is_writable_markdown());
        assert_eq!(serde_json::to_string(&kind).unwrap(), wire);
    }
}
