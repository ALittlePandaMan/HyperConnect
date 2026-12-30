use super::*;
mod details;
#[cfg(windows)]
mod player;
mod preview;
mod scopes;
use gpui::{Animation, AnimationExt, ImageSource, ObjectFit, RenderImage, img};
use hc_runtime::{GalleryAlbum, GalleryCommand, GalleryFilter, GalleryOperation, GalleryState};
use image::{Frame, RgbaImage};
use scopes::{AlbumMenu, Transfer};
use smallvec::smallvec;
use std::sync::Arc;

// GPUI paints image corners separately from the container background.
const THUMBNAIL_RADIUS: f32 = SM;
const GRID_GAP: f32 = 6.;
const GRID_INSET: f32 = 16.;

#[derive(Default)]
pub(super) struct GalleryView {
    enabled: bool,
    albums: Vec<GalleryAlbum>,
    album: Option<GalleryAlbum>,
    menu: Option<AlbumMenu>,
    transfers: std::collections::VecDeque<Transfer>,
    session: u64,
    busy: bool,
    background: bool,
    deferred: Option<AppCommand>,
    retry_at: Option<Instant>,
    visible: std::ops::Range<usize>,
    load_failed: bool,
    refreshing: bool,
    reveal: Option<u64>,
    photos: Vec<Photo>,
    preview: Option<usize>,
    details: bool,
    advance: bool,
    original: Option<Arc<RenderImage>>,
    video_pending: Option<u64>,
    #[cfg(windows)]
    player: Option<player::Player>,
    more: bool,
    next_ready: Option<Arc<std::sync::atomic::AtomicBool>>,
    checked: std::collections::BTreeSet<u64>,
}

struct Photo {
    key: u64,
    name: SharedString,
    date: Option<jiff::civil::Date>,
    taken: u64,
    info: hc_cloud::gallery::catalog::MediaInfo,
    video_seconds: Option<u32>,
    image: Option<Arc<RenderImage>>,
    attempted: bool,
}

impl GalleryView {
    pub(super) fn update(
        &mut self,
        state: GalleryState,
        window: &mut Window,
        cx: &mut Context<HyperConnectApp>,
    ) -> Option<&'static str> {
        self.complete_transfer(&state);
        self.background = false;
        self.busy = false;
        self.refreshing = false;
        if let GalleryState::Operation(operation) = state {
            return match &*operation {
                GalleryOperation::NextFailed => {
                    self.advance = false;
                    self.retry_at = Some(Instant::now() + Duration::from_secs(8));
                    Some("加载更多照片失败，稍后自动重试")
                }
                GalleryOperation::EndOfAvailablePages => {
                    self.more = false;
                    self.retry_at = None;
                    self.advance = false;
                    Some("未能加载剩余项目，请刷新后重试")
                }
                GalleryOperation::Thumbnails(batch) => {
                    for (key, result) in batch {
                        if let Some(photo) = self.photos.iter_mut().find(|p| p.key == *key) {
                            photo.attempted = true;
                            photo.image = result.as_ref().and_then(|image| {
                                Self::render_image(image.width, image.height, image.bgra.clone())
                            });
                        }
                    }
                    None
                }
                GalleryOperation::Preview { key, image } => {
                    if self.preview.is_some() && self.selection_key() == Some(*key) {
                        self.drop_original(window, cx);
                        self.original =
                            Self::render_image(image.width, image.height, image.bgra.clone());
                    }
                    None
                }
                GalleryOperation::Saved => Some("已保存到下载目录"),
                GalleryOperation::Video { key, source } => {
                    if self.video_pending.take() == Some(*key)
                        && self.preview.is_some()
                        && self.selection_key() == Some(*key)
                    {
                        #[cfg(windows)]
                        {
                            self.player = Some(player::Player::start(*key, source.clone(), false));
                        }
                        #[cfg(not(windows))]
                        {
                            let _ = source;
                            return Some("当前平台无法播放此视频");
                        }
                    } else {
                        source.cancel();
                    }
                    None
                }
                GalleryOperation::AlbumCreated | GalleryOperation::AddedToAlbum => {
                    self.menu = None;
                    self.deferred = Some(AppCommand::SyncGallery);
                    Some(if matches!(&*operation, GalleryOperation::AlbumCreated) {
                        "相册已创建"
                    } else {
                        "已添加到相册"
                    })
                }
                GalleryOperation::Deleted(key) | GalleryOperation::Recovered(key) => {
                    self.drop_original(window, cx);
                    self.preview = None;
                    self.stop_video();
                    self.checked.remove(key);
                    if let Some(index) = self.photos.iter().position(|photo| photo.key == *key)
                        && let Some(image) = self.photos.remove(index).image
                    {
                        cx.drop_image(image, Some(window));
                    }
                    Some(if matches!(&*operation, GalleryOperation::Recovered(_)) {
                        "已恢复到云相册"
                    } else {
                        "已移入最近删除"
                    })
                }
                GalleryOperation::Uploaded {
                    page,
                    key,
                    duplicate,
                } => {
                    self.update(GalleryState::Page(page.clone()), window, cx);
                    self.reveal = Some(*key);
                    self.checked.clear();
                    self.checked.insert(*key);
                    Some(if *duplicate {
                        "云相册中已有这张照片"
                    } else {
                        "照片已添加到云相册"
                    })
                }
                GalleryOperation::Error(reason) => {
                    self.video_pending = None;
                    self.advance = false;
                    Some(reason)
                }
            };
        }
        let append = matches!(&state, GalleryState::Page(page) if page.append);
        let preview_key = self
            .preview
            .and_then(|idx| self.photos.get(idx))
            .map(|p| p.key);
        self.retry_at = None;
        if matches!(state, GalleryState::Ready | GalleryState::SignedOut) {
            self.session = self.session.wrapping_add(1);
            self.transfers.clear();
            self.album = None;
        }
        if !append {
            self.menu = None;
            self.albums.clear();
            self.visible = 0..0;
            self.checked.clear();
            self.reveal = None;
            self.deferred = None;
        }
        self.preview = None;
        self.enabled = !matches!(state, GalleryState::SignedOut);
        self.busy = matches!(state, GalleryState::Loading);
        self.refreshing = self.busy;
        let mut notice = None;
        self.load_failed = false;
        self.more = false;
        self.next_ready = None;
        let mut entries: std::collections::HashMap<_, _> = self
            .photos
            .drain(..)
            .map(|photo| (photo.key, photo))
            .collect();
        match state {
            GalleryState::Page(page) => {
                self.more = page.has_next;
                self.next_ready = page.next_ready.clone();
                self.albums.clone_from(&page.albums);
                for photo in &page.photos {
                    entries.insert(
                        photo.key,
                        Photo {
                            key: photo.key,
                            name: photo.name.clone().into(),
                            date: media_date(photo.taken),
                            taken: photo.taken,
                            info: photo.info.clone(),
                            video_seconds: photo.video_seconds,
                            image: None,
                            attempted: false,
                        },
                    );
                }
                self.photos = page
                    .order
                    .iter()
                    .filter_map(|key| entries.remove(key))
                    .collect();
                if append {
                    self.preview = self.photos.iter().position(|p| Some(p.key) == preview_key);
                }
            }
            GalleryState::Error(reason) => {
                self.load_failed = true;
                notice = Some(reason);
            }
            _ => {}
        }
        if self.preview.is_none() {
            self.stop_video();
            self.advance = false;
            self.drop_original(window, cx);
        }
        for (_, photo) in entries {
            self.checked.remove(&photo.key);
            if let Some(image) = photo.image {
                cx.drop_image(image, Some(window));
            }
        }
        notice
    }

    fn page_ready(&self) -> bool {
        self.more
            && self.retry_at.is_none_or(|t| Instant::now() >= t)
            && self
                .next_ready
                .as_ref()
                .is_none_or(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    }

    fn click_tile(&mut self, key: u64) {
        if !self.checked.remove(&key) {
            self.checked.clear();
            self.checked.insert(key);
        }
    }

    pub(super) fn render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
        RgbaImage::from_raw(width, height, bgra)
            .map(|p| Arc::new(RenderImage::new(smallvec![Frame::new(p)])))
    }

    fn drop_original(&mut self, window: &mut Window, cx: &mut Context<HyperConnectApp>) {
        if let Some(image) = self.original.take() {
            cx.drop_image(image, Some(window));
        }
    }

    pub(super) fn selection_key(&self) -> Option<u64> {
        if let Some(index) = self.preview {
            return self.photos.get(index).map(|p| p.key);
        }
        if self.checked.len() != 1 {
            return None;
        }
        self.photos
            .iter()
            .find(|p| self.checked.contains(&p.key))
            .map(|p| p.key)
    }

    pub(super) fn selection_hint(&self) -> &'static str {
        if self.checked.len() > 1 {
            "请单独选择一张照片"
        } else {
            "请先选择或打开一张照片"
        }
    }
    pub(super) fn can_act(&self) -> bool {
        self.enabled && !self.busy && self.deferred.is_none()
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled
    }
}

impl HyperConnectApp {
    pub(super) fn use_gallery_action(&mut self, action: GalleryAction, cx: &mut Context<Self>) {
        if !self.gallery.can_act() {
            return;
        }
        let selected = self.gallery.selection_key();
        match (action, selected) {
            (GalleryAction::Refresh, _) => self.request_gallery(AppCommand::SyncGallery, cx),
            (GalleryAction::CreateAlbum, _) => {
                let input = cx.new(|cx| {
                    AppTextInput::new(cx, "相册名称", ThemePalette::for_mode(self.state.theme))
                });
                self.gallery.menu = Some(AlbumMenu::Create(input));
                cx.notify();
            }
            (GalleryAction::AddToAlbum, Some(key)) => {
                self.gallery.menu = Some(AlbumMenu::Add(key));
                cx.notify();
            }
            (GalleryAction::Recover, Some(key)) => {
                let session = self.gallery.session;
                self.confirm(
                    "恢复到云相册？此操作会同步到其他设备。",
                    "恢复",
                    false,
                    cx,
                    move |app, cx| {
                        if app.state.page == NavPage::Gallery
                            && app.state.login.signed_in()
                            && app.state.gallery_scope == GalleryScope::RecentlyDeleted
                            && app.gallery.session == session
                            && app.gallery.can_act()
                            && app.gallery.selection_key() == Some(key)
                        {
                            app.request_gallery(
                                AppCommand::Gallery(GalleryCommand::Recover(key)),
                                cx,
                            );
                        } else {
                            app.toast.show("所选项目已变化，请重新选择");
                        }
                    },
                );
            }
            (GalleryAction::Import, _) => {
                let session = self.gallery.session;
                let scope = self.state.gallery_scope;
                let album = self.gallery.album.as_ref().map(|a| a.id.clone());
                cx.spawn(async move |weak, cx| {
                    let selected = cx
                        .background_executor()
                        .spawn(async {
                            rfd::FileDialog::new()
                                .set_title("添加照片到小米云相册")
                                .add_filter("照片", &["jpg", "jpeg", "png", "webp"])
                                .pick_file()
                        })
                        .await;
                    if let Some(path) = selected {
                        let _ = weak.update(cx, |app, cx| {
                            if app.gallery.session == session
                                && app.state.gallery_scope == scope
                                && app.gallery.album.as_ref().map(|a| &a.id) == album.as_ref()
                                && app.state.page == NavPage::Gallery
                                && app.gallery.can_act()
                            {
                                app.request_gallery(AppCommand::ImportGalleryPhoto(path), cx);
                            }
                        });
                    }
                })
                .detach();
            }
            (GalleryAction::Download, Some(key)) => {
                let dir = self.state.gallery_download_dir().to_owned();
                self.request_gallery(AppCommand::DownloadGalleryPhoto(key, dir), cx);
            }
            (GalleryAction::Delete, Some(key)) => {
                let session = self.gallery.session;
                self.confirm(
                    if self.gallery.is_video(key) {
                        "将这个视频移入最近删除？此操作会同步到其他设备。"
                    } else {
                        "将这张照片移入最近删除？此操作会同步到其他设备。"
                    },
                    "移入最近删除",
                    true,
                    cx,
                    move |app, cx| {
                        if app.state.page == NavPage::Gallery
                            && app.state.login.signed_in()
                            && app.gallery.session == session
                            && app.gallery.selection_key() == Some(key)
                            && app.gallery.can_act()
                        {
                            app.request_gallery(AppCommand::DeleteGalleryPhoto(key), cx);
                        } else {
                            app.toast.show("照片状态已变化，请重新选择");
                        }
                    },
                );
            }
            _ => {}
        }
    }

    pub(super) fn open_gallery_login(&mut self, cx: &mut Context<Self>) {
        if self.gallery.enabled {
            self.open_account_dialog(SettingsTab::MyAccount, false, cx);
        } else {
            self.begin_login(AppCommand::BeginCloudLogin, cx);
        }
    }

    pub(super) fn request_gallery(&mut self, request: AppCommand, cx: &mut Context<Self>) {
        if self.gallery.can_act() {
            // Gallery responses use a watch channel. Serialize requests so
            // a background result cannot replace a user action or vice versa.
            let refresh = matches!(
                request,
                AppCommand::SyncGallery | AppCommand::Gallery(GalleryCommand::Browse(_))
            );
            if self.gallery.background {
                self.gallery.refreshing = refresh;
                self.gallery.deferred = Some(request);
            } else if self.submit_gallery(request) {
                self.gallery.busy = true;
                self.gallery.refreshing = refresh;
            } else {
                self.gallery.refreshing = false;
                self.toast.show("后台繁忙，请稍后刷新相册。");
            }
            cx.notify();
        }
    }

    pub(super) fn poll_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.state.login.signed_in() || !self.gallery.enabled || self.gallery.busy {
            return false;
        }
        if !self.gallery.background
            && let Some(request) = self.gallery.deferred.take()
        {
            self.request_gallery(request, cx);
            return true;
        }
        if self.state.page != NavPage::Gallery
            || self.state.gallery_scope == GalleryScope::Transfers
            || !window.is_visible()
        {
            return false;
        }
        if self.album_index() {
            return self.poll_albums();
        }
        if let Some(index) = self.gallery.preview {
            if !self.gallery.background && self.gallery.advance {
                if index + 1 < self.gallery.photos.len() {
                    self.open_photo(index + 1, window, cx);
                    return true;
                }
                if !self.gallery.more {
                    self.gallery.advance = false;
                }
            }
            // A page fetch can still be in flight when a preview is opened.
            // Request its cover after the fetch, including for trash and videos.
            if !self.gallery.background
                && self.gallery.original.is_none()
                && let Some(photo) = self.gallery.photos.get(index)
                && !photo.attempted
                && photo.image.is_none()
            {
                self.gallery.background = self
                    .backend
                    .send(AppCommand::GalleryThumbnails(vec![photo.key]));
                return self.gallery.background;
            }
            if !self.gallery.background
                && self.gallery.page_ready()
                && index + 2 >= self.gallery.photos.len()
            {
                self.gallery.background = self.backend.send(AppCommand::NextGalleryPage);
            }
            #[cfg(windows)]
            if self
                .gallery
                .player
                .as_ref()
                .is_some_and(player::Player::needs_redraw)
            {
                return true;
            }
            return false;
        }
        let handle = &self.scrolls.gallery.handle;
        let height = f32::from(handle.bounds().size.height);
        if height <= 0. {
            return false;
        }
        let vp = window.viewport_size();
        let layout = self
            .state
            .responsive_layout(vp.width.into(), vp.height.into());
        let (columns, tile) = timeline_grid(layout);
        let revealing = self.gallery.reveal.is_some();
        if let Some(key) = self.gallery.reveal.take()
            && let Some(top) = photo_offset(&self.gallery.photos, key, columns, tile)
        {
            handle.set_offset(point(
                px(0.),
                px(-top.min(f32::from(handle.max_offset().y))),
            ));
        }
        let offset = (-f32::from(handle.offset().y)).max(0.);
        let range = visible_rows(&self.gallery.photos, columns, tile, offset, height);
        let changed = revealing || self.gallery.visible != range;
        if changed {
            self.gallery.visible = range.clone();
            // Keep a few rows behind the viewport for smooth reverse scrolling.
            let keep = range.start.saturating_sub(columns * 2)..range.end + columns * 2;
            for (idx, photo) in self.gallery.photos.iter_mut().enumerate() {
                if !keep.contains(&idx)
                    && let Some(image) = photo.image.take()
                {
                    cx.drop_image(image, Some(window));
                    photo.attempted = false;
                }
            }
        }
        if !self.gallery.background {
            // Show the first available items even when most records on a
            // page belong to another album or are not videos.
            let first_tiles = self.gallery.photos[range.clone()]
                .iter()
                .all(|p| !p.attempted)
                && !range.is_empty();
            if self.gallery.page_ready()
                && !first_tiles
                && !revealing
                && ((matches!(
                    self.state.gallery_scope,
                    GalleryScope::Videos | GalleryScope::Albums
                ) && offset < 1.)
                    || matches!(self.gallery.menu, Some(AlbumMenu::Add(_)))
                    || (range.end == self.gallery.photos.len()
                        && near_end(
                            timeline_height(&self.gallery.photos, columns, tile) - offset - height,
                            height,
                        )))
            {
                self.gallery.background = self.backend.send(AppCommand::NextGalleryPage);
            } else {
                let keys: Vec<_> = self.gallery.photos[range]
                    .iter()
                    .filter(|p| !p.attempted)
                    .take(8)
                    .map(|p| p.key)
                    .collect();
                if !keys.is_empty() {
                    self.gallery.background =
                        self.backend.send(AppCommand::GalleryThumbnails(keys));
                }
            }
        }
        changed
    }

    pub(super) fn render_gallery_photos(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (columns, tile) = timeline_grid(layout);
        let height =
            (layout.viewport_height - theme::TITLEBAR_HEIGHT - theme::HEADER_HEIGHT).max(1.);
        let handle = &self.scrolls.gallery.handle;
        let offset = (-f32::from(handle.offset().y)).max(0.);
        let visible = visible_rows(&self.gallery.photos, columns, tile, offset, height);
        let pending = self.gallery.more && self.gallery.retry_at.is_none();
        let content_height = timeline_height(&self.gallery.photos, columns, tile);
        let pane = div()
            .id("cloud-photo-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(handle)
            .px(px(GRID_INSET));
        // A cursor page can consist mostly of tombstones. Keep the scroll
        // handle mounted so polling can fetch more even before the first tile.
        if self.gallery.full_skeleton(content_height, height) {
            return scroll_area(
                &self.scrolls.gallery,
                p.is_dark,
                pane.child(loading_grid(columns, tile, height, p)),
            )
            .into_any_element();
        }
        if self.gallery.photos.is_empty() && self.gallery.finished_loading() {
            let message = match self.state.gallery_scope {
                GalleryScope::Videos => "暂无视频",
                GalleryScope::RecentlyDeleted => "最近删除为空",
                GalleryScope::Albums => "相册为空",
                _ => "暂无照片",
            };
            return empty_state(message, p).into_any_element();
        }
        let today = jiff::Zoned::now().date();
        let mut rows = Vec::new();
        let mut start = 0;
        while start < self.gallery.photos.len() {
            let date = self.gallery.photos[start].date;
            let len = self.gallery.photos[start..]
                .iter()
                .take_while(|x| x.date == date)
                .count();
            let end = start + len;
            let height = day_height(len, columns, tile);
            if start >= visible.end || end <= visible.start {
                rows.push(div().h(px(height)).flex_shrink_0());
                start = end;
                continue;
            }
            let batch = &self.gallery.photos[start..end];
            let first = visible.start.saturating_sub(start).min(len) / columns * columns;
            let last = (visible.end - start)
                .div_ceil(columns)
                .saturating_mul(columns)
                .min(len);
            let above = (first / columns) as f32 * (tile + GRID_GAP);
            let below = (len - last).div_ceil(columns) as f32 * (tile + GRID_GAP);
            let keys: Vec<_> = batch.iter().map(|x| x.key).collect();
            let all = keys.iter().all(|id| self.gallery.checked.contains(id));
            let row = div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(
                    control(("media-date", start), p)
                        .h(px(42.))
                        .gap(px(12.))
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .on_click(cx.listener(move |app, _, _, cx| {
                            for k in &keys {
                                if all {
                                    app.gallery.checked.remove(k);
                                } else {
                                    app.gallery.checked.insert(*k);
                                }
                            }
                            cx.notify();
                        }))
                        .child(check_circle(all, p))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(14.))
                                .child(date_label(date, today)),
                        ),
                )
                .child(div().h(px(above)).flex_shrink_0())
                .child(div().flex().flex_wrap().gap(px(GRID_GAP)).children(
                    batch[first..last].iter().enumerate().map(|(i, photo)| {
                        let key = photo.key;
                        let index = start + first + i;
                        let video = photo.video_seconds;
                        let checked = self.gallery.checked.contains(&key);
                        div()
                            .id(("cloud-photo", index))
                            .group("photo-tile")
                            .relative()
                            .size(px(tile))
                            .rounded(px(THUMBNAIL_RADIUS))
                            .overflow_hidden()
                            .bg(rgb(p.surface_muted))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(self.gallery.can_act(), |card| {
                                card.tab_index(0)
                                    .focus_visible(move |style| style.bg(rgb(p.accent_soft)))
                                    .cursor_pointer()
                                    .on_click(cx.listener(
                                        move |app, event: &gpui::ClickEvent, window, cx| {
                                            if app
                                                .gallery
                                                .photos
                                                .get(index)
                                                .is_none_or(|entry| entry.key != key)
                                            {
                                                return;
                                            }
                                            if event.click_count() == 1 {
                                                app.gallery.click_tile(key);
                                                cx.notify();
                                            } else if event.click_count() == 2 {
                                                app.open_photo(index, window, cx);
                                            }
                                        },
                                    ))
                            })
                            .child(match &photo.image {
                                Some(image) => img(ImageSource::Render(image.clone()))
                                    .size_full()
                                    .rounded(px(THUMBNAIL_RADIUS))
                                    .object_fit(ObjectFit::Cover)
                                    .into_any_element(),
                                None if !photo.attempted => skeleton(
                                    ("photo-loader", index),
                                    p,
                                    div().size_full().rounded(px(THUMBNAIL_RADIUS)),
                                )
                                .into_any_element(),
                                None => icon_gallery_sized(24.).into_any_element(),
                            })
                            .children(video.filter(|_| photo.image.is_some()).map(|secs| {
                                div()
                                    .absolute()
                                    .left(px(4.))
                                    .bottom(px(4.))
                                    .flex()
                                    .items_center()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xffffff))
                                    .child(icon_video_play())
                                    .child(duration_label(secs))
                            }))
                            .child(
                                control(("check-photo", index), p)
                                    .absolute()
                                    .right(px(10.))
                                    .bottom(px(10.))
                                    .size(px(22.))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .aria_label(if checked { "取消选中" } else { "选中" })
                                    .when(checked, |b| {
                                        b.bg(rgb(p.accent)).child(icon_check(0xffffff))
                                    })
                                    .when(!checked, |b| {
                                        b.border_2()
                                            .border_color(rgb(0xffffff))
                                            .opacity(0.)
                                            .group_hover("photo-tile", |h| h.opacity(1.))
                                            .focus_visible(|h| h.opacity(1.))
                                    })
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        cx.stop_propagation();
                                        if !app.gallery.checked.insert(key) {
                                            app.gallery.checked.remove(&key);
                                        }
                                        cx.notify();
                                    })),
                            )
                    }),
                ))
                .child(div().h(px(below)).flex_shrink_0());
            rows.push(row);
            start += len;
        }
        if pending
            && visible.end == self.gallery.photos.len()
            && (self.state.gallery_scope == GalleryScope::Photos || self.gallery.page_ready())
        {
            // The extra row is visual only. Prefetch uses the real timeline
            // height, so the skeleton cannot delay the next cursor request.
            let tail = (height - content_height).max(42. + tile);
            rows.push(loading_grid(columns, tile, tail, p));
        }
        scroll_area(&self.scrolls.gallery, p.is_dark, pane.pb_4().children(rows)).into_any_element()
    }
}

fn photo_offset(photos: &[Photo], key: u64, columns: usize, tile: f32) -> Option<f32> {
    let mut top = 0.;
    for day in photos.chunk_by(|a, b| a.date == b.date) {
        if let Some(index) = day.iter().position(|photo| photo.key == key) {
            return Some(top + (index / columns) as f32 * (tile + GRID_GAP));
        }
        top += day_height(day.len(), columns, tile);
    }
    None
}

fn skeleton(id: impl Into<gpui::ElementId>, p: ThemePalette, shape: gpui::Div) -> impl IntoElement {
    shape.bg(rgb(p.surface_hover)).with_animation(
        id,
        Animation::new(Duration::from_millis(1400))
            .repeat()
            .with_max_fps(24.),
        |el, t| el.opacity(0.65 - 0.28 * (t * std::f32::consts::TAU).cos()),
    )
}

fn loading_grid(columns: usize, tile: f32, height: f32, p: ThemePalette) -> gpui::Div {
    let days = (height / (42. + tile)).ceil() as usize;
    div()
        .h(px(height))
        .flex_shrink_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .children((0..days).map(|i| {
            let count = if i % 2 == 0 {
                columns
            } else {
                columns.div_ceil(2)
            };
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .h(px(42.))
                        .child(skeleton(
                            ("loading-day-dot", i),
                            p,
                            div().size(px(20.)).rounded_full(),
                        ))
                        .child(skeleton(
                            ("loading-date", i),
                            p,
                            div().w(px(96.)).h(px(14.)).rounded(px(6.)),
                        )),
                )
                .child(div().flex().gap(px(GRID_GAP)).children((0..count).map(|j| {
                    skeleton(
                        ("loading-tile", i * columns + j),
                        p,
                        div().size(px(tile)).rounded(px(THUMBNAIL_RADIUS)),
                    )
                })))
        }))
}

fn check_circle(active: bool, p: ThemePalette) -> impl IntoElement {
    div()
        .size(px(20.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(if active {
            p.accent
        } else if p.is_dark {
            0x44464b
        } else {
            0xebebeb
        }))
        .children(active.then(|| icon_check(0xffffff)))
}
fn near_end(remaining: f32, height: f32) -> bool {
    height > 0. && remaining <= (height * 0.75).clamp(180., 640.)
}

impl GalleryView {
    fn finished_loading(&self) -> bool {
        self.can_act() && !self.load_failed && !self.more
    }

    fn full_skeleton(&self, content: f32, viewport: f32) -> bool {
        !self.enabled
            || self.show_loading()
            || ((self.more || !self.photos.is_empty())
                && self.retry_at.is_none()
                && content < viewport
                && self.photos.iter().all(|p| !p.attempted))
    }
}

fn timeline_grid(layout: ResponsiveLayout) -> (usize, f32) {
    let width = layout.viewport_width - layout.nav_width;
    grid_for_width(width)
}

fn grid_for_width(width: f32) -> (usize, f32) {
    // Only the spaces between columns consume width.
    let available = width - 2. * GRID_INSET + GRID_GAP;
    let columns = ((available / 140.).round() as usize).clamp(2, 16);
    let tile = ((available / columns as f32).floor() - GRID_GAP).max(1.);
    (columns, tile)
}

fn day_height(count: usize, columns: usize, tile: f32) -> f32 {
    42. + count.div_ceil(columns) as f32 * (tile + GRID_GAP) - GRID_GAP
}

fn timeline_height(photos: &[Photo], columns: usize, tile: f32) -> f32 {
    photos
        .chunk_by(|a, b| a.date == b.date)
        .map(|day| day_height(day.len(), columns, tile))
        .sum()
}

// Measure full days but only materialize tiles near the viewport. The first
// or last day alone can span hundreds of rows.
fn visible_rows(
    photos: &[Photo],
    columns: usize,
    tile: f32,
    offset: f32,
    height: f32,
) -> std::ops::Range<usize> {
    let margin = height.min(600.);
    let top = (offset - margin).max(0.);
    let bottom = offset + height + margin;
    let mut y = 0.;
    let mut start = 0;
    let mut visible = None;
    for group in photos.chunk_by(|a, b| a.date == b.date) {
        if y >= bottom {
            break;
        }
        let end = y + day_height(group.len(), columns, tile);
        if end > top {
            let from = ((top - y - 42.) / (tile + GRID_GAP)).floor().max(0.) as usize * columns;
            let to = ((bottom - y - 42.) / (tile + GRID_GAP)).ceil().max(1.) as usize * columns;
            let range = visible.get_or_insert(start + from..start);
            range.end = start + to.min(group.len());
        }
        start += group.len();
        y = end;
    }
    visible.unwrap_or(0..0)
}

fn media_date(t: u64) -> Option<jiff::civil::Date> {
    preview::photo_time(t).map(|time| time.date())
}
fn date_label(date: Option<jiff::civil::Date>, today: jiff::civil::Date) -> String {
    let Some(d) = date else {
        return "日期未知".into();
    };
    if today == d {
        "今天".into()
    } else if today.yesterday().ok() == Some(d) {
        "昨天".into()
    } else if d.year() == today.year() {
        format!("{}月{}日", d.month(), d.day())
    } else {
        format!("{}年{}月{}日", d.year(), d.month(), d.day())
    }
}
fn duration_label(s: u32) -> String {
    match s {
        0 => String::new(),
        1..=3599 => format!("{:02}:{:02}", s / 60, s % 60),
        _ => format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
    }
}
#[cfg(test)]
mod timeline_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "uses a hidden Windows GPUI window with an isolated gallery"]
    fn opening_gallery_draws_loading_then_the_first_thumbnail_without_a_notice() {
        use hc_account::personal::cloud::gallery::{GalleryImage, GalleryPage, GalleryPhoto};

        struct GalleryProbe(Entity<HyperConnectApp>);
        impl Render for GalleryProbe {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.0.update(cx, |app, cx| {
                    let size = window.viewport_size();
                    let layout = app
                        .state
                        .responsive_layout(size.width.into(), size.height.into());
                    let palette = ThemePalette::for_mode(app.state.theme);
                    app.render_gallery(palette, layout, window, cx)
                        .into_any_element()
                })
            }
        }

        let root = tempfile::tempdir().unwrap();
        let (backend, data) = Backend::start(root.path(), false).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        application()
            .with_quit_mode(gpui::QuitMode::Explicit)
            .run(move |cx| {
                let app = cx.new(|cx| HyperConnectApp::new(cx, None, None, backend, data));
                let view = app.clone();
                let pending = cx.open_window(
                    WindowOptions {
                        show: false,
                        focus: false,
                        ..Default::default()
                    },
                    move |_, cx| cx.new(|_| GalleryProbe(view)),
                );
                cx.spawn(async move |cx| {
                    let handle = pending.await.unwrap();
                    let page = GalleryPage {
                        albums: vec![],
                        order: vec![1],
                        append: false,
                        has_next: false,
                        next_ready: None,
                        photos: vec![GalleryPhoto {
                            key: 1,
                            name: "fixture.png".into(),
                            taken: 0,
                            info: Default::default(),
                            video_seconds: None,
                        }],
                    };
                    let image = GalleryImage {
                        width: 2,
                        height: 2,
                        bgra: vec![255; 16],
                    };
                    let stages = [
                        GalleryState::Loading,
                        GalleryState::Page(Arc::new(page)),
                        GalleryState::Operation(Arc::new(GalleryOperation::Thumbnails(vec![(
                            1,
                            Some(image),
                        )]))),
                    ];
                    for (i, stage) in stages.into_iter().enumerate() {
                        gpui::AnyWindowHandle::from(handle)
                            .update(cx, |_, window, cx| {
                                app.update(cx, |app, cx| {
                                    let view = &mut app.gallery;
                                    assert_eq!(view.update(stage, window, cx), None);
                                    assert_eq!(view.full_skeleton(170., 600.), i < 2);
                                    assert_eq!(view.can_act(), i != 0);
                                    if i == 2 {
                                        assert!(view.photos[0].image.is_some());
                                    }
                                });
                                window.draw(cx).clear(cx);
                            })
                            .unwrap();
                    }
                    cx.update(|cx| {
                        app.update(cx, |app, _| app.backend.stop());
                        tx.send(()).unwrap();
                        cx.quit();
                    });
                })
                .detach();
            });
        rx.recv().unwrap();
    }

    #[test]
    fn empty_state_waits_for_the_last_successful_page() {
        let mut view = GalleryView {
            enabled: true,
            ..Default::default()
        };
        assert!(view.finished_loading());
        view.more = true;
        assert!(!view.finished_loading());
        view.more = false;
        view.busy = true;
        assert!(!view.finished_loading());
        view.busy = false;
        view.load_failed = true;
        assert!(!view.finished_loading());
    }

    #[test]
    fn background_index_never_blocks_foreground_on_an_unready_cursor() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let flag = Arc::new(AtomicBool::new(false));
        let mut view = GalleryView {
            more: true,
            next_ready: Some(flag.clone()),
            ..Default::default()
        };
        assert!(!view.page_ready());
        flag.store(true, Ordering::Release);
        assert!(view.page_ready());
        view.retry_at = Some(Instant::now() + Duration::from_secs(3));
        assert!(!view.page_ready());
        view.retry_at = None;
        view.next_ready = None;
        assert!(view.page_ready()); // Recently Deleted uses a separate, demand-paged cursor.
        view.more = false;
        assert!(!view.page_ready());
    }

    #[test]
    fn auto_load_prefetches_at_bottom_and_fills_short_pages() {
        assert!(!near_end(0., 0.));
        assert!(near_end(0., 700.));
        assert!(near_end(500., 700.));
        assert!(!near_end(800., 700.));
    }

    #[test]
    fn sparse_first_page_keeps_the_viewport_loading_until_it_can_be_filled() {
        let mut view = GalleryView {
            enabled: true,
            more: true,
            ..Default::default()
        };
        assert!(view.full_skeleton(0., 588.));
        let photos = (0..3)
            .map(|key| Photo {
                key,
                name: "sample".into(),
                date: Some(jiff::civil::date(2025, 1, if key == 2 { 8 } else { 9 })),
                taken: 0,
                info: Default::default(),
                video_seconds: None,
                image: None,
                attempted: false,
            })
            .collect();
        view.photos = photos;
        let height = timeline_height(&view.photos, 8, 131.);
        assert_eq!(height, 346.);
        assert!(view.full_skeleton(height, 588.));
        assert!(near_end(height - 588., 588.));
        assert!(!view.full_skeleton(height, 300.));
        view.more = false;
        assert!(view.full_skeleton(height, 588.));
        view.photos[0].attempted = true;
        assert!(!view.full_skeleton(height, 588.));
        view.photos.clear();
        assert!(!view.full_skeleton(0., 588.));
        view.refreshing = true;
        assert!(view.full_skeleton(height, 588.));
    }

    #[test]
    fn large_day_only_builds_rows_around_the_viewport() {
        let mut items: Vec<_> = (0..1000)
            .map(|key| Photo {
                key,
                name: "test".into(),
                date: None,
                taken: 0,
                info: Default::default(),
                video_seconds: None,
                image: None,
                attempted: false,
            })
            .collect();
        let top = visible_rows(&items, 5, 100., 0., 500.);
        assert_eq!(top, 0..50);
        let middle = visible_rows(&items, 5, 100., 10000., 500.);
        assert!(middle.start > 400 && middle.len() <= 85);
        let bottom = visible_rows(&items, 5, 100., day_height(1000, 5, 100.) - 500., 500.);
        assert_eq!(bottom.end, 1000);
        items[0].date = Some(jiff::civil::date(2026, 1, 1));
        assert_eq!(visible_rows(&items, 5, 100., 0., 500.), 0..41);
        assert_eq!(photo_offset(&items, 0, 5, 100.), Some(0.));
        assert_eq!(photo_offset(&items, 6, 5, 100.), Some(242. + GRID_GAP));
        assert_eq!(photo_offset(&items, 1001, 5, 100.), None);
        assert_eq!(visible_rows(&[], 5, 100., 0., 500.), 0..0);
    }
    #[test]
    fn repeated_single_click_clears_selection_and_preserves_other_checked_items() {
        let mut gallery = GalleryView::default();
        gallery.click_tile(12);
        assert!(gallery.checked.contains(&12));
        gallery.click_tile(12);
        assert!(gallery.checked.is_empty());
        gallery.checked.extend([12, 13]);
        gallery.click_tile(12);
        assert_eq!(
            gallery.checked.iter().copied().collect::<Vec<_>>(),
            vec![13]
        );
        gallery.click_tile(14);
        assert_eq!(
            gallery.checked.iter().copied().collect::<Vec<_>>(),
            vec![14]
        );
    }

    #[test]
    fn grid_spacing_only_applies_between_tiles() {
        assert_eq!(grid_for_width(869.).0, 6);
        for width in [480., 869., 1100., 1380., 2400.] {
            let (columns, tile) = grid_for_width(width);
            let used = columns as f32 * tile + (columns - 1) as f32 * GRID_GAP;
            let remaining = width - 2. * GRID_INSET - used;
            assert!(remaining >= 0. && remaining < columns as f32);
            assert_eq!(day_height(columns, columns, tile), 42. + tile);
            assert_eq!(
                day_height(columns + 1, columns, tile),
                42. + 2. * tile + GRID_GAP
            );
        }
    }

    #[test]
    fn timeline_dates_and_duration() {
        let today = jiff::civil::date(2026, 1, 1);
        assert_eq!(date_label(today.yesterday().ok(), today), "昨天");
        assert_eq!(media_date(0), None);
        assert_eq!(media_date(1_720_100_000), media_date(1_720_100_000_000));
        assert_eq!(duration_label(394), "06:34");
        assert_eq!(duration_label(3601), "01:00:01");
    }
}
