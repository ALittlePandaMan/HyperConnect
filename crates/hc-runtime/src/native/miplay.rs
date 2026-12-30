//! One in-process receiver per verified LAN session. Discovery and playback
//! never outlive the verified peer that supplied the route.
use super::{
    AppEvent, Feed, Update, backoff,
    cast::{audio::Route, trace},
};
use hc_audio_receiver::{
    Endpoint,
    service::{self, Event},
};
use std::{
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until},
};

// Wait for the previous receiver to withdraw its advertisement before
// binding the new adapter. Never allow two routes during a reconnect.
static RECEIVER: Mutex<()> = Mutex::const_new(());

pub(super) async fn wait_for_shutdown() {
    // Drop joins listeners and withdraws DNS-SD on a blocking worker.
    drop(RECEIVER.lock().await);
}

fn identity(root: &Path) -> io::Result<String> {
    let path = root.join("miplay-receiver-id");
    if !path.try_exists()? {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        write!(file, "{}", uuid::Uuid::new_v4().simple())?;
        file.flush()?;
        if let Err(e) = file.persist_noclobber(&path)
            && e.error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e.error);
        }
    }
    let id = std::fs::read_to_string(path)?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(id)
}

fn endpoint(
    local: Ipv4Addr,
    phone: Ipv4Addr,
    identity: &str,
    computer_name: String,
) -> io::Result<Endpoint> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use hc_discovery::{InterfaceKind, enumerate_active_interfaces};
    use sha2::{Digest, Sha256};
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetIfEntry2, MIB_IF_ROW2};

    let (kind, index) = super::bound_adapter(local, &enumerate_active_interfaces()?)
        .ok_or(io::ErrorKind::AddrNotAvailable)?;
    let mut row = MIB_IF_ROW2 {
        InterfaceIndex: index,
        ..Default::default()
    };
    // SAFETY: bound_adapter returned a nonzero interface index. GetIfEntry2
    // writes to the caller's row synchronously.
    if unsafe { GetIfEntry2(&mut row) } != 0
        || row.PhysicalAddressLength != 6
        || row.InterfaceAndOperStatusFlags._bitfield & 1 == 0
        || !matches!(kind, InterfaceKind::Wifi | InterfaceKind::Ethernet)
    {
        return Err(io::ErrorKind::AddrNotAvailable.into());
    }
    trace(if kind == InterfaceKind::Wifi {
        "miplay_wifi"
    } else {
        "miplay_lan"
    });
    let short = URL_SAFE_NO_PAD.encode(Sha256::digest(identity.as_bytes()));
    Ok(Endpoint {
        local,
        phone,
        computer_name,
        instance: identity[..10].to_owned(),
        id_hash: short.as_bytes()[..3].try_into().unwrap(),
        interface_mac: row.PhysicalAddress[..6].try_into().unwrap(),
    })
}

fn status(event: Event) -> Option<&'static str> {
    Some(match event {
        Event::Listening => "miplay_listening",
        Event::AlternatePort => "miplay_alternate_port",
        Event::Connected => "miplay_connected",
        Event::Verified => "miplay_secure",
        Event::Command(30) => "miplay_info_sent",
        Event::Command(20) => "miplay_callback",
        Event::Command(0) => "miplay_opened",
        Event::Command(12) => "miplay_volume",
        Event::Command(14) => "miplay_volume_query",
        Event::ProjectionSent => "miplay_cast_sent",
        Event::ProjectionReleased => "miplay_cast_stop_sent",
        Event::Media => "miplay_stream",
        Event::Submitted => "miplay_pcm_sent",
        Event::Signal => "miplay_audible",
        Event::StreamEnded => "miplay_stopped",
        Event::MediaFailed => "miplay_media_failed",
        Event::SetupFailed(_) => "miplay_setup_failed",
        Event::CommandFailed(_) | Event::Failure(_) => "miplay_control_failed",
        _ => return None,
    })
}

/// Dropping this session withdraws the receiver. Refreshes are coalesced and
/// cannot keep a previous phone's authorization alive.
pub(super) struct Receiver {
    _stop: oneshot::Sender<()>,
    refresh: watch::Sender<()>,
}

impl Receiver {
    pub(super) fn refresh(&self) {
        self.refresh.send_replace(());
    }
}

struct ProjectionRequest {
    first: bool,
    next: Instant,
    deadline: Instant,
}
impl ProjectionRequest {
    fn new(now: Instant) -> Self {
        // A declared WFD track can stay silent. Wait for actual decoded
        // samples, then allow the phone's reverse control channel to open.
        let next = now + Duration::from_secs(3);
        Self {
            first: true,
            next,
            deadline: next + Duration::from_secs(12),
        }
    }
}

pub(super) fn start(
    root: PathBuf,
    local: Ipv4Addr,
    peer: Ipv4Addr,
    route: Route,
    events: Feed,
) -> Receiver {
    let (guard, mut stop) = oneshot::channel();
    let (refresh, mut wake) = watch::channel(());
    tokio::spawn(async move {
        let _exclusive = tokio::select! { biased;
            _ = &mut stop => return,
            lock = RECEIVER.lock() => lock,
        };
        let Ok(Ok(id)) = tokio::task::spawn_blocking(move || identity(&root)).await else {
            trace("miplay_config_error");
            return;
        };
        let name = crate::computer_name();
        let mut attempts = 0u8;
        let mut warned = false;
        loop {
            if stop.try_recv() != Err(oneshot::error::TryRecvError::Empty) {
                return;
            }
            // Telemetry may be dropped, but ownership changes and a required
            // port rebind must survive a burst of per-frame notifications.
            let (tx, mut stages) = mpsc::channel(32);
            let (playing, mut playback) = watch::channel(Event::StreamEnded);
            let (rebind, mut retry) = watch::channel(false);
            let device_id = id.clone();
            let computer = name.clone();
            let started = tokio::task::spawn_blocking(move || {
                let ep = endpoint(local, peer, &device_id, computer)?;
                service::start(ep, move |event| match event {
                    Event::Rebind => {
                        rebind.send_replace(true);
                    }
                    Event::Signal | Event::StreamEnded | Event::MediaFailed => {
                        playing.send_replace(event);
                    }
                    _ => {
                        if let Some(stage) = status(event) {
                            let _ = tx.try_send(stage);
                        }
                    }
                })
            })
            .await;
            match started {
                Ok(Ok(receiver)) => {
                    let mut seen = std::collections::HashSet::new();
                    let mut screens = route.projections();
                    let mut projecting = false;
                    let mut pending = None;
                    let mut stopping = false;
                    loop {
                        let visible = *screens.borrow_and_update() > 0;
                        if visible != projecting {
                            projecting = visible;
                            if visible {
                                pending = Some(ProjectionRequest::new(Instant::now()));
                            } else {
                                pending = None;
                                if receiver.release_projection() {
                                    trace("miplay_cast_released");
                                }
                            }
                        }
                        let next = pending.as_ref().map(|p| p.next);
                        tokio::select! {
                            biased;
                            _ = &mut stop => {
                                stopping = true;
                                break;
                            }
                            _ = retry.changed() => break,
                            changed = wake.changed() => {
                                if changed.is_err() {
                                    stopping = true;
                                    break;
                                }
                                receiver.refresh_discovery();
                                trace("miplay_refresh");
                            }
                            _ = screens.changed() => continue,
                            changed = playback.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                                let stage = *playback.borrow_and_update();
                                route.miplay(matches!(stage, Event::Signal));
                                if let Some(event) = status(stage) {
                                    trace(event);
                                }
                                match stage {
                                    Event::Signal => {
                                        attempts = 0;
                                        warned = false;
                                        pending = None;
                                    }
                                    Event::MediaFailed if !warned => {
                                        warned = true;
                                        let _ = events.try_send(Update::Ui(AppEvent::Unavailable(
                                            "妙播音频连接中断，请在手机上重新选择此电脑。",
                                        )));
                                    }
                                    _ => {}
                                }
                            }
                            _ = sleep_until(next.unwrap_or_else(Instant::now)), if next.is_some() => {
                                let Some(mut request) = pending.take() else { continue };
                                if *screens.borrow() == 0 || route.has_wfd_audio() {
                                    continue;
                                }
                                if request.first {
                                    receiver.refresh_discovery();
                                    request.first = false;
                                }
                                if Instant::now() >= request.deadline {
                                    trace("miplay_cast_audio_unavailable");
                                } else if let Some(requested) = receiver.request_projection() {
                                    trace(if requested { "miplay_cast_requested" } else { "miplay_cast_preserved" });
                                } else {
                                    request.next = Instant::now() + Duration::from_millis(350);
                                    pending = Some(request);
                                }
                            }
                            stage = stages.recv() => {
                                let Some(stage) = stage else { break };
                                if stage == "miplay_opened" {
                                    seen.clear();
                                }
                                if matches!(stage, "miplay_volume" | "miplay_cast_sent" | "miplay_cast_stop_sent") || seen.insert(stage) {
                                    trace(stage);
                                }
                            }
                        }
                    }
                    route.miplay(false);
                    receiver.release_projection();
                    let _ = tokio::task::spawn_blocking(move || drop(receiver)).await;
                    if stopping {
                        return;
                    }
                    if *retry.borrow() {
                        continue;
                    }
                }
                Ok(Err(e)) if e.kind() == io::ErrorKind::AddrNotAvailable => {
                    trace("miplay_no_adapter")
                }
                Ok(Err(_)) => trace("miplay_start_failed"),
                Err(_) => trace("miplay_start_failed"),
            }
            tokio::select! {
                _ = &mut stop => return,
                _ = sleep(backoff(attempts)) => {}
            }
            attempts = attempts.saturating_add(1);
        }
    });
    Receiver {
        _stop: guard,
        refresh,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_receiver_id_across_restarts_and_adapter_changes() {
        let dir = tempfile::tempdir().unwrap();
        let id = identity(dir.path()).unwrap();
        assert_eq!(id, identity(dir.path()).unwrap());
        assert_eq!(id.len(), 32);
        assert_ne!(id, identity(tempfile::tempdir().unwrap().path()).unwrap());
    }

    #[test]
    fn only_publishes_known_diagnostic_names() {
        assert_eq!(status(Event::Command(0xffff)), None);
        assert_eq!(status(Event::Command(12)), Some("miplay_volume"));
        assert_eq!(status(Event::Signal), Some("miplay_audible"));
        assert_eq!(status(Event::MediaFailed), Some("miplay_media_failed"));
    }
}
