use super::*;
use crate::note_widgets::FORMATS;
use pulldown_cmark::{Event, Options, Parser, Tag};

fn line_space(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

/// Locate a Markdown block marker without consuming the paragraph's indentation.
pub(super) fn line_marker(line: &str) -> Option<(usize, Range<usize>)> {
    let body = line_space(line);
    let start = line.len() - body.len();
    if body.is_empty() {
        return None;
    }
    let spaced = |length: usize| {
        let tail = &body[length..];
        (tail.is_empty() || tail.starts_with([' ', '\t']))
            .then(|| start..start + body.len() - line_space(tail).len())
    };
    let first = body.as_bytes()[0];
    if matches!(first, b'-' | b'*' | b'_') {
        let mut count = 0;
        if body.bytes().all(|b| match b {
            b if b == first => {
                count += 1;
                true
            }
            b' ' | b'\t' => true,
            _ => false,
        }) && count >= 3
        {
            return Some((8, start..line.len()));
        }
    }
    match first {
        b'#' => {
            let level = body.bytes().take_while(|&c| c == b'#').count();
            let idx = match level {
                1 => 12,
                2 => 0,
                3 => 13,
                _ => return None,
            };
            spaced(level).map(|range| (idx, range))
        }
        b'>' => Some((9, start..start + body.len() - line_space(&body[1..]).len())),
        b'-' | b'+' | b'*' => {
            let range = spaced(1)?;
            let rest = &line[range.end..];
            if range.end > start + 1
                && let Some(mark) = ["[ ]", "[x]", "[X]"]
                    .into_iter()
                    .find(|mark| rest.starts_with(mark))
                && let Some(range) = spaced(range.end - start + mark.len())
            {
                Some((4, range))
            } else {
                Some((6, range))
            }
        }
        b'0'..=b'9' => {
            let digits = body.bytes().take_while(u8::is_ascii_digit).count();
            (digits <= 9 && matches!(body.as_bytes().get(digits), Some(b'.' | b')')))
                .then(|| spaced(digits + 1).map(|range| (7, range)))
                .flatten()
        }
        _ => None,
    }
}

fn block_format(idx: usize) -> bool {
    matches!(idx, 0 | 4 | 6 | 7 | 9 | 12 | 13)
}

fn selected_lines(text: &str, selection: &Range<usize>) -> Range<usize> {
    let start = text[..selection.start].rfind('\n').map_or(0, |i| i + 1);
    let end = selection.end
        - usize::from(!selection.is_empty() && text.as_bytes()[selection.end - 1] == b'\n');
    let end = text[end..].find('\n').map_or(text.len(), |i| end + i);
    start..end
}

fn lines(text: &str, range: Range<usize>) -> impl Iterator<Item = (usize, &str)> {
    let mut start = range.start;
    text[range].split('\n').map(move |line| {
        let offset = start;
        start += line.len() + 1;
        (offset, line)
    })
}

fn body_start(line: &str) -> usize {
    line_marker(line).map_or(0, |(_, marker)| marker.end)
}

fn image_only(line: &str) -> bool {
    let body = line[body_start(line)..].trim();
    images::note_image_ranges(body).next() == Some(0..body.len())
}

#[derive(Debug)]
struct Change {
    range: Range<usize>,
    text: String,
}

impl Change {
    fn new(range: Range<usize>, text: &str) -> Self {
        Self {
            range,
            text: text.into(),
        }
    }

    fn remove(range: Range<usize>) -> Self {
        Self::new(range, "")
    }
}

fn remap(index: usize, changes: &[Change], after_insert: bool) -> usize {
    let mut prev = 0;
    let mut pos = 0;
    for change in changes {
        if index < change.range.start
            || (index == change.range.start && !after_insert && change.range.is_empty())
        {
            return pos + (index - prev);
        }
        pos += change.range.start - prev + change.text.len();
        prev = change.range.end;
        if index < prev {
            return pos;
        }
    }
    pos + (index - prev)
}

fn replace(
    text: &str,
    selection: Range<usize>,
    mut changes: Vec<Change>,
) -> Option<(String, Range<usize>)> {
    if changes.is_empty() {
        return None;
    }
    changes.sort_by_key(|change| (change.range.start, change.range.end));
    let mut content = String::with_capacity(text.len());
    let mut start = 0;
    for change in &changes {
        content.push_str(text.get(start..change.range.start)?);
        content.push_str(&change.text);
        start = change.range.end;
    }
    content.push_str(&text[start..]);
    let start = remap(selection.start, &changes, true);
    let end = remap(selection.end, &changes, selection.is_empty()).max(start);
    Some((content, start..end))
}

fn block_edit(text: &str, selection: Range<usize>, idx: usize) -> Option<(String, Range<usize>)> {
    let all_lines = selected_lines(text, &selection);
    let targets: Vec<_> = lines(text, all_lines)
        .filter(|(_, line)| !image_only(line) && (!line.trim().is_empty() || selection.is_empty()))
        .collect();
    let remove = !targets.is_empty()
        && targets
            .iter()
            .all(|(_, line)| line_marker(line).is_some_and(|(i, _)| i == idx));
    let mut count = 0;
    let changes = targets
        .into_iter()
        .filter_map(|(start, line)| {
            let marker = line_marker(line);
            if !remove && marker.as_ref().is_some_and(|(i, _)| *i == idx) {
                count += 1;
                return None;
            }
            let indent = line.len() - line_space(line).len();
            let range = marker.map_or(indent..indent, |(_, range)| range);
            count += 1;
            let text = if remove {
                String::new()
            } else if idx == 7 {
                format!("{count}. ")
            } else {
                FORMATS[idx].1.trim_start_matches('\n').to_owned()
            };
            Some(Change {
                range: start + range.start..start + range.end,
                text,
            })
        })
        .collect();
    replace(text, selection, changes)
}

fn rule_edit(text: &str, selection: Range<usize>) -> Option<(String, Range<usize>)> {
    let span = selected_lines(text, &selection);
    if !text[span.clone()].contains('\n')
        && let Some((8, marker)) = line_marker(&text[span.clone()])
    {
        return replace(
            text,
            selection,
            vec![Change::remove(
                span.start + marker.start..span.start + marker.end,
            )],
        );
    }
    let end = span.end;
    let line_empty = span.start == span.end;
    let rule = match (line_empty, text[end..].starts_with('\n')) {
        (true, true) => "---",
        (true, false) => "---\n",
        (false, true) => "\n\n---\n",
        (false, false) => "\n\n---\n\n",
    };
    replace(text, end..end, vec![Change::new(end..end, rule)])
}

#[derive(Clone, Debug)]
pub(super) struct Mark {
    pub open: Range<usize>,
    pub close: Range<usize>,
}

impl Mark {
    fn encloses(&self, range: &Range<usize>) -> bool {
        if range.is_empty() {
            self.open.end <= range.start && range.end <= self.close.start
        } else {
            self.open.start <= range.start
                && range.end <= self.close.end
                && self.open.end < range.end
                && range.start < self.close.start
        }
    }
}

fn escaped(text: &str, index: usize) -> bool {
    text[..index]
        .bytes()
        .rev()
        .take_while(|&c| c == b'\\')
        .count()
        % 2
        == 1
}

fn text_pairs(text: &str, open: &str, close: &str, protected: &[Range<usize>]) -> Vec<Mark> {
    let mut pairs = Vec::new();
    let mut cursor = 0;
    let mut starts = Vec::new();
    while cursor < text.len() {
        if let Some(range) = protected.iter().find(|range| range.contains(&cursor)) {
            cursor = range.end;
            continue;
        }
        let tail = &text[cursor..];
        if tail.starts_with(close) && !starts.is_empty() && !escaped(text, cursor) {
            let start = starts.pop().unwrap();
            let end = cursor + close.len();
            pairs.push(Mark {
                open: start..start + open.len(),
                close: cursor..end,
            });
            cursor = end;
        } else if tail.starts_with(open) && !escaped(text, cursor) {
            starts.push(cursor);
            cursor += open.len();
        } else {
            cursor += tail.chars().next().unwrap().len_utf8();
        }
    }
    pairs
}

pub(super) fn inline_marks(text: &str) -> Vec<(usize, Mark)> {
    if !text.contains(['*', '_', '~', char::from(96), '[', '<', '=']) {
        return Vec::new();
    }
    let paragraph = format!("x {text}");
    let mut marks: Vec<_> = Parser::new_ext(&paragraph, Options::ENABLE_STRIKETHROUGH)
        .into_offset_iter()
        .filter_map(|(event, range)| {
            if range.start < 2 {
                return None;
            }
            let (start, end) = (range.start - 2, range.end - 2);
            let raw = &text[start..end];
            let (idx, left, right) = match event {
                Event::Start(Tag::Strong) => (1, 2, 2),
                Event::Start(Tag::Emphasis) => (3, 1, 1),
                Event::Start(Tag::Strikethrough) => {
                    let size = if raw.starts_with("~~") { 2 } else { 1 };
                    (5, size, size)
                }
                Event::Code(_) => {
                    let fence = raw.bytes().take_while(|&ch| ch == 96).count();
                    (10, fence, fence)
                }
                Event::Start(Tag::Link { .. }) if raw.starts_with('[') => {
                    (11, 1, raw.len() - raw.rfind("](")?)
                }
                Event::Start(Tag::Link { .. }) if raw.starts_with('<') => (11, 1, 1),
                _ => return None,
            };
            if left + right > raw.len() {
                return None;
            }
            Some((
                idx,
                Mark {
                    open: start..start + left,
                    close: end - right..end,
                },
            ))
        })
        .collect();

    let mut protected: Vec<_> = marks
        .iter()
        .filter_map(|(id, mark)| match id {
            10 => Some(mark.open.start..mark.close.end),
            11 => Some(mark.close.clone()),
            _ => None,
        })
        .collect();
    protected.extend(images::note_image_ranges(text));
    for (idx, open, close) in [
        (14, "<u>", "</u>"),
        (15, "==", "=="),
        (15, "<mark>", "</mark>"),
    ] {
        if !text.contains(open) {
            continue;
        }
        marks.extend(
            text_pairs(text, open, close, &protected)
                .into_iter()
                .map(|mark| (idx, mark)),
        );
    }
    marks
}

fn only_mark_delimiters(text: &str, range: Range<usize>, current: usize) -> bool {
    if range.is_empty() {
        return true;
    }
    let mut pieces: Vec<_> = inline_marks(text)
        .into_iter()
        .filter(|(idx, _)| *idx != current)
        .flat_map(|(_, mark)| [mark.open, mark.close])
        .filter(|part| range.start <= part.start && part.end <= range.end)
        .collect();
    pieces.sort_unstable_by_key(|part| part.start);
    let mut boundary = range.start;
    for part in pieces {
        if part.start > boundary {
            break;
        }
        boundary = boundary.max(part.end);
    }
    boundary == range.end
}

struct InlineTarget<'a> {
    start: usize,
    text: &'a str,
    selection: Range<usize>,
}

fn inline_targets<'a>(text: &'a str, selection: &Range<usize>) -> Vec<InlineTarget<'a>> {
    let mut targets = Vec::new();
    for (start, line) in lines(text, selected_lines(text, selection)) {
        let empty_bold = line_space(line) == "****"
            && selection.is_empty()
            && selection.start == start + line.len() - 2;
        let body_start = if empty_bold { 0 } else { body_start(line) };
        let start = start + body_start;
        let line = &line[body_start..];
        let range = selection.start.saturating_sub(start).min(line.len())
            ..selection.end.saturating_sub(start).min(line.len());
        let mut push = |segment: Range<usize>| {
            let a = segment.start.max(range.start);
            let b = segment.end.min(range.end);
            if a < b || (a == b && selection.is_empty()) {
                targets.push(InlineTarget {
                    start: start + segment.start,
                    text: &line[segment.clone()],
                    selection: a - segment.start..b - segment.start,
                });
            }
        };
        let mut from = 0;
        for image in images::note_image_ranges(line) {
            if from < image.start {
                push(from..image.start);
            }
            from = image.end;
        }
        if from < line.len() || from == 0 {
            push(from..line.len());
        }
    }
    targets
}

impl InlineTarget<'_> {
    fn marks(&self, idx: usize) -> Vec<Mark> {
        let mut marks: Vec<_> = inline_marks(self.text)
            .into_iter()
            .filter(|(id, _)| *id == idx)
            .map(|(_, mark)| mark)
            .collect();
        let (_, open, close) = FORMATS[idx];
        let index = self.selection.start;
        // Empty same-character pairs (for example `****`) are typically
        // one Markdown run. Recognize the editable insertion point explicitly.
        if self.selection.is_empty()
            && self.text[..index].ends_with(open)
            && self.text[index..].starts_with(close)
            && !escaped(self.text, index - open.len())
            && !marks.iter().any(|mark| mark.encloses(&self.selection))
        {
            marks.push(Mark {
                open: index - open.len()..index,
                close: index..index + close.len(),
            });
        }
        marks
    }

    fn destination(&self, local: Range<usize>) -> Range<usize> {
        self.start + local.start..self.start + local.end
    }
}

fn inline_edit(text: &str, selection: Range<usize>, idx: usize) -> Option<(String, Range<usize>)> {
    let targets = inline_targets(text, &selection);
    let marks: Vec<_> = targets.iter().map(|target| target.marks(idx)).collect();
    let remove = !targets.is_empty()
        && targets
            .iter()
            .zip(&marks)
            .all(|(target, marks)| marks.iter().any(|mark| mark.encloses(&target.selection)));
    let mut changes = Vec::new();
    let mut cursor = None;
    for (target, marks) in targets.into_iter().zip(marks) {
        let active = marks.iter().find(|mark| mark.encloses(&target.selection));
        if remove {
            let mark = active?;
            let selection = &target.selection;
            if selection.is_empty() || matches!(idx, 10 | 11) {
                let (mut open, mut close) = (mark.open.clone(), mark.close.clone());
                let code = &target.text[open.end..close.start];
                if idx == 10
                    && code.starts_with(' ')
                    && code.ends_with(' ')
                    && !code.trim_matches(' ').is_empty()
                {
                    open.end += 1;
                    close.start -= 1;
                }
                changes.push(Change::remove(target.destination(open)));
                changes.push(Change::remove(target.destination(close)));
                continue;
            }
            if selection.start <= mark.open.end
                || only_mark_delimiters(target.text, mark.open.end..selection.start, idx)
            {
                changes.push(Change::remove(target.destination(mark.open.clone())));
            } else {
                let start = selection.start;
                changes.push(Change::new(
                    target.destination(start..start),
                    &target.text[mark.close.clone()],
                ));
            }
            if selection.end >= mark.close.start
                || only_mark_delimiters(target.text, selection.end..mark.close.start, idx)
            {
                changes.push(Change::remove(target.destination(mark.close.clone())));
            } else {
                let end = selection.end;
                changes.push(Change::new(
                    target.destination(end..end),
                    &target.text[mark.open.clone()],
                ));
            }
        } else if active.is_none() {
            let (mut start, mut end) = (target.selection.start, target.selection.end);
            // Retain existing form at the edges of the selection and avoid
            // creating nested copies of the same mark.
            for mark in marks {
                if mark.close.end > start && mark.open.start < end {
                    start = start.min(mark.open.start);
                    end = end.max(mark.close.end);
                    changes.push(Change::remove(target.destination(mark.open)));
                    changes.push(Change::remove(target.destination(mark.close)));
                }
            }
            let (_, mut open, mut close) = FORMATS[idx];
            let fence;
            let selected = &target.text[start..end];
            if idx == 10 {
                let longest = selected
                    .split(|ch| ch != '`')
                    .map(str::len)
                    .max()
                    .unwrap_or_default();
                fence = "`".repeat(longest + 1);
                open = &fence;
                close = &fence;
            }
            if selection.is_empty() {
                let absolute = target.start + start;
                cursor = Some(absolute + open.len());
                changes.push(Change::new(absolute..absolute, &format!("{open}{close}")));
            } else {
                let padding = idx == 10 && (selected.starts_with('`') || selected.ends_with('`'));
                let open = if padding {
                    format!("{open} ")
                } else {
                    open.to_owned()
                };
                let close = if padding {
                    format!(" {close}")
                } else {
                    close.to_owned()
                };
                changes.push(Change::new(target.destination(start..start), &open));
                changes.push(Change::new(target.destination(end..end), &close));
            }
        }
    }
    let (new, mut range) = replace(text, selection, changes)?;
    if let Some(cursor) = cursor {
        range = cursor..cursor;
    }
    Some((new, range))
}

pub(super) fn toolbar_edit(
    text: &str,
    selection: Range<usize>,
    idx: usize,
) -> Option<(String, Range<usize>)> {
    let selection = normalize_utf8_range(text, selection);
    if touches_fenced_code(text, &selection) {
        return None;
    }
    match idx {
        idx if block_format(idx) => block_edit(text, selection, idx),
        8 => rule_edit(text, selection),
        1 | 3 | 5 | 10 | 11 | 14 | 15 => inline_edit(text, selection, idx),
        _ => None,
    }
}

fn touches_fenced_code(text: &str, selection: &Range<usize>) -> bool {
    if !text.contains("```") && !text.contains("~~~") {
        return false;
    }
    let range = selected_lines(text, selection);
    let mut parser = markdown::ParserState::default();
    lines(text, 0..range.end).any(|(start, line)| {
        let code = parser.code_line(line).is_some();
        start >= range.start && code
    })
}

fn toolbar_active(text: &str, selection: Range<usize>, idx: usize) -> bool {
    if touches_fenced_code(text, &selection) {
        return false;
    }
    if block_format(idx) || idx == 8 {
        let mut targets = lines(text, selected_lines(text, &selection))
            .filter(|(_, line)| !line.trim().is_empty() && !image_only(line))
            .peekable();
        targets.peek().is_some()
            && targets.all(|(_, line)| line_marker(line).is_some_and(|(i, _)| i == idx))
    } else if matches!(idx, 1 | 3 | 5 | 10 | 11 | 14 | 15) {
        let targets = inline_targets(text, &selection);
        !targets.is_empty()
            && targets.iter().all(|target| {
                target
                    .marks(idx)
                    .iter()
                    .any(|mark| mark.encloses(&target.selection))
            })
    } else {
        false
    }
}

impl AppTextInput {
    pub(crate) fn apply_format(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.read_only || self.composing() || !self.multiline {
            return;
        }
        let selection = self.edit_range(self.selected_range.clone());
        // Keep formatting for an empty caret out of the synced document until
        // text is typed. In particular, an empty strike pair is a code fence.
        if selection.is_empty()
            && matches!(idx, 1 | 3 | 5 | 10 | 14 | 15)
            && !touches_fenced_code(&self.content, &selection)
        {
            if let Some(pos) = self.pending_formats.iter().position(|i| *i == idx) {
                self.pending_formats.remove(pos);
                cx.notify();
                return;
            }
            if !toolbar_active(&self.content, selection.clone(), idx) {
                self.pending_formats.push(idx);
                cx.notify();
                return;
            }
            if let Some(target) = inline_targets(&self.content, &selection).first()
                && let Some(mark) = target
                    .marks(idx)
                    .into_iter()
                    .find(|m| m.close.start == target.selection.start)
            {
                let end = target.start + mark.close.end;
                self.selected_range = end..end;
                cx.notify();
                return;
            }
        }
        if let Some((text, selection)) = toolbar_edit(&self.content, selection, idx) {
            self.record();
            self.content = text.into();
            self.selected_range = selection;
            self.update_image_markers();
            cx.notify();
        }
    }

    pub(crate) fn format_active(&self, idx: usize) -> bool {
        let selection = self.edit_range(self.selected_range.clone());
        self.pending_formats.contains(&idx) || toolbar_active(&self.content, selection, idx)
    }

    pub(super) fn write_selection(&mut self, range: Range<usize>, text: &str) -> Range<usize> {
        self.record();
        let mut prefix = String::new();
        let mut suffix = String::new();
        if range.is_empty() && !text.trim().is_empty() && !text.contains('\n') {
            for idx in self.pending_formats.drain(..) {
                let (_, left, right) = FORMATS[idx];
                prefix.push_str(left);
                suffix.insert_str(0, right);
            }
        }
        let start = range.start + prefix.len();
        self.content = format!(
            "{}{prefix}{text}{suffix}{}",
            &self.content[..range.start],
            &self.content[range.end..]
        )
        .into();
        self.update_image_markers();
        start..start + text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_headings_preserves_the_selection_and_highlight() {
        let text = "笔记";
        let (heading, text_range) = toolbar_edit(text, 0..text.len(), 12).unwrap();
        assert_eq!(heading, "# 笔记");
        let (highlight, text_range) = toolbar_edit(&heading, text_range, 15).unwrap();
        assert_eq!(highlight, "# ==笔记==");
        assert!(toolbar_active(&highlight, text_range.clone(), 12));
        assert!(toolbar_active(&highlight, text_range.clone(), 15));
        let (subheading, text_range) = toolbar_edit(&highlight, text_range, 0).unwrap();
        assert_eq!(subheading, "## ==笔记==");
        let (plain, _) = toolbar_edit(&subheading, text_range, 15).unwrap();
        assert_eq!(plain, "## 笔记");
        let text = "# <mark>老笔记</mark>";
        let (legacy, _) = toolbar_edit(text, 2..text.len(), 15).unwrap();
        assert_eq!(legacy, "# 老笔记");
    }

    #[test]
    fn line_formats_apply_and_toggle_over_selected_lines() {
        let text = "一项\n二项\n独立段落";
        let (ordered, selection) = toolbar_edit(text, 0.."一项\n二项\n".len(), 7).unwrap();
        assert_eq!(ordered, "1. 一项\n2. 二项\n独立段落");
        assert!(toolbar_active(&ordered, selection.clone(), 7));
        let (tasks, selection) = toolbar_edit(&ordered, selection, 4).unwrap();
        assert_eq!(tasks, "- [ ] 一项\n- [ ] 二项\n独立段落");
        let (restored, _) = toolbar_edit(&tasks, selection, 4).unwrap();
        assert_eq!(restored, text);
        assert_eq!(line_marker("  - [X] done"), Some((4, 2..8)));
    }

    #[test]
    fn inline_formats_handle_empty_partial_and_already_formatted_selections() {
        let (pending, cursor) = toolbar_edit("", 0..0, 1).unwrap();
        assert_eq!(pending, "****");
        assert_eq!(cursor, 2..2);
        assert!(toolbar_active(&pending, cursor.clone(), 1));
        assert_eq!(toolbar_edit(&pending, cursor, 1).unwrap().0, "");
        let (strong, _) = toolbar_edit("**foo** bar", 0..11, 1).unwrap();
        assert_eq!(strong, "**foo bar**");
        let (split, text_range) = toolbar_edit("**ABCD**", 3..5, 1).unwrap();
        assert_eq!(split, "**A**BC**D**");
        assert_eq!(&split[text_range], "BC");
        let (italic, _) = toolbar_edit("***hello***", 3..8, 1).unwrap();
        assert_eq!(italic, "*hello*");
    }

    #[test]
    fn code_and_links_toggle_without_losing_selected_text() {
        let text = "`a";
        let (code, range) = toolbar_edit(text, 0..text.len(), 10).unwrap();
        assert_eq!(code, "`` `a ``");
        assert_eq!(toolbar_edit(&code, range, 10).unwrap().0, text);
        let (link, range) = toolbar_edit("网址", 0.."网址".len(), 11).unwrap();
        assert_eq!(link, "[网址](https://)");
        assert_eq!(toolbar_edit(&link, range, 11).unwrap().0, "网址");
    }

    #[test]
    fn formatting_skips_image_references() {
        let marker = "![](https://com.miui.notes/image/img_1.jpg?size=full)";
        let text = format!("前\n{marker}\n后");
        let (marked, _) = toolbar_edit(&text, 0..text.len(), 15).unwrap();
        assert_eq!(marked, format!("==前==\n{marker}\n==后=="));
        let (heading, _) = toolbar_edit(&text, 0..text.len(), 12).unwrap();
        assert_eq!(heading, format!("# 前\n{marker}\n# 后"));
    }
}
