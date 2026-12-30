//! Read-only RecentApps snapshot. Never emit package identifiers, raw
//! frames or decoded icons into logs and never use labels as launch keys.
use hc_mirror::desktop::{Badge, Dock, Entry};
use hc_protocol::recent_apps::{Decoder, REQUEST, Snapshot};
use mi_lan::{
    Session,
    session::{Channel, ChannelEvent},
};
use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

#[derive(PartialEq, Eq)]
pub struct RecentDock(pub Dock, pub u64);

#[derive(Default)]
pub(super) struct Selection {
    pub revision: u64,
    packages: Vec<String>,
}
impl Selection {
    pub fn package(&self, revision: u64, index: usize) -> Option<String> {
        if revision != self.revision {
            return None;
        }
        self.packages.get(index.checked_sub(1)?).cloned()
    }
}
impl std::fmt::Debug for RecentDock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecentDock")
            .field("entries", &self.0.entries.len())
            .finish()
    }
}

fn badge(bytes: &[u8]) -> Option<Badge> {
    if bytes.is_empty() || bytes.len() > 512 * 1024 {
        return None;
    }
    use image::ImageFormat::{Jpeg, Png, WebP};
    let format = match image::guess_format(bytes).ok()? {
        f @ (Png | Jpeg | WebP) => f,
        _ => return None,
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(12 * 1024 * 1024);
    reader.limits(limits);
    let source = reader.decode().ok()?;
    let edge = source.width().max(source.height()).min(192);
    if edge == 0 {
        return None;
    }
    let mut icon = if source.width() == edge && source.height() == edge {
        source.into_rgba8()
    } else {
        source
            .resize_exact(edge, edge, image::imageops::FilterType::Lanczos3)
            .into_rgba8()
    }
    .into_raw();
    // GPUI clips overflowing children to a rectangle on Windows. Mask the
    // corners once so both the atlas and WM_SETICON get the same silhouette.
    for (i, pixel) in icon.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel.swap(0, 2);
        let r = edge as f32 * 0.25;
        let dx = ((i % edge as usize) as f32 + 0.5 - 2. * r).abs() - r;
        let dy = ((i / edge as usize) as f32 + 0.5 - 2. * r).abs() - r;
        if dx > 0. && dy > 0. {
            let coverage = (r + 0.5 - dx.hypot(dy)).clamp(0., 1.);
            pixel[3] = (pixel[3] as f32 * coverage).round() as u8;
        }
    }
    Some(Badge { edge, bgra: icon })
}
fn dock(phone: String, snapshot: &Snapshot) -> (RecentDock, Selection) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut selection = Selection {
        revision: NEXT.fetch_add(1, Ordering::Relaxed),
        packages: Vec::new(),
    };
    let mut entries = vec![Entry {
        name: "妙享桌面".into(),
        enabled: true,
        icon: None,
    }];
    let mut has_bytes = false;
    let mut has_webp = false;
    let mut has_jpeg = false;
    for app in snapshot.apps.iter().take(4) {
        has_bytes |= !app.icon.is_empty();
        has_webp |= app.icon.starts_with(b"RIFF");
        has_jpeg |= app.icon.starts_with(&[0xff, 0xd8]);
        let name = app
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&app.package);
        selection.packages.push(app.package.clone());
        entries.push(Entry {
            name: name.chars().filter(|c| !c.is_control()).take(32).collect(),
            enabled: true,
            icon: badge(&app.icon),
        });
    }
    if entries.len() > 1 {
        super::cast::trace(if entries[1..].iter().all(|a| a.icon.is_some()) {
            if has_webp {
                "recent_icons_webp"
            } else if has_jpeg {
                "recent_icons_jpeg"
            } else {
                "recent_icons_png"
            }
        } else if !has_bytes {
            "recent_icons_absent"
        } else {
            "recent_icons_incomplete"
        });
    }
    (
        RecentDock(Dock { phone, entries }, selection.revision),
        selection,
    )
}

pub(super) struct Subscription {
    pub updates: mpsc::Receiver<(RecentDock, Selection)>,
    request: mpsc::Sender<()>,
}
impl Subscription {
    pub fn refresh(&self) {
        let _ = self.request.try_send(());
    }
}

// Dropping the page subscription closes both queues. A previous connection
// cannot deliver a late result to a new phone, even if their labels match.
pub(super) fn subscribe(session: Session, phone: String) -> Subscription {
    let (request, mut refresh) = mpsc::channel(1);
    let (out, updates) = mpsc::channel(1);
    tokio::spawn(async move {
        let Ok(Some(channel)) = session.recent_apps_channel().await else {
            super::cast::trace("recent_open_failed");
            return;
        };
        super::cast::trace("recent_open");
        tokio::select! {
            biased;
            _=out.closed()=>{},
            _=listen(&channel,phone,&mut refresh,&out)=>{},
        }
        let _ = channel.close().await;
        super::cast::trace("recent_closed");
    });
    Subscription { updates, request }
}

async fn listen(
    channel: &Channel,
    phone: String,
    refresh: &mut mpsc::Receiver<()>,
    out: &mpsc::Sender<(RecentDock, Selection)>,
) -> Option<()> {
    let mut rx = channel.subscribe();
    channel.send(&REQUEST).await.ok()?;
    let mut decoder = Decoder::default();
    let mut deadline = Some(Instant::now() + Duration::from_secs(6));
    let mut last = None;
    let mut empty_since = None;
    let mut retry = None;
    loop {
        let data = tokio::select! {
            _=tokio::time::sleep_until(retry.unwrap_or_else(Instant::now)),if retry.is_some()=>{
                retry=None;
                if deadline.is_none(){
                    channel.send(&REQUEST).await.ok()?;
                    deadline=Some(Instant::now()+Duration::from_secs(6));
                }
                continue
            }
            _=tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)),if deadline.is_some()=>{
                super::cast::trace("recent_timeout");
                return None
            }
            request=refresh.recv()=>{
                request?;
                if deadline.is_none(){
                    channel.send(&REQUEST).await.ok()?;
                    deadline=Some(Instant::now()+Duration::from_secs(6));
                }
                continue
            }
            event=rx.recv()=>match event.ok()?{
                ChannelEvent::Data(data)=>data,
                ChannelEvent::Closed(_)=>return None,
            }
        };
        let mut input = data.as_slice();
        while !input.is_empty() {
            let mut snapshot = match decoder.next(&mut input) {
                Ok(Some(snapshot)) => snapshot,
                Ok(None) => break,
                Err(_) => {
                    super::cast::trace("recent_invalid_frame");
                    return None;
                }
            };
            let pushed = deadline.take().is_none();
            snapshot.apps.truncate(4);
            let now = Instant::now();
            if defer_empty(&mut empty_since, snapshot.apps.is_empty(), now) {
                retry.get_or_insert(now + Duration::from_secs(5));
                continue;
            }
            retry = None;
            if last.as_ref() == Some(&snapshot.apps) {
                continue;
            }
            if pushed {
                super::cast::trace("recent_pushed");
            }
            super::cast::trace(if snapshot.apps.is_empty() {
                "recent_empty"
            } else {
                "recent_ready"
            });
            let label = phone.clone();
            let (pair, apps) =
                tokio::task::spawn_blocking(move || (dock(label, &snapshot), snapshot.apps))
                    .await
                    .ok()?;
            last = Some(apps);
            out.send(pair).await.ok()?;
        }
    }
}
// A just-connected phone can briefly report an empty task list.
fn defer_empty(since: &mut Option<Instant>, empty: bool, now: Instant) -> bool {
    if !empty {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) < Duration::from_secs(15)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transient_empty_does_not_erase_a_dock_or_extend_forever() {
        let now = Instant::now();
        let mut first = None;
        assert!(defer_empty(&mut first, true, now));
        assert!(defer_empty(&mut first, true, now + Duration::from_secs(14)));
        assert!(!defer_empty(
            &mut first,
            true,
            now + Duration::from_secs(15)
        ));
        assert!(!defer_empty(
            &mut first,
            false,
            now + Duration::from_secs(16)
        ));
        assert!(defer_empty(&mut first, true, now + Duration::from_secs(17)));
    }
    #[test]
    fn phone_icons_are_bounded_and_bgra() {
        use image::ImageFormat::{Jpeg, Png, WebP};
        let original = image::RgbImage::from_pixel(32, 32, image::Rgb([250, 5, 0]));
        for format in [Png, Jpeg, WebP] {
            let mut data = std::io::Cursor::new(Vec::new());
            original.write_to(&mut data, format).unwrap();
            let decoded = badge(data.get_ref()).unwrap();
            assert_eq!(decoded.edge, 32);
            assert_eq!(decoded.bgra.len(), 32 * 32 * 4);
            assert_eq!(decoded.bgra[3], 0);
            let middle = (16 * 32 + 16) * 4;
            assert!(
                decoded.bgra[middle] < 10
                    && decoded.bgra[middle + 2] > 230
                    && decoded.bgra[middle + 3] == 255
            );
        }
        assert!(badge(&[0xff, 0xd8, 0xff]).is_none());
        assert!(badge(&vec![0; 512 * 1024 + 1]).is_none());
    }
    #[test]
    fn readonly_dock_is_bounded_and_does_not_leak_or_authorize() {
        assert_eq!(
            REQUEST.to_vec(),
            mi_lan::protocol::messages::mirror::recent_apps_request()
        );
        let apps = (0..9)
            .map(|i| hc_protocol::recent_apps::App {
                package: format!("private.example{i}"),
                name: None,
                icon: vec![255],
            })
            .collect();
        let (dock, selection) = dock(
            "private phone".into(),
            &Snapshot {
                apps,
                extensions: Vec::new(),
            },
        );
        assert_eq!(dock.0.entries.len(), 5);
        assert_eq!(
            selection.package(dock.1, 1).as_deref(),
            Some("private.example0")
        );
        assert!(selection.package(dock.1, 5).is_none());
        assert!(selection.package(dock.1 + 1, 1).is_none());
        assert!(dock.0.entries.iter().all(|e| e.enabled && e.icon.is_none()));
        assert!(!format!("{dock:?}").contains("private"));
    }
}
