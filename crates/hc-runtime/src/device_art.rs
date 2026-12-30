//! Public Xiaomi catalogue only. Never forward a discovery record, nickname,
//! address, account session or URL supplied by another device.
use super::Backend;
use regex::Regex;
use reqwest::{Client, Url};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::Path,
    sync::{LazyLock, mpsc},
    time::Duration,
};

const CATALOG: &str = "https://api.device.xiaomi.net/modelinfos";
const IMAGE_HOST: &str = "cdn.cnbj1.fds.api.mi-img.com";
const MAX_IMAGE: usize = 2 * 1024 * 1024;
const MAX_CACHE: usize = 24;
const FRESH: Duration = Duration::from_secs(30 * 86400);
pub const EDGE: u32 = 256;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Model(String);

impl Model {
    // Only extract a complete, recognizable product suffix. Never guess a
    // device code from a nickname, including an all-digit account or serial.
    pub fn from_label(label: &str) -> Option<Self> {
        static PRODUCT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)^(xiaomi|小米|redmi|红米|poco|mi) *(?:(note|mix fold|mix flip|mix|civi|turbo|max|play|cc|fold|flip) *)?([akcfmxsp]?[0-9]{1,3}(?:[atsexigrc]|se|lite)?|mix flip|mix fold|civi|mix)((?: *(?:pro\+?|ultra|max|plus|lite|mini|zoom|explorer|prime|speed|turbo|nfc|5g|4g|全球版|至尊版|青春版|标准版|旗舰版|极速版|\+)){0,3})$"
        ).expect("phone catalogue pattern")
        });
        if label.len() > 192 || label.chars().any(char::is_control) {
            return None;
        }
        let suffix = label.rsplit('的').next()?.trim();
        static PAD: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)^(xiaomi|小米|redmi|红米|poco|mi) *(pad|平板) *([0-9]{1,2}[as]?|se|go)?((?: *(?:pro|max|ultra|mini|plus|5g|4g|1[0-4]\.[0-9]|8\.[0-9])){0,3})$").expect("tablet catalogue pattern")
        });
        let parts = PAD.captures(suffix).or_else(|| PRODUCT.captures(suffix))?;
        let brand = match parts[1].to_ascii_lowercase().as_str() {
            "小米" | "xiaomi" => "Xiaomi",
            "红米" | "redmi" => "Redmi",
            "poco" => "POCO",
            "mi" => "Mi",
            _ => return None,
        };
        let canonical = |token: &str| match token.to_ascii_lowercase().as_str() {
            "pad" | "平板" => "Pad".to_owned(),
            "go" => "Go".to_owned(),
            "mini" => "Mini".to_owned(),
            "note" => "Note".to_owned(),
            "mix fold" => "MIX Fold".to_owned(),
            "mix flip" => "MIX Flip".to_owned(),
            "mix" => "MIX".to_owned(),
            "civi" => "Civi".to_owned(),
            "pro" => "Pro".to_owned(),
            "pro+" => "Pro+".to_owned(),
            "ultra" => "Ultra".to_owned(),
            "max" => "Max".to_owned(),
            "turbo" => "Turbo".to_owned(),
            "lite" => "Lite".to_owned(),
            "plus" => "Plus".to_owned(),
            _ => token.to_ascii_uppercase(),
        };
        let mut key = brand.to_owned();
        for i in [2, 3] {
            if let Some(part) = parts.get(i) {
                key.push(' ');
                key.push_str(&canonical(part.as_str()));
            }
        }
        static FEATURES: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"(?i)(?:1[0-4]|8)\.[0-9]|pro\+?|ultra|max|plus|lite|mini|zoom|explorer|prime|speed|turbo|nfc|5g|4g|全球版|至尊版|青春版|标准版|旗舰版|极速版|\+"
        ).expect("phone variant pattern")
        });
        for token in FEATURES.find_iter(&parts[4]) {
            if token.as_str() != "+" {
                key.push(' ');
            }
            key.push_str(&canonical(token.as_str()));
        }
        Some(Self(key))
    }

    /// Hardware codes are accepted only in the separate service model field.
    pub fn from_field(field: &str) -> Option<Self> {
        static SKU: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r"^(?:[2-3][0-9][0-9A-C][0-9]{2}[A-Z0-9]{3,6}|M[12][0-9]{3}[A-Z0-9]{2,6})[CGIJRYE]$"
        ).expect("phone model code")
        });
        let field = field.trim();
        if field.eq_ignore_ascii_case("houji") || field == "23127PN0CC" {
            return Some(Self("Xiaomi 14".into()));
        }
        Self::from_label(field).or_else(|| {
            (SKU.is_match(field) && field.chars().filter(char::is_ascii_alphabetic).count() >= 2)
                .then(|| Self(field.to_owned()))
        })
    }

    pub fn name(&self) -> &str {
        &self.0
    }

    fn candidates(&self) -> Vec<String> {
        let mut keys = vec![self.0.clone()];
        if let Some(rest) = self.0.strip_prefix("Redmi ") {
            keys.push(format!("REDMI {rest}"));
        }
        keys
    }
}

pub struct Artwork {
    pub bgra: Vec<u8>,
    pub display_name: String,
}
pub struct Request {
    result: mpsc::Receiver<Option<Artwork>>,
    job: tokio::task::JoinHandle<()>,
}
impl Drop for Request {
    fn drop(&mut self) {
        self.job.abort();
    }
}
impl Request {
    pub fn poll(&self) -> Option<Option<Artwork>> {
        match self.result.try_recv() {
            Ok(reply) => Some(reply),
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

impl Backend {
    pub fn request_phone_art(&self, model: Model) -> Request {
        let (tx, result) = mpsc::sync_channel(1);
        let dir = self.phone_art_dir.clone();
        let job = self.runtime.spawn(async move {
            let _ = tx.send(load(&dir, &model).await);
        });
        Request { result, job }
    }
}

async fn bounded(client: &Client, url: Url, limit: usize) -> Option<Vec<u8>> {
    let mut response = client.get(url).send().await.ok()?;
    if response.status() != 200 || response.content_length().is_some_and(|n| n > limit as u64) {
        return None;
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - data.len() {
            return None;
        }
        data.extend_from_slice(&chunk);
    }
    Some(data)
}

fn catalogue_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let file = url.path().strip_prefix("/device-model-img/")?;
    (url.scheme() == "https"
        && url.host_str() == Some(IMAGE_HOST)
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.port().is_none()
        && file.len() <= 160
        && file.ends_with(".png")
        && !file.contains('/')
        && !file.contains('%')
        && !file.contains(".."))
    .then_some(url)
}

fn select(json: &Value, model: &Model) -> Option<(String, Vec<Url>)> {
    if json.get("result")?.as_str()? != "ok" {
        return None;
    }
    let rows = json.get("data")?.as_object()?;
    for key in model.candidates() {
        let Some(row) = rows.get(&key) else { continue };
        if !matches!(
            row.get("deviceType").and_then(Value::as_str),
            Some("MI_PHONE" | "MI_PAD")
        ) {
            continue;
        }
        let name = ["zh_CN", "default"]
            .into_iter()
            .find_map(|region| Model::from_label(row.get(region)?.get("modelName")?.as_str()?))
            .unwrap_or_else(|| model.clone());
        let mut images = Vec::new();
        for kind in ["listImageUrl", "fullImageUrl", "detailImageUrl"] {
            if let Some(url) = row
                .get(kind)
                .and_then(Value::as_str)
                .and_then(catalogue_url)
                && !images.contains(&url)
            {
                images.push(url);
            }
        }
        if !images.is_empty() {
            return Some((name.0, images));
        }
    }
    None
}

fn decode(bytes: &[u8], display_name: String) -> Option<Artwork> {
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 << 20);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width().min(image.height()) < 32 {
        return None;
    }
    let small = image.thumbnail(EDGE, EDGE).into_rgba8();
    let mut square = image::RgbaImage::new(EDGE, EDGE);
    image::imageops::replace(
        &mut square,
        &small,
        ((EDGE - small.width()) / 2).into(),
        ((EDGE - small.height()) / 2).into(),
    );
    for px in square.pixels_mut() {
        px.0.swap(0, 2);
    }
    Some(Artwork {
        bgra: square.into_raw(),
        display_name,
    })
}

fn read_cache(file: &Path, key: &Model) -> Option<(Artwork, bool)> {
    let handle = fs::File::open(file).ok()?;
    let age = handle.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    let mut data = Vec::new();
    handle
        .take(MAX_IMAGE as u64 + 130)
        .read_to_end(&mut data)
        .ok()?;
    let split = data.iter().take(129).position(|&b| b == b'\n')?;
    let name =
        Model::from_field(std::str::from_utf8(&data[..split]).ok()?).unwrap_or_else(|| key.clone());
    Some((decode(&data[split + 1..], name.0)?, age < FRESH))
}

fn store(file: &Path, name: &str, data: &[u8]) -> Option<()> {
    let dir = file.parent()?;
    fs::create_dir_all(dir).ok()?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
    writeln!(tmp, "{name}").ok()?;
    tmp.write_all(data).ok()?;
    tmp.persist(file).ok()?;
    let mut items: Vec<_> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let key = path.file_name()?.to_str()?.strip_suffix(".art")?;
            if key.len() != 64
                || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            Some((entry.metadata().ok()?.modified().ok()?, path))
        })
        .collect();
    items.sort_unstable();
    let excess = items.len().saturating_sub(MAX_CACHE);
    for (_, path) in items.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
    Some(())
}

async fn load(dir: &Path, model: &Model) -> Option<Artwork> {
    let path = dir.join(format!("{:x}.art", Sha256::digest(model.name().as_bytes())));
    let file = path.clone();
    let key = model.clone();
    let cached = tokio::task::spawn_blocking(move || read_cache(&file, &key))
        .await
        .ok()
        .flatten();
    let fallback = match cached {
        Some((art, true)) => return Some(art),
        other => other.map(|v| v.0),
    };
    let fetch = async {
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .build()
            .ok()?;
        let mut url = Url::parse(CATALOG).ok()?;
        url.query_pairs_mut()
            .append_pair("models", &serde_json::to_string(&model.candidates()).ok()?);
        let body = bounded(&client, url, 256 * 1024).await?;
        let (name, urls) = select(&serde_json::from_slice(&body).ok()?, model)?;
        // Some catalogue records (e.g. Redmi Pad SE) point to a missing
        // list image. Fall through to the other validated artwork.
        for url in urls {
            let Some(png) = bounded(&client, url, MAX_IMAGE).await else {
                continue;
            };
            let name = name.clone();
            let path = path.clone();
            if let Some(art) = tokio::task::spawn_blocking(move || {
                let art = decode(&png, name)?;
                let _ = store(&path, &art.display_name, &png);
                Some(art)
            })
            .await
            .ok()?
            {
                return Some(art);
            }
        }
        None
    };
    fetch.await.or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_public_models_and_excludes_private_data() {
        for (raw, expected) in [
            ("小米平板7 Pro", "Xiaomi Pad 7 Pro"),
            ("用户的Xiaomi Pad 6S Pro 12.4", "Xiaomi Pad 6S Pro 12.4"),
            ("REDMI Pad SE", "Redmi Pad SE"),
            ("红米平板 Pro 5G", "Redmi Pad Pro 5G"),
            ("测试的Xiaomi 14", "Xiaomi 14"),
            ("小米14Pro", "Xiaomi 14 Pro"),
            ("Xiaomi 15 Ultra", "Xiaomi 15 Ultra"),
            ("小米 17 Pro Max", "Xiaomi 17 Pro Max"),
            ("红米K80", "Redmi K80"),
            ("REDMI Note 13 Pro+", "Redmi Note 13 Pro+"),
            ("POCO F6", "POCO F6"),
            ("Xiaomi MIX Fold 4", "Xiaomi MIX Fold 4"),
        ] {
            assert_eq!(Model::from_label(raw).unwrap().name(), expected);
        }
        for raw in [
            "Xiaomi Pad 123456",
            "小米平板7 私人",
            "测试手机",
            "小米手机",
            "我的手机",
            "123456789",
            "Xiaomi 14 (private)",
            "XX的私人账号",
            "Xiaomi 14/../",
            "测试的23127PN0CC",
            "Xiaomi 14\n",
            "Xiaomi 开放式耳机",
        ] {
            assert!(Model::from_label(raw).is_none(), "{raw}");
        }
        assert_eq!(Model::from_field("23127PN0CC").unwrap().name(), "Xiaomi 14");
        assert_eq!(
            Model::from_field("24129PN74C").unwrap().name(),
            "24129PN74C"
        );
    }

    #[test]
    fn only_accepts_the_requested_phone_and_restricted_image_origin() {
        for raw in [
            "https://localhost/device-model-img/x.png",
            "http://cdn.cnbj1.fds.api.mi-img.com/device-model-img/x.png",
            "https://cdn.cnbj1.fds.api.mi-img.com/not-an-image/x.png",
            "https://cdn.cnbj1.fds.api.mi-img.com/device-model-img/x.png?redirect=example",
            "https://x@cdn.cnbj1.fds.api.mi-img.com/device-model-img/x.png",
        ] {
            assert!(catalogue_url(raw).is_none());
        }
        let response = serde_json::json!({"result":"ok","data":{
            "Xiaomi Pad 7":{"deviceType":"MI_PAD","listImageUrl":"https://cdn.cnbj1.fds.api.mi-img.com/device-model-img/pad.png"},
            "Xiaomi 14":{"deviceType":"MI_PHONE","listImageUrl":"https://cdn.cnbj1.fds.api.mi-img.com/device-model-img/14.png"},
            "Xiaomi 15":{"deviceType":"AUDIO","listImageUrl":"https://cdn.cnbj1.fds.api.mi-img.com/device-model-img/15.png"}
        }});
        assert!(select(&response, &Model::from_label("小米平板7").unwrap()).is_some());
        assert!(
            select(&response, &Model::from_label("Xiaomi 14").unwrap())
                .unwrap()
                .1[0]
                .path()
                .ends_with("/14.png")
        );
        assert!(select(&response, &Model::from_label("Xiaomi 14 Pro").unwrap()).is_none());
        assert!(select(&response, &Model::from_label("Xiaomi 15").unwrap()).is_none());
        assert!(decode(&[1, 2, 3], String::new()).is_none());
    }

    #[tokio::test]
    #[ignore = "Reads public model artwork from Xiaomi. No account or device data."]
    async fn live_catalogue() {
        let dir = tempfile::tempdir().unwrap();
        let mut pixels = std::collections::HashSet::new();
        for name in [
            "Xiaomi 14",
            "Xiaomi 14 Pro",
            "Xiaomi 15",
            "Redmi Note 13 Pro",
            "Xiaomi 17 Pro Max",
            "Xiaomi Pad 6",
            "Xiaomi Pad 7 Pro",
            "Redmi Pad SE",
        ] {
            let model = Model::from_label(name).unwrap();
            let art = load(dir.path(), &model)
                .await
                .unwrap_or_else(|| panic!("catalogue miss for {name}"));
            assert_eq!(art.display_name, name);
            assert_eq!(art.bgra.len(), (EDGE * EDGE * 4) as usize);
            // Xiaomi 14 and 14 Pro currently have distinct model keys and
            // identical list images. The cache must preserve both names.
            pixels.insert(Sha256::digest(&art.bgra));
            let file = dir
                .path()
                .join(format!("{:x}.art", Sha256::digest(name.as_bytes())));
            let (cached, fresh) = read_cache(&file, &model).unwrap();
            assert!(fresh);
            assert_eq!(cached.display_name, name);
            assert_eq!(cached.bgra, art.bgra);
            println!("verified {name} and cache");
        }
        assert!(pixels.len() >= 3);
    }
}
