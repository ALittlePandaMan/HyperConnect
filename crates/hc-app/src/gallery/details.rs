use super::*;

const ROW_HEIGHT: f32 = 110. / 3.;
const HEADER: f32 = 58.;
const FOOTER: f32 = 96.;

fn file_size(bytes: u64) -> String {
    match bytes {
        0..=1023 => format!("{bytes} B"),
        1024..=1_048_575 => format!("{:.2} KB", bytes as f64 / 1024.),
        _ => format!("{:.2} MB", bytes as f64 / 1_048_576.),
    }
}

impl GalleryView {
    pub(crate) fn show_details(&self) -> bool {
        self.details && self.preview.is_some_and(|i| i < self.photos.len())
    }

    pub(crate) fn close_details(&mut self) {
        self.details = false;
    }

    fn detail_rows(&self) -> Vec<(&'static str, String)> {
        let Some(photo) = self.preview.and_then(|i| self.photos.get(i)) else {
            return Vec::new();
        };
        let mut rows = vec![("名称", photo.name.to_string())];
        let info = &photo.info;
        // The trash timeline is sorted by deletion time, not capture time.
        if let Some(t) = preview::photo_time(info.date_taken) {
            rows.push(("拍摄时间", t.strftime("%Y-%m-%d %H:%M:%S").to_string()));
        }
        let video = photo.video_seconds.is_some();
        let dimensions = info.dimensions.or_else(|| {
            let size = self.original.as_ref().filter(|_| !video)?.size(0);
            Some((size.width.0 as u32, size.height.0 as u32))
        });
        if let Some((width, height)) = dimensions {
            rows.push(("尺寸", format!("{width} × {height}px")));
        }
        if let Some(angle) = info.rotation {
            rows.push(("旋转角度", format!("{angle}°")));
        }
        if let Some(bytes) = info.file_size {
            rows.push(("文件大小", file_size(bytes)));
        }
        if video {
            if let Some(codec) = &info.codec {
                rows.push(("视频编码", codec.clone()));
            }
            if let Some(rate) = info.bit_rate {
                rows.push(("视频码率", format!("{} kbps", rate / 1024)));
            }
        }
        rows
    }
}

impl HyperConnectApp {
    pub(crate) fn render_media_details(
        &self,
        p: ThemePalette,
        layout: ResponsiveLayout,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows = self.gallery.detail_rows();
        let height =
            (HEADER + ROW_HEIGHT * rows.len() as f32 + FOOTER).min(layout.viewport_height - 24.);
        let pane = &self.scrolls.gallery_details;
        let list = div()
            .id("media-info-values")
            .flex_1()
            .min_h_0()
            .px(px(MD))
            .overflow_y_scroll()
            .track_scroll(&pane.handle)
            .text_size(px(12.))
            .line_height(px(17.))
            .children(rows.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .items_center()
                    .min_h(px(ROW_HEIGHT))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(rgb(if p.is_dark { p.border } else { 0xe5e6eb }))
                    .child(div().w(px(60.)).flex_shrink_0().child(label))
                    .child(div().min_w_0().flex_1().child(value))
            }));
        let done = control("media-info-done", p)
            .mt(px(36.))
            .w_full()
            .h(px(36.))
            .flex_shrink_0()
            .rounded_full()
            .bg(rgb(p.accent))
            .hover(|s| s.opacity(0.92))
            .active(|s| s.opacity(0.8))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(0xffffff))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child("知道了")
            .on_click(cx.listener(|app, _, _, cx| {
                cx.stop_propagation();
                app.gallery.close_details();
                cx.notify();
            }));
        self.keyboard
            .overlay(Layer::MediaInfo, "media-info-overlay")
            .absolute()
            .inset_0()
            .bg(rgba(if p.is_dark {
                p.overlay_scrim
            } else {
                0x00000033
            }))
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|app, _, _, cx| {
                app.gallery.close_details();
                cx.notify();
            }))
            .child(
                div()
                    .id("media-info-card")
                    .w(px(348_f32.min(layout.viewport_width - 24.)))
                    .h(px(height))
                    .px(px(24.))
                    .pb(px(24.))
                    .rounded(px(MD))
                    .bg(rgb(if p.is_dark { p.surface } else { 0xf8f9fc }))
                    .text_color(rgb(if p.is_dark { p.text_primary } else { 0x000000 }))
                    .flex()
                    .flex_col()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .h(px(HEADER))
                            .flex_shrink_0()
                            .pt(px(20.))
                            .text_center()
                            .text_size(px(18.))
                            .line_height(px(26.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("信息"),
                    )
                    .child(scroll_area(pane, p.is_dark, list))
                    .child(done),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_details_preserve_source_dimensions_and_skip_missing_capture_time() {
        let mut view = GalleryView {
            preview: Some(0),
            details: true,
            photos: vec![Photo {
                key: 1,
                name: "example.mp4".into(),
                date: None,
                taken: 1_700_000_000,
                info: hc_cloud::gallery::catalog::MediaInfo {
                    dimensions: Some((1920, 1080)),
                    rotation: Some(270),
                    file_size: Some(49_287_786),
                    codec: Some("h264".into()),
                    bit_rate: Some(20_514_970),
                    ..Default::default()
                },
                video_seconds: Some(18),
                image: None,
                attempted: false,
            }],
            ..Default::default()
        };
        let rows = view.detail_rows();
        let values: Vec<_> = rows.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            values,
            [
                "example.mp4",
                "1920 × 1080px",
                "270°",
                "47.00 MB",
                "h264",
                "20034 kbps"
            ]
        );
        view.photos[0].video_seconds = None;
        assert_eq!(view.detail_rows().len(), 4);
        view.close_details();
        assert!(!view.show_details());
    }
}
