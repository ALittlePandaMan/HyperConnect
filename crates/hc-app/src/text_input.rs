//! Hardened Chinese IME text input for `hc-app` (theme-aware, UTF-8/UTF-16 safe).

use std::{ops::Range, sync::Arc};

use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, Context, CursorStyle, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, GlobalElementId,
    InspectorElementId, LayoutId, MouseButton, MouseDownEvent, PaintQuad, Pixels, Point,
    RenderImage, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window, WrappedLine,
    actions, div, fill, point, prelude::*, px, rgb, rgba,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme::ThemePalette;
mod format;
mod images;
mod markdown;
pub(crate) use images::{ImageFilePaste, ImagePaste, NoteImageSelection, note_image_ranges};
use images::{ImageRow, NoteImages};
pub(crate) use markdown::plain_text;

actions!(
    hc_app_input,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectAll,
        Paste,
        Copy,
        Cut,
        Undo,
        Redo,
        Enter,
        Up,
        Down,
        NoteBold,
        NoteItalic,
        NoteUnderline
    ]
);

pub fn register_input_keybindings(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("ctrl-b", NoteBold, Some("HcAppNote")),
        gpui::KeyBinding::new("ctrl-i", NoteItalic, Some("HcAppNote")),
        gpui::KeyBinding::new("ctrl-u", NoteUnderline, Some("HcAppNote")),
        gpui::KeyBinding::new("ctrl-z", Undo, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-y", Redo, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-shift-z", Redo, Some("HcAppInput")),
        gpui::KeyBinding::new("enter", Enter, Some("HcAppInput")),
        gpui::KeyBinding::new("up", Up, Some("HcAppInput")),
        gpui::KeyBinding::new("down", Down, Some("HcAppInput")),
        gpui::KeyBinding::new("backspace", Backspace, Some("HcAppInput")),
        gpui::KeyBinding::new("delete", Delete, Some("HcAppInput")),
        gpui::KeyBinding::new("left", Left, Some("HcAppInput")),
        gpui::KeyBinding::new("right", Right, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-a", SelectAll, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-v", Paste, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-c", Copy, Some("HcAppInput")),
        gpui::KeyBinding::new("ctrl-x", Cut, Some("HcAppInput")),
    ]);
}

pub fn clamp_to_char_boundary(text: &str, byte_offset: usize) -> usize {
    let mut i = byte_offset.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub fn normalize_utf8_range(text: &str, range: Range<usize>) -> Range<usize> {
    let a = clamp_to_char_boundary(text, range.start);
    let b = clamp_to_char_boundary(text, range.end);
    if a <= b { a..b } else { b..a }
}

pub fn utf8_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(text, byte_offset);
    text[..clamped].encode_utf16().count()
}

pub fn utf16_to_utf8_offset(text: &str, utf16_offset: usize) -> usize {
    let mut utf16_count = 0usize;
    let mut byte_offset = 0usize;
    for ch in text.chars() {
        let ch_u16 = ch.len_utf16();
        if utf16_count + ch_u16 > utf16_offset {
            break;
        }
        utf16_count += ch_u16;
        byte_offset += ch.len_utf8();
    }
    byte_offset
}

struct Row {
    format: Option<markdown::Format>,
    content: RowContent,
    range: Range<usize>,
    origin: Point<Pixels>,
}
enum RowContent {
    Text(WrappedLine),
    Image(ImageRow),
}

impl Row {
    fn line_height(&self, default: Pixels) -> Pixels {
        self.format.as_ref().map_or(default, |f| f.metrics().1)
    }
    fn position(&self, idx: usize, h: Pixels) -> Point<Pixels> {
        match &self.content {
            RowContent::Text(line) => {
                let offset = idx.clamp(self.range.start, self.range.end) - self.range.start;
                let offset = self
                    .format
                    .as_ref()
                    .map_or(offset, |f| f.display_offset(offset));
                self.origin
                    + line
                        .position_for_index(offset, self.line_height(h))
                        .unwrap_or_default()
            }
            RowContent::Image(image) => {
                if idx >= self.range.end {
                    self.origin + point(px(0.), image.height() - h)
                } else {
                    self.origin
                }
            }
        }
    }

    fn height(&self, h: Pixels) -> Pixels {
        match &self.content {
            RowContent::Text(line) => {
                line.size(self.line_height(h)).height
                    + self.format.as_ref().map_or(px(0.), |f| f.metrics().2)
            }
            RowContent::Image(image) => image.height(),
        }
    }

    fn hit(&self, point: Point<Pixels>, h: Pixels) -> usize {
        match &self.content {
            RowContent::Text(line) => {
                let relative = point - self.origin;
                let h = self.line_height(h);
                let index = if relative.y >= line.size(h).height {
                    line.len()
                } else if relative.x <= px(0.) && relative.y < h {
                    0
                } else {
                    line.closest_index_for_position(relative, h)
                        .unwrap_or_else(|index| index)
                };
                self.range.start
                    + self
                        .format
                        .as_ref()
                        .map_or(index, |f| f.source_offset(index))
            }
            RowContent::Image(image) => {
                if point.y - self.origin.y < image.height() / 2. {
                    self.range.start
                } else {
                    self.range.end
                }
            }
        }
    }
}
// GPUI positions glyphs using row_index * line_height. Adding fractional
// heading heights repeatedly can round past the last selected line.
fn selection_rects(
    a: Point<Pixels>,
    b: Point<Pixels>,
    h: Pixels,
    bounds: Bounds<Pixels>,
) -> impl Iterator<Item = Bounds<Pixels>> {
    let last = ((b.y - a.y) / h).round() as usize;
    (0..=last).filter_map(move |i| {
        let top = if i == last { b.y } else { a.y + h * i as f32 };
        let left = if i == 0 { a.x } else { bounds.left() };
        let right = if i == last { b.x } else { bounds.right() };
        (right > left && top >= bounds.top() - h && top < bounds.bottom())
            .then(|| Bounds::from_corners(point(left, top), point(right, top + h)))
    })
}

#[test]
fn wrapped_heading_includes_short_third_line_at_fractional_offsets() {
    let h = px(29.7);
    let bounds = Bounds::from_corners(point(px(0.), px(0.)), point(px(810.), px(720.)));
    for y in 0..501 {
        let a = point(px(0.), px(y as f32));
        let b = point(px(535.), a.y + h * 2.);
        let lines = selection_rects(a, b, h, bounds).collect::<Vec<_>>();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2].right(), b.x);
        assert_eq!(lines[2].top(), b.y);
    }
}

type Edit = (SharedString, Range<usize>);
pub struct AppTextInput {
    focus_handle: FocusHandle,
    content: SharedString,
    placeholder: SharedString,
    selected_range: Range<usize>,
    marked_range: Option<Range<usize>>,
    rows: Vec<Row>,
    pending_formats: Vec<usize>,
    height: Pixels,
    pub(super) pane: crate::scrollbar::ScrollPaneState,
    follow: bool,
    multiline: bool,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    anchor: Option<usize>,
    note_images: Option<NoteImages>,
    allow_image_paste: bool,

    palette: ThemePalette,
    read_only: bool,
    borderless: bool,
    pill: bool,
    font_size_px: Option<f32>,
    bold: bool,
    placeholder_color: Option<u32>,
}

impl AppTextInput {
    pub fn new(
        cx: &mut Context<Self>,
        placeholder: impl Into<SharedString>,
        palette: ThemePalette,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_stop(true),
            pending_formats: Vec::new(),
            content: "".into(),
            placeholder: placeholder.into(),
            selected_range: 0..0,
            marked_range: None,
            rows: vec![],
            height: px(20.),
            pane: Default::default(),
            follow: true,
            multiline: false,
            undo: vec![],
            redo: vec![],
            anchor: None,
            note_images: None,
            allow_image_paste: false,

            palette,
            read_only: false,
            borderless: false,
            pill: false,
            font_size_px: None,
            bold: false,
            placeholder_color: None,
        }
    }

    pub fn with_placeholder_color(mut self, color: u32) -> Self {
        self.placeholder_color = Some(color);
        self
    }

    pub fn with_style(mut self, borderless: bool, pill: bool) -> Self {
        self.borderless = borderless;
        self.pill = pill;
        self
    }

    pub fn with_typography(mut self, font_size_px: f32, bold: bool) -> Self {
        self.font_size_px = Some(font_size_px);
        self.bold = bold;
        self
    }

    pub fn composing(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    pub(crate) fn with_note_images(mut self) -> Self {
        self.note_images = Some(NoteImages::default());
        self.with_image_paste()
    }

    pub(crate) fn with_image_paste(mut self) -> Self {
        self.allow_image_paste = true;
        self
    }

    pub(crate) fn note_image_selection(&self) -> NoteImageSelection {
        NoteImageSelection {
            document: self.note_images.as_ref().map(|images| images.document),
            content: self.content.clone(),
            range: self.selected_range.clone(),
        }
    }

    pub(crate) fn insert_note_image(
        &mut self,
        selection: NoteImageSelection,
        digest: &str,
        image: Arc<RenderImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.read_only
            || self.composing()
            || self.note_images.as_ref().map(|images| images.document) != selection.document
            || self.content != selection.content
            || !images::valid_digest(digest)
        {
            return false;
        }
        let mut range = self.edit_range(selection.range);
        let replacement = images::insertion(&self.content, &mut range, digest);
        let Some(images) = self.note_images.as_mut() else {
            return false;
        };
        if let Some(previous) = images.loaded.insert(digest.to_owned(), image) {
            cx.drop_image(previous, Some(window));
        }
        self.selected_range = range.clone();
        self.replace_text_in_range(None, &replacement, window, cx);
        true
    }

    pub(crate) fn set_note_image(
        &mut self,
        digest: String,
        image: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) {
        if let Some(images) = &mut self.note_images
            && images.markers.iter().any(|marker| marker.digest == digest)
        {
            if let Some(previous) = images.loaded.insert(digest, image) {
                cx.drop_image(previous, None);
            }
            cx.notify();
        }
    }

    pub(crate) fn missing_note_images(&self) -> Vec<String> {
        self.note_images
            .as_ref()
            .map_or_else(Vec::new, NoteImages::missing)
    }

    pub(crate) fn clear_note_images(&mut self, cx: &mut Context<Self>) {
        if let Some(images) = &mut self.note_images {
            images.document = images.document.wrapping_add(1);
            for (_, image) in images.loaded.drain() {
                cx.drop_image(image, None);
            }
            self.rows.clear();
            cx.notify();
        }
    }

    fn update_image_markers(&mut self) {
        self.pending_formats.clear();
        self.rows.clear();
        if let Some(images) = &mut self.note_images {
            images.markers = images::markers(&self.content).collect();
        }
    }

    fn edit_range(&self, range: Range<usize>) -> Range<usize> {
        let range = normalize_utf8_range(&self.content, range);
        self.note_images
            .as_ref()
            .map_or(range.clone(), |images| images.expand_selection(range))
    }

    fn record(&mut self) {
        if self.marked_range.is_none() {
            self.redo.clear();
            self.undo
                .push((self.content.clone(), self.selected_range.clone()));
            while self.undo.len() > 80
                || self.undo.iter().map(|e| e.0.len()).sum::<usize>() > 8 * 1024 * 1024
            {
                self.undo.remove(0);
            }
        }
        self.follow = true;
    }
    pub fn insert(&mut self, before: &str, after: &str, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let r = self.edit_range(self.selected_range.clone());
        self.record();
        let mut value = self.content.to_string();
        value.insert_str(r.end, after);
        value.insert_str(r.start, before);
        self.content = value.into();
        self.update_image_markers();
        self.marked_range = None;
        self.selected_range = r.start + before.len()..r.end + before.len();
        cx.notify();
    }
    fn travel(&mut self, undo: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.read_only || self.marked_range.is_some() {
            return;
        }
        let (prev, next) = if undo {
            (&mut self.undo, &mut self.redo)
        } else {
            (&mut self.redo, &mut self.undo)
        };
        if let Some((text, range)) = prev.pop() {
            next.push((self.content.clone(), self.selected_range.clone()));
            self.content = text;
            self.update_image_markers();
            self.selected_range = range;
            self.follow = true;
            self.notify_ime_changed(w);
            cx.notify();
        }
    }
    fn position(&self, idx: usize) -> Option<Point<Pixels>> {
        self.rows
            .iter()
            .rev()
            .find(|r| r.range.start <= idx)
            .map(|row| row.position(idx, self.height))
    }
    fn hit(&self, p: Point<Pixels>) -> usize {
        if self.content.is_empty() {
            return 0;
        }
        let Some(row) = self
            .rows
            .iter()
            .rev()
            .find(|r| r.origin.y <= p.y)
            .or(self.rows.first())
        else {
            return self.content.len();
        };
        clamp_to_char_boundary(&self.content, row.hit(p, self.height))
    }
    fn vertical(&mut self, direction: f32, window: &mut Window, cx: &mut Context<Self>) {
        let cursor = self.selected_range.end;
        if let Some(i) = self.rows.iter().rposition(|row| row.range.start <= cursor) {
            let row = &self.rows[i];
            let pos = row.position(cursor, self.height);
            let h = row.line_height(self.height);
            let bottom = |r: &Row| {
                r.origin.y + r.height(self.height)
                    - r.format.as_ref().map_or(px(0.), |f| f.metrics().2)
            };
            let image = matches!(row.content, RowContent::Image(_));
            let y = if direction < 0. && (image || pos.y <= row.origin.y) {
                let Some(prev) = i.checked_sub(1).map(|n| &self.rows[n]) else {
                    return;
                };
                bottom(prev) - prev.line_height(self.height) * 0.5
            } else if direction > 0. && (image || pos.y + h >= bottom(row) - px(0.5)) {
                let Some(next) = self.rows.get(i + 1) else {
                    return;
                };
                next.origin.y + next.line_height(self.height) * 0.5
            } else {
                pos.y + h * (direction + 0.45)
            };
            let idx = self.hit(point(pos.x, y));
            self.selected_range = idx..idx;
            self.follow = true;
            self.notify_selection_changed(window);
            cx.notify()
        }
    }
    pub fn set_text(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let s: SharedString = text.into();
        let end = s.len();
        self.content = s;
        self.anchor = None;
        if let Some(images) = &mut self.note_images {
            images.document = images.document.wrapping_add(1);
        }
        self.update_image_markers();
        self.selected_range = end..end;
        self.marked_range = None;
        self.undo.clear();
        self.redo.clear();
        self.rows.clear();
        self.pane.handle.set_offset(point(px(0.), px(0.)));
        self.follow = false;
        cx.notify();
    }

    pub fn set_palette(&mut self, palette: ThemePalette) {
        self.palette = palette;
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let norm = normalize_utf8_range(&self.content, range.clone());
        utf8_to_utf16_offset(&self.content, norm.start)
            ..utf8_to_utf16_offset(&self.content, norm.end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let a = utf16_to_utf8_offset(&self.content, range.start);
        let b = utf16_to_utf8_offset(&self.content, range.end);
        normalize_utf8_range(&self.content, a..b)
    }

    fn format_at(&self, cursor: usize) -> Option<(usize, &markdown::Format)> {
        if self.note_images.is_none() || self.marked_range.is_some() {
            return None;
        }
        let row = self
            .rows
            .iter()
            .rev()
            .find(|row| row.range.start <= cursor && cursor <= row.range.end)?;
        Some((row.range.start, row.format.as_ref()?))
    }

    fn skip_markers(&self, cursor: usize, forward: bool) -> usize {
        self.format_at(cursor).map_or(cursor, |(start, fmt)| {
            clamp_to_char_boundary(
                &self.content,
                start + fmt.skip_syntax(cursor - start, forward),
            )
        })
    }

    fn prev_grapheme(&self, offset: usize) -> usize {
        let safe = clamp_to_char_boundary(&self.content, offset);
        if let Some(marker) = self.note_images.as_ref().and_then(|images| {
            images
                .markers
                .iter()
                .find(|marker| marker.range.start < safe && safe <= marker.range.end)
        }) {
            return marker.range.start;
        }
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < safe).then_some(i))
            .unwrap_or(0)
    }

    fn next_grapheme(&self, offset: usize) -> usize {
        let safe = clamp_to_char_boundary(&self.content, offset);
        if let Some(marker) = self.note_images.as_ref().and_then(|images| {
            images
                .markers
                .iter()
                .find(|marker| marker.range.contains(&safe))
        }) {
            return marker.range.end;
        }
        self.content
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > safe).then_some(i))
            .unwrap_or(self.content.len())
    }

    fn notify_ime_changed(&self, window: &mut Window) {
        window.notify_text_input_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
    }

    fn notify_selection_changed(&mut self, window: &mut Window) {
        self.pending_formats.clear();
        window.notify_text_selection_changed(&self.focus_handle);
        window.invalidate_character_coordinates();
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.selected_range.is_empty() {
            let cursor = self.selected_range.start;
            let end = self.skip_markers(cursor, false);
            self.selected_range = if let Some((start, fmt)) = self.format_at(cursor)
                && start == end
                && fmt.prefix > 0
            {
                start..start + fmt.prefix
            } else {
                self.prev_grapheme(end)..end
            };
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        if self.selected_range.is_empty() {
            let start = self.skip_markers(self.selected_range.end, true);
            self.selected_range = start..self.next_grapheme(start);
        }
        self.replace_text_in_range(None, "", window, cx);
    }

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            return;
        }
        let pos = if self.selected_range.is_empty() {
            self.prev_grapheme(self.skip_markers(self.selected_range.start, false))
        } else {
            self.selected_range.start
        };
        self.selected_range = pos..pos;
        self.follow = true;
        self.notify_selection_changed(window);
        cx.notify();
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            return;
        }
        let pos = if self.selected_range.is_empty() {
            self.next_grapheme(self.skip_markers(self.selected_range.end, true))
        } else {
            self.selected_range.end
        };
        self.selected_range = pos..pos;
        self.follow = true;
        self.notify_selection_changed(window);
        cx.notify();
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if !self.multiline || self.read_only || self.composing() {
            return;
        }
        let mut next = String::from("\n");
        let cursor = self.selected_range.start;
        if self.selected_range.is_empty()
            && let Some((start, fmt)) = self.format_at(cursor)
        {
            let prefix = &self.content[start..start + fmt.prefix];
            let marker = match &fmt.kind {
                markdown::Kind::Bullet | markdown::Kind::Quote => Some(prefix.to_owned()),
                markdown::Kind::Number(value) => value
                    .trim_end_matches(['.', ')'])
                    .parse::<u64>()
                    .ok()
                    .map(|n| {
                        format!(
                            "{}{}. ",
                            &prefix[..prefix.len() - prefix.trim_start().len()],
                            n.saturating_add(1)
                        )
                    }),
                markdown::Kind::Task(pos, _) => {
                    let mut marker = prefix.to_owned();
                    marker.replace_range(*pos..*pos + 1, " ");
                    Some(marker)
                }
                _ => None,
            };
            let cursor = fmt.skip_closing(cursor - start) + start;
            if let Some(marker) = marker {
                if cursor == start + prefix.len()
                    && self.content[cursor..]
                        .split('\n')
                        .next()
                        .unwrap_or_default()
                        .is_empty()
                {
                    self.selected_range = start..cursor;
                    self.replace_text_in_range(None, "", window, cx);
                    return;
                }
                next.push_str(&marker);
            }
            self.selected_range = cursor..cursor;
        }
        self.replace_text_in_range(None, &next, window, cx)
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_some() {
            return;
        }
        self.selected_range = 0..self.content.len();
        self.follow = true;
        self.notify_selection_changed(window);
        cx.notify();
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let Some(clipboard) = cx.read_from_clipboard() else {
            return;
        };
        self.paste_item(clipboard, window, cx);
    }

    fn paste_item(
        &mut self,
        clipboard: ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.allow_image_paste && !self.composing() {
            let has_text = clipboard.entries().iter().any(
                |entry| matches!(entry, ClipboardEntry::String(text) if !text.text.is_empty()),
            );
            if !has_text {
                if clipboard
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, ClipboardEntry::Image(_)))
                {
                    if let Some(data) = clipboard.into_entries().find_map(|entry| match entry {
                        ClipboardEntry::Image(image) => Some(image),
                        _ => None,
                    }) {
                        cx.emit(ImagePaste {
                            data,
                            selection: self.note_image_selection(),
                        });
                    }
                    return;
                }
                if let Some(path) = clipboard.entries().iter().find_map(|entry| match entry {
                    ClipboardEntry::ExternalPaths(paths) => match paths.paths() {
                        [path] if image_file(path) => Some(path.clone()),
                        _ => None,
                    },
                    _ => None,
                }) {
                    cx.emit(ImageFilePaste {
                        path,
                        selection: self.note_image_selection(),
                    });
                    return;
                }
            }
        }
        if let Some(text) = clipboard.text() {
            let text = if self.multiline {
                text.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                text.replace(['\r', '\n'], " ")
            };
            self.replace_text_in_range(None, &text, window, cx);
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        let range = self.edit_range(self.selected_range.clone());
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[range].to_string()));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.read_only {
            return;
        }
        let range = self.edit_range(self.selected_range.clone());
        if !range.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.content[range].to_string()));
            self.replace_text_in_range(None, "", window, cx);
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);

        if !self.read_only
            && !self.composing()
            && let Some((idx, checked)) = self.rows.iter().find_map(|row| {
                let markdown::Kind::Task(pos, checked) = row.format.as_ref()?.kind else {
                    return None;
                };
                let d = event.position - row.origin;
                ((-px(26.)..px(0.)).contains(&d.x) && (px(0.)..px(24.)).contains(&d.y))
                    .then_some((row.range.start + pos, checked))
            })
            && matches!(
                self.content.get(idx - 1..idx + 2),
                Some("[ ]" | "[x]" | "[X]")
            )
        {
            self.record();
            let mut text = self.content.to_string();
            text.replace_range(idx..idx + 1, if checked { " " } else { "x" });
            self.content = text.into();
            self.anchor = None;
            self.notify_ime_changed(window);
            cx.notify();
            return;
        }
        if let Some(row) = self.rows.iter().find(|row| {
            matches!(&row.content, RowContent::Image(image) if image.bounds(row.origin).contains(&event.position))
        }) {
            self.anchor = Some(row.range.start);
            self.selected_range = row.range.clone();
            self.notify_selection_changed(window);
            cx.notify();
            return;
        }
        let idx = self.hit(event.position);
        self.anchor = Some(idx);
        self.selected_range = idx..idx;
        self.notify_selection_changed(window);
        cx.notify();
    }
}

impl gpui::EventEmitter<ImagePaste> for AppTextInput {}
impl gpui::EventEmitter<ImageFilePaste> for AppTextInput {}

fn image_file(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "bmp" | "gif" | "jpeg" | "jpg" | "png" | "webp"
            )
        })
}

impl Focusable for AppTextInput {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for AppTextInput {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: !self.selected_range.is_empty()
                && self.anchor == Some(self.selected_range.end),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.edit_range(self.range_from_utf16(&range_utf16));
        self.notify_selection_changed(window);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.content.encode_utf16().count())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.notify_ime_changed(window);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let raw_range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let mut range = self.edit_range(raw_range);
        if new_text.is_empty()
            && !range.is_empty()
            && let Some((start, fmt)) = self.format_at(range.start)
        {
            let expanded = fmt.deletion(range.start - start..range.end - start);
            range = start + expanded.start..start + expanded.end;
        }
        let cursor = self.write_selection(range, new_text).end;
        self.selected_range = self.edit_range(cursor..cursor);
        self.marked_range = None;
        self.notify_ime_changed(window);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.read_only {
            return;
        }
        let raw_range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let range = self.edit_range(raw_range);
        let range = self.write_selection(range, new_text);
        self.marked_range = (!new_text.is_empty()).then_some(range.clone());
        let ins_u16 = utf8_to_utf16_offset(&self.content, range.start);
        let len_u16 = new_text.encode_utf16().count();
        self.selected_range = new_selected_range_utf16
            .map(|sel| {
                self.range_from_utf16(
                    &(ins_u16 + sel.start.min(len_u16)..ins_u16 + sel.end.min(len_u16)),
                )
            })
            .unwrap_or_else(|| {
                let end = range.start + new_text.len();
                end..end
            });
        self.notify_ime_changed(window);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let r = self.range_from_utf16(&range_utf16);
        let a = self.position(r.start).unwrap_or(bounds.origin);
        let b = self.position(r.end).unwrap_or(a);
        Some(Bounds::new(
            a,
            gpui::size(
                if a.y == b.y {
                    (b.x - a.x).max(px(2.))
                } else {
                    px(2.)
                },
                self.format_at(r.start)
                    .map_or(self.height, |(_, fmt)| fmt.metrics().1),
            ),
        ))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(utf8_to_utf16_offset(&self.content, self.hit(point)))
    }
}
struct InputTextElement {
    input: Entity<AppTextInput>,
}

#[derive(Clone)]
enum Block {
    Text {
        format: Option<markdown::Format>,
        end: usize,
        start: usize,
        content: SharedString,
        runs: Vec<TextRun>,
    },
    Image {
        range: Range<usize>,
        small: bool,
        source: Option<Arc<RenderImage>>,
    },
}

#[derive(Clone)]
struct TextLayout {
    blocks: Vec<Block>,
    font_size: Pixels,
}

impl TextLayout {
    fn rows(&self, origin: Point<Pixels>, wrap: Option<Pixels>, window: &Window) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut y = origin.y;
        let h = self.font_size * 1.45;
        for block in &self.blocks {
            match block {
                Block::Text {
                    start,
                    end,
                    format,
                    content,
                    runs,
                } => {
                    let font_size = format.as_ref().map_or(self.font_size, |f| f.metrics().0);
                    let indent = format.as_ref().map_or(px(0.), |f| px(f.indent));
                    let wrap = wrap.map(|width| (width - indent).max(px(16.)));
                    if *start > 0
                        && format
                            .as_ref()
                            .is_some_and(|f| matches!(f.kind, markdown::Kind::Heading(_)))
                    {
                        y += px(16.);
                    }
                    let lines = window
                        .text_system()
                        .shape_text(content.clone(), font_size, runs, wrap, None)
                        .unwrap_or_default();
                    let mut start = *start;
                    for line in lines {
                        let end = if format.is_some() {
                            *end
                        } else {
                            start + line.text.len()
                        };
                        let space = wrap.map_or(px(0.), |width| (width - line.width()).max(px(0.)));
                        let shift = match format.as_ref().and_then(|fmt| fmt.alignment) {
                            Some(gpui::TextAlign::Center) => space * 0.5,
                            Some(gpui::TextAlign::Right) => space,
                            _ => px(0.),
                        };
                        let row = Row {
                            content: RowContent::Text(line),
                            format: format.clone(),
                            range: start..end,
                            origin: point(origin.x + indent + shift, y),
                        };
                        y += row.height(h);
                        rows.push(row);
                        start = end + 1;
                    }
                }
                Block::Image {
                    range,
                    small,
                    source,
                } => {
                    let row = ImageRow::new(wrap.unwrap_or(px(16.)), *small, source.clone());
                    let point = point(origin.x, y);
                    y += row.height();
                    rows.push(Row {
                        content: RowContent::Image(row),
                        format: None,
                        range: range.clone(),
                        origin: point,
                    });
                }
            }
        }
        rows
    }
}

struct PrepaintState {
    rows: Vec<Row>,
    quads: Vec<PaintQuad>,
    caret: Option<PaintQuad>,
    selection: Range<usize>,
    height: Pixels,
}
impl Element for InputTextElement {
    type RequestLayoutState = TextLayout;
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.).into();
        let input = self.input.read(cx);
        let text_style = window.text_style();
        let font_size = input
            .font_size_px
            .map(px)
            .unwrap_or_else(|| text_style.font_size.to_pixels(window.rem_size()));
        let mut font = text_style.font();
        if input.bold {
            font.weight = gpui::FontWeight::BOLD;
        }
        let (display, color) = if input.content.is_empty() {
            (
                input.placeholder.clone(),
                rgb(input.placeholder_color.unwrap_or(input.palette.text_muted)).into(),
            )
        } else {
            (
                input.content.clone(),
                rgb(input.palette.text_primary).into(),
            )
        };
        let run = TextRun {
            len: display.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let text_block = |range: Range<usize>| {
            let content = if range.start == 0 && range.end == display.len() {
                display.clone()
            } else {
                display[range.clone()].to_owned().into()
            };
            let base = TextRun {
                len: content.len(),
                ..run.clone()
            };
            let runs = if let Some(marked) = &input.marked_range {
                let start = marked.start.saturating_sub(range.start).min(content.len());
                let end = marked.end.saturating_sub(range.start).min(content.len());
                vec![
                    TextRun {
                        len: start,
                        ..base.clone()
                    },
                    TextRun {
                        len: end - start,
                        underline: Some(UnderlineStyle {
                            color: Some(rgb(input.palette.accent).into()),
                            thickness: px(1.5),
                            wavy: false,
                        }),
                        ..base.clone()
                    },
                    TextRun {
                        len: content.len() - end,
                        ..base
                    },
                ]
            } else {
                vec![base]
            };
            Block::Text {
                start: range.start,
                end: range.end,
                format: None,
                content,
                runs,
            }
        };
        let mut blocks = Vec::new();
        let mut start = 0;
        if let Some(images) = &input.note_images {
            for marker in &images.markers {
                if start < marker.range.start {
                    let end = marker.range.start
                        - usize::from(display.as_bytes()[marker.range.start - 1] == b'\n');
                    blocks.push(text_block(start..end));
                }
                blocks.push(Block::Image {
                    range: marker.range.clone(),
                    small: marker.small,
                    source: images.loaded.get(&marker.digest).cloned(),
                });
                start =
                    marker.range.end + usize::from(display[marker.range.end..].starts_with('\n'));
            }
        }
        blocks.push(text_block(start..display.len()));
        if input.note_images.is_some() && !input.content.is_empty() {
            let mut markdown = markdown::ParserState::default();
            let mut formatted = Vec::new();
            for block in blocks {
                let Block::Text {
                    mut start, content, ..
                } = block
                else {
                    formatted.push(block);
                    continue;
                };
                for line in content.split('\n') {
                    let end = start + line.len();
                    let ime = input.marked_range.as_ref().map(|r| {
                        r.start.saturating_sub(start).min(line.len())
                            ..r.end.saturating_sub(start).min(line.len())
                    });
                    let paragraph = markdown.parse(line, ime);
                    formatted.push(Block::Text {
                        start,
                        end,
                        runs: paragraph.runs(&run, input.palette),
                        format: Some(paragraph.format),
                        content: paragraph.text.into(),
                    });
                    start = end + 1;
                }
            }
            blocks = formatted;
        }
        let text_layout = TextLayout { blocks, font_size };
        let line_height = font_size * 1.45;
        let id = if input.multiline {
            // The outer pane scrolls the entire note. Measure using the same
            // wrapped runs used for painting, including IME composition.
            let text_layout = text_layout.clone();
            window.request_measured_layout(style, move |known, available, window, _| {
                let width = known
                    .width
                    .or(match available.width {
                        gpui::AvailableSpace::Definite(w) => Some(w),
                        _ => None,
                    })
                    .unwrap_or(px(16.))
                    .max(px(16.));
                let height = text_layout
                    .rows(point(px(0.), px(0.)), Some(width), window)
                    .last()
                    .map_or(line_height, |row| row.origin.y + row.height(line_height));
                gpui::size(width, px(f32::from(height.max(line_height)).ceil()))
            })
        } else {
            style.size.height = if input.font_size_px.is_some() {
                px(f32::from(line_height).ceil() + 2.)
            } else {
                window.line_height()
            }
            .into();
            window.request_layout(style, [], cx)
        };
        (id, text_layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let h = layout.font_size * 1.45;
        let wrap = input.multiline.then(|| bounds.size.width.max(px(16.)));
        let mut origin = bounds.origin;
        if !input.multiline && input.font_size_px.is_some() {
            origin.y += (bounds.size.height - h).max(px(0.)) * 0.5;
        }
        let mut rows = layout.rows(origin, wrap, window);
        let focused = input.focus_handle.is_focused(window);
        let sel = input.edit_range(input.selected_range.clone());
        let current = rows.iter().rev().find(|r| r.range.start <= sel.end);
        let caret_h = current.map_or(h, |row| row.line_height(h));
        let caret = current
            .map(|row| row.position(sel.end, h))
            .unwrap_or(bounds.origin);
        if input.follow && input.multiline && focused {
            let pane = &input.pane.handle;
            let view = pane.bounds();
            if view.size.height > px(0.) {
                let delta = if caret.y < view.top() {
                    view.top() - caret.y
                } else {
                    (view.bottom() - caret.y - caret_h).min(px(0.))
                };
                if delta != px(0.) {
                    pane.set_offset(point(px(0.), (pane.offset().y + delta).min(px(0.))));
                    window.on_next_frame(|window, _| window.refresh());
                }
            }
        }
        let dx = if input.multiline {
            px(0.)
        } else {
            (caret.x - bounds.right() + px(3.)).max(px(0.))
        };
        let mut quads = vec![];
        let shift = point(dx, px(0.));
        for row in &mut rows {
            row.origin -= shift;
            if !focused
                || sel.is_empty()
                || sel.end <= row.range.start
                || sel.start > row.range.end
                || matches!(row.content, RowContent::Image(_))
            {
                continue;
            }
            let h = row.line_height(h);
            let a = row.position(sel.start, h);
            let b = row.position(sel.end, h);
            for rect in selection_rects(a, b, h, bounds) {
                quads.push(fill(rect, rgba((input.palette.accent << 8) | 0x33)))
            }
        }
        let caret = (focused && !input.read_only && sel.is_empty()).then(|| {
            fill(
                Bounds::new(caret - shift, gpui::size(px(1.6), caret_h)),
                rgb(input.palette.accent),
            )
        });
        PrepaintState {
            rows,
            quads,
            caret,
            selection: if focused { sel } else { 0..0 },
            height: h,
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = self.input.read(cx);
        let focus_handle = state.focus_handle.clone();
        let palette = state.palette;
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        let clip = window.content_mask().bounds;
        for row in &prepaint.rows {
            let Some(format) = &row.format else {
                continue;
            };
            if row.origin.y >= clip.bottom() {
                break;
            }
            if row.origin.y + row.height(prepaint.height) <= clip.top() {
                continue;
            }
            let h = row.line_height(prepaint.height);
            format.paint(row, bounds, h, palette, window, cx);
            if let RowContent::Text(line) = &row.content {
                let _ =
                    line.paint_background(row.origin, h, gpui::TextAlign::Left, None, window, cx);
            }
        }
        for quad in prepaint.quads.drain(..) {
            window.paint_quad(quad);
        }
        for row in &prepaint.rows {
            if row.origin.y >= clip.bottom() {
                break;
            }
            if row.origin.y + row.height(prepaint.height) <= clip.top() {
                continue;
            }
            match &row.content {
                RowContent::Text(line) => {
                    let _ = line.paint(
                        row.origin,
                        row.line_height(prepaint.height),
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
                RowContent::Image(image) => {
                    let selected = prepaint.selection.start <= row.range.start
                        && row.range.end <= prepaint.selection.end;
                    image.paint(row.origin, palette, selected, window);
                }
            }
        }
        if let Some(caret) = prepaint.caret.take() {
            window.paint_quad(caret);
        }
        self.input.update(cx, |state, _| {
            state.rows = std::mem::take(&mut prepaint.rows);
            state.height = prepaint.height;
            state.follow = false;
        });
    }
}
impl Render for AppTextInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle.is_focused(window);
        let p = self.palette;
        let base = div()
            .key_context(if self.note_images.is_some() {
                "HcAppInput HcAppNote"
            } else {
                "HcAppInput"
            })
            .on_action(cx.listener(|this, _: &NoteBold, w, cx| {
                this.apply_format(1, cx);
                this.notify_ime_changed(w)
            }))
            .on_action(cx.listener(|this, _: &NoteItalic, w, cx| {
                this.apply_format(3, cx);
                this.notify_ime_changed(w)
            }))
            .on_action(cx.listener(|this, _: &NoteUnderline, w, cx| {
                this.apply_format(14, cx);
                this.notify_ime_changed(w)
            }))
            .track_focus(&self.focus_handle(cx))
            .cursor(if self.read_only {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            })
            .overflow_hidden()
            .when(self.multiline, |d| d.flex_grow(1.).flex_shrink_0())
            .on_action(cx.listener(|this, _: &Undo, w, cx| this.travel(true, w, cx)))
            .on_action(cx.listener(|this, _: &Redo, w, cx| this.travel(false, w, cx)))
            .on_action(cx.listener(|this, _: &Up, w, cx| this.vertical(-1., w, cx)))
            .on_action(cx.listener(|this, _: &Down, w, cx| this.vertical(1., w, cx)))
            .on_action(cx.listener(Self::enter))
            .on_mouse_move(cx.listener(|this, e: &gpui::MouseMoveEvent, w, cx| {
                if e.pressed_button == Some(MouseButton::Left)
                    && let Some(a) = this.anchor
                {
                    let b = this.hit(e.position);
                    this.selected_range = a.min(b)..a.max(b);
                    this.notify_selection_changed(w);
                    cx.notify()
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.anchor = None),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseUpEvent, w, cx| {
                    // A reverse drag often ends in the left gutter. GPUI delivers
                    // moves inside the hitbox only, so resolve the final endpoint.
                    if let Some(anchor) = this.anchor.take() {
                        let target = if this.rows.first().is_some_and(|r| e.position.y < r.origin.y)
                        {
                            0
                        } else {
                            this.hit(e.position)
                        };
                        this.selected_range = anchor.min(target)..anchor.max(target);
                        this.notify_selection_changed(w);
                        cx.notify();
                    }
                }),
            )
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .w_full();
        let styled = if self.borderless {
            base.px(px(0.)).py(px(0.))
        } else if self.pill {
            base.px(px(14.))
                .py(px(6.))
                .rounded_full()
                .bg(rgb(p.surface_muted))
                .border_1()
                .border_color(rgb(if focused && !self.read_only {
                    p.accent
                } else {
                    p.surface_muted
                }))
        } else {
            base.px(px(12.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(rgb(p.surface))
                .border_1()
                .border_color(rgb(if focused && !self.read_only {
                    p.accent
                } else {
                    p.border
                }))
        };
        styled.child(InputTextElement {
            input: cx.entity().clone(),
        })
    }
}

// Keep byte offsets, selection and saved text untouched. IME preedit has priority.
fn note_links(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut consumed = 0;
    text.match_indices("http")
        .filter_map(move |(start, _)| {
            if start < consumed {
                return None;
            }
            let tail = &text[start..];
            let rest = tail
                .strip_prefix("https://")
                .or_else(|| tail.strip_prefix("http://"))?;
            let len = rest
                .find(|c: char| c.is_whitespace() || "<>，。；、（）【】「」《》\"".contains(c))
                .unwrap_or(rest.len());
            let target = rest[..len].trim_end_matches(['.', ',', ';', '!', '?', ')', ']']);
            consumed = text.len() - rest.len() + len;
            (!target.is_empty()).then_some(start..text.len() - rest.len() + target.len())
        })
        .take(512)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn note_url_offsets_stay_on_utf8_boundaries_and_skip_empty_links() {
        let sample =
            "📝链接：https://example.org/图?id=1。\n还有 [站点](http://example.com) https:// ";
        let found: Vec<_> = note_links(sample).map(|r| &sample[r]).collect();
        assert_eq!(found, ["https://example.org/图?id=1", "http://example.com"]);
        assert_eq!(note_links("https://a/?url=http://b/").count(), 1);
        assert_eq!(note_links(&"https://a/ ".repeat(600)).count(), 512);
    }
    #[test]
    fn offsets_round_trip_mixed_script() {
        let text = "abc\n中文🦀e\u{301}";
        for i in (0..=text.len()).filter(|i| text.is_char_boundary(*i)) {
            assert_eq!(utf16_to_utf8_offset(text, utf8_to_utf16_offset(text, i)), i);
        }
        assert_eq!(normalize_utf8_range("🐼", 2..4), 0..4);
    }
}
