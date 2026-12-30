//! Shared business command loop and single-writer transactional persistence.
pub mod clipboard_history;
pub mod device_art;
pub mod discovery;
mod interconnect;
mod native;
pub use native::{LanState, RecentDock, cast};
pub mod osm;
mod sign_in;
pub use interconnect::PcStatus;
pub mod invite;
pub mod transfer;
pub mod updates;
use anyhow::{Result, anyhow};
use discovery::{DiscoveryUiSnapshot, DiscoveryWorker};
pub use hc_account::personal::cloud::find::{FindCommand, FindUpdate};
pub use hc_account::personal::cloud::gallery::{
    GalleryAlbum, GalleryCommand, GalleryFilter, GalleryOperation, GalleryState,
};
pub use hc_account::personal::cloud::notes::{NotesCommand, NotesState};
use hc_storage::{ClientProfile, Store};
use std::{
    path::{Path, PathBuf},
    sync::mpsc as sync,
    time::Duration,
};
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
};
use transfer::{Job, NegotiatedLane, Offer, Progress};

/// Use the Windows host name for both the sharing page and transfer offers.
pub fn computer_name() -> String {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{
            ComputerNamePhysicalDnsHostname, GetComputerNameExW,
        };
        let mut buffer = [0u16; 256];
        let mut len = buffer.len() as u32;
        // On success len excludes the terminating NUL. On failure it may exceed the buffer.
        if unsafe {
            GetComputerNameExW(
                ComputerNamePhysicalDnsHostname,
                buffer.as_mut_ptr(),
                &mut len,
            )
        } != 0
            && len > 0
        {
            return String::from_utf16_lossy(&buffer[..len as usize]);
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "HyperConnect-RS".into())
}

pub const PAIRING_BLOCKED: &str = "尚未接通小米设备配对，无法建立安全通道。";
pub const CLOUD_BLOCKED: &str = "尚未获得该项小米云服务授权。";
pub enum AppCommand {
    RegisterOutgoing(NegotiatedLane),
    Incoming(NegotiatedLane, Vec<u8>, PathBuf),
    InspectDecoders,
    RefreshDiscovery,
    ResumeNetwork,
    RetryPaired(String),
    DeviceInvite(invite::Request),
    SelectDevice(String),
    CheckLoginProvider,
    BeginLogin,
    BeginPersonalLogin,
    BeginCloudLogin,
    RestoreCloudLogin,
    BeginFindLogin,
    RetryFindAccess,
    CancelFindLogin,
    CancelLogin,
    Logout,
    CheckPcIdentity,
    RegisterPc {
        profile: [u8; 16],
        expected: PcStatus,
    },
    ReceiveDirectory(PathBuf),
    ConnectDevice(String),
    DisconnectDevice(String),
    SendFiles(String, Vec<PathBuf>),
    AcceptTransfer(String),
    RejectTransfer(String),
    CancelTransfer(String),
    CancelPendingSend,
    ReadRecentApps(String),
    Cast(String, cast::Request),
    SyncGallery,
    Gallery(GalleryCommand),
    NextGalleryPage,
    GalleryThumbnails(Vec<u64>),
    PreviewGalleryPhoto(u64),
    DownloadGalleryPhoto(u64, PathBuf),
    DeleteGalleryPhoto(u64),
    ImportGalleryPhoto(PathBuf),
    SyncNotes,
    NotesResource(NotesCommand),
    CreateCloudNote {
        uuid: String,
        title: String,
        body: String,
        folder: String,
    },
    CreateCloudFolder(String),
    TrashCloudNote {
        key: String,
        tag: String,
    },
    EditCloudNote {
        reconcile: bool,
        confirmed: bool,
        key: String,
        tag: String,
        revision: u64,
        title: String,
        body: String,
    },
    RefreshDeviceLocation(String),
    ControlFind(FindCommand),
}
#[derive(Debug, PartialEq, Eq)]
pub enum AppEvent {
    Unavailable(&'static str),
    SendFailed(String, &'static str),
    Offer(Offer),
    Started(Offer),
    Progress(Progress),
    Finished(Offer, &'static str, Option<transfer::ReceivedFiles>),
    DecoderStatus(String),
    Login(hc_account::login::Status),
    Profile(
        hc_account::login::Status,
        hc_account::personal::cloud::profile::Profile,
    ),
    Gallery(GalleryState),
    Find(FindUpdate),
    FindAuth(hc_account::login::Status),
    ProviderStatus(&'static str),
    PcIdentity(PcStatus),
    Lan(String, LanState),
    MirrorRequested(String, std::time::Instant),
    Recent(String, Option<RecentDock>),
    SignedOut,
}
type Receipt = sync::Sender<bool>;
struct Write {
    draft: std::sync::Mutex<Option<ClientProfile>>,
    reply: Option<Receipt>,
    revision: u64,
}
pub struct Backend {
    commands: mpsc::Sender<AppCommand>,
    events: mpsc::Receiver<AppEvent>,
    discovery: watch::Receiver<DiscoveryUiSnapshot>,
    writer: watch::Sender<Option<std::sync::Arc<Write>>>,
    saved: watch::Receiver<(u64, bool)>,
    revision: u64,
    shutdown: watch::Sender<bool>,
    clipboard: watch::Sender<Option<[u8; 16]>>,
    history: clipboard_history::History,
    join: Option<tokio::task::JoinHandle<()>>,
    maps: osm::Service,
    phone_art_dir: PathBuf,
    runtime: Runtime,
}
impl Backend {
    pub fn start(path: &Path, auto: bool) -> Result<(Self, ClientProfile)> {
        Self::start_with_account_profile(path, auto, path)
    }

    /// The interactive smoke test can keep its local data isolated while
    /// using this user's existing application sign-in.
    pub fn start_with_account_profile(
        path: &Path,
        auto: bool,
        account_path: &Path,
    ) -> Result<(Self, ClientProfile)> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let root = path.to_owned();
        let path = root.clone();
        let (store, data) = runtime.block_on(runtime.spawn_blocking(move || -> Result<_> {
            let store = Store::open(&path)?;
            let data = store.load_client()?;
            Ok((store, data))
        }))??;
        let (commands, rx) = mpsc::channel(32);
        let (tx, events) = mpsc::channel(32);
        let (updates, discovery) = watch::channel(DiscoveryUiSnapshot::default());
        let (writer, mut writes) = watch::channel::<Option<std::sync::Arc<Write>>>(None);
        let (status, saved) = watch::channel((0, true));
        let (shutdown, stop) = watch::channel(false);
        runtime.spawn(async move {
            let store = std::sync::Arc::new(store);
            while writes.changed().await.is_ok() {
                let Some(job) = writes.borrow_and_update().clone() else {
                    continue;
                };
                let db = store.clone();
                let task = job.clone();
                let ok = tokio::task::spawn_blocking(move || {
                    let draft = task
                        .draft
                        .lock()
                        .map_err(|_| anyhow!("存储线程错误"))?
                        .take()
                        .ok_or_else(|| anyhow!("已写入"))?;
                    db.commit_client(&draft)
                })
                .await
                .is_ok_and(|r| r.is_ok());
                status.send_replace((job.revision, ok));
                if let Some(reply) = &job.reply {
                    let _ = reply.send(ok);
                }
            }
        });
        let maps = osm::Service::new(root.join("cache/osm-v1"));
        let phone_art_dir = root.join("cache/phone-art-v1");
        let (clipboard, enabled) = watch::channel(data.prefs.clipboard_profile);
        let history = clipboard_history::History::default();
        let join = Some(runtime.spawn(dispatch(
            auto,
            rx,
            tx,
            updates,
            (stop, (enabled, history.clone())),
            root,
            account_path.to_owned(),
        )));
        Ok((
            Self {
                commands,
                events,
                discovery,
                writer,
                saved,
                revision: 0,
                shutdown,
                clipboard,
                history,
                join,
                maps,
                phone_art_dir,
                runtime,
            },
            data,
        ))
    }
    /// Revocation must not queue behind file transfers or UI events.
    pub fn set_clipboard_profile(&self, profile: Option<[u8; 16]>) {
        self.history.revoke();
        self.clipboard.send_replace(profile);
    }
    pub fn send(&self, c: AppCommand) -> bool {
        self.commands.try_send(c).is_ok()
    }
    pub fn event(&mut self) -> Option<AppEvent> {
        self.events.try_recv().ok()
    }
    pub fn snapshot(&mut self) -> Option<DiscoveryUiSnapshot> {
        self.discovery
            .has_changed()
            .ok()?
            .then(|| self.discovery.borrow_and_update().clone())
    }
    pub fn saved(&mut self) -> Option<bool> {
        if !self.saved.has_changed().ok()? {
            return None;
        }
        let (rev, ok) = *self.saved.borrow_and_update();
        (rev == self.revision).then_some(ok)
    }
    pub fn save(&mut self, draft: &ClientProfile, wait: bool) -> Result<()> {
        self.revision += 1;
        let (tx, rx) = sync::channel();
        self.writer
            .send(Some(std::sync::Arc::new(Write {
                draft: std::sync::Mutex::new(Some(draft.clone())),
                reply: wait.then_some(tx),
                revision: self.revision,
            })))
            .map_err(|_| anyhow!("存储线程已停止"))?;
        if wait && !rx.recv()? {
            return Err(anyhow!("写入本地数据库失败"));
        }
        Ok(())
    }
    pub fn stop(&mut self) {
        self.history.revoke();
        self.shutdown.send_replace(true);
        if let Some(join) = self.join.take() {
            let _ = self.runtime.block_on(join);
        }
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.stop();
    }
}
async fn dispatch(
    auto: bool,
    mut rx: mpsc::Receiver<AppCommand>,
    events: mpsc::Sender<AppEvent>,
    updates: watch::Sender<DiscoveryUiSnapshot>,
    (mut stop, clipboard): (watch::Receiver<bool>, native::ClipboardSync),
    root: PathBuf,
    account_root: PathBuf,
) {
    use AppCommand::*;
    // Discovery, including its cached routes, belongs to a signed-in session.
    let mut worker: Option<DiscoveryWorker> = None;
    let mut clock = tokio::time::interval(Duration::from_millis(250));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut account = sign_in::Login::default();
    let mut pc = interconnect::PcWorker::default();
    let mut profiles = tokio::task::JoinSet::new();
    let mut invites = tokio::task::JoinSet::<Option<(invite::Request, String)>>::new();
    let mut native = native::Manager::new(clipboard);
    let mut diagnostics = tokio::task::JoinSet::new();

    let frames = hc_mirror::LatestFrame::default();
    let mut lanes = std::collections::HashMap::<String, NegotiatedLane>::new();
    let mut pending: Option<(Job, std::time::Instant)> = None;
    let mut consent = transfer::ReceiveConsent::default();
    let mut running: Option<(Offer, std::sync::Arc<std::sync::atomic::AtomicBool>)> = None;
    let mut jobs = tokio::task::JoinSet::<AppEvent>::new();
    loop {
        match (auto && account.signed_in(), worker.is_some()) {
            (true, false) => worker = Some(DiscoveryWorker::start()),
            (false, true) => {
                worker = None;
                updates.send_replace(DiscoveryUiSnapshot::default());
            }
            _ => {}
        }
        let event = tokio::select! {
            _=stop.changed()=>break,
            result=invites.join_next(),if !invites.is_empty()=>{
                if let Some(Ok(Some((request,id))))=result
                    && request.open()
                    && (!account.signed_in() || pc.registered().is_none()
                        || native.connect(&account_root,&updates.borrow(),id,None).is_err()) {
                    request.fail();
                }
                continue
            },
            result=profiles.join_next(),if !profiles.is_empty()=>{
                let Some(Ok(Some(event)))=result else {continue};
                if let AppEvent::Recent(id, _) = &event
                    && (!account.signed_in() || !native.accepts_cached_peer(id)) {
                    continue
                }
                event
            },
            state=pc.completed(), if pc.busy()=>{
                native.activate(&account_root,pc.registered());
                if state.registered() && let Some(w) = &worker {w.trigger_refresh();}
                AppEvent::PcIdentity(state)
            },
            event=native.next(&account_root),if native.ready()=>{
                native.cache_event(&account_root,&event).await;
                event
            },
            result=diagnostics.join_next(),if !diagnostics.is_empty()=>AppEvent::ProviderStatus(match result {
                Some(Ok(Ok(())))=>"小米公开登录服务及签名配置可用。检测没有申请账号或云权限。",
                _=>"无法验证小米公开登录服务，请检查网络或稍后重试。",
            }),
            result=jobs.join_next(),if !jobs.is_empty()=>{
                match (result, running.take()) {
                    (Some(Ok(event)), _) => event,
                    (_, Some((offer, _))) => AppEvent::Finished(offer, "传输失败", None),
                    _ => AppEvent::Unavailable("文件传输已中断。"),
                }
            }
            state=account.gallery_update()=>AppEvent::Gallery(state),
            _=clock.tick()=>{
                if let Some(w)=&mut worker {
                    w.ensure_running();
                    let mut snap=w.snapshot();
                    native.retain_connected(&mut snap);
                    if snap.running && snap.bindings != updates.borrow().bindings {
                        native.resume_network();
                    }
                    updates.send_if_modified(|s|{if *s==snap{false}else{*s=snap;true}});
                }
                if auto && account.signed_in(){
                    pc.retry_if_due(&account_root);
                    native.reconnect(&account_root,&updates.borrow());
                }
                if let Some(state)=account.changed(){
                    if auto && let hc_account::login::Status::Personal(identity)=&state && pc.renew(identity) {
                        native.renew(identity);
                    } else {
                        invites=tokio::task::JoinSet::new();
                        profiles=tokio::task::JoinSet::new();
                        if auto && let hc_account::login::Status::Personal(identity)=&state && identity.cloud_profile().is_some() {
                            let cache_user=identity.clone();
                            let cache_root=account_root.clone();
                            profiles.spawn_blocking(move || native::Manager::cached_recent(&cache_root,&cache_user));
                            let identity=identity.clone();
                            let dir=account_root.clone();
                            profiles.spawn(async move {
                                let card=hc_account::personal::cloud::profile::load(&dir,&identity).await.ok()?;
                                Some(AppEvent::Profile(hc_account::login::Status::Personal(identity),card))
                            });
                        }
                        if auto {native.reset();pc.on_login(&state,&account_root);}
                        if matches!(state,hc_account::login::Status::Failed(hc_account::oidc::Failure::SessionExpired)){
                            frames.reset(false);lanes.clear();pending=None;consent=Default::default();
                            if let Some((_,abort))=&running{abort.store(true,std::sync::atomic::Ordering::Release);}
                        }
                    }
                    AppEvent::Login(state)
                }else if let Some(state)=account.find_status(){
                    AppEvent::FindAuth(state)
                }else if let Some(state)=account.find_update(){
                    AppEvent::Find(state)
                }else{
                    if pending.as_ref().is_some_and(|(_,t)|t.elapsed()>=Duration::from_secs(60)){
                        let (job,_)=pending.take().unwrap();
                        let tx=events.clone();
                        running=Some((job.offer.clone(),job.abort.clone()));
                        jobs.spawn_blocking(move||job.run(false,&tx));
                    }
                    continue
                }
            }
            cmd=rx.recv()=>{
                let Some(cmd)=cmd else{break};
                let approve=matches!(cmd,AcceptTransfer(_));
                match cmd{
                    Cast(id,request)=>{
                        native.answer(native::Command::Cast(id,request));
                        continue
                    }
                    ReadRecentApps(id)=>{
                        if native.answer(native::Command::Recent(id.clone())){continue}
                        AppEvent::Recent(id,None)
                    }
                    CancelPendingSend=>{
                        if let Some(event)=native.cancel_waiting(){event}else{continue}
                    }
                    ReceiveDirectory(dir)=>{
                        if let Some(event)=native.directory(dir){event}else{continue}
                    }
                    DisconnectDevice(id)=>{
                        if let Some(event)=native.disconnect(&id,&account_root){event}else{AppEvent::Lan(id,LanState::Offline)}
                    }
                    ConnectDevice(id) if auto && account.signed_in()=>{
                        match native.connect(&account_root,&updates.borrow(),id,None){
                           Ok(())=>continue,Err(reason)=>AppEvent::Unavailable(reason)
                        }
                    }
                    CancelTransfer(id) if id.starts_with("lan-")=>{
                        if native.answer(native::Command::Cancel(id)){continue}
                        AppEvent::Unavailable("传输任务已结束。")
                    }
                    InspectDecoders=>{
                        let tx=events.clone();
                        tokio::spawn(async move{
                            let result=tokio::task::spawn_blocking(hc_mirror::decoder::inspect).await;
                            let msg=match result{
                                Ok(Ok(info))=>format!("本机注册的解码器　H.264 {}　HEVC {}。硬件加速需实际播放验证。",info.h264.label(),info.hevc.label()),
                                _=>"无法枚举 Windows Media Foundation 解码器。".to_string(),
                            };
                            let _=tx.send(AppEvent::DecoderStatus(msg)).await;
                        });
                        continue
                    }
                    SelectDevice(id)=>{
                        if auto && account.signed_in(){
                            if let Err(error)=native.switch(&account_root,&updates.borrow(),id){AppEvent::Unavailable(error)}else{continue}
                        }else{AppEvent::Unavailable("请先登录小米账号。")}
                    }
                    DeviceInvite(req)=>{
                        invites=tokio::task::JoinSet::new();
                        if let Some(user)=pc.registered() && auto && account.signed_in(){
                            if let Some(w)=&worker{w.trigger_refresh();}
                            invites.spawn(invite::listen(req,account_root.clone(),user,native.interface_ip(),updates.subscribe()));
                        }else{req.fail();}
                        continue
                    }
                    ResumeNetwork=>{
                        if auto && account.signed_in() && let Some(w)=&worker {
                            w.rebind();
                            native.resume_network();
                        }
                        continue
                    },
                    RefreshDiscovery=>{
                        if let Some(w)=&worker {w.trigger_refresh();}
                        continue
                    },
                    RetryPaired(id)=>{
                        if auto && account.signed_in(){native.retry_paired(&id);}
                        continue
                    },
                    CheckLoginProvider=>{
                        if diagnostics.is_empty(){
                            diagnostics.spawn(async{
                                let client=hc_account::oidc::http()?;
                                hc_account::oidc::provider(&client).await.map(|_|())
                            });
                        }
                        continue
                    }
                    CheckPcIdentity if native.active()=>AppEvent::Unavailable("请先断开当前设备。"),
                    CheckPcIdentity if auto && account.signed_in()=>{
                        AppEvent::PcIdentity(pc.start(&account_root,false))
                    }
                    RegisterPc{profile, expected} if auto && account.signed_in()=>{
                        if !pc.can_enable(profile,expected) {
                            AppEvent::Unavailable("账号或本机登记状态已变化，请重新检查。")
                        } else if native.transfer_busy() || pending.is_some() || running.is_some() || !jobs.is_empty() {
                            AppEvent::Unavailable("文件传输结束后再登记本机。")
                        } else {
                            invites=tokio::task::JoinSet::new();
                            native.reset();
                            AppEvent::PcIdentity(pc.start(&account_root,true))
                        }
                    }
                    CheckPcIdentity|RegisterPc{..}=>AppEvent::Unavailable("请先登录小米账号。"),
                    RetryFindAccess=>{
                        if account.retry_find() {continue;}
                        AppEvent::FindAuth(hc_account::login::Status::Failed(hc_account::oidc::Failure::Network))
                    }
                    BeginFindLogin|CancelFindLogin=>{
                        let start=matches!(cmd,BeginFindLogin);
                        if account.verify_find(start) || !start {continue;}
                        AppEvent::FindAuth(hc_account::login::Status::Failed(hc_account::oidc::Failure::CloudUnavailable))
                    }
                    BeginLogin|BeginPersonalLogin|BeginCloudLogin|RestoreCloudLogin=>{
                        use sign_in::LoginMethod::*;
                        let method=match cmd{
                            BeginLogin=>Registered,
                            BeginPersonalLogin=>Personal,
                            BeginCloudLogin=>Cloud{allow_scan:true},
                            RestoreCloudLogin=>Cloud{allow_scan:false},
                            _=>unreachable!(),
                        };
                        match account.start(method,root.clone(),account_root.clone()){
                            Ok(state)=>{invites=tokio::task::JoinSet::new();profiles=tokio::task::JoinSet::new();pc.reset();consent=Default::default();AppEvent::Login(state)},
                            Err(reason)=>AppEvent::Unavailable(reason),
                        }
                    },
                    CancelLogin=>{invites=tokio::task::JoinSet::new();profiles=tokio::task::JoinSet::new();native.reset();pc.reset();account.cancel();consent=Default::default();AppEvent::Login(hc_account::login::Status::SignedOut)},
                    Logout=>{
                        invites=tokio::task::JoinSet::new();
                        profiles=tokio::task::JoinSet::new();
                        native::recent_cache::clear(&account_root);
                        native.reset();pc.reset();account.cancel();frames.reset(false);lanes.clear();pending=None;consent=Default::default();
                        let cleared=hc_account::personal::cloud::forget_sessions(&account_root);
                        if let Some((_,abort))=&running{std::sync::atomic::AtomicBool::store(abort,true,std::sync::atomic::Ordering::Release)}
                        if !cleared {
                            let _=events.send(AppEvent::SignedOut).await;
                            AppEvent::Unavailable("已退出本次会话，Windows 未能清除保存的小米凭据。")
                        }else{
                            AppEvent::SignedOut
                        }
                    },
                    Gallery(_)|SyncGallery|NextGalleryPage|GalleryThumbnails(_)|PreviewGalleryPhoto(_)|DownloadGalleryPhoto(..)|DeleteGalleryPhoto(_)|ImportGalleryPhoto(_)=>{
                        let request=match cmd{
                            Gallery(request)=>request,
                            SyncGallery=>GalleryCommand::Refresh,
                            NextGalleryPage=>GalleryCommand::Next,
                            GalleryThumbnails(keys)=>GalleryCommand::Thumbnails(keys),
                            PreviewGalleryPhoto(key)=>GalleryCommand::Preview(key),
                            DownloadGalleryPhoto(key,directory)=>GalleryCommand::Download{key,directory},
                            DeleteGalleryPhoto(key)=>GalleryCommand::Delete(key),
                            ImportGalleryPhoto(path)=>GalleryCommand::Import(path),
                            _=>unreachable!(),
                        };
                        match account.gallery_command(request){
                            Some(true)=>continue,
                            Some(false)=>AppEvent::Gallery(GalleryState::Operation(std::sync::Arc::new(GalleryOperation::Error("相册操作未提交，请重试。")))),
                            None if account.signed_in()=>AppEvent::Gallery(GalleryState::Error("请先登录小米云服务。")),
                            None=>AppEvent::Unavailable(hc_cloud::CloudServiceKind::Gallery.blocked_reason(false)),
                        }
                    },
                    SyncNotes|NotesResource(_)|CreateCloudNote{..}|CreateCloudFolder(_)|EditCloudNote{..}|TrashCloudNote{..}=>{
                        let request=match cmd {
                            SyncNotes=>NotesCommand::Pull,
                            NotesResource(request)=>request,
                            TrashCloudNote{key,tag}=>NotesCommand::Trash{key,tag},
                            CreateCloudNote{uuid,title,body,folder}=>NotesCommand::Create{uuid,title,body,folder},
                            CreateCloudFolder(name)=>NotesCommand::Folder{name},
                            EditCloudNote{reconcile,confirmed,key,tag,revision,title,body}=>NotesCommand::Edit{reconcile,confirmed,key,tag,revision,title,body},
                            _=>unreachable!(),
                        };
                        let pulling = matches!(request,NotesCommand::Pull);
                        let image_not_submitted = request.image_dispatch_error("笔记图片请求未提交，请重试");
                        let image_not_signed_in = request.image_dispatch_error("请先登录小米云服务");
                        match account.gallery_command(GalleryCommand::Notes(request)){
                            Some(true)=>continue,
                            Some(false)=>AppEvent::Gallery(GalleryState::Notes(std::sync::Arc::new(image_not_submitted.unwrap_or(NotesState::Error("云笔记操作未提交，请重试。"))))),
                            None if pulling && !account.signed_in() =>AppEvent::Unavailable("请先登录小米云服务。"),
                            None=>AppEvent::Gallery(GalleryState::Notes(std::sync::Arc::new(image_not_signed_in.unwrap_or(NotesState::Error("请先登录小米云服务。"))))),
                        }
                    },
                    RefreshDeviceLocation(_)=>AppEvent::Unavailable(hc_cloud::CloudServiceKind::FindDevice.blocked_reason(account.signed_in())),
                    ControlFind(request)=>match account.find_command(request){
                        Some(true)=>continue,
                        Some(false)=>AppEvent::Unavailable("设备请求未提交，请重试。"),
                        None=>AppEvent::Unavailable("请先验证查找设备的访问权限。"),
                    },
                    RegisterOutgoing(lane) if lanes.len()<16=>{lanes.insert(lane.device().to_string(),lane);continue}
                    SendFiles(id,_) if pending.is_some()||!jobs.is_empty()=>AppEvent::SendFailed(id,"请先处理当前传输任务。"),
                    Incoming(..) if native.active()||pending.is_some()||!jobs.is_empty()=>AppEvent::Unavailable("请先处理当前传输任务。"),
                    Incoming(lane,control,dir)=>{
                        let result=tokio::task::spawn_blocking(move||Job::incoming(lane,&control,dir)).await;
                        match result{
                            Ok(Ok(job)) if consent.allows(&job)=>{
                                let offer=job.offer.clone();
                                let tx=events.clone();
                                running=Some((offer.clone(),job.abort.clone()));
                                jobs.spawn_blocking(move||job.run(true,&tx));
                                AppEvent::Started(offer)
                            },
                            Ok(Ok(job))=>{let offer=job.offer.clone();pending=Some((job,std::time::Instant::now()));AppEvent::Offer(offer)},
                            _=>AppEvent::Unavailable("接收请求无效或磁盘空间不足。")
                        }
                    }
                    AcceptTransfer(id)|RejectTransfer(id) if pending.as_ref().is_some_and(|(j,_)|j.offer.id==id)=>{
                        let (job,_)=pending.take().unwrap();
                        if approve {consent.remember(&job);}
                        let offer=job.offer.clone();let tx=events.clone();
                        running=Some((offer.clone(),job.abort.clone()));
                        jobs.spawn_blocking(move||job.run(approve,&tx));
                        AppEvent::Started(offer)
                    }
                    CancelTransfer(id) if running.as_ref().is_some_and(|(offer,_)|offer.id==id)=>{
                        if let Some((_,abort))=&running{abort.store(true,std::sync::atomic::Ordering::Release)}
                        continue
                    }
                    AcceptTransfer(_)|RejectTransfer(_)|CancelTransfer(_)=>AppEvent::Unavailable("没有与此请求匹配的传输任务。"),
                    SendFiles(id,ref files) if files.is_empty()=>AppEvent::SendFailed(id,"请先选择文件。"),
                    SendFiles(id,files) if lanes.contains_key(&id)=>{
                        let lane=lanes.remove(&id).unwrap();
                        match tokio::task::spawn_blocking(move||Job::outgoing(lane,files)).await{
                            Ok(Ok(job))=>{
                                let offer=job.offer.clone();let tx=events.clone();
                                running=Some((offer.clone(),job.abort.clone()));
                                jobs.spawn_blocking(move||job.run(true,&tx));
                                AppEvent::Started(offer)
                            }
                            _=>AppEvent::SendFailed(id,"文件清单无效或设备授权过期。")
                        }
                    }
                    SendFiles(id,files) if auto && account.signed_in()=>{
                        match native.connect(&account_root,&updates.borrow(),id.clone(),Some(files)){
                            Ok(())=>continue,Err(reason)=>AppEvent::SendFailed(id,reason)
                        }
                    }
                    SendFiles(id,_)=>{
                        let online=updates.borrow().real_devices().iter().any(|p|p.internal_key==id);
                        AppEvent::SendFailed(id,if online {PAIRING_BLOCKED} else {"该设备已离线，请重新选择。"})
                    },
                    ConnectDevice(id) if !updates.borrow().real_devices().iter().any(|p|p.internal_key==id)=>AppEvent::Unavailable("该设备已离线，请重新发现。"),
                    _=>AppEvent::Unavailable(PAIRING_BLOCKED),
                }
            }
        };
        tokio::select! {_=stop.changed()=>break,result=events.send(event)=>if result.is_err(){break}}
    }
    if let Some((_, abort)) = running {
        abort.store(true, std::sync::atomic::Ordering::Release);
    }
    native.shutdown().await;
    account.cancel();
    jobs.shutdown().await;
    if let Some(mut w) = worker {
        w.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flush_latest_on_exit_and_reopen() {
        let path = tempfile::tempdir().unwrap();
        let (mut app, mut data) = Backend::start(path.path(), false).unwrap();
        for i in 0..40 {
            data.prefs.download = Some(PathBuf::from(i.to_string()));
            app.save(&data, false).unwrap();
        }
        data.prefs.download = Some(PathBuf::from("最终目录"));
        app.save(&data, true).unwrap();
        drop(app);
        assert_eq!(
            Store::open(path.path())
                .unwrap()
                .load_client()
                .unwrap()
                .prefs
                .download,
            Some(PathBuf::from("最终目录"))
        );
    }
    #[test]
    fn no_application_cannot_issue_authorization() {
        if hc_account::oidc::Registration::installed().is_ok() {
            return;
        }
        let path = tempfile::tempdir().unwrap();
        let (mut app, _) = Backend::start(path.path(), false).unwrap();
        assert!(app.send(AppCommand::BeginLogin));
        assert_eq!(
            app.events.blocking_recv(),
            Some(AppEvent::Unavailable(hc_account::LOGIN_BLOCKED))
        );
        for cmd in [
            AppCommand::SyncGallery,
            AppCommand::SyncNotes,
            AppCommand::RefreshDeviceLocation(String::new()),
        ] {
            assert!(app.send(cmd));
            assert!(matches!(
                app.events.blocking_recv(),
                Some(AppEvent::Unavailable(_))
            ));
        }
    }
    #[test]
    fn silent_restore_without_saved_credentials_never_issues_a_code() {
        use hc_account::login::Status;
        let directory = tempfile::tempdir().unwrap();
        let (mut backend, _) = Backend::start(directory.path(), false).unwrap();
        assert!(backend.send(AppCommand::RestoreCloudLogin));
        assert_eq!(
            backend.events.blocking_recv(),
            Some(AppEvent::Login(Status::Requesting))
        );
        assert_eq!(
            backend.events.blocking_recv(),
            Some(AppEvent::Login(Status::SignedOut))
        );
    }
    #[test]
    fn cannot_accept_unknown_or_offline() {
        let path = tempfile::tempdir().unwrap();
        let (mut app, _) = Backend::start(path.path(), false).unwrap();
        for c in [
            AppCommand::AcceptTransfer("x".into()),
            AppCommand::ConnectDevice("offline".into()),
            AppCommand::SyncNotes,
        ] {
            assert!(app.send(c));
            assert!(matches!(
                app.events.blocking_recv(),
                Some(AppEvent::Unavailable(_))
            ));
        }
    }
}
