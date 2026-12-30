use super::*;

impl HyperConnectApp {
    pub(super) fn exercise_ui(&mut self, stage: u8, w: &mut Window, cx: &mut Context<Self>) {
        if matches!(stage, 9 | 10 | 16 | 17 | 18) {
            self.keyboard.check_modal_navigation(w, cx);
        }
        match stage {
            0 => {
                self.state.page = NavPage::Notes;
                assert!(!self.state.login.signed_in());
                self.check_cloud_draft(w, cx);
            }
            6 => self.state.page = NavPage::MiShare,
            7 => self.state.page = NavPage::Gallery,
            8 => {
                self.state.page = NavPage::FindDevice;
                self.open_account_dialog(SettingsTab::MyAccount, false, cx);
                assert!(!self.state.login.pending() && !self.state.login.signed_in());
                println!("account_panel_opened=true qr_displayed=false signed_in=false");
            }
            9 => self.open_account_dialog(SettingsTab::CloudService, false, cx),
            10 => {
                self.state.auth_modal_open = false;
                self.state.page = NavPage::Interconnect;
            }
            11 => {
                self.state.interconnect_carousel_index = 2;
                self.set_theme(ThemeMode::Dark, cx);
            }
            12 => {
                self.state.page = NavPage::Gallery;
                self.state.gallery_scope_menu_open = true;
            }
            13 => self.state.page = NavPage::FindDevice,
            14 => self.state.page = NavPage::Notes,
            15 => {
                self.state.page = NavPage::Interconnect;
                self.open_devices();
            }
            16 => {
                self.close_devices();
                self.state.login =
                    hc_account::login::Status::Failed(hc_account::oidc::Failure::Expired);
                self.state.qr_login_modal_open = true;
            }
            17 => {
                self.cancel_pending_login(cx);
                self.open_account_dialog(SettingsTab::General, false, cx);
            }
            19..=28 => self.exercise_device_views(stage, cx),
            29..=31 => {
                self.close_devices();
                self.set_theme(
                    if stage == 31 {
                        ThemeMode::Dark
                    } else {
                        ThemeMode::Light
                    },
                    cx,
                );
                self.open_account_dialog(
                    if stage == 30 {
                        SettingsTab::General
                    } else {
                        SettingsTab::Interconnect
                    },
                    false,
                    cx,
                );
                println!("device_layout_stage={stage}");
            }
            1..=5 => {}
            _ => {
                assert!(!self.state.qr_login_modal_open);
                println!("layout_check all_pages=true themes=2 login_expiry=true");
            }
        }
        cx.notify()
    }
}
