use super::*;

impl HyperConnectApp {
    pub(super) fn render_device_detail(
        &self,
        device: &DeviceCard,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let ink = icon_ink(p);
        let key = device.key;
        let label = self.phone_art.card_title(device);
        let address = device
            .location
            .clone()
            .or_else(|| device.point.map(|(lat, lon)| format!("{lat:.5}, {lon:.5}")))
            .unwrap_or_else(|| "找不到位置".into());
        let age = relative_time(device.last_fix);
        let stop = device.sound_requested || (!device.can_ring && device.can_stop);
        let enabled = if stop {
            device.can_stop
        } else {
            device.can_ring
        };
        let sound = if stop { Sound::Stop } else { Sound::Ring };
        let caption = if device.sound_requested {
            "已请求"
        } else if !enabled {
            "不支持"
        } else if stop {
            "仅支持停止"
        } else {
            "关闭"
        };
        let sound_button = action_tile(
            "device-sound",
            p,
            enabled,
            0x12cc42,
            include_bytes!("../../assets/tabler/bell.svg"),
            if stop && enabled {
                "停止声音"
            } else {
                "播放声音"
            },
            Some(caption),
        )
        .when(enabled, |tile| {
            tile.on_click(cx.listener(move |app, _, _, cx| app.confirm_sound(sound, cx)))
        });
        let route = route_url(device);
        let route_button = action_tile(
            "device-route",
            p,
            route.is_some(),
            0x347eff,
            include_bytes!("../../assets/tabler/location.svg"),
            "路线",
            route.is_none().then_some("暂无位置"),
        )
        .when_some(route, |tile, url| {
            tile.aria_label("在百度地图搜索目的地")
                .on_click(cx.listener(move |app, _, _, cx| {
                    if app.state.page == NavPage::FindDevice
                        && app.state.login.signed_in()
                        && app.state.find_auth.signed_in()
                        && app.current_device().is_some_and(|current| {
                            current.key == key && route_url(current).as_ref() == Some(&url)
                        })
                    {
                        cx.open_url(url.as_str());
                    }
                }))
        });
        div()
            .flex()
            .flex_col()
            .px(px(10.))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(32.))
                    .pl(px(10.))
                    .child(
                        div()
                            .id("device-detail-name")
                            .min_w_0()
                            .flex_1()
                            .truncate()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ink))
                            .text_size(px(20.))
                            .line_height(px(26.))
                            .aria_label(label.clone())
                            .child(label),
                    )
                    .child(if device.can_locate {
                        icon_button("device-detail-refresh", "刷新位置", p)
                            .size(px(32.))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.send_find(FindCommand::Locate(key), cx)
                            }))
                            .child(icon_gallery_refresh(ink))
                    } else {
                        disabled_icon("device-detail-refresh", "此设备不支持刷新位置", p)
                            .size(px(32.))
                            .child(icon_gallery_refresh(ink))
                    })
                    .child(
                        icon_button("device-detail-close", "返回设备列表", p)
                            .size(px(32.))
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.find_map.detail = None;
                                cx.stop_propagation();
                                cx.notify();
                            }))
                            .child(icon_detail_close(ink)),
                    ),
            )
            .child(
                div()
                    .id("device-address")
                    .px(px(10.))
                    .w_full()
                    .truncate()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .text_color(rgb(p.text_secondary))
                    .aria_label(address.clone())
                    .child(address),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(18.))
                    .gap(px(5.))
                    .px(px(10.))
                    .text_size(px(12.))
                    .text_color(rgb(p.text_secondary))
                    .children((!age.is_empty()).then_some(age))
                    .children(device.battery.filter(|v| *v <= 100).map(|level| {
                        div()
                            .bg(rgb(0x8b8d90))
                            .rounded(px(3.))
                            .px(px(4.))
                            .text_size(px(10.))
                            .line_height(px(13.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(0xffffff))
                            .child(format!("{level}%"))
                    })),
            )
            .child(
                div()
                    .mt(px(6.))
                    .flex()
                    .gap(px(8.))
                    .h(px(60.))
                    .flex_shrink_0()
                    .child(sound_button)
                    .child(route_button),
            )
    }

    fn current_device(&self) -> Option<&DeviceCard> {
        self.find_devices
            .as_ref()?
            .0
            .devices
            .get(self.find_map.detail?)
    }

    fn confirm_sound(&mut self, action: Sound, cx: &mut Context<Self>) {
        let Some(device) = self.current_device() else {
            return;
        };
        let key = device.key;
        let (title, prompt) = match action {
            Sound::Ring => ("播放声音", format!("让「{}」播放声音？", device.label)),
            Sound::Stop => ("停止声音", format!("停止「{}」的声音？", device.label)),
        };
        self.confirm(prompt, title, false, cx, move |app, cx| {
            if app.state.page != NavPage::FindDevice
                || !app.state.login.signed_in()
                || !app.state.find_auth.signed_in()
            {
                return;
            }
            let Some(device) = app.current_device().filter(|d| d.key == key) else {
                return;
            };
            let available = match action {
                Sound::Ring => device.can_ring && !device.sound_requested,
                Sound::Stop => device.can_stop,
            };
            if available {
                app.send_find(FindCommand::Sound(key, action), cx)
            } else {
                app.toast.show("设备状态已变化，请重新确认。");
                cx.notify();
            }
        });
    }
}

// Only send the destination after a click. Keep account, device labels,
// IDs and map credentials out of the browser URL.
fn route_url(device: &DeviceCard) -> Option<url::Url> {
    let mut url = if let Some((lat, lon, datum)) = baidu_marker(device) {
        let mut marker = url::Url::parse("https://api.map.baidu.com/marker").ok()?;
        marker
            .query_pairs_mut()
            .append_pair("location", &format!("{lat:.6},{lon:.6}"))
            .append_pair("coord_type", datum)
            .append_pair("title", "设备位置")
            .append_pair("content", "最后已知位置");
        marker
    } else {
        let address = device.location.as_deref()?.trim();
        if address.is_empty() {
            return None;
        }
        let mut lookup = url::Url::parse("https://api.map.baidu.com/geocoder").ok()?;
        lookup.query_pairs_mut().append_pair("address", address);
        lookup
    };
    url.query_pairs_mut()
        .append_pair("output", "html")
        .append_pair("src", "webapp.HyperConnect.RS");
    Some(url)
}

// Use the original fix. The coordinates projected for the map canvas may
// already have been transformed into another datum.
fn baidu_marker(device: &DeviceCard) -> Option<(f64, f64, &'static str)> {
    let (lat, lon) = device.point?;
    if !(-90.0..=90.).contains(&lat) || !(-180.0..=180.).contains(&lon) {
        return None;
    }
    let kind = device.coordinate_type.as_deref()?.trim();
    let datum = match kind.to_ascii_lowercase().as_str() {
        "baidu" | "bd09" | "bd-09" | "bd09ll" => "bd09ll",
        _ => match Datum::for_device(kind)? {
            Datum::Wgs84 => "wgs84",
            Datum::Gcj02 => "gcj02",
        },
    };
    Some((lat, lon, datum))
}

fn action_tile(
    id: &'static str,
    p: ThemePalette,
    enabled: bool,
    fill: u32,
    icon: &'static [u8],
    label: &'static str,
    subtitle: Option<&'static str>,
) -> gpui::Stateful<gpui::Div> {
    let tile = if enabled {
        control(id, p).hover(move |s| s.bg(rgb(p.surface_hover)))
    } else {
        div().id(id).opacity(0.52)
    };
    tile.flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .items_center()
        .gap(px(9.))
        .px(px(12.))
        .rounded(px(16.))
        .bg(rgb(if p.is_dark { 0x30343e } else { 0xffffff }))
        .shadow_sm()
        .child(
            div()
                .size(px(25.))
                .flex_shrink_0()
                .rounded(px(7.))
                .bg(rgb(fill))
                .flex()
                .items_center()
                .justify_center()
                .child(tinted_svg(icon, 16., 0xffffff)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .text_color(rgb(icon_ink(p)))
                .child(div().text_size(px(15.)).line_height(px(20.)).child(label))
                .children(subtitle.map(|s| {
                    div()
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(p.text_secondary))
                        .child(s)
                })),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: u128) -> DeviceCard {
        DeviceCard {
            key: format!("{id:032x}").parse().unwrap(),
            label: "同名设备".to_string(),
            model: None,
            online: None,
            battery: None,
            location: Some("测试地址".into()),
            point: Some((12.5, -13.75)),
            coordinate_type: Some("gps".into()),
            last_fix: None,
            audio: false,
            phone: true,
            can_locate: false,
            can_ring: false,
            can_stop: false,
            sound_requested: false,
        }
    }

    #[test]
    fn baidu_falls_back_to_an_encoded_address_without_a_known_datum() {
        let mut target = device(1);
        target.coordinate_type = Some("unknown".into());
        let address = "示例街道 2号 &output=json#东门";
        target.location = Some(address.to_owned());
        let url = route_url(&target).unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("api.map.baidu.com"));
        assert_eq!(url.path(), "/geocoder");
        assert_eq!(url.fragment(), None);
        assert_eq!(
            url.query_pairs().into_owned().collect::<Vec<_>>(),
            [
                ("address".into(), address.into()),
                ("output".into(), "html".into()),
                ("src".into(), "webapp.HyperConnect.RS".into())
            ]
        );
        target.point = None;
        assert_eq!(route_url(&target), Some(url));
    }

    #[test]
    fn baidu_marker_prefers_coordinates_and_preserves_the_source_datum() {
        let mut target = device(1);
        for (kind, expected) in [
            ("gps", "wgs84"),
            ("autonavi", "gcj02"),
            ("baidu", "bd09ll"),
            ("BD-09", "bd09ll"),
        ] {
            target.coordinate_type = Some(kind.into());
            let url = route_url(&target).unwrap();
            assert_eq!(url.scheme(), "https");
            assert_eq!(url.host_str(), Some("api.map.baidu.com"));
            assert_eq!(url.path(), "/marker");
            let args = url
                .query_pairs()
                .into_owned()
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(args["location"], "12.500000,-13.750000");
            assert_eq!(args["coord_type"], expected);
            assert_eq!(args["title"], "设备位置");
            assert_eq!(args["content"], "最后已知位置");
            assert_eq!(args["output"], "html");
            assert_eq!(args["src"], "webapp.HyperConnect.RS");
            assert_eq!(args.len(), 6);
        }
    }

    #[test]
    fn baidu_needs_a_known_fix_or_an_address() {
        let mut target = device(1);
        target.location = None;
        target.coordinate_type = None;
        assert!(route_url(&target).is_none());
        target.location = Some("  ".into());
        target.coordinate_type = Some("gps".into());
        for point in [None, Some((f64::NAN, 10.)), Some((0., 181.))] {
            target.point = point;
            assert!(route_url(&target).is_none());
        }
    }

    #[test]
    fn detail_tracks_the_device_and_never_reuses_a_stale_row() {
        let page = |keys: &[u128]| FindView {
            devices: keys.iter().copied().map(device).collect(),
            status: None,
        };
        let old = page(&[1, 2]);
        let new = page(&[2, 1]);
        let mut panel = MapState::default();
        panel.open_device(1, true);
        panel.reconcile(Some(&old), &new);
        assert_eq!((panel.detail, panel.selected), (Some(0), Some(0)));
        panel.open_device(1, false);
        assert_eq!((panel.detail, panel.selected), (Some(1), Some(0)));
        panel.reconcile(Some(&new), &page(&[3, 4]));
        assert_eq!((panel.detail, panel.selected), (None, None));
    }
}
