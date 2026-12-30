//! Shared measurements in logical pixels and the two application palettes.

pub const XS: f32 = 4.;
pub const SM: f32 = 8.;
pub const MD: f32 = 12.;
pub const LG: f32 = 16.;
pub const XL: f32 = 24.;
pub const NAV_ICON: f32 = 22.;
pub const TOOL_ICON: f32 = 20.;
pub const BUTTON: f32 = 36.;
// Page actions, titles and the floating assistant share the same centre line.
pub const TITLEBAR_HEIGHT: f32 = 48.;
pub const HEADER_HEIGHT: f32 = 64.;
pub const HEADER_BUTTON_INSET: f32 = (HEADER_HEIGHT - BUTTON) / 2.;
pub const HEADER_ACTION_END: f32 = HEADER_BUTTON_INSET + BUTTON + SM;
pub const NOTE_TOOLBAR_START: f32 = MD;
// The first toolbar glyph spans about 16 logical pixels inside its button.
pub const NOTE_EDITOR_INSET: f32 = NOTE_TOOLBAR_START + (BUTTON - 16.) / 2.;
pub const NOTE_COLUMN_MAX: f32 = 988.;
pub const NOTE_TOOLBAR_DIVIDER: f32 = 9.;
pub const DIALOG_RADIUS: f32 = 26.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub is_dark: bool,
    pub canvas_bg: u32,
    pub topbar_bg: u32,
    pub topbar_border: u32,
    pub sidebar_bg: u32,
    pub sidebar_border: u32,
    pub dialog_sidebar_bg: u32,
    pub note_search_bg: u32,
    pub note_card_selected: u32,
    pub surface: u32,
    pub surface_muted: u32,
    pub surface_hover: u32,
    pub border: u32,
    pub border_subtle: u32,
    pub text_primary: u32,
    pub icon_default: u32,
    pub section_header: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub accent_soft: u32,
    pub accent_text: u32,
    pub danger_text: u32,
    pub overlay_scrim: u32,
    pub map_bg: u32,
    pub map_road: u32,
    pub map_block: u32,
    pub map_park: u32,
    pub map_water: u32,
    pub close_hover: u32,
}

impl ThemePalette {
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self {
                is_dark: false,
                canvas_bg: 0xfbfbfb,
                topbar_bg: 0xf6f6f6,
                topbar_border: 0xdddddd,
                sidebar_bg: 0xf6f6f6,
                sidebar_border: 0xeaeaea,
                dialog_sidebar_bg: 0xf3f3f3,
                note_search_bg: 0xf2f2f7,
                note_card_selected: 0xf1f1f1,
                surface: 0xffffff,
                surface_muted: 0xf2f3f7,
                surface_hover: 0xe8e8e8,
                border: 0xdde0e8,
                border_subtle: 0xe8e8e8,
                text_primary: 0x1c1f28,
                icon_default: 0x333333,
                section_header: 0x939393,
                text_secondary: 0x636878,
                text_muted: 0x828483,
                accent: 0x3482ff,
                accent_soft: 0xe6edf7,
                accent_text: 0x3482ff,
                danger_text: 0xfa382e,
                overlay_scrim: 0x00000059,
                map_bg: 0xf1f2f4,
                map_road: 0xffffff,
                map_block: 0xe1e7ee,
                map_park: 0xd1edbe,
                map_water: 0xcdd8e6,
                close_hover: 0xe81123,
            },
            ThemeMode::Dark => Self {
                is_dark: true,
                canvas_bg: 0x14171f,
                topbar_bg: 0x20242d,
                topbar_border: 0x363a42,
                sidebar_bg: 0x20242d,
                sidebar_border: 0x32363e,
                dialog_sidebar_bg: 0x0d0f16,
                note_search_bg: 0x222633,
                note_card_selected: 0x222633,
                surface: 0x191c26,
                surface_muted: 0x222633,
                surface_hover: 0x222633,
                border: 0x282d3c,
                border_subtle: 0x1e2230,
                text_primary: 0xe2e4ea,
                icon_default: 0xf2f2f2,
                section_header: 0x868ba0,
                text_secondary: 0x868ba0,
                text_muted: 0x868ba0,
                accent: 0x4788ff,
                accent_soft: 0x1a2844,
                accent_text: 0x4788ff,
                danger_text: 0xff8a8e,
                overlay_scrim: 0x000000a6,
                map_bg: 0x161a22,
                map_road: 0x232936,
                map_block: 0x1e2430,
                map_park: 0x1b2b22,
                map_water: 0x19283d,
                close_hover: 0xe81123,
            },
        }
    }
}
