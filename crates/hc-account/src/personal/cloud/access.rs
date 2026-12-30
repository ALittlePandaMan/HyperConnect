//! Read-only checks for the signed-in user's own cloud service. No device
//! registration, consent updates, protection changes or media writes.
use super::*;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use aes::{Aes128, Aes256};
use hc_cloud::gallery::catalog::PageRequest;
use reqwest::Method;

const MAX_REPLY: usize = 2 * 1024 * 1024;
pub(super) const REGION_HOST: &str = "g.interconnectapi.micloud.xiaomi.net";
pub(super) const TODO_HOST: &str = "noteapi.micloud.xiaomi.net";
pub(super) const TODO_PATH: &str = "/mic/todo/pc/v1/user/records";
pub(super) const NOTE_FILE_HOST: &str = "fileapi.micloud.xiaomi.net";
pub(super) const NOTE_FILE_DOWNLOAD: &str = "/mic/file/v3/user/request_download";
pub(super) const NOTE_FILE_UPLOAD: &str = "/mic/file/v3/user/request_upload";
pub(super) const NOTE_FILE_COMMIT: &str = "/mic/file/v3/user/commit";

pub(super) fn is_note_file_path(path: &str) -> bool {
    matches!(
        path,
        NOTE_FILE_DOWNLOAD | NOTE_FILE_UPLOAD | NOTE_FILE_COMMIT
    )
}

pub(super) fn is_todo_path(path: &str) -> bool {
    path == TODO_PATH
        || path.strip_prefix(TODO_PATH).is_some_and(|rest| {
            let Some((id, operation)) =
                rest.strip_prefix('/').and_then(|rest| rest.split_once('/'))
            else {
                return false;
            };
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                && matches!(operation, "update" | "delete")
        })
}
// The service's legacy transport envelope uses a fixed protocol IV. The
// session key is per-login. This is unrelated to protected photo content.
const IV: &[u8; 16] = b"0102030405060708";

#[derive(Clone, Copy)]
enum Query {
    Region,
    Privacy,
    Gallery,
}

impl Query {
    fn url(self) -> Url {
        let url = match self {
            Self::Region => {
                "https://g.interconnectapi.micloud.xiaomi.net/mic/redirect/v1/user/relocation"
            }
            Self::Privacy => "https://api.micloud.xiaomi.net/mic/user/privacy/status/get",
            Self::Gallery => "https://api.micloud.xiaomi.net/mic/gallery/pc/v3/user/full",
        };
        Url::parse(url).expect("static HTTPS URL")
    }

    fn name(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Privacy => "privacy",
            Self::Gallery => "gallery",
        }
    }

    fn parameters(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Region => &[],
            Self::Privacy => &[("bizType", "MICLOUD_ALL")],
            Self::Gallery => &[
                ("limit", "1"),
                ("returnHiddenData", "false"),
                ("returnHiddenType", "all"),
                ("returnSystemAlbum", "true"),
                ("syncExtraInfo", ""),
                ("syncTag", "0"),
            ],
        }
    }
}

pub(super) struct Transport {
    secret: SessionSecret,
    key: Zeroizing<Vec<u8>>,
}

impl Transport {
    pub(super) fn persistence_secret(&self) -> Zeroizing<String> {
        self.secret.0.clone()
    }

    pub(super) fn new(secret: SessionSecret) -> Result<Self> {
        let key = Zeroizing::new(
            STANDARD
                .decode(secret.0.as_bytes())
                .map_err(|_| Failure::Invalid)?,
        );
        if !matches!(key.len(), 16 | 32) {
            return Err(Failure::Invalid);
        }
        Ok(Self { secret, key })
    }

    // Neither callers nor responses can choose
    // a hostname, method, operation, query parameters or credential source.
    fn url(&self, query: Query) -> Result<Url> {
        self.build_url(query, None)
    }

    fn build_url(&self, query: Query, page: Option<&PageRequest>) -> Result<Url> {
        let values = query.parameters().iter().map(|&(name, source)| {
            let value = match (page, name) {
                (Some(_), "limit") => "150",
                (Some(page), "syncTag") => page.sync_tag(),
                (Some(page), "syncExtraInfo") => page.sync_extra_info(),
                _ => source,
            };
            (name, value)
        });
        Ok(self.signed_request(Method::GET, query.url(), values)?.0)
    }

    pub(super) fn signed_request<'a>(
        &self,
        method: Method,
        mut url: Url,
        values: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(Url, Zeroizing<String>)> {
        let values: std::collections::BTreeMap<_, _> = values.into_iter().collect();
        let mut signature = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
        signature.update(method.as_str().as_bytes());
        signature.update(b"&");
        signature.update(url.path().as_bytes());
        let mut fields = Vec::with_capacity(values.len() + 1);
        for (name, source) in values {
            let value = self.wrap(source.as_bytes())?;
            signature.update(b"&");
            signature.update(name.as_bytes());
            signature.update(b"=");
            signature.update(value.as_bytes());
            fields.push((name, value));
        }
        signature.update(b"&");
        signature.update(self.secret.0.as_bytes());
        fields.push(("signature", STANDARD.encode(signature.finish().as_ref())));
        let mut form = Zeroizing::new(String::new());
        if method == Method::GET {
            url.query_pairs_mut()
                .extend_pairs(fields.iter().map(|(k, v)| (*k, v)));
        } else {
            *form = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(&fields)
                .finish();
        }
        Ok((url, form))
    }

    fn wrap(&self, source: &[u8]) -> Result<String> {
        let mut buf = vec![0u8; source.len() + 16];
        macro_rules! wrap {
            ($cipher:ty) => {
                cbc::Encryptor::<$cipher>::new_from_slices(&self.key, IV)
                    .map_err(|_| Failure::Invalid)?
                    .encrypt_padded_b2b_mut::<Pkcs7>(source, &mut buf)
                    .map_err(|_| Failure::Invalid)?
            };
        }
        let encrypted = match self.key.len() {
            16 => wrap!(Aes128),
            32 => wrap!(Aes256),
            _ => return Err(Failure::Invalid),
        };
        Ok(STANDARD.encode(encrypted))
    }

    pub(super) fn unpack(&self, body: Zeroizing<Vec<u8>>) -> Result<Zeroizing<Vec<u8>>> {
        if body.is_empty() || body.len() > MAX_REPLY {
            return Err(Failure::Invalid);
        }
        if body.trim_ascii().starts_with(b"{") {
            return Ok(body);
        }
        let mut wrapped = Zeroizing::new(
            STANDARD
                .decode(body.trim_ascii())
                .map_err(|_| Failure::Invalid)?,
        );
        macro_rules! unwrap_reply {
            ($cipher:ty) => {
                cbc::Decryptor::<$cipher>::new_from_slices(&self.key, IV)
                    .map_err(|_| Failure::Invalid)?
                    .decrypt_padded_mut::<Pkcs7>(&mut wrapped)
                    .map_err(|_| Failure::Invalid)?
            };
        }
        let plaintext = match self.key.len() {
            16 => unwrap_reply!(Aes128),
            32 => unwrap_reply!(Aes256),
            _ => return Err(Failure::Invalid),
        };
        let size = plaintext.len();
        wrapped.truncate(size);
        Ok(wrapped)
    }
}

#[derive(Deserialize)]
struct Envelope<'a> {
    code: i32,
    #[serde(borrow)]
    data: Option<&'a serde_json::value::RawValue>,
}

#[derive(Deserialize)]
struct Info {
    #[serde(rename = "DC")]
    region: Option<String>,
    status: Option<String>,
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(data: &[u8]) -> Result<T> {
    let envelope: Envelope<'_> = serde_json::from_slice(data).map_err(|_| Failure::Invalid)?;
    match envelope.code {
        0 => serde_json::from_str(envelope.data.ok_or(Failure::Invalid)?.get())
            .map_err(|_| Failure::Invalid),
        401 | 403 => Err(Failure::Denied),
        11009 => Err(Failure::VerificationRequired),
        _ => Err(Failure::CloudUnavailable),
    }
}

// Script only GET replies in the current test task. No account or network is needed.
#[cfg(test)]
tokio::task_local! {
    pub(super) static GET_REPLIES: std::cell::RefCell<
        std::collections::VecDeque<(&'static str, &'static [u8])>
    >;
}

impl SessionClient {
    pub(super) fn can_access_todos(&self) -> bool {
        let url = Url::parse(&format!("https://{TODO_HOST}{TODO_PATH}")).expect("static HTTPS URL");
        session_for(self.jar.as_ref(), &url)
    }

    async fn query<T: serde::de::DeserializeOwned>(
        &self,
        transport: &Transport,
        kind: Query,
    ) -> Result<T> {
        let body = self
            .get_envelope(transport, kind, transport.url(kind)?)
            .await?;
        parse(&body)
    }

    async fn get_envelope(
        &self,
        transport: &Transport,
        kind: Query,
        url: Url,
    ) -> Result<Zeroizing<Vec<u8>>> {
        #[cfg(test)]
        if let Ok(bytes) = GET_REPLIES.try_with(|replies| {
            let (expected, bytes) = replies
                .borrow_mut()
                .pop_front()
                .expect("unexpected cloud GET");
            assert_eq!(kind.name(), expected);
            bytes
        }) {
            return Ok(Zeroizing::new(bytes.to_vec()));
        }
        self.send_envelope(transport, kind.name(), Method::GET, url, None)
            .await
    }

    async fn send_envelope(
        &self,
        transport: &Transport,
        label: &'static str,
        method: Method,
        url: Url,
        body: Option<Zeroizing<String>>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        if !session_for(self.jar.as_ref(), &url) {
            println!("micloud stage={label} result=out_of_scope");
            // Missing auxiliary scopes (notes attachments, tasks) do not
            // invalidate a working primary cloud session.
            if url.host_str() == Some("api.micloud.xiaomi.net") {
                self.unauthorized.notify_one();
                return Err(Failure::SessionExpired);
            }
            return Err(Failure::CloudUnavailable);
        }
        let mut request = self
            .client
            .request(method, url)
            .header(reqwest::header::USER_AGENT, AGENT)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(reqwest::header::CACHE_CONTROL, "no-store");
        if let Some(mut form) = body {
            request = request
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(std::mem::take(&mut *form));
        }
        let upload = matches!(label, "upload_create" | "notes_image_upload");
        if upload {
            request = request.header("X-E2EE-STATUS", "false");
        }
        let mut response = request.send().await.map_err(|_| Failure::Network)?;
        let status = response.status().as_u16();
        println!("micloud stage={label} http={status}");
        match status {
            200 => (),
            401 => {
                self.unauthorized.notify_one();
                return Err(Failure::SessionExpired);
            }
            403 => return Err(Failure::Denied),
            _ => return Err(Failure::CloudUnavailable),
        }
        if upload
            && response
                .headers()
                .get("X-E2EE-STATUS")
                .is_some_and(|v| v.as_bytes() == b"true")
        {
            return Err(Failure::VerificationRequired);
        }
        let mut buf = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
            if buf.len().saturating_add(chunk.len()) > MAX_REPLY {
                return Err(Failure::Invalid);
            }
            buf.extend_from_slice(&chunk);
        }
        let data = transport.unpack(buf)?;
        // Some endpoints return the service error inside a small HTTP 200
        // envelope. Do not reparse large media indexes on the success path.
        if data.len() <= 4096
            && matches!(
                serde_json::from_slice::<Envelope<'_>>(&data),
                Ok(Envelope { code: 401, .. })
            )
        {
            self.unauthorized.notify_one();
            return Err(Failure::SessionExpired);
        }
        self.jar.checkpoint();
        Ok(data)
    }

    /// Resource requests use the same cloud origin and service grant as the
    /// album list. The operation supplies its own path and arguments.
    pub(super) async fn resource(
        &self,
        transport: &Transport,
        label: &'static str,
        method: Method,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Zeroizing<Vec<u8>>> {
        if !path.starts_with("/mic/") || path.contains(['?', '#', '\\']) {
            return Err(Failure::Invalid);
        }
        let host = if is_todo_path(path) {
            TODO_HOST
        } else if is_note_file_path(path)
            && Url::parse(&format!("https://{NOTE_FILE_HOST}{path}"))
                .is_ok_and(|url| session_for(self.jar.as_ref(), &url))
        {
            NOTE_FILE_HOST
        } else {
            "api.micloud.xiaomi.net"
        };
        let url = Url::parse(&format!("https://{host}{path}")).map_err(|_| Failure::Invalid)?;
        if url.path() != path {
            return Err(Failure::Invalid);
        }
        let (url, form) = transport.signed_request(method.clone(), url, params.iter().copied())?;
        let form = (method == Method::POST).then_some(form);
        self.send_envelope(transport, label, method, url, form)
            .await
    }

    pub(super) async fn verify_access(&self, transport: &Transport) -> Result<()> {
        if session_for(self.jar.as_ref(), &Query::Region.url()) {
            let result: Info = self.query(transport, Query::Region).await?;
            let region = result.region.as_deref().ok_or(Failure::Invalid)?.trim();
            if !region.eq_ignore_ascii_case("CN") {
                println!("micloud stage=region result=unsupported");
                return Err(Failure::CloudUnavailable);
            }
            println!("micloud stage=region result=confirmed");
        } else {
            println!("micloud stage=region result=out_of_scope");
        }
        self.verify_privacy(transport).await?;
        Ok(())
    }

    pub(super) async fn verify_privacy(&self, transport: &Transport) -> Result<()> {
        self.verify_privacy_status(transport, false).await
    }

    pub(super) async fn verify_privacy_status(
        &self,
        transport: &Transport,
        opening_gallery: bool,
    ) -> Result<()> {
        let privacy: Info = self.query(transport, Query::Privacy).await?;
        match privacy
            .status
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("on" | "agreed") => {}
            None | Some("") if opening_gallery => {
                // An incomplete reply grants no access, but isn't an explicit refusal.
                println!("micloud stage=privacy result=unavailable");
                return Err(Failure::CloudUnavailable);
            }
            _ => {
                println!("micloud stage=privacy result=not_confirmed");
                return Err(Failure::Denied);
            }
        }
        println!("micloud stage=privacy result=confirmed");
        Ok(())
    }

    pub(super) async fn gallery_page(
        &self,
        transport: &Transport,
        page: &PageRequest,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let url = transport.build_url(Query::Gallery, Some(page))?;
        self.get_envelope(transport, Query::Gallery, url).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_parser_rejects_missing_protection_or_permission_results() {
        let missing = br#"{"code":0}"#;
        assert!(matches!(parse::<Info>(missing), Err(Failure::Invalid)));
        assert!(matches!(
            parse::<Info>(br#"{"code":11009}"#),
            Err(Failure::VerificationRequired)
        ));
        assert!(matches!(
            parse::<Info>(br#"{"code":403}"#),
            Err(Failure::Denied)
        ));
        assert_eq!(
            parse::<Info>(br#"{"code":0,"data":{"DC":"CN"}}"#)
                .unwrap()
                .region
                .as_deref(),
            Some("CN")
        );
    }

    #[test]
    fn fixed_destinations_and_session_only_transport() {
        for size in [16, 32] {
            let raw = vec![7u8; size];
            let sec = SessionSecret(Zeroizing::new(STANDARD.encode(&raw)));
            let transport = Transport::new(sec).unwrap();
            for kind in [Query::Region, Query::Privacy, Query::Gallery] {
                let url = transport.url(kind).unwrap();
                assert_eq!(url.origin(), kind.url().origin());
                assert!(one_field(&url, "signature", None));
                assert!(!url.as_str().contains("MICLOUD_ALL"));
            }
            assert!(
                transport
                    .unpack(Zeroizing::new(b"invalid".to_vec()))
                    .is_err()
            );
            let body = br#"{"code":0,"data":{"status":"ON"}}"#;
            let mut buf = [0u8; 128];
            let encrypted = if size == 16 {
                cbc::Encryptor::<Aes128>::new_from_slices(&raw, IV)
                    .unwrap()
                    .encrypt_padded_b2b_mut::<Pkcs7>(body, &mut buf)
                    .unwrap()
            } else {
                cbc::Encryptor::<Aes256>::new_from_slices(&raw, IV)
                    .unwrap()
                    .encrypt_padded_b2b_mut::<Pkcs7>(body, &mut buf)
                    .unwrap()
            };
            let encoded = Zeroizing::new(STANDARD.encode(encrypted).into_bytes());
            let out: Info = parse(&transport.unpack(encoded).unwrap()).unwrap();
            assert_eq!(out.status.as_deref(), Some("ON"));
        }
    }
}
