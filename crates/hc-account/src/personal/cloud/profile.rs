//! Optional, read-only personal profile. No avatar URL, cookies or raw identifiers reach GPUI.
use super::*;
use reqwest::{Method, StatusCode, cookie::Jar};
use std::path::Path;

const SID: &str = "passportapi";
const STS: &str = "https://api.account.xiaomi.com/sts";
const INFO: &str = "https://api.account.xiaomi.com/pass/v2/safe/user/coreInfo";
pub const AVATAR_SIDE: u32 = 96;

#[derive(PartialEq, Eq)]
pub struct Profile {
    pub name: Option<String>,
    pub avatar_bgra: Option<Vec<u8>>,
}

impl std::fmt::Debug for Profile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Profile([redacted])")
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Core {
    user_id: Number,
    user_name: Option<String>,
    nick_name: Option<String>,
    icon: Option<String>,
    user_icon: Option<String>,
    #[serde(rename = "user_icon")]
    legacy_icon: Option<String>,
}
impl Core {
    fn matches(&self, owner: &str) -> bool {
        match &self.user_id {
            Number::Integer(i) => i.to_string() == owner,
            Number::Digits(s) => s == owner,
        }
    }
    fn name(&self) -> Option<String> {
        [&self.user_name, &self.nick_name]
            .into_iter()
            .flatten()
            .map(|s| {
                s.trim()
                    .chars()
                    .filter(|c| {
                        !c.is_control()
                            && !matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    })
                    .take(64)
                    .collect::<String>()
            })
            .find(|s| !s.is_empty())
    }
    fn picture(&self) -> Option<Url> {
        [&self.icon, &self.legacy_icon, &self.user_icon]
            .into_iter()
            .flatten()
            .find_map(|raw| avatar_url(raw))
    }
}

fn avatar_url(input: &str) -> Option<Url> {
    if input.len() > 2048 {
        return None;
    }
    let mut url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.fragment().is_some()
        || !matches!(
            url.host_str()?,
            "cdn.cnbj1.fds.api.mi-img.com"
                | "file.market.xiaomi.com"
                | "file.market.mi-img.com"
                | "cdn.cnbj1.fds.api.mi-img.com.cn"
                | "avatar.account.xiaomi.com"
                | "cdn.cnbj1.fds.api.xiaomi.com"
        )
    {
        return None;
    }
    url.set_scheme("https").ok()?;
    Some(url)
}

async fn limited(mut response: reqwest::Response, limit: usize) -> Result<Zeroizing<Vec<u8>>> {
    if response.status() != StatusCode::OK
        || response
            .content_length()
            .is_some_and(|len| len > limit as u64)
    {
        return Err(Failure::Denied);
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Network)? {
        if chunk.len() > limit - body.len() {
            return Err(Failure::Invalid);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

async fn avatar(url: Url) -> Option<Vec<u8>> {
    // A fresh client with no cookie store or redirects, even for Xiaomi hosts.
    let response = get(&http().ok()?, url.as_str()).send().await.ok()?;
    let bytes = limited(response, 2 * 1024 * 1024).await.ok()?;
    tokio::task::spawn_blocking(move || {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes.as_slice()))
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(64 * 1024 * 1024);
        reader.limits(limits);
        let decoded = reader.decode().ok()?;
        let side = decoded.width().min(decoded.height());
        let decoded = if decoded.width() != decoded.height() {
            decoded.crop_imm(
                (decoded.width() - side) / 2,
                (decoded.height() - side) / 2,
                side,
                side,
            )
        } else {
            decoded
        };
        let decoded = if side > 384 {
            decoded.thumbnail(384, 384)
        } else {
            decoded
        };
        let mut image = decoded
            .resize_to_fill(
                AVATAR_SIDE,
                AVATAR_SIDE,
                image::imageops::FilterType::Lanczos3,
            )
            .into_rgba8();
        for pixel in image.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Some(image.into_raw())
    })
    .await
    .ok()?
}

pub async fn load(root: &Path, identity: &Identity) -> Result<Profile> {
    let account = identity.cloud_profile().ok_or(Failure::SessionExpired)?;
    let store = vault::Vault::for_root(root);
    let context =
        AccountContext::restore(&store, account, u64::MAX).ok_or(Failure::SessionExpired)?;
    let deadline = identity
        .deadline()
        .min(Instant::now() + Duration::from_secs(25));
    tokio::time::timeout_at(deadline.into(), read(context))
        .await
        .map_err(|_| Failure::Expired)?
}

async fn read(context: AccountContext) -> Result<Profile> {
    let decision: Decision = json(context.desktop_login(SID)).await?;
    if decision.owner()?.as_str() != context.owner.as_str() {
        return Err(Failure::Denied);
    }
    let (_, callback, proof) =
        decision.confirm_return(Instant::now(), SID, |raw| checked_return(raw, STS, SID))?;
    let transport = access::Transport::new(proof.ok_or(Failure::Invalid)?)?;
    let jar = Arc::new(Jar::default());
    let client = Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(9))
        .redirect(Policy::none())
        .cookie_provider(jar.clone())
        .build()
        .map_err(|_| Failure::Network)?;
    let grant = get(&client, callback.as_str())
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    if grant.status() != StatusCode::OK {
        return Err(Failure::Denied);
    }
    if let Some(receipt) = optional_receipt(grant).await? {
        receipt.check()?;
    }
    let target = Url::parse(INFO).map_err(|_| Failure::Invalid)?;
    if !session_for(jar.as_ref(), &target) {
        return Err(Failure::Denied);
    }
    let (url, _) = transport.signed_request(
        Method::GET,
        target,
        [("flags", "1"), ("userId", context.owner.as_str())],
    )?;
    let reply = get(&client, url.as_str())
        .header("X-Version-Code", "1")
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    let body = transport.unpack(limited(reply, 128 * 1024).await?)?;
    let core: Core = access::parse(&body)?;
    if !core.matches(&context.owner) {
        return Err(Failure::Denied);
    }
    let avatar_bgra = match core.picture() {
        Some(url) => avatar(url).await,
        None => None,
    };
    Ok(Profile {
        name: core.name(),
        avatar_bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_current_users_single_line_display_name_and_trusted_https_picture() {
        let core:Core=access::parse(r#"{"code":0,"data":{"userId":123,"userName":"   ","nickName":" 阿\n米 ","icon":"http://file.market.xiaomi.com/avatar.png"}}"#.as_bytes()).unwrap();
        assert!(core.matches("123") && !core.matches("234"));
        assert_eq!(core.name().as_deref(), Some("阿米"));
        assert_eq!(core.picture().unwrap().scheme(), "https");
        for url in [
            "file:///C:/x",
            "https://file.market.xiaomi.com.example.com/x",
            "https://example.org@file.market.xiaomi.com/foo",
            "https://127.0.0.1/a",
        ] {
            assert!(avatar_url(url).is_none());
        }
    }

    #[tokio::test]
    #[ignore = "read-only profile check using only this app's own confirmed login"]
    async fn current_app_profile() -> Result<()> {
        let root = hc_storage::data_dir().unwrap();
        let store = vault::Vault::for_root(&root);
        let saved = store.read(Service::Cloud).ok_or(Failure::SessionExpired)?;
        let account = notes_account(&saved.owner);
        let (mut id, ..) = saved.open(Service::Cloud)?;
        id.cloud_profile = Some(account);
        let card = load(&root, &id).await?;
        println!(
            "name_ready={} avatar_ready={}",
            card.name.is_some(),
            card.avatar_bgra.is_some()
        );
        Ok(())
    }
}
