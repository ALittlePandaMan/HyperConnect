//! Record-level, per-interface, order-independent mDNS cache & classifier.
//!
//! Addresses `p1-protocol-facts.md` Q03, Q04, Q05, Q07, Q08:
//! - Rejects query packets (`!pkt.is_response`) inside `ingest`.
//! - Tracks `PacketOrigin` (`LocalSelf`, `Remote`, `Unknown`) per packet.
//! - Isolates cache keys by `interface_id` and raw canonical DNS labels.
//! - Applies RFC 6762 §10.2 cache-flush per `(iface, owner, rtype, class)`.
//! - Applies TTL shortening AND ~1s goodbye grace window (RFC 6762 §10.1) per RR.
//! - Keeps `LyraServiceTypeEnumeration` separate from concrete `LyraInstance`.
//! - Resolves `SRV` target `A`/`AAAA` records per instance without cross-instance bleed.
//! - Distinguishes `AppDataStatus::{Absent, Valid, ValidEmpty, Invalid, Revoked}` so
//!   an invalid refresh replaces any stale `Valid`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::{Duration, Instant};

use hc_core::PeerCapabilityState;

use crate::app_data::{AppDataError, ParsedAppData, decode_appdata, join_appdata_txt_segments};
use crate::base64::decode_base64_strict;
use crate::mdns::{
    DNS_SD_META_SERVICE, DnsName, DnsRecord, LYRA_MDNS_SERVICE, ParsedPacket, ParsedRecordData,
    RR_CLASS_IN,
};

/// RFC 6762 §10.1 goodbye grace period before removing a record with TTL=0.
pub const GOODBYE_GRACE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PacketOrigin {
    /// Source IP matches one of this machine's local unicast addresses (e.g. official service).
    LocalSelf,
    /// Source IP is outside this machine's local unicast addresses.
    Remote,
    /// Source IP was not supplied or could not be classified.
    Unknown,
}

pub fn classify_packet_origin(src: Option<IpAddr>, local_addrs: &[IpAddr]) -> PacketOrigin {
    let Some(ip) = src else {
        return PacketOrigin::Unknown;
    };
    if ip.is_loopback() || local_addrs.contains(&ip) {
        return PacketOrigin::LocalSelf;
    }
    PacketOrigin::Remote
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppDataStatus {
    Absent,
    ValidEmpty {
        segment_count: usize,
    },
    Valid {
        segment_count: usize,
        decoded_len: usize,
        parsed: ParsedAppData,
    },
    Invalid {
        segment_count: usize,
        error: AppDataError,
    },
    Revoked,
}

impl AppDataStatus {
    pub fn redacted_tag(&self) -> String {
        match self {
            Self::Absent => "absent".into(),
            Self::ValidEmpty { segment_count } => format!("valid_empty(segs={segment_count})"),
            Self::Valid {
                segment_count,
                decoded_len,
                ..
            } => format!("opaque({decoded_len}B,segs={segment_count},valid_b64)"),
            Self::Invalid { segment_count, .. } => format!("invalid(segs={segment_count})"),
            Self::Revoked => "revoked".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSnapshot {
    pub interface_id: String,
    pub origin: PacketOrigin,
    /// Internal canonical instance name (omitted from default redacted logs).
    pub instance_key: String,
    pub last_seen: Instant,
    pub state: PeerCapabilityState,
    pub srv_port: Option<u16>,
    pub ipv4_addrs: Vec<Ipv4Addr>,
    pub ipv6_addrs: Vec<Ipv6Addr>,
    pub app_data: AppDataStatus,
}

impl InstanceSnapshot {
    /// Safe redacted line for default logs: no IP, no instance name, no device name, no raw TXT.
    pub fn format_redacted(&self) -> String {
        format!(
            "iface={} origin={:?} state={:?} srv_port={} app_data={} a_count={} aaaa_count={}",
            self.interface_id,
            self.origin,
            self.state,
            self.srv_port.map_or_else(|| "-".into(), |p| p.to_string()),
            self.app_data.redacted_tag(),
            self.ipv4_addrs.len(),
            self.ipv6_addrs.len(),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct RrSetKey {
    interface_id: String,
    owner: DnsName,
    rtype: u16,
    rclass: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct RrEntryKey {
    set: RrSetKey,
    data: ParsedRecordData,
}

#[derive(Debug, Clone)]
struct CachedRr {
    last_seen: Instant,
    origin: PacketOrigin,
    expires_at: Instant,
    is_goodbye_grace: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CacheIngestStats {
    pub ignored_queries: usize,
    pub ignored_non_in_class: usize,
    pub records_added: usize,
    pub records_refreshed: usize,
    pub records_flushed: usize,
    pub records_marked_goodbye: usize,
    pub meta_lyra_type_enum_seen: usize,
    pub generic_dns_sd_seen: usize,
}

#[derive(Debug, Default)]
pub struct RecordLevelCache {
    records: BTreeMap<RrEntryKey, CachedRr>,
    /// Tracks TXT AppData explicitly marked revoked via goodbye while PTR stays alive.
    revoked_txt_instances: BTreeSet<(String, DnsName)>,
    /// Tracks generic DNS-SD service types seen via `_services._dns-sd._udp.local`.
    generic_service_types: BTreeSet<(String, DnsName)>,
    /// Tracks bare `_lyra-mdns._udp.local` type-enumeration PTRs (never upgraded to instances).
    lyra_type_enums: BTreeSet<String>,
}

impl RecordLevelCache {
    pub fn evict_expired(&mut self, now: Instant) -> usize {
        let before = self.records.len();
        self.records.retain(|_, v| v.expires_at > now);
        // Clean up revoked markers once no PTR remains for that instance.
        let active_instances: BTreeSet<(String, DnsName)> = self
            .records
            .keys()
            .filter_map(|k| match &k.data {
                ParsedRecordData::Ptr(target)
                    if k.set.owner.eq_service(LYRA_MDNS_SERVICE) && target.is_lyra_instance() =>
                {
                    Some((k.set.interface_id.clone(), target.canonical_lowercase()))
                }
                _ => None,
            })
            .collect();
        self.revoked_txt_instances
            .retain(|k| active_instances.contains(k));
        before - self.records.len()
    }

    /// Ingest one parsed DNS packet for `interface_id`.
    /// Order-independent: cache-flush sets are collected first, then all RRs
    /// in the batch are applied consistently.
    pub fn ingest(
        &mut self,
        interface_id: &str,
        origin: PacketOrigin,
        packet: &ParsedPacket,
        now: Instant,
    ) -> CacheIngestStats {
        let mut stats = CacheIngestStats::default();
        if !packet.is_response {
            stats.ignored_queries = 1;
            return stats;
        }
        self.evict_expired(now);

        let mut valid_recs: Vec<&DnsRecord> = Vec::with_capacity(packet.records.len());
        let mut flush_sets: BTreeSet<RrSetKey> = BTreeSet::new();

        for rec in &packet.records {
            if !rec.is_in_class() {
                stats.ignored_non_in_class += 1;
                continue;
            }
            let owner = rec.name.canonical_lowercase();
            // Track meta-enumeration PTRs strictly separately from device instances.
            if owner.eq_service(DNS_SD_META_SERVICE)
                && let ParsedRecordData::Ptr(target) = &rec.data
            {
                let canon_target = target.canonical_lowercase();
                if canon_target.eq_service(LYRA_MDNS_SERVICE) {
                    if rec.ttl > 0 {
                        self.lyra_type_enums.insert(interface_id.to_string());
                        stats.meta_lyra_type_enum_seen += 1;
                    } else {
                        self.lyra_type_enums.remove(interface_id);
                    }
                } else if rec.ttl > 0 {
                    self.generic_service_types
                        .insert((interface_id.to_string(), canon_target));
                    stats.generic_dns_sd_seen += 1;
                } else {
                    self.generic_service_types
                        .remove(&(interface_id.to_string(), canon_target));
                }
                continue;
            }

            if rec.is_cache_flush() && rec.ttl > 0 {
                flush_sets.insert(RrSetKey {
                    interface_id: interface_id.to_string(),
                    owner,
                    rtype: rec.rtype,
                    rclass: RR_CLASS_IN,
                });
            }
            valid_recs.push(rec);
        }

        // First flush older entries belonging to cache-flush RRSets (RFC 6762 §10.2).
        for set_key in &flush_sets {
            let incoming_data: BTreeSet<&ParsedRecordData> = valid_recs
                .iter()
                .filter(|r| {
                    r.ttl > 0
                        && r.rtype == set_key.rtype
                        && r.name.eq_ignore_ascii_case(&set_key.owner)
                })
                .map(|r| &r.data)
                .collect();
            let before = self.records.len();
            self.records.retain(|k, _| {
                if &k.set == set_key {
                    incoming_data.contains(&k.data)
                } else {
                    true
                }
            });
            stats.records_flushed += before - self.records.len();
        }

        // Apply every record with order-independent TTL & goodbye semantics.
        for rec in valid_recs {
            let owner = rec.name.canonical_lowercase();
            let set = RrSetKey {
                interface_id: interface_id.to_string(),
                owner: owner.clone(),
                rtype: rec.rtype,
                rclass: RR_CLASS_IN,
            };
            let entry_key = RrEntryKey {
                set: set.clone(),
                data: rec.data.clone(),
            };

            if rec.ttl == 0 {
                // RFC 6762 §10.1: apply 1s grace period on matching RR without deleting
                // sibling RRs of the same instance (e.g. TXT=0 keeps PTR=120 alive).
                if let Some(existing) = self.records.get_mut(&entry_key) {
                    existing.expires_at = (now + GOODBYE_GRACE).min(existing.expires_at);
                    existing.is_goodbye_grace = true;
                    stats.records_marked_goodbye += 1;
                }
                if rec.rtype == 16 && owner.is_lyra_instance() {
                    self.revoked_txt_instances
                        .insert((interface_id.to_string(), owner));
                }
                continue;
            }

            // TXT refresh with TTL > 0 clears prior revocation marker and replaces
            // previous TXT RR for this instance so invalid TXT overwrites valid TXT.
            if rec.rtype == 16 && owner.is_lyra_instance() {
                self.revoked_txt_instances
                    .remove(&(interface_id.to_string(), owner.clone()));
                let before = self.records.len();
                self.records
                    .retain(|k, _| !(k.set == set && k.data != rec.data));
                stats.records_flushed += before - self.records.len();
            }

            let expires_at = now + Duration::from_secs(u64::from(rec.ttl));
            if let Some(existing) = self.records.get_mut(&entry_key) {
                // Allow TTL shortening as well as extension (Q07).
                existing.last_seen = now;
                existing.expires_at = expires_at;
                existing.is_goodbye_grace = false;
                existing.origin = merge_origin(existing.origin, origin);
                stats.records_refreshed += 1;
            } else {
                self.records.insert(
                    entry_key,
                    CachedRr {
                        last_seen: now,
                        origin,
                        expires_at,
                        is_goodbye_grace: false,
                    },
                );
                stats.records_added += 1;
            }
        }

        stats
    }

    pub fn lyra_instances(&self, now: Instant) -> Vec<InstanceSnapshot> {
        // Group live PTRs pointing to concrete `<instance>._lyra-mdns._udp.local`.
        let mut instances: BTreeMap<(String, DnsName), PacketOrigin> = BTreeMap::new();
        for (key, val) in &self.records {
            if val.expires_at <= now {
                continue;
            }
            if key.set.owner.eq_service(LYRA_MDNS_SERVICE)
                && let ParsedRecordData::Ptr(target) = &key.data
                && target.is_lyra_instance()
            {
                let id = (key.set.interface_id.clone(), target.canonical_lowercase());
                instances
                    .entry(id)
                    .and_modify(|o| *o = merge_origin(*o, val.origin))
                    .or_insert(val.origin);
            }
        }

        let mut out = Vec::with_capacity(instances.len());
        for ((iface, inst), origin) in instances {
            let mut last_seen = None;
            let mut srv_port = None;
            let mut srv_target: Option<DnsName> = None;
            let mut app_data = AppDataStatus::Absent;

            if self
                .revoked_txt_instances
                .contains(&(iface.clone(), inst.clone()))
            {
                app_data = AppDataStatus::Revoked;
            }

            // Pick SRV & TXT strictly matching `(iface, inst)`.
            for (key, val) in &self.records {
                if val.expires_at <= now || key.set.interface_id != iface || key.set.owner != inst {
                    continue;
                }
                last_seen = Some(val.last_seen.max(last_seen.unwrap_or(val.last_seen)));
                match &key.data {
                    ParsedRecordData::Srv { port, target, .. } => {
                        srv_port = Some(*port);
                        srv_target = Some(target.canonical_lowercase());
                    }
                    ParsedRecordData::Txt(entries) => {
                        if val.is_goodbye_grace {
                            app_data = AppDataStatus::Revoked;
                        } else {
                            app_data = evaluate_txt_appdata(entries);
                        }
                    }
                    _ => {}
                }
            }

            let mut ipv4_addrs = Vec::new();
            let mut ipv6_addrs = Vec::new();
            if let Some(target) = &srv_target {
                for (key, val) in &self.records {
                    if val.expires_at <= now
                        || key.set.interface_id != iface
                        || &key.set.owner != target
                    {
                        continue;
                    }
                    match &key.data {
                        ParsedRecordData::A(ip) => ipv4_addrs.push(*ip),
                        ParsedRecordData::Aaaa(ip) => ipv6_addrs.push(*ip),
                        _ => {}
                    }
                }
            }

            let state = match &app_data {
                AppDataStatus::Valid { .. } => PeerCapabilityState::DeviceInformationAvailable,
                _ => PeerCapabilityState::ServiceDiscovered,
            };

            out.push(InstanceSnapshot {
                interface_id: iface.clone(),
                origin,
                instance_key: inst.to_lossy_dotted(),last_seen:last_seen.unwrap_or_else(||self.records.iter().filter(|(k,_)| k.set.interface_id==iface && matches!(&k.data,ParsedRecordData::Ptr(t) if t.canonical_lowercase()==inst)).map(|(_,v)|v.last_seen).max().unwrap_or(now)),
                state,
                srv_port,
                ipv4_addrs,
                ipv6_addrs,
                app_data,
            });
        }
        out
    }

    pub fn generic_dns_sd_count(&self) -> usize {
        self.generic_service_types.len()
    }

    pub fn lyra_type_enum_count(&self) -> usize {
        self.lyra_type_enums.len()
    }

    pub fn lyra_instance_count(&self, now: Instant) -> usize {
        self.lyra_instances(now).len()
    }
}

fn evaluate_txt_appdata(entries: &[crate::mdns::TxtEntry]) -> AppDataStatus {
    match join_appdata_txt_segments(entries) {
        Ok(None) => AppDataStatus::Absent,
        Ok(Some((segment_count, b64))) => {
            if b64.is_empty() {
                return AppDataStatus::ValidEmpty { segment_count };
            }
            match decode_base64_strict(&b64) {
                Ok(raw) => match decode_appdata(&raw) {
                    Ok(parsed) => AppDataStatus::Valid {
                        segment_count,
                        decoded_len: raw.len(),
                        parsed,
                    },
                    Err(err) => AppDataStatus::Invalid {
                        segment_count,
                        error: err,
                    },
                },
                Err(err) => AppDataStatus::Invalid {
                    segment_count,
                    error: err.into(),
                },
            }
        }
        Err(err) => AppDataStatus::Invalid {
            segment_count: 0,
            error: err,
        },
    }
}

fn merge_origin(a: PacketOrigin, b: PacketOrigin) -> PacketOrigin {
    match (a, b) {
        (PacketOrigin::LocalSelf, _) | (_, PacketOrigin::LocalSelf) => PacketOrigin::LocalSelf,
        (PacketOrigin::Remote, PacketOrigin::Remote) => PacketOrigin::Remote,
        _ => PacketOrigin::Unknown,
    }
}
