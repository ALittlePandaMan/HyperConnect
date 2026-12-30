use crate::*;
use gpui::{Div, ElementId, Stateful};

pub(crate) fn scope_trigger(
    id: &'static str,
    label: impl Into<SharedString>,
    p: ThemePalette,
) -> Stateful<Div> {
    control(id, p)
        .min_w_0()
        .h(px(BUTTON))
        .pr(px(SM))
        .rounded(px(SM))
        .flex()
        .items_center()
        .gap(px(XS))
        .child(title(label, p).h(px(34.)).line_height(px(34.)))
        .child(icon_chevron_right_sized(icon_ink(p), TOOL_ICON))
}

pub(crate) fn scope_menu(
    id: &'static str,
    inset: f32,
    layout: ResponsiveLayout,
    p: ThemePalette,
) -> Stateful<Div> {
    let top = BUTTON + MD + XS;
    popover(id, 196., p)
        .left(px(inset))
        .max_h(px((layout.viewport_height
            - theme::TITLEBAR_HEIGHT
            - top
            - MD)
            .max(1.)))
        .overflow_y_scroll()
        .text_size(px(14.))
        .line_height(px(21.))
        .text_color(rgb(p.text_primary))
}

pub(crate) fn scope_row(id: impl Into<ElementId>, active: bool, p: ThemePalette) -> Stateful<Div> {
    let highlight = if p.is_dark { 0x242938 } else { 0xf5f5f5 };
    control(id, p)
        .w_full()
        .flex_shrink_0()
        .px(px(MD))
        .py(px(SM))
        .rounded(px(SM))
        .bg(rgb(if active { highlight } else { p.surface }))
        .hover(move |s| s.bg(rgb(highlight)))
        .flex()
        .items_center()
        .gap(px(10.))
}

pub(crate) fn popover(id: &'static str, width: f32, p: ThemePalette) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .top(px(BUTTON + MD + XS))
        .w(px(width))
        .p(px(SM))
        .rounded(px(MD))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap(px(XS))
}

impl HyperConnectApp {
    pub(crate) fn scope_overlay(
        &self,
        menu: Stateful<Div>,
        cx: &mut Context<Self>,
        close: fn(&mut Self),
    ) -> Div {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |app, _, _, cx| {
                    close(app);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(menu.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()))
    }
}
