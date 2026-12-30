use super::*;

pub(super) enum AlbumMenu {
    Create(Entity<AppTextInput>),
    Add(u64),
}

pub(super) struct Transfer {
    name: SharedString,
    upload: bool,
    result: Option<bool>,
}

impl GalleryView {
    pub(crate) fn has_menu(&self) -> bool {
        self.menu.is_some()
    }
    pub(crate) fn close_menu(&mut self) {
        self.menu = None;
    }
    pub(crate) fn album_name(&self) -> Option<&str> {
        self.album.as_ref().map(|a| a.name.as_str())
    }
    pub(crate) fn is_video(&self, key: u64) -> bool {
        self.photos
            .iter()
            .any(|p| p.key == key && p.video_seconds.is_some())
    }
    pub(crate) fn show_loading(&self) -> bool {
        self.refreshing
            || matches!(
                self.deferred,
                Some(AppCommand::SyncGallery | AppCommand::Gallery(GalleryCommand::Browse(_)))
            )
    }
    pub(super) fn complete_transfer(&mut self, state: &GalleryState) {
        let Some(item) = self.transfers.front_mut().filter(|t| t.result.is_none()) else {
            return;
        };
        item.result = match state {
            GalleryState::Operation(op) => match &**op {
                GalleryOperation::Uploaded { .. } | GalleryOperation::Saved => Some(true),
                GalleryOperation::Error(_) => Some(false),
                _ => None,
            },
            GalleryState::Error(_) => Some(false),
            _ => None,
        };
    }
}

impl HyperConnectApp {
    pub(super) fn submit_gallery(&mut self, request: AppCommand) -> bool {
        let transfer = match &request {
            AppCommand::DownloadGalleryPhoto(key, _) => self
                .gallery
                .photos
                .iter()
                .find(|p| p.key == *key)
                .map(|p| Transfer {
                    name: p.name.clone(),
                    upload: false,
                    result: None,
                }),
            AppCommand::ImportGalleryPhoto(path) => path.file_name().map(|n| Transfer {
                name: n.to_string_lossy().into_owned().into(),
                upload: true,
                result: None,
            }),
            _ => None,
        };
        if !self.backend.send(request) {
            return false;
        }
        if let Some(item) = transfer {
            self.gallery.transfers.push_front(item);
            self.gallery.transfers.truncate(100);
        }
        true
    }

    pub(crate) fn album_index(&self) -> bool {
        self.state.gallery_scope == GalleryScope::Albums && self.gallery.album.is_none()
    }

    pub(crate) fn browse_gallery(
        &mut self,
        scope: GalleryScope,
        album: Option<GalleryAlbum>,
        cx: &mut Context<Self>,
    ) {
        self.state.gallery_more_open = false;
        self.state.gallery_scope_menu_open = false;
        self.gallery.close_menu();
        if scope == GalleryScope::Transfers {
            self.state.gallery_scope = scope;
            cx.notify();
            return;
        }
        if !self.gallery.can_act() {
            self.toast.show("请等待当前相册操作完成");
            cx.notify();
            return;
        }
        let filter = match (scope, &album) {
            (GalleryScope::Videos, _) => GalleryFilter::Videos,
            (GalleryScope::RecentlyDeleted, _) => GalleryFilter::Trash,
            (GalleryScope::Albums, None) => GalleryFilter::Albums,
            (GalleryScope::Albums, Some(a)) => GalleryFilter::Album(a.id.clone()),
            _ => GalleryFilter::All,
        };
        self.request_gallery(AppCommand::Gallery(GalleryCommand::Browse(filter)), cx);
        if self.gallery.show_loading() {
            self.state.gallery_scope = scope;
            self.gallery.album = album;
            self.gallery.checked.clear();
            self.scrolls
                .gallery
                .handle
                .set_offset(point(px(0.), px(0.)));
            self.scrolls
                .gallery_albums
                .handle
                .set_offset(point(px(0.), px(0.)));
        }
        cx.notify();
    }

    pub(super) fn poll_albums(&mut self) -> bool {
        if self.gallery.background {
            return false;
        }
        let keys: Vec<_> = self
            .gallery
            .albums
            .iter()
            .filter_map(|a| a.cover)
            .filter(|key| {
                self.gallery
                    .photos
                    .iter()
                    .any(|p| p.key == *key && !p.attempted)
            })
            .take(8)
            .collect();
        if !keys.is_empty() {
            self.gallery.background = self.backend.send(AppCommand::GalleryThumbnails(keys));
        } else if self.gallery.page_ready() {
            self.gallery.background = self.backend.send(AppCommand::NextGalleryPage);
        }
        false
    }

    pub(crate) fn render_gallery_body(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if self.state.gallery_scope == GalleryScope::Transfers {
            if self.gallery.transfers.is_empty() {
                return empty_state("暂无传输记录", p).into_any_element();
            }
            let pane = &self.scrolls.gallery_transfers;
            return scroll_area(
                pane,
                p.is_dark,
                div()
                    .id("gallery-transfers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&pane.handle)
                    .px(px(layout.page_inset))
                    .children(self.gallery.transfers.iter().map(|t| {
                        let status = match (t.upload, t.result) {
                            (true, None) => "正在上传",
                            (false, None) => "正在下载",
                            (true, Some(true)) => "已上传",
                            (false, Some(true)) => "已下载",
                            (true, Some(false)) => "上传失败",
                            (false, Some(false)) => "下载失败",
                        };
                        div()
                            .w_full()
                            .h(px(56.))
                            .flex()
                            .items_center()
                            .gap(px(MD))
                            .border_b_1()
                            .border_color(rgb(p.border_subtle))
                            .child(if t.upload {
                                icon_gallery_upload(p.icon_default).into_any_element()
                            } else {
                                icon_gallery_download(p.icon_default).into_any_element()
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .truncate()
                                    .child(t.name.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(p.text_secondary))
                                    .child(status),
                            )
                    })),
            )
            .into_any_element();
        }
        if !self.album_index() || self.gallery.show_loading() {
            return self.render_gallery_photos(p, layout, cx).into_any_element();
        }
        if self.gallery.albums.is_empty() && self.gallery.finished_loading() {
            return empty_state("暂无相册", p).into_any_element();
        }
        let pane = &self.scrolls.gallery_albums;
        let (_, tile) = timeline_grid(layout);
        // More media records update counts; they don't imply missing albums.
        let albums = self.gallery.albums.iter().enumerate().map(|(i, album)| {
            let photo = album
                .cover
                .and_then(|id| self.gallery.photos.iter().find(|p| p.key == id));
            let cover = match photo {
                Some(Photo {
                    image: Some(image), ..
                }) => img(ImageSource::Render(image.clone()))
                    .size_full()
                    .rounded(px(THUMBNAIL_RADIUS))
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                Some(photo) if !photo.attempted => skeleton(
                    ("album-cover", i),
                    p,
                    div().size_full().rounded(px(THUMBNAIL_RADIUS)),
                )
                .into_any_element(),
                _ => icon_gallery_scope_albums(p.text_secondary).into_any_element(),
            };
            let entry = album.clone();
            let hover = window.use_keyed_state(format!("album-hover-{}", album.id), cx, |_, _| {
                panels::Transition::default()
            });
            let progress = hover.read(cx).progress(window);
            // Keep the hit target and captions still. The cover can grow into
            // the card padding without clipping at the top of the first row.
            let side = tile - 2. * XS;
            let grow = progress * XS * 0.5;
            let lift = progress * XS * 0.5;
            control(format!("gallery-album-{}", album.id), p)
                .w(px(tile))
                .p(px(XS))
                .flex()
                .flex_col()
                .gap(px(XS))
                .rounded(px(MD))
                .on_hover(move |active, _, cx| {
                    hover.update(cx, |motion, cx| {
                        motion.set_target(*active);
                        cx.notify();
                    });
                })
                .child(
                    div().relative().size(px(side)).child(
                        div()
                            .absolute()
                            .left(px(-grow))
                            .top(px(-grow - lift))
                            .size(px(side + 2. * grow))
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(rgb(p.surface_muted))
                            .rounded(px(THUMBNAIL_RADIUS))
                            .overflow_hidden()
                            .child(cover),
                    ),
                )
                .child(div().text_sm().truncate().child(album.name.clone()))
                .child(div().text_xs().text_color(rgb(p.text_secondary)).child(
                    if self.gallery.more && self.gallery.retry_at.is_none() {
                        format!("{}…", album.count)
                    } else {
                        album.count.to_string()
                    },
                ))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.browse_gallery(GalleryScope::Albums, Some(entry.clone()), cx)
                }))
        });
        scroll_area(
            pane,
            p.is_dark,
            div()
                .id("gallery-albums")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&pane.handle)
                .px(px(GRID_INSET))
                .pb(px(MD))
                .child(div().flex().flex_wrap().gap(px(GRID_GAP)).children(albums)),
        )
        .into_any_element()
    }

    pub(crate) fn render_album_menu(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let panel = match self.gallery.menu.as_ref()? {
            AlbumMenu::Create(input) => {
                let input = input.clone();
                popover("gallery-create", 264., p)
                    .p(px(MD))
                    .gap(px(MD))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("新建相册"),
                    )
                    .child(input.clone())
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(SM))
                            .child(action("album-cancel", "取消", p, cx, |app, cx| {
                                app.gallery.close_menu();
                                cx.notify();
                            }))
                            .child(action("album-submit", "创建", p, cx, move |app, cx| {
                                let name = input.read(cx).text().trim().to_owned();
                                if name.is_empty()
                                    || name.encode_utf16().count() > 20
                                    || name.chars().any(char::is_control)
                                {
                                    app.toast.show("请输入 1 至 20 个字符的相册名称");
                                } else if app.gallery.can_act() && app.album_index() {
                                    app.request_gallery(
                                        AppCommand::Gallery(GalleryCommand::CreateAlbum(name)),
                                        cx,
                                    );
                                }
                                cx.notify();
                            })),
                    )
            }
            AlbumMenu::Add(key) => {
                let key = *key;
                scope_menu("gallery-add", 0., layout, p)
                    .left_auto()
                    .children(self.gallery.albums.iter().enumerate().map(|(i, album)| {
                        let id = album.id.clone();
                        scope_row(("gallery-target", i), false, p)
                            .child(icon_gallery_scope_albums(p.text_secondary))
                            .child(div().min_w_0().truncate().child(album.name.clone()))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if app.gallery.can_act() && app.gallery.selection_key() == Some(key)
                                {
                                    app.gallery.close_menu();
                                    app.request_gallery(
                                        AppCommand::Gallery(GalleryCommand::AddToAlbum(
                                            key,
                                            id.clone(),
                                        )),
                                        cx,
                                    );
                                }
                            }))
                    }))
                    .children(self.gallery.more.then(|| {
                        skeleton(
                            "more-albums",
                            p,
                            div().h(px(32.)).flex_shrink_0().rounded(px(SM)),
                        )
                    }))
            }
        };
        Some(
            self.scope_overlay(panel.right(px(theme::HEADER_ACTION_END)), cx, |app| {
                app.gallery.close_menu()
            })
            .into_any_element(),
        )
    }
}
