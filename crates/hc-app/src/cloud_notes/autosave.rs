use super::*;

pub(super) enum AfterSave {
    Select(String),
    Back,
    New,
    Trash,
    Logout,
    Quit,
}

// The polling loop only drains user actions. Time spent typing never queues a write.
#[derive(Default)]
pub(super) struct SaveQueue {
    pub(super) requested: bool,
    pub(super) writing: bool,
    pub(super) retry: bool,
    pub(super) ask: bool,
    pub(super) submitted: Option<(String, String)>,
    pub(super) rebases: u8,
    after: Option<AfterSave>,
}

impl SaveQueue {
    pub(super) fn after_conflict(&mut self) {
        // Never redirect a pending delete to the incoming version.
        if matches!(self.after, Some(AfterSave::Trash)) {
            self.after = None;
        }
    }

    pub(super) fn ready(&self) -> bool {
        !self.writing && (self.requested || self.after.is_some())
    }

    pub(super) fn failed(&mut self) {
        *self = Self {
            retry: self.writing || self.retry,
            ..Self::default()
        };
    }

    pub(super) fn matches(&self, title: &str, body: &str) -> bool {
        self.submitted
            .as_ref()
            .is_some_and(|(a, b)| a == title && b == body)
    }
}

impl HyperConnectApp {
    pub(crate) fn request_cloud_save(&mut self, explicit: bool, cx: &mut Context<Self>) {
        let notes = &mut self.cloud_notes;
        if self.toast.confirming() || notes.current().is_none_or(|row| !row.writable) {
            return;
        }
        if !notes.has_unsaved(cx) && !notes.images.uploading() {
            if explicit && notes.current().is_some_and(|row| row.needs_confirmation) {
                notes.save.ask = true;
            }
            return;
        }
        if notes.save.writing && notes.submission_unchanged(cx) && !notes.images.uploading() {
            return;
        }
        notes.save.rebases = 0;
        notes.save.requested = true;
        self.save_cloud_note(cx);
    }

    fn confirm_current_edit(&mut self, cx: &mut Context<Self>) {
        let notes = &self.cloud_notes;
        let Some(row) = notes
            .current()
            .filter(|row| row.needs_confirmation && row.writable)
        else {
            return;
        };
        let (key, tag, rev) = (row.key.clone(), row.tag.clone(), row.revision);
        self.confirm(
            "其他设备也修改了同一处。用当前内容更新云端会覆盖那里的改动，取消可继续在本机编辑。",
            "用当前内容更新",
            true,
            cx,
            move |app, cx| {
                let notes = &app.cloud_notes;
                if notes.busy
                    || notes.images.uploading()
                    || notes.has_unsaved(cx)
                    || !notes.current().is_some_and(|n| {
                        n.key == key
                            && n.tag == tag
                            && n.revision == rev
                            && n.writable
                            && n.needs_confirmation
                    })
                    || !app.state.login.signed_in()
                    || !app.gallery.enabled()
                {
                    app.toast.show("笔记已变化，请重新保存");
                    return;
                }
                app.submit_cloud_note(true, cx);
            },
        );
    }

    pub(super) fn defer_note_action(&mut self, action: AfterSave, cx: &mut Context<Self>) -> bool {
        let wait_for_pull = self.cloud_notes.busy
            && matches!(
                action,
                AfterSave::Select(_) | AfterSave::New | AfterSave::Back
            );
        if !wait_for_pull
            && !self.cloud_notes.images.uploading()
            && !self.cloud_notes.save.writing
            && !self.cloud_notes.has_unsaved(cx)
        {
            return false;
        }
        self.cloud_notes.save.after = Some(action);
        self.cloud_notes.save.rebases = 0;
        self.save_cloud_note(cx);
        true
    }

    pub(crate) fn defer_cloud_exit(&mut self, cx: &mut Context<Self>) -> bool {
        self.defer_note_action(AfterSave::Quit, cx)
    }

    pub(crate) fn logout_after_cloud_save(&mut self, cx: &mut Context<Self>) {
        if !self.defer_note_action(AfterSave::Logout, cx) {
            self.command(AppCommand::Logout, cx);
        }
    }

    pub(crate) fn poll_cloud_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.state.page == NavPage::Notes && window.is_window_active();
        if std::mem::replace(&mut self.cloud_notes.editor_active, active)
            && !active
            && !self.cloud_notes.images.picking
        {
            self.request_cloud_save(false, cx);
        }
        let notes = &mut self.cloud_notes;
        if notes.busy
            || notes.images.uploading()
            || !self.state.login.signed_in()
            || !self.gallery.enabled()
        {
            return;
        }
        if self.toast.confirming() {
            return;
        }
        if std::mem::take(&mut notes.save.ask) {
            self.confirm_current_edit(cx);
            return;
        }
        if !notes.save.ready() {
            return;
        }
        if notes.has_unsaved(cx) {
            self.save_cloud_note(cx);
            return;
        }
        notes.save.requested = false;
        let Some(action) = notes.save.after.take() else {
            return;
        };
        match action {
            AfterSave::Trash => self.confirm_cloud_trash(cx),
            AfterSave::New => self.new_cloud_note(window, cx),
            AfterSave::Select(key) => self.select_cloud_note(key, cx),
            AfterSave::Back => self.back_to_cloud_list(cx),
            AfterSave::Logout => self.logout_after_cloud_save(cx),
            AfterSave::Quit => {
                if self.shutdown_background(cx) {
                    cx.quit();
                }
            }
        }
        cx.notify();
    }

    pub(super) fn select_cloud_note(&mut self, key: String, cx: &mut Context<Self>) {
        if self.cloud_notes.selected.as_ref() == Some(&key)
            || self.defer_note_action(AfterSave::Select(key.clone()), cx)
            || self.cloud_notes.busy
        {
            return;
        }
        self.cloud_notes.select(key, cx);
        self.state.note_menu = false;
        self.refresh_notes_on_open(cx);
    }

    pub(super) fn back_to_cloud_list(&mut self, cx: &mut Context<Self>) {
        if !self.defer_note_action(AfterSave::Back, cx) && !self.cloud_notes.busy {
            self.cloud_notes.selected = None;
            self.cloud_notes.draft = None;
            self.cloud_notes.images.reset();
            self.cloud_notes
                .body
                .update(cx, |body, cx| body.clear_note_images(cx));
            self.state.note_menu = false;
        }
    }

    pub(super) fn confirm_cloud_trash(&mut self, cx: &mut Context<Self>) {
        if self.defer_note_action(AfterSave::Trash, cx) {
            return;
        }
        let notes = &mut self.cloud_notes;
        if notes.busy {
            return;
        }
        let Some(note) = notes.current().filter(|n| n.writable) else {
            return;
        };
        let key = note.key.clone();
        let tag = note.tag.clone();
        if notes.draft.is_some() {
            self.back_to_cloud_list(cx);
            cx.notify();
            return;
        }
        self.confirm(
            "将这条笔记移入最近删除？此操作会同步到其他设备。",
            "移入最近删除",
            true,
            cx,
            move |app, cx| {
                let notes = &mut app.cloud_notes;
                if app.state.page != NavPage::Notes
                    || !app.state.login.signed_in()
                    || notes.busy
                    || notes.images.uploading()
                    || !notes
                        .current()
                        .is_some_and(|n| n.key == key && n.tag == tag && n.writable)
                    || notes.has_unsaved(cx)
                {
                    app.toast.show("笔记状态已变化，请重新选择");
                    return;
                }
                if app.backend.send(AppCommand::TrashCloudNote { key, tag }) {
                    notes.busy = true;
                    notes.refresh_input_access(cx);
                } else {
                    app.toast.show("后台繁忙，请稍后重试");
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conflicts_keep_navigation_but_cancel_deletion_of_a_changed_note() {
        let mut save = SaveQueue::default();
        for action in [
            AfterSave::Select("other".into()),
            AfterSave::New,
            AfterSave::Quit,
        ] {
            save.after = Some(action);
            save.after_conflict();
            assert!(save.after.is_some());
        }
        save.after = Some(AfterSave::Trash);
        save.after_conflict();
        assert!(save.after.is_none());
    }
    #[test]
    fn edits_wait_for_a_save_event_and_cannot_resubmit_themselves() {
        let mut save = SaveQueue::default();
        assert!(!save.ready());
        save.requested = true;
        assert!(save.ready());
        save.writing = true;
        save.requested = false;
        save.submitted = Some(("标题".into(), "已提交".into()));
        assert!(save.matches("标题", "已提交"));
        assert!(!save.matches("标题", "继续输入"));
        assert!(!save.ready());
        save.writing = false;
        assert!(!save.ready());
        save.after = Some(AfterSave::Quit);
        assert!(save.ready());
        save.writing = true;
        save.failed();
        assert!(save.retry && !save.ready());
        save.requested = true;
        assert!(save.ready());
    }
}
