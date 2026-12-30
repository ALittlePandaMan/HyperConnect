//! Cross-device clipboard lives exactly as long as the authenticated LAN link.
//! No persisted clipboard history, paths, or plaintext in diagnostics.
use super::{ClipboardPreference, Identity, Session, watch};
use hc_clipboard::Payload;
use mi_lan::features::clipboard::{Clipboard, ClipboardContent, ClipboardFile, ClipboardState};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::sync::broadcast;

#[derive(Clone)]
struct Access {
    user: Identity,
    peer: [u8; 32],
    preference: ClipboardPreference,
    stopped: watch::Receiver<bool>,
}

fn permitted(
    profile: Option<[u8; 16]>,
    preference: &ClipboardPreference,
    stopped: &watch::Receiver<bool>,
) -> bool {
    profile.is_some()
        && !*stopped.borrow()
        && matches!(stopped.has_changed(), Ok(false))
        && *preference.borrow() == profile
        && matches!(preference.has_changed(), Ok(false))
}

impl Access {
    fn can_exchange(&self, session: &Session) -> bool {
        self.valid(session) && Clipboard::peer_enabled(session) == Some(true)
    }

    fn valid(&self, session: &Session) -> bool {
        !session.is_closed()
            && session.account().verified_device() == Some(self.peer)
            && permitted(
                self.user.cloud_profile().map(|id| *id.as_bytes()),
                &self.preference,
                &self.stopped,
            )
    }
}

fn trace(stage: &'static str) {
    if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
        super::report(stage);
    }
}

pub(super) async fn run(
    session: &Session,
    user: Identity,
    peer: [u8; 32],
    root: PathBuf,
    sync: Option<super::ClipboardSync>,
    stopped: watch::Receiver<bool>,
) -> ! {
    let Some((mut preference, history)) = sync else {
        std::future::pending().await
    };
    let mut advertised = session.advertises_clipboard();
    loop {
        preference.borrow_and_update();
        let access = Access {
            user: user.clone(),
            peer,
            preference: preference.clone(),
            stopped: stopped.clone(),
        };
        let enabled = access.valid(session);
        if enabled != advertised {
            if Clipboard::advertise(session, enabled).await.is_err() {
                trace("clip_announce_failed");
                tokio::select! {_=preference.changed()=>{},_=tokio::time::sleep(Duration::from_secs(5))=>{}}
                continue;
            }
            advertised = enabled;
        }
        if !enabled {
            trace("clip_off");
            if preference.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
            continue;
        }
        if Clipboard::peer_enabled(session) == Some(true)
            && let Ok(bridge) = Clipboard::open_with_cache(session, &root).await
        {
            let mut status = bridge.closed();
            if access.valid(session) && *status.borrow_and_update() == ClipboardState::Running {
                tokio::select! { biased;
                    _ = preference.changed() => {},
                    _ = status.changed() => {},
                    _ = exchange(session, &access, &bridge, &history) => {},
                }
            }
            let _ = bridge.close().await;
            // A quick off/on counts as a new activation even when the profile
            // is unchanged. Re-sample the baseline without a retry timeout.
            if !matches!(access.preference.has_changed(), Ok(false)) {
                continue;
            }
        } else {
            trace(match Clipboard::peer_enabled(session) {
                Some(true) => "clip_setup_failed",
                Some(false) => "clip_peer_off",
                None => "clip_peer_missing",
            });
        }
        // Phone capability advertisements may arrive later than the LAN session.
        tokio::select! {
            _ = preference.changed() => {},
            _ = tokio::time::sleep(Duration::from_secs(5)) => {},
        }
    }
}

fn mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpeg" | "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        // Text files must travel as files, never as inline clipboard strings.
        _ => "application/octet-stream",
    }
}

fn outbound(payload: Payload) -> ClipboardContent {
    ClipboardContent {
        text: payload.text,
        html: None,
        files: payload
            .files
            .into_iter()
            .map(|path| ClipboardFile {
                mime_type: mime(&path).into(),
                path,
            })
            .collect(),
    }
}

fn inbound(content: ClipboardContent) -> Option<Payload> {
    let text = content.text.filter(|s| !s.is_empty() && !s.contains('\0'));
    let files = content
        .files
        .into_iter()
        .map(|f| f.path)
        .collect::<Vec<_>>();
    (text.is_some() || !files.is_empty()).then_some(Payload { text, files })
}

/// None denotes unavailable access. Some(0) is a positively verified empty
/// clipboard immediately after sign-in. Its very first copy must be published.
fn new_copy(last: &mut Option<u32>, now: u32) -> bool {
    if now == 0 {
        if *last != Some(0) {
            *last = None;
        }
        return false;
    }
    last.replace(now).is_some_and(|previous| previous != now)
}

async fn exchange(
    session: &Session,
    access: &Access,
    bridge: &Clipboard,
    history: &crate::clipboard_history::History,
) {
    let Some(profile) = access.user.cloud_profile().map(|id| *id.as_bytes()) else {
        return;
    };
    let mut incoming = bridge.subscribe();
    trace("clip_ready");
    let mut cursor = hc_clipboard::baseline();
    let mut ticker = tokio::time::interval(Duration::from_millis(160));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    while access.can_exchange(session) {
        tokio::select! {
            biased;
            update = incoming.recv() => {
                let content = match update {
                    Ok(v) => v,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let Some(expected)=cursor else {continue;};
                if expected != hc_clipboard::sequence() || !incoming.is_empty() { trace("clip_superseded");continue; }
                let Some(payload) = inbound(content) else {continue};
                let access = access.clone();
                let session = session.clone();
                let history=history.clone();
                if let Ok(Some(written)) = tokio::task::spawn_blocking(move || {
                    let seq=hc_clipboard::write_if_unchanged_while(expected, &payload, || access.can_exchange(&session))?;
                    if access.can_exchange(&session) {
                        history.received(profile, payload, seq);
                    }
                    Some(seq)
                }).await {
                    cursor = Some(written);
                    trace("clip_windows_written");
                } else {trace("clip_write_skipped");}
            }
            _ = ticker.tick() => {
                let observed=hc_clipboard::sequence();
                if !new_copy(&mut cursor, observed) { continue; }
                trace("clip_windows_changed");
                let history=history.clone();
                let guard = access.clone();
                let link = session.clone();
                let Ok(Some(sample)) = tokio::task::spawn_blocking(move || {
                    if !guard.can_exchange(&link) { return None; }
                    history.capture(observed,profile)
                }).await else { trace("clip_read_skipped");continue };
                if access.can_exchange(session)
                    && hc_clipboard::sequence() == observed
                    && bridge.publish(&outbound(sample.payload.clone())).await.is_err()
                {
                    trace("clip_publish_failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_activation_skips_existing_and_unavailable_contents() {
        let mut empty = Some(0);
        assert!(!new_copy(&mut empty, 0));
        assert!(new_copy(&mut empty, 1));
        let mut unknown = None;
        assert!(!new_copy(&mut unknown, 0));
        assert!(!new_copy(&mut unknown, 1));
        let mut cursor = Some(8);
        assert!(!new_copy(&mut cursor, 8));
        assert!(new_copy(&mut cursor, 9));
        assert!(!new_copy(&mut cursor, 9));
        assert!(!new_copy(&mut cursor, 0));
        assert!(!new_copy(&mut cursor, 12));
        assert!(new_copy(&mut cursor, 13));
    }

    #[test]
    fn stale_worker_cannot_write_after_reactivation_logout_or_disconnect() {
        let profile = Some([1; 16]);
        let (enabled, mut gate) = watch::channel(None);
        let (stop, stopped) = watch::channel(false);
        assert!(!permitted(None, &gate, &stopped));
        enabled.send_replace(profile);
        gate.borrow_and_update();
        assert!(permitted(profile, &gate, &stopped));
        assert!(!permitted(Some([2; 16]), &gate, &stopped));
        let old = gate.clone();
        enabled.send_replace(None);
        enabled.send_replace(profile);
        gate.borrow_and_update();
        assert!(!permitted(profile, &old, &stopped));
        assert!(permitted(profile, &gate, &stopped));
        stop.send_replace(true);
        assert!(!permitted(profile, &gate, &stopped));
    }

    #[test]
    fn text_and_files_round_trip_without_inline_html_or_local_paths_as_text() {
        let data = Payload {
            text: Some("测试🧪".into()),
            files: vec!["image.PNG".into(), "a.txt".into()],
        };
        let content = outbound(data);
        assert_eq!(content.files[0].mime_type, "image/png");
        assert_eq!(content.files[1].mime_type, "application/octet-stream");
        let received = inbound(content).unwrap();
        assert_eq!(received.text.as_deref(), Some("测试🧪"));
        assert_eq!(received.files.len(), 2);
        assert!(
            inbound(ClipboardContent {
                html: Some("<img>".into()),
                ..Default::default()
            })
            .is_none()
        );
    }
}
