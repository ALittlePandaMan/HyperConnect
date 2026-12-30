//! Native GPUI thin vertical overlay scrollbar styled to match HyperConnect's
//! official `::-webkit-scrollbar` / `.custom-scrollbar` tokens (`6px` rounded pill,
//! transparent track, smooth light/dark hover & drag darken, click-to-jump & drag-thumb).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    BorderStyle, Bounds, Corners, DispatchPhase, Edges, Hitbox, HitboxBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, ScrollHandle, canvas, div, point,
    prelude::*, px, quad, rgba, size,
};

const TRACK_HIT_WIDTH_PX: f32 = 12.0;
const TRACK_PAD_Y_PX: f32 = 4.0;
const THUMB_RIGHT_MARGIN_PX: f32 = 2.0;
const THUMB_WIDTH_IDLE_PX: f32 = 6.0;
const THUMB_WIDTH_ACTIVE_PX: f32 = 7.0;
const MIN_THUMB_HEIGHT_PX: f32 = 28.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThumbMetrics {
    pub top: f32,
    pub height: f32,
}

#[derive(Debug, Clone, Copy)]
struct ThumbDrag {
    start_mouse_y: f32,
    start_offset_y: f32,
    track_height: f32,
    thumb_height: f32,
    max_offset_y: f32,
}

#[derive(Debug, Default)]
struct ScrollbarInteraction {
    hovered: bool,
    dragging: Option<ThumbDrag>,
}

/// Persistent per-pane scroll handle + thumb drag interaction state.
#[derive(Clone, Default)]
pub struct ScrollPaneState {
    pub handle: ScrollHandle,
    interaction: Rc<RefCell<ScrollbarInteraction>>,
}

/// All vertical scroll panes across the application.
#[derive(Default)]
pub struct AppScrollPanes {
    pub gallery: ScrollPaneState,
    pub gallery_albums: ScrollPaneState,
    pub gallery_transfers: ScrollPaneState,
    pub gallery_details: ScrollPaneState,
    pub cloud_notes: ScrollPaneState,
    pub find_card: ScrollPaneState,
    pub ic_connected: ScrollPaneState,
    pub ic_empty: ScrollPaneState,
    pub mishare_center: ScrollPaneState,
    pub settings_body: ScrollPaneState,
}

/// Computes overlay thumb position & height inside `[0, track_h]`.
/// Returns `None` when the content fits inside the viewport (`max_offset_y <= 0.5`).
pub fn compute_thumb_metrics(
    viewport_h: f32,
    max_offset_y: f32,
    offset_y: f32,
    track_h: f32,
) -> Option<ThumbMetrics> {
    if max_offset_y <= 0.5 || viewport_h <= 1.0 || track_h <= 1.0 {
        return None;
    }
    let content_h = viewport_h + max_offset_y;
    let min_thumb = MIN_THUMB_HEIGHT_PX.min(track_h);
    let height = ((viewport_h / content_h) * track_h).clamp(min_thumb, track_h);
    let scrollable_track = (track_h - height).max(0.0);
    let progress = (-offset_y / max_offset_y).clamp(0.0, 1.0);
    let top = progress * scrollable_track;
    Some(ThumbMetrics { top, height })
}

/// Maps a target thumb top within `[0, track_h - thumb_h]` back to GPUI scroll `offset.y <= 0.0`.
pub fn offset_y_for_thumb_top(
    thumb_top: f32,
    track_h: f32,
    thumb_h: f32,
    max_offset_y: f32,
) -> f32 {
    let scrollable_track = track_h - thumb_h;
    if max_offset_y <= 0.0 || scrollable_track <= 0.5 {
        return 0.0;
    }
    let progress = (thumb_top / scrollable_track).clamp(0.0, 1.0);
    -(progress * max_offset_y)
}

/// Wraps a `.overflow_y_scroll().track_scroll(&pane.handle)` container with a sleek
/// right-edge vertical scrollbar that auto-hides when there is no overflow.
pub fn scroll_area(
    pane: &ScrollPaneState,
    is_dark: bool,
    scroll_div: impl IntoElement,
) -> impl IntoElement {
    scroll_area_with_bottom_inset(pane, is_dark, 0., scroll_div)
}

/// Keep the painted thumb and its hitbox above a rounded corner without
/// shortening the viewport or changing the content's scroll range.
pub fn scroll_area_with_bottom_inset(
    pane: &ScrollPaneState,
    is_dark: bool,
    bottom_inset: f32,
    scroll_div: impl IntoElement,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .w_full()
        .relative()
        .flex()
        .flex_col()
        .child(scroll_div)
        .child(vertical_scrollbar(pane, is_dark, bottom_inset))
}

/// Fit the whole track to the visible pane before calculating the thumb.
/// Clipping a full-length thumb at paint time would hide its ends and leave
/// the last part of a drag outside the window.
fn visible_track(
    rail: Bounds<Pixels>,
    pane: Bounds<Pixels>,
    mask: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
) -> Option<Bounds<Pixels>> {
    let visible = pane.intersect(&mask).intersect(&viewport);
    let width = rail.size.width.min(visible.size.width);
    let right = rail.right().min(visible.right());
    let top = rail.top().max(visible.top());
    let bottom = rail.bottom().min(visible.bottom());
    if width < px(THUMB_WIDTH_ACTIVE_PX + THUMB_RIGHT_MARGIN_PX)
        || right - width < visible.left()
        || bottom - top <= px(TRACK_PAD_Y_PX * 2.)
    {
        return None;
    }
    Some(Bounds::new(
        point(right - width, top),
        size(width, bottom - top),
    ))
}

/// Standalone right-edge vertical scrollbar overlay.
/// Must be mounted as a sibling AFTER its `.overflow_y_scroll().track_scroll(&pane.handle)`
/// container inside a `.relative()` parent so `max_offset` and `bounds` are fresh on the same frame.
fn vertical_scrollbar(
    pane: &ScrollPaneState,
    is_dark: bool,
    bottom_inset: f32,
) -> impl IntoElement {
    let handle_prepaint = pane.handle.clone();
    let handle_paint = pane.handle.clone();
    let interaction_paint = pane.interaction.clone();

    canvas(
        move |bounds, window, _cx| -> Option<(ThumbMetrics, Hitbox, f32, f32, f32)> {
            let max_offset_y = f32::from(handle_prepaint.max_offset().y);
            let pane = handle_prepaint.bounds();
            let bounds = visible_track(
                bounds,
                pane,
                window.content_mask().bounds,
                window.fully_visible_bounds(),
            )?;
            let viewport_h = f32::from(pane.size.height);
            let offset_y = f32::from(handle_prepaint.offset().y);
            let track_top = f32::from(bounds.origin.y) + TRACK_PAD_Y_PX;
            let track_h = (f32::from(bounds.size.height) - TRACK_PAD_Y_PX * 2.0).max(0.0);

            let metrics = compute_thumb_metrics(viewport_h, max_offset_y, offset_y, track_h)?;
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            Some((metrics, hitbox, max_offset_y, track_top, track_h))
        },
        move |_bounds, state, window, _cx| {
            let Some((metrics, hitbox, max_offset_y, track_top, track_h)) = state else {
                // Content fits: clear any stale interaction state so re-entry starts clean.
                let mut st = interaction_paint.borrow_mut();
                st.hovered = false;
                st.dragging = None;
                return;
            };

            let is_dragging = interaction_paint.borrow().dragging.is_some();
            let is_hovered = is_dragging || hitbox.is_hovered(window);
            interaction_paint.borrow_mut().hovered = is_hovered;

            let thumb_w = if is_hovered {
                THUMB_WIDTH_ACTIVE_PX
            } else {
                THUMB_WIDTH_IDLE_PX
            };
            let thumb_right = f32::from(hitbox.bounds.right()) - THUMB_RIGHT_MARGIN_PX;
            let thumb_bounds = Bounds {
                origin: point(px(thumb_right - thumb_w), px(track_top + metrics.top)),
                size: size(px(thumb_w), px(metrics.height)),
            };

            // Matched to official HyperConnect light/dark scrollbar palette
            let thumb_rgba = match (is_dark, is_dragging, is_hovered) {
                (false, true, _) => 0x00000066,
                (false, false, true) => 0x00000048,
                (false, false, false) => 0x00000026,
                (true, true, _) => 0xffffff66,
                (true, false, true) => 0xffffff48,
                (true, false, false) => 0xffffff26,
            };

            window.paint_quad(quad(
                thumb_bounds,
                Corners::all(px(thumb_w * 0.5)),
                rgba(thumb_rgba),
                Edges::default(),
                rgba(0x00000000),
                BorderStyle::Solid,
            ));

            // 1) MouseDown on thumb or track: begin drag (or jump-to-click + drag)
            {
                let hitbox = hitbox.clone();
                let handle = handle_paint.clone();
                let interaction = interaction_paint.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                        return;
                    }
                    if !hitbox.is_hovered(window) {
                        return;
                    }
                    cx.stop_propagation();

                    let mouse_y = f32::from(ev.position.y);
                    let rel_y = mouse_y - track_top;
                    let cur = handle.offset();
                    let cur_y = f32::from(cur.y);
                    let in_thumb = rel_y >= metrics.top && rel_y <= (metrics.top + metrics.height);

                    let start_offset_y = if in_thumb {
                        cur_y
                    } else {
                        let target_top = rel_y - metrics.height * 0.5;
                        let jumped_y = offset_y_for_thumb_top(
                            target_top,
                            track_h,
                            metrics.height,
                            max_offset_y,
                        );
                        handle.set_offset(point(cur.x, px(jumped_y)));
                        jumped_y
                    };

                    interaction.borrow_mut().dragging = Some(ThumbDrag {
                        start_mouse_y: mouse_y,
                        start_offset_y,
                        track_height: track_h,
                        thumb_height: metrics.height,
                        max_offset_y,
                    });
                    window.refresh();
                });
            }

            // 2) MouseMove: update dragged scroll offset or hover visual transition
            {
                let hitbox = hitbox.clone();
                let handle = handle_paint.clone();
                let interaction = interaction_paint.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let drag_opt = interaction.borrow().dragging;
                    if let Some(drag) = drag_opt {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            interaction.borrow_mut().dragging = None;
                            window.refresh();
                            return;
                        }
                        let scrollable_track = drag.track_height - drag.thumb_height;
                        if scrollable_track > 0.5 && drag.max_offset_y > 0.0 {
                            let delta_y = f32::from(ev.position.y) - drag.start_mouse_y;
                            let delta_scroll = (delta_y / scrollable_track) * drag.max_offset_y;
                            let next_y =
                                (drag.start_offset_y - delta_scroll).clamp(-drag.max_offset_y, 0.0);
                            let cur = handle.offset();
                            handle.set_offset(point(cur.x, px(next_y)));
                            window.refresh();
                        }
                        return;
                    }

                    let now_hovered = hitbox.is_hovered(window);
                    let mut st = interaction.borrow_mut();
                    if st.hovered != now_hovered {
                        st.hovered = now_hovered;
                        window.refresh();
                    }
                });
            }

            // 3) MouseUp: release active thumb drag cleanly
            {
                let interaction = interaction_paint.clone();
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, _cx| {
                    if phase != DispatchPhase::Capture || ev.button != MouseButton::Left {
                        return;
                    }
                    if interaction.borrow_mut().dragging.take().is_some() {
                        window.refresh();
                    }
                });
            }
        },
    )
    .absolute()
    .top_0()
    .right_0()
    .bottom(px(bottom_inset))
    .w(px(TRACK_HIT_WIDTH_PX))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn a_clipped_track_still_reaches_the_end_of_the_document() {
        let rail = rect(788., 80., 12., 500.);
        let pane = rect(200., 80., 600., 500.);
        let mask = rect(0., 96., 800., 460.);
        let viewport = rect(0., 0., 780., 490.);
        let track = visible_track(rail, pane, mask, viewport).unwrap();
        assert_eq!(track, rect(768., 96., 12., 394.));
        let h = f32::from(track.size.height) - 2. * TRACK_PAD_Y_PX;
        let end = compute_thumb_metrics(500., 400., -400., h).unwrap();
        assert!((end.top + end.height - h).abs() < 0.01);
        assert_eq!(offset_y_for_thumb_top(end.top, h, end.height, 400.), -400.);
    }

    #[test]
    fn preserves_corner_insets_and_skips_obscured_panes() {
        let pane = rect(20., 100., 300., 400.);
        let viewport = rect(0., 0., 640., 600.);
        for inset in [0., 12., 26.] {
            let rail = rect(308., 100., 12., 400. - inset);
            assert_eq!(visible_track(rail, pane, viewport, viewport), Some(rail));
            let hidden = rect(0., 0., 640., 100.);
            assert_eq!(visible_track(rail, pane, hidden, viewport), None);
            let narrow = rect(20., 100., 5., 400.);
            assert_eq!(visible_track(rail, pane, narrow, viewport), None);
        }
    }

    #[test]
    fn hides_thumb_when_content_fits_viewport() {
        assert_eq!(compute_thumb_metrics(500.0, 0.0, 0.0, 492.0), None);
        assert_eq!(compute_thumb_metrics(500.0, 0.4, 0.0, 492.0), None);
    }

    #[test]
    fn computes_proportional_thumb_top_and_bottom() {
        // viewport=500, max_offset=500 => content=1000 => 50% thumb height
        let top = compute_thumb_metrics(500.0, 500.0, 0.0, 500.0).expect("overflow thumb");
        assert!((top.height - 250.0).abs() < 0.01);
        assert!((top.top - 0.0).abs() < 0.01);

        let mid = compute_thumb_metrics(500.0, 500.0, -250.0, 500.0).expect("overflow thumb");
        assert!((mid.top - 125.0).abs() < 0.01);

        let bot = compute_thumb_metrics(500.0, 500.0, -500.0, 500.0).expect("overflow thumb");
        assert!((bot.top - 250.0).abs() < 0.01);
    }

    #[test]
    fn clamps_minimum_thumb_height_and_roundtrips_drag_offset() {
        let m = compute_thumb_metrics(400.0, 20_000.0, -10_000.0, 392.0).expect("overflow thumb");
        assert!((m.height - MIN_THUMB_HEIGHT_PX).abs() < 0.01);
        let mapped = offset_y_for_thumb_top(m.top, 392.0, m.height, 20_000.0);
        assert!((mapped - (-10_000.0)).abs() < 1.0);
    }
}
