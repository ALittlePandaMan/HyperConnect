//! Project one source paragraph into editable, styled text. Byte offsets used by
//! the clipboard, undo stack, IME and the cloud sync code always refer to source.
use super::format::{Mark, inline_marks};
use super::*;

const HIDDEN: u16 = 1;
const BOLD: u16 = 2;
const ITALIC: u16 = 4;
const STRIKE: u16 = 8;
const UNDERLINE: u16 = 16;
const HIGHLIGHT: u16 = 32;
const CODE: u16 = 64;
const LINK: u16 = 128;
const COMPOSING: u16 = 256;
const CLOSING: u16 = 512;

#[derive(Clone, Default, PartialEq, Debug)]
pub(super) enum Kind {
    #[default]
    Paragraph,
    Heading(u8),
    Quote,
    Bullet,
    Number(String),
    Task(usize, bool),
    Divider,
    Code,
    Fence,
}

#[derive(Default, Clone)]
pub(super) struct Format {
    pub kind: Kind,
    pub indent: f32,
    pub prefix: usize,
    pub alignment: Option<gpui::TextAlign>,
    pairs: Vec<Mark>,
    gaps: Vec<(Range<usize>, bool)>,
}

impl Format {
    pub fn metrics(&self) -> (Pixels, Pixels, Pixels) {
        let (size, height, after) = match self.kind {
            Kind::Heading(1) => (22., 29.7, 16.),
            Kind::Heading(2) => (20., 28., 12.),
            Kind::Heading(3) => (18., 26.1, 12.),
            Kind::Heading(_) => (16., 24., 8.),
            Kind::Code => (14., 21., 0.),
            Kind::Fence => (14., 16., 0.),
            Kind::Divider => (16., 41., 0.),
            Kind::Bullet | Kind::Number(_) | Kind::Task(..) => (16., 24., 8.),
            _ => (16., 24., 12.),
        };
        (px(size), px(height), px(after))
    }

    pub fn display_offset(&self, source: usize) -> usize {
        let mut offset = source;
        for (gap, _) in &self.gaps {
            if gap.start >= source {
                break;
            }
            offset -= source.min(gap.end) - gap.start;
        }
        offset
    }

    pub fn source_offset(&self, display: usize) -> usize {
        let mut offset = display;
        for (gap, closing) in &self.gaps {
            if gap.start > offset || (gap.start == offset && *closing) {
                break;
            }
            offset += gap.len();
        }
        offset
    }

    pub fn skip_closing(&self, mut pos: usize) -> usize {
        for (gap, closing) in &self.gaps {
            if *closing && gap.contains(&pos) {
                pos = gap.end;
            }
        }
        pos
    }

    pub fn skip_syntax(&self, mut offset: usize, forward: bool) -> usize {
        if forward {
            for (gap, _) in &self.gaps {
                if gap.contains(&offset) {
                    offset = gap.end;
                }
            }
        } else {
            for (gap, _) in self.gaps.iter().rev() {
                if offset > gap.start && offset <= gap.end {
                    offset = gap.start;
                }
            }
        }
        offset
    }

    // Delete a delimiter pair with its last visible character. Keep any
    // surrounding heading/list prefix so typing can continue in that block.
    pub fn deletion(&self, mut selection: Range<usize>) -> Range<usize> {
        for mark in &self.pairs {
            if selection.start <= mark.open.end && selection.end >= mark.close.start {
                selection.start = selection.start.min(mark.open.start);
                selection.end = selection.end.max(mark.close.end);
            }
        }
        selection
    }

    pub fn paint(
        &self,
        row: &Row,
        bounds: Bounds<Pixels>,
        h: Pixels,
        p: ThemePalette,
        window: &mut Window,
        cx: &mut App,
    ) {
        let height = row.height(h) - self.metrics().2;
        let origin = row.origin;
        let rect = |w, x, y, height| {
            Bounds::new(
                point(origin.x - px(x), origin.y + px(y)),
                gpui::size(px(w), height),
            )
        };
        let accent = if p.is_dark { 0xffc73a } else { 0xffbb0f };
        let label = |s: String, x: f32, color: u32, window: &mut Window, cx: &mut App| {
            let line = window.text_system().shape_line(
                s.clone().into(),
                px(16.),
                &[TextRun {
                    len: s.len(),
                    font: window.text_style().font(),
                    color: rgb(color).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }],
                None,
            );
            let _ = line.paint(
                point(origin.x - px(x), origin.y),
                h,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
        };
        match &self.kind {
            Kind::Quote => window.paint_quad(
                fill(rect(2., 18., 0., height), rgb(p.text_muted)).corner_radii(px(1.5)),
            ),
            Kind::Divider => window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left(), origin.y + h * 0.5),
                    gpui::size(bounds.size.width, px(1.)),
                ),
                rgb(p.border),
            )),
            Kind::Code | Kind::Fence => window.paint_quad(fill(
                Bounds::new(
                    point(bounds.left(), origin.y),
                    gpui::size(bounds.size.width, height),
                ),
                rgb(p.surface_muted),
            )),
            Kind::Bullet => window.paint_quad(
                fill(rect(6., 19., 9., px(6.)), rgb(p.text_primary)).corner_radii(px(2.5)),
            ),
            Kind::Number(number) => label(number.clone(), self.indent, p.text_primary, window, cx),
            Kind::Task(_, checked) => {
                let square = rect(18., 25., 3., px(18.));
                window.paint_quad(gpui::quad(
                    square,
                    px(4.),
                    rgb(if *checked { accent } else { p.surface }),
                    px(1.4),
                    rgb(if *checked { accent } else { p.text_muted }),
                    gpui::BorderStyle::Solid,
                ));
                if *checked {
                    label("✓".into(), 22., 0xffffff, window, cx);
                }
            }
            _ => {}
        }
    }
}

fn set(flags: &mut [u16], range: Range<usize>, value: u16) {
    for flag in &mut flags[range] {
        *flag |= value;
    }
}

fn wrap(flags: &mut [u16], range: Range<usize>, open: usize, close: usize, style: u16) {
    if range.len() < open + close {
        return;
    }
    set(flags, range.start..range.start + open, HIDDEN);
    set(flags, range.start + open..range.end - close, style);
    set(flags, range.end - close..range.end, HIDDEN | CLOSING);
}

// Use the same delimiter pairs for drawing, deleting and toolbar toggles.
fn inline(text: &str, flags: &mut [u16], start: usize, format: &mut Format) {
    if text.is_empty() {
        return;
    }
    for (id, mark) in inline_marks(text) {
        let style = match id {
            1 => BOLD,
            3 => ITALIC,
            5 => STRIKE,
            10 => CODE,
            11 => LINK,
            14 => UNDERLINE,
            15 => HIGHLIGHT,
            _ => continue,
        };
        wrap(
            flags,
            mark.open.start..mark.close.end,
            mark.open.len(),
            mark.close.len(),
            style,
        );
        format.pairs.push(Mark {
            open: start + mark.open.start..start + mark.open.end,
            close: start + mark.close.start..start + mark.close.end,
        });
    }
    for link in super::note_links(text) {
        if flags[link.start] & (CODE | HIDDEN) == 0 {
            set(flags, link, LINK);
        }
    }
}

fn run(base: &TextRun, flags: u16, len: usize, kind: &Kind, p: ThemePalette) -> TextRun {
    let mut run = base.clone();
    run.len = len;
    run.color = rgb(if p.is_dark { 0xf2f2f2 } else { 0x191919 }).into();
    if matches!(kind, Kind::Heading(_)) {
        run.font.weight = gpui::FontWeight::SEMIBOLD;
        run.color = rgb(if p.is_dark { 0xffffff } else { 0 }).into();
    }
    if flags & BOLD != 0 {
        run.font.weight = gpui::FontWeight::BOLD;
    }
    if flags & ITALIC != 0 {
        run.font.style = gpui::FontStyle::Italic;
    }
    if matches!(kind, Kind::Quote) {
        run.color = rgb(p.text_secondary).into();
    }
    if matches!(kind, Kind::Task(_, true)) {
        run.color = rgb(p.text_muted).into();
    }
    if flags & LINK != 0 {
        run.color = rgb(if p.is_dark { 0xffc73a } else { 0xffbb0f }).into();
    }
    if flags & (LINK | UNDERLINE | COMPOSING) != 0 {
        run.underline = Some(UnderlineStyle {
            color: Some(if flags & COMPOSING != 0 {
                rgb(p.accent).into()
            } else {
                run.color
            }),
            thickness: px(1.),
            wavy: false,
        });
    }
    if flags & STRIKE != 0 {
        run.strikethrough = Some(gpui::StrikethroughStyle {
            thickness: px(1.),
            color: Some(run.color),
        });
    }
    if flags & CODE != 0 {
        run.font.family = "Consolas".into();
        run.color = rgb(p.text_secondary).into();
        run.background_color = Some(rgb(p.surface_muted).into());
    }
    if flags & HIGHLIGHT != 0 {
        run.background_color = Some(rgba(if p.is_dark { 0xffd50033 } else { 0xffd5004d }).into());
    }
    run
}

#[derive(Default)]
pub(super) struct ParserState {
    fence: Option<(u8, usize)>,
}

pub(super) struct Paragraph {
    pub format: Format,
    pub text: String,
    styles: Vec<(u16, usize)>,
}

impl Paragraph {
    pub fn runs(&self, base: &TextRun, p: ThemePalette) -> Vec<TextRun> {
        self.styles
            .iter()
            .map(|&(flags, len)| run(base, flags, len, &self.format.kind, p))
            .collect()
    }
}

impl ParserState {
    pub(super) fn code_line(&mut self, line: &str) -> Option<Kind> {
        let stripped = line.trim_start();
        let marker = stripped.bytes().next().unwrap_or(0);
        let ticks = stripped.bytes().take_while(|&b| b == marker).count();
        if let Some((opening, n)) = self.fence {
            if marker == opening && ticks >= n && stripped[ticks..].trim().is_empty() {
                self.fence = None;
                return Some(Kind::Fence);
            }
            Some(Kind::Code)
        } else if matches!(marker, 96 | b'~') && ticks >= 3 {
            self.fence = Some((marker, ticks));
            Some(Kind::Fence)
        } else {
            None
        }
    }

    pub fn parse(&mut self, line: &str, marked: Option<Range<usize>>) -> Paragraph {
        let mut flags = vec![0u16; line.len()];
        let mut format = Format::default();
        let stripped = line.trim_start();
        let ticks = stripped.bytes().take_while(|&b| b == b'#').count();
        let mut start = 0;
        if let Some(kind) = self.code_line(line) {
            flags.fill(match kind {
                Kind::Code => CODE,
                _ if self.fence.is_none() => HIDDEN | CLOSING,
                _ => HIDDEN,
            });
            format.kind = kind;
            format.indent = 16.;
        } else if matches!(stripped.trim_end(), "---" | "***" | "___") {
            format.kind = Kind::Divider;
            flags.fill(HIDDEN);
            format.prefix = line.len();
        } else {
            if (4..=6).contains(&ticks) && stripped[ticks..].starts_with(' ') {
                format.kind = Kind::Heading(ticks as u8);
                start = line.len() - stripped.len() + ticks + 1;
                set(&mut flags, 0..start, HIDDEN);
            } else if let Some((id, prefix)) = super::format::line_marker(line) {
                start = prefix.end;
                let token = &line[prefix.clone()];
                format.kind = match id {
                    12 => Kind::Heading(1),
                    0 => Kind::Heading(2),
                    13 => Kind::Heading(3),
                    4 => {
                        let pos = prefix.start + token.find('[').unwrap_or_default() + 1;
                        Kind::Task(pos, matches!(line.as_bytes().get(pos), Some(b'x' | b'X')))
                    }
                    6 => Kind::Bullet,
                    7 => Kind::Number(token.trim().to_owned()),
                    9 => Kind::Quote,
                    8 => Kind::Divider,
                    _ => Kind::Paragraph,
                };
                format.indent = prefix.start as f32 * 6.
                    + match &format.kind {
                        Kind::Quote => 18.,
                        Kind::Number(value) => (value.len() as f32 * 9. + 12.).max(28.),
                        Kind::Bullet | Kind::Task(..) => 28.,
                        _ => 0.,
                    };
                set(&mut flags, 0..start, HIDDEN);
            }
            format.prefix = start;
            let mut end = line.len();
            for (open, close, align) in [
                ("<center>", "</center>", gpui::TextAlign::Center),
                ("<right>", "</right>", gpui::TextAlign::Right),
            ] {
                if line[start..].starts_with(open) && line.ends_with(close) {
                    set(&mut flags, start..start + open.len(), HIDDEN);
                    start += open.len();
                    end -= close.len();
                    set(&mut flags, end..line.len(), HIDDEN | CLOSING);
                    format.pairs.push(Mark {
                        open: start - open.len()..start,
                        close: end..line.len(),
                    });
                    format.alignment = Some(align);
                    break;
                }
            }
            let body = &line[start..end];
            inline(body, &mut flags[start..end], start, &mut format);
            format.pairs.sort_by_key(|m| m.close.end - m.open.start);
        }
        if let Some(range) = marked {
            flags[range].fill(COMPOSING);
        }
        let mut output = String::new();
        let mut styles = Vec::new();
        let mut pos = 0;
        while pos < line.len() {
            let flag = flags[pos];
            let first = pos;
            while pos < line.len() && flags[pos] == flag {
                pos += 1;
            }
            if flag & HIDDEN != 0 {
                format.gaps.push((first..pos, flag & CLOSING != 0));
            } else {
                output.push_str(&line[first..pos]);
                styles.push((flag, pos - first));
            }
        }
        Paragraph {
            text: output,
            styles,
            format,
        }
    }
}

pub(crate) fn plain_text(text: &str, replacement: &str) -> String {
    let mut parser = ParserState::default();
    let mut output = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            output.push('\n');
        }
        let mut start = 0;
        if parser.fence.is_none() {
            for image in super::note_image_ranges(line) {
                output.push_str(&parser.parse(&line[start..image.start], None).text);
                output.push_str(replacement);
                start = image.end;
            }
        }
        output.push_str(&parser.parse(&line[start..], None).text);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headings_highlight_and_source_offsets() {
        for line in ["# <mark>test云端笔记功能</mark>", "# ==test云端笔记功能=="] {
            let value = ParserState::default().parse(line, None);
            assert_eq!(value.text, "test云端笔记功能");
            assert_eq!(value.format.kind, Kind::Heading(1));
            assert_eq!(value.styles, [(HIGHLIGHT, value.text.len())]);
            for (i, _) in value.text.char_indices() {
                let source = value.format.source_offset(i);
                assert_eq!(source, line.find("test").unwrap() + i);
                assert_eq!(value.format.display_offset(source), i);
            }
        }
    }
    #[test]
    fn inline_marks_ime_and_fences() {
        let mut md = ParserState::default();
        let p = md.parse(
            "**粗** *斜* <u>线</u> ~~删~~ [跳转](https://example.org) `==码==`",
            None,
        );
        assert_eq!(p.text, "粗 斜 线 删 跳转 ==码==");
        for flag in [BOLD, ITALIC, UNDERLINE, STRIKE, LINK, CODE] {
            assert!(p.styles.iter().any(|&(style, _)| style == flag));
        }
        assert_eq!(
            md.parse("- [x] 完成", None).format.kind,
            Kind::Task(3, true)
        );
        assert_eq!(md.parse("## 你好", Some(3..6)).styles[0], (COMPOSING, 3));
        assert_eq!(md.parse("```rs", None).text, "");
        assert_eq!(md.parse("# **literal**", None).text, "# **literal**");
        assert_eq!(md.parse("```", None).text, "");
        assert_eq!(md.parse("**未闭合", None).text, "**未闭合");
    }

    #[test]
    fn code_samples_are_not_cloud_attachments_or_toolbar_targets() {
        let marker = "![](https://com.miui.notes/image/x.jpg?size=full)";
        let body = format!("\x60\x60\x60md\n{marker}\n# 示例\n\x60\x60\x60\n{marker}");
        let index = body.find("示例").unwrap();
        assert_eq!(images::markers(&body).count(), 1);
        assert!(super::super::format::toolbar_edit(&body, index..index, 1).is_none());
        assert_eq!(
            plain_text(&body, "[图片]"),
            format!("\n{marker}\n# 示例\n\n[图片]")
        );
    }

    #[test]
    fn nested_marks_deletion_alignment_and_lists() {
        let mut md = ParserState::default();
        let p = md.parse("## <right>==**图**==</right>", None);
        assert_eq!(p.text, "图");
        assert_eq!(p.styles, [(HIGHLIGHT | BOLD, 3)]);
        assert_eq!(p.format.alignment, Some(gpui::TextAlign::Right));
        let start = p.format.source_offset(0);
        assert_eq!(
            p.format.deletion(start..start + 3),
            3.."## <right>==**图**==</right>".len()
        );
        assert_eq!(md.parse("###### 标题", None).format.kind, Kind::Heading(6));
        assert_eq!(
            md.parse("16. 第二段", None).format.kind,
            Kind::Number("16.".into())
        );
        assert_eq!(
            md.parse("- [ ] 未完成", None).format.kind,
            Kind::Task(3, false)
        );
        assert_eq!(md.parse("> 这段是引用", None).text, "这段是引用");
        assert_eq!(md.parse("---", None).format.kind, Kind::Divider);
        assert_eq!(md.parse("**", None).text, "**");
        assert_eq!(md.parse("****", None).text, "");
        assert_eq!(
            md.parse("普通 <script> 标签", None).text,
            "普通 <script> 标签"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "uses a hidden Windows GPUI window to draw and edit synthetic paragraphs"]
    fn editor_markdown_render_and_edit() {
        use gpui::{AppContext, WindowOptions};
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
            let handle = cx.open_window(
                WindowOptions {
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                move |_, _| editor,
            );
            cx.spawn(async move |cx| {
                let handle = handle.await.unwrap();
                cx.update(|cx| {
                    let draw = |cx: &mut App| {
                        gpui::AnyWindowHandle::from(handle)
                            .update(cx, |_, win, cx| win.draw(cx).clear(cx))
                            .unwrap();
                    };
                    handle
                        .update(cx, |input, _, cx| {
                            input.set_text(
                                "# <mark>测试</mark>\n\n- [ ] 任务\n> 引用\n---\n**加粗**\n## 次级",
                                cx,
                            );
                        })
                        .unwrap();
                    draw(cx);
                    handle
                        .update(cx, |input, window, cx| {
                            assert_eq!(input.rows.len(), 7);
                            let row = &input.rows[0];
                            let RowContent::Text(line) = &row.content else {
                                panic!()
                            };
                            assert_eq!(&*line.text, "测试");
                            assert_eq!(line.font_size(), px(22.));
                            assert_eq!(row.hit(row.origin, input.height), 8);
                            assert!(row.position(11, input.height).x > row.origin.x);
                            input.selected_range = 11..11;
                            input.backspace(&Backspace, window, cx);
                            assert!(input.text().starts_with("# <mark>试</mark>"));
                            input.travel(true, window, cx);
                            assert!(input.text().starts_with("# <mark>测试</mark>"));
                            input.set_text("示例", cx);
                            input.selected_range = 0..6;
                            input.apply_format(12, cx);
                            input.apply_format(15, cx);
                            assert_eq!(input.text(), "# ==示例==");
                        })
                        .unwrap();
                    draw(cx);
                    handle
                        .update(cx, |input, window, cx| {
                            let RowContent::Text(line) = &input.rows[0].content else {
                                panic!()
                            };
                            assert_eq!(&*line.text, "示例");
                            assert!(input.format_active(12) && input.format_active(15));
                            input.selected_range = 10..10;
                            input.enter(&Enter, window, cx);
                            assert_eq!(input.text(), "# ==示例==\n");
                            input.set_text("", cx);
                            input.apply_format(1, cx);
                            assert!(input.format_active(1));
                            assert!(input.text().is_empty());
                            input.replace_and_mark_text_in_range(None, "zhong", None, window, cx);
                            input.replace_text_in_range(None, "中", window, cx);
                            assert_eq!(input.text(), "**中**");
                            input.apply_format(1, cx);
                            input.replace_text_in_range(None, "文", window, cx);
                            assert_eq!(input.text(), "**中**文");
                            input.set_text("3. 示例", cx);
                        })
                        .unwrap();
                    draw(cx);
                    handle
                        .update(cx, |input, window, cx| {
                            input.enter(&Enter, window, cx);
                            assert_eq!(input.text(), "3. 示例\n4. ");
                        })
                        .unwrap();
                    cx.quit();
                });
            })
            .detach();
        });
    }
}
