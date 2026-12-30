//! Serialized background work. A read may poll for a newer sample. A sound
//! change is a separate one-shot operation requiring a new user decision.
use super::{Device, FindError, Result, response};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

const PAGE_LIMIT: usize = 20;
const POLL: Duration = Duration::from_secs(2);
const TIMEOUT: Duration = Duration::from_secs(12);
const CONFIRM_WINDOW: Duration = Duration::from_secs(30);

/// Current independently verified Find Device grant in the provider.
/// The owner is the full service principal, never a display name or suffix.
pub struct Access<'a> {
    pub generation: Uuid,
    pub owner: &'a str,
    pub expires_at: Instant,
    pub verification_required: Option<bool>,
}

impl Access<'_> {
    fn check(&self) -> Result<()> {
        if self.owner.len() < 5
            || self.owner.len() > 80
            || self.owner.starts_with('0')
            || !self.owner.bytes().all(|c| c.is_ascii_digit())
            || self.generation.is_nil()
        {
            return Err(FindError::NoAccess);
        }
        if self.expires_at <= Instant::now() {
            return Err(FindError::Expired);
        }
        if self.verification_required != Some(false) {
            return Err(FindError::Verification);
        }
        Ok(())
    }
}

/// This is an already authorized, single-account transport. No sign-in,
/// arbitrary URLs, account selection, retries or personal QR fallback here.
/// access() is a local check. Invalidate it on logout or a protection change
/// even during IO. Bound each result to 2 MiB when reading. For location
/// queries honor the absolute deadline, including reading the response.
/// A sound operation
/// must have a definitive service acknowledgment or return an error.
pub trait FindSource {
    fn access(&self) -> Result<Access<'_>>;
    fn list(&mut self, continuation: Option<&str>) -> Result<Vec<u8>>;
    /// The reader supplies the exact pair from the authorized device list.
    /// Neither value can be selected by the UI or used as a login principal.
    fn status(
        &mut self,
        target_user: &str,
        fid: &str,
        refresh: bool,
        deadline: Instant,
    ) -> Result<Vec<u8>>;
    fn sound(&mut self, target_user: &str, fid: &str, component: u32, action: Sound) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sound {
    Ring,
    Stop,
}

/// A non-cloneable decision bound to a device, component and operation.
/// Drop to cancel. A second prompt supersedes the first.
pub struct Confirmation {
    id: Uuid,
    target: Uuid,
    component: u32,
    action: Sound,
    expires_at: Instant,
}
impl Confirmation {
    pub fn target(&self) -> Uuid {
        self.target
    }
    pub fn action(&self) -> Sound {
        self.action
    }
}

pub struct LocationCheck {
    id: Uuid,
    target: Uuid,
    baseline: u64,
    next: Instant,
    deadline: Instant,
}
impl LocationCheck {
    pub fn poll_at(&self) -> Instant {
        self.next.min(self.deadline)
    }
    pub fn target(&self) -> Uuid {
        self.target
    }
}

pub enum LocationResult {
    Pending(LocationCheck),
    /// A timestamp advanced. This alone cannot establish that a fix is live.
    NewSample,
    NoChange,
    TimedOut,
}

pub struct FindReader<S> {
    source: Option<S>,
    generation: Uuid,
    owner: String,
    devices: Vec<Device>,
    pending: Option<Uuid>,
    polling: Option<Uuid>,
}

impl<S: FindSource> FindReader<S> {
    pub fn new(source: S) -> Result<Self> {
        let grant = source.access()?;
        grant.check()?;
        Ok(Self {
            generation: grant.generation,
            owner: grant.owner.to_owned(),
            source: Some(source),
            devices: Vec::new(),
            pending: None,
            polling: None,
        })
    }

    fn clear(&mut self) {
        self.devices.clear();
        self.pending = None;
        self.polling = None;
    }
    pub fn disconnect(&mut self) {
        self.clear();
        self.owner.clear();
        self.source = None;
    }
    fn check(&mut self) -> Result<()> {
        let result = self
            .source
            .as_ref()
            .ok_or(FindError::Expired)?
            .access()
            .and_then(|grant| {
                grant.check()?;
                if grant.generation != self.generation || grant.owner != self.owner {
                    return Err(FindError::Expired);
                }
                Ok(())
            });
        if result.is_err() {
            self.disconnect();
        }
        result
    }

    fn read<T>(&mut self, request: impl FnOnce(&mut S, &str) -> Result<T>) -> Result<T> {
        self.check()?;
        let result = request(self.source.as_mut().ok_or(FindError::Expired)?, &self.owner);
        self.check()?;
        match result {
            Err(FindError::Expired | FindError::NoAccess | FindError::Verification) => {
                self.disconnect()
            }
            Err(FindError::StaleTarget) => self.clear(),
            _ => {}
        }
        result
    }
    pub fn devices(&mut self) -> Result<&[Device]> {
        self.check()?;
        Ok(&self.devices)
    }

    /// Replace the whole account view only after a complete list. A failed
    /// or partial refresh must not leave old handles usable for remote commands.
    pub fn reload(&mut self) -> Result<()> {
        self.clear();
        let mut devices: Vec<Device> = Vec::new();
        let mut seen = HashSet::new();
        let mut ids = HashSet::new();
        let mut continuation: Option<String> = None;
        for _ in 0..PAGE_LIMIT {
            let (rows, next) =
                self.read(|s, owner| response::list(&s.list(continuation.as_deref())?, owner))?;
            for row in rows {
                // An inconsistent set of self claims must not authorize actions.
                if devices
                    .first()
                    .is_some_and(|first| first.target_user != row.target_user)
                {
                    return Err(FindError::Incomplete);
                }
                if !ids.insert(row.fid.clone()) || devices.len() >= 256 {
                    return Err(FindError::Incomplete);
                }
                devices.push(row);
            }
            let Some(next) = next else {
                self.devices = devices;
                return Ok(());
            };
            if !seen.insert(next.clone()) {
                return Err(FindError::Incomplete);
            }
            continuation = Some(next);
        }
        Err(FindError::Incomplete)
    }

    fn index(&mut self, target: Uuid) -> Result<usize> {
        self.check()?;
        self.devices
            .iter()
            .position(|d| d.handle == target)
            .ok_or(FindError::StaleTarget)
    }

    fn load_status(&mut self, target: Uuid, refresh: bool, deadline: Instant) -> Result<usize> {
        let idx = self.index(target)?;
        let old = &self.devices[idx];
        if refresh && !old.supports_refresh() {
            return Err(FindError::Unsupported);
        }
        let fid = old.fid.clone();
        let target_user = old.target_user.clone();
        let mut row = self.read(|s, owner| {
            if Instant::now() >= deadline {
                return Err(FindError::Timeout);
            }
            let bytes = s.status(&target_user, &fid, refresh, deadline)?;
            let row = response::status(&bytes, owner, &fid)?;
            if row.target_user != target_user {
                return Err(FindError::StaleTarget);
            }
            Ok(row)
        })?;
        // Do not commit a late reply to the location displayed for this row.
        if Instant::now() >= deadline {
            return Err(FindError::Timeout);
        }
        let prior = &mut self.devices[idx];
        if matches!((row.updated,prior.updated),(Some(a),Some(b)) if a<b) {
            self.clear();
            return Err(FindError::StaleTarget);
        }
        // Retain the most recent known sample only when both are present.
        // A missing field may reflect a permission change, so never fill it in.
        if let (Some(a), Some(b)) = (&row.location, &prior.location)
            && a.client_update_time < b.client_update_time
        {
            row.location = prior.location.take();
        }
        row.handle = target;
        *prior = row;
        Ok(idx)
    }

    pub fn status(&mut self, target: Uuid) -> Result<()> {
        self.pending = None;
        self.polling = None;
        self.load_status(target, false, Instant::now() + TIMEOUT)
            .map(|_| ())
    }

    /// Call once in response to the user's refresh gesture. No timer is
    /// spawned. Dropping a pending check cancels all further work.
    pub fn refresh_location(&mut self, target: Uuid) -> Result<LocationResult> {
        self.pending = None;
        self.polling = None;
        let idx = self.index(target)?;
        let before = stamp(&self.devices[idx]);
        let now = Instant::now();
        self.read_location(
            LocationCheck {
                id: Uuid::new_v4(),
                target,
                baseline: before,
                next: now,
                deadline: now + TIMEOUT,
            },
            true,
        )
    }

    pub fn poll(&mut self, check: LocationCheck) -> Result<LocationResult> {
        self.check()?;
        if self.polling != Some(check.id) {
            return Err(FindError::StaleTarget);
        }
        let now = Instant::now();
        if now >= check.deadline {
            self.polling = None;
            return Ok(LocationResult::TimedOut);
        }
        if now < check.next {
            return Ok(LocationResult::Pending(check));
        }
        self.polling = None;
        self.read_location(check, false)
    }

    fn read_location(&mut self, mut check: LocationCheck, refresh: bool) -> Result<LocationResult> {
        let idx = match self.load_status(check.target, refresh, check.deadline) {
            Err(FindError::Timeout) => return Ok(LocationResult::TimedOut),
            other => other?,
        };
        let row = &self.devices[idx];
        if stamp(row) > check.baseline {
            return Ok(LocationResult::NewSample);
        }
        if row.locating != Some(true) {
            return Ok(LocationResult::NoChange);
        }
        check.next = Instant::now() + POLL;
        self.polling = Some(check.id);
        Ok(LocationResult::Pending(check))
    }

    /// Read current capabilities before showing the confirmation. Never
    /// select by name and never route a command to family or nearby devices.
    pub fn prepare_sound(&mut self, target: Uuid, action: Sound) -> Result<Confirmation> {
        self.pending = None;
        self.polling = None;
        let idx = self.load_status(target, false, Instant::now() + TIMEOUT)?;
        let component = self.devices[idx]
            .component(action)
            .ok_or(FindError::Unsupported)?;
        let id = Uuid::new_v4();
        self.pending = Some(id);
        Ok(Confirmation {
            id,
            target,
            component,
            action,
            expires_at: Instant::now() + CONFIRM_WINDOW,
        })
    }

    /// Consume only after the user confirms this target and this action.
    /// A timeout or account switch during dispatch leaves the outcome unknown.
    pub fn confirm_sound(&mut self, prompt: Confirmation) -> Result<()> {
        self.check()?;
        if self.pending != Some(prompt.id) {
            return Err(FindError::StaleConfirmation);
        }
        self.pending = None;
        let idx = self.index(prompt.target)?;
        let row = &self.devices[idx];
        if Instant::now() >= prompt.expires_at
            || row.component(prompt.action) != Some(prompt.component)
        {
            return Err(FindError::StaleConfirmation);
        }
        let result = self.source.as_mut().ok_or(FindError::Expired)?.sound(
            &row.target_user,
            &row.fid,
            prompt.component,
            prompt.action,
        );
        if self.check().is_err() {
            return Err(FindError::Uncertain);
        }
        match result {
            Err(FindError::Expired | FindError::Verification | FindError::NoAccess) => {
                self.disconnect()
            }
            Err(FindError::StaleTarget) => self.clear(),
            Err(FindError::Timeout) => return Err(FindError::Uncertain),
            _ => {}
        }
        result
    }
}

fn stamp(row: &Device) -> u64 {
    row.location.as_ref().map_or(0, |x| x.client_update_time)
}
