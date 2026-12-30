//! In-process Windows playback. All media work, including GPU readback, runs
//! outside GPUI. Keep at most one unpresented video frame.
use hc_account::personal::cloud::gallery::GalleryVideo;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Foundation::{IClosable, IClosable_Impl, TimeSpan, TypedEventHandler},
    Graphics::{DirectX::DirectXPixelFormat, Imaging::SoftwareBitmap},
    Media::{
        Core::MediaSource,
        Playback::{MediaPlaybackState, MediaPlayer},
        VideoFrame,
    },
    Storage::Streams::*,
    Win32::{
        Foundation::{E_ACCESSDENIED, E_FAIL},
        System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    core::{HSTRING, Ref, Result, implement},
};
use windows_future::{IAsyncOperation, IAsyncOperationWithProgress};

#[implement(IRandomAccessStream, IInputStream, IOutputStream, IClosable)]
struct Stream {
    video: Arc<GalleryVideo>,
    position: Arc<Mutex<u64>>,
}

impl Stream {
    fn new(video: Arc<GalleryVideo>, offset: u64) -> Self {
        Self {
            video,
            position: Arc::new(Mutex::new(offset)),
        }
    }
}

impl IClosable_Impl for Stream_Impl {
    fn Close(&self) -> Result<()> {
        Ok(())
    }
}
impl IRandomAccessStream_Impl for Stream_Impl {
    fn Size(&self) -> Result<u64> {
        Ok(self.video.size)
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_ACCESSDENIED.into())
    }
    fn CanRead(&self) -> Result<bool> {
        Ok(true)
    }
    fn CanWrite(&self) -> Result<bool> {
        Ok(false)
    }
    fn Position(&self) -> Result<u64> {
        Ok(*self.position.lock().map_err(|_| E_FAIL)?)
    }
    fn Seek(&self, pos: u64) -> Result<()> {
        *self.position.lock().map_err(|_| E_FAIL)? = pos;
        Ok(())
    }
    fn GetInputStreamAt(&self, pos: u64) -> Result<IInputStream> {
        Ok(Stream::new(self.video.clone(), pos).into())
    }
    fn GetOutputStreamAt(&self, _: u64) -> Result<IOutputStream> {
        Err(E_ACCESSDENIED.into())
    }
    fn CloneStream(&self) -> Result<IRandomAccessStream> {
        Ok(Stream::new(self.video.clone(), self.Position()?).into())
    }
}
impl IOutputStream_Impl for Stream_Impl {
    fn WriteAsync(&self, _: Ref<IBuffer>) -> Result<IAsyncOperationWithProgress<u32, u32>> {
        Err(E_ACCESSDENIED.into())
    }
    fn FlushAsync(&self) -> Result<IAsyncOperation<bool>> {
        Err(E_ACCESSDENIED.into())
    }
}
impl IInputStream_Impl for Stream_Impl {
    fn ReadAsync(
        &self,
        buffer: Ref<IBuffer>,
        count: u32,
        _: InputStreamOptions,
    ) -> Result<IAsyncOperationWithProgress<IBuffer, u32>> {
        let count = count.min(buffer.ok()?.Capacity()?);
        let video = self.video.clone();
        let position = self.position.clone();
        Ok(IAsyncOperationWithProgress::spawn(move || {
            let mut offset = position.lock().map_err(|_| E_FAIL)?;
            let bytes = video.read_at(*offset, count as usize).ok_or(E_FAIL)?;
            let writer = DataWriter::new()?;
            writer.WriteBytes(&bytes)?;
            *offset += bytes.len() as u64;
            writer.DetachBuffer()
        }))
    }
}

pub(super) enum Command {
    Pause(bool),
    Seek(f64),
    Mute(bool),
}

#[derive(Default)]
pub(super) struct Status {
    pub frame: Option<(u32, u32, Vec<u8>)>,
    pub position: f64,
    pub duration: f64,
    pub waiting: bool,
    pub ended: bool,
    pub failed: bool,
}

pub(super) struct Player {
    pub key: u64,
    pub paused: bool,
    pub muted: bool,
    pub status: Status,
    source: Arc<GalleryVideo>,
    sender: mpsc::Sender<Command>,
    latest: Arc<Mutex<Status>>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.source.cancel();
    }
}

impl Player {
    pub fn start(key: u64, video: Arc<GalleryVideo>, muted: bool) -> Self {
        let (sender, rx) = mpsc::channel();
        let latest = Arc::new(Mutex::new(Status {
            waiting: true,
            ..Default::default()
        }));
        let target = latest.clone();
        let source = video.clone();
        std::thread::spawn(move || {
            // The dedicated worker owns the WinRT apartment and all its media objects.
            let result = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.and_then(|_| {
                let result = play(video, rx, &target, muted);
                unsafe { RoUninitialize() };
                result
            });
            if let Err(error) = result {
                eprintln!("video playback failed ({:x})", error.code().0);
                target.lock().unwrap().failed = true;
            }
        });
        Self {
            key,
            source,
            paused: false,
            muted,
            status: Status {
                waiting: true,
                ..Default::default()
            },
            sender,
            latest,
        }
    }
    pub fn needs_redraw(&self) -> bool {
        let update = self.latest.lock().unwrap();
        update.frame.is_some()
            || update.failed
            || update.ended != self.status.ended
            || update.waiting != self.status.waiting
    }

    pub fn poll(&mut self) {
        let mut s = self.latest.lock().unwrap();
        self.status = Status {
            frame: s.frame.take(),
            ..*s
        };
    }
    pub fn toggle(&mut self) {
        self.paused = !self.paused && !self.status.ended;
        if self.status.ended {
            self.seek(0.);
        }
        let _ = self.sender.send(Command::Pause(self.paused));
    }
    pub fn mute(&mut self) {
        self.muted = !self.muted;
        let _ = self.sender.send(Command::Mute(self.muted));
    }
    pub fn seek(&self, fraction: f64) {
        let _ = self.sender.send(Command::Seek(fraction.clamp(0., 1.)));
    }
}

struct Surface {
    width: u32,
    height: u32,
    frame: VideoFrame,
    buffer: Buffer,
}

impl Surface {
    fn new(width: u32, height: u32) -> Result<Self> {
        Ok(Self {
            width,
            height,
            frame: VideoFrame::CreateAsDirect3D11SurfaceBacked(
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                width as i32,
                height as i32,
            )?,
            buffer: Buffer::Create(width * height * 4)?,
        })
    }
    fn copy(&self, player: &MediaPlayer) -> Result<Vec<u8>> {
        let surface = self.frame.Direct3DSurface()?;
        player.CopyFrameToVideoSurface(&surface)?;
        let pixels = SoftwareBitmap::CreateCopyFromSurfaceAsync(&surface)?.join()?;
        pixels.CopyToBuffer(&self.buffer)?;
        let mut bgra = vec![0; (self.width * self.height * 4) as usize];
        DataReader::FromBuffer(&self.buffer)?.ReadBytes(&mut bgra)?;
        Ok(bgra)
    }
}

struct Session(MediaPlayer);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.Pause();
        let _ = self.0.Close();
    }
}

fn play(
    video: Arc<GalleryVideo>,
    rx: mpsc::Receiver<Command>,
    latest: &Mutex<Status>,
    muted: bool,
) -> Result<()> {
    let mime = HSTRING::from(video.mime);
    let stream: IRandomAccessStream = Stream::new(video, 0).into();
    let source = MediaSource::CreateFromStream(&stream, &mime)?;
    let session = Session(MediaPlayer::new()?);
    let player = &session.0;
    player.SetAutoPlay(false)?;
    player.SetIsVideoFrameServerEnabled(true)?;
    player.SetIsMuted(muted)?;
    let available = Arc::new(AtomicBool::new(false));
    let failed = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let flag = available.clone();
    player.VideoFrameAvailable(&TypedEventHandler::new(move |_, _| {
        flag.store(true, Ordering::Release);
        Ok(())
    }))?;
    let flag = failed.clone();
    player.MediaFailed(&TypedEventHandler::new(move |_, _| {
        flag.store(true, Ordering::Release);
        Ok(())
    }))?;
    let flag = ended.clone();
    player.MediaEnded(&TypedEventHandler::new(move |_, _| {
        flag.store(true, Ordering::Release);
        Ok(())
    }))?;
    let playback = player.PlaybackSession()?;
    player.SetSource(&source)?;
    player.Play()?;
    let mut surface: Option<Surface> = None;
    let mut last = Instant::now();
    let mut paused = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(
            if paused || ended.load(Ordering::Acquire) {
                65
            } else {
                8
            },
        )) {
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Ok(Command::Pause(p)) => {
                paused = p;
                if p {
                    player.Pause()?;
                } else {
                    last = Instant::now();
                    player.Play()?;
                }
            }
            Ok(Command::Seek(f)) => {
                ended.store(false, Ordering::Release);
                let ticks = playback.NaturalDuration()?.Duration;
                playback.SetPosition(TimeSpan {
                    Duration: (ticks as f64 * f) as i64,
                })?;
                last = Instant::now();
            }
            Ok(Command::Mute(value)) => player.SetIsMuted(value)?,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let finished = ended.load(Ordering::Acquire);
        if failed.load(Ordering::Acquire)
            || (!paused && !finished && last.elapsed() > Duration::from_secs(40))
        {
            return Err(E_FAIL.into());
        }
        let mut frame = None;
        if available.swap(false, Ordering::AcqRel) {
            let w = playback.NaturalVideoWidth()?;
            let h = playback.NaturalVideoHeight()?;
            if w > 0 && h > 0 {
                let scale = (1440. / w.max(h) as f64).min(1.);
                let width = ((w as f64 * scale) as u32 & !1).max(2);
                let height = ((h as f64 * scale) as u32 & !1).max(2);
                if surface
                    .as_ref()
                    .is_none_or(|s| s.width != width || s.height != height)
                {
                    surface = Some(Surface::new(width, height)?);
                }
                frame = Some((width, height, surface.as_ref().unwrap().copy(player)?));
                last = Instant::now();
            }
        }
        let waiting = surface.is_none()
            || (!finished
                && !paused
                && (playback.PlaybackState()? == MediaPlaybackState::Buffering
                    || last.elapsed() > Duration::from_millis(650)));
        let duration = playback.NaturalDuration()?.Duration.max(0) as f64 / 1e7;
        let position = playback.Position()?.Duration.max(0) as f64 / 1e7;
        let mut status = latest.lock().unwrap();
        status.waiting = waiting;
        status.duration = duration;
        status.position = position;
        status.ended = finished;
        if frame.is_some() {
            status.frame = frame;
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "reads a recently deleted video using the current login, decodes silently without restoring it"]
fn live_trash_video_frames() {
    use hc_runtime::{
        AppCommand, AppEvent, Backend, GalleryCommand, GalleryFilter, GalleryOperation,
        GalleryState,
    };
    let temp = tempfile::tempdir().unwrap();
    let (mut runtime, _) =
        Backend::start_with_account_profile(temp.path(), false, &hc_storage::data_dir().unwrap())
            .unwrap();
    assert!(runtime.send(AppCommand::RestoreCloudLogin));
    let deadline = Instant::now() + Duration::from_secs(65);
    let mut trash = false;
    let mut expected = None;
    let mut player = loop {
        assert!(Instant::now() < deadline, "no playable video returned");
        match runtime.event() {
            Some(AppEvent::Gallery(GalleryState::Page(_))) if !trash => {
                assert!(runtime.send(AppCommand::Gallery(GalleryCommand::Browse(
                    GalleryFilter::Trash
                ))));
                trash = true;
            }
            Some(AppEvent::Gallery(GalleryState::Page(page))) if expected.is_none() => {
                let video = page
                    .photos
                    .iter()
                    .find(|photo| photo.video_seconds.is_some())
                    .expect("no video on the first trash page");
                expected = Some(video.key);
                assert!(runtime.send(AppCommand::Gallery(GalleryCommand::Play(video.key))));
            }
            Some(AppEvent::Gallery(GalleryState::Operation(result))) => match result.as_ref() {
                GalleryOperation::Video { key, source } if expected == Some(*key) => {
                    break Player::start(*key, source.clone(), true);
                }
                GalleryOperation::Error(message) => panic!("{message}"),
                _ => {}
            },
            Some(AppEvent::Gallery(GalleryState::Error(message))) => panic!("{message}"),
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut count = 0;
    while count < 3 {
        assert!(Instant::now() < deadline, "frame delivery timed out");
        player.poll();
        assert!(!player.status.failed, "Windows decoder failed");
        if player.status.frame.is_some() {
            count += 1;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    drop(player);
    runtime.stop();
}
