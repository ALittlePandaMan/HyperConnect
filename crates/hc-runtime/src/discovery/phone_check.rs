//! Manual tests against one real, consenting Xiaomi 14. No wildcard
//! endpoint, no automatic fallback to an unverified nearby device.
use super::*;
use mi_lan::features::mishare::{MiShare, TransferEvent, TransferTask};
use tokio::time::timeout;

pub(crate) mod lan_suite;

pub(super) async fn discover() -> DiscoveryUiSnapshot {
    let mut worker = DiscoveryWorker::start();
    let mut direct = std::env::var("HC_TEST_PHONE_LAN").ok().map(|v| {
        let address = v.parse::<Ipv4Addr>().expect("invalid private IPv4");
        tokio::spawn(direct_query(address))
    });
    let wait = std::env::var("HC_TEST_DISCOVERY_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(12)
        .clamp(4, 180);
    let end = Instant::now() + Duration::from_secs(wait);
    loop {
        tokio::time::sleep(Duration::from_millis(350)).await;
        worker.ensure_running();
        let mut snapshot = worker.snapshot();
        if direct.as_ref().is_some_and(|j| j.is_finished())
            && let Ok(Some(result)) = direct.take().unwrap().await
        {
            return result;
        }
        if Instant::now() >= end || !snapshot.routes.0.is_empty() {
            worker.stop();
            if let Some(job) = direct {
                job.abort()
            }
            if let Some(ip) = std::env::var("HC_TEST_PHONE_LAN")
                .ok()
                .and_then(|v| v.parse::<Ipv4Addr>().ok())
            {
                snapshot.routes.0.retain(|_, ep| ep.ip == ip);
            }
            println!(
                "discovery queries={} remote={} parse_errors={} send_errors={}",
                snapshot.queries,
                snapshot.remote_responses,
                snapshot.parse_errors,
                snapshot.send_failures
            );
            return snapshot;
        }
    }
}

// Only ask the explicitly specified local address for the Lyra service.
// The device must reply with a real PTR, AppData and consistent host address.
// Do not infer a KCP port from a default, ARP data or older discoveries.
async fn direct_query(ip: Ipv4Addr) -> Option<DiscoveryUiSnapshot> {
    let interfaces = enumerate_active_interfaces().ok()?;
    if interfaces.iter().any(|i| i.ipv4_addrs.contains(&ip)) {
        return None;
    }
    let Some((iface, local)) = interfaces
        .iter()
        .find_map(|i| mi_lan::discovery::choose_local(&i.ipv4_addrs, ip).map(|a| (i, a)))
    else {
        println!("direct_query=not_on_local_subnet");
        return None;
    };
    let sock = tokio::net::UdpSocket::bind((local, 0)).await.ok()?;
    sock.connect((ip, MDNS_PORT)).await.ok()?;
    let mut cache = RecordLevelCache::default();
    let mut observed = std::collections::BTreeMap::new();
    let start = Instant::now();
    let mut buf = vec![0; MAX_MDNS_PACKET_BYTES + 1];
    let mut snap = DiscoveryUiSnapshot {
        iface_count: 1,
        ..Default::default()
    };
    for tx in [701, 702, 703] {
        let ptr = build_ptr_query(tx, LYRA_MDNS_SERVICE, QueryMode::LegacyUnicastEphemeral).ok()?;
        sock.send(&ptr).await.ok()?;
        let until = tokio::time::Instant::now() + Duration::from_secs(2);
        for _ in 0..16 {
            let Ok(Ok(n)) = tokio::time::timeout_at(until, sock.recv(&mut buf)).await else {
                break;
            };
            let Ok(pkt) = parse_dns_packet(&buf[..n]) else {
                continue;
            };
            if !pkt.is_response || pkt.truncated || !(pkt.tx_id == tx || pkt.tx_id == 0) {
                continue;
            }
            let now = Instant::now();
            snap.remote_responses += 1;
            for record in &pkt.records {
                if record.ttl > 0
                    && record.name.is_lyra_instance()
                    && record.is_in_class()
                    && matches!(&record.data, hc_discovery::ParsedRecordData::Txt(_))
                {
                    observed.insert(
                        (
                            iface.id.clone(),
                            record.name.canonical_lowercase().to_lossy_dotted(),
                            ip,
                        ),
                        now,
                    );
                }
            }
            cache.ingest(&iface.id, PacketOrigin::Remote, &pkt, now);
            let instances = cache.lyra_instances(now);
            snap.peers = collect_peers(&instances, start);
            snap.routes.rebuild(
                &mut snap.peers,
                &instances,
                std::slice::from_ref(iface),
                &observed,
                mi_lan::discovery::choose_local,
            );
            if !snap.routes.0.is_empty() {
                println!("direct_query=resolved");
                return Some(snap);
            }
        }
    }
    println!("direct_query=unresolved replies={}", snap.remote_responses);
    None
}

struct Cancel(TransferTask);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel()
    }
}
fn phase(event: TransferEvent) -> &'static str {
    match event {
        TransferEvent::WaitingForPhone => "waiting_for_phone",
        TransferEvent::Offer(_) => "offered",
        TransferEvent::WaitingForIncoming => "listening",
        TransferEvent::Complete(_) => "complete",
        TransferEvent::Progress { .. } => "progress",
        TransferEvent::FileComplete(_) => "file_complete",
        TransferEvent::Preparing => "preparing",
        TransferEvent::Failed(_) => "failed",
        TransferEvent::Cancelled => "cancelled",
    }
}
fn error_kind(e: &anyhow::Error) -> &'static str {
    let s = format!("{e:#}").to_lowercase();
    [
        "denied",
        "declined",
        "cancel",
        "reject",
        "refused",
        "closed",
        "unsupported",
        "no service",
        "channel",
        "request",
        "disk",
        "bind",
        "timed out",
        "timeout",
        "auth",
        "handshake",
        "signature",
        "checksum",
        "hash",
    ]
    .into_iter()
    .find(|p| s.contains(p))
    .unwrap_or("other")
}
async fn transfer(
    task: TransferTask,
    seconds: u64,
) -> Option<mi_lan::features::mishare::TransferSummary> {
    let guard = Cancel(task);
    let mut rx = guard.0.subscribe();
    let result = timeout(Duration::from_secs(seconds), async {
        let wait = guard.0.wait();
        tokio::pin!(wait);
        let mut previous = "";
        loop {
            tokio::select! {
                result=&mut wait=>return result,
                Ok(event)=rx.recv()=>{
                    let step=phase(event);
                    if previous!=step{println!("transfer stage={step}");previous=step;}
                }
            }
        }
    })
    .await;
    match result {
        Ok(Ok(s)) => Some(s),
        Ok(Err(e)) => {
            println!("transfer error={}", error_kind(&e));
            None
        }
        Err(_) => {
            println!("transfer deadline_reached");
            None
        }
    }
}

// A round-trip can return only this single, fixed-size generated file.
// Never open arbitrary local files, accept unrelated offers or log offers.
pub(super) async fn roundtrip(session: &mi_lan::Session, return_only: bool) -> bool {
    use sha2::{Digest, Sha256};
    let mut events = session.events();
    let monitored = session.clone();
    let _monitor = tokio::spawn(async move {
        use mi_lan::session::SessionEvent;
        let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
        heartbeat.tick().await;
        loop {
            let event = tokio::select! {
                _ = heartbeat.tick() => {
                    println!("monitor link_open={}", !monitored.is_closed());
                    if monitored.is_closed() { break; }
                    continue;
                }
                event = events.recv() => match event {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        println!("monitor skipped_events");
                        continue;
                    }
                }
            };
            match event {
                SessionEvent::Disconnected(_) => {
                    println!("event=disconnected");
                    break;
                }
                SessionEvent::Failed { reason, .. } => {
                    println!("event=failed kind={}", error_kind(&anyhow::anyhow!(reason)))
                }
                SessionEvent::Phase(name) if name.starts_with("rx ") => {
                    println!("{name}");
                }
                SessionEvent::Phase(name) if name.contains("inbound") => {
                    let phase = [
                        "inbound LogicalSync",
                        "inbound QuickConnect cache",
                        "inbound QuickConnect included SDK",
                        "inbound P2P request stayed on LAN",
                        "responded to inbound SDK",
                        "inbound QuickConnect Logical",
                        "inbound Logical requested key reuse",
                        "inbound Logical accepted",
                        "inbound SDK",
                        "inbound unsupported service",
                        "inbound auth carried",
                        "inbound failure",
                        "inbound Service",
                        "unknown inbound",
                    ]
                    .into_iter()
                    .find(|p| name.starts_with(p))
                    .unwrap_or("inbound other");
                    let service = [
                        "miLyraShareTransfer",
                        "miShareBasic",
                        "miLyraShare",
                        "universalClipboard",
                        "RecentApps",
                        "NotificationTrans",
                        "networking",
                        "mishare",
                        "MiShare",
                        "mirror",
                    ]
                    .into_iter()
                    .find(|k| name.contains(k))
                    .unwrap_or("-");
                    println!("stage={phase} service={service}");
                    if phase == "inbound failure" {
                        println!("failure={}", error_kind(&anyhow::anyhow!(name)));
                    }
                }
                _ => {}
            }
        }
    });
    if session.account().verified_device().is_none() {
        return false;
    }
    let tmp = tempfile::tempdir().unwrap();
    let id = hc_storage::new_id();
    let tag = if return_only {
        std::env::var("HC_TEST_TAG").expect("prior transfer tag")
    } else {
        id[..8].to_string()
    };
    assert!(tag.len() == 8 && tag.bytes().all(|b| b.is_ascii_hexdigit()));
    let name = format!("HC-RS-test-{tag}.txt");
    let bytes = format!("HyperConnect-RS / Xiaomi 14\r\nWireless round trip {id:0>39}\r\n");
    let path = tmp.path().join(&name);
    let digest_file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/interoperability/pairing-644")
        .join(format!("roundtrip-{tag}.sha256"));
    if !return_only {
        std::fs::create_dir_all(digest_file.parent().unwrap()).unwrap();
        assert_eq!(bytes.len(), 90);
        std::fs::write(&path, bytes.as_bytes()).unwrap();
        std::fs::write(
            &digest_file,
            format!("{:X}", Sha256::digest(bytes.as_bytes())),
        )
        .unwrap();
    }
    let expected = std::fs::read_to_string(&digest_file).unwrap();
    let directory = tmp.path().join("return");
    std::fs::create_dir_all(&directory).unwrap();
    let client = MiShare::new(session.clone(), crate::computer_name());
    // IDs are decimal u128s. Their length varies; never derive a prior
    // return length from a newly generated ID.
    let len = if return_only {
        std::env::var("HC_TEST_BYTES")
            .ok()
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|v| (1..=512).contains(v))
            .expect("original fixture byte count required")
    } else {
        bytes.len() as u64
    };
    let offer_name = name.clone();
    let receiver = Cancel(client.receive_files_with_confirm(
        directory.clone(),
        true,
        Some(Arc::new(move |batch| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let ok = batch.len() == 1 && batch[0].name == offer_name && batch[0].size == len;
            println!("return_offer matches_generated_file={ok}");
            let _ = tx.send(ok);
            rx
        })),
    ));
    println!("test_file={name} bytes={len}");
    if !return_only {
        let Some(sent) = transfer(client.send_files(vec![path]), 90).await else {
            return false;
        };
        if sent.files.len() != 1 || sent.bytes != len {
            return false;
        }
        println!("outbound=receipt_accepted awaiting_same_file=true");
    }
    println!("inbound=ready");
    let Some(recv) = transfer(receiver.0.clone(), 480).await else {
        return false;
    };
    if recv.files.len() != 1 || recv.bytes != len || recv.files[0].path != directory.join(name) {
        return false;
    }
    let verified = std::fs::read(&recv.files[0].path)
        .is_ok_and(|v| format!("{:X}", Sha256::digest(&v)) == expected.trim());
    println!("inbound=complete same_bytes={verified}");
    verified
}
