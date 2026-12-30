use super::{
    access::Transport,
    notes::{self, NotesCommand, NotesState},
    *,
};
use hc_cloud::gallery::catalog::{
    GalleryError, PageRequest, Photo, PhotoCatalog, Progress, ThumbnailSize,
};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::sync::mpsc;

mod albums;
#[cfg(windows)]
pub(super) mod cache;
mod original;
pub use original::GalleryVideo;
mod trash;
mod write;
const THUMB_BYTES: usize = 2 * 1024 * 1024;
const THUMB_BATCH: usize = 8;
const THUMB_SIDE: u32 = 384;
static NEXT_PHOTO_HANDLE: AtomicU64 = AtomicU64::new(1);

pub struct GalleryImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub struct GalleryPhoto {
    pub key: u64,
    pub name: String,
    pub taken: u64,
    pub info: hc_cloud::gallery::catalog::MediaInfo,
    pub video_seconds: Option<u32>,
}

pub struct GalleryPage {
    // The order is authoritative, including tombstones and moved items.
    // Only new or revised entries need to cross the thread boundary.
    pub albums: Vec<GalleryAlbum>,
    pub order: Vec<u64>,
    pub append: bool,
    pub photos: Vec<GalleryPhoto>,
    pub has_next: bool,
    // Signal additional indexed data without overwriting an operation on the watch channel.
    pub next_ready: Option<Arc<AtomicBool>>,
}

#[derive(Clone)]
pub struct GalleryAlbum {
    pub id: String,
    pub name: String,
    pub count: usize,
    pub cover: Option<u64>,
}

#[derive(Default, PartialEq, Eq)]
pub enum GalleryFilter {
    #[default]
    All,
    Albums,
    Videos,
    Album(String),
    Trash,
}

impl GalleryFilter {
    fn includes(&self, photo: &Photo) -> bool {
        match self {
            Self::All | Self::Albums => true,
            Self::Videos => photo.video_seconds().is_some(),
            Self::Album(id) => photo.album_id() == id,
            Self::Trash => false,
        }
    }
}

pub enum GalleryOperation {
    Thumbnails(Vec<(u64, Option<GalleryImage>)>),
    NextFailed,
    EndOfAvailablePages,
    Preview {
        key: u64,
        image: GalleryImage,
    },
    Video {
        key: u64,
        source: Arc<GalleryVideo>,
    },
    Saved,
    AlbumCreated,
    AddedToAlbum,
    Recovered(u64),
    Deleted(u64),
    Uploaded {
        page: Arc<GalleryPage>,
        key: u64,
        duplicate: bool,
    },
    Error(&'static str),
}

#[derive(Clone, Default)]
pub enum GalleryState {
    #[default]
    SignedOut,
    Ready,
    Loading,
    Page(Arc<GalleryPage>),
    Operation(Arc<GalleryOperation>),
    Notes(Arc<NotesState>),
    Error(&'static str),
}

impl std::fmt::Debug for GalleryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::SignedOut => "SignedOut",
            Self::Ready => "Ready",
            Self::Loading => "Loading",
            Self::Page(_) => "Page",
            Self::Operation(_) => "Operation",
            Self::Notes(_) => "Notes",
            Self::Error(_) => "Error",
        })
    }
}

impl PartialEq for GalleryState {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::SignedOut, Self::SignedOut)
            | (Self::Ready, Self::Ready)
            | (Self::Loading, Self::Loading) => true,
            (Self::Page(a), Self::Page(b)) => Arc::ptr_eq(a, b),
            (Self::Operation(a), Self::Operation(b)) => Arc::ptr_eq(a, b),
            (Self::Notes(a), Self::Notes(b)) => Arc::ptr_eq(a, b),
            (Self::Error(a), Self::Error(b)) => a == b,
            _ => false,
        }
    }
}
impl Eq for GalleryState {}

pub enum GalleryCommand {
    Refresh,
    Next,
    Browse(GalleryFilter),
    CreateAlbum(String),
    AddToAlbum(u64, String),
    Recover(u64),
    Thumbnails(Vec<u64>),
    Preview(u64),
    Play(u64),
    Download { key: u64, directory: PathBuf },
    Delete(u64),
    Import(PathBuf),
    Notes(NotesCommand),
}

pub struct GalleryLink {
    commands: mpsc::Sender<GalleryCommand>,
    note_commands: mpsc::Sender<NotesCommand>,
    states: watch::Receiver<GalleryState>,
    note_states: watch::Receiver<Option<Arc<NotesState>>>,
    note_images: mpsc::Receiver<Arc<NotesState>>,
}
impl GalleryLink {
    pub fn send(&self, cmd: GalleryCommand) -> bool {
        match cmd {
            GalleryCommand::Notes(order) => self.note_commands.try_send(order).is_ok(),
            other => self.commands.try_send(other).is_ok(),
        }
    }

    pub fn available(&self) -> bool {
        !matches!(*self.states.borrow(), GalleryState::SignedOut)
    }

    pub async fn next_update(&mut self) -> GalleryState {
        tokio::select! {
            biased;
            Ok(()) = self.states.changed() => self.states.borrow_and_update().clone(),
            Ok(()) = self.note_states.changed() => GalleryState::Notes(
                self.note_states.borrow_and_update().clone().expect("note change has a value")
            ),
            Some(image) = self.note_images.recv() => GalleryState::Notes(image),
            else => std::future::pending().await,
        }
    }
}

pub fn connect(
    tx: watch::Sender<Status>,
    stop: watch::Receiver<bool>,
    root: PathBuf,
    account_root: PathBuf,
    allow_scan: bool,
) -> (GalleryLink, find::FindLink) {
    let (find_link, find) = find::channel();
    let (note_commands, note_pending) = mpsc::channel(1);
    let (commands, pending) = mpsc::channel(1);
    let (status, states) = watch::channel(GalleryState::SignedOut);
    let (note_status, note_states) = watch::channel(None);
    let (note_image_results, note_images) = mpsc::channel(4);
    tokio::spawn(super::run_gallery_login(
        tx,
        stop,
        Some(Channel {
            pending,
            note_pending,
            find,
            status,
            note_status,
            note_image_results,
            root,
            account_root,
            allow_scan,
        }),
    ));
    (
        GalleryLink {
            commands,
            note_commands,
            states,
            note_states,
            note_images,
        },
        find_link,
    )
}

pub(super) struct Channel {
    pub(super) find: find::Channel,
    note_pending: mpsc::Receiver<NotesCommand>,
    pending: mpsc::Receiver<GalleryCommand>,
    status: watch::Sender<GalleryState>,
    note_status: watch::Sender<Option<Arc<NotesState>>>,
    note_image_results: mpsc::Sender<Arc<NotesState>>,
    root: PathBuf,
    pub(super) account_root: PathBuf,
    pub(super) allow_scan: bool,
}

impl Channel {
    pub(super) fn begin_loading(&self) {
        self.status.send_replace(GalleryState::Loading);
    }
}

pub(super) fn media_url(raw: &str) -> Option<Url> {
    if raw.len() > 8192 || !raw.is_ascii() || raw.bytes().any(|c| c <= b' ' || c == b'\\') {
        return None;
    }
    let u = Url::parse(raw).ok()?;
    let host = u.domain()?;
    let allowed = ["mi.com", "xiaomi.com", "xiaomi.net", "mi-img.com"]
        .iter()
        .any(|root| {
            host == *root
                || host
                    .strip_suffix(root)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        });
    (allowed
        && u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && u.fragment().is_none())
    .then_some(u)
}

async fn fetch_thumbnail(client: Client, url: Url) -> Option<Vec<u8>> {
    let mut response = client.get(url).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|n| n > THUMB_BYTES as u64)
    {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > THUMB_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

struct Reader {
    catalog: PhotoCatalog,
    filter: GalleryFilter,
    selection: HashMap<u64, Photo>,
    more: bool,
    media: Client,
}

impl Reader {
    fn has_album(&self, id: &str) -> bool {
        matches!(id, "1" | "2") || self.catalog.albums().contains_key(id)
    }

    async fn read(
        &mut self,
        scope: &SessionClient,
        transport: &Transport,
        cmd: GalleryCommand,
        opening: bool,
    ) -> Result<GalleryPage> {
        let append = match cmd {
            GalleryCommand::Browse(filter) => {
                self.filter = filter;
                self.selection.clear();
                if self.catalog.request().sync_tag() != "0" || self.more {
                    scope.verify_privacy(transport).await?;
                    return Ok(self.timeline(false));
                }
                false
            }
            GalleryCommand::Refresh => {
                // A completed syncTag is also the start of the next delta.
                // A refresh during the first scan should not discard prior pages.
                self.selection.clear();
                false
            }
            GalleryCommand::Next if self.more => true,
            _ => return Err(Failure::Invalid),
        };
        let request = self.catalog.request();
        let mut delays = [300, 900].into_iter();
        loop {
            // Only the initial index GET may lag behind a newly verified login.
            // Never retry an explicit privacy refusal or a security challenge.
            let result = match scope.verify_privacy_status(transport, opening).await {
                Ok(()) => scope
                    .gallery_page(transport, &request)
                    .await
                    .and_then(|bytes| self.apply_page(scope, &request, &bytes)),
                Err(error @ (Failure::Network | Failure::CloudUnavailable)) => Err(error),
                Err(error) => return Err(error),
            };
            if opening
                && matches!(
                    result,
                    Err(Failure::Denied | Failure::Network | Failure::CloudUnavailable)
                )
                && let Some(delay) = delays.next()
            {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                continue;
            }
            result?;
            return Ok(self.timeline(append));
        }
    }

    fn apply_page(
        &mut self,
        scope: &SessionClient,
        request: &PageRequest,
        bytes: &[u8],
    ) -> Result<()> {
        let progress = self
            .catalog
            .apply_timeline(request, bytes)
            .map_err(|err| match err {
                GalleryError::AccessChanged => Failure::VerificationRequired,
                // Large replies skip the small error envelope check in send_envelope.
                GalleryError::Service(401) => {
                    scope.unauthorized.notify_one();
                    Failure::SessionExpired
                }
                GalleryError::Service(403) => Failure::Denied,
                _ => Failure::Invalid,
            })?;
        self.more = progress == Progress::More;
        Ok(())
    }

    fn timeline(&mut self, append: bool) -> GalleryPage {
        self.selection
            .retain(|_, item| self.catalog.is_current(item));
        let handles: HashMap<_, _> = self
            .selection
            .iter()
            .map(|(&key, item)| (item.id().to_owned(), key))
            .collect();
        // Cloud album names and empty albums come from the same cursor as
        // media. The two built-in albums need not have a group record.
        let mut albums = self.catalog.albums().clone();
        albums.insert("1".into(), "相机".into());
        albums.insert("2".into(), "截屏".into());
        let mut albums: std::collections::BTreeMap<_, _> = albums
            .into_iter()
            .map(|(id, name)| {
                (
                    id.clone(),
                    GalleryAlbum {
                        id,
                        name,
                        count: 0,
                        cover: None,
                    },
                )
            })
            .collect();
        let mut photos = Vec::new();
        let order = self
            .catalog
            .newest_first()
            .into_iter()
            .filter(|item| self.filter.includes(item))
            .filter(|item| {
                if self.filter != GalleryFilter::Albums {
                    return true;
                }
                let Some(album) = albums.get_mut(item.album_id()) else {
                    return false;
                };
                album.count += 1;
                album.count == 1
            })
            .map(|item| {
                if let Some(&key) = handles.get(item.id()) {
                    return key;
                }
                let key = NEXT_PHOTO_HANDLE.fetch_add(1, Ordering::Relaxed);
                self.selection.insert(key, item.clone());
                photos.push(GalleryPhoto {
                    key,
                    taken: item.display_time(),
                    info: item.info().clone(),
                    video_seconds: item.video_seconds(),
                    name: item
                        .file_name()
                        .filter(|n| !n.trim().is_empty())
                        .map(|n| n.chars().filter(|c| !c.is_control()).take(160).collect())
                        .unwrap_or_else(|| "照片".to_owned()),
                });
                key
            })
            .collect::<Vec<_>>();
        for key in &order {
            let item = &self.selection[key];
            if let Some(album) = albums.get_mut(item.album_id()) {
                if self.filter != GalleryFilter::Albums {
                    album.count += 1;
                }
                album.cover.get_or_insert(*key);
            }
        }
        if self.filter == GalleryFilter::Albums {
            let covers: std::collections::HashSet<_> = order.iter().copied().collect();
            self.selection.retain(|key, _| covers.contains(key));
        }
        GalleryPage {
            albums: albums.into_values().collect(),
            photos,
            order,
            append,
            has_next: self.more,
            next_ready: self.more.then(|| Arc::new(AtomicBool::new(false))),
        }
    }

    fn cached_thumbnail(&mut self, key: u64) -> Option<GalleryImage> {
        let thumb = self.catalog.thumbnail(self.selection.get(&key)?)?;
        let mut pixels =
            image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.bgra.to_vec())?;
        let side = thumb.width.max(thumb.height);
        if side > THUMB_SIDE {
            pixels = image::imageops::thumbnail(
                &pixels,
                (THUMB_SIDE * thumb.width / side).max(1),
                (THUMB_SIDE * thumb.height / side).max(1),
            );
        }
        Some(GalleryImage {
            width: pixels.width(),
            height: pixels.height(),
            bgra: pixels.into_raw(),
        })
    }

    // Only fetch visible rows and a small margin, with at most four requests
    // in parallel. The media client carries no cloud credentials.
    async fn thumbnails(&mut self, keys: &[u64]) -> GalleryOperation {
        let mut results = Vec::new();
        for batch in keys[..keys.len().min(THUMB_BATCH)].chunks(4) {
            let mut active = tokio::task::JoinSet::new();
            for &key in batch {
                if let Some(thumb) = self.cached_thumbnail(key) {
                    results.push((key, Some(thumb)));
                } else if let Some(url) = self
                    .selection
                    .get(&key)
                    .and_then(|item| item.thumbnail_url(ThumbnailSize::Small))
                    .and_then(media_url)
                {
                    let client = self.media.clone();
                    active.spawn(async move { (key, fetch_thumbnail(client, url).await) });
                } else {
                    results.push((key, None));
                }
            }
            while let Some(job) = active.join_next().await {
                if let Ok((key, bytes)) = job {
                    if let (Some(entry), Some(bytes)) = (self.selection.get(&key), bytes) {
                        let _ = self.catalog.put_thumbnail(entry, &bytes);
                    }
                    results.push((key, self.cached_thumbnail(key)));
                }
            }
        }
        GalleryOperation::Thumbnails(results)
    }

    async fn operate(
        &mut self,
        scope: &SessionClient,
        transport: &Transport,
        command: GalleryCommand,
    ) -> std::result::Result<GalleryOperation, original::Error> {
        let current = |key| {
            self.selection
                .get(&key)
                .filter(|p| self.catalog.is_current(p))
                .ok_or(original::Error::Metadata)
        };
        match command {
            GalleryCommand::CreateAlbum(name) => {
                if self.catalog.albums().values().any(|n| n == name.trim()) {
                    return Ok(GalleryOperation::Error("已存在同名相册"));
                }
                albums::create(scope, transport, &name).await?;
                Ok(GalleryOperation::AlbumCreated)
            }
            GalleryCommand::AddToAlbum(key, id) => {
                let photo = current(key)?;
                if !self.has_album(&id) || photo.album_id() == id {
                    return Ok(GalleryOperation::Error("请选择其他相册"));
                }
                albums::add(scope, transport, photo, &id).await?;
                Ok(GalleryOperation::AddedToAlbum)
            }
            GalleryCommand::Thumbnails(keys) => Ok(self.thumbnails(&keys).await),
            GalleryCommand::Preview(key) => {
                let image = original::preview(scope, transport, &self.media, current(key)?).await?;
                println!("micloud stage=original_preview result=verified");
                Ok(GalleryOperation::Preview { key, image })
            }
            GalleryCommand::Download { key, directory } => {
                original::download(scope, transport, &self.media, current(key)?, &directory)
                    .await?;
                println!("micloud stage=original_download result=verified");
                Ok(GalleryOperation::Saved)
            }
            GalleryCommand::Delete(key) => {
                write::delete(scope, transport, current(key)?).await?;
                if let Some(item) = self.selection.remove(&key) {
                    self.catalog.remove_current(&item);
                }
                Ok(GalleryOperation::Deleted(key))
            }
            GalleryCommand::Import(path) => {
                let album = match &self.filter {
                    GalleryFilter::All => "1",
                    GalleryFilter::Album(id) if self.has_album(id) => id,
                    _ => return Err(original::Error::Metadata),
                };
                let upload = match write::upload(scope, transport, &self.media, &path, album).await
                {
                    Ok(upload) => upload,
                    Err(e) if e.invalidates_access() => return Err(e),
                    Err(e) => {
                        return Ok(GalleryOperation::Error(match e {
                            original::Error::Storage => "无法读取照片，请检查文件和临时目录",
                            original::Error::Format => {
                                "请选择 128 MiB 以内的 JPG、PNG 或 WebP 照片"
                            }
                            original::Error::Service(Failure::Network) => {
                                "上传时网络异常，请刷新相册后重试"
                            }
                            _ => "未能确认上传结果，请刷新云相册",
                        }));
                    }
                };
                scope.verify_privacy(transport).await?;
                let recorded = self
                    .catalog
                    .record_upload(&upload.content, &upload.id, upload.size, &upload.checksum)
                    .is_ok();
                // A duplicate response may contain only an ID. A known, matching
                // server row can still be located, but no local-only row is added.
                let existing = self.selection.iter().find_map(|(&key, item)| {
                    (self.catalog.is_current(item)
                        && item.id() == upload.id
                        && item.file_size() == Some(upload.size)
                        && item
                            .checksum()
                            .is_some_and(|s| s.eq_ignore_ascii_case(&upload.checksum)))
                    .then_some(key)
                });
                if !recorded && existing.is_none() {
                    return Ok(GalleryOperation::Error(if upload.duplicate {
                        "云端报告照片重复，暂时无法定位，请刷新相册"
                    } else {
                        "未能核实云端照片，请刷新相册确认"
                    }));
                }
                let page = Arc::new(self.timeline(true));
                let key = self
                    .selection
                    .iter()
                    .find_map(|(&key, photo)| (photo.id() == upload.id).then_some(key))
                    .ok_or(original::Error::Metadata)?;
                Ok(GalleryOperation::Uploaded {
                    page,
                    key,
                    duplicate: upload.duplicate || existing.is_some(),
                })
            }
            _ => Err(original::Error::Metadata),
        }
    }
}

fn read_failure(err: Failure) -> &'static str {
    match err {
        Failure::VerificationRequired => "小米云服务要求额外验证。",
        Failure::Denied => "相册权限或云隐私授权未通过。",
        Failure::Invalid => "云相册返回的数据无法读取。",
        _ => "暂时无法读取云相册，请刷新重试。",
    }
}

// Renewal is owned by the login task. A replacement may have been published
// while the old request was in flight, so compare the grants before waiting.
async fn renewed_after(
    current: &watch::Receiver<super::renewal::Grant>,
    used: &super::renewal::Grant,
) -> bool {
    let mut updates = current.clone();
    let replacement = updates.wait_for(|grant| !Arc::ptr_eq(grant, used));
    matches!(
        tokio::time::timeout(Duration::from_secs(10), replacement).await,
        Ok(Ok(_))
    )
}

// A cursor is sequential. Keep one read in flight during idle time. Never
// hold the foreground command queue while waiting on another metadata page.
async fn prefetch(
    grant: super::renewal::Grant,
    cursor: PageRequest,
) -> Result<(super::renewal::Grant, PageRequest, Zeroizing<Vec<u8>>)> {
    let (scope, transport) = grant.as_ref();
    scope.verify_privacy(transport).await?;
    let data = scope.gallery_page(transport, &cursor).await?;
    Ok((grant, cursor, data))
}

pub(super) async fn serve(
    current: watch::Receiver<super::renewal::Grant>,
    account: uuid::Uuid,
    channel: Channel,
    account_client: Option<AccountContext>,
    stop: watch::Receiver<bool>,
) {
    let Channel {
        mut pending,
        mut note_pending,
        find,
        account_root,
        status: updates,
        note_status,
        note_image_results,
        root,
        ..
    } = channel;
    // Each service performs one read on activation, independent of the visible page.
    // No writes or active location requests are part of this initial refresh.
    let sync_notes = async {
        let mut notes = notes::Reader::new(root, account);
        let mut next = Some(NotesCommand::Pull);
        while let Some(cmd) = match next.take() {
            Some(cmd) => Some(cmd),
            None => note_pending.recv().await,
        } {
            let image = cmd.is_image_request();
            if !image {
                note_status.send_replace(Some(Arc::new(NotesState::Loading)));
            }
            // Pin one verified pair for the entire operation, including uploads.
            let grant = current.borrow().clone();
            let result = notes.handle(&grant.0, &grant.1, cmd).await;
            if image {
                if note_image_results.send(Arc::new(result)).await.is_err() {
                    break;
                }
                continue;
            }
            if matches!(result, NotesState::Error(_) | NotesState::AccessRequired(_)) {
                println!("micloud stage=notes_view result=unavailable");
            }
            note_status.send_replace(Some(Arc::new(result)));
        }
    };
    let playback_stop = stop.clone();
    let sync_photos = async {
        let Ok(media) = Client::builder()
            .https_only(true)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(3))
            .build()
        else {
            updates.send_replace(GalleryState::Error("无法启动相册读取。"));
            return;
        };
        let mut reader = Reader {
            catalog: PhotoCatalog::default(),
            filter: GalleryFilter::All,
            selection: HashMap::new(),
            more: false,
            media,
        };
        #[cfg(windows)]
        let mut cache_grant = current.borrow().clone();
        #[cfg(windows)]
        let mut cache = cache::Cache::new(&account_root, account, &cache_grant.1);
        #[cfg(windows)]
        let restored = cache.load();
        #[cfg(not(windows))]
        let restored: Option<PhotoCatalog> = None;
        let mut resuming = restored.is_some();
        if let Some(index) = restored {
            reader.catalog = index;
        }
        let mut opening = true;
        let mut waited_for_renewal = false;
        let mut bin = trash::Bin::default();
        let mut scan = None;
        let mut ready: Option<Arc<AtomicBool>> = None;
        let mut ahead = false;
        let mut network_error = false;
        loop {
            let cmd = if opening {
                GalleryCommand::Refresh
            } else {
                if scan.is_none()
                    && reader.more
                    && !network_error
                    && reader.filter != GalleryFilter::Trash
                {
                    scan = Some(Box::pin(prefetch(
                        current.borrow().clone(),
                        reader.catalog.request(),
                    )));
                }
                tokio::select! {
                    biased;
                    cmd = pending.recv() => match cmd { Some(cmd) => cmd, None => break },
                    result = async { scan.as_mut().unwrap().await }, if scan.is_some() => {
                        scan = None;
                        match result.and_then(|(grant, request, data)| reader.apply_page(&grant.0, &request, &data)) {
                            Ok(()) => {
                                ahead = true;
                                #[cfg(windows)]
                                if !reader.more {
                                    let _ = cache.save(&reader.catalog);
                                }
                            },
                            Err(Failure::Network) => network_error = true,
                            Err(err) => {
                                #[cfg(windows)]
                                cache.reset();
                                reader.catalog.clear();
                                reader.selection.clear();
                                reader.more = false;
                                ahead = false;
                                ready = None;
                                updates.send_replace(GalleryState::Error(read_failure(err)));
                            }
                        }
                        if let Some(flag) = &ready { flag.store(true, Ordering::Release); }
                        continue;
                    }
                }
            };
            let grant = current.borrow().clone();
            let (scope, transport) = grant.as_ref();
            #[cfg(windows)]
            if !Arc::ptr_eq(&cache_grant, &grant) {
                cache = cache::Cache::new(&account_root, account, transport);
                cache_grant = grant.clone();
            }
            if matches!(
                cmd,
                GalleryCommand::Refresh | GalleryCommand::Browse(GalleryFilter::Trash)
            ) {
                scan = None;
                ready = None;
                ahead = false;
                network_error = false;
            }
            if let GalleryCommand::Browse(filter) = &cmd {
                bin.clear();
                if matches!(filter, GalleryFilter::Trash) {
                    reader.filter = GalleryFilter::Trash;
                    reader.selection.clear();
                }
            }
            if reader.filter == GalleryFilter::Trash
                && !matches!(cmd, GalleryCommand::Play(_))
                && !matches!(&cmd, GalleryCommand::Browse(filter) if *filter != GalleryFilter::Trash)
            {
                let append = matches!(cmd, GalleryCommand::Next);
                let loading = matches!(cmd, GalleryCommand::Refresh | GalleryCommand::Browse(_));
                if loading {
                    updates.send_replace(GalleryState::Loading);
                }
                let result = match cmd {
                    GalleryCommand::Refresh | GalleryCommand::Next | GalleryCommand::Browse(_) => {
                        bin.read(scope, transport, append)
                            .await
                            .map(|page| GalleryState::Page(Arc::new(page)))
                    }
                    GalleryCommand::Thumbnails(keys) => Ok(GalleryState::Operation(Arc::new(
                        bin.thumbnails(&reader.media, &keys).await,
                    ))),
                    GalleryCommand::Recover(key) if bin.contains(key) => {
                        bin.recover(scope, transport, key).await.map(|()| {
                            #[cfg(windows)]
                            cache.reset();
                            reader.catalog.clear();
                            reader.more = false;
                            GalleryState::Operation(Arc::new(GalleryOperation::Recovered(key)))
                        })
                    }
                    _ => Err(original::Error::Metadata),
                };
                let state = match result {
                    Ok(state) => state,
                    Err(error) if error.invalidates_access() => {
                        bin.clear();
                        #[cfg(windows)]
                        cache.reset();
                        reader.catalog.clear();
                        reader.more = false;
                        GalleryState::Error(error.message())
                    }
                    Err(original::Error::Service(Failure::Network)) if append => {
                        GalleryState::Operation(Arc::new(GalleryOperation::NextFailed))
                    }
                    Err(_) if append => {
                        GalleryState::Operation(Arc::new(GalleryOperation::EndOfAvailablePages))
                    }
                    Err(_) if loading => GalleryState::Error("暂时无法读取最近删除，请刷新重试"),
                    Err(_) => GalleryState::Operation(Arc::new(GalleryOperation::Error(
                        "未能确认恢复结果，请刷新后查看",
                    ))),
                };
                updates.send_replace(state);
                continue;
            }
            if !matches!(
                cmd,
                GalleryCommand::Refresh | GalleryCommand::Next | GalleryCommand::Browse(_)
            ) {
                let failure = match &cmd {
                    GalleryCommand::Play(_) => Some("无法读取云端视频，请刷新后重试"),
                    GalleryCommand::CreateAlbum(_) => Some("未能确认相册创建结果，请刷新相册"),
                    GalleryCommand::AddToAlbum(..) => Some("未能确认添加结果，请刷新目标相册"),
                    _ => None,
                };
                let operation = if let GalleryCommand::Play(key) = cmd {
                    let video = if reader.filter == GalleryFilter::Trash {
                        bin.video(key)
                    } else {
                        reader
                            .selection
                            .get(&key)
                            .filter(|photo| {
                                photo.video_seconds().is_some() && reader.catalog.is_current(photo)
                            })
                            .ok_or(original::Error::Metadata)
                            .and_then(|photo| {
                                original::Original::video(
                                    photo.id(),
                                    photo.file_name().unwrap_or_default(),
                                    photo.file_size(),
                                    photo.checksum(),
                                )
                            })
                    };
                    match video {
                        Ok(info) => original::video(
                            scope,
                            transport,
                            &reader.media,
                            info,
                            playback_stop.clone(),
                        )
                        .await
                        .map(|video| GalleryOperation::Video {
                            key,
                            source: Arc::new(video),
                        }),
                        Err(error) => Err(error),
                    }
                } else {
                    reader.operate(scope, transport, cmd).await
                };
                let result = match operation {
                    Ok(result) => {
                        if let GalleryOperation::Uploaded { page, .. } = &result {
                            ready = page.next_ready.clone();
                            ahead = false;
                            network_error = false;
                        }
                        GalleryState::Operation(Arc::new(result))
                    }
                    Err(error) if error.invalidates_access() => {
                        scan = None;
                        bin.clear();
                        ready = None;
                        ahead = false;
                        network_error = false;
                        reader.selection.clear();
                        #[cfg(windows)]
                        cache.reset();
                        reader.catalog.clear();
                        reader.more = false;
                        GalleryState::Error(error.message())
                    }
                    Err(error) => GalleryState::Operation(Arc::new(GalleryOperation::Error(
                        failure.unwrap_or_else(|| error.message()),
                    ))),
                };
                updates.send_replace(result);
                continue;
            }
            let append = matches!(cmd, GalleryCommand::Next);
            if !append && !opening {
                updates.send_replace(GalleryState::Loading);
            }
            #[cfg(windows)]
            let previous = matches!(cmd, GalleryCommand::Refresh).then(|| reader.catalog.request());
            let mut read = if append && ahead {
                Ok(reader.timeline(true))
            } else if append && network_error {
                network_error = false;
                Err(Failure::Network)
            } else {
                if append {
                    scan = None;
                }
                reader.read(scope, transport, cmd, opening).await
            };
            if resuming {
                // Do not publish an old snapshot before a complete authorized
                // delta. A reset cursor or long backlog falls back to a fresh scan.
                resuming = false;
                if matches!(&read, Err(Failure::Invalid))
                    || read.as_ref().is_ok_and(|page| page.has_next)
                {
                    #[cfg(windows)]
                    cache.reset();
                    reader.catalog.clear();
                    reader.more = false;
                    read = reader
                        .read(scope, transport, GalleryCommand::Refresh, opening)
                        .await;
                }
            }
            if opening
                && !waited_for_renewal
                && matches!(&read, Err(Failure::SessionExpired))
                && renewed_after(&current, &grant).await
            {
                // A cached cursor belongs to the old grant. Restart from a clean
                // index without publishing an error or any unverified entries.
                waited_for_renewal = true;
                reader.catalog.clear();
                reader.selection.clear();
                reader.more = false;
                continue;
            }
            opening = false;
            let result = match read {
                Ok(page) => {
                    #[cfg(windows)]
                    if !page.has_next
                        && previous.is_some_and(|cursor| {
                            let next = reader.catalog.request();
                            cursor.sync_tag() != next.sync_tag()
                                || cursor.sync_extra_info() != next.sync_extra_info()
                        })
                    {
                        let _ = cache.save(&reader.catalog);
                    }
                    ready = page.next_ready.clone();
                    ahead = false;
                    network_error = false;
                    GalleryState::Page(Arc::new(page))
                }
                Err(Failure::Network) if append => {
                    GalleryState::Operation(Arc::new(GalleryOperation::NextFailed))
                }
                Err(err) => {
                    #[cfg(windows)]
                    if !matches!(err, Failure::Network) {
                        cache.reset();
                    }
                    reader.more = false;
                    reader.catalog.clear();
                    reader.selection.clear();
                    scan = None;
                    ready = None;
                    ahead = false;
                    network_error = false;
                    GalleryState::Error(read_failure(err))
                }
            };
            updates.send_replace(result);
        }
    };
    tokio::join!(
        sync_photos,
        sync_notes,
        find::run(
            find,
            account,
            account_client,
            stop,
            vault::Vault::for_root(&account_root)
        )
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIVACY: (&str, &[u8]) = ("privacy", br#"{"code":0,"data":{"status":"on"}}"#);
    const FORBIDDEN: (&str, &[u8]) = ("gallery", br#"{"code":403}"#);
    const PAGE: (&str, &[u8]) = (
        "gallery",
        br#"{"code":0,"data":{"syncTag":"1","lastPage":true,"content":[{"id":"1","type":"image","groupId":1,"status":"custom"}]}}"#,
    );

    fn fixture_grant() -> renewal::Grant {
        let session = SessionClient {
            client: Client::new(),
            jar: Arc::new(vault::SessionJar::new(Service::Cloud)),
            unauthorized: Default::default(),
        };
        let key = SessionSecret(Zeroizing::new(STANDARD.encode([5u8; 16])));
        Arc::new((session, Transport::new(key).unwrap()))
    }

    async fn refresh_with(
        grant: &renewal::Grant,
        opening: bool,
        replies: &[(&'static str, &'static [u8])],
    ) -> Result<GalleryPage> {
        let mut reader = Reader {
            catalog: PhotoCatalog::default(),
            filter: GalleryFilter::All,
            selection: HashMap::new(),
            more: false,
            media: grant.0.client.clone(),
        };
        let queue = std::cell::RefCell::new(replies.iter().copied().collect());
        access::GET_REPLIES
            .scope(queue, async {
                let result = reader
                    .read(&grant.0, &grant.1, GalleryCommand::Refresh, opening)
                    .await;
                access::GET_REPLIES.with(|queue| assert!(queue.borrow().is_empty()));
                result
            })
            .await
    }

    #[tokio::test]
    async fn opening_rechecks_incomplete_privacy_and_transient_gallery_denial() {
        let incomplete: (&str, &[u8]) = ("privacy", br#"{"code":0,"data":{}}"#);
        let page = refresh_with(
            &fixture_grant(),
            true,
            &[incomplete, PRIVACY, FORBIDDEN, PRIVACY, PAGE],
        )
        .await
        .unwrap();
        assert_eq!(page.photos.len(), 1);
        assert!(!page.has_next);
    }

    #[tokio::test]
    async fn opening_stops_on_privacy_refusal_or_additional_verification() {
        let grant = fixture_grant();
        let denied = refresh_with(
            &grant,
            true,
            &[("privacy", br#"{"code":0,"data":{"status":"off"}}"#)],
        )
        .await;
        assert!(matches!(denied, Err(Failure::Denied)));
        let challenge =
            refresh_with(&grant, true, &[PRIVACY, ("gallery", br#"{"code":11009}"#)]).await;
        assert!(matches!(challenge, Err(Failure::VerificationRequired)));
    }

    #[tokio::test]
    async fn opening_retries_are_bounded_and_manual_refresh_does_not_repeat() {
        let grant = fixture_grant();
        let attempt = [PRIVACY, FORBIDDEN];
        assert!(matches!(
            refresh_with(&grant, true, &attempt.repeat(3)).await,
            Err(Failure::Denied)
        ));
        assert!(matches!(
            refresh_with(&grant, false, &attempt).await,
            Err(Failure::Denied)
        ));
    }

    #[tokio::test]
    async fn expired_index_signals_renewal_and_accepts_an_already_replaced_grant() {
        let grant = fixture_grant();
        let (tx, rx) = watch::channel(grant.clone());
        let expired = refresh_with(&grant, true, &[PRIVACY, ("gallery", br#"{"code":401}"#)]).await;
        assert!(matches!(expired, Err(Failure::SessionExpired)));
        tokio::time::timeout(Duration::from_secs(1), grant.0.unauthorized.notified())
            .await
            .unwrap();
        tx.send_replace(fixture_grant());
        assert!(renewed_after(&rx, &grant).await);
        let latest = rx.borrow().clone();
        drop(tx);
        assert!(!renewed_after(&rx, &latest).await);
    }

    #[test]
    fn switching_between_albums_and_videos_never_exposes_stale_handles() {
        let mut reader = Reader {
            catalog: PhotoCatalog::default(),
            filter: GalleryFilter::All,
            selection: HashMap::new(),
            more: false,
            media: Client::new(),
        };
        let data = br#"{"code":0,"data":{"syncTag":"1","lastPage":true,"content":[
            {"id":"301","type":"group","fileName":"Trips","status":"custom","groupId":0},
            {"id":"11","type":"video","duration":13,"sortTime":20,"groupId":"301","status":"custom"},
            {"id":"12","type":"image","groupId":"301","status":"custom"},
            {"id":"13","type":"image","groupId":"1","status":"custom"}
        ]}}"#;
        reader
            .catalog
            .apply_timeline(&reader.catalog.request(), data)
            .unwrap();
        let all = reader.timeline(false);
        let trips = all.albums.iter().find(|a| a.name == "Trips").unwrap();
        assert_eq!(trips.count, 2);
        assert_eq!(trips.cover, all.order.first().copied());
        reader.selection.clear();
        reader.filter = GalleryFilter::Albums;
        let index = reader.timeline(false);
        assert_eq!(index.order.len(), 2);
        assert_eq!(reader.selection.len(), 2);
        let entry = index.albums.iter().find(|a| a.name == "Trips").unwrap();
        assert_eq!(entry.count, 2);
        assert_eq!(reader.selection[&entry.cover.unwrap()].id(), "11");
        let index_update = reader.timeline(true);
        assert_eq!(index.order, index_update.order);
        assert!(index_update.photos.is_empty());
        reader.selection.clear();
        reader.filter = GalleryFilter::Videos;
        let videos = reader.timeline(false);
        assert_eq!(videos.photos.len(), 1);
        assert_eq!(videos.photos[0].video_seconds, Some(13));
        assert!(
            all.order
                .iter()
                .all(|key| !reader.selection.contains_key(key))
        );
        reader.selection.clear();
        reader.filter = GalleryFilter::Album(trips.id.clone());
        assert_eq!(reader.timeline(false).order.len(), 2);
        assert_eq!(reader.timeline(true).photos.len(), 0);
    }
    #[test]
    fn timeline_appends_pages_without_losing_earlier_selection_or_reviving_deleted_items() {
        use serde_json::json;
        let mut reader = Reader {
            catalog: PhotoCatalog::default(),
            filter: GalleryFilter::All,
            selection: HashMap::new(),
            more: true,
            media: Client::new(),
        };
        let row = |id: u64| {
            json!({"id":id, "type":"image", "status":"custom",
            "groupId":1, "sortTime":id})
        };
        let mut apply = |tag: u64, rows: Vec<serde_json::Value>, last: bool| {
            let data = serde_json::to_vec(&json!({"code":0,"data":{
                "syncTag":tag,"syncExtraInfo":"","lastPage":last,"content":rows
            }}))
            .unwrap();
            reader.more = reader
                .catalog
                .apply_timeline(&reader.catalog.request(), &data)
                .unwrap()
                == Progress::More;
            reader.timeline(tag != 1)
        };
        let first = apply(1, (25..49).map(row).collect(), false);
        assert_eq!(first.order.len(), 24);
        let second = apply(2, (1..25).map(row).collect(), false);
        assert!(second.append && second.has_next);
        assert_eq!(second.order[..24], first.order);
        assert_eq!(second.photos.len(), 24);
        let mut hidden = row(25);
        hidden["isHidden"] = json!(true);
        let third = apply(3, vec![hidden, row(1), row(50)], true);
        assert!(!third.has_next);
        assert_eq!(third.order.len(), 48);
        assert_eq!(third.order[1], first.order[0]);
        assert!(!third.order.contains(&first.order[23]));
        assert!(!third.order.contains(&second.order[47]));
        let key = first.order[0];
        let old = reader.selection.remove(&key).unwrap();
        assert_eq!(old.id(), "48");
        reader.catalog.remove_current(&old);
        let updated = reader.timeline(true);
        assert_eq!(updated.order.len(), 47);
        assert!(!updated.order.contains(&key));
    }

    #[test]
    fn photo_backpressure_cannot_block_notes_or_drop_their_result() {
        let (commands, _pending) = mpsc::channel(1);
        let (note_commands, mut notes) = mpsc::channel(1);
        let (_tx, states) = watch::channel(GalleryState::Loading);
        let (_ntx, note_states) = watch::channel(None);
        let link = GalleryLink {
            commands,
            note_commands,
            states,
            note_states,
            note_images: mpsc::channel(1).1,
        };
        assert!(link.send(GalleryCommand::Refresh));
        assert!(!link.send(GalleryCommand::Next));
        assert!(link.send(GalleryCommand::Notes(NotesCommand::Pull)));
        assert!(matches!(notes.try_recv(), Ok(NotesCommand::Pull)));
    }
    #[tokio::test]
    async fn gallery_updates_do_not_overwrite_completed_note_sync() {
        let (commands, _) = mpsc::channel(1);
        let (gallery, states) = watch::channel(GalleryState::Ready);
        let (notes, note_states) = watch::channel(None);
        let mut link = GalleryLink {
            commands,
            note_commands: mpsc::channel(1).0,
            states,
            note_states,
            note_images: mpsc::channel(1).1,
        };
        notes.send_replace(Some(Arc::new(NotesState::Error("fixture"))));
        gallery.send_replace(GalleryState::Loading);
        assert!(matches!(link.next_update().await, GalleryState::Loading));
        assert!(
            matches!(link.next_update().await, GalleryState::Notes(state)
            if matches!(*state, NotesState::Error("fixture")))
        );
    }
}

#[cfg(all(windows, test))]
mod live;
