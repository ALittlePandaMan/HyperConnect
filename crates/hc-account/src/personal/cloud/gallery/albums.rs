use super::{SessionClient, Transport, original::Error};
use crate::oidc::Failure;
use crate::personal::cloud::access::parse;
use hc_cloud::gallery::catalog::Photo;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{json, value::RawValue};

const CREATE_PATH: &str = "/mic/gallery/pc/v3/user/full/album";

fn decimal(value: &str) -> Result<&str, Error> {
    if value.is_empty()
        || value.len() > 32
        || value.starts_with('0')
        || !value.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(Error::Metadata);
    }
    Ok(value)
}

fn response_id(value: &RawValue) -> Result<&str, Error> {
    let raw = value.get();
    decimal(
        raw.strip_prefix('"')
            .and_then(|number| number.strip_suffix('"'))
            .unwrap_or(raw),
    )
}

#[derive(Deserialize)]
struct AlbumReceipt {
    content: Content,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    id: Box<RawValue>,
    #[serde(rename = "type")]
    kind: Option<String>,
    group_id: Option<Box<RawValue>>,
}

pub(super) async fn create(
    scope: &SessionClient,
    transport: &Transport,
    name: &str,
) -> Result<String, Error> {
    let name = name.trim();
    if name.is_empty() || name.encode_utf16().count() > 20 || name.chars().any(char::is_control) {
        return Err(Error::Metadata);
    }
    scope.verify_privacy(transport).await?;
    let data = json!({"content": {"fileName": name, "type": "group"}}).to_string();
    let bytes = scope
        .resource(
            transport,
            "gallery_create_album",
            Method::POST,
            CREATE_PATH,
            &[("data", &data)],
        )
        .await?;
    created_id(&bytes)
}

fn created_id(bytes: &[u8]) -> Result<String, Error> {
    let AlbumReceipt { content } = parse(bytes)?;
    if content.kind.as_deref().is_some_and(|kind| kind != "group") {
        return Err(Error::Metadata);
    }
    response_id(&content.id).map(str::to_owned)
}

pub(super) async fn add(
    scope: &SessionClient,
    transport: &Transport,
    photo: &Photo,
    album: &str,
) -> Result<String, Error> {
    let id = decimal(photo.id())?;
    let tag = decimal(photo.tag().ok_or(Error::Metadata)?)?;
    let album = decimal(album)?;
    scope.verify_privacy(transport).await?;
    // The copy endpoint keeps the source photo in its current album.
    let path = format!("/mic/gallery/pc/v3/user/full/image/{id}/copy");
    let bytes = scope
        .resource(
            transport,
            "gallery_copy_to_album",
            Method::POST,
            &path,
            &[("id", id), ("toAlbumId", album), ("tag", tag)],
        )
        .await?;
    copied_id(&bytes, id, album)
}

fn copied_id(bytes: &[u8], original_id: &str, album: &str) -> Result<String, Error> {
    let AlbumReceipt { content } = parse(bytes)?;
    let id = response_id(&content.id)?;
    if id == original_id
        || content
            .kind
            .as_deref()
            .is_some_and(|kind| kind != "image" && kind != "video")
        || response_id(content.group_id.as_deref().ok_or(Error::Metadata)?)? != album
    {
        return Err(Error::Service(Failure::CloudUnavailable));
    }
    Ok(id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_preserves_ids_above_machine_precision() {
        let reply = br#"{"code":0,"data":{"content":{"id":90071992547409933,"type":"group"}}}"#;
        assert_eq!(created_id(reply).unwrap(), "90071992547409933");
        assert!(created_id(br#"{"code":0,"data":{"content":{"id":33,"type":"image"}}}"#).is_err());
    }

    #[test]
    fn copy_requires_a_distinct_record_in_the_selected_album() {
        let reply = br#"{"code":0,"data":{"content":{"id":90,"type":"image","groupId":"42"}}}"#;
        assert_eq!(copied_id(reply, "83", "42").unwrap(), "90");
        assert!(copied_id(reply, "90", "42").is_err());
        assert!(copied_id(reply, "83", "43").is_err());
        assert!(copied_id(br#"{"code":0,"data":{"content":{"id":90}}}"#, "83", "42").is_err());
    }
}
