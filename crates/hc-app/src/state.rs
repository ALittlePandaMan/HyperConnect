use crate::theme::ThemeMode;
use hc_core::sanitize_file_name;
use hc_runtime::discovery::DiscoveryUiSnapshot;
use hc_storage::{ClientProfile, Settings};
use std::path::{Path, PathBuf};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalleryScope {
    Photos,
    Albums,
    Videos,
    RecentlyDeleted,
    Transfers,
}

impl GalleryScope {
    pub const ALL: [GalleryScope; 5] = [
        GalleryScope::Photos,
        GalleryScope::Albums,
        GalleryScope::Videos,
        GalleryScope::RecentlyDeleted,
        GalleryScope::Transfers,
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Photos => "照片",
            Self::Albums => "相册",
            Self::Videos => "视频",
            Self::RecentlyDeleted => "最近删除",
            Self::Transfers => "传输列表",
        }
    }

    pub fn actions(self) -> &'static [GalleryAction] {
        match self {
            Self::Photos => &[
                GalleryAction::Import,
                GalleryAction::AddToAlbum,
                GalleryAction::Download,
                GalleryAction::Delete,
                GalleryAction::Refresh,
            ],
            Self::Albums => &[GalleryAction::CreateAlbum, GalleryAction::Refresh],
            Self::Videos => &[
                GalleryAction::AddToAlbum,
                GalleryAction::Download,
                GalleryAction::Delete,
                GalleryAction::Refresh,
            ],
            Self::RecentlyDeleted => &[GalleryAction::Recover, GalleryAction::Refresh],
            Self::Transfers => &[],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GalleryAction {
    Import,
    AddToAlbum,
    CreateAlbum,
    Download,
    Delete,
    Recover,
    Refresh,
}

pub const INTERCONNECT_INTRO_SLIDES: &[(&str, &str)] = &[
    (
        "通知同步",
        "和小爱说：“把手机通知同步到电脑上”，不再错过任何重要消息，打开妙享桌面直接回复",
    ),
    (
        "妙享桌面",
        "可以在电脑上操作手机屏幕，还能像操作本地应用一样使用手机应用窗口",
    ),
    (
        "小米互传",
        "拖拽电脑文件到附近设备即可传输，快速实现文件数据互通",
    ),
];

pub const WINDOW_MIN_WIDTH_PX: f32 = 480.0;
pub const WINDOW_MIN_HEIGHT_PX: f32 = 560.0;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavPage {
    Interconnect,
    MiShare,
    Gallery,
    Notes,
    FindDevice,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    MyAccount,
    General,
    Interconnect,
    CloudService,
    Permissions,
}

impl SettingsTab {
    pub const GROUPS: &'static [&'static [Self]] = &[
        &[
            Self::MyAccount,
            Self::General,
            Self::Interconnect,
            Self::CloudService,
        ],
        &[Self::Permissions],
    ];

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::MyAccount => "我的账号",
            Self::General => "通用",
            Self::Interconnect => "设备互联",
            Self::CloudService => "云服务",
            Self::Permissions => "系统权限",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedOutgoingFile {
    pub display_name: String,
    pub path: PathBuf,
    pub size_bytes: Option<u64>,
    pub is_dir: bool,
    pub safe_name_ok: bool,
    pub status_note: String,
}

impl StagedOutgoingFile {
    pub fn from_metadata(path: PathBuf, is_dir: bool, size_bytes: Option<u64>) -> Self {
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<根目录>".into());
        if is_dir {
            return Self {
                display_name,
                path,
                size_bytes: None,
                is_dir: true,
                safe_name_ok: false,
                status_note: "目录暂不支持直接单文件发送，请拖入具体文件".into(),
            };
        }
        match sanitize_file_name(&display_name) {
            Ok(_) => Self {
                display_name,
                path,
                size_bytes,
                is_dir: false,
                safe_name_ok: true,
                status_note: "文件名安全校验通过，待合法会话就绪后可发送".into(),
            },
            Err(err) => Self {
                display_name,
                path,
                size_bytes,
                is_dir: false,
                safe_name_ok: false,
                status_note: format!("文件名未通过安全校验：{err}"),
            },
        }
    }
}
#[derive(Clone, Copy)]
pub struct ResponsiveLayout {
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub nav_collapsed: bool,
    pub nav_width: f32,
    pub show_nav_overlay: bool,
    pub modal_width: f32,
    pub modal_height: f32,
    pub modal_rail_width: f32,
    pub notes_single_pane: bool,
    pub notes_list_width: f32,
    pub notes_editor_width: f32,
    pub notes_editor_pad_x: f32,
    pub compact_main: bool,
    pub page_inset: f32,
    pub compact_height: bool,
    pub qr_modal_width: f32,
    pub qr_box_px: f32,
    pub find_card_width: f32,
    pub mishare_orb_cols: usize,
}
pub struct AppDomainState {
    pub assistant_open: bool,
    pub data: ClientProfile,
    pub discovery: DiscoveryUiSnapshot,
    pub page: NavPage,
    pub gallery_scope: GalleryScope,
    pub gallery_scope_menu_open: bool,
    pub gallery_more_open: bool,
    pub interconnect_carousel_index: usize,
    pub qr_login_modal_open: bool,
    pub find_login: bool,
    pub find_auth: hc_account::login::Status,
    pub cancel_find_requested: bool,
    pub show_devices: bool,
    pub note_menu: bool,

    pub theme: ThemeMode,
    pub minimize_to_tray: bool,
    pub sidebar_collapsed: bool,
    pub mobile_nav_overlay: bool,
    pub login: hc_account::login::Status,
    pub pc_identity: hc_runtime::PcStatus,
    pub lan: Option<(String, hc_runtime::LanState)>,
    pub cancel_login_requested: bool,
    pub checking_provider: bool,
    pub auth_modal_open: bool,
    pub settings_tab: SettingsTab,
    pub auto_launch_enabled: bool,
    pub system_notification_enabled: bool,
    pub notification_sound_enabled: bool,
    pub auto_hide_mirror_controls: bool,
    pub download_dir: PathBuf,
    system_download_dir: PathBuf,
    pub staged_files: Vec<StagedOutgoingFile>,
    pub share: crate::mishare::ShareUi,
    pub pending: Option<hc_runtime::transfer::Offer>,
    pub transfer: Option<hc_runtime::transfer::Offer>,
    pub progress: Option<hc_runtime::transfer::Progress>,
    pub target: Option<String>,
}
impl ResponsiveLayout {
    pub fn cloud_format_slots(&self, total: usize) -> usize {
        let capacity = self.format_slots();
        // The final format can take the arrow’s place when all tools fit.
        if capacity + 1 >= total {
            total
        } else {
            capacity
        }
    }
    pub fn format_slots(&self) -> usize {
        use crate::theme::{BUTTON, HEADER_ACTION_END, NOTE_TOOLBAR_DIVIDER, NOTE_TOOLBAR_START};
        let fixed = if self.notes_single_pane { 3 } else { 2 };
        let available =
            self.notes_editor_width - NOTE_TOOLBAR_START - HEADER_ACTION_END - NOTE_TOOLBAR_DIVIDER;
        ((available / BUTTON).floor() as usize).saturating_sub(fixed)
    }
}

impl AppDomainState {
    pub fn new(data: ClientProfile, download_dir: PathBuf, auto_launch_enabled: bool) -> Self {
        let p = &data.prefs;
        Self {
            assistant_open: false,
            theme: if p.dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            minimize_to_tray: p.tray,
            sidebar_collapsed: p.sidebar_collapsed,
            download_dir: p.download.clone().unwrap_or_else(|| download_dir.clone()),
            system_download_dir: download_dir,
            system_notification_enabled: p.notifications,
            notification_sound_enabled: p.sound,
            auto_hide_mirror_controls: p.mirror_auto_hide,
            data,
            auto_launch_enabled,
            discovery: Default::default(),
            page: NavPage::Interconnect,
            interconnect_carousel_index: 0,
            gallery_scope: GalleryScope::Photos,
            gallery_scope_menu_open: false,
            gallery_more_open: false,
            qr_login_modal_open: false,
            find_login: false,
            find_auth: Default::default(),
            cancel_find_requested: false,
            show_devices: false,
            note_menu: false,

            mobile_nav_overlay: false,
            login: Default::default(),
            pc_identity: Default::default(),
            lan: None,
            cancel_login_requested: false,
            checking_provider: false,
            auth_modal_open: false,
            settings_tab: SettingsTab::MyAccount,
            staged_files: vec![],
            share: Default::default(),
            pending: None,
            transfer: None,
            progress: None,
            target: None,
        }
    }
    /// Only renew a code that was actually displayed. A failed request for a
    /// replacement, a closed dialog or an expired account must not start a loop.
    pub fn renew_qr_on(&self, find: bool, next: &hc_account::login::Status) -> bool {
        use hc_account::{login::Status, oidc::Failure};
        let previous = if find { &self.find_auth } else { &self.login };
        self.qr_login_modal_open
            && self.find_login == find
            && matches!(previous, Status::Waiting { .. } | Status::Verifying)
            && matches!(next, Status::Failed(Failure::Expired))
    }

    pub fn gallery_download_dir(&self) -> &Path {
        self.data
            .prefs
            .gallery_download
            .as_deref()
            .unwrap_or(&self.system_download_dir)
    }

    pub fn update_prefs(&mut self) -> bool {
        let p = &mut self.data.prefs;
        let next = Settings {
            dark: self.theme == ThemeMode::Dark,
            tray: self.minimize_to_tray,
            sidebar_collapsed: self.sidebar_collapsed,
            download: Some(self.download_dir.clone()),
            notifications: self.system_notification_enabled,
            sound: self.notification_sound_enabled,
            mirror_auto_hide: self.auto_hide_mirror_controls,
            ..p.clone()
        };
        if next == *p {
            return false;
        }
        *p = next;
        true
    }
    fn nav_threshold(&self) -> f32 {
        if self.page == NavPage::Notes {
            920.
        } else {
            680.
        }
    }
    /// Infer a destination only when there is exactly one real device.
    pub fn drop_target(&self) -> Option<String> {
        let mut peers = self.discovery.mobile_devices();
        if let Some((id, status)) = &self.lan {
            return (*status == hc_runtime::LanState::Connected
                && peers.any(|p| p.internal_key == *id))
            .then(|| id.clone());
        }
        let first = peers.next()?;
        peers.next().is_none().then(|| first.internal_key.clone())
    }

    pub fn responsive_layout(&self, vw: f32, vh: f32) -> ResponsiveLayout {
        let vw = if vw.is_finite() && vw > 0. { vw } else { 1300. };
        let vh = if vh.is_finite() && vh > 0. { vh } else { 700. };
        let nav_collapsed = vw < self.nav_threshold() || self.sidebar_collapsed;
        self.layout_for_nav(vw, vh, nav_collapsed, if nav_collapsed { 0. } else { 200. })
    }

    pub(super) fn layout_for_nav(
        &self,
        vw: f32,
        vh: f32,
        nav_collapsed: bool,
        nav_width: f32,
    ) -> ResponsiveLayout {
        let compact_qr = vw < 520. || vh < 580.;
        let modal_width = (vw - 48.).min(760.);
        let main_width = vw - nav_width;
        let notes_single_pane = main_width < 540.;
        let notes_list_width = if notes_single_pane {
            main_width
        } else if main_width >= 720. {
            240.
        } else {
            200.
        };
        let notes_editor_width = if notes_single_pane {
            main_width
        } else {
            main_width - notes_list_width
        };
        ResponsiveLayout {
            notes_single_pane,
            notes_list_width,
            notes_editor_width,
            notes_editor_pad_x: crate::theme::NOTE_EDITOR_INSET
                .max((notes_editor_width - crate::theme::NOTE_COLUMN_MAX) / 2.),
            compact_main: main_width < 580.,
            page_inset: if main_width < 580. {
                crate::theme::LG
            } else {
                crate::theme::XL
            },
            compact_height: vh < 620.,
            qr_modal_width: if compact_qr { 300. } else { 320. },
            qr_box_px: if compact_qr { 192. } else { 220. },
            find_card_width: (main_width - 24.).clamp(240., 352.),
            mishare_orb_cols: ((main_width - 32. + 24.) / (128. + 24.))
                .floor()
                .clamp(1., 5.) as usize,

            viewport_width: vw,
            viewport_height: vh,
            nav_collapsed,
            nav_width,
            show_nav_overlay: nav_collapsed && self.mobile_nav_overlay,
            modal_width,
            modal_height: (vh - 48.).min(500.),
            modal_rail_width: if modal_width < 480. {
                116.
            } else if modal_width < 600. {
                132.
            } else {
                168.
            },
        }
    }
    pub fn toggle_sidebar_for_viewport(&mut self, vw: f32, _vh: f32) {
        if vw < self.nav_threshold() {
            self.mobile_nav_overlay = !self.mobile_nav_overlay
        } else {
            self.sidebar_collapsed = !self.sidebar_collapsed;
            self.mobile_nav_overlay = false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> AppDomainState {
        AppDomainState::new(ClientProfile::default(), PathBuf::from("downloads"), false)
    }
    #[test]
    fn qr_renewal_is_scoped_to_the_visible_challenge() {
        use hc_account::{
            login::{LoginCode, Status},
            oidc::Failure,
        };
        let mut s = state();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(300);
        s.login = Status::Waiting {
            code: LoginCode::encode("local test only").unwrap(),
            until,
        };
        let expired = s.login.at(until);
        assert!(!s.renew_qr_on(false, &expired));
        s.qr_login_modal_open = true;
        assert!(!s.renew_qr_on(false, &s.login.at(std::time::Instant::now())));
        assert!(s.renew_qr_on(false, &expired));
        for reason in [Failure::Network, Failure::Denied, Failure::SessionExpired] {
            assert!(!s.renew_qr_on(false, &Status::Failed(reason)));
        }
        s.find_auth = s.login.clone();
        assert!(!s.renew_qr_on(true, &expired));
        s.find_login = true;
        assert!(!s.renew_qr_on(false, &expired));
        assert!(s.renew_qr_on(true, &expired));
        s.find_auth = Status::Requesting;
        assert!(!s.renew_qr_on(true, &expired));
    }

    #[test]
    fn drops_ignore_prior_selection_when_multiple_real_peers_are_present() {
        use hc_core::{EvidenceSource, MobileKind, PeerCapabilityState, PeerRecord};
        let peer = |key: &str, source, mobile_kind| PeerRecord {
            internal_key: key.to_owned(),
            display_name: None,
            mobile_kind,
            state: PeerCapabilityState::ServiceDiscovered,
            source,
            interface_id: String::new(),
            last_seen_ms: 0,
            mirror_available: false,
        };
        let mut s = state();
        s.target = Some("old".into());
        s.discovery
            .peers
            .push(peer("local", EvidenceSource::LocalSimulation, Some(MobileKind::Phone)));
        s.discovery.peers.push(peer("desktop", EvidenceSource::RealNetwork, None));
        assert_eq!(s.drop_target(), None);
        s.discovery
            .peers
            .push(peer("first", EvidenceSource::RealNetwork, Some(MobileKind::Phone)));
        assert_eq!(s.drop_target().as_deref(), Some("first"));
        s.discovery
            .peers
            .push(peer("second", EvidenceSource::RealNetwork, Some(MobileKind::Tablet)));
        s.target = Some("second".into());
        assert_eq!(s.drop_target(), None);
        s.lan = Some(("first".into(), hc_runtime::LanState::Connected));
        assert_eq!(s.drop_target().as_deref(), Some("first"));
        s.lan = Some(("first".into(), hc_runtime::LanState::Offline));
        assert_eq!(s.drop_target(), None);
        s.lan = None;
        s.discovery.peers.pop();
        assert_eq!(s.drop_target().as_deref(), Some("first"));
    }

    #[test]
    fn original_dialog_and_list_breakpoints() {
        let mut s = state();
        s.sidebar_collapsed = false;
        let desktop = s.responsive_layout(1300., 700.);
        assert_eq!(
            (
                desktop.modal_width,
                desktop.modal_height,
                desktop.modal_rail_width
            ),
            (760., 500., 168.)
        );
        assert_eq!((desktop.qr_modal_width, desktop.qr_box_px), (320., 220.));
        assert_eq!(
            (desktop.mishare_orb_cols, desktop.find_card_width),
            (5, 352.)
        );
        let small = s.responsive_layout(480., 560.);
        assert_eq!(small.modal_rail_width, 116.);
        assert_eq!((small.qr_modal_width, small.qr_box_px), (300., 192.));
        assert!(small.nav_collapsed && small.notes_single_pane);
        assert!(!s.responsive_layout(680., 640.).nav_collapsed);
        s.page = NavPage::Notes;
        for (w, nav, list) in [
            (540., true, 200.),
            (720., true, 240.),
            (900., true, 240.),
            (920., false, 240.),
            (1300., false, 240.),
        ] {
            let l = s.responsive_layout(w, 700.);
            assert_eq!((l.nav_collapsed, l.notes_list_width), (nav, list));
            assert!(!l.notes_single_pane);
        }
    }
    #[test]
    fn wide_notes_keep_images_and_text_in_one_centered_column() {
        let mut s = state();
        s.page = NavPage::Notes;
        for collapsed in [false, true] {
            s.sidebar_collapsed = collapsed;
            let l = s.responsive_layout(2560. / 1.5, 932.);
            assert_eq!(l.notes_editor_width - 2. * l.notes_editor_pad_x, 988.);
        }
    }

    #[test]
    fn toolbars_fit_across_sidebar_and_single_pane_breakpoints() {
        use crate::theme::{
            BUTTON, HEADER_ACTION_END, LG, NOTE_TOOLBAR_DIVIDER, NOTE_TOOLBAR_START, XL,
        };
        let mut s = state();
        s.page = NavPage::Notes;
        for w in 480..=1440 {
            let layout = s.responsive_layout(w as f32, 560.);
            // note-picture.svg draws from x=8 to x=28 in a 36-unit viewBox.
            let picture_left = NOTE_TOOLBAR_START + (BUTTON - 28.) / 2. + 28. * 8. / 36.;
            assert!(
                (layout.notes_editor_pad_x - picture_left).abs() < 0.5,
                "width={w}"
            );
            let fixed = if layout.notes_single_pane { 3 } else { 2 };
            let used = (layout.format_slots() + fixed) as f32 * BUTTON
                + NOTE_TOOLBAR_START
                + NOTE_TOOLBAR_DIVIDER
                + HEADER_ACTION_END;
            assert!(used <= layout.notes_editor_width, "overflow at {w}");
            assert!(
                used + BUTTON > layout.notes_editor_width,
                "unused slot at {w}"
            );
            assert_eq!(layout.page_inset, if layout.compact_main { LG } else { XL });
        }
        assert_eq!(s.responsive_layout(480., 560.).format_slots(), 8);
        let compact = s.responsive_layout(480., 560.);
        assert_eq!(compact.cloud_format_slots(16), 8);
        assert_eq!(compact.cloud_format_slots(9), 9);
        assert_eq!(s.responsive_layout(1300., 700.).cloud_format_slots(16), 16);
        assert!(s.responsive_layout(1300., 700.).format_slots() >= 12);
    }

    #[test]
    fn settings_and_layout() {
        let mut s = state();
        s.theme = ThemeMode::Dark;
        s.minimize_to_tray = false;
        s.toggle_sidebar_for_viewport(500., 600.);
        assert!(s.responsive_layout(500., 600.).show_nav_overlay);
        assert!(s.update_prefs());
        assert!(!s.update_prefs());
        assert!(s.data.prefs.dark);
        assert!(!s.data.prefs.tray)
    }
    #[test]
    fn cloud_download_uses_system_default_or_its_own_saved_directory() {
        let mut app = state();
        app.download_dir = "phone-receive".into();
        assert_eq!(app.gallery_download_dir(), Path::new("downloads"));
        app.data.prefs.gallery_download = Some("my-album".into());
        app.update_prefs();
        let restored = AppDomainState::new(app.data, "new-default".into(), false);
        assert_eq!(restored.gallery_download_dir(), Path::new("my-album"));
        assert_eq!(restored.download_dir, Path::new("phone-receive"));
    }
    #[test]
    fn staged_name_checks() {
        assert!(!StagedOutgoingFile::from_metadata("CON".into(), false, Some(0)).safe_name_ok);
        assert!(
            StagedOutgoingFile::from_metadata("旅行🚄.jpg".into(), false, Some(8)).safe_name_ok
        );
    }
}
