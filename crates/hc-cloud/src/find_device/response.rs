//! Device-list and single-device results, based on the normalization in
//! 2.0.6.644 main.js 5741:1724–4056. The transport must supply the owner
//! from its own verified grant. The service's per-device routing ID is
//! separate from this principal and never changes the authenticated owner.
use super::{FindError, Result, Sound};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

pub(super) const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_ROWS: usize = 256;
const MAX_COMPONENTS: usize = 64;
const MAX_SAMPLES: usize = 1024;

// Optional collections can be omitted or explicitly null on a device
// without telemetry. Keep rejecting objects of the wrong type.
fn nullable_collection<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

// The public views intentionally lack Debug, Serialize and raw cloud IDs.
pub struct Device {
    pub(super) handle: Uuid,
    pub name: Option<String>,
    pub model: Option<String>,
    pub category: Option<String>,
    pub status: Option<String>,
    pub online: Option<bool>,
    pub locating: Option<bool>,
    pub updated: Option<u64>,
    pub battery: Option<Battery>,
    pub location: Option<Location>,
    pub(super) target_user: String,
    pub(super) fid: String,
    pub(super) capabilities: Vec<Component>,
}
impl Device {
    /// Process-local handle, valid for this list only.
    pub fn handle(&self) -> Uuid {
        self.handle
    }
    pub fn supports_refresh(&self) -> bool {
        self.capabilities
            .iter()
            .any(|c| c.support_cmds.contains(&34))
    }
    pub fn supports_sound(&self, sound: Sound) -> bool {
        self.component(sound).is_some()
    }
    pub(super) fn component(&self, sound: Sound) -> Option<u32> {
        let capability = match sound {
            Sound::Ring => 6,
            Sound::Stop => 7,
        };
        self.capabilities
            .iter()
            .filter(|c| c.support_cmds.contains(&capability))
            .find_map(|c| c.component_id)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Battery {
    pub level: Option<u8>,
    pub charging: Option<bool>,
    pub client_update_time: Option<u64>,
}

/// Timestamps are service values. Their order is meaningful, their unit is
/// not inferred. A cached coordinate is never evidence of a live location.
pub struct Location {
    pub client_update_time: u64,
    pub latitude: f64,
    pub longitude: f64,
    pub accuracy: Option<f64>,
    pub coordinate_type: Option<String>,
    pub address: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Coordinate {
    latitude: f64,
    longitude: f64,
    accuracy: Option<f64>,
    coordinate_type: Option<String>,
    address: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    client_update_time: Option<u64>,
    #[serde(default, deserialize_with = "nullable_collection")]
    gps_info_transformed: Vec<Coordinate>,
}

impl Sample {
    fn location(self) -> Result<Option<Location>> {
        let Some(time) = self.client_update_time.filter(|&t| t > 0) else {
            return Ok(None);
        };
        let Some(p) = self
            .gps_info_transformed
            .into_iter()
            .min_by_key(|p| p.coordinate_type.as_deref() != Some("autonavi"))
        else {
            return Ok(None);
        };
        if !(-90.0..=90.0).contains(&p.latitude)
            || !(-180.0..=180.0).contains(&p.longitude)
            || p.accuracy.is_some_and(|n| !n.is_finite() || n < 0.)
        {
            return Err(FindError::Invalid);
        }
        Ok(Some(Location {
            client_update_time: time,
            latitude: p.latitude,
            longitude: p.longitude,
            coordinate_type: p.coordinate_type,
            accuracy: p.accuracy,
            address: p.address,
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Component {
    component_id: Option<u32>,
    online: Option<bool>,
    #[serde(default, deserialize_with = "nullable_collection")]
    support_cmds: Vec<u32>,
    battery_info: Option<Battery>,
    #[serde(default, deserialize_with = "nullable_collection")]
    location_list: Vec<Sample>,
}

// Keep decimal identifiers lossless even when the response omits quotes.
// Never turn a rounded floating point value into a command target.
fn device_id<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    let raw = Box::<RawValue>::deserialize(deserializer)?;
    let value = raw.get();
    if value.starts_with('"') {
        return serde_json::from_str(value).map_err(serde::de::Error::custom);
    }
    if value.len() <= 512 && !value.starts_with('0') && value.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(value.to_owned());
    }
    Err(serde::de::Error::custom("invalid device identifier"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    #[serde(deserialize_with = "device_id")]
    fid: String,
    device_category: Option<Value>,
    status: Option<Value>,
    ts: Option<u64>,
    is_locating: Option<bool>,
    #[serde(default, deserialize_with = "nullable_collection")]
    component_list: Vec<Component>,
    #[serde(default, deserialize_with = "nullable_collection")]
    component_model_info: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ownership {
    user_id: Option<Box<RawValue>>,
    show_in_page: Option<Visibility>,
    is_self_device: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Visibility {
    Flag(bool),
    Page(String),
}

impl Ownership {
    fn target_user(&self, owner: &str) -> Option<String> {
        if self.is_self_device == Some(false) {
            return None;
        }
        let device_page = match &self.show_in_page {
            Some(Visibility::Page(name)) if name.eq_ignore_ascii_case("device") => true,
            Some(Visibility::Page(_) | Visibility::Flag(false)) => return None,
            Some(Visibility::Flag(true)) | None => false,
        };
        let raw = self.user_id.as_ref()?.get();
        let id = raw.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        // Numeric accounts must always match in full, without float conversion.
        if raw == owner || id == Some(owner) {
            return Some(owner.to_owned());
        }
        // The signed-in Find service also returns an opaque routing ID. Only
        // device-page entries explicitly marked as self by that service qualify.
        let id = id?;
        (device_page
            && self.is_self_device == Some(true)
            && (1..=512).contains(&id.len())
            && id.bytes().any(|b| b.is_ascii_alphabetic())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.+/=".contains(&b))
            && id.parse::<f64>().is_err())
        .then(|| id.to_owned())
    }
}

fn text(value: Option<Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.trim().is_empty() && s.len() <= 512 => Some(s),
        Value::Number(n) => n.as_u64().map(|x| x.to_string()),
        _ => None,
    }
}

fn labels(model: &BTreeMap<String, Value>) -> (Option<String>, Option<String>) {
    let Some(names) = model
        .get("0")
        .and_then(|v| v.get("modelName"))
        .and_then(Value::as_object)
    else {
        return (None, None);
    };
    let Some(raw) = names
        .get("zhCN")
        .or_else(|| names.get("defaultName"))
        .or_else(|| names.values().next())
        .and_then(Value::as_str)
    else {
        return (None, None);
    };
    if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(raw) {
        return (
            text(map.remove("deviceName")),
            text(map.remove("modelName")),
        );
    }
    (None, text(Some(Value::String(raw.into()))))
}

fn decode<T: DeserializeOwned>(raw: &RawValue) -> Result<T> {
    serde_json::from_str(raw.get()).map_err(|_| FindError::Invalid)
}

fn owned(raw: &RawValue, owner: &str, stamp: Option<u64>) -> Result<Option<Device>> {
    // Do not parse other household members' location or device metadata.
    let who: Ownership = decode(raw)?;
    let Some(target_user) = who.target_user(owner) else {
        return Ok(None);
    };
    let mut row: Row = decode(raw)?;
    if row.fid.trim().is_empty()
        || row.fid.len() > 512
        || row.fid.chars().any(char::is_control)
        || row.component_list.len() > MAX_COMPONENTS
    {
        return Err(FindError::Invalid);
    }
    let (name, model) = labels(&row.component_model_info);
    let mut online = None;
    let mut battery = None;
    let mut location = None;
    let mut samples = 0;
    let mut seen = HashSet::new();
    for c in &mut row.component_list {
        if c.component_id.is_some_and(|id| !seen.insert(id)) {
            return Err(FindError::Invalid);
        }
        if let Some(v) = c.online {
            online = Some(online.unwrap_or(false) || v);
        }
        if let Some(b) = c.battery_info.take() {
            if b.level.is_some_and(|x| x > 100) {
                return Err(FindError::Invalid);
            }
            if (b.level.is_some() || b.charging.is_some())
                && battery
                    .as_ref()
                    .is_none_or(|prev: &Battery| b.client_update_time > prev.client_update_time)
            {
                battery = Some(b);
            }
        }
        samples += c.location_list.len();
        if samples > MAX_SAMPLES {
            return Err(FindError::Invalid);
        }
        for sample in std::mem::take(&mut c.location_list) {
            if let Some(fix) = sample.location()?
                && location
                    .as_ref()
                    .is_none_or(|prev: &Location| fix.client_update_time > prev.client_update_time)
            {
                location = Some(fix);
            }
        }
    }
    Ok(Some(Device {
        handle: Uuid::new_v4(),
        target_user,
        fid: row.fid,
        name,
        model,
        online,
        location,
        battery,
        status: text(row.status),
        category: text(row.device_category),
        locating: row.is_locating,
        updated: row.ts.or(stamp),
        capabilities: row.component_list,
    }))
}

#[derive(Deserialize)]
struct Envelope {
    code: i32,
    data: Option<Box<RawValue>>,
    ts: Option<u64>,
}

fn payload(bytes: &[u8]) -> Result<(Box<RawValue>, Option<u64>)> {
    if bytes.len() > MAX_BODY {
        return Err(FindError::Invalid);
    }
    let r: Envelope = serde_json::from_slice(bytes).map_err(|_| FindError::Invalid)?;
    match r.code {
        0 => Ok((r.data.ok_or(FindError::Invalid)?, r.ts)),
        11009 => Err(FindError::Verification),
        401 => Err(FindError::Expired),
        403 => Err(FindError::NoAccess),
        _ => Err(FindError::Service),
    }
}

pub(super) fn list(bytes: &[u8], owner: &str) -> Result<(Vec<Device>, Option<String>)> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page {
        device_list: Vec<Box<RawValue>>,
        has_more: Option<bool>,
        next_token: Option<String>,
        ts: Option<u64>,
    }
    let (raw, stamp) = payload(bytes)?;
    let page: Page = decode(&raw)?;
    if page.device_list.len() > MAX_ROWS {
        return Err(FindError::Invalid);
    }
    let next = if page.has_more == Some(true) {
        Some(
            page.next_token
                .filter(|t| !t.trim().is_empty() && t.len() <= 4096)
                .ok_or(FindError::Incomplete)?,
        )
    } else {
        None
    };
    let mut devices = Vec::new();
    for raw in page.device_list {
        if let Some(d) = owned(&raw, owner, page.ts.or(stamp))? {
            devices.push(d);
        }
    }
    Ok((devices, next))
}

pub(super) fn status(bytes: &[u8], owner: &str, fid: &str) -> Result<Device> {
    let (raw, stamp) = payload(bytes)?;
    owned(&raw, owner, stamp)?
        .filter(|d| d.fid == fid)
        .ok_or(FindError::StaleTarget)
}
