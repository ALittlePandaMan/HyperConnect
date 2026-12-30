//! GPUI bindings for the icons from HyperConnect 2.0.6.644.
//! See docs/icon-sources-644.json and THIRD_PARTY_NOTICES.md for attribution.

use crate::theme::{NAV_ICON, TOOL_ICON, ThemePalette};
use gpui::{IntoElement, ObjectFit, RenderImage, div, img, prelude::*, px, rgb, rgba, svg};
use std::sync::{Arc, OnceLock};

macro_rules! asset {
    ($file:expr) => {
        include_bytes!(concat!("../assets/mi/", $file)) as &'static [u8]
    };
}

// D3D11 interpolates straight BGRA before applying alpha. Extend the nearest
// visible colour by one texel so transparent black cannot darken rounded edges.
fn extend_edge_colors(pixels: &mut image::RgbaImage) {
    let (width, height) = pixels.dimensions();
    for y in 0..height {
        for x in 0..width {
            if pixels[(x, y)][3] != 0 {
                continue;
            }
            let mut best = [0; 4];
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let sample = pixels[(nx, ny)].0;
                    if sample[3] > best[3] {
                        best = sample;
                    }
                }
            }
            if best[3] != 0 {
                pixels[(x, y)].0[..3].copy_from_slice(&best[..3]);
            }
        }
    }
}

// Render these small colour icons from the first frame, including when the
// compact drawer opens. Colour layers are baked into the local assets.
pub(super) fn decode_icon(data: &[u8]) -> Arc<RenderImage> {
    let mut pixels = image::load_from_memory_with_format(data, image::ImageFormat::Png)
        .expect("validated embedded icon")
        .into_rgba8();
    extend_edge_colors(&mut pixels);
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
        pixels
    )]))
}

macro_rules! raster {
    ($file:expr) => {{
        static IMAGE: OnceLock<Arc<RenderImage>> = OnceLock::new();
        img(IMAGE.get_or_init(|| decode_icon(asset!($file))).clone()).flex_shrink_0()
    }};
}

pub fn share_attachment(kind: hc_runtime::transfer::FileKind) -> impl IntoElement {
    use hc_runtime::transfer::FileKind::*;
    match kind {
        Picture => raster!("ms-picture.png"),
        Video => raster!("ms-video.png"),
        Music => raster!("ms-music.png"),
        Word => raster!("ms-word.png"),
        Excel => raster!("ms-excel.png"),
        Presentation => raster!("ms-ppt.png"),
        Pdf => raster!("ms-pdf.png"),
        Archive => raster!("ms-zip.png"),
        Text => raster!("ms-txt.png"),
        File => raster!("ms-file.png"),
    }
    .size(px(32.))
    .object_fit(ObjectFit::Contain)
}
// Keep the original translucent foreground over the actual theme background.
pub fn icon_ink(p: ThemePalette) -> u32 {
    if p.is_dark { 0xffffff } else { 0x000000 }
}

pub fn toolbar_ink(p: ThemePalette) -> u32 {
    p.icon_default
}

pub fn tinted_svg(data: &'static [u8], size_px: f32, color: u32) -> gpui::Svg {
    svg()
        .data(data)
        .size(px(size_px))
        .flex_shrink_0()
        .text_color(rgb(color))
}

pub const SVG_WIN_MIN: &[u8] = asset!("window-min.svg");
pub const SVG_WIN_MAX: &[u8] = asset!("window-max.svg");
pub const SVG_WIN_RESTORE: &[u8] = asset!("window-restore.svg");
pub const SVG_WIN_CLOSE: &[u8] = asset!("window-close.svg");

macro_rules! masks {
    ($($name:ident => ($file:literal, $size:expr)),* $(,)?) => {
        $(pub fn $name(color: u32) -> gpui::Svg {
            tinted_svg(asset!($file), $size, color)
        })*
        #[cfg(test)]
        const MASKS: &[&[u8]] = &[$(asset!($file)),*];
    }
}

masks! {
    icon_assistant_new => ("assistant-new.svg", TOOL_ICON),
    icon_assistant_history => ("assistant-history.svg", TOOL_ICON),
    icon_assistant_send => ("assistant-send.svg", 17.),
    icon_assistant_fold => ("assistant-fold.svg", TOOL_ICON),
    icon_detail_close => ("close.svg",24.),
    icon_find_next => ("settings-next.svg",20.),
    icon_video_disc => ("video-play.svg",20.),
    icon_video_triangle => ("video-triangle.svg",20.),
    icon_check => ("selected-check.svg",16.),
    icon_share_check => ("share-check.svg",36.),
    icon_sidebar_toggle => ("sidebar.svg", 22.),
    icon_interconnect => ("interconnect.svg", NAV_ICON),
    icon_mishare => ("transfer.svg", NAV_ICON),
    icon_pc_small => ("pc.svg", 16.),
    icon_lan_wifi => ("wifi.svg", TOOL_ICON),
    icon_plus => ("note-add.svg", 19.),
    icon_sort => ("note-sort.svg", 19.),
    icon_search => ("search.svg", 19.),
    icon_trash => ("note-trash.svg", 28.),
    icon_more_horiz => ("more.svg", TOOL_ICON),
    icon_chevron_down => ("scope-down.svg", 16.),
    icon_chevron_left => ("back.svg", TOOL_ICON),
    icon_note_more => ("note-more.svg", 16.),
    icon_gallery_back => ("gallery-back.svg", 40.),
    icon_gallery_add_album => ("gallery-add.svg", TOOL_ICON),
    icon_gallery_create_album => ("gallery-create.svg", TOOL_ICON),
    icon_gallery_download => ("gallery-download.svg", TOOL_ICON),
    icon_gallery_recover => ("gallery-recover.svg", TOOL_ICON),
    icon_gallery_refresh => ("gallery-refresh.svg", TOOL_ICON),
    icon_gallery_scope_albums => ("scope-albums.svg", TOOL_ICON),
    icon_gallery_scope_photos => ("scope-photos.svg", TOOL_ICON),
    icon_gallery_scope_videos => ("scope-videos.svg", TOOL_ICON),
    icon_gallery_scope_trash => ("scope-trash.svg", TOOL_ICON),
    icon_gallery_trash => ("gallery-remove.svg", TOOL_ICON),
    icon_gallery_upload => ("gallery-import.svg", TOOL_ICON),
}

pub fn icon_chevron_right_sized(color: u32, size_px: f32) -> gpui::Svg {
    tinted_svg(asset!("scope-right.svg"), size_px, color)
}

pub fn settings_arrow(p: ThemePalette) -> gpui::Svg {
    tinted_svg(asset!("settings-next.svg"), 16., icon_ink(p)).text_color(rgba(if p.is_dark {
        0xffffff4d
    } else {
        0x00000040
    }))
}

pub fn dialog_close(p: ThemePalette) -> gpui::Svg {
    tinted_svg(asset!("close.svg"), 16., icon_ink(p))
        .text_color(rgba(if p.is_dark { 0xffffff73 } else { 0x00000073 }))
        .group_hover("dialog-close", move |s| {
            s.text_color(rgba(if p.is_dark { 0xffffffbf } else { 0x000000bf }))
        })
}

// Rasterize at the target pixel grid for common Windows display scales.
// Changing monitors reselects the image without keeping a cache per window.
fn nav_pixels(scale: f32) -> u32 {
    match (NAV_ICON * scale).round() as u32 {
        n @ (22 | 28 | 33 | 44) => n,
        _ => 88,
    }
}

macro_rules! nav_icon {
    ($name:ident, $file:literal) => {
        pub fn $name(scale: f32) -> impl IntoElement {
            match nav_pixels(scale) {
                22 => raster!(concat!($file, "-22.png")),
                28 => raster!(concat!($file, "-28.png")),
                33 => raster!(concat!($file, "-33.png")),
                44 => raster!(concat!($file, "-44.png")),
                _ => raster!(concat!($file, "-88.png")),
            }
            .size(px(NAV_ICON))
        }
    };
}
nav_icon!(icon_gallery, "photos");
nav_icon!(icon_notes, "notes");
nav_icon!(icon_find_device, "find");

pub fn icon_gallery_sized(size: f32) -> impl IntoElement {
    raster!("photos-88.png").size(px(size))
}

pub fn gallery_empty_icon() -> impl IntoElement {
    raster!("gallery-empty.png").size(px(80.))
}

pub fn notes_login_icon() -> impl IntoElement {
    raster!("notes-login.png").size(px(80.))
}

pub fn find_login_icon() -> impl IntoElement {
    raster!("find-empty.png").size(px(80.))
}

pub fn find_empty_icon() -> impl IntoElement {
    raster!("find-empty.png").size(px(48.)).flex_shrink_0()
}

pub fn assistant_icon(scale: f32, size: f32) -> impl IntoElement {
    match (scale * size).round() as u32 {
        20 => raster!("assistant-20.png"),
        25 => raster!("assistant-25.png"),
        30 => raster!("assistant-30.png"),
        40 => raster!("assistant-40.png"),
        _ => raster!("assistant-80.png"),
    }
    .size(px(size))
}
// GPUI tints an SVG as a single alpha mask. Paint the original foreground separately.
pub fn icon_video_play() -> impl IntoElement {
    div()
        .relative()
        .size(px(20.))
        .flex_shrink_0()
        .child(icon_video_disc(0xffffff))
        .child(icon_video_triangle(0x333333).absolute().inset_0())
}
// Unlike a monochrome mask, the device illustration contains gradients.
pub fn earbuds_icon(scale: f32) -> gpui::AnyElement {
    static EARBUDS: OnceLock<Arc<gpui::Image>> = OnceLock::new();
    let image = EARBUDS.get_or_init(|| {
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Svg,
            asset!("map-earbuds.svg").to_vec(),
        ))
    });
    img(image.clone())
        .w(px(36. * scale))
        .h(px(25.6 * scale))
        .flex_shrink_0()
        .into_any_element()
}

pub fn avatar_circle(size: f32) -> impl IntoElement {
    raster!("avatar.png").size(px(size))
}

// The note editor assets include their original padding inside a 36-unit viewBox.
pub fn note_format_icon(index: usize, color: u32) -> gpui::AnyElement {
    let data = match index {
        0 => asset!("note-title.svg"),
        1 => asset!("note-bold.svg"),
        2 => asset!("note-picture.svg"),
        3 => asset!("note-italic.svg"),
        4 => asset!("note-task.svg"),
        5 => asset!("note-strike.svg"),
        6 => asset!("note-list.svg"),
        7 => asset!("note-numbers.svg"),
        8 => asset!("note-divider.svg"),
        9 => asset!("note-quote.svg"),
        10 => return tinted_svg(asset!("note-code.svg"), 18., color).into_any_element(),
        11 => return tinted_svg(asset!("link.svg"), 18., color).into_any_element(),
        12 => asset!("note-h1.svg"),
        13 => asset!("note-h3.svg"),
        14 => asset!("note-underline.svg"),
        15 => asset!("note-mark.svg"),
        _ => unreachable!("unknown note format"),
    };
    tinted_svg(data, 28., color).into_any_element()
}

fn resample(mut pixels: image::RgbaImage, edge: u32, premultiplied: bool) -> image::RgbaImage {
    if !premultiplied {
        for p in pixels.pixels_mut() {
            let a = p[3] as u16;
            for c in &mut p.0[..3] {
                *c = ((*c as u16 * a + 127) / 255) as u8;
            }
        }
    }
    let mut dst =
        image::imageops::resize(&pixels, edge, edge, image::imageops::FilterType::Lanczos3);
    for p in dst.pixels_mut() {
        let a = p[3] as u32;
        if let Some(alpha) = std::num::NonZeroU32::new(a) {
            for c in &mut p.0[..3] {
                *c = ((*c as u32 * 255 + a / 2) / alpha).min(255) as u8;
            }
        }
    }
    extend_edge_colors(&mut dst);
    dst
}

pub fn app_badge(badge: &hc_mirror::desktop::Badge, edge: u32) -> Option<Arc<RenderImage>> {
    let src = image::RgbaImage::from_raw(badge.edge, badge.edge, badge.bgra.clone())?;
    let dst = resample(src, edge, false);
    Some(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(dst)
    ])))
}
fn desktop_pixels(edge: u32) -> image::RgbaImage {
    let tree = resvg::usvg::Tree::from_data(asset!("mirror.svg"), &Default::default())
        .expect("embedded desktop SVG");
    let high = edge * 4;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(high, high).unwrap();
    let transform = resvg::tiny_skia::Transform::from_scale(
        high as f32 / tree.size().width(),
        high as f32 / tree.size().height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let high_res = image::RgbaImage::from_raw(high, high, pixmap.take()).unwrap();
    let mut pixels = resample(high_res, edge, true);
    for p in pixels.pixels_mut() {
        p.0.swap(0, 2);
    }
    pixels
}
pub fn desktop_icon(size: f32, edge: u32) -> gpui::AnyElement {
    static ICONS: [OnceLock<Arc<RenderImage>>; 193] = [const { OnceLock::new() }; 193];
    let image = ICONS[edge as usize].get_or_init(|| {
        Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            desktop_pixels(edge)
        )]))
    });
    img(image.clone())
        .flex_shrink_0()
        .size(px(size))
        .into_any_element()
}

#[test]
fn desktop_vector_has_visible_detail_at_fractional_dpi() {
    for edge in [48, 60, 72, 96] {
        let pixels = desktop_pixels(edge);
        assert_eq!(pixels[(0, 0)][3], 0);
        assert_eq!(pixels[(edge / 2, edge / 2)][3], 255);
        assert!(
            pixels
                .pixels()
                .any(|p| p[3] > 200 && p[0] < 100 && p[1] < 100 && p[2] < 100)
        );
        assert!(pixels.pixels().any(|p| p[3] > 10 && p[3] < 245));
    }
}

// The model image is an 800 px square with transparent padding around a
// 310 x 664 px handset. Size the hit area and shadow to the handset only.
pub fn phone_illustration(height: f32, image: Option<Arc<RenderImage>>) -> gpui::AnyElement {
    let art = match image {
        Some(pixels) => img(pixels).flex_shrink_0(),
        None => raster!("xiaomi-14-list.png"),
    };
    div()
        .w(px(height * 310. / 664.))
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(art.size(px(height * 800. / 664.)))
        .into_any_element()
}

pub fn unknown_tablet(height: f32) -> gpui::AnyElement {
    div()
        .h(px(height))
        .w(px(height * 0.75))
        .flex_shrink_0()
        .rounded(px(height * 0.06))
        .border(px((height * 0.036).max(1.)))
        .border_color(rgb(0x4a505e))
        .bg(rgb(0xc9ddf7))
        .into_any_element()
}

pub fn unknown_phone(height: f32) -> gpui::AnyElement {
    raster!("device-phone.png")
        .size(px(height))
        .into_any_element()
}

pub fn interconnect_intro_illustration(slide: usize, compact: bool) -> impl IntoElement {
    let art = match slide {
        0 => raster!("intro-notification.png"),
        1 => raster!("intro-desktop.png"),
        _ => raster!("intro-transfer.png"),
    };
    // Explicit dimensions keep the intrinsic PNG aspect ratio from sizing the image past its flex parent.
    let height = if compact { 142. } else { 220. };
    art.w(px(height * 420. / 220.))
        .h(px(height))
        .max_w(gpui::relative(1.))
        .object_fit(ObjectFit::Contain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_art_has_the_original_transparent_canvas() {
        let png = image::load_from_memory(asset!("xiaomi-14-list.png"))
            .unwrap()
            .into_rgba8();
        assert_eq!(png.dimensions(), (800, 800));
        assert_eq!(png[(100, 400)][3], 0);
        assert_eq!(png[(400, 60)][3], 0);
        assert_eq!(png[(400, 400)][3], 255);
        assert!(png[(400, 150)][0] > 160);
        assert!(png[(400, 650)][0] < 80);
    }

    #[test]
    fn transparent_border_keeps_alpha_and_only_extends_one_texel() {
        let mut pixels = image::RgbaImage::new(3, 2);
        pixels[(0, 0)] = image::Rgba([200, 100, 20, 210]);
        extend_edge_colors(&mut pixels);
        assert_eq!(pixels[(0, 0)].0, [200, 100, 20, 210]);
        assert_eq!(pixels[(1, 1)].0, [200, 100, 20, 0]);
        assert_eq!(pixels[(2, 0)].0, [0; 4]);
    }

    #[test]
    fn icon_files_are_self_contained() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mi");
        let mut count = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let file = entry.unwrap().path();
            if file.extension().is_none_or(|e| e != "svg") {
                continue;
            }
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(
                raw.contains("<svg ") && raw.contains("viewBox=") && raw.contains("</svg>"),
                "{file:?}"
            );
            for disallowed in [
                "<script",
                "<foreignObject",
                "currentColor",
                "href=\"http",
                "href='http",
                "url(http",
                "file://",
            ] {
                assert!(!raw.contains(disallowed), "{file:?} contains {disallowed}");
            }
            count += 1;
        }
        assert!(count >= MASKS.len());
        for icon in MASKS {
            let xml = std::str::from_utf8(icon).unwrap();
            assert!(!xml.contains("<linearGradient") && !xml.contains("<radialGradient"));
        }
    }

    #[test]
    fn navigation_and_gallery_have_distinct_source_icons() {
        let icons: &[&[u8]] = &[
            asset!("interconnect.svg"),
            asset!("transfer.svg"),
            asset!("photos-22.png"),
            asset!("notes-22.png"),
            asset!("find-22.png"),
            asset!("gallery-import.svg"),
            asset!("gallery-add.svg"),
            asset!("gallery-download.svg"),
            asset!("gallery-remove.svg"),
            asset!("gallery-refresh.svg"),
        ];
        for (i, icon) in icons.iter().enumerate() {
            assert!(!icons[..i].contains(icon));
        }
    }

    #[test]
    fn navigation_uses_valid_native_pixel_sizes() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/mi");
        for (scale, px) in [(1., 22), (1.25, 28), (1.5, 33), (2., 44), (1.75, 88)] {
            assert_eq!(nav_pixels(scale), px);
            for name in ["photos", "notes", "find"] {
                let path = dir.join(format!("{name}-{px}.png"));
                let image = image::open(&path).unwrap().into_rgba8();
                assert_eq!(image.dimensions(), (px, px));
                assert!(image.pixels().any(|p| p[3] > 200 && p[0] != p[1]));
                assert_eq!(image[(0, 0)][3], 0);
            }
        }
    }

    #[test]
    fn distinct_button_roles_use_distinct_masks() {
        assert_ne!(asset!("more.svg"), asset!("note-more.svg"));
        assert_ne!(asset!("scope-right.svg"), asset!("settings-next.svg"));
        assert_ne!(asset!("window-close.svg"), asset!("close.svg"));
        assert_ne!(asset!("wifi.svg"), asset!("wifi-off.svg"));
    }
}
