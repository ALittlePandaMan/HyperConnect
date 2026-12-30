use super::*;
use hc_account::personal::cloud::notes::NoteRow;
use hc_runtime::{NotesCommand, NotesState};
mod autosave;
use autosave::{AfterSave, SaveQueue};
mod images;
use std::sync::Arc;

pub(super) struct CloudNotes {
    ascending: bool,
    images: images::NoteImages,
    draft: Option<NoteRow>,
    busy: bool,
    save: SaveQueue,
    page: Option<Arc<NotesState>>,
    selected: Option<String>,
    editor_active: bool,
    pub(super) search: Entity<AppTextInput>,
    pub(super) title: Entity<AppTextInput>,
    pub(super) body: Entity<AppTextInput>,
}

impl CloudNotes {
    pub(super) fn new(p: ThemePalette, cx: &mut Context<HyperConnectApp>) -> Self {
        Self {
            ascending: false,
            images: Default::default(),
            draft: None,
            busy: false,
            save: SaveQueue::default(),
            page: None,
            selected: None,
            editor_active: false,
            search: cx.new(|cx| {
                AppTextInput::new(cx, "搜索笔记", p)
                    .with_style(true, false)
                    .with_typography(14., false)
            }),
            title: cx.new(|cx| {
                AppTextInput::new(cx, "未命名笔记", p)
                    .with_image_paste()
                    .with_style(true, false)
                    .with_typography(26., true)
                    .with_placeholder_color(0xcccccc)
            }),
            body: cx.new(|cx| {
                AppTextInput::new(cx, "云笔记正文", p)
                    .multiline()
                    .with_note_images()
                    .with_style(true, false)
                    .with_typography(16., false)
            }),
        }
    }

    pub(super) fn clear(&mut self, cx: &mut Context<HyperConnectApp>) {
        self.page = None;
        self.images.reset();
        self.ascending = false;
        self.draft = None;
        self.search.update(cx, |input, cx| input.set_text("", cx));
        self.selected = None;
        self.editor_active = false;
        self.busy = false;
        self.save = SaveQueue::default();
        self.title.update(cx, |i, cx| i.set_text("", cx));
        self.body.update(cx, |i, cx| {
            i.clear_note_images(cx);
            i.set_text("", cx);
        });
    }

    pub(super) fn update(
        &mut self,
        state: Arc<NotesState>,
        cx: &mut Context<HyperConnectApp>,
    ) -> Option<&'static str> {
        let mut message = None;
        self.busy = matches!(*state, NotesState::Loading);
        match &*state {
            NotesState::Loading => {}
            NotesState::Reconcile => {
                self.save.writing = false;
                self.save.retry = true;
                // A new edit made while saving must wait for its own save event.
                self.save.requested |= self.submission_unchanged(cx);
                self.save.submitted = None;
            }
            NotesState::Error(reason) => {
                message = Some(*reason);
                self.save.failed();
            }
            NotesState::AccessRequired(reason) => {
                self.clear(cx);
                message = Some(*reason);
            }
            NotesState::Deleted { .. }
            | NotesState::Todos { .. }
            | NotesState::TodoAccessRequired
            | NotesState::ImagePrepared { .. }
            | NotesState::ImageRead { .. }
            | NotesState::ImageError { .. } => {}
            NotesState::Ready(page) => {
                if let Some(recovered) = page.recovered.as_deref() {
                    self.draft = Some(recovered.clone());
                    self.selected = Some(recovered.key.clone());
                }
                let unavailable = page.unavailable;
                let selected = page.created.clone().or_else(|| self.selected.clone());
                let writing = self.save.writing;
                let reconciling = self.save.retry;
                let unchanged = self.submission_unchanged(cx);
                if page.created.is_some() {
                    self.draft = None;
                }
                self.save.writing = false;
                self.save.retry = false;
                self.save.submitted = None;
                self.page = Some(state);
                if let Some(id) = selected {
                    if unavailable {
                        self.save.after_conflict();
                        self.save.requested = false;
                        self.select(id, cx);
                        message = Some("云端笔记已删除或附件已变化，未覆盖云端内容。");
                    } else if writing && (!reconciling || !unchanged) {
                        // A successful write acknowledges only the snapshot submitted.
                        self.selected = Some(id);
                    } else if self.current().is_some_and(|row| {
                        row.key == id && !row.deleted && row.body == self.body.read(cx).text()
                    }) {
                        let title = self.current().unwrap().title.clone();
                        if title != self.title.read(cx).text() {
                            self.title.update(cx, |input, cx| input.set_text(title, cx));
                        }
                    } else {
                        self.select(id, cx);
                    }
                    if writing && self.current().is_some_and(|n| n.needs_confirmation) {
                        self.save.after_conflict();
                        self.save.ask = unchanged;
                        self.save.requested = false;
                    } else if writing
                        && unchanged
                        && reconciling
                        && self.current().is_some_and(|n| n.pending)
                    {
                        // Finish this explicit save after a safe rebase. Bound retries
                        // even if a second device is writing continuously.
                        self.save.rebases += 1;
                        if self.save.rebases <= 2 {
                            self.save.requested = true;
                        } else {
                            self.save.failed();
                            message = Some("云端仍在更新，本次修改已暂存。请稍后按 Ctrl+S 保存。");
                        }
                    }
                }
            }
        }
        self.refresh_input_access(cx);
        message
    }

    // On compact layouts the first screen is the list. Never reset a dirty editor.
    pub(super) fn select_initial(&mut self, cx: &mut Context<HyperConnectApp>) {
        if self.busy || self.selected.is_some() || !self.search.read(cx).text().trim().is_empty() {
            return;
        }
        let first = if self.ascending {
            self.visible().min_by_key(|n| n.modified_ms)
        } else {
            self.visible().max_by_key(|n| n.modified_ms)
        }
        .map(|n| n.key.clone());
        if let Some(key) = first {
            self.select(key, cx);
        }
    }

    fn refresh_input_access(&self, cx: &mut Context<HyperConnectApp>) {
        let read_only = self.images.uploading()
            || (self.busy && (!self.save.writing || self.save.retry))
            || self.current().is_none_or(|note| !note.writable);
        self.title
            .update(cx, |input, _| input.set_read_only(read_only));
        self.body
            .update(cx, |input, _| input.set_read_only(read_only));
    }

    fn entries(&self) -> &[hc_account::personal::cloud::notes::NoteRow] {
        self.page
            .as_deref()
            .and_then(|state| match state {
                NotesState::Ready(page) => Some(page.entries.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn visible(&self) -> impl Iterator<Item = &NoteRow> {
        self.draft
            .iter()
            .chain(self.entries())
            .filter(|note| !note.deleted)
    }

    fn current(&self) -> Option<&hc_account::personal::cloud::notes::NoteRow> {
        let id = self.selected.as_deref()?;
        self.draft
            .iter()
            .chain(self.entries())
            .find(|note| note.key == id)
    }

    fn select(&mut self, id: String, cx: &mut Context<HyperConnectApp>) {
        let found = self
            .draft
            .iter()
            .chain(self.entries())
            .find(|n| n.key == id && !n.deleted);
        let Some(note) = found else {
            self.selected = None;
            self.images.reset();
            self.body.update(cx, |body, cx| {
                body.clear_note_images(cx);
                body.set_text("", cx);
            });
            self.title.update(cx, |title, cx| title.set_text("", cx));
            return;
        };
        let title = note.title.clone();
        let body = note.body.clone();
        let read_only = !note.writable;
        if self.draft.as_ref().is_some_and(|d| d.key != id) {
            self.draft = None;
        }
        self.images.reset();
        self.selected = Some(id);
        self.title.update(cx, |input, cx| {
            input.set_read_only(read_only);
            input.set_text(title, cx);
        });
        self.body.update(cx, |input, cx| {
            input.clear_note_images(cx);
            input.set_read_only(read_only);
            input.set_text(body, cx);
        });
    }

    fn submission_unchanged(&self, cx: &Context<HyperConnectApp>) -> bool {
        self.save
            .matches(self.title.read(cx).text(), self.body.read(cx).text())
    }

    fn has_unsaved(&self, cx: &Context<HyperConnectApp>) -> bool {
        self.current().is_some_and(|note| {
            note.writable
                && (self.save.retry
                    || (note.pending && !note.needs_confirmation)
                    || self.draft.is_none()
                    || !self.title.read(cx).text().trim().is_empty()
                    || !self.body.read(cx).text().trim().is_empty())
                && (self.save.retry
                    || (note.pending && !note.needs_confirmation)
                    || note.title != self.title.read(cx).text()
                    || note.body != self.body.read(cx).text())
        })
    }
}

impl HyperConnectApp {
    fn new_cloud_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.defer_note_action(AfterSave::New, cx) || self.cloud_notes.busy {
            return;
        }
        let notes = &mut self.cloud_notes;
        if notes.page.is_none() {
            self.sync_cloud_notes(cx);
            return;
        }
        notes.search.update(cx, |i, cx| i.set_text("", cx));
        let draft = NoteRow::draft("0".into());
        let id = draft.key.clone();
        notes.draft = Some(draft);
        notes.select(id, cx);
        self.state.note_menu = false;
        self.scrolls
            .cloud_notes
            .handle
            .set_offset(point(px(0.), px(0.)));
        window.focus(&notes.title.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn enter_notes_page(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.state.login.signed_in() || !self.gallery.enabled() {
            return;
        }
        let viewport = window.viewport_size();
        if !self
            .state
            .responsive_layout(viewport.width.into(), viewport.height.into())
            .notes_single_pane
        {
            self.cloud_notes.select_initial(cx);
        }
    }

    pub(super) fn refresh_notes_on_open(&mut self, cx: &mut Context<Self>) {
        // Activation already starts the initial pull. Never replace an open draft.
        if self.cloud_notes.page.is_some()
            && self.cloud_notes.draft.is_none()
            && !self.cloud_notes.has_unsaved(cx)
            && self.state.login.signed_in()
            && self.gallery.enabled()
        {
            self.sync_cloud_notes(cx);
        }
    }

    pub(super) fn sync_cloud_notes(&mut self, cx: &mut Context<Self>) {
        if self.cloud_notes.busy || self.cloud_notes.images.uploading() {
            return;
        }
        if self.cloud_notes.has_unsaved(cx) {
            self.save_cloud_note(cx);
        } else if self.gallery.enabled() {
            self.cloud_notes.busy = self.backend.send(AppCommand::SyncNotes);
            self.cloud_notes.refresh_input_access(cx);
        } else {
            self.begin_login(AppCommand::BeginCloudLogin, cx);
        }
        cx.notify();
    }

    pub(super) fn save_cloud_note(&mut self, cx: &mut Context<Self>) {
        self.submit_cloud_note(false, cx);
    }

    fn submit_cloud_note(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        if self.cloud_notes.busy
            || self.cloud_notes.images.uploading()
            || (!confirmed && !self.cloud_notes.has_unsaved(cx))
            || !self.state.login.signed_in()
            || !self.gallery.enabled()
            || self.cloud_notes.title.read(cx).composing()
            || self.cloud_notes.body.read(cx).composing()
        {
            return;
        }
        if let Some(note) = self.cloud_notes.current() {
            let command = if self.cloud_notes.draft.is_some() {
                AppCommand::CreateCloudNote {
                    uuid: note.key.clone(),
                    title: self.cloud_notes.title.read(cx).text().to_owned(),
                    body: self.cloud_notes.body.read(cx).text().to_owned(),
                    folder: note.folder.clone(),
                }
            } else {
                AppCommand::EditCloudNote {
                    confirmed,
                    reconcile: self.cloud_notes.save.retry || note.pending,
                    key: note.key.clone(),
                    tag: note.tag.clone(),
                    revision: note.revision,
                    title: self.cloud_notes.title.read(cx).text().to_owned(),
                    body: self.cloud_notes.body.read(cx).text().to_owned(),
                }
            };
            let reconciling = matches!(
                &command,
                AppCommand::EditCloudNote {
                    reconcile: true,
                    ..
                }
            );
            if self.backend.send(command) {
                self.cloud_notes.save.retry = reconciling;
                self.cloud_notes.busy = true;
                self.cloud_notes.save.writing = true;
                self.cloud_notes.save.requested = false;
                self.cloud_notes.save.submitted = Some((
                    self.cloud_notes.title.read(cx).text().to_owned(),
                    self.cloud_notes.body.read(cx).text().to_owned(),
                ));
            } else {
                self.toast.show("后台繁忙，请稍后按 Ctrl+S 重试。");
                self.cloud_notes.save.failed();
            }
            self.cloud_notes.refresh_input_access(cx);
        }
        cx.notify();
    }

    pub(super) fn render_cloud_notes(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let notes = &self.cloud_notes;
        let current = notes.current();
        let query = notes.search.read(cx).text().trim().to_lowercase();
        let mut items: Vec<_> = notes
            .visible()
            .filter(|n| {
                query.is_empty()
                    || n.title.to_lowercase().contains(&query)
                    || note_text(&n.body, "[图片]").to_lowercase().contains(&query)
            })
            .collect();
        let active_key = current.map(|n| n.key.as_str());
        items.sort_by_key(|n| std::cmp::Reverse(n.modified_ms));
        if notes.ascending {
            items.reverse();
        }
        if let Some(pos) = items.iter().position(|n| n.tag.is_empty()) {
            let draft = items.remove(pos);
            items.insert(0, draft);
        }
        let empty = items.is_empty() && notes.page.is_some() && !notes.busy;
        let list = div()
            .flex()
            .flex_col()
            .h_full()
            .flex_shrink_0()
            .bg(rgb(p.surface))
            .when(layout.notes_single_pane, |e| e.w_full())
            .when(!layout.notes_single_pane, |e| {
                e.w(px(layout.notes_list_width))
            })
            .border_r_1()
            .border_color(rgb(p.border_subtle))
            .child(note_heading(p, layout).child(title("全部笔记", p)))
            .child(
                div()
                    .px(px(MD))
                    .pb(px(SM))
                    .flex()
                    .items_center()
                    .gap(px(4.5))
                    .pr(px(MD + 1.))
                    .child(search(&notes.search, p))
                    .child(
                        note_round(p, "cloud-sort", "切换排序")
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.cloud_notes.ascending = !app.cloud_notes.ascending;
                                cx.notify();
                            }))
                            .child(icon_sort(if notes.ascending {
                                p.accent
                            } else {
                                icon_ink(p)
                            })),
                    )
                    .child(
                        note_round(p, "cloud-new", "新建笔记")
                            .on_click(cx.listener(|app, _, w, cx| app.new_cloud_note(w, cx)))
                            .child(icon_plus(icon_ink(p))),
                    ),
            )
            .child(scroll_area(
                &self.scrolls.cloud_notes,
                p.is_dark,
                div()
                    .id("cloud-notes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scrolls.cloud_notes.handle)
                    .when(!empty, |d| d.px(px(MD)))
                    .when(empty, |d| {
                        let message = if !query.is_empty() {
                            "没有匹配的笔记"
                        } else {
                            "这里还没有云笔记"
                        };
                        d.flex().flex_col().child(empty_state(message, p))
                    })
                    .children(items.into_iter().enumerate().map(|(i, n)| {
                        let id = n.key.clone();
                        let active = active_key == Some(id.as_str());

                        control(("cloud-note", i), p)
                            .when(i > 0, |card| card.mt(px(XS)))
                            .px(px(16.))
                            .rounded(px(16.))
                            .cursor_pointer()
                            .when(active, |b| b.bg(rgb(p.note_card_selected)))
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.select_cloud_note(id.clone(), cx);
                                cx.notify();
                            }))
                            .child(note_card_content(
                                if active {
                                    notes.title.read(cx).text()
                                } else {
                                    &n.title
                                },
                                if active {
                                    notes.body.read(cx).text()
                                } else {
                                    &n.body
                                },
                                &cloud_stamp(n.modified_ms),
                                active,
                                p,
                            ))
                    })),
            ));
        let editor = div()
            .on_mouse_down_out(cx.listener(|app, event: &gpui::MouseDownEvent, _, cx| {
                if event.button == gpui::MouseButton::Left && !app.state.note_menu {
                    app.request_cloud_save(false, cx);
                }
            }))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .bg(rgb(p.surface))
            .children(current.map(|note| {
                let can_edit = note.writable
                    && !notes.images.uploading()
                    && (!notes.busy || (notes.save.writing && !notes.save.retry));
                let menu_open = self.state.note_menu;
                let button = |pos: usize, cx: &mut Context<Self>| {
                    let idx = ORDER[pos];
                    let label = FORMATS[idx].0;
                    let icon = note_format_icon(idx, icon_ink(p));
                    if !can_edit {
                        disabled_icon(("cloud-format", idx), "当前笔记不可编辑", p).child(icon)
                    } else {
                        icon_button(("cloud-format", idx), label, p)
                            .when(notes.body.read(cx).format_active(idx), |b| {
                                b.bg(rgb(p.accent_soft))
                            })
                            .child(icon)
                            .on_click(cx.listener(move |app, _, w, cx| {
                                app.state.note_menu = false;
                                if idx == 2 {
                                    app.pick_note_image(w, cx);
                                    return;
                                }
                                app.cloud_notes
                                    .body
                                    .update(cx, |input, cx| input.apply_format(idx, cx));
                                w.focus(&app.cloud_notes.body.focus_handle(cx), cx);
                                cx.notify();
                            }))
                    }
                };
                let slots = layout.cloud_format_slots(ORDER.len());
                let pane = &notes.body.read(cx).pane.clone();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        note_bar()
                            .child(
                                tools()
                                    .gap(px(0.))
                                    .children(layout.notes_single_pane.then(|| {
                                        icon_button("cloud-notes-list-back", "返回笔记列表", p)
                                            .on_click(cx.listener(|app, _, _, cx| {
                                                app.back_to_cloud_list(cx);
                                                cx.notify();
                                            }))
                                            .child(icon_chevron_left(icon_ink(p)))
                                    }))
                                    .children((slots > 0).then(|| button(0, cx)))
                                    .children((slots > 1).then(note_divider))
                                    .children((1..slots).map(|i| button(i, cx))),
                            )
                            .child(
                                tools()
                                    .gap(px(0.))
                                    .children((slots < ORDER.len()).then(|| {
                                        icon_button("cloud-more", "更多格式", p)
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                app.state.note_menu = !menu_open;
                                                cx.notify();
                                            }))
                                            .child(icon_note_more(icon_ink(p)))
                                    }))
                                    .child({
                                        if can_edit {
                                            icon_button("cloud-note-delete", "删除笔记", p)
                                                .on_click(cx.listener(|app, _, _, cx| {
                                                    app.confirm_cloud_trash(cx)
                                                }))
                                        } else {
                                            disabled_icon(
                                                "cloud-note-delete",
                                                "当前笔记不可删除",
                                                p,
                                            )
                                        }
                                        .child(icon_trash(icon_ink(p)))
                                    }),
                            ),
                    )
                    .child(scroll_area(
                        pane,
                        p.is_dark,
                        div()
                            .id("cloud-editor-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&pane.handle)
                            .child(
                                div()
                                    .min_h_full()
                                    .flex()
                                    .flex_col()
                                    .px(px(layout.notes_editor_pad_x))
                                    .pt(px(3.))
                                    .gap(px(2.))
                                    .child(notes.title.clone())
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .mb(px(20.))
                                            .h(px(22.))
                                            .child(note_meta(
                                                &cloud_stamp(note.modified_ms),
                                                notes.body.read(cx).text(),
                                                if notes.images.uploading() {
                                                    "正在添加图片…"
                                                } else if !note.writable {
                                                    "云笔记 · 只读"
                                                } else if note.modified_ms.is_none() {
                                                    "云笔记"
                                                } else {
                                                    ""
                                                },
                                                p,
                                            )),
                                    )
                                    .child(notes.body.clone()),
                            ),
                    ))
                    .children((self.state.note_menu && slots < ORDER.len()).then(|| {
                        let width = ((ORDER.len() - slots) as f32 * BUTTON + 18.).min(
                            layout.notes_editor_width - theme::HEADER_ACTION_END - BUTTON - SM,
                        );
                        popover("cloud-note-menu", width, p)
                            .top(px(54.))
                            .right(px(theme::HEADER_ACTION_END + BUTTON))
                            .rounded(px(3.))
                            .shadow_md()
                            .on_mouse_down_out(cx.listener(|app, _, _, cx| {
                                app.state.note_menu = false;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .children((slots..ORDER.len()).map(|i| button(i, cx))),
                            )
                    }))
            }))
            .children(current.is_none().then(|| {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .text_sm()
                    .text_color(rgb(p.text_secondary))
                    .child("从列表打开云笔记。")
                    .child(action(
                        "cloud-empty-refresh",
                        "同步云笔记",
                        p,
                        cx,
                        Self::sync_cloud_notes,
                    ))
            }));
        div()
            .size_full()
            .flex()
            .relative()
            .children((!layout.notes_single_pane || current.is_none()).then_some(list))
            .children((!layout.notes_single_pane || current.is_some()).then_some(editor))
            .into_any_element()
    }
}

fn cloud_stamp(value: Option<i64>) -> String {
    value
        .and_then(|v| jiff::Timestamp::from_millisecond(v).ok())
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y/%m/%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(feature = "local-check")]
impl HyperConnectApp {
    // No backend requests. Exercise the same action as the cloud list's "+".
    pub(super) fn check_cloud_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        use hc_account::personal::cloud::notes::NotesPage;
        let mut previous = NoteRow::draft("0".into());
        previous.tag = "1".into();
        previous.title = "已有笔记".into();
        let previous_id = previous.key.clone();
        self.cloud_notes.update(
            Arc::new(NotesState::Ready(NotesPage {
                unavailable: false,
                recovered: None,
                folders: Default::default(),
                created: None,
                entries: vec![previous],
                has_more: false,
                saved: false,
            })),
            cx,
        );
        self.new_cloud_note(w, cx);
        assert_eq!(self.cloud_notes.visible().count(), 2);
        assert!(self.cloud_notes.current().unwrap().tag.is_empty());
        self.cloud_notes.select(previous_id, cx);
        assert_eq!(self.cloud_notes.title.read(cx).text(), "已有笔记");
        assert_eq!(self.cloud_notes.visible().count(), 1);
        self.new_cloud_note(w, cx);
        let notes = &mut self.cloud_notes;
        assert!(!notes.has_unsaved(cx));
        notes
            .body
            .update(cx, |input, cx| input.set_text("测试内容", cx));
        assert!(notes.has_unsaved(cx));
        assert!(!notes.save.ready());
        let shortcut = gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-s").unwrap(),
            is_held: false,
            prefer_character_input: false,
        };
        self.handle_key(&shortcut, w, cx);
        // A signed-out test exercises the real shortcut but cannot dispatch
        // to a cloud account. Simulate the reply to just this snapshot.
        let notes = &mut self.cloud_notes;
        assert!(notes.save.ready());
        notes.save.requested = false;
        notes.save.submitted = Some(("".into(), "测试内容".into()));
        notes.save.writing = true;
        notes.update(Arc::new(NotesState::Loading), cx);
        notes
            .body
            .update(cx, |input, cx| input.set_text("测试内容追加", cx));
        let mut created = NoteRow::draft("0".into());
        created.body = "测试内容".into();
        created.tag = "2".into();
        notes.update(
            Arc::new(NotesState::Ready(NotesPage {
                unavailable: false,
                recovered: None,
                folders: Default::default(),
                created: Some(created.key.clone()),
                entries: vec![created],
                has_more: false,
                saved: true,
            })),
            cx,
        );
        assert_eq!(notes.body.read(cx).text(), "测试内容追加");
        assert!(notes.has_unsaved(cx) && notes.draft.is_none());
        assert!(!notes.save.ready());
        assert_eq!(notes.current().unwrap().tag, "2");
        println!("note_check explicit_save_only=true");
        println!("note_check in_flight_input_preserved=true");
        self.cloud_notes.clear(cx);
        println!("note_check cloud_list_retained=true");
    }
}
