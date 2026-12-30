use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    sync::Arc,
};

use gpui::{
    BorderStyle, Bounds, Pixels, Point, RenderImage, SharedString, Size, Window, fill, point, px,
    quad, rgb, rgba, size,
};

use crate::theme::ThemePalette;

const IMAGE_PREFIX: &str = "](https://com.miui.notes/image/";
const IMAGE_PADDING: f32 = 4.;
const IMAGE_RADIUS: f32 = 8.;
const MAX_IMAGE_HEIGHT: f32 = 560.;

#[derive(Clone)]
pub(crate) struct NoteImageSelection {
    pub(super) document: Option<u64>,
    pub(super) content: SharedString,
    pub(super) range: Range<usize>,
}

pub(crate) struct ImagePaste {
    pub data: gpui::Image,
    pub selection: NoteImageSelection,
}

pub(crate) struct ImageFilePaste {
    pub path: PathBuf,
    pub selection: NoteImageSelection,
}

pub(crate) fn note_image_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    markers(text).map(|marker| marker.range)
}

pub(super) struct Marker {
    pub range: Range<usize>,
    pub digest: String,
    pub small: bool,
}

pub(super) fn valid_digest(digest: &str) -> bool {
    (1..=128).contains(&digest.len())
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        && digest != "."
        && digest != ".."
}

pub(super) fn markers(text: &str) -> impl Iterator<Item = Marker> + '_ {
    let mut parser = super::markdown::ParserState::default();
    let mut offset = 0;
    text.split_inclusive('\n').flat_map(move |line| {
        let start = offset;
        offset += line.len();
        let content = if parser.code_line(line).is_none() {
            line
        } else {
            ""
        };
        line_markers(content).map(move |mut m| {
            m.range = start + m.range.start..start + m.range.end;
            m
        })
    })
}

fn line_markers(text: &str) -> impl Iterator<Item = Marker> + '_ {
    let mut consumed = 0;
    text.match_indices(IMAGE_PREFIX)
        .filter_map(move |(prefix, _)| {
            if prefix < consumed {
                return None;
            }
            let line = text[consumed..prefix].rsplit('\n').next()?;
            let start = prefix - line.len() + line.rfind("![")?;
            if text[start + 2..prefix].contains(['[', ']'])
                || (start > 0 && text.as_bytes()[start - 1] == b'\\')
            {
                return None;
            }
            let path = prefix + IMAGE_PREFIX.len();
            let end = path + text[path..].find([')', '\n'])?;
            if text.as_bytes()[end] != b')' {
                return None;
            }
            let (digest, query) = text[path..end]
                .split_once('?')
                .unwrap_or((&text[path..end], ""));
            if !valid_digest(digest) || !matches!(query, "" | "size=full" | "size=small") {
                return None;
            }
            consumed = end + 1;
            Some(Marker {
                range: start..consumed,
                digest: digest.into(),
                small: query == "size=small",
            })
        })
}

pub(super) fn insertion(text: &str, range: &mut Range<usize>, digest: &str) -> String {
    // Consume the next line break if present, then put it back as part of the
    // insertion so the caret lands immediately after that line break.
    if text[range.end..].starts_with('\n') {
        range.end += 1;
    }
    let start = if range.start == 0 || text[..range.start].ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{start}![](https://com.miui.notes/image/{digest}?size=full)\n")
}

#[derive(Default)]
pub(super) struct NoteImages {
    pub document: u64,
    pub markers: Vec<Marker>,
    pub loaded: HashMap<String, Arc<RenderImage>>,
}

impl NoteImages {
    pub fn missing(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.markers
            .iter()
            .filter(|marker| {
                !self.loaded.contains_key(&marker.digest) && seen.insert(&marker.digest)
            })
            .map(|marker| marker.digest.clone())
            .collect()
    }

    /// Keep navigation and editing at whole-image boundaries, even if an IME
    /// or a platform selection requests part of the underlying Markdown.
    pub fn expand_selection(&self, mut range: Range<usize>) -> Range<usize> {
        for marker in &self.markers {
            if marker.range.start >= range.end {
                break;
            }
            let inside = |index| marker.range.start < index && index < marker.range.end;
            if range.is_empty() && inside(range.start) {
                let edge = if range.start - marker.range.start < marker.range.end - range.start {
                    marker.range.start
                } else {
                    marker.range.end
                };
                return edge..edge;
            }
            if inside(range.start) {
                range.start = marker.range.start;
            }
            if inside(range.end) {
                range.end = marker.range.end;
            }
        }
        range
    }
}

pub(super) struct ImageRow {
    image: Option<Arc<RenderImage>>,
    size: Size<Pixels>,
}

impl ImageRow {
    pub fn new(width: Pixels, small: bool, image: Option<Arc<RenderImage>>) -> Self {
        let width = width.min(px(crate::theme::NOTE_COLUMN_MAX)) * if small { 0.5 } else { 1. };
        let size = image
            .as_ref()
            .map(|image| image.size(0))
            .filter(|size| size.width.0 > 0 && size.height.0 > 0)
            .map_or(size(width, px(120.)), |source| {
                let ratio = source.height.0 as f32 / source.width.0 as f32;
                let width = width.min(px(MAX_IMAGE_HEIGHT / ratio));
                size(width, width * ratio)
            });
        Self { image, size }
    }

    pub fn height(&self) -> Pixels {
        self.size.height + px(2. * IMAGE_PADDING)
    }

    pub fn bounds(&self, origin: Point<Pixels>) -> Bounds<Pixels> {
        Bounds::new(origin + point(px(0.), px(IMAGE_PADDING)), self.size)
    }

    pub fn paint(
        &self,
        origin: Point<Pixels>,
        p: ThemePalette,
        selected: bool,
        window: &mut Window,
    ) {
        let bounds = self.bounds(origin);
        let radius = px(IMAGE_RADIUS);
        window.paint_quad(fill(bounds, rgb(p.surface_muted)).corner_radii(radius));
        if let Some(image) = &self.image {
            let _ = window.paint_image(bounds, bounds, radius.into(), image.clone(), 0, false);
        }
        window.paint_quad(quad(
            bounds,
            radius,
            rgba(if selected { (p.accent << 8) | 0x33 } else { 0 }),
            px(1.),
            rgb(if selected { p.accent } else { p.border_subtle }),
            BorderStyle::Solid,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_and_portrait_note_images_fit_without_cropping() {
        let wide = crate::gallery::GalleryView::render_image(16, 9, vec![255; 576]).unwrap();
        let row = ImageRow::new(px(1222.), false, Some(wide));
        assert_eq!(row.size, size(px(988.), px(555.75)));
        let tall = crate::gallery::GalleryView::render_image(1, 4, vec![255; 16]).unwrap();
        let row = ImageRow::new(px(988.), false, Some(tall));
        assert_eq!(row.size, size(px(140.), px(560.)));
    }

    #[test]
    fn images_follow_the_text_width_without_stretching() {
        let source = crate::gallery::GalleryView::render_image(4, 3, vec![255; 48]).unwrap();
        for (small, width) in [(false, 640.), (true, 320.)] {
            let row = ImageRow::new(px(640.), small, Some(source.clone()));
            assert_eq!(row.size, size(px(width), px(width * 0.75)));
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "uses the Windows GPUI renderer with a hidden test window"]
    fn editor_image_clipboard_and_undo() {
        use super::super::AppTextInput;
        use gpui::{AppContext, ClipboardEntry, ExternalPaths, WindowOptions};
        use std::{cell::Cell, rc::Rc};
        let events = Rc::new(Cell::new(0));
        let observed = events.clone();
        gpui_platform::application().run(move |cx| {
            let editor = cx.new(|cx| {
                AppTextInput::new(
                    cx,
                    "",
                    ThemePalette::for_mode(crate::theme::ThemeMode::Light),
                )
                .multiline()
                .with_note_images()
            });
            let seen = observed.clone();
            cx.subscribe(&editor, move |_, e: &ImagePaste, _| {
                assert_eq!(e.data.bytes, [1, 2, 3]);
                seen.set(seen.get() | 1);
            })
            .detach();
            cx.subscribe(&editor, move |_, e: &ImageFilePaste, _| {
                assert_eq!(e.path, PathBuf::from("example.png"));
                observed.set(observed.get() | 2);
            })
            .detach();
            let handle = cx.open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                move |_, _| editor,
            );
            cx.spawn(async move |cx| {
                let result = handle.await;
                cx.update(|cx| {
                    result
                        .unwrap()
                        .update(cx, |input, window, cx| {
                            let bytes =
                                gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2, 3]);
                            input.paste_item(bytes.into(), window, cx);
                            let paths = ExternalPaths(smallvec::smallvec!["example.png".into()]);
                            input.paste_item(
                                ClipboardEntry::ExternalPaths(paths).into(),
                                window,
                                cx,
                            );
                            assert!(input.text().is_empty());
                            input.paste_item("前后".to_string().into(), window, cx);
                            input.selected_range = 3..3;
                            let selection = input.note_image_selection();
                            let pixels =
                                crate::gallery::GalleryView::render_image(2, 2, vec![255; 16])
                                    .unwrap();
                            assert!(input.insert_note_image(
                                selection.clone(),
                                "a.jpg",
                                pixels.clone(),
                                window,
                                cx
                            ));
                            assert_eq!(
                                input.text(),
                                "前\n![](https://com.miui.notes/image/a.jpg?size=full)\n后"
                            );
                            assert!(input.missing_note_images().is_empty());
                            input.travel(true, window, cx);
                            assert_eq!(input.text(), "前后");
                            input.travel(false, window, cx);
                            assert_eq!(markers(input.text()).count(), 1);
                            input.clear_note_images(cx);
                            input.set_text("前后", cx);
                            assert!(
                                !input.insert_note_image(selection, "a.jpg", pixels, window, cx)
                            );
                        })
                        .unwrap();
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert_eq!(events.get(), 3);
    }

    #[test]
    fn insertion_breaks_paragraphs_without_extra_blank_lines() {
        let middle = "中".len();
        let marker = "![](https://com.miui.notes/image/a.jpg?size=full)";
        assert_eq!(
            insertion("中文", &mut (middle..middle), "a.jpg"),
            format!("\n{marker}\n")
        );
        let mut range = 1..1;
        let mut text = "\n\n".to_string();
        let replacement = insertion(&text, &mut range, "a.jpg");
        text.replace_range(range, &replacement);
        assert_eq!(text, format!("\n{marker}\n"));
    }

    #[test]
    fn marker_parsing_preserves_utf8_offsets_and_selection_boundaries() {
        let first = "![](https://com.miui.notes/image/img_a.jpg?size=full)";
        let second = "![图](https://com.miui.notes/image/img_b.png?size=small)";
        let body = format!("📝{first}\n{second}\nhttps://example.org");
        let images = NoteImages {
            markers: markers(&body).collect(),
            ..Default::default()
        };
        assert_eq!(images.missing(), ["img_a.jpg", "img_b.png"]);
        assert_eq!(&body[images.markers[0].range.clone()], first);
        assert_eq!(&body[images.markers[1].range.clone()], second);
        assert!(!images.markers[0].small);
        assert!(images.markers[1].small);
        let a = &images.markers[0].range;
        let b = &images.markers[1].range;
        assert_eq!(
            images.expand_selection(a.start + 1..a.start + 1),
            a.start..a.start
        );
        assert_eq!(
            images.expand_selection(a.start + 1..b.end - 1),
            a.start..b.end
        );
        assert_eq!(
            markers("![](https://com.miui.notes/image/../../bad.png) ![](https://com.miui.notes/image/img.png?unknown=x)").count(),
            0,
        );
    }
}
