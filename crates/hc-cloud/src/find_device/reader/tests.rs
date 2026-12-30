//! Synthetic response fixtures only. No network, accounts or device actions.
use super::*;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const OWNER: &str = "83746005227227011409";

fn row(id: &str, time: u64) -> Value {
    json!({"userId":OWNER,"fid":id,"isSelfDevice":true,"showInPage":true,
    "status":2,"deviceCategory":"phone","isLocating":false,
    "componentModelInfo":{"0":{"modelName":{"zhCN":r#"{"modelName":"型号","deviceName":"同名"}"#}}},
    "componentList":[
        {"componentId":4,"online":false,"supportCmds":[7],
            "batteryInfo":{"level":47,"charging":false,"clientUpdateTime":10},
            "locationList":[{"clientUpdateTime":1,"gpsInfoTransformed":[{"latitude":1,"longitude":2}]}]},
        {"componentId":6,"online":true,"supportCmds":[6,34],
            "batteryInfo":{"level":54,"charging":true,"clientUpdateTime":11},
            "locationList":[{"clientUpdateTime":time,"gpsInfoTransformed":[
                {"latitude":3,"longitude":4,"coordinateType":"unspecified"},
                {"latitude":5,"longitude":6,"coordinateType":"autonavi","accuracy":10}
            ]}]}
    ]})
}
fn ok(data: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"code":0,"ts":5,"data":data})).unwrap()
}
fn page(devices: Vec<Value>, more: Option<&str>) -> Vec<u8> {
    ok(json!({"deviceList":devices,"familyInfo":[{}],"hasMore":more.is_some(),"nextToken":more}))
}

#[derive(Default)]
struct Calls {
    pages: Vec<Option<String>>,
    targets: Vec<(String, String)>,
    status: Vec<bool>,
    deadlines: Vec<Instant>,
    sounds: Vec<(String, u32, Sound)>,
}
struct Source {
    generation: Uuid,
    owner: &'static str,
    expiry: Instant,
    verify: Option<bool>,
    calls: Rc<RefCell<Calls>>,
    replies: VecDeque<Vec<u8>>,
    switch: bool,
    timeout: bool,
}
impl Source {
    fn new(replies: Vec<Vec<u8>>) -> Self {
        Self {
            generation: Uuid::new_v4(),
            owner: OWNER,
            expiry: Instant::now() + Duration::from_secs(60),
            verify: Some(false),
            calls: Default::default(),
            replies: replies.into(),
            switch: false,
            timeout: false,
        }
    }
    fn reply(&mut self) -> Result<Vec<u8>> {
        if self.switch {
            self.generation = Uuid::new_v4();
        }
        self.replies.pop_front().ok_or(FindError::Service)
    }
}
impl FindSource for Source {
    fn access(&self) -> Result<Access<'_>> {
        Ok(Access {
            owner: self.owner,
            generation: self.generation,
            expires_at: self.expiry,
            verification_required: self.verify,
        })
    }
    fn list(&mut self, next: Option<&str>) -> Result<Vec<u8>> {
        self.calls.borrow_mut().pages.push(next.map(String::from));
        self.reply()
    }
    fn status(
        &mut self,
        target_user: &str,
        fid: &str,
        refresh: bool,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        self.calls
            .borrow_mut()
            .targets
            .push((target_user.into(), fid.into()));
        self.calls.borrow_mut().status.push(refresh);
        self.calls.borrow_mut().deadlines.push(deadline);
        self.reply()
    }
    fn sound(&mut self, target_user: &str, fid: &str, component: u32, action: Sound) -> Result<()> {
        self.calls
            .borrow_mut()
            .targets
            .push((target_user.into(), fid.into()));
        self.calls
            .borrow_mut()
            .sounds
            .push((fid.to_owned(), component, action));
        if self.timeout {
            Err(FindError::Timeout)
        } else {
            Ok(())
        }
    }
}

fn device_page_row(id: &str, user: &str) -> Value {
    let mut device = row(id, 42);
    device["userId"] = json!(user);
    device["showInPage"] = json!("DEVICE");
    device
}

#[test]
fn device_page_uses_explicit_self_claims_and_keeps_the_service_route() {
    let mine = device_page_row("phone", "find-user_A");
    let mut family = device_page_row("family", "find-user_B");
    family["isSelfDevice"] = json!(false);
    family["componentList"] = json!("not parsed");
    let mut other_page = device_page_row("other", "find-user_A");
    other_page["showInPage"] = json!("FAMILY");
    let mut unknown = device_page_row("unknown", "find-user_B");
    unknown.as_object_mut().unwrap().remove("isSelfDevice");
    let mut ambiguous = device_page_row("no-page", "find-user_B");
    ambiguous["showInPage"] = json!(true);
    let source = Source::new(vec![
        page(
            vec![family, other_page, unknown, ambiguous, mine.clone()],
            Some("next"),
        ),
        page(vec![device_page_row("buds", "find-user_A")], None),
        ok(mine),
    ]);
    let calls = source.calls.clone();
    let mut reader = FindReader::new(source).unwrap();
    reader.reload().unwrap();
    let devices = reader.devices().unwrap();
    assert_eq!(devices.len(), 2);
    assert!(devices[0].location.is_some());
    let key = devices[0].handle();
    assert!(calls.borrow().targets.is_empty());
    assert_eq!(reader.owner, OWNER);
    let prompt = reader.prepare_sound(key, Sound::Ring).unwrap();
    assert!(calls.borrow().sounds.is_empty());
    reader.confirm_sound(prompt).unwrap();
    assert_eq!(
        calls.borrow().targets,
        vec![(String::from("find-user_A"), String::from("phone")); 2]
    );
}

#[test]
fn device_page_rejects_mismatched_numbers_and_unusable_identifiers() {
    for other in ["123456", "409", "1e5", "fake\nowner", "", "  "] {
        let (list, _) =
            response::list(&page(vec![device_page_row("x", other)], None), OWNER).unwrap();
        assert!(list.is_empty());
    }
    let mut numeric = device_page_row("x", OWNER);
    numeric["showInPage"] = json!("device");
    assert_eq!(
        response::list(&page(vec![numeric], None), OWNER)
            .unwrap()
            .0
            .len(),
        1
    );
}

#[test]
fn conflicting_routes_do_not_authorize_commands() {
    let first = device_page_row("x", "find-user_A");
    let different = device_page_row("x", "find-user_B");
    let source = Source::new(vec![
        page(vec![first.clone()], None),
        ok(different),
        page(vec![first], Some("next")),
        page(vec![device_page_row("y", "find-user_B")], None),
    ]);
    let calls = source.calls.clone();
    let mut reader = FindReader::new(source).unwrap();
    reader.reload().unwrap();
    let key = reader.devices().unwrap()[0].handle();
    assert!(matches!(
        reader.prepare_sound(key, Sound::Ring),
        Err(FindError::StaleTarget)
    ));
    assert!(reader.devices().unwrap().is_empty());
    assert_eq!(reader.reload(), Err(FindError::Incomplete));
    assert!(reader.devices().unwrap().is_empty() && calls.borrow().sounds.is_empty());
}

#[test]
fn exact_principal_and_visible_devices_only_across_pages() {
    let mut other = row("family", 55);
    other["userId"] = json!("11111005227227011409");
    other["componentList"] = json!("never decode this");
    let mut hidden = row("hidden", 1);
    hidden["showInPage"] = json!(false);
    let mut unverified = row("unknown", 1);
    unverified["userId"] = Value::Null;
    let mut not_self = row("not mine", 1);
    not_self["isSelfDevice"] = json!(false);
    let a = page(
        vec![other, unverified, hidden, not_self, row("a", 32)],
        Some("continue"),
    );
    let b = page(vec![row("b", 9)], None);
    let source = Source::new(vec![a, b]);
    let calls = source.calls.clone();
    let mut r = FindReader::new(source).unwrap();
    r.reload().unwrap();
    let list = r.devices().unwrap();
    assert_eq!(calls.borrow().pages, [None, Some("continue".into())]);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, list[1].name);
    assert_ne!(list[0].handle(), list[1].handle());
    let d = &list[0];
    assert_eq!(d.online, Some(true));
    assert_eq!(d.status.as_deref(), Some("2"));
    assert_eq!(d.name.as_deref(), Some("同名"));
    assert_eq!(d.model.as_deref(), Some("型号"));
    assert_eq!(d.updated, Some(5));
    assert_eq!(d.battery.as_ref().unwrap().level, Some(54));
    let fix = d.location.as_ref().unwrap();
    assert_eq!(
        (fix.latitude, fix.longitude, fix.client_update_time),
        (5., 6., 32)
    );
    assert_eq!(fix.coordinate_type.as_deref(), Some("autonavi"));
    assert!(d.supports_refresh() && d.supports_sound(Sound::Stop) && d.supports_sound(Sound::Ring));
}

#[test]
fn never_publish_partial_duplicate_or_looping_lists() {
    let first = page(vec![row("a", 2)], Some("c"));
    for bad in [
        page(vec![], Some("c")),
        page(vec![row("a", 3)], None),
        ok(json!({"deviceList":[],"hasMore":true})),
        br#"{"code":0,"data":{}}"#.to_vec(),
    ] {
        let mut r = FindReader::new(Source::new(vec![
            page(vec![row("old", 1)], None),
            first.clone(),
            bad,
        ]))
        .unwrap();
        r.reload().unwrap();
        assert!(r.reload().is_err());
        assert!(r.devices().unwrap().is_empty());
    }
    let mut r = FindReader::new(Source::new(
        (1..=20)
            .map(|n| page(vec![], Some(&n.to_string())))
            .collect(),
    ))
    .unwrap();
    assert_eq!(r.reload(), Err(FindError::Incomplete));
}

#[test]
fn nullable_component_data_keeps_other_devices_and_never_grants_commands() {
    let mut offline = row("offline", 1);
    offline["componentModelInfo"] = Value::Null;
    offline["componentList"] = json!([
        {"componentId":0, "supportCmds":null, "locationList":null},
        {"componentId":1, "locationList":[{"clientUpdateTime":1, "gpsInfoTransformed":null}]}
    ]);
    let mut bare = row("bare", 1);
    bare["componentList"] = Value::Null;
    let bytes = page(vec![row("phone", 2), offline, bare], None);
    let (devices, _) = response::list(&bytes, OWNER).unwrap();
    assert_eq!(devices.len(), 3);
    assert!(devices[0].location.is_some() && devices[0].supports_refresh());
    for d in &devices[1..] {
        assert!(d.location.is_none());
        assert!(!d.supports_refresh() && !d.supports_sound(Sound::Ring));
    }
    let mut malformed = row("malformed", 1);
    malformed["componentList"][0]["supportCmds"] = json!("6");
    assert!(response::list(&page(vec![malformed], None), OWNER).is_err());
}

#[test]
fn omit_missing_positions_and_reject_invalid_measurements() {
    let mut v = row("x", 2);
    v["componentList"] = json!([]);
    let d = response::status(&ok(v), OWNER, "x").unwrap();
    assert!(d.location.is_none() && d.online.is_none() && d.battery.is_none());
    for (key, value) in [("latitude", 91.), ("longitude", -181.), ("accuracy", -0.1)] {
        let mut v = row("x", 2);
        v["componentList"][1]["locationList"][0]["gpsInfoTransformed"][1][key] = json!(value);
        assert!(matches!(
            response::status(&ok(v), OWNER, "x"),
            Err(FindError::Invalid)
        ));
    }
    let mut duplicate = row("x", 2);
    duplicate["componentList"][1]["componentId"] = json!(4);
    assert!(response::status(&ok(duplicate), OWNER, "x").is_err());
    assert!(response::status(&vec![0; response::MAX_BODY + 1], OWNER, "x").is_err());
}

#[test]
fn incomplete_expired_or_changed_access_never_releases_a_list() {
    for verify in [None, Some(true)] {
        let mut s = Source::new(vec![]);
        s.verify = verify;
        assert!(matches!(FindReader::new(s), Err(FindError::Verification)));
    }
    let mut suffix = Source::new(vec![]);
    suffix.owner = "409";
    assert!(matches!(FindReader::new(suffix), Err(FindError::NoAccess)));
    let mut expired = Source::new(vec![]);
    expired.expiry = Instant::now();
    assert!(matches!(FindReader::new(expired), Err(FindError::Expired)));
    let mut s = Source::new(vec![page(vec![row("x", 12)], None)]);
    s.switch = true;
    let mut r = FindReader::new(s).unwrap();
    assert_eq!(r.reload(), Err(FindError::Expired));
    assert!(r.devices().is_err());
    let mut r = FindReader::new(Source::new(vec![
        page(vec![row("x", 12)], None),
        br#"{"code":11009}"#.to_vec(),
    ]))
    .unwrap();
    r.reload().unwrap();
    let id = r.devices().unwrap()[0].handle();
    assert_eq!(r.status(id), Err(FindError::Verification));
    assert!(r.devices().is_err());
}

#[test]
fn status_and_refresh_cannot_change_device_or_owner() {
    for target in [row("other", 15), {
        let mut t = row("x", 15);
        t["userId"] = json!("123456");
        t
    }] {
        let mut r =
            FindReader::new(Source::new(vec![page(vec![row("x", 1)], None), ok(target)])).unwrap();
        r.reload().unwrap();
        let id = r.devices().unwrap()[0].handle();
        assert!(matches!(
            r.refresh_location(id),
            Err(FindError::StaleTarget)
        ));
        assert!(r.devices().unwrap().is_empty());
    }
}

#[test]
fn refresh_once_and_report_only_a_newer_fix() {
    let first = page(vec![row("x", 15)], None);
    let s = Source::new(vec![
        first,
        ok(row("x", 12)),
        ok(row("x", 15)),
        ok(row("x", 16)),
    ]);
    let calls = s.calls.clone();
    let mut r = FindReader::new(s).unwrap();
    r.reload().unwrap();
    let id = r.devices().unwrap()[0].handle();
    assert!(matches!(
        r.refresh_location(id),
        Ok(LocationResult::NoChange)
    ));
    assert_eq!(
        r.devices().unwrap()[0]
            .location
            .as_ref()
            .unwrap()
            .client_update_time,
        15
    );
    assert!(matches!(
        r.refresh_location(id),
        Ok(LocationResult::NoChange)
    ));
    assert!(matches!(
        r.refresh_location(id),
        Ok(LocationResult::NewSample)
    ));
    assert_eq!(calls.borrow().status, [true, true, true]);
}

#[test]
fn ring_stop_and_superseded_prompts_are_independent() {
    let list = page(vec![row("a", 5), row("b", 5)], None);
    let s = Source::new(vec![
        list.clone(),
        ok(row("b", 5)),
        ok(row("a", 5)),
        ok(row("b", 5)),
        ok(row("b", 5)),
        list,
    ]);
    let calls = s.calls.clone();
    let mut r = FindReader::new(s).unwrap();
    r.reload().unwrap();
    let a = r.devices().unwrap()[0].handle();
    let b = r.devices().unwrap()[1].handle();
    let old = r.prepare_sound(b, Sound::Ring).unwrap();
    let ring = r.prepare_sound(a, Sound::Ring).unwrap();
    assert_eq!(ring.target(), a);
    assert_eq!(ring.action(), Sound::Ring);
    assert_eq!(r.confirm_sound(old), Err(FindError::StaleConfirmation));
    assert!(calls.borrow().sounds.is_empty());
    r.confirm_sound(ring).unwrap();
    let stop = r.prepare_sound(b, Sound::Stop).unwrap();
    assert_eq!(calls.borrow().sounds.len(), 1);
    r.confirm_sound(stop).unwrap();
    let stale = r.prepare_sound(b, Sound::Ring).unwrap();
    r.reload().unwrap();
    assert_eq!(r.confirm_sound(stale), Err(FindError::StaleConfirmation));
    assert_eq!(
        calls.borrow().sounds,
        [
            ("a".to_owned(), 6, Sound::Ring),
            ("b".to_owned(), 4, Sound::Stop)
        ]
    );
}

#[test]
fn no_remote_operation_after_cancellation_or_logout_and_no_automatic_retry() {
    let first = page(vec![row("a", 15)], None);
    let mut s = Source::new(vec![
        first,
        ok(row("a", 15)),
        ok(row("a", 15)),
        ok(row("a", 15)),
    ]);
    s.timeout = true;
    let calls = s.calls.clone();
    let mut r = FindReader::new(s).unwrap();
    r.reload().unwrap();
    let a = r.devices().unwrap()[0].handle();
    let _cancelled = r.prepare_sound(a, Sound::Ring).unwrap();
    let prompt = r.prepare_sound(a, Sound::Ring).unwrap();
    assert_eq!(r.confirm_sound(prompt), Err(FindError::Uncertain));
    let late = r.prepare_sound(a, Sound::Stop).unwrap();
    r.disconnect();
    assert_eq!(r.confirm_sound(late), Err(FindError::Expired));
    assert_eq!(calls.borrow().sounds.len(), 1);
}

#[test]
fn numeric_device_ids_are_exact_and_cannot_alias_rounded_values() {
    let body = |id: &str| {
        format!(r#"{{"code":0,"data":{{"deviceList":[{{"userId":"{OWNER}","fid":{id}}}]}}}}"#)
    };
    let id = "888888888888888888888888";
    let (devices, _) = response::list(body(id).as_bytes(), OWNER).unwrap();
    assert_eq!(devices[0].fid, id);
    for bad in ["0", "-1", "4.0", "8.88e23", "true", "null"] {
        assert!(response::list(body(bad).as_bytes(), OWNER).is_err());
    }
    let duplicates = format!(
        r#"{{"code":0,"data":{{"deviceList":[{{"userId":"{OWNER}","fid":{id}}},{{"userId":"{OWNER}","fid":"{id}"}}]}}}}"#
    );
    let mut r = FindReader::new(Source::new(vec![duplicates.into_bytes()])).unwrap();
    assert_eq!(r.reload(), Err(FindError::Incomplete));
    assert!(r.devices().unwrap().is_empty());
}

#[test]
fn numeric_owner_remains_exact_above_machine_integer_limits() {
    let page = br#"{"code":0,"data":{"deviceList":[
        {"userId":83746005227227011409,"fid":"mine"},
        {"userId":83746005227227011408,"fid":"not mine"},
        {"userId":8.3746005227227011409e19,"fid":"rounded"},
        {"userId":"409","fid":"suffix"}
    ]}}"#;
    let (devices, _) = response::list(page, OWNER).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].fid, "mine");
}

fn pending(result: Result<LocationResult>) -> LocationCheck {
    let LocationResult::Pending(check) = result.unwrap() else {
        panic!("expected pending refresh")
    };
    check
}

fn locating() -> Vec<u8> {
    let mut device = row("a", 100);
    device["isLocating"] = json!(true);
    ok(device)
}

#[test]
fn one_refresh_then_read_only_polling_with_one_deadline() {
    let source = Source::new(vec![
        page(vec![row("a", 100)], None),
        locating(),
        locating(),
        ok(row("a", 101)),
    ]);
    let calls = source.calls.clone();
    let mut r = FindReader::new(source).unwrap();
    r.reload().unwrap();
    let target = r.devices().unwrap()[0].handle();
    let first = pending(r.refresh_location(target));
    assert_eq!(first.target(), target);
    assert_eq!(first.poll_at(), first.next);
    let deadline = first.deadline;
    let mut second = pending(r.poll(first));
    assert_eq!(calls.borrow().status, [true]);
    second.next = Instant::now();
    let mut third = pending(r.poll(second));
    third.next = Instant::now();
    assert!(matches!(r.poll(third), Ok(LocationResult::NewSample)));
    assert_eq!(calls.borrow().status, [true, false, false]);
    assert_eq!(calls.borrow().deadlines, [deadline; 3]);
}

#[test]
fn expired_or_replaced_location_checks_never_schedule_another_request() {
    let source = Source::new(vec![
        page(vec![row("a", 100)], None),
        locating(),
        locating(),
        locating(),
    ]);
    let calls = source.calls.clone();
    let mut r = FindReader::new(source).unwrap();
    r.reload().unwrap();
    let id = r.devices().unwrap()[0].handle();
    let mut expired = pending(r.refresh_location(id));
    expired.deadline = Instant::now();
    assert!(matches!(r.poll(expired), Ok(LocationResult::TimedOut)));
    let previous = pending(r.refresh_location(id));
    let active = pending(r.refresh_location(id));
    assert!(matches!(r.poll(previous), Err(FindError::StaleTarget)));
    r.disconnect();
    assert!(matches!(r.poll(active), Err(FindError::Expired)));
    assert_eq!(calls.borrow().status, [true, true, true]);
}

#[test]
fn expired_prompt_or_lost_verification_cannot_dispatch_sound() {
    let source = Source::new(vec![
        page(vec![row("a", 12)], None),
        ok(row("a", 13)),
        ok(row("a", 14)),
    ]);
    let calls = source.calls.clone();
    let mut r = FindReader::new(source).unwrap();
    r.reload().unwrap();
    let id = r.devices().unwrap()[0].handle();
    let mut prompt = r.prepare_sound(id, Sound::Ring).unwrap();
    prompt.expires_at = Instant::now();
    assert_eq!(r.confirm_sound(prompt), Err(FindError::StaleConfirmation));
    let prompt = r.prepare_sound(id, Sound::Stop).unwrap();
    r.source.as_mut().unwrap().verify = Some(true);
    assert_eq!(r.confirm_sound(prompt), Err(FindError::Verification));
    assert!(r.devices().is_err());
    assert!(calls.borrow().sounds.is_empty());
}
