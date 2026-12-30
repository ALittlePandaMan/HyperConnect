use super::*;
use gpui::{Div, ElementId, Stateful};

pub(super) fn window_close_button(
    id: &'static str,
    width: f32,
    ink: u32,
    p: ThemePalette,
) -> Stateful<Div> {
    div()
        .id(id)
        .aria_label("关闭窗口")
        .group(id)
        .w(px(width))
        .h_full()
        .window_control_area(WindowControlArea::Close)
        .hover(move |s| s.bg(rgb(p.close_hover)))
        .flex()
        .items_center()
        .justify_center()
        .child(tinted_svg(SVG_WIN_CLOSE, 22., ink).group_hover(id, |s| s.text_color(rgb(0xffffff))))
}

pub(super) fn empty_state(message: &'static str, p: ThemePalette) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .px(px(MD))
        .text_center()
        .text_sm()
        .text_color(rgb(p.text_secondary))
        .child(message)
}

pub(super) fn control(id: impl Into<ElementId>, p: ThemePalette) -> Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .cursor_pointer()
        .focus_visible(move |style| {
            style.shadow(vec![BoxShadow {
                color: rgb(p.accent).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(2.),
                inset: false,
            }])
        })
}

pub(super) fn icon_button(
    id: impl Into<ElementId>,
    label: &'static str,
    p: ThemePalette,
) -> Stateful<Div> {
    control(id, p)
        .size(px(BUTTON))
        .flex_shrink_0()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .aria_label(label)
        .hover(move |s| s.bg(rgb(p.surface_hover)))
        .active(move |s| s.bg(rgb(p.accent_soft)))
}

pub(super) fn disabled_icon(
    id: impl Into<ElementId>,
    reason: impl Into<SharedString> + 'static,
    p: ThemePalette,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .size(px(BUTTON))
        .flex_shrink_0()
        .opacity(if p.is_dark { 0.5 } else { 0.24 })
        .aria_description(reason)
}

pub(super) fn action_face(button: Stateful<Div>, p: ThemePalette) -> Stateful<Div> {
    button
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .h(px(BUTTON))
        .px(px(MD))
        .rounded(px(SM))
        .text_size(px(13.))
        .line_height(px(20.))
        .font_weight(FontWeight::MEDIUM)
        .bg(rgb(p.surface_muted))
        .text_color(rgb(p.text_primary))
}

pub(super) fn action(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    p: ThemePalette,
    cx: &mut Context<HyperConnectApp>,
    run: impl Fn(&mut HyperConnectApp, &mut Context<HyperConnectApp>) + 'static,
) -> Stateful<Div> {
    action_face(control(id, p), p)
        .hover(move |s| s.bg(rgb(p.accent_soft)).text_color(rgb(p.accent_text)))
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            run(this, cx)
        }))
        .child(label.into())
}

pub(super) fn title(label: impl Into<SharedString>, p: ThemePalette) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(20.))
        .line_height(px(28.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.text_primary))
        .child(label.into())
}

pub(super) fn page_header(inset: f32) -> Div {
    toolbar(inset)
        .py(px(0.))
        .h(px(theme::HEADER_HEIGHT))
        .pr(px(theme::HEADER_ACTION_END))
}

/// The first row has the same centre as page_header and the floating assistant.
/// Callers with a padded title button subtract its padding from the inset.
pub(super) fn stacked_header(inset: f32) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .items_start()
        .pl(px(inset))
        .pr(px(theme::HEADER_ACTION_END))
        .pt(px(theme::HEADER_BUTTON_INSET))
        .pb(px(SM))
        .gap(px(2.))
}

pub(super) fn toolbar(inset: f32) -> Div {
    div()
        .w_full()
        .flex_shrink_0()
        .px(px(inset))
        .py(px(MD))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(XS))
}

pub(super) fn tools() -> Div {
    div().flex().flex_shrink_0().items_center().gap(px(XS))
}

pub(super) fn search(input: &Entity<AppTextInput>, p: ThemePalette) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .h(px(34.))
        .px(px(14.))
        .rounded_full()
        .bg(rgb(p.note_search_bg))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(icon_search(icon_ink(p)))
        .child(div().flex_1().min_w_0().child(input.clone()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Layer {
    Page,
    Drawer,
    Assistant,
    Devices,
    MediaInfo,
    Settings,
    Login,
    Confirmation,
}

pub(super) struct Keyboard {
    page: gpui::FocusHandle,
    modal: gpui::FocusHandle,
    end: gpui::FocusHandle,
    layer: Layer,
}

impl Keyboard {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            page: cx.focus_handle(),
            modal: cx.focus_handle(),
            end: cx.focus_handle(),
            layer: Layer::Page,
        }
    }

    pub(super) fn sync(
        &mut self,
        state: &AppDomainState,
        layout: ResponsiveLayout,
        confirming: bool,
        media_info: bool,
        w: &mut Window,
        cx: &mut App,
    ) {
        let next = if confirming {
            Layer::Confirmation
        } else if state.qr_login_modal_open {
            Layer::Login
        } else if state.auth_modal_open {
            Layer::Settings
        } else if media_info {
            Layer::MediaInfo
        } else if state.show_devices && state.page == NavPage::Interconnect {
            Layer::Devices
        } else if layout.show_nav_overlay {
            Layer::Drawer
        } else if state.assistant_open {
            Layer::Assistant
        } else {
            Layer::Page
        };
        let active = if next == Layer::Page {
            &self.page
        } else {
            &self.modal
        };
        if self.layer != next || w.focused(cx).is_none() || !active.contains_focused(w, cx) {
            w.focus(active, cx);
        }
        self.layer = next;
    }

    pub(super) fn root(&self) -> Div {
        div().track_focus(&self.page)
    }

    pub(super) fn overlay(&self, layer: Layer, id: &'static str) -> Stateful<Div> {
        div()
            .id(id)
            .occlude()
            .when(self.layer == layer, |d| d.track_focus(&self.modal))
    }

    // A non-tabbable marker after the last overlay lets Shift+Tab wrap directly
    // to its final control without walking every row in the page behind it.
    pub(super) fn end_marker(&self) -> Option<Div> {
        (self.layer != Layer::Page).then(|| div().absolute().size(px(0.)).track_focus(&self.end))
    }

    #[cfg(feature = "local-check")]
    pub(super) fn check_modal_navigation(&self, w: &mut Window, cx: &mut App) {
        assert!(self.layer != Layer::Page);
        for backwards in [false, true] {
            for _ in 0..12 {
                self.step(backwards, w, cx);
                assert!(self.modal.contains_focused(w, cx) && !self.modal.is_focused(w));
            }
        }
    }

    fn step(&self, backwards: bool, w: &mut Window, cx: &mut App) {
        let advance = |w: &mut Window, cx: &mut App| {
            if backwards {
                w.focus_prev(cx);
            } else {
                w.focus_next(cx);
            }
        };
        advance(w, cx);
        if self.layer != Layer::Page && !self.modal.contains_focused(w, cx) {
            w.focus(if backwards { &self.end } else { &self.modal }, cx);
            advance(w, cx);
            if !self.modal.contains_focused(w, cx) {
                w.focus(&self.modal, cx);
            }
        }
    }
}

impl HyperConnectApp {
    pub(super) fn handle_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = &event.keystroke;
        if self.state.page == NavPage::Notes
            && self.keyboard.layer == Layer::Page
            && key.modifiers.control
            && !key.modifiers.shift
            && !key.modifiers.alt
            && !key.modifiers.platform
            && key.key.eq_ignore_ascii_case("s")
        {
            cx.stop_propagation();
            if !event.is_held {
                self.request_cloud_save(true, cx);
            }
            return;
        }
        if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return;
        }
        match key.key.as_str() {
            "tab" => self.keyboard.step(key.modifiers.shift, w, cx),
            "escape" => {
                match self.keyboard.layer {
                    Layer::Confirmation => self.toast.cancel(),
                    Layer::Login => self.cancel_pending_login(cx),
                    Layer::Settings => {
                        self.cancel_pending_login(cx);
                        self.state.auth_modal_open = false;
                    }
                    Layer::Devices => self.close_devices(),
                    Layer::MediaInfo => self.gallery.close_details(),
                    Layer::Assistant => self.state.assistant_open = false,
                    Layer::Drawer => self.state.mobile_nav_overlay = false,
                    Layer::Page
                        if self.state.page == NavPage::Gallery && self.gallery.has_menu() =>
                    {
                        self.gallery.close_menu();
                    }
                    Layer::Page
                        if self.state.note_menu
                            || self.state.gallery_more_open
                            || self.state.gallery_scope_menu_open =>
                    {
                        self.state.note_menu = false;
                        self.state.gallery_more_open = false;
                        self.state.gallery_scope_menu_open = false;
                    }
                    Layer::Page => return,
                }
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

pub(crate) use crate::components::dropdown::{popover, scope_menu, scope_row, scope_trigger};
