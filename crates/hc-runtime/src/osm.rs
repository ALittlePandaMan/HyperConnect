//! Visible OpenStreetMap tiles only. No device, account, URL or cookie input.
//! https://operations.osmfoundation.org/policies/tiles/
use crate::Backend;
use reqwest::{Client, StatusCode, header::*};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{OnceCell, mpsc},
    task::{JoinHandle, JoinSet},
};

const USER_AGENT: &str = concat!(
    "HyperConnect-RS/",
    env!("CARGO_PKG_VERSION"),
    " (Windows; GPUI map)"
);
const MAX_PNG: usize = 512 * 1024;
const CACHE_LIMIT: u64 = 96 * 1024 * 1024;
pub const MAX_VISIBLE: usize = 192;
pub const MAX_ZOOM: u8 = 19;
/// Padding chosen to give integral device pixels at 125%, 150% and 175%.
pub const GUTTER: u32 = 4;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Tile {
    z: u8,
    x: u32,
    y: u32,
}
impl Tile {
    pub fn at(z: u8, x: i64, y: i64) -> Option<Self> {
        if z > MAX_ZOOM || !(0..1i64 << z).contains(&y) {
            return None;
        }
        Some(Self {
            z,
            x: x.rem_euclid(1i64 << z) as u32,
            y: y as u32,
        })
    }
    fn url(self) -> String {
        format!(
            "https://tile.openstreetmap.org/{}/{}/{}.png",
            self.z, self.x, self.y
        )
    }
    fn file(self, dir: &Path) -> PathBuf {
        let hash = Sha256::digest(self.url().as_bytes());
        dir.join(format!("{hash:x}.tile"))
    }
}

pub struct Raster {
    pub bgra: image::RgbaImage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Busy,
    Unavailable,
}
type Outcome = Result<Raster, Failure>;

pub struct Batch {
    results: mpsc::Receiver<(Tile, Outcome)>,
    job: JoinHandle<()>,
}
impl Batch {
    pub async fn next(&mut self) -> Option<(Tile, Outcome)> {
        self.results.recv().await
    }
}
impl Drop for Batch {
    fn drop(&mut self) {
        // The JoinSet also cancels its in-flight HTTP requests on drop.
        self.job.abort();
    }
}

#[derive(Clone)]
pub(crate) struct Service {
    dir: PathBuf,
    client: Arc<OnceCell<Client>>,
    retry_at: Arc<std::sync::atomic::AtomicU64>,
}

impl Backend {
    pub fn visible_tiles(&self, tiles: Vec<Tile>) -> Batch {
        let (tx, results) = mpsc::channel(6);
        let maps = self.maps.clone();
        let job = self.runtime.spawn(async move {
            // Do not fetch intermediate views while dragging or resizing.
            tokio::time::sleep(Duration::from_millis(160)).await;
            let mut requests = JoinSet::new();
            let mut tiles = tiles.into_iter().take(MAX_VISIBLE);
            loop {
                while requests.len() < 3 {
                    let Some(id) = tiles.next() else { break };
                    let maps = maps.clone();
                    requests.spawn(async move { (id, maps.get(id).await) });
                }
                let Some(result) = requests.join_next().await else {
                    break;
                };
                if let Ok(item) = result
                    && tx.send(item).await.is_err()
                {
                    return;
                }
            }
            drop(tx);
            let _ = tokio::task::spawn_blocking(move || trim(&maps.dir)).await;
        });
        Batch { results, job }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn client_builder() -> reqwest::ClientBuilder {
    Client::builder()
        .user_agent(USER_AGENT)
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
}

impl Service {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            client: Default::default(),
            retry_at: Default::default(),
        }
    }
    async fn get(&self, id: Tile) -> Outcome {
        use Failure::{Busy, Unavailable};
        use std::sync::atomic::Ordering::Relaxed;
        let path = id.file(&self.dir);
        let file = path.clone();
        let cached = tokio::task::spawn_blocking(move || {
            let entry = Entry::read(&file)?;
            let image = decode(&entry.png)?;
            Some((entry, image))
        })
        .await
        .ok()
        .flatten();
        let cached = match cached {
            Some((entry, image)) if entry.expires > now() => return Ok(image),
            other => other,
        };
        if self.retry_at.load(Relaxed) > now() {
            return Err(Busy);
        }
        let http = self
            .client
            .get_or_try_init(|| async {
                tokio::task::spawn_blocking(|| client_builder().build())
                    .await
                    .map_err(|_| Unavailable)?
                    .map_err(|_| Unavailable)
            })
            .await?;
        let mut req = http.get(id.url());
        if let Some((e, _)) = &cached {
            if !e.etag.is_empty() {
                req = req.header(IF_NONE_MATCH, e.etag.as_str());
            } else if !e.modified.is_empty() {
                req = req.header(IF_MODIFIED_SINCE, e.modified.as_str());
            }
        }
        let mut res = req.send().await.map_err(|_| Unavailable)?;
        let headers = res.headers().clone();
        let (image, entry) = match res.status() {
            StatusCode::NOT_MODIFIED => {
                let (old, image) = cached.ok_or(Unavailable)?;
                (image, old.updated(&headers))
            }
            StatusCode::OK => {
                if !header(&headers, CONTENT_TYPE)
                    .split(';')
                    .next()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case("image/png"))
                    || res.content_length().is_some_and(|n| n > MAX_PNG as u64)
                {
                    return Err(Unavailable);
                }
                let mut png = Vec::new();
                while let Some(chunk) = res.chunk().await.map_err(|_| Unavailable)? {
                    if png.len() + chunk.len() > MAX_PNG {
                        return Err(Unavailable);
                    }
                    png.extend_from_slice(&chunk);
                }
                let (image, png) = tokio::task::spawn_blocking(move || (decode(&png), png))
                    .await
                    .map_err(|_| Unavailable)?;
                (
                    image.ok_or(Unavailable)?,
                    Entry {
                        png,
                        ..Default::default()
                    }
                    .updated(&headers),
                )
            }
            StatusCode::TOO_MANY_REQUESTS
            | StatusCode::FORBIDDEN
            | StatusCode::SERVICE_UNAVAILABLE => {
                let retry = header(&headers, RETRY_AFTER);
                let delay = retry
                    .parse::<u64>()
                    .ok()
                    .or_else(|| date(retry).map(|v| v.saturating_sub(now())))
                    .unwrap_or(120);
                self.retry_at
                    .fetch_max(now().saturating_add(delay.max(60)), Relaxed);
                return Err(Busy);
            }
            _ => return Err(Unavailable),
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(e) = entry {
                let _ = e.save(&path);
            } else {
                let _ = fs::remove_file(path);
            }
        })
        .await;
        Ok(image)
    }
}

fn decode(bytes: &[u8]) -> Option<Raster> {
    if bytes.len() > MAX_PNG {
        return None;
    }
    let reader = || image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    if reader().into_dimensions().ok()? != (256, 256) {
        return None;
    }
    let src = reader().decode().ok()?.into_rgba8();
    // The D3D11 atlas samples past a sprite's boundary with bilinear filtering.
    // Repeat the edge texels. The view clips this border away at draw time.
    let edge = |v: u32| v.saturating_sub(GUTTER).min(255);
    let side = 256 + 2 * GUTTER;
    let bgra = image::RgbaImage::from_fn(side, side, |x, y| {
        let mut px = *src.get_pixel(edge(x), edge(y));
        px.0.swap(0, 2);
        px
    });
    Some(Raster { bgra })
}
fn header(h: &HeaderMap, k: HeaderName) -> &str {
    h.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default()
}
fn date(s: &str) -> Option<u64> {
    httpdate::parse_http_date(s)
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|t| t.as_secs())
}
fn expiry(h: &HeaderMap, t: u64) -> Option<u64> {
    let mut age = None;
    let mut validate = false;
    for value in h.get_all(CACHE_CONTROL) {
        for field in value.to_str().ok()?.split(',') {
            let field = field.trim().to_ascii_lowercase();
            if field == "no-store" {
                return None;
            }
            if field == "no-cache" {
                validate = true;
            }
            if let Some(n) = field.strip_prefix("max-age=") {
                age = n.trim_matches('"').parse::<u64>().ok();
            }
        }
    }
    if validate {
        return Some(0);
    }
    if let Some(age) = age {
        let elapsed = header(h, AGE).parse::<u64>().unwrap_or_default();
        return Some(t.saturating_add(age.saturating_sub(elapsed)));
    }
    Some(date(header(h, EXPIRES)).unwrap_or_else(|| t.saturating_add(7 * 86400)))
}

#[derive(Default)]
struct Entry {
    expires: u64,
    etag: String,
    modified: String,
    png: Vec<u8>,
}
impl Entry {
    fn updated(mut self, h: &HeaderMap) -> Option<Self> {
        self.expires = expiry(h, now())?;
        for (name, dest) in [(ETAG, &mut self.etag), (LAST_MODIFIED, &mut self.modified)] {
            let s = header(h, name);
            if !s.is_empty() && s.len() <= 512 {
                *dest = s.into();
            }
        }
        Some(self)
    }
    fn read(path: &Path) -> Option<Self> {
        let mut f = fs::File::open(path).ok()?;
        let mut head = [0; 12];
        f.read_exact(&mut head).ok()?;
        let expires = u64::from_le_bytes(head[..8].try_into().ok()?);
        let mut field = |i: usize| {
            let n = u16::from_le_bytes([head[i], head[i + 1]]) as usize;
            if n > 512 {
                return None;
            }
            let mut b = vec![0; n];
            f.read_exact(&mut b).ok()?;
            HeaderValue::from_bytes(&b).ok()?;
            String::from_utf8(b).ok()
        };
        let etag = field(8)?;
        let modified = field(10)?;
        let mut png = vec![];
        f.take(MAX_PNG as u64 + 1).read_to_end(&mut png).ok()?;
        (png.len() <= MAX_PNG).then_some(Self {
            expires,
            etag,
            modified,
            png,
        })
    }
    fn save(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&self.expires.to_le_bytes())?;
        for s in [&self.etag, &self.modified] {
            tmp.write_all(&(s.len() as u16).to_le_bytes())?;
        }
        tmp.write_all(self.etag.as_bytes())?;
        tmp.write_all(self.modified.as_bytes())?;
        tmp.write_all(&self.png)?;
        tmp.persist(path)?;
        Ok(())
    }
}

fn trim(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut total = 0;
    let mut files = Vec::new();
    for item in entries.flatten() {
        let path = item.path();
        if path.extension().is_none_or(|e| e != "tile")
            || !path
                .file_stem()
                .and_then(|n| n.to_str())
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        if let Ok(m) = item.metadata()
            && m.is_file()
        {
            total += m.len();
            files.push((m.modified().unwrap_or(UNIX_EPOCH), path, m.len()));
        }
    }
    if total <= CACHE_LIMIT {
        return;
    }
    files.sort_unstable();
    for (_, path, bytes) in files {
        if fs::remove_file(path).is_ok() {
            total = total.saturating_sub(bytes);
        }
        if total <= CACHE_LIMIT * 9 / 10 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_wraps_without_allowing_extra_parameters_or_invalid_zoom() {
        assert_eq!(
            Tile::at(3, -1, 5).unwrap().url(),
            "https://tile.openstreetmap.org/3/7/5.png"
        );
        assert!(Tile::at(20, 1, 1).is_none());
        assert!(Tile::at(2, 0, -1).is_none());
        assert!(Tile::at(2, 0, 4).is_none());
    }

    #[test]
    fn respects_freshness_and_no_store() {
        let mut h = HeaderMap::new();
        assert_eq!(expiry(&h, 50), Some(50 + 7 * 86400));
        h.insert(
            EXPIRES,
            HeaderValue::from_static("Thu, 01 Jan 1970 01:00:00 GMT"),
        );
        assert_eq!(expiry(&h, 50), Some(3600));
        h.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=1200"),
        );
        h.insert(AGE, HeaderValue::from_static("200"));
        assert_eq!(expiry(&h, 50), Some(1050));
        h.append(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        assert_eq!(expiry(&h, 50), Some(0));
        h.append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        assert_eq!(expiry(&h, 50), None);
    }

    fn png(width: u32) -> Vec<u8> {
        let mut data = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, 256, image::Rgba([0, 25, 255, 255]))
            .write_to(&mut data, image::ImageFormat::Png)
            .unwrap();
        data.into_inner()
    }

    #[tokio::test]
    async fn fresh_cache_works_without_network_even_during_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::new(dir.path().into());
        service
            .retry_at
            .store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
        let id = Tile::at(1, 0, 0).unwrap();
        let path = id.file(dir.path());
        let mut entry = Entry {
            expires: now() + 60,
            etag: "\"abcd\"".into(),
            modified: String::new(),
            png: png(256),
        };
        entry.save(&path).unwrap();
        assert_eq!(Entry::read(&path).unwrap().etag, entry.etag);
        let img = service.get(id).await.ok().unwrap();
        assert_eq!(img.bgra.dimensions(), (264, 264));
        assert_eq!(img.bgra.get_pixel(0, 0).0, [255, 25, 0, 255]);
        assert_eq!(img.bgra.get_pixel(263, 263), img.bgra.get_pixel(259, 259));
        entry.expires = 0;
        entry.save(&path).unwrap();
        assert!(matches!(service.get(id).await, Err(Failure::Busy)));
        fs::write(&path, b"truncated").unwrap();
        assert!(Entry::read(&path).is_none());
        assert!(decode(&png(255)).is_none());
        assert!(decode(&vec![0; MAX_PNG + 1]).is_none());
        assert!(service.client.get().is_none());
    }

    #[tokio::test]
    async fn outgoing_native_request_names_the_app_and_has_no_login_headers() {
        use std::io::{BufRead, BufReader};
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/test", socket.local_addr().unwrap());
        let reader = std::thread::spawn(move || {
            let (mut conn, _) = socket.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let headers = BufReader::new(&conn)
                .lines()
                .map_while(Result::ok)
                .take_while(|s| !s.is_empty())
                .collect::<Vec<_>>();
            conn.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
            headers
        });
        let c = client_builder()
            .https_only(false)
            .no_proxy()
            .build()
            .unwrap();
        c.get(url).send().await.unwrap();
        let headers = reader.join().unwrap().join("\n").to_ascii_lowercase();
        assert!(headers.contains(&format!("user-agent: {}", USER_AGENT.to_ascii_lowercase())));
        for field in ["cookie:", "referer:", "authorization:", "no-cache"] {
            assert!(!headers.contains(field));
        }
    }
}
