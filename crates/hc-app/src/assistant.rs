//! Global assistant button and its page-specific shortcut drawer.
use super::*;

const WIDTH: f32 = 280.;

struct ContextPrompt {
    page: NavPage,
    title: &'static str,
    hint: &'static str,
    suggestion: &'static str,
    prompt: &'static str,
}

const PROMPTS: [ContextPrompt; 5] = [
    ContextPrompt {
        page: NavPage::Interconnect,
        title: "互联助手",
        hint: "想让我帮你做点什么？或 @其他设备帮你做事",
        suggestion: "打开手机的妙享桌面",
        prompt: "帮我打开手机的妙享桌面",
    },
    ContextPrompt {
        page: NavPage::MiShare,
        title: "互传助手",
        hint: "想让我帮你做点什么？或 @其他设备帮你做事",
        suggestion: "传手机照片过来",
        prompt: "把手机里今天拍的照片传过来",
    },
    ContextPrompt {
        page: NavPage::Gallery,
        title: "相册助手",
        hint: "想让我帮你做点什么？尝试让小爱筛选照片",
        suggestion: "上传桌面的照片",
        prompt: "帮我把桌面的照片上传到云相册",
    },
    ContextPrompt {
        page: NavPage::Notes,
        title: "笔记助手",
        hint: "想让我帮你做点什么？尝试让小爱整理笔记",
        suggestion: "总结当前笔记要点",
        prompt: "帮我总结当前笔记的要点",
    },
    ContextPrompt {
        page: NavPage::FindDevice,
        title: "查找助手",
        hint: "想让我帮你做点什么？尝试让设备响铃",
        suggestion: "定位我的手机",
        prompt: "帮我定位一下我的手机当前位置",
    },
];

pub(super) struct Assistant {
    inputs: [Entity<AppTextInput>; PROMPTS.len()],
    history: bool,
}

impl Assistant {
    pub fn new(p: ThemePalette, cx: &mut Context<HyperConnectApp>) -> Self {
        let inputs = PROMPTS.map(|profile| {
            let input = cx.new(|cx| {
                AppTextInput::new(cx, profile.hint, p)
                    .multiline()
                    .with_style(true, false)
                    .with_typography(14., false)
                    .with_placeholder_color(0x9da5b7)
            });
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        });
        Self {
            inputs,
            history: false,
        }
    }

    pub fn set_theme(&self, p: ThemePalette, cx: &mut Context<HyperConnectApp>) {
        for input in &self.inputs {
            input.update(cx, |input, cx| {
                input.set_palette(p);
                cx.notify();
            });
        }
    }

    pub fn clear(&mut self, cx: &mut Context<HyperConnectApp>) {
        self.history = false;
        for input in &self.inputs {
            input.update(cx, |input, cx| input.set_text("", cx));
        }
    }
}

impl HyperConnectApp {
    fn toggle_assistant(&mut self, open: bool, cx: &mut Context<Self>) {
        self.state.mobile_nav_overlay = false;
        self.state.assistant_open = open;
        if open {
            self.assistant.history = false;
            self.gallery.close_menu();
        }
        self.state.gallery_more_open = false;
        self.state.gallery_scope_menu_open = false;
        self.state.note_menu = false;
        cx.notify();
    }

    pub(super) fn assistant_toggle(
        &self,
        p: ThemePalette,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.state.assistant_open;
        let label = if open {
            "收起助手"
        } else {
            "展开超级小爱"
        };
        icon_button("right-assistant-floating-toggle-button", label, p)
            .absolute()
            .top(px(theme::HEADER_BUTTON_INSET))
            .right(px(theme::HEADER_BUTTON_INSET))
            .occlude()
            .on_click(cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.toggle_assistant(!app.state.assistant_open, cx);
            }))
            .when(open, |b| b.child(icon_assistant_fold(toolbar_ink(p))))
            .when(!open, |b| {
                b.bg(rgb(p.surface))
                    .shadow(vec![BoxShadow {
                        color: rgba(0x0f172a1a).into(),
                        offset: point(px(0.), px(4.)),
                        blur_radius: px(14.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
                    .child(assistant_icon(scale, TOOL_ICON))
            })
    }

    pub(super) fn assistant_drawer(
        &self,
        p: ThemePalette,
        scale: f32,
        progress: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use gpui::{linear_color_stop, linear_gradient};

        let index = PROMPTS
            .iter()
            .position(|prompt| prompt.page == self.state.page)
            .expect("each page has a matching assistant");
        let profile = &PROMPTS[index];
        let history = self.assistant.history;
        let ink = toolbar_ink(p);
        let (top, bottom, warm) = if p.is_dark {
            (0x1a1d24, 0x252f45, 0xffb66e16)
        } else {
            (0xfbf8f6, 0xe0f2fc, 0xffce8840)
        };
        let panel = div()
            .id("right-assistant-rail-shell")
            .absolute()
            .right(px(-WIDTH * (1. - progress)))
            .w(px(WIDTH))
            .h_full()
            .overflow_hidden()
            .occlude()
            .bg(linear_gradient(
                180.,
                linear_color_stop(rgb(top), 0.),
                linear_color_stop(rgb(bottom), 1.),
            ))
            .border_l_1()
            .border_color(rgb(p.border_subtle))
            .shadow(vec![BoxShadow {
                color: rgba(0x00000012).into(),
                offset: point(px(-3.), px(0.)),
                blur_radius: px(17.),
                spread_radius: px(0.),
                inset: false,
            }])
            .flex()
            .flex_col()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(div().absolute().inset_0().bg(linear_gradient(
                230.,
                linear_color_stop(rgba(warm & 0xffffff00), 0.),
                linear_color_stop(rgba(warm), 1.),
            )))
            .child(
                div()
                    .w_full()
                    .relative()
                    .right(px(WIDTH * (1. - progress)))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(theme::HEADER_HEIGHT))
                    .pl(px(LG))
                    .pr(px(theme::HEADER_BUTTON_INSET + BUTTON))
                    .opacity(progress)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(16.))
                            .line_height(px(24.))
                            .font_weight(FontWeight::BOLD)
                            .child(profile.title),
                    )
                    .child(
                        icon_button("assistant-new", "新建对话", p)
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.assistant.history = false;
                                let input = &app.assistant.inputs[index];
                                input.update(cx, |i, cx| i.set_text("", cx));
                                window.focus(&input.focus_handle(cx), cx);
                                cx.notify();
                            }))
                            .child(icon_assistant_new(ink)),
                    )
                    .child(
                        icon_button("assistant-history", "历史对话", p)
                            .when(history, |b| b.bg(rgb(p.surface_hover)))
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.assistant.history = !app.assistant.history;
                                cx.notify();
                            }))
                            .child(icon_assistant_history(ink)),
                    ),
            )
            .when(history, |rail| rail.child(empty_state("暂无历史对话", p)))
            .when(!history, |rail| {
                rail.child(self.assistant_welcome(index, p, scale, cx))
            });
        self.keyboard
            .overlay(Layer::Assistant, "assistant-overlay")
            .absolute()
            .inset_0()
            .overflow_hidden()
            .on_click(cx.listener(|app, _, _, cx| app.toggle_assistant(false, cx)))
            .child(panel)
            // Anchor the toggle to the viewport even while the drawer is sliding.
            .child(self.assistant_toggle(p, scale, cx))
    }

    fn assistant_welcome(
        &self,
        index: usize,
        p: ThemePalette,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let profile = &PROMPTS[index];
        let input = &self.assistant.inputs[index];
        let ready = !input.read(cx).text().trim().is_empty();
        let prompt = profile.prompt;
        let pane = input.read(cx).pane.clone();
        let card = if p.is_dark { 0x292d37 } else { 0xffffff };
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .flex()
            .flex_col()
            .justify_end()
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .pt(px(24.))
                    .pl(px(24.))
                    .flex()
                    .flex_col()
                    .items_start()
                    .child(assistant_icon(scale, 36.))
                    .child(
                        div()
                            .mt(px(12.))
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .line_height(px(30.))
                            .child("需要帮你做什么？"),
                    )
                    .child(
                        control("assistant-suggestion", p)
                            .mt(px(7.))
                            .h(px(28.))
                            .px(px(12.))
                            .rounded(px(9.))
                            .flex()
                            .items_center()
                            .bg(rgb(card))
                            .text_size(px(14.))
                            .hover(move |s| s.bg(rgb(p.surface_hover)))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                let input = &app.assistant.inputs[index];
                                input.update(cx, |i, cx| {
                                    if i.text().is_empty() {
                                        i.set_text(prompt, cx);
                                    } else {
                                        i.insert(prompt, "", cx);
                                    }
                                });
                                window.focus(&input.focus_handle(cx), cx);
                                cx.notify();
                            }))
                            .child(profile.suggestion),
                    ),
            )
            .child(
                div()
                    .relative()
                    .mx(px(MD))
                    .mt(px(LG))
                    .mb(px(MD))
                    .h(px(104.))
                    .flex_shrink_0()
                    .rounded(px(16.))
                    .bg(rgb(card))
                    .pt(px(11.))
                    .px(px(12.))
                    .pb(px(9.))
                    .flex()
                    .flex_col()
                    .child(scroll_area(
                        &pane,
                        p.is_dark,
                        div()
                            .id("assistant-compose")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&pane.handle)
                            .flex()
                            .flex_col()
                            .px(px(4.))
                            .child(input.clone()),
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                icon_button("assistant-add", "添加附件", p)
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.toast.show("助手暂未接入模型，暂不支持添加附件");
                                        cx.notify();
                                    }))
                                    .child(icon_plus(toolbar_ink(p))),
                            )
                            .child(
                                control("assistant-send", p)
                                    .aria_label("发送")
                                    .size(px(31.))
                                    .mr(px(1.))
                                    .rounded_full()
                                    .flex()
                                    .justify_center()
                                    .items_center()
                                    .bg(rgb(if ready {
                                        p.accent
                                    } else if p.is_dark {
                                        0x474953
                                    } else {
                                        0xe4e4e6
                                    }))
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        if ready {
                                            app.toast.show("助手暂未接入模型，内容未发送");
                                            cx.notify();
                                        }
                                    }))
                                    .child(icon_assistant_send(0xffffff)),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
#[test]
#[ignore = "interactive GPUI test with an isolated profile"]
fn assistant_toggles_at_the_same_point_and_has_equal_input_insets() {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    let root = tempfile::tempdir().unwrap();
    let (backend, data) = Backend::start(root.path(), false).unwrap();
    let (tx, rx) = mpsc::channel();
    application()
        .with_quit_mode(gpui::QuitMode::Explicit)
        .run(move |cx| {
            let bounds = Bounds::centered(None, size(px(900.), px(600.)), cx);
            let pending = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: None,
                    focus: false,
                    ..Default::default()
                },
                move |_, cx| cx.new(|cx| HyperConnectApp::new(cx, None, None, backend, data)),
            );
            cx.spawn(async move |cx| {
                let handle = pending.await.unwrap();
                let mut ok = true;
                for (step, open) in [false, true, false].into_iter().enumerate() {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    ok &= handle
                        .update(cx, |app, w, cx| {
                            if app.state.assistant_open != open {
                                return false;
                            }
                            if !open {
                                return true;
                            }
                            let bounds = app.assistant.inputs[0].read(cx).pane.handle.bounds();
                            // Subtract the inner editor padding and the action row.
                            let right = w.viewport_size().width - bounds.right() - px(12.);
                            let bottom =
                                w.viewport_size().height - bounds.bottom() - px(BUTTON + 9.);
                            println!("assistant composer right={right:?} bottom={bottom:?}");
                            [right, bottom]
                                .iter()
                                .all(|v| f32::from(*v - px(MD)).abs() < 1.)
                        })
                        .unwrap_or(false);
                    if !ok || step == 2 {
                        break;
                    }
                    gpui::AnyWindowHandle::from(handle)
                        .update(cx, |_, w, cx| {
                            let center = theme::HEADER_HEIGHT / 2.;
                            // Near the lower left of the circle, outside the old fold button.
                            let position = point(
                                w.viewport_size().width - px(center + 10.),
                                px(theme::TITLEBAR_HEIGHT + center + 12.),
                            );
                            w.dispatch_event(
                                PlatformInput::MouseMove(MouseMoveEvent {
                                    position,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            w.dispatch_event(
                                PlatformInput::MouseDown(MouseDownEvent {
                                    position,
                                    button: MouseButton::Left,
                                    click_count: 1,
                                    ..Default::default()
                                }),
                                cx,
                            );
                            w.dispatch_event(
                                PlatformInput::MouseUp(MouseUpEvent {
                                    position,
                                    button: MouseButton::Left,
                                    click_count: 1,
                                    ..Default::default()
                                }),
                                cx,
                            );
                        })
                        .unwrap();
                }
                let _ = tx.send(ok);
                let _ = handle.update(cx, |app, w, _| {
                    app.backend.stop();
                    w.remove_window();
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    assert!(rx.recv().unwrap());
}
