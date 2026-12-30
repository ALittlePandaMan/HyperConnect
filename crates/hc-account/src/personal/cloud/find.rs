//! Device lookup with its own first-party service session, obtained after
//! same-account permission checks or explicit interactive verification.
use super::*;
use hc_cloud::find_device::{Access, FindError, FindReader, FindSource, LocationResult, Sound};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use uuid::Uuid;

const ORIGIN: &str = "https://i.mi.com";
const LIST: &str = "/find/v2/apple/device/status/list";
const STATUS: &str = "/find/v3/device/status";
const SOUND: &str = "/find/v2/device/command/send";
const BODY_LIMIT: usize = 2 * 1024 * 1024;
type DeviceResult<T> = std::result::Result<T, FindError>;

pub struct DeviceCard {
    pub key: Uuid,
    pub label: String,
    pub model: Option<String>,
    pub online: Option<bool>,
    pub battery: Option<u8>,
    pub location: Option<String>,
    pub point: Option<(f64, f64)>,
    pub coordinate_type: Option<String>,
    pub last_fix: Option<u64>,
    pub audio: bool,
    pub phone: bool,
    pub can_locate: bool,
    pub can_ring: bool,
    pub can_stop: bool,
    // An acknowledged command from this session, not live audio telemetry.
    pub sound_requested: bool,
}
pub struct FindView {
    pub devices: Vec<DeviceCard>,
    pub status: Option<&'static str>,
}
#[derive(Clone)]
pub struct FindUpdate(pub Arc<FindView>);
impl std::fmt::Debug for FindUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FindUpdate")
    }
}
impl PartialEq for FindUpdate {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for FindUpdate {}

pub enum FindCommand {
    Reload,
    Locate(Uuid),
    Sound(Uuid, Sound),
}
#[derive(Clone, Copy)]
enum Authorization {
    Cancel,
    Retry,
    Verify,
}
pub struct FindLink {
    orders: mpsc::Sender<FindCommand>,
    authorization: watch::Sender<Authorization>,
    auth: watch::Receiver<Status>,
    view: watch::Receiver<Option<Arc<FindView>>>,
}
impl FindLink {
    pub fn send(&self, cmd: FindCommand) -> bool {
        self.auth.borrow().signed_in() && self.orders.try_send(cmd).is_ok()
    }
    pub fn verify(&self, start: bool) -> bool {
        !self.auth.borrow().signed_in()
            && self
                .authorization
                .send(if start {
                    Authorization::Verify
                } else {
                    Authorization::Cancel
                })
                .is_ok()
    }
    pub fn retry(&self) -> bool {
        matches!(*self.auth.borrow(), Status::Failed(Failure::Network))
            && self.authorization.send(Authorization::Retry).is_ok()
    }
    pub fn take_status(&mut self) -> Option<Status> {
        self.auth
            .has_changed()
            .ok()?
            .then(|| self.auth.borrow_and_update().at(Instant::now()))
    }
    pub fn take_update(&mut self) -> Option<Arc<FindView>> {
        if !self.auth.borrow().signed_in() || !self.view.has_changed().ok()? {
            return None;
        }
        self.view.borrow_and_update().clone()
    }
}

pub(super) struct Channel {
    orders: mpsc::Receiver<FindCommand>,
    authorization: watch::Receiver<Authorization>,
    auth: watch::Sender<Status>,
    view: watch::Sender<Option<Arc<FindView>>>,
}
pub(super) fn channel() -> (FindLink, Channel) {
    let (orders, requests) = mpsc::channel(1);
    let (authorization, challenge) = watch::channel(Authorization::Cancel);
    let (tx, auth) = watch::channel(Status::Requesting);
    let (state, view) = watch::channel(None);
    (
        FindLink {
            orders,
            authorization,
            auth,
            view,
        },
        Channel {
            orders: requests,
            authorization: challenge,
            auth: tx,
            view: state,
        },
    )
}

// The parent cloud session owns this future. Cancelling an optional Find
// challenge never touches the account, photo or note workers.
pub(super) async fn run(
    mut channel: Channel,
    account: Uuid,
    mut account_client: Option<AccountContext>,
    stop: watch::Receiver<bool>,
    store: vault::Vault,
) {
    let mut result = automatic(&store, &stop, account, account_client.as_ref()).await;
    let mut renewal: Option<Instant> = None;
    loop {
        let status = match result {
            Ok(Some((identity, source))) => {
                let deadline = identity.deadline();
                channel.auth.send_replace(Status::Personal(identity));
                let ended = tokio::select! {
                    biased;
                    _=tokio::time::sleep_until(deadline.into())=>Err(Failure::SessionExpired),
                    r=serve(source, &mut channel.orders, &channel.view)=>r,
                };
                channel.view.send_replace(None);
                while channel.orders.try_recv().is_ok() {}
                match ended {
                    Ok(()) => return,
                    // On expiry only the read-only first page is re-established.
                    // A device command is never replayed by a renewal.
                    Err(Failure::SessionExpired)
                        if account_client.is_some()
                            && renewal.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) =>
                    {
                        renewal = Some(Instant::now());
                        channel.auth.send_replace(Status::Requesting);
                        result =
                            from_account(&store, &stop, account, account_client.as_ref()).await;
                        continue;
                    }
                    Err(error) => Status::Failed(error),
                }
            }
            Ok(None) => {
                println!("micloud stage=find_access result=confirmation_required");
                Status::SignedOut
            }
            Err(error) => {
                report_error(error);
                Status::Failed(error)
            }
        };
        channel.auth.send_replace(status);
        if channel.authorization.changed().await.is_err() {
            return;
        }
        let request = *channel.authorization.borrow_and_update();
        match request {
            Authorization::Cancel => {
                result = Ok(None);
                continue;
            }
            Authorization::Retry => {
                channel.auth.send_replace(Status::Requesting);
                result = automatic(&store, &stop, account, account_client.as_ref()).await;
                continue;
            }
            Authorization::Verify => {}
        }
        channel.auth.send_replace(Status::Requesting);
        result = tokio::select! {
            biased;
            _=channel.authorization.changed()=>Ok(None),
            response=interactive(&channel.auth,&store,&stop,account,&mut account_client)=>response.map(Some),
        };
    }
}

// No response content, identifiers, tickets or callback URLs in diagnostics.
fn report_error(error: Failure) {
    let kind = match error {
        Failure::Network => "network",
        Failure::Denied => "denied",
        Failure::SessionExpired | Failure::Expired => "expired",
        Failure::VerificationRequired => "verification_required",
        Failure::UnexpectedChallenge => "unexpected_challenge",
        Failure::CloudUnavailable => "unconfirmed",
        Failure::Invalid => "invalid_response",
        Failure::AccountResponse(_) => "account_response",
        _ => "unavailable",
    };
    println!("micloud stage=find_access result={kind}");
}

fn same_account(owner: &str, account: Uuid) -> Result<()> {
    (notes_account(owner) == account)
        .then_some(())
        .ok_or(Failure::Denied)
}

async fn automatic(
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    account: Uuid,
    account_client: Option<&AccountContext>,
) -> Result<Option<(Identity, Source)>> {
    // A new QR should exercise this sign-in, even with an old service
    // session in the vault. Never fall through on a security challenge.
    let fresh = account_client.is_some_and(|context| context.fresh);
    if fresh && let Some(grant) = from_account(store, stop, account, account_client).await? {
        return Ok(Some(grant));
    }
    // Check full ownership before opening or sending any saved session.
    if let Some(saved) = store.read(Service::Find)
        && same_account(&saved.owner, account).is_ok()
    {
        let ceiling = saved.expires_at;
        let owner = Zeroizing::new(saved.owner.clone());
        if let Ok((user, scope, _)) = saved.open(Service::Find) {
            let source = Source::new(scope, owner, user.deadline(), stop.clone());
            match source.check_session().await {
                Ok(source) => {
                    source
                        .scope
                        .jar
                        .remember(store, source.owner.clone(), None, stop, ceiling);
                    println!("micloud stage=find_session_restored");
                    return Ok(Some((user, source)));
                }
                Err(Failure::SessionExpired) => {}
                Err(error) => return Err(error),
            }
        }
        store.remove(Service::Find);
    }
    if fresh {
        return Ok(None);
    }
    from_account(store, stop, account, account_client).await
}

fn desktop_login_request(context: &AccountContext) -> reqwest::RequestBuilder {
    context.desktop_login(Service::Find.name())
}

async fn from_account(
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    account: Uuid,
    context: Option<&AccountContext>,
) -> Result<Option<(Identity, Source)>> {
    let Some(context) = context else {
        return Ok(None);
    };
    if *stop.borrow() || stop.has_changed().is_err() {
        return Err(Failure::SessionExpired);
    }
    same_account(&context.owner, account)?;
    let response = desktop_login_request(context)
        .send()
        .await
        .map_err(|_| Failure::Network)?;
    println!("micloud stage=find_sso http={}", response.status().as_u16());
    let decision: Decision = crate::oidc::read_json(response).await?;
    if !ready_for_find(&decision, account)? {
        println!("micloud stage=find_sso result=no_grant");
        return Ok(None);
    }
    let grant = accept(decision, account, store, stop).await?;
    context.remember(store, stop);
    println!("micloud stage=find_access result=sso_confirmed");
    Ok(Some(grant))
}

fn ready_for_find(decision: &Decision, account: Uuid) -> Result<bool> {
    if decision
        .notification_url
        .as_ref()
        .is_some_and(|s| !s.is_empty())
        || decision.security_status.is_some_and(|v| v != 0)
        || decision.second_validation == Some(true)
    {
        return Err(Failure::VerificationRequired);
    }
    if decision
        .sid
        .as_deref()
        .is_some_and(|v| v != Service::Find.name())
    {
        return Err(Failure::UnexpectedChallenge);
    }
    if decision.code == 11009 {
        return Err(Failure::VerificationRequired);
    }
    if matches!(decision.code, 401 | 403) {
        return Err(Failure::Denied);
    }
    if decision.code != 0 || decision.location.is_none() {
        return Ok(false);
    }
    let owner = decision.owner()?;
    same_account(&owner, account)?;
    Ok(true)
}

async fn interactive(
    tx: &watch::Sender<Status>,
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
    account: Uuid,
    account_client: &mut Option<AccountContext>,
) -> Result<(Identity, Source)> {
    let scope = AccountContext::login_client()?;
    let client = &scope.client;
    let Session {
        display,
        poll,
        until,
    } = request(client, Service::Find).await?;
    tx.send_replace(Status::Waiting {
        code: display,
        until,
    });
    let decision: Decision = tokio::time::timeout_at(until.into(), confirm(client, &poll, until))
        .await
        .map_err(|_| Failure::Expired)??;
    if Instant::now() >= until {
        return Err(Failure::Expired);
    }
    tx.send_replace(Status::Verifying);
    let grant = tokio::time::timeout_at(until.into(), accept(decision, account, store, stop))
        .await
        .map_err(|_| Failure::Expired)??;
    let ceiling = store
        .read(Service::Cloud)
        .filter(|s| notes_account(&s.owner) == account)
        .and_then(|_| vault::account_ceiling());
    let context = AccountContext {
        scope,
        owner: grant.1.owner.clone(),
        fresh: true,
        ceiling,
    };
    context.remember(store, stop);
    *account_client = Some(context);
    Ok(grant)
}

async fn accept(
    decision: Decision,
    account: Uuid,
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
) -> Result<(Identity, Source)> {
    let owner = decision.owner()?;
    same_account(&owner, account)?;
    let (user, url, secret) = decision.confirm_service(Instant::now(), Service::Find)?;
    drop(secret);
    verify_service(owner, user, url, store, stop).await
}

async fn verify_service(
    owner: Zeroizing<String>,
    mut user: Identity,
    url: Url,
    store: &vault::Vault,
    stop: &watch::Receiver<bool>,
) -> Result<(Identity, Source)> {
    if *stop.borrow() || stop.has_changed().is_err() {
        return Err(Failure::SessionExpired);
    }
    let scope = finish(url, Service::Find).await?;
    let mut source = Source::new(scope, owner, user.deadline(), stop.clone())
        .check_session()
        .await?;
    if let Some(deadline) = source
        .scope
        .jar
        .save_verified(store, source.owner.clone(), None, stop)
    {
        user.deadline = deadline;
        source.deadline = deadline;
        println!("micloud stage=find_session_saved");
    }
    Ok((user, source))
}

struct Source {
    scope: SessionClient,
    owner: Zeroizing<String>,
    generation: Uuid,
    deadline: Instant,
    now: tokio::runtime::Handle,
    cancel: watch::Receiver<bool>,
    first_page: Option<Vec<u8>>,
}

impl Source {
    fn new(
        scope: SessionClient,
        owner: Zeroizing<String>,
        deadline: Instant,
        cancel: watch::Receiver<bool>,
    ) -> Self {
        Self {
            scope,
            owner,
            deadline,
            cancel,
            generation: Uuid::new_v4(),
            now: tokio::runtime::Handle::current(),
            first_page: None,
        }
    }

    async fn check_session(mut self) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            let failure = |err| match err {
                FindError::NoAccess => Failure::Denied,
                FindError::Verification => Failure::VerificationRequired,
                FindError::Expired => Failure::SessionExpired,
                FindError::Invalid | FindError::Incomplete => Failure::Invalid,
                _ => Failure::Network,
            };
            let page = self.list(None).map_err(failure)?;
            hc_cloud::find_device::validate_list_page(&page, &self.owner).map_err(failure)?;
            self.first_page = Some(page);
            Ok(self)
        })
        .await
        .map_err(|_| Failure::Network)?
    }

    fn request(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        write: bool,
        deadline: Instant,
    ) -> DeviceResult<Vec<u8>> {
        self.access()?;
        let url = Url::parse(&format!("{ORIGIN}{path}")).map_err(|_| FindError::Invalid)?;
        if !session_for(self.scope.jar.as_ref(), &url) {
            return Err(FindError::Expired);
        }
        let mut stop = self.cancel.clone();
        self.now.block_on(async {
            let send = async {
                let request = if write {
                    let session = cookie_proof(&self.scope, &url).ok_or(FindError::NoAccess)?;
                    let mut form = fields.to_vec();
                    form.push(("serviceToken", &session));
                    self.scope.client.post(url).form(&form)
                } else {
                    let millis = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_err(|_| FindError::Invalid)?
                        .as_millis()
                        .to_string();
                    self.scope
                        .client
                        .get(url)
                        .query(fields)
                        .query(&[("ts", millis)])
                };
                let mut response = request
                    .header(reqwest::header::USER_AGENT, AGENT)
                    .header(reqwest::header::CACHE_CONTROL, "no-store")
                    .header(reqwest::header::ACCEPT, "application/json")
                    .send()
                    .await
                    .map_err(|_| FindError::Service)?;
                let status = response.status().as_u16();
                println!("micloud stage=find http={status}");
                match status {
                    200 => (),
                    401 => return Err(FindError::Expired),
                    403 => return Err(FindError::NoAccess),
                    _ => return Err(FindError::Service),
                }
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.map_err(|_| FindError::Service)? {
                    if body.len().saturating_add(chunk.len()) > BODY_LIMIT {
                        return Err(FindError::Invalid);
                    }
                    body.extend_from_slice(&chunk);
                }
                self.scope.jar.checkpoint();
                Ok(body)
            };
            tokio::select! {
                biased;
                _=stop.wait_for(|v|*v)=>Err(FindError::Expired),
                reply=tokio::time::timeout_at(deadline.min(self.deadline).into(),send)=>
                    reply.unwrap_or(Err(FindError::Timeout))
            }
        })
    }
}

fn cookie_proof(scope: &SessionClient, url: &Url) -> Option<Zeroizing<String>> {
    let header = scope.jar.cookies(url)?;
    header
        .to_str()
        .ok()?
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find_map(|(name, val)| {
            (matches!(name, "serviceToken" | "i.mi.com_serviceToken") && !val.is_empty())
                .then(|| Zeroizing::new(val.to_owned()))
        })
}

impl FindSource for Source {
    fn access(&self) -> DeviceResult<Access<'_>> {
        if *self.cancel.borrow()
            || self.cancel.has_changed().is_err()
            || Instant::now() >= self.deadline
        {
            return Err(FindError::Expired);
        }
        // The service decides whether it can return plaintext metadata.
        // Any further-verification status from it invalidates this session.
        Ok(Access {
            generation: self.generation,
            owner: &self.owner,
            expires_at: self.deadline,
            verification_required: Some(false),
        })
    }

    fn list(&mut self, continuation: Option<&str>) -> DeviceResult<Vec<u8>> {
        self.access()?;
        if continuation.is_none()
            && let Some(page) = self.first_page.take()
        {
            return Ok(page);
        }
        let fields = continuation
            .map(|next| vec![("token", next)])
            .unwrap_or_default();
        self.request(
            LIST,
            &fields,
            false,
            Instant::now() + Duration::from_secs(10),
        )
    }

    fn status(
        &mut self,
        target_user: &str,
        fid: &str,
        refresh: bool,
        deadline: Instant,
    ) -> DeviceResult<Vec<u8>> {
        self.request(
            STATUS,
            &[
                ("targetUserId", target_user),
                ("targetFid", fid),
                ("syncMode", if refresh { "2" } else { "0" }),
            ],
            false,
            deadline,
        )
    }

    fn sound(
        &mut self,
        target_user: &str,
        fid: &str,
        component: u32,
        action: Sound,
    ) -> DeviceResult<()> {
        #[derive(Deserialize)]
        struct Ack {
            code: i32,
        }
        let component = component.to_string();
        let value = match action {
            Sound::Ring => "6",
            Sound::Stop => "7",
        };
        let reply = self.request(
            SOUND,
            &[
                ("targetUserId", target_user),
                ("targetFid", fid),
                ("targetComponentId", &component),
                ("commandType", value),
            ],
            true,
            Instant::now() + Duration::from_secs(10),
        );
        let body = match reply {
            Err(FindError::Service | FindError::Timeout) => return Err(FindError::Uncertain),
            other => other?,
        };
        match serde_json::from_slice::<Ack>(&body).map(|ack| ack.code) {
            Ok(0) => Ok(()),
            Ok(11009) => Err(FindError::Verification),
            Ok(401) => Err(FindError::Expired),
            Ok(403) => Err(FindError::NoAccess),
            _ => Err(FindError::Uncertain),
        }
    }
}

async fn serve(
    source: Source,
    commands: &mut mpsc::Receiver<FindCommand>,
    view: &watch::Sender<Option<Arc<FindView>>>,
) -> Result<()> {
    let mut reader = FindReader::new(source).map_err(|_| Failure::SessionExpired)?;
    let mut requested = std::collections::HashSet::new();
    let mut command = FindCommand::Reload;
    loop {
        let sound = match &command {
            FindCommand::Sound(key, op) => Some((*key, *op)),
            _ => None,
        };
        let (next, result) = tokio::task::spawn_blocking(move || {
            let result = execute(&mut reader, command);
            (reader, result)
        })
        .await
        .map_err(|_| Failure::Network)?;
        reader = next;
        let (mut page, succeeded) = result?;
        if succeeded && let Some((key, operation)) = sound {
            match operation {
                Sound::Ring => {
                    requested.insert(key);
                }
                Sound::Stop => {
                    requested.remove(&key);
                }
            }
        }
        requested.retain(|key| page.devices.iter().any(|d| d.key == *key));
        for device in &mut page.devices {
            device.sound_requested = requested.contains(&device.key);
        }
        view.send_replace(Some(Arc::new(page)));
        let Some(order) = commands.recv().await else {
            return Ok(());
        };
        command = order;
    }
}

// The localized device name can be a category ("小米手机") while the
// model is the retail name. Keep a specific name when one is available.
fn display_label<'a>(name: Option<&'a str>, model: Option<&'a str>) -> &'a str {
    let name = name.map(str::trim).filter(|s| !s.is_empty());
    let model = model.map(str::trim).filter(|s| !s.is_empty());
    name.filter(|s| !matches!(*s, "小米手机" | "小米设备" | "手机" | "小米平板" | "耳机"))
        .or(model)
        .or(name)
        .unwrap_or("小米设备")
}

fn execute(reader: &mut FindReader<Source>, command: FindCommand) -> Result<(FindView, bool)> {
    let result = match command {
        FindCommand::Reload => reader.reload().map(|()| None),
        FindCommand::Locate(key) => {
            let mut result = reader.refresh_location(key);
            while let Ok(LocationResult::Pending(pending)) = result {
                std::thread::sleep(pending.poll_at().saturating_duration_since(Instant::now()));
                result = reader.poll(pending);
            }
            result.map(|status| {
                Some(match status {
                    LocationResult::NewSample => "已获取较新的位置。",
                    LocationResult::TimedOut => "等待定位超时，显示最近一次已知位置。",
                    _ => "设备没有返回更新的位置。",
                })
            })
        }
        FindCommand::Sound(key, action) => reader
            .prepare_sound(key, action)
            .and_then(|prompt| reader.confirm_sound(prompt))
            .map(|()| {
                Some(match action {
                    Sound::Ring => "小米服务器已确认发声请求。",
                    Sound::Stop => "小米服务器已确认停止请求。",
                })
            }),
    };
    if let Err(reason) = &result {
        println!("micloud stage=find_read result={reason:?}");
    }
    let succeeded = result.is_ok();
    let (devices, status) = match result {
        Ok(status) => (reader.devices().unwrap_or_default(), status),
        Err(FindError::Verification) => return Err(Failure::VerificationRequired),
        Err(FindError::NoAccess) => return Err(Failure::Denied),
        Err(FindError::Expired) => return Err(Failure::SessionExpired),
        Err(error) => (
            reader.devices().unwrap_or_default(),
            Some(match error {
                FindError::Uncertain => "指令结果未知，请在手机上核对。",
                FindError::Unsupported => "此设备不支持该操作。",
                FindError::Invalid => "无法解析设备数据，请刷新重试。",
                FindError::Incomplete => "设备列表不完整，请刷新重试。",
                FindError::Timeout => "读取设备状态超时，请刷新重试。",
                FindError::StaleTarget => "设备列表已变更，请刷新重试。",
                _ => "无法读取设备状态，请刷新重试。",
            }),
        ),
    };
    let devices = devices
        .iter()
        .map(|device| {
            // Keep address and coordinates separate for destination lookup.
            let location = device.location.as_ref().and_then(|fix| {
                fix.address
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(140).collect())
            });
            DeviceCard {
                key: device.handle(),
                label: display_label(device.name.as_deref(), device.model.as_deref()).to_owned(),
                model: device.model.clone(),
                online: device.online,
                battery: device.battery.as_ref().and_then(|b| b.level),
                location,
                point: device
                    .location
                    .as_ref()
                    .map(|f| (f.latitude, f.longitude))
                    .filter(|(x, y)| {
                        x.is_finite() && y.is_finite() && x.abs() <= 90. && y.abs() <= 180.
                    }),
                last_fix: device.location.as_ref().map(|f| f.client_update_time),
                phone: device
                    .name
                    .as_deref()
                    .is_some_and(|n| n.trim().ends_with("手机"))
                    || device.category.as_deref().is_some_and(|kind| {
                        kind.eq_ignore_ascii_case("phone") || kind.eq_ignore_ascii_case("mobile")
                    }),
                coordinate_type: device
                    .location
                    .as_ref()
                    .and_then(|f| f.coordinate_type.clone()),
                audio: [
                    device.category.as_deref(),
                    device.name.as_deref(),
                    device.model.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|s| {
                    let s = s.to_lowercase();
                    ["耳机", "headphone", "buds", "earphone", "headset"]
                        .iter()
                        .any(|k| s.contains(k))
                }),
                can_locate: device.supports_refresh(),
                can_ring: device.supports_sound(Sound::Ring),
                can_stop: device.supports_sound(Sound::Stop),
                sound_requested: false,
            }
        })
        .collect::<Vec<_>>();
    println!("micloud stage=find_view devices={}", devices.len());
    Ok((FindView { devices, status }, succeeded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localized_categories_do_not_hide_models_or_replace_specific_names() {
        assert_eq!(
            display_label(Some("小米手机"), Some(" Xiaomi 14 ")),
            "Xiaomi 14"
        );
        assert_eq!(
            display_label(Some("小米手机"), Some("Xiaomi 15")),
            "Xiaomi 15"
        );
        assert_eq!(
            display_label(Some("我的手机"), Some("Xiaomi 14")),
            "我的手机"
        );
        assert_eq!(
            display_label(None, Some("Xiaomi 开放式耳机")),
            "Xiaomi 开放式耳机"
        );
        assert_eq!(display_label(Some("小米手机"), None), "小米手机");
        assert_eq!(display_label(Some("  "), Some("")), "小米设备");
    }

    #[test]
    fn sso_and_qr_reject_incomplete_grants_and_foreign_callbacks() {
        let account = notes_account("12345123");
        let decision = |location: &str| {
            serde_json::from_value::<Decision>(serde_json::json!({
                "code":0,"sid":"i.mi.com","userId":"12345123",
                "securityStatus":0,"location":location
            }))
            .unwrap()
        };
        let valid = "https://i.mi.com/sts?ticket=example&sid=i.mi.com";
        assert!(matches!(
            decision(valid).confirm_service(Instant::now(), Service::Find),
            Err(Failure::CloudUnavailable)
        ));
        for invalid in [
            "https://i.mi.com/sts",
            "https://i.mi.com/sts?ticket=a&ticket=b",
            "https://i.mi.com/sts?ticket=a&sid=micloud",
            "https://api.micloud.xiaomi.net/sts?ticket=b",
            "https://i.mi.com.other.invalid/sts?ticket=b",
        ] {
            assert!(service_return(invalid, Service::Find).is_err());
        }
        assert!(ready_for_find(&decision(valid), notes_account("99999123")).is_err());
        let mut challenge = decision(valid);
        challenge.second_validation = Some(true);
        assert_eq!(
            ready_for_find(&challenge, account),
            Err(Failure::VerificationRequired)
        );
        assert!(matches!(
            challenge.confirm_service(Instant::now(), Service::Find),
            Err(Failure::VerificationRequired)
        ));
    }

    #[test]

    fn desktop_context_uses_issuer_settings_without_registering_another_device() {
        use reqwest::header::{HeaderValue, USER_AGENT};
        let context = AccountContext {
            scope: AccountContext::login_client().unwrap(),
            owner: Zeroizing::new("12345123".to_owned()),
            fresh: true,
            ceiling: None,
        };
        let jar = &context.scope.jar;
        let origin = Url::parse(INIT).unwrap();
        let issued = HeaderValue::from_static("deviceId=issued; Secure; Path=/");
        jar.set_cookies(&mut std::iter::once(&issued), &origin);
        let request = desktop_login_request(&context).build().unwrap();
        let url = request.url();
        assert_eq!(url.host_str(), Some("account.xiaomi.com"));
        assert_eq!(url.path(), "/pass/serviceLogin");
        assert!(one_field(url, "sid", Some(Service::Find.name())));
        assert!(!url.as_str().contains("12345123"));
        let ua = request.headers().get_all(USER_AGENT);
        assert_eq!(ua.iter().count(), 1);
        assert!(
            ua.iter()
                .next()
                .unwrap()
                .to_str()
                .unwrap()
                .contains("APP/HyperConnect-RS ")
        );
        let cookies = jar.cookies(url).unwrap();
        assert!(cookies.is_sensitive());
        assert_eq!(cookies, "deviceId=issued");
        for other in [FIND_RETURN, RETURN] {
            assert!(jar.cookies(&Url::parse(other).unwrap()).is_none());
        }
    }

    #[test]
    fn find_owner_cannot_be_selected_by_visible_account_suffix() {
        let account = notes_account("12345123");
        assert_eq!(same_account("12345123", account), Ok(()));
        assert_eq!(same_account("99999123", account), Err(Failure::Denied));
    }
    #[test]
    fn sso_requires_an_explicit_matching_service_decision() {
        let account = notes_account("12345123");
        let check = |input: &str| ready_for_find(&serde_json::from_str(input).unwrap(), account);
        assert_eq!(
            check(
                r#"{"code":0,"userId":12345123,"sid":"i.mi.com","location":"https://i.mi.com/sts?ticket=example"}"#
            ),
            Ok(true)
        );
        assert_eq!(
            check(r#"{"code":0,"userId":"99999123","sid":"i.mi.com","location":"wrong"}"#),
            Err(Failure::Denied)
        );
        assert_eq!(
            check(r#"{"code":0,"userId":"12345123","sid":"micloud","location":"wrong"}"#),
            Err(Failure::UnexpectedChallenge)
        );
        assert_eq!(
            check(r#"{"code":0,"securityStatus":1}"#),
            Err(Failure::VerificationRequired)
        );
        assert_eq!(
            check(r#"{"code":0,"secondValidation":true}"#),
            Err(Failure::VerificationRequired)
        );
        assert_eq!(
            check(r#"{"code":0,"notificationUrl":"challenge"}"#),
            Err(Failure::VerificationRequired)
        );
        assert_eq!(check(r#"{"code":403}"#), Err(Failure::Denied));
        assert_eq!(check(r#"{"code":70016,"sid":"i.mi.com"}"#), Ok(false));
        assert_eq!(check(r#"{"code":0}"#), Ok(false));
    }
    #[test]
    fn retry_can_only_request_a_silent_reconnect_on_network_errors() {
        let (link, mut worker) = channel();
        assert!(!link.retry());
        worker.auth.send_replace(Status::Failed(Failure::Network));
        assert!(link.retry());
        assert!(matches!(
            *worker.authorization.borrow_and_update(),
            Authorization::Retry
        ));
        worker
            .auth
            .send_replace(Status::Failed(Failure::VerificationRequired));
        assert!(!link.retry());
        assert!(link.verify(true));
        assert!(matches!(
            *worker.authorization.borrow_and_update(),
            Authorization::Verify
        ));
        assert!(link.verify(false));
        assert!(matches!(
            *worker.authorization.borrow_and_update(),
            Authorization::Cancel
        ));
    }

    #[tokio::test]
    async fn no_grant_never_starts_a_second_scan_or_a_location_command() {
        let (mut link, worker) = channel();
        let (_stop, signal) = watch::channel(false);
        let task = tokio::spawn(run(
            worker,
            notes_account("12345123"),
            None,
            signal,
            vault::Vault::default(),
        ));
        tokio::time::timeout(Duration::from_secs(1), link.auth.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(*link.auth.borrow(), Status::SignedOut);
        assert!(!link.send(FindCommand::Reload));
        assert!(!link.send(FindCommand::Locate(Uuid::nil())));
        assert!(!link.send(FindCommand::Sound(Uuid::nil(), Sound::Ring)));
        assert!(link.take_update().is_none());
        drop(link);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn different_owner_cannot_complete_a_find_confirmation() {
        let decision: Decision =
            serde_json::from_str(r#"{"code":0,"userId":"9900123","sid":"i.mi.com"}"#).unwrap();
        let (_stop, signal) = watch::channel(false);
        let result = accept(
            decision,
            notes_account("8800123"),
            &vault::Vault::default(),
            &signal,
        )
        .await;
        assert!(matches!(result, Err(Failure::Denied)));
    }

    #[test]
    fn expired_find_access_cannot_deliver_stale_locations() {
        let (mut link, worker) = channel();
        worker.view.send_replace(Some(Arc::new(FindView {
            devices: vec![],
            status: None,
        })));
        worker.auth.send_replace(Status::Personal(Identity {
            cloud_profile: None,
            suffix: 123,
            deadline: Instant::now(),
        }));
        assert!(matches!(
            link.take_status(),
            Some(Status::Failed(Failure::SessionExpired))
        ));
        assert!(link.take_update().is_none());
        assert!(!link.send(FindCommand::Reload));
    }
}
