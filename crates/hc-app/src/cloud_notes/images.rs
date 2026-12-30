use super::*;
use crate::text_input::{ImageFilePaste, ImagePaste, NoteImageSelection};
use std::{collections::HashSet, io::Read, path::PathBuf};

const MAX_BYTES: usize = 24 * 1024 * 1024;
const TOO_LARGE: &str = "图片超过 24 MB，请选择较小的图片";

struct Upload {
    selection: NoteImageSelection,
    bytes: Option<Vec<u8>>,
    key: Option<String>,
}

#[derive(Default)]
pub(super) struct NoteImages {
    pub(super) picking: bool,
    generation: u64,
    upload: Option<Upload>,
    reading: Option<(String, String)>,
    failed: HashSet<String>,
}

impl NoteImages {
    pub(super) fn uploading(&self) -> bool {
        self.upload.is_some()
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            generation: self.generation.wrapping_add(1),
            ..Default::default()
        };
    }
}

fn read_file(path: PathBuf) -> Result<Vec<u8>, &'static str> {
    let file = std::fs::File::open(path).map_err(|_| "无法打开图片")?;
    let metadata = file.metadata().map_err(|_| "无法读取图片")?;
    if !metadata.is_file() {
        return Err("请选择图片文件");
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err(TOO_LARGE);
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取图片")?;
    Ok(bytes)
}

impl HyperConnectApp {
    pub(crate) fn subscribe_note_images(&mut self, cx: &mut Context<Self>) {
        // A new note starts with the title focused. Image pastes there belong
        // in the body, while text pastes keep their normal target.
        for input in [&self.cloud_notes.title, &self.cloud_notes.body] {
            cx.subscribe(input, |app, from, e: &ImagePaste, cx| {
                if e.data.bytes.len() > MAX_BYTES {
                    app.toast.show(TOO_LARGE);
                    cx.notify();
                    return;
                }
                let selection = if from == app.cloud_notes.title {
                    app.cloud_notes.body.read(cx).note_image_selection()
                } else {
                    e.selection.clone()
                };
                app.queue_note_image(selection, e.data.bytes.clone(), cx);
            })
            .detach();
            cx.subscribe(input, |app, from, e: &ImageFilePaste, cx| {
                let selection = if from == app.cloud_notes.title {
                    app.cloud_notes.body.read(cx).note_image_selection()
                } else {
                    e.selection.clone()
                };
                app.load_note_file(Some(e.path.clone()), selection, cx);
            })
            .detach();
        }
    }

    pub(super) fn pick_note_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.cloud_notes.body.focus_handle(cx), cx);
        let selection = self.cloud_notes.body.read(cx).note_image_selection();
        self.load_note_file(None, selection, cx);
        cx.notify();
    }

    fn load_note_file(
        &mut self,
        path: Option<PathBuf>,
        selection: NoteImageSelection,
        cx: &mut Context<Self>,
    ) {
        self.cloud_notes.images.picking = true;
        let generation = self.cloud_notes.images.generation;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    path.or_else(|| {
                        rfd::FileDialog::new()
                            .set_title("添加图片")
                            .add_filter("图片", &["jpg", "jpeg", "png", "webp", "bmp", "gif"])
                            .pick_file()
                    })
                    .map(read_file)
                })
                .await;
            let _ = weak.update(cx, |app, cx| {
                if app.cloud_notes.images.generation == generation {
                    app.cloud_notes.images.picking = false;
                }
                if let Some(result) = result {
                    if app.cloud_notes.images.generation != generation
                        || app.state.page != NavPage::Notes
                    {
                        return;
                    }
                    match result {
                        Ok(bytes) => app.queue_note_image(selection, bytes, cx),
                        Err(message) => app.toast.show(message),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn queue_note_image(
        &mut self,
        selection: NoteImageSelection,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let notes = &mut self.cloud_notes;
        if self.state.page != NavPage::Notes
            || !self.state.login.signed_in()
            || !self.gallery.enabled()
            || notes.current().is_none_or(|n| !n.writable)
            || notes.images.uploading()
            || (notes.busy && !notes.save.writing)
        {
            return;
        }
        if bytes.is_empty() {
            self.toast.show("图片内容为空");
        } else if bytes.len() > MAX_BYTES {
            self.toast.show(TOO_LARGE);
        } else {
            notes.images.generation = notes.images.generation.wrapping_add(1);
            notes.images.upload = Some(Upload {
                selection,
                bytes: Some(bytes),
                key: None,
            });
            notes.refresh_input_access(cx);
            self.poll_note_images(cx);
        }
        cx.notify();
    }

    pub(crate) fn poll_note_images(&mut self, cx: &mut Context<Self>) {
        let notes = &mut self.cloud_notes;
        if !self.state.login.signed_in()
            || !self.gallery.enabled()
            || notes.busy
            || notes.images.reading.is_some()
        {
            return;
        }
        // A draft might have acquired its permanent cloud key while the picker was open.
        let Some(key) = notes.selected.as_ref() else {
            return;
        };
        if let Some(upload) = &mut notes.images.upload {
            let Some(bytes) = upload.bytes.take() else {
                return;
            };
            upload.key = Some(key.clone());
            if !self
                .backend
                .send(AppCommand::NotesResource(NotesCommand::PrepareImage {
                    key: key.clone(),
                    request: notes.images.generation,
                    bytes,
                }))
            {
                notes.images.upload = None;
                notes.refresh_input_access(cx);
                self.toast.show("后台繁忙，请重新添加图片");
                cx.notify();
            }
        } else if self.state.page == NavPage::Notes
            && let Some(digest) = notes
                .body
                .read(cx)
                .missing_note_images()
                .into_iter()
                .find(|digest| !notes.images.failed.contains(digest))
            && self
                .backend
                .send(AppCommand::NotesResource(NotesCommand::ReadImage {
                    key: key.clone(),
                    digest: digest.clone(),
                }))
        {
            notes.images.reading = Some((key.clone(), digest));
        }
    }

    pub(crate) fn handle_note_image(
        &mut self,
        event: &NotesState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let notes = &mut self.cloud_notes;
        let matches_upload = |key: &String, request: u64| {
            notes.images.generation == request
                && notes.images.upload.as_ref().and_then(|u| u.key.as_ref()) == Some(key)
        };
        match event {
            NotesState::ImagePrepared {
                key,
                request,
                digest,
                image,
            } => {
                if !matches_upload(key, *request) {
                    return true;
                }
                let Some(upload) = notes.images.upload.take() else {
                    return true;
                };
                notes.refresh_input_access(cx);
                let inserted = notes.selected.as_ref() == Some(key)
                    && gallery::GalleryView::render_image(
                        image.width,
                        image.height,
                        image.bgra.clone(),
                    )
                    .is_some_and(|image| {
                        notes.body.update(cx, |body, cx| {
                            body.insert_note_image(upload.selection, digest, image, window, cx)
                        })
                    });
                if inserted {
                    if self.state.page == NavPage::Notes
                        && notes.title.focus_handle(cx).is_focused(window)
                    {
                        window.focus(&notes.body.focus_handle(cx), cx);
                    }
                } else {
                    self.toast.show("笔记内容已变化，请重新添加图片");
                }
            }
            NotesState::ImageRead { key, digest, image } => {
                if !notes
                    .images
                    .reading
                    .as_ref()
                    .is_some_and(|(k, d)| k == key && d == digest)
                {
                    return true;
                }
                notes.images.reading = None;
                if let Some(image) = gallery::GalleryView::render_image(
                    image.width,
                    image.height,
                    image.bgra.clone(),
                ) {
                    notes.body.update(cx, |body, cx| {
                        body.set_note_image(digest.clone(), image, cx)
                    });
                } else {
                    notes.images.failed.insert(digest.clone());
                    self.toast.show("无法显示这张笔记图片");
                }
            }
            NotesState::ImageError {
                key,
                request,
                message,
            } => {
                if let Some(request) = request {
                    if !matches_upload(key, *request) {
                        return true;
                    }
                    notes.images.upload = None;
                    notes.refresh_input_access(cx);
                } else if notes.images.reading.as_ref().is_some_and(|(k, _)| k == key) {
                    if let Some((_, digest)) = notes.images.reading.take() {
                        notes.images.failed.insert(digest);
                    }
                } else {
                    return true;
                }
                self.toast.show(*message);
            }
            _ => return false,
        }
        cx.notify();
        true
    }
}
