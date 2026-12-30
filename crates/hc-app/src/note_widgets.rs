use super::*;

pub(super) const FORMATS: [(&str, &str, &str); 16] = [
    ("二级标题", "\n## ", ""),
    ("加粗", "**", "**"),
    ("添加图片", "", ""),
    ("斜体", "*", "*"),
    ("待办", "\n- [ ] ", ""),
    ("删除线", "~~", "~~"),
    ("列表", "\n- ", ""),
    ("编号", "\n1. ", ""),
    ("分隔线", "\n---\n", ""),
    ("引用", "\n> ", ""),
    ("代码", "`", "`"),
    ("链接", "[", "](https://)"),
    ("一级标题", "\n# ", ""),
    ("三级标题", "\n### ", ""),
    ("下划线", "<u>", "</u>"),
    ("高亮", "==", "=="),
];

pub(super) const ORDER: [usize; 16] = [2, 15, 12, 0, 13, 1, 3, 14, 4, 5, 6, 7, 8, 9, 10, 11];

pub(super) fn note_round(
    p: ThemePalette,
    id: &'static str,
    label: &'static str,
) -> gpui::Stateful<gpui::Div> {
    icon_button(id, label, p)
        .size(px(34.))
        .rounded_full()
        .bg(rgb(p.note_search_bg))
}

pub(super) fn note_heading(p: ThemePalette, layout: ResponsiveLayout) -> gpui::Div {
    page_header(layout.page_inset)
        .when(!layout.notes_single_pane, |bar| bar.pr(px(MD)))
        .bg(rgb(p.surface))
}
pub(super) fn note_bar() -> gpui::Div {
    page_header(theme::NOTE_TOOLBAR_START).gap(px(0.))
}

pub(super) fn note_divider() -> gpui::Div {
    div()
        .w(px(theme::NOTE_TOOLBAR_DIVIDER))
        .flex_shrink_0()
        .flex()
        .justify_center()
        .child(div().w(px(1.)).h(px(16.)).bg(rgba(0x80808080)))
}
// Xiaomi image references are editor objects. Keep their identifiers out of
// previews, text search, and character counts.
pub(super) fn note_text(body: &str, replacement: &str) -> String {
    crate::text_input::plain_text(body, replacement)
}

pub(super) fn note_card_content(
    title: &str,
    body: &str,
    date: &str,
    active: bool,
    p: ThemePalette,
) -> gpui::Div {
    let preview = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| note_text(line, "[图片]"))
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .split_whitespace()
        .take(50)
        .collect::<Vec<_>>()
        .join(" ");
    let title = if title.trim().is_empty() {
        "新建笔记"
    } else {
        title
    };
    let date = short_date(date);
    div()
        .w_full()
        .flex()
        .flex_col()
        .h(px(103.))
        .flex_shrink_0()
        .pt(px(12.))
        .border_b_1()
        .border_color(rgba(if active {
            0x00000000
        } else if p.is_dark {
            0xffffff0e
        } else {
            0x0000000a
        }))
        .child(
            div()
                .h(px(28.))
                .flex_shrink_0()
                .truncate()
                .text_size(px(16.))
                .line_height(px(28.))
                .font_weight(FontWeight::BOLD)
                .child(title.chars().take(80).collect::<String>()),
        )
        .child(
            div()
                .h(px(24.))
                .flex_shrink_0()
                .truncate()
                .text_size(px(14.))
                .line_height(px(24.))
                .text_color(rgb(p.text_secondary))
                .child(preview.chars().take(80).collect::<String>()),
        )
        .child(
            div()
                .truncate()
                .flex_shrink_0()
                .mt(px(5.))
                .text_size(px(13.))
                .line_height(px(22.))
                .text_color(rgb(p.text_muted))
                .child(date),
        )
}
fn short_date(date: &str) -> String {
    let parts: Vec<_> = date
        .split([' ', 'T'])
        .next()
        .unwrap_or_default()
        .split(['/', '-'])
        .collect();
    if let [_, m, d] = parts.as_slice()
        && let (Ok(month), Ok(day)) = (m.parse::<u8>(), d.parse::<u8>())
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
    {
        return format!("{month}月{day}日");
    }
    date.chars().take(24).collect()
}

pub(super) fn note_meta(stamp: &str, body: &str, status: &str, p: ThemePalette) -> gpui::Div {
    let count = note_text(body, "")
        .chars()
        .filter(|c| !c.is_whitespace())
        .count();
    let label = if stamp.is_empty() {
        status.to_string()
    } else if status.is_empty() {
        stamp.to_string()
    } else {
        format!("{stamp}   |   {status}")
    };
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(px(13.))
        .line_height(px(22.))
        .text_color(rgb(p.text_muted))
        .child(format!("{label}   |   {count}字"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn previews_and_counts_ignore_cloud_attachment_keys() {
        let body = "甲![](https://com.miui.notes/image/test.jpg?size=full)乙";
        assert_eq!(note_text(body, "[图片]"), "甲[图片]乙");
        assert_eq!(note_text(body, ""), "甲乙");
        assert_eq!(note_text("[链接](https://example.com)", ""), "链接");
    }

    #[test]
    fn toolbar_and_dates() {
        assert_eq!(short_date("2026/01/02 12:00:00"), "1月2日");
        assert_eq!(short_date(""), "");
        let mut order = ORDER;
        order.sort_unstable();
        assert_eq!(order, std::array::from_fn(|i| i));
    }
}
