use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use hc_core::PeerCapabilityState;
use hc_discovery::cache::classify_packet_origin;
use hc_discovery::{
    AppDataStatus, DNS_SD_META_SERVICE, LYRA_MDNS_SERVICE, PacketOrigin, ParseError, QueryMode,
    RecordLevelCache, build_ptr_query, encode_dns_name, parse_dns_packet,
    split_appdata_txt_segments,
};

#[test]
fn only_real_mi_connect_browses_prompt_discovery() {
    let mut query = build_ptr_query(0, LYRA_MDNS_SERVICE, QueryMode::Qm5353).unwrap();
    assert!(!parse_dns_packet(&query).unwrap().queries_mi_connect);
    let browse = build_ptr_query(0, "_MI-connect._udp.local.", QueryMode::Qu5353).unwrap();
    assert!(parse_dns_packet(&browse).unwrap().queries_mi_connect);
    query[5] = 2;
    query.extend_from_slice(&browse[12..]);
    assert!(parse_dns_packet(&query).unwrap().queries_mi_connect);
    query[2] = 0x84;
    assert!(!parse_dns_packet(&query).unwrap().queries_mi_connect);
    query[2] = 0;
    *query.last_mut().unwrap() = 3;
    assert!(!parse_dns_packet(&query).unwrap().queries_mi_connect);
    query.pop();
    assert_eq!(parse_dns_packet(&query), Err(ParseError::QuestionTruncated));
}

fn push_resp_header(buf: &mut Vec<u8>, an: u16) {
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0x8400u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&an.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
}

fn push_rr(buf: &mut Vec<u8>, name: &str, rtype: u16, class: u16, ttl: u32, rdata: &[u8]) {
    encode_dns_name(name, buf).unwrap();
    buf.extend_from_slice(&rtype.to_be_bytes());
    buf.extend_from_slice(&class.to_be_bytes());
    buf.extend_from_slice(&ttl.to_be_bytes());
    buf.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    buf.extend_from_slice(rdata);
}

fn ptr_rdata(target: &str) -> Vec<u8> {
    let mut r = Vec::new();
    encode_dns_name(target, &mut r).unwrap();
    r
}

fn srv_rdata(port: u16, target: &str) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend_from_slice(&0u16.to_be_bytes());
    r.extend_from_slice(&0u16.to_be_bytes());
    r.extend_from_slice(&port.to_be_bytes());
    encode_dns_name(target, &mut r).unwrap();
    r
}

fn txt_rdata(entries: &[&[u8]]) -> Vec<u8> {
    let mut r = Vec::new();
    for e in entries {
        r.push(e.len() as u8);
        r.extend_from_slice(e);
    }
    r
}

#[test]
fn q01_three_query_modes_encode_tx_id_and_qu_bit() {
    let qm = build_ptr_query(42, LYRA_MDNS_SERVICE, QueryMode::Qm5353).unwrap();
    let qu = build_ptr_query(42, LYRA_MDNS_SERVICE, QueryMode::Qu5353).unwrap();
    let legacy = build_ptr_query(42, LYRA_MDNS_SERVICE, QueryMode::LegacyUnicastEphemeral).unwrap();

    assert_eq!(u16::from_be_bytes([qm[0], qm[1]]), 0);
    assert_eq!(&qm[qm.len() - 2..], &0x0001u16.to_be_bytes());

    assert_eq!(u16::from_be_bytes([qu[0], qu[1]]), 0);
    assert_eq!(&qu[qu.len() - 2..], &0x8001u16.to_be_bytes());

    assert_eq!(u16::from_be_bytes([legacy[0], legacy[1]]), 42);
    assert_eq!(&legacy[legacy.len() - 2..], &0x0001u16.to_be_bytes());

    // Ingest MUST ignore query packets directly.
    let parsed_q = parse_dns_packet(&qm).unwrap();
    let mut cache = RecordLevelCache::default();
    let stats = cache.ingest("if1", PacketOrigin::Remote, &parsed_q, Instant::now());
    assert_eq!(stats.ignored_queries, 1);
    assert_eq!(cache.lyra_instance_count(Instant::now()), 0);
}

#[test]
fn q03_segmented_144_and_145_byte_appdata_roundtrip_inside_single_txt_rr() {
    let mut payload_145 = vec![0x00, 0x00, 0x01, 0x01, 0x02, 0x03, 0x04];
    payload_145.push(2);
    payload_145.push(136);
    payload_145.extend(std::iter::repeat_n(b'A', 136));
    assert_eq!(payload_145.len(), 145);

    let segs = split_appdata_txt_segments(&payload_145).unwrap();
    assert_eq!(segs.len(), 2);
    let raw_slices: Vec<&[u8]> = segs.iter().map(|s| s.raw.as_slice()).collect();

    let inst = "SEG1._lyra-mdns._udp.local";
    let mut pkt = Vec::new();
    push_resp_header(&mut pkt, 2);
    push_rr(&mut pkt, LYRA_MDNS_SERVICE, 12, 1, 120, &ptr_rdata(inst));
    push_rr(&mut pkt, inst, 16, 0x8001, 120, &txt_rdata(&raw_slices));

    let parsed = parse_dns_packet(&pkt).unwrap();
    let mut cache = RecordLevelCache::default();
    let now = Instant::now();
    cache.ingest("if1", PacketOrigin::Remote, &parsed, now);
    let list = cache.lyra_instances(now);
    assert_eq!(list.len(), 1);
    assert_eq!(
        list[0].state,
        PeerCapabilityState::DeviceInformationAvailable
    );
    match &list[0].app_data {
        AppDataStatus::Valid {
            segment_count,
            decoded_len,
            ..
        } => {
            assert_eq!(*segment_count, 2);
            assert_eq!(*decoded_len, 145);
        }
        other => panic!("expected Valid segmented AppData, got {other:?}"),
    }
}

#[test]
fn q04_meta_type_ptr_non_in_and_generic_ipp_are_not_instances() {
    let mut pkt = Vec::new();
    push_resp_header(&mut pkt, 3);
    push_rr(
        &mut pkt,
        DNS_SD_META_SERVICE,
        12,
        1,
        120,
        &ptr_rdata("_ipp._tcp.local"),
    );
    push_rr(
        &mut pkt,
        DNS_SD_META_SERVICE,
        12,
        1,
        120,
        &ptr_rdata(LYRA_MDNS_SERVICE),
    );
    // Non-IN class (CH = 3) must be ignored.
    push_rr(
        &mut pkt,
        LYRA_MDNS_SERVICE,
        12,
        3,
        120,
        &ptr_rdata("WRONG._lyra-mdns._udp.local"),
    );

    let parsed = parse_dns_packet(&pkt).unwrap();
    let mut cache = RecordLevelCache::default();
    let now = Instant::now();
    let stats = cache.ingest("if1", PacketOrigin::Remote, &parsed, now);
    assert_eq!(stats.generic_dns_sd_seen, 1);
    assert_eq!(stats.meta_lyra_type_enum_seen, 1);
    assert_eq!(stats.ignored_non_in_class, 1);
    assert_eq!(cache.lyra_instance_count(now), 0);
    assert_eq!(cache.lyra_type_enum_count(), 1);
    assert_eq!(cache.generic_dns_sd_count(), 1);
}

#[test]
fn q05_local_self_vs_remote_and_interface_isolation() {
    let local = vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))];
    assert_eq!(
        classify_packet_origin(Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10))), &local),
        PacketOrigin::LocalSelf
    );
    assert_eq!(
        classify_packet_origin(Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 99))), &local),
        PacketOrigin::Remote
    );
    assert_eq!(classify_packet_origin(None, &local), PacketOrigin::Unknown);

    let inst = "SAME._lyra-mdns._udp.local";
    let mut pkt = Vec::new();
    push_resp_header(&mut pkt, 1);
    push_rr(&mut pkt, LYRA_MDNS_SERVICE, 12, 1, 120, &ptr_rdata(inst));
    let parsed = parse_dns_packet(&pkt).unwrap();

    let mut cache = RecordLevelCache::default();
    let now = Instant::now();
    cache.ingest("ifA", PacketOrigin::LocalSelf, &parsed, now);
    cache.ingest("ifB", PacketOrigin::Remote, &parsed, now);
    let list = cache.lyra_instances(now);
    assert_eq!(list.len(), 2);
    assert!(
        list.iter()
            .any(|x| x.interface_id == "ifA" && x.origin == PacketOrigin::LocalSelf)
    );
    assert!(
        list.iter()
            .any(|x| x.interface_id == "ifB" && x.origin == PacketOrigin::Remote)
    );
}

#[test]
fn q07_q08_two_instances_invalid_refresh_ttl_shortening_and_order_independence() {
    let now = Instant::now();
    let valid_raw = vec![0x00, 0x00, 0x01, 1, 2, 3, 4];
    let valid_seg = split_appdata_txt_segments(&valid_raw).unwrap();
    let inst_a = "A._lyra-mdns._udp.local";
    let inst_b = "B._lyra-mdns._udp.local";

    // Packet with two distinct instances and distinct SRV/A targets.
    let mut two_pkt = Vec::new();
    push_resp_header(&mut two_pkt, 8);
    push_rr(
        &mut two_pkt,
        LYRA_MDNS_SERVICE,
        12,
        1,
        120,
        &ptr_rdata(inst_a),
    );
    push_rr(
        &mut two_pkt,
        inst_a,
        33,
        0x8001,
        120,
        &srv_rdata(1111, "host-a.local"),
    );
    push_rr(
        &mut two_pkt,
        "host-a.local",
        1,
        0x8001,
        120,
        &[192, 0, 2, 1],
    );
    push_rr(
        &mut two_pkt,
        inst_a,
        16,
        0x8001,
        120,
        &txt_rdata(&[valid_seg[0].raw.as_slice()]),
    );
    push_rr(
        &mut two_pkt,
        LYRA_MDNS_SERVICE,
        12,
        1,
        120,
        &ptr_rdata(inst_b),
    );
    push_rr(
        &mut two_pkt,
        inst_b,
        33,
        0x8001,
        120,
        &srv_rdata(2222, "host-b.local"),
    );
    push_rr(
        &mut two_pkt,
        "host-b.local",
        1,
        0x8001,
        120,
        &[192, 0, 2, 2],
    );
    push_rr(
        &mut two_pkt,
        inst_b,
        16,
        0x8001,
        120,
        &txt_rdata(&[b"AppData=Zg==!"]),
    );

    let mut cache = RecordLevelCache::default();
    cache.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&two_pkt).unwrap(),
        now,
    );
    let list = cache.lyra_instances(now);
    assert_eq!(list.len(), 2);
    let a = list.iter().find(|x| x.srv_port == Some(1111)).unwrap();
    let b = list.iter().find(|x| x.srv_port == Some(2222)).unwrap();
    assert_eq!(a.ipv4_addrs, vec![Ipv4Addr::new(192, 0, 2, 1)]);
    assert_eq!(b.ipv4_addrs, vec![Ipv4Addr::new(192, 0, 2, 2)]);
    assert!(matches!(a.app_data, AppDataStatus::Valid { .. }));
    assert!(matches!(b.app_data, AppDataStatus::Invalid { .. }));

    // Refreshing valid inst_a with invalid AppData MUST clear previous Valid.
    let mut bad_refresh = Vec::new();
    push_resp_header(&mut bad_refresh, 1);
    push_rr(
        &mut bad_refresh,
        inst_a,
        16,
        0x8001,
        120,
        &txt_rdata(&[b"AppData=A==="]),
    );
    cache.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&bad_refresh).unwrap(),
        now + Duration::from_secs(1),
    );
    let a2 = cache
        .lyra_instances(now + Duration::from_secs(1))
        .into_iter()
        .find(|x| x.srv_port == Some(1111))
        .unwrap();
    assert!(matches!(a2.app_data, AppDataStatus::Invalid { .. }));

    // TTL shortening: refresh PTR from 120s down to 5s.
    let mut short_ptr = Vec::new();
    push_resp_header(&mut short_ptr, 1);
    push_rr(
        &mut short_ptr,
        LYRA_MDNS_SERVICE,
        12,
        1,
        5,
        &ptr_rdata(inst_a),
    );
    cache.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&short_ptr).unwrap(),
        now + Duration::from_secs(2),
    );
    let list_after = cache.lyra_instances(now + Duration::from_secs(8));
    assert!(list_after.iter().all(|x| x.srv_port != Some(1111)));

    // Order independence for PTR=120 + TXT=0 goodbye (TXT revoked, PTR stays alive).
    let mut ord1 = Vec::new();
    push_resp_header(&mut ord1, 2);
    push_rr(&mut ord1, LYRA_MDNS_SERVICE, 12, 1, 120, &ptr_rdata(inst_b));
    push_rr(
        &mut ord1,
        inst_b,
        16,
        0x8001,
        0,
        &txt_rdata(&[b"AppData=Zg==!"]),
    );

    let mut ord2 = Vec::new();
    push_resp_header(&mut ord2, 2);
    push_rr(
        &mut ord2,
        inst_b,
        16,
        0x8001,
        0,
        &txt_rdata(&[b"AppData=Zg==!"]),
    );
    push_rr(&mut ord2, LYRA_MDNS_SERVICE, 12, 1, 120, &ptr_rdata(inst_b));

    let mut c1 = RecordLevelCache::default();
    let mut c2 = RecordLevelCache::default();
    c1.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&ord1).unwrap(),
        now,
    );
    c2.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&ord2).unwrap(),
        now,
    );
    assert_eq!(c1.lyra_instances(now), c2.lyra_instances(now));
    assert!(matches!(
        c1.lyra_instances(now)[0].app_data,
        AppDataStatus::Revoked
    ));

    // Goodbye grace window: re-announcement within 1s keeps PTR alive.
    let mut bye = Vec::new();
    push_resp_header(&mut bye, 1);
    push_rr(&mut bye, LYRA_MDNS_SERVICE, 12, 1, 0, &ptr_rdata(inst_b));
    c1.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&bye).unwrap(),
        now + Duration::from_secs(1),
    );
    assert_eq!(c1.lyra_instance_count(now + Duration::from_millis(1500)), 1);
    let mut renew = Vec::new();
    push_resp_header(&mut renew, 1);
    push_rr(&mut renew, LYRA_MDNS_SERVICE, 12, 1, 60, &ptr_rdata(inst_b));
    c1.ingest(
        "if1",
        PacketOrigin::Remote,
        &parse_dns_packet(&renew).unwrap(),
        now + Duration::from_millis(1600),
    );
    assert_eq!(c1.lyra_instance_count(now + Duration::from_secs(5)), 1);
}

#[test]
fn q09_rejects_trailing_bytes_and_malformed_known_rr_lengths() {
    // PTR with 1 trailing byte inside RDATA
    let mut trailing = Vec::new();
    push_resp_header(&mut trailing, 1);
    let mut r = ptr_rdata("X._lyra-mdns._udp.local");
    r.push(0x99);
    push_rr(&mut trailing, LYRA_MDNS_SERVICE, 12, 1, 60, &r);
    assert_eq!(
        parse_dns_packet(&trailing),
        Err(ParseError::TrailingRdataBytes { trailing: 1 })
    );

    // A record with wrong length (3 instead of 4) must error, not skip as unknown.
    let mut bad_a = Vec::new();
    push_resp_header(&mut bad_a, 1);
    push_rr(&mut bad_a, "host.local", 1, 1, 60, &[1, 2, 3]);
    assert_eq!(
        parse_dns_packet(&bad_a),
        Err(ParseError::MalformedRecordLength { rtype: 1, rdlen: 3 })
    );

    // Compression pointer loop pointing to itself at offset 12.
    let mut loop_pkt = Vec::new();
    push_resp_header(&mut loop_pkt, 1);
    loop_pkt.extend_from_slice(&[
        0xC0, 0x0C, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4,
    ]);
    assert!(parse_dns_packet(&loop_pkt).is_err());

    // Compression pointer jumping forward past end / non-backward offset.
    let mut fwd_pkt = Vec::new();
    push_resp_header(&mut fwd_pkt, 1);
    fwd_pkt.extend_from_slice(&[
        0xC0, 0x20, 0x00, 0x01, 0x00, 0x01, 0, 0, 0, 60, 0, 4, 1, 2, 3, 4,
    ]);
    assert!(parse_dns_packet(&fwd_pkt).is_err());
}
