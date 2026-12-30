use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const IMAGE_PREFIX: &str = "https://com.miui.notes/image/";

pub fn valid_digest(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && !matches!(value, "." | "..")
}

pub fn referenced_images(body: &str) -> impl Iterator<Item = &str> {
    const MARKER: &str = "](https://com.miui.notes/image/";
    let mut consumed = 0;
    body.match_indices(MARKER).filter_map(move |(prefix, _)| {
        if prefix < consumed {
            return None;
        }
        let line = body[consumed..prefix].rsplit('\n').next()?;
        let start = prefix - line.len() + line.rfind("![")?;
        if body[start + 2..prefix].contains(['[', ']'])
            || (start > 0 && body.as_bytes()[start - 1] == b'\\')
        {
            return None;
        }
        let path = prefix + MARKER.len();
        let end = path + body[path..].find([')', '\n'])?;
        if body.as_bytes()[end] != b')' {
            return None;
        }
        let (digest, query) = body[path..end]
            .split_once('?')
            .unwrap_or((&body[path..end], ""));
        if !valid_digest(digest) || !matches!(query, "" | "size=full" | "size=small") {
            return None;
        }
        consumed = end + 1;
        Some(digest)
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub digest: String,
    pub file_id: String,
    #[serde(default)]
    pub mime_type: String,
    #[serde(default)]
    pub file_size: u64,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

impl Attachment {
    pub fn image(&self) -> bool {
        self.mime_type.starts_with("image/")
            || self.mime_type.is_empty()
                && self.digest.rsplit_once('.').is_some_and(|(_, ext)| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp"
                    )
                })
    }

    pub fn valid(&self) -> bool {
        valid_digest(&self.digest)
            && (1..=256).contains(&self.file_id.len())
            && self
                .file_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid note attachment metadata")]
pub struct InvalidAttachment;

pub fn attachments(
    fields: &Map<String, Value>,
) -> Result<BTreeMap<String, Attachment>, InvalidAttachment> {
    let metadata = match fields.get("extraInfo") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => {
            Some(serde_json::from_str::<Map<String, Value>>(s).map_err(|_| InvalidAttachment)?)
        }
        Some(_) => return Err(InvalidAttachment),
    };
    let mut images = BTreeMap::new();
    for value in [
        fields.get("setting").and_then(|v| v.get("data")),
        fields.get("attachments"),
        metadata.as_ref().and_then(|map| map.get("attachments")),
    ]
    .into_iter()
    .flatten()
    {
        let rows = value.as_array().ok_or(InvalidAttachment)?;
        if rows.len() > 512 {
            return Err(InvalidAttachment);
        }
        for row in rows {
            let entry: Attachment =
                serde_json::from_value(row.clone()).map_err(|_| InvalidAttachment)?;
            if !entry.valid() {
                return Err(InvalidAttachment);
            }
            if let Some(current) = images.get(&entry.digest) {
                let current: &Attachment = current;
                if current.file_id != entry.file_id {
                    return Err(InvalidAttachment);
                }
            } else {
                images.insert(entry.digest.clone(), entry);
            }
        }
    }
    Ok(images)
}

pub fn set_attachments(
    fields: &mut Map<String, Value>,
    attachments: &BTreeMap<String, Attachment>,
) -> Result<(), InvalidAttachment> {
    if attachments.is_empty() {
        return Ok(());
    }
    let setting = fields.entry("setting").or_insert(Value::Null);
    if setting.is_null() {
        *setting = Value::Object(Map::new());
    }
    let setting = setting.as_object_mut().ok_or(InvalidAttachment)?;
    let total = attachments
        .values()
        .try_fold(0u64, |sum, a| sum.checked_add(a.file_size))
        .ok_or(InvalidAttachment)?;
    let rows = attachments
        .values()
        .map(serde_json::to_value)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| InvalidAttachment)?;
    setting.insert("totalSize".into(), total.into());
    setting.insert("data".into(), rows.into());
    Ok(())
}
