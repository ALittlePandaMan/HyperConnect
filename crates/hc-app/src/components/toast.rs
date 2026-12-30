use crate::*;
mod receipt;
use gpui::{Animation, AnimationExt};

pub(crate) const LIFETIME: Duration = Duration::from_millis(3200);

type ConfirmAction = Box<dyn FnOnce(&mut HyperConnectApp, &mut Context<HyperConnectApp>)>;

struct Confirmation {
    prompt: SharedString,
    action: &'static str,
    destructive: bool,
    submit: ConfirmAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Retry {
    Save,
    Map,
}

#[derive(Default)]
pub(crate) struct Toast {
    confirmation: Option<Confirmation>,
    current: Option<(SharedString, Instant)>,
    generation: usize,
    retry: Option<Retry>,
    receipts: receipt::Queue,
}

impl Toast {
    pub(crate) fn confirming(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(crate) fn cancel(&mut self) {
        self.confirmation = None;
        if let Some((_, since)) = &mut self.current {
            *since = Instant::now();
        }
    }

    pub(crate) fn show(&mut self, message: impl Into<SharedString>) {
        self.retry = None;
        self.current = Some((message.into(), Instant::now()));
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) fn save_result(&mut self, success: bool) {
        if !success {
            self.show("本地保存失败，编辑内容已保留");
            self.retry = Some(Retry::Save);
        } else if self.retry == Some(Retry::Save) {
            self.clear();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.retry = None;
        self.current = None;
    }

    pub(crate) fn expire(&mut self, now: Instant) -> bool {
        if !self.confirming()
            && self
                .current
                .as_ref()
                .is_some_and(|(_, start)| now.saturating_duration_since(*start) >= LIFETIME)
        {
            self.clear();
            return true;
        }
        false
    }
}

impl HyperConnectApp {
    pub(crate) fn confirm(
        &mut self,
        prompt: impl Into<SharedString>,
        action: &'static str,
        destructive: bool,
        cx: &mut Context<Self>,
        submit: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        if self.toast.confirming() {
            return;
        }
        self.toast.clear();
        self.toast.confirmation = Some(Confirmation {
            prompt: prompt.into(),
            action,
            destructive,
            submit: Box::new(submit),
        });
        cx.notify();
    }

    pub(crate) fn render_confirmation(
        &self,
        p: ThemePalette,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let confirmation = self.toast.confirmation.as_ref()?;
        let accent = if confirmation.destructive {
            0xdc3545
        } else {
            p.accent
        };
        let button = |id| {
            control(id, p)
                .flex_1()
                .min_w_0()
                .h(px(38.))
                .rounded(px(12.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
        };
        let cancel = button("toast-cancel")
            .bg(rgb(p.surface_muted))
            .hover(move |s| s.bg(rgb(p.surface_hover)))
            .child("取消")
            .on_click(cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.toast.cancel();
                cx.notify();
            }));
        let submit = button("toast-confirm")
            .bg(rgb(accent))
            .text_color(rgb(0xffffff))
            .hover(|s| s.opacity(0.88))
            .child(confirmation.action)
            .on_click(cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                if let Some(request) = app.toast.confirmation.take() {
                    app.toast.cancel();
                    (request.submit)(app, cx);
                    cx.notify();
                }
            }));
        let card = div()
            .id("toast-confirmation")
            .occlude()
            .on_click(|_, _, cx| cx.stop_propagation())
            .w(px((width - 40.).clamp(200., 344.)))
            .rounded(px(22.))
            .bg(rgb(p.surface))
            .shadow_lg()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(
                div()
                    .px(px(4.))
                    .pt(px(4.))
                    .text_size(px(16.))
                    .line_height(px(24.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(confirmation.prompt.clone()),
            )
            .child(div().flex().gap(px(10.)).child(cancel).child(submit));
        Some(
            self.keyboard
                .overlay(Layer::Confirmation, "toast-backdrop")
                .absolute()
                .inset_0()
                .bg(rgba(p.overlay_scrim))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|app, _, _, cx| {
                    cx.stop_propagation();
                    app.toast.cancel();
                    cx.notify();
                }))
                .child(card.with_animation(
                    "confirm-in",
                    Animation::new(Duration::from_millis(140)),
                    |el, t| el.opacity(1. - (1. - t).powi(2)),
                )),
        )
    }

    pub(crate) fn render_toast(
        &self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let generation = self.toast.generation;
        let action = self.toast.retry.map(|retry| {
            control("toast-retry", ThemePalette::for_mode(self.state.theme))
                .text_color(rgb(0x9fc8ff))
                .flex_shrink_0()
                .child("重试")
                .on_click(cx.listener(move |app, _, _, cx| {
                    cx.stop_propagation();
                    if app.toast.generation == generation && app.toast.retry == Some(retry) {
                        app.toast.clear();
                        match retry {
                            Retry::Save => app.commit(cx),
                            Retry::Map => {
                                if app.state.page == NavPage::FindDevice
                                    && app.online_map.can_retry()
                                {
                                    app.online_map.retry();
                                }
                                cx.notify();
                            }
                        }
                    }
                }))
                .into_any_element()
        });
        self.toast
            .render_at(width, 62., action, cx, |app| &mut app.toast)
    }
}

impl Toast {
    pub(crate) fn map_error(&mut self, message: &'static str, retry: bool) {
        self.show(message);
        if retry {
            self.retry = Some(Retry::Map);
        }
    }

    pub(crate) fn render_at<V: 'static>(
        &self,
        width: f32,
        top: f32,
        action: Option<gpui::AnyElement>,
        cx: &mut Context<V>,
        get: fn(&mut V) -> &mut Toast,
    ) -> Option<impl IntoElement + use<V>> {
        if self.confirming() {
            return None;
        }
        let (text, _) = self.current.as_ref()?;
        let generation = self.generation;
        let bubble = div()
            .id("global-toast")
            .max_w(px((width - 40.).clamp(100., 460.)))
            .px(px(18.))
            .py(px(10.))
            .rounded(px(15.))
            .bg(rgba(0x24262ef2))
            .shadow_md()
            .text_size(px(14.))
            .line_height(px(21.))
            .text_color(rgb(0xffffff))
            .text_center()
            .cursor_pointer()
            .occlude()
            .flex()
            .items_center()
            .gap(px(14.))
            .child(div().min_w_0().child(text.clone()))
            .children(action)
            .on_click(cx.listener(move |app, _, _, cx| {
                cx.stop_propagation();
                if get(app).generation == generation {
                    get(app).clear();
                    cx.notify();
                }
            }));
        Some(
            div()
                .absolute()
                .flex()
                .top(px(top))
                .left_0()
                .right_0()
                .justify_center()
                .child(bubble.with_animation(
                    ("toast-in", self.generation),
                    Animation::new(Duration::from_millis(155)),
                    |el, t| el.opacity(1. - (1. - t).powi(2)),
                )),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmation_holds_notifications_and_cancellation_never_submits() {
        let mut toast = Toast {
            confirmation: Some(Confirmation {
                prompt: "confirm".into(),
                action: "submit",
                destructive: true,
                submit: Box::new(|_, _| panic!("cancelled")),
            }),
            ..Default::default()
        };
        toast.show("background");
        assert!(!toast.expire(Instant::now() + LIFETIME));
        assert!(toast.confirming());
        toast.cancel();
        assert!(!toast.confirming());
        assert!(!toast.expire(Instant::now()));
        assert!(toast.expire(Instant::now() + LIFETIME));
    }

    #[test]
    fn retry_belongs_only_to_the_failed_save() {
        let mut toast = Toast::default();
        toast.save_result(false);
        assert!(toast.retry == Some(Retry::Save));
        toast.show("unrelated");
        toast.save_result(true);
        assert!(toast.retry.is_none());
        assert!(toast.current.is_some());
        toast.save_result(false);
        assert!(toast.expire(Instant::now() + LIFETIME));
        assert!(toast.retry.is_none());
    }

    #[test]
    fn replacing_a_toast_restarts_its_lifetime_and_expiry_is_one_shot() {
        let mut toast = Toast::default();
        toast.show("first");
        toast.current.as_mut().unwrap().1 -= LIFETIME;
        let old_deadline = toast.current.as_ref().unwrap().1 + LIFETIME;
        toast.show("next");
        assert!(!toast.expire(old_deadline));
        let (text, start) = toast.current.as_ref().unwrap();
        assert_eq!(text.as_ref(), "next");
        assert!(toast.expire(*start + LIFETIME));
        assert!(!toast.expire(Instant::now()));
    }
}
