//! One viewer per authenticated phone. A selection is resolved on the session worker.
//! Only control messages travel on CAST. RTSP is pinned to the same channel's two IPs.
pub(super) mod audio;
mod rtsp;
mod ts;
mod wfd;

use hc_mirror::{Frame, LatestFrame};
use hc_protocol::cast::{self, ScreenUpdate};
use mi_lan::{
    Session,
    protocol::messages::mirror::{self, FrameDecoder, ScreenCommand},
    session::{Channel, ChannelEvent},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, mpsc, oneshot},
    time::timeout,
};

pub(super) fn trace(stage: &'static str) {
    if std::env::var("HC_RS_LAN_CHECK").as_deref() == Ok("1") {
        super::report(stage);
    }
}
pub struct Viewer {
    status: tokio::sync::watch::Receiver<DisplayStatus>,
    keys: mpsc::Sender<Navigation>,
    slot: Arc<LatestFrame>,
    end: oneshot::Receiver<&'static str>,
    pointer: mpsc::Sender<Pointer>,
    release: Option<(mpsc::OwnedPermit<Pointer>, bool)>,
}
#[derive(Clone, Copy)]
struct Pointer {
    position: (f32, f32),
    action: u32,
    state: u32,
}
impl Pointer {
    fn encode(self, screen: Screen, canvas: (u32, u32)) -> Vec<u8> {
        let axis = |p: f32, n: u32| ((p * n as f32).round() as u32).min(n.saturating_sub(1)) as i32;
        mirror::mouse_input(
            screen.session,
            screen.id,
            self.action,
            self.state,
            axis(self.position.0, canvas.0),
            axis(self.position.1, canvas.1),
            i32::from(self.action >= 6),
        )
    }
}
#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub struct DisplayStatus {
    pub locked: bool,
    pub extent: (u32, u32),
    pub real: (u32, u32),
    pub landscape: Option<bool>,
    pub epoch: u64,
}
pub use hc_protocol::cast::Navigation;
impl DisplayStatus {
    fn apply(&mut self, update: &ScreenUpdate) {
        for (dim, entry) in [
            (&mut self.extent.0, update.width),
            (&mut self.extent.1, update.height),
            (&mut self.real.0, update.real_width),
            (&mut self.real.1, update.real_height),
        ] {
            if let Some(n) = entry.filter(|x| *x > 0) {
                *dim = n;
            }
        }
        self.landscape = update.landscape.or(self.landscape);
    }
}
pub struct Request {
    pub(super) phone_request: Option<Instant>,
    status: tokio::sync::watch::Sender<DisplayStatus>,
    keys: mpsc::Receiver<Navigation>,
    pub(super) revision: u64,
    pub(super) index: usize,
    slot: Arc<LatestFrame>,
    end: oneshot::Sender<&'static str>,
    pointer: mpsc::Receiver<Pointer>,
}
impl Request {
    pub(super) fn fail(self, msg: &'static str) {
        let _ = self.end.send(msg);
    }
}
impl Viewer {
    pub fn status(&self) -> DisplayStatus {
        *self.status.borrow()
    }
    pub fn navigate(&self, key: Navigation) {
        if !self.status().locked && self.release.is_none() {
            let _ = self.keys.try_send(key);
        }
    }
    // Reserve an UP before sending DOWN, so even a saturated queue of moves
    // cannot strand a finger on the phone. The UI never waits on the socket.
    pub fn press(&mut self, position: (f32, f32), right: bool) -> bool {
        if self.status().locked || self.release.is_some() {
            return false;
        }
        let Ok(up) = self.pointer.clone().try_reserve_owned() else {
            return false;
        };
        if self
            .pointer
            .try_send(Pointer {
                position,
                action: if right { 2 } else { 0 },
                state: if right { 512 } else { 1 },
            })
            .is_err()
        {
            return false;
        }
        self.release = Some((up, right));
        true
    }
    pub fn motion(&self, position: (f32, f32)) {
        if let Some((_, right)) = self.release.as_ref()
            && self.pointer.capacity() > 2
        {
            let _ = self.pointer.try_send(Pointer {
                position,
                action: 5,
                state: if *right { 512 } else { 1 },
            });
        }
    }
    pub fn lift(&mut self, position: (f32, f32)) {
        if let Some((permit, right)) = self.release.take() {
            permit.send(Pointer {
                position,
                action: if right { 3 } else { 1 },
                state: 0,
            });
        }
    }
    pub fn wheel(&self, position: (f32, f32), up: bool) {
        if self.release.is_none() {
            let _ = self.pointer.try_send(Pointer {
                position,
                action: if up { 6 } else { 7 },
                state: 0,
            });
        }
    }
    pub fn take(&self) -> Option<Frame> {
        self.slot.take()
    }
    pub fn finished(&mut self) -> Option<&'static str> {
        match self.end.try_recv() {
            Ok(msg) => Some(msg),
            Err(oneshot::error::TryRecvError::Empty) => None,
            Err(_) => Some("手机连接已断开。"),
        }
    }
}
impl Drop for Viewer {
    fn drop(&mut self) {
        self.end.close();
        self.slot.reset(false);
    }
}
pub const PHONE_REQUEST_TTL: Duration = Duration::from_secs(5);

pub fn phone_display(received: Instant) -> (Viewer, Request) {
    let (viewer, mut request) = display(0, 0);
    request.phone_request = Some(received);
    (viewer, request)
}

pub fn display(revision: u64, index: usize) -> (Viewer, Request) {
    let (tx, end) = oneshot::channel();
    let (input, pointer) = mpsc::channel(24);
    let slot = Arc::new(LatestFrame::default());
    let (status, updates) = tokio::sync::watch::channel(DisplayStatus::default());
    let (keys, events) = mpsc::channel(8);
    (
        Viewer {
            status: updates,
            keys,
            end,
            pointer: input,
            release: None,
            slot: slot.clone(),
        },
        Request {
            phone_request: None,
            status,
            keys: events,
            end: tx,
            pointer,
            slot,
            index,
            revision,
        },
    )
}

#[derive(Clone, Copy)]
struct Screen {
    session: u64,
    id: u32,
}
impl Screen {
    fn close(self) -> Vec<u8> {
        let Self {
            session: session_id,
            id: screen_id,
        } = self;
        if screen_id == 0 {
            ScreenCommand::Close {
                session_id,
                screen_id,
            }
        } else {
            ScreenCommand::Destroy {
                session_id,
                screen_id,
            }
        }
        .encode()
    }
    fn matches(self, update: &ScreenUpdate) -> bool {
        self.id == update.screen.unwrap_or(0)
            && update
                .session
                .is_none_or(|v| v == 0 || self.session == 0 || self.session == v)
    }
}

fn requested(package: Option<&str>, update: &ScreenUpdate) -> bool {
    let id = update.screen.unwrap_or(0);
    match package {
        None => id == 0,
        Some(s) => id != 0 && update.package.as_deref() == Some(s),
    }
}
const CLOSED: &str = "设备已结束投屏。";
const CONTROL: &str = "投屏控制通道已断开。";
const SCREEN_TIMEOUT: &str = "未收到投屏信息，请检查手机或平板上的妙享桌面和授权。";
async fn control(
    session: &Session,
    channel: &mut Channel,
    package: Option<&str>,
    slot: Arc<LatestFrame>,
    active: &mut Option<Screen>,
    inputs: (
        &mut mpsc::Receiver<Pointer>,
        &mut mpsc::Receiver<Navigation>,
    ),
    status: &tokio::sync::watch::Sender<DisplayStatus>,
    route: audio::Route,
) -> &'static str {
    let (pointer, keys) = inputs;
    let mut rx = channel.subscribe();
    let command = match package {
        Some(p) => match cast::application(p) {
            Ok(cmd) => cmd,
            Err(_) => return "应用标识无效，请刷新后重试。",
        },
        None => cast::desktop(),
    };
    let sent = matches!(
        timeout(Duration::from_secs(2), channel.send(&command)).await,
        Ok(Ok(()))
    );
    trace(if !sent {
        "cast_request_send_failed"
    } else if package.is_some() {
        "cast_request_app"
    } else {
        "cast_request_screen"
    });
    let mut decoder = FrameDecoder::default();
    let deadline = tokio::time::sleep(if sent {
        Duration::from_secs(6)
    } else {
        Duration::ZERO
    });
    tokio::pin!(deadline);
    let mut media = tokio::task::JoinSet::new();
    let mut canvas = (0, 0);
    let mut sent_input = false;
    let mut state = DisplayStatus::default();
    let mut locks = 0u32;
    let mut gate = audio::Gate::default();
    let mut muted = false;
    let mut first_frame = Arc::new(Notify::new());
    let mut focus_known = false;
    let mut retried = false;
    let mut decoded = false;
    let mut projection = None;
    let mut refresh = Arc::new(Notify::new());
    loop {
        if decoded && active.is_some() && !state.locked && !muted {
            projection.get_or_insert_with(|| route.project());
        } else {
            projection = None;
        }
        let data = tokio::select! {
            reconnect = async {
                tokio::select! {
                    _=session.cast_replaced(channel)=>false,
                    _=&mut deadline,if active.is_none()&&!state.locked=>true,
                }
            } => {
                if reconnect {
                    if retried || !session.retire_cast(channel).await {
                        trace("cast_screen_timeout");
                        return SCREEN_TIMEOUT;
                    }
                    retried = true;
                    trace("cast_retry");
                }
                let Ok(Ok(next)) = timeout(Duration::from_secs(12), session.open_cast()).await else {
                    return CONTROL;
                };
                rx = next.subscribe();
                decoder = FrameDecoder::default();
                if !reconnect {
                    session.retire_cast(channel).await;
                    trace("cast_rebound");
                }
                let _ = channel.close().await;
                *channel = next;
                if active.is_none() && !state.locked {
                    if !matches!(timeout(Duration::from_secs(2), channel.send(&command)).await, Ok(Ok(()))) {
                        trace("cast_request_send_failed");
                        return CONTROL;
                    }
                    trace(if package.is_some() { "cast_request_app" } else { "cast_request_screen" });
                    deadline.as_mut().reset(tokio::time::Instant::now()+Duration::from_secs(12));
                }
                continue;
            }
            _=first_frame.notified(),if active.is_some() && !decoded=>{
                decoded = true;
                // Some phones do not have a media focus owner until WFD is playing.
                // Re-query at most once; never change volume or force an unmute.
                if !focus_known && !state.locked && let Some(screen) = *active {
                    let query = mirror::audio_focus_sync(screen.session, screen.id);
                    if matches!(timeout(Duration::from_millis(400), channel.send(&query)).await, Ok(Ok(_))) {
                        trace("cast_audio_focus_resync");
                    }
                }
                continue;
            }
            key=keys.recv()=>{
                let Some(key)=key else{return CLOSED};
                if !state.locked && let Some(screen)=*active{
                    for down in [true,false] {
                        if channel.send(&key.encode(screen.id,down)).await.is_err(){return CONTROL;}
                    }
                    trace("cast_navigation_sent");
                }
                continue;
            }
            input=pointer.recv()=>{
                let Some(input)=input else {return CLOSED};
                if !state.locked && let Some(screen)=*active && canvas.0>0 && canvas.1>0{
                    if channel.send(&input.encode(screen,canvas)).await.is_err(){return CONTROL}
                    if !sent_input{trace("cast_input_sent");sent_input=true;}
                }
                continue
            }
            event=rx.recv()=>match event {
                Ok(ChannelEvent::Data(d))=>d,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{
                    decoder = FrameDecoder::default();
                    continue;
                }
                _=>{
                    if retried {return CONTROL;}
                    // Phones can close the old link just before announcing its
                    // replacement. Keep the current lock gate and screen state.
                    if !session.retire_cast(channel).await {return CONTROL;}
                    let Ok(Ok(next)) = timeout(Duration::from_secs(12),session.open_cast()).await else{
                        return CONTROL;
                    };
                    rx=next.subscribe();
                    *channel=next;
                    decoder=FrameDecoder::default();
                    retried=true;
                    trace("cast_rebound");
                    if active.is_none() && !state.locked {
                        if !matches!(timeout(Duration::from_secs(2),channel.send(&command)).await,Ok(Ok(()))) {return CONTROL;}
                        deadline.as_mut().reset(tokio::time::Instant::now()+Duration::from_secs(12));
                    }
                    continue;
                }
            },
            result=media.join_next(),if !media.is_empty()=>{
                if state.locked {
                    *active=None;
                    slot.reset(false);
                    continue;
                }
                return result.and_then(Result::ok).unwrap_or("视频接收已中断。");
            },
        };
        let Ok(frames) = decoder.feed(&data) else {
            return CONTROL;
        };
        for frame in frames {
            if frame.message_type == mirror::TYPE_AUDIO_FOCUS {
                if let Some(screen) = *active
                    && let Some(on) = audio::focus(screen, &frame.payload)
                {
                    if !focus_known {
                        trace("cast_audio_focus_received");
                        focus_known = true;
                    }
                    if muted != on {
                        trace(if on {
                            "cast_audio_muted"
                        } else {
                            "cast_audio_resumed"
                        });
                    }
                    muted = on;
                    gate.pause(state.locked || muted);
                }
                continue;
            }
            if frame.message_type == cast::VALUE_CHANGED {
                if let Some((kind, on)) = cast::lock_change(&frame.payload) {
                    trace(match (kind, on) {
                        (2, true) => "cast_lock2_on",
                        (2, false) => "cast_lock2_off",
                        (_, true) => "cast_lock6_on",
                        (_, false) => "cast_lock6_off",
                    });
                    if on {
                        locks |= 1 << kind;
                    } else {
                        locks &= !(1 << kind);
                    }
                    if state.locked != (locks != 0) {
                        state.locked = locks != 0;
                        gate.pause(state.locked || muted);
                        state.epoch = state.epoch.wrapping_add(1);
                        slot.take();
                        while pointer.try_recv().is_ok() {}
                        while keys.try_recv().is_ok() {}
                        status.send_replace(state);
                        trace(if state.locked {
                            "cast_locked"
                        } else {
                            "cast_unlocked"
                        });
                        if !state.locked && active.is_some() {
                            refresh.notify_one();
                        } else if !state.locked {
                            retried = false;
                            deadline
                                .as_mut()
                                .reset(tokio::time::Instant::now() + Duration::from_secs(6));
                            if !matches!(
                                timeout(Duration::from_secs(2), channel.send(&command)).await,
                                Ok(Ok(()))
                            ) {
                                return CONTROL;
                            }
                        }
                    }
                }
                continue;
            }
            if frame.message_type != mirror::TYPE_SCREEN {
                continue;
            }
            let Ok(update) =
                ScreenUpdate::parse(&mirror::frame(frame.message_type, &frame.payload))
            else {
                trace("cast_invalid_screen");
                continue;
            };
            if update.flags.unwrap_or_default() != 0 {
                continue;
            }
            let kind = update.configuration.unwrap_or_default();
            if let Some(screen) = active.as_mut() {
                if !screen.matches(&update) {
                    if !(kind == 0
                        && requested(package, &update)
                        && screen.id == update.screen.unwrap_or_default()
                        && update.port.is_some_and(|port| port >= 1024))
                    {
                        continue;
                    }
                    // The phone recreated this exact view with a new session.
                    // Invalidate the previous decoder before accepting a new port.
                    media.shutdown().await;
                    *active = None;
                    slot.reset(false);
                }
            }
            if let Some(screen) = active.as_mut() {
                let previous = state;
                state.apply(&update);
                if state != previous {
                    status.send_replace(state);
                    canvas = state.extent;
                    trace("cast_size_change");
                }
                if let Some(session) = update.session.filter(|s| *s > 0) {
                    screen.session = session;
                }
                match kind {
                    1 => {
                        if channel
                            .send(&mirror::screen_ack(screen.session, screen.id))
                            .await
                            .is_err()
                        {
                            return CONTROL;
                        }
                    }
                    3 => {
                        *active = None;
                        if state.locked {
                            media.shutdown().await;
                            slot.reset(false);
                            continue;
                        }
                        return CLOSED;
                    }
                    _ => {}
                }
            } else {
                if kind == 7 && (update.package.is_none() || update.package.as_deref() == package) {
                    return "设备投屏窗口已达上限。";
                }
                if !requested(package, &update) {
                    trace("cast_other_screen");
                    continue;
                }
                if kind == 3 {
                    if state.locked {
                        continue;
                    }
                    return CLOSED;
                }
                if kind != 0 {
                    continue;
                }
                let Some(port) = update.port.filter(|p| *p >= 1024) else {
                    trace("cast_no_port");
                    continue;
                };
                *active = Some(Screen {
                    session: update.session.unwrap_or_default(),
                    id: update.screen.unwrap_or_default(),
                });
                state.apply(&update);
                status.send_replace(state);
                canvas = state.extent;
                trace(match canvas {
                    (w, h) if w < h => "cast_portrait",
                    (w, h) if w > 0 && (w * 3).abs_diff(h * 4) <= 12 => "cast_four_three",
                    (w, h) if w > 0 && (w * 9).abs_diff(h * 16) <= 36 => "cast_sixteen_nine",
                    (w, h) if w > 0 && (w * 2).abs_diff(h * 3) <= 12 => "cast_three_two",
                    _ => "cast_other_aspect",
                });
                if canvas.0 == 0 || canvas.1 == 0 {
                    trace("cast_canvas_missing");
                }
                trace("cast_screen_ready");
                let screen = active.unwrap();
                gate = audio::Gate::default();
                gate.pause(state.locked || muted);
                first_frame = Arc::new(Notify::new());
                refresh = Arc::new(Notify::new());
                focus_known = false;
                decoded = false;
                retried = false;
                media.spawn(wfd::receive(
                    channel.local_ip(),
                    channel.peer_ip(),
                    port,
                    slot.clone(),
                    audio::Track::new(screen.id, route.clone(), gate.clone()),
                    first_frame.clone(),
                    refresh.clone(),
                ));
                // Query the phone's state; never force an unmute or change its volume.
                let _ = timeout(
                    Duration::from_millis(400),
                    channel.send(&mirror::audio_focus_sync(screen.session, screen.id)),
                )
                .await;
            }
        }
    }
}

pub(super) async fn run(
    session: Session,
    mut request: Request,
    package: Option<String>,
    phone: Option<Channel>,
    route: audio::Route,
) {
    if request.end.is_closed() {
        return;
    }
    trace("cast_open");
    let open = async {
        match phone {
            Some(lease) => Ok(lease),
            None => session.open_cast().await,
        }
    };
    let mut channel = tokio::select! {
        _=request.end.closed()=>return,
        channel=timeout(Duration::from_secs(18),open)=>match channel {
            Ok(Ok(c))=>c,
            _=>{trace("cast_open_failed");request.fail("无法连接妙享桌面，请检查设备互联设置。");return}
        },
    };
    let mut active = None;
    // Closing a window must interrupt even a blocked control write. Dropping
    // the control future also stops its audio and video receivers together.
    let reason = tokio::select! {
        biased;
        _=request.end.closed()=>CLOSED,
        msg=control(&session,&mut channel,package.as_deref(),request.slot.clone(),&mut active,
            (&mut request.pointer,&mut request.keys),&request.status,route)=>msg,
    };
    request.slot.reset(false);
    if let Some(screen) = active {
        let _ = timeout(Duration::from_secs(2), channel.send(&screen.close())).await;
    }
    let _ = timeout(Duration::from_secs(2), channel.close()).await;
    trace("cast_closed");
    request.fail(reason);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locked_display_suppresses_navigation_and_touch() {
        let (mut v, mut r) = display(1, 1);
        r.status.send_modify(|s| s.locked = true);
        assert!(!v.press((0.2, 0.3), false));
        v.navigate(Navigation::Home);
        assert!(r.keys.try_recv().is_err() && r.pointer.try_recv().is_err());
        r.status.send_modify(|s| s.locked = false);
        v.navigate(Navigation::Recents);
        assert_eq!(r.keys.try_recv().unwrap(), Navigation::Recents);
        assert!(v.press((0.2, 0.3), false));
    }
    #[test]
    fn application_canvas_updates_preserve_partial_dimensions() {
        let mut state = DisplayStatus::default();
        state.apply(&ScreenUpdate {
            width: Some(1440),
            height: Some(1080),
            ..Default::default()
        });
        assert_eq!(state.extent, (1440, 1080));
        state.apply(&ScreenUpdate {
            width: Some(1920),
            height: Some(0),
            ..Default::default()
        });
        assert_eq!(state.extent, (1920, 1080));
        state.apply(&ScreenUpdate {
            width: Some(1080),
            height: Some(2400),
            ..Default::default()
        });
        assert_eq!(state.extent, (1080, 2400));
    }
    #[test]
    fn pointer_tracks_tablet_foldable_and_phone_canvases() {
        let pointer = Pointer {
            position: (0.5, 1.0),
            action: 1,
            state: 0,
        };
        for (w, h) in [
            (2880, 1800),
            (1800, 2880),
            (2200, 2060),
            (1080, 2400),
            (1920, 1080),
        ] {
            assert_eq!(
                pointer.encode(Screen { session: 7, id: 3 }, (w, h)),
                mirror::mouse_input(7, 3, 1, 0, (w / 2) as i32, h as i32 - 1, 0)
            );
        }
    }

    #[test]
    fn mouse_release_survives_a_full_queue() {
        let (mut viewer, mut request) = display(1, 0);
        assert!(viewer.press((0.5, 0.5), false));
        for _ in 0..100 {
            viewer.motion((0.4, 0.3));
        }
        viewer.lift((1., 0.));
        let mut item = request.pointer.try_recv().unwrap();
        assert_eq!((item.action, item.state), (0, 1));
        while let Ok(next) = request.pointer.try_recv() {
            item = next;
        }
        assert_eq!((item.action, item.state), (1, 0));
        assert_eq!(
            item.encode(Screen { session: 7, id: 3 }, (1080, 2400)),
            mirror::mouse_input(7, 3, 1, 0, 1079, 0, 0)
        );
    }
    #[test]
    fn display_selection_is_scoped() {
        let mut s = ScreenUpdate {
            screen: Some(2),
            package: Some("app.example".into()),
            session: Some(42),
            ..Default::default()
        };
        assert!(!requested(None, &s));
        assert!(requested(Some("app.example"), &s));
        assert!(!requested(Some("app.other"), &s));
        assert!(!Screen { session: 41, id: 2 }.matches(&s));
        s.screen = None;
        assert!(!requested(Some("app.example"), &s));
        assert!(requested(None, &s));
    }
    #[test]
    fn closing_viewer_cancels_and_rejects_late_frames() {
        let (v, r) = display(0, 0);
        let gen_id = r.slot.reset(true);
        drop(v);
        assert!(r.end.is_closed());
        assert!(
            r.slot
                .publish(
                    gen_id,
                    Frame {
                        width: 1,
                        height: 1,
                        bgra: vec![0; 4]
                    }
                )
                .is_err()
        );
    }
}
