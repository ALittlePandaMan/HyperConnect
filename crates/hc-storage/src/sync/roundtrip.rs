//! Synthetic responses only. Exercise real redb transactions, including reopening.
use super::*;
use serde_json::{Value, json};

fn page(tag: &str, extra: &str, last: bool, rows: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({"code":0, "data":{
        "syncTag":tag, "syncExtraInfo":extra,"lastPage":last, "entries":rows
    }}))
    .unwrap()
}
fn put(id: &str, tag: &str, body: &str) -> Value {
    json!({"type":"mdNote","status":"normal","id":id,"tag":tag,"subject":"便签","content":body})
}
fn ingest(r: &mut Replica, tag: &str, rows: Vec<Value>) {
    let request = r.pull().unwrap();
    assert!(
        r.apply_response(&request, &page(tag, "", true, rows))
            .unwrap()
    );
}
fn seed(r: &mut Replica) -> String {
    ingest(r, "10", vec![put("37", "10", "初始内容")]);
    r.snapshot().unwrap().notes[0].id.clone()
}
fn ack(tag: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({"code":0,"data":{"id":37,"tag":tag}})).unwrap()
}

const FIRST: &str = "![](https://com.miui.notes/image/a.jpg?size=full)";
const SECOND: &str = "![](https://com.miui.notes/image/b.jpg?size=full)";

fn with_image(tag: &str, body: &str) -> Value {
    let mut value = put("37", tag, body);
    value["setting"] =
        json!({"data":[{"digest":"a.jpg","fileId":"first","mimeType":"image/jpeg"}]});
    value
}

fn append_image(r: &mut Replica) -> String {
    let base = format!("# test\n123\n{FIRST}\n");
    ingest(r, "10", vec![with_image("10", &base)]);
    let key = r.snapshot().unwrap().notes[0].id.clone();
    let second = serde_json::from_value(json!({
        "digest":"b.jpg","fileId":"second","mimeType":"image/jpeg"
    }))
    .unwrap();
    r.edit_markdown_with_images(
        &key,
        "10",
        0,
        "便签".into(),
        format!("{base}{SECOND}\n"),
        &[second],
    )
    .unwrap();
    key
}

#[test]
fn replacing_a_picture_note_after_cloud_spacing_change_has_no_extra_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    ingest(
        &mut r,
        "10",
        vec![with_image("10", &format!("test\n123\n{FIRST}\n"))],
    );
    let id = r.snapshot().unwrap().notes[0].id.clone();
    r.edit_markdown(&id, "10", 0, "便签".into(), "==123==".into())
        .unwrap();
    ingest(
        &mut r,
        "11",
        vec![with_image("11", &format!("test\n\n123 \n\n{FIRST}"))],
    );
    let edit = r.pending_edit(&id).unwrap();
    assert!(!edit.needs_confirmation());
    assert_eq!(edit.content(), "==123==");
    assert_eq!(edit.base_tag(), "11");
    assert_eq!(r.snapshot().unwrap().notes.len(), 1);
}

#[test]
fn overlapping_changes_cannot_lose_the_confirmation_guard_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let account = Uuid::new_v4();
    let mut r = Replica::open(dir.path(), account).unwrap();
    let id = seed(&mut r);
    r.edit_markdown(&id, "10", 0, "便签".into(), "==123==".into())
        .unwrap();
    ingest(&mut r, "11", vec![put("37", "11", "其他设备")]);
    drop(r);
    let mut r = Replica::open(dir.path(), account).unwrap();
    let before = r.pending_edit(&id).unwrap();
    assert!(before.needs_confirmation());
    let edit = r
        .edit_markdown(&id, "11", 1, "新标题".into(), "==123==".into())
        .unwrap();
    assert!(edit.needs_confirmation());
    ingest(&mut r, "12", vec![put("37", "12", "新的云端修改")]);
    assert!(r.acknowledge(&edit, &ack(13)).is_err());
    assert!(r.pending_edit(&id).unwrap().needs_confirmation());
    let mut match_cloud = put("37", "13", "==123==");
    match_cloud["subject"] = json!("新标题");
    ingest(&mut r, "13", vec![match_cloud]);
    let snapshot = r.snapshot().unwrap();
    assert_eq!(snapshot.notes.len(), 1);
    assert!(snapshot.profile.notebook.review.is_empty());
    assert!(snapshot.profile.notebook.dirty.is_empty());
}

#[test]
fn appended_image_survives_remote_block_spacing_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let account = Uuid::new_v4();
    let mut r = Replica::open(dir.path(), account).unwrap();
    let key = append_image(&mut r);
    drop(r);
    let mut r = Replica::open(dir.path(), account).unwrap();
    let formatted = format!("# test\n\n123 \n\n{FIRST}");
    ingest(&mut r, "11", vec![with_image("11", &formatted)]);
    let edit = r.pending_edit(&key).unwrap();
    assert_eq!(edit.base_tag(), "11");
    assert_eq!(edit.content(), format!("{formatted}\n{SECOND}\n"));
    let files = hc_cloud::notes::images::attachments(edit.source_fields()).unwrap();
    assert_eq!(files["a.jpg"].file_id, "first");
    assert_eq!(files["b.jpg"].file_id, "second");
    r.acknowledge(&edit, &ack(12)).unwrap();
    let book = r.snapshot().unwrap().profile.notebook;
    assert!(book.conflicts.is_empty() && book.dirty.is_empty() && book.edit_bases.is_empty());
}

#[test]
fn title_and_body_can_be_edited_on_different_devices() {
    for laptop_edits_title in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
        let mut before = put("37", "10", "正文");
        before["subject"] = json!("");
        ingest(&mut r, "10", vec![before]);
        let id = r.snapshot().unwrap().notes[0].id.clone();
        let ((title, body), other) = if laptop_edits_title {
            (("标题", "正文"), ("", "更新正文"))
        } else {
            (("", "更新正文"), ("标题", "正文"))
        };
        r.edit_markdown(&id, "10", 0, title.into(), body.into())
            .unwrap();
        let mut incoming = put("37", "11", other.1);
        incoming["subject"] = json!(other.0);
        incoming["extraInfo"] = json!({"title":other.0, "color":7}).to_string().into();
        incoming["alertDate"] = json!(123);
        ingest(&mut r, "11", vec![incoming]);
        let edit = r.pending_edit(&id).unwrap();
        assert_eq!(
            (edit.title(), edit.content(), edit.base_tag()),
            ("标题", "更新正文", "11")
        );
        let meta: Value =
            serde_json::from_str(edit.source_fields()["extraInfo"].as_str().unwrap()).unwrap();
        assert_eq!(meta, json!({"title":"标题", "color":7}));
        assert_eq!(edit.source_fields()["alertDate"], 123);
        r.acknowledge(&edit, &ack(12)).unwrap();
        assert_eq!(r.snapshot().unwrap().notes.len(), 1);
    }
}

#[test]
fn cloud_already_has_body_and_a_new_title_needs_no_repeat_write() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let mut original = put("37", "10", "原文");
    original["subject"] = json!("");
    ingest(&mut r, "10", vec![original]);
    let id = r.snapshot().unwrap().notes[0].id.clone();
    r.edit_markdown(&id, "10", 0, String::new(), "内容相同".into())
        .unwrap();
    let mut incoming = put("37", "11", "内容相同");
    incoming["subject"] = json!("新建");
    ingest(&mut r, "11", vec![incoming.clone()]);
    ingest(&mut r, "11", vec![incoming]);
    let data = r.snapshot().unwrap();
    let book = data.profile.notebook;
    assert_eq!(data.notes.len(), 1);
    assert_eq!(data.notes[0].title, "新建");
    assert!(book.dirty.is_empty() && book.edit_bases.is_empty() && book.conflicts.is_empty());
}

#[test]
fn a_lost_ack_and_continued_typing_keep_the_latest_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let id = seed(&mut r);
    let first = r
        .edit_markdown(&id, "10", 0, "便签".into(), "第一版".into())
        .unwrap();
    r.remember_submission(&first);
    r.edit_markdown(&id, "10", 1, "便签".into(), "继续修改后的第二版".into())
        .unwrap();
    ingest(&mut r, "11", vec![put("37", "11", "第一版")]);
    assert!(r.acknowledge(&first, &ack(11)).is_err());
    let second = r.pending_edit(&id).unwrap();
    assert_eq!(
        (second.base_tag(), second.content()),
        ("11", "继续修改后的第二版")
    );
    r.acknowledge(&second, &ack(12)).unwrap();
    assert_eq!(r.snapshot().unwrap().notes.len(), 1);
}

#[test]
fn cloud_metadata_change_and_renamed_photo_note_keep_local_image() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let key = append_image(&mut r);
    let mut remote = with_image("11", &format!("# test\n123\n{FIRST}\n"));
    remote["subject"] = json!("改名");
    remote["colorId"] = json!(3);
    ingest(&mut r, "11", vec![remote]);
    let p = r.pending_edit(&key).unwrap();
    assert_eq!(p.title(), "改名");
    assert!(p.content().contains(SECOND));
    assert_eq!(p.source_fields()["colorId"], 3);
    assert_eq!(
        hc_cloud::notes::images::attachments(p.source_fields())
            .unwrap()
            .len(),
        2
    );
    assert!(r.snapshot().unwrap().profile.notebook.conflicts.is_empty());
}

#[test]
fn separate_paragraphs_rebase_twice_before_ack() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    ingest(&mut r, "10", vec![put("37", "10", "甲\n乙\n丙")]);
    let id = r.snapshot().unwrap().notes[0].id.clone();
    r.edit_markdown(&id, "10", 0, "便签".into(), "甲\n电脑\n丙".into())
        .unwrap();
    ingest(&mut r, "11", vec![put("37", "11", "手机\n乙\n丙")]);
    ingest(&mut r, "12", vec![put("37", "12", "手机\n乙\n平板")]);
    let latest = r.pending_edit(&id).unwrap();
    assert_eq!(latest.content(), "手机\n电脑\n平板");
    assert_eq!(latest.base_tag(), "12");
    r.acknowledge(&latest, &ack(13)).unwrap();
    assert_eq!(r.snapshot().unwrap().notes.len(), 1);
}

#[test]
fn overlapping_edits_keep_one_draft_and_require_confirmation_but_unsafe_files_stay_isolated() {
    for change in ["text", "file", "title", "missing"] {
        let dir = tempfile::tempdir().unwrap();
        let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
        let key = append_image(&mut r);
        let mut remote = with_image("11", &format!("# test\n123\n{FIRST}"));
        match change {
            "text" => remote["content"] = json!(format!("# test\n123\n{FIRST}\n手机也在此处追加")),
            "file" => remote["setting"]["data"][0]["fileId"] = json!("replacement"),
            "title" => {
                let pending = r.pending_edit(&key).unwrap();
                r.edit_markdown(
                    &key,
                    "10",
                    pending.revision(),
                    "电脑标题".into(),
                    pending.content().to_owned(),
                )
                .unwrap();
                remote["subject"] = json!("手机标题");
            }
            _ => remote["content"] = json!(r.pending_edit(&key).unwrap().content()),
        }
        ingest(&mut r, "11", vec![remote]);
        let data = r.snapshot().unwrap();
        assert!(can_edit_snapshot(&data, &key));
        let book = &data.profile.notebook;
        if matches!(change, "text" | "title") {
            assert_eq!(data.notes.len(), 1);
            assert!(book.conflicts.is_empty() && book.dirty.contains(&key));
            assert_eq!(book.edit_bases[&key].sync_tag, "11");
            assert!(data.notes[0].body.contains(SECOND));
            let pending = r.pending_edit(&key).unwrap();
            assert!(pending.needs_confirmation());
            assert_eq!(pending.base_tag(), "11");
            r.acknowledge(&pending, &ack(12)).unwrap();
            assert!(r.snapshot().unwrap().profile.notebook.review.is_empty());
            continue;
        }
        assert!(book.dirty.is_empty() && book.edit_bases.is_empty());
        let copy = data
            .notes
            .iter()
            .find(|n| book.conflicts.get(&n.id) == Some(&key))
            .unwrap();
        assert!(copy.body.contains(SECOND));
        assert!(
            r.finish_conflict_copy(&copy.id, &copy.sync_tag, "37")
                .is_err()
        );
        let mut saved = put("38", "12", &copy.body);
        saved["subject"] = json!(copy.title);
        ingest(&mut r, "12", vec![saved.clone()]);
        assert!(
            r.finish_conflict_copy(&copy.id, &copy.sync_tag, "38")
                .is_err()
        );
        saved["tag"] = json!("13");
        saved["setting"] = copy.extra["setting"].clone();
        ingest(&mut r, "13", vec![saved]);
        assert!(r.finish_conflict_copy(&copy.id, "999", "38").is_err());
        let new_key = r
            .finish_conflict_copy(&copy.id, &copy.sync_tag, "38")
            .unwrap();
        let data = r.snapshot().unwrap();
        assert!(data.profile.notebook.conflicts.is_empty());
        assert!(can_edit_snapshot(&data, &key) && can_edit_snapshot(&data, &new_key));
        assert_eq!(data.notes.len(), 2);
        assert!(
            r.finish_conflict_copy(&copy.id, &copy.sync_tag, "38")
                .is_err()
        );
    }
}

#[test]
fn restart_keeps_both_markers_and_exact_large_ids() {
    let dir = tempfile::tempdir().unwrap();
    let account = Uuid::new_v4();
    let mut r = Replica::open(dir.path(), account).unwrap();
    let start = r.pull().unwrap();
    assert_eq!((start.sync_tag(), start.sync_extra_info()), ("0", ""));
    let first = r#"{"code":0,"data":{"syncTag":184467440737095516163,"syncExtraInfo":"下一页",
      "entries":[{"id":17,"type":"folder","subject":"测试","tag":"10","status":"normal"},
      {"id":184467440737095516162,"tag":184467440737095516161,"type":"mdNote","folderId":17,
       "content":"第一行\n🍎","subject":"旧标题","extraInfo":"{\"title\":\"新标题\",\"color\":3}","status":"normal"}],
       "lastPage":false}}"#;
    assert!(!r.apply_response(&start, first.as_bytes()).unwrap());
    assert!(r.apply_response(&start, first.as_bytes()).is_err());
    drop(r);
    let mut r = Replica::open(dir.path(), account).unwrap();
    let next = r.pull().unwrap();
    assert_eq!(
        (next.sync_tag(), next.sync_extra_info()),
        ("184467440737095516163", "下一页")
    );
    let stale = page(
        next.sync_tag(),
        "",
        true,
        vec![
            put("184467440737095516162", "184467440737095516160", "更旧"),
            json!({"id":17,"type":"folder","status":"purged","tag":"9"}),
        ],
    );
    assert!(r.apply_response(&next, &stale).unwrap());
    let s = r.snapshot().unwrap();
    assert_eq!(s.notes.len(), 1);
    let n = &s.notes[0];
    assert_eq!(s.profile.notebook.folders["17"], "测试");
    assert_eq!(
        s.profile.notebook.remote_ids[&n.id],
        "184467440737095516162"
    );
    assert_eq!(n.sync_tag, "184467440737095516161");
    assert_eq!((&*n.title, &*n.body), ("新标题", "第一行\n🍎"));
    let edit = r
        .edit_markdown(&n.id, &n.sync_tag, 0, "电脑".into(), "正文".into())
        .unwrap();
    assert_eq!(edit.folder_id(), "17");
    let meta = r.snapshot().unwrap().notes[0].extra["extraInfo"].clone();
    assert_eq!(
        serde_json::from_str::<Value>(meta.as_str().unwrap()).unwrap(),
        json!({"title":"电脑","color":3})
    );
}

#[test]
fn rejection_and_transaction_failure_leave_rows_and_cursor_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    seed(&mut r);
    let request = r.pull().unwrap();
    let mut protected = put("8", "12", "test");
    protected["encryptInfo"] = json!({});
    for bad in [
        br#"{"code":11009}"#.to_vec(),
        page("10", "", false, vec![]),
        page("9", "", true, vec![]),
        page("11", "", true, vec![put("37", "11", "更新"), protected]),
        page(
            "11",
            "",
            true,
            vec![put("37", "11", "更新"), put("1e3", "12", "无效")],
        ),
        page(
            "11",
            "",
            true,
            vec![
                put("37", "11", "更新"),
                put("99", "12", &"x".repeat(MAX_NOTE + 1)),
            ],
        ),
    ] {
        assert!(r.apply_response(&request, &bad).is_err());
        assert_eq!(r.pull().unwrap().sync_tag(), "10");
        let state = r.snapshot().unwrap();
        assert_eq!(state.notes.len(), 1);
        assert_eq!(state.notes[0].body, "初始内容");
    }
    assert!(
        !r.apply_response(&request, &page("10", "next", false, vec![]))
            .unwrap()
    );
    let next = r.pull().unwrap();
    assert!(
        r.apply_response(&next, &page("10", "", false, vec![]))
            .is_err()
    );
    assert!(
        r.apply_response(&next, &page("11", "", true, vec![]))
            .unwrap()
    );
}

#[test]
fn late_ack_rebases_but_never_clears_a_later_edit() {
    let dir = tempfile::tempdir().unwrap();
    let account = Uuid::new_v4();
    let mut r = Replica::open(dir.path(), account).unwrap();
    let local = seed(&mut r);
    let a = r
        .edit_markdown(&local, "10", 0, "A".into(), "第一次".into())
        .unwrap();
    assert!(
        r.edit_markdown(&local, "10", 0, "A".into(), "过早".into())
            .is_err()
    );
    let b = r
        .edit_markdown(&local, "10", 1, "B".into(), "第二次".into())
        .unwrap();
    r.acknowledge(&a, &ack(11)).unwrap();
    assert!(r.acknowledge(&b, &ack(12)).is_err());
    let before_restart = r.pending_edit(&local).unwrap();
    drop(r);
    let mut r = Replica::open(dir.path(), account).unwrap();
    assert!(r.acknowledge(&before_restart, &ack(12)).is_err());
    let current = r.pending_edit(&local).unwrap();
    assert_eq!(
        (current.title(), current.content(), current.revision()),
        ("B", "第二次", 2)
    );
    assert_eq!((current.remote_id(), current.base_tag()), ("37", "11"));
    for invalid in [
        ack(11),
        ack(9),
        br#"{"code":0,"data":{"id":11,"tag":12}}"#.to_vec(),
        br#"{"code":0,"data":{"tag":13,"conflict":true}}"#.to_vec(),
        br#"{"code":0,"data":{"tag":13,"conflictEntry":{"tag":13}}}"#.to_vec(),
        br#"{"code":0,"data":{}}"#.to_vec(),
        br#"{"code":500}"#.to_vec(),
    ] {
        assert!(r.acknowledge(&current, &invalid).is_err());
        assert!(r.pending_edit(&local).is_ok());
    }
    r.acknowledge(&current, &ack(12)).unwrap();
    assert!(r.pending_edit(&local).is_err());
    ingest(&mut r, "12", vec![put("37", "11", "迟到")]);
    assert_eq!(r.snapshot().unwrap().notes[0].body, "第二次");
    ingest(&mut r, "13", vec![put("37", "13", "手机修改")]);
    let s = r.snapshot().unwrap();
    assert_eq!(s.notes.len(), 1);
    assert_eq!(s.notes[0].body, "手机修改");
}

#[test]
fn private_move_purge_and_trash_do_not_resurrect_stale_content() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let id = seed(&mut r);
    ingest(
        &mut r,
        "11",
        vec![json!({"type":"mdNote","status":"deleted","tag":11,"id":37,"modifyDate":42})],
    );
    assert_eq!(r.snapshot().unwrap().profile.notebook.deleted[&id], "42");
    assert!(
        r.edit_markdown(&id, "11", 0, "test".into(), "x".into())
            .is_err()
    );
    ingest(&mut r, "12", vec![put("37", "12", "已恢复")]);
    let sent = r
        .edit_markdown(&id, "12", 0, "编辑".into(), "本机草稿".into())
        .unwrap();
    let mut private = put("37", "13", "私密数据");
    private["folderId"] = json!(2);
    ingest(&mut r, "13", vec![private]);
    assert!(r.acknowledge(&sent, &ack(14)).is_err());
    ingest(&mut r, "14", vec![put("37", "12", "过期")]);
    let s = r.snapshot().unwrap();
    let b = s.profile.notebook;
    assert!(b.dirty.is_empty() && b.remote_ids.is_empty() && b.deleted.is_empty());
    assert_eq!(b.removed_tags["37"], "13");
    assert_eq!(s.notes.len(), 1);
    assert_eq!(s.notes[0].body, "本机草稿");
    assert_eq!(b.conflicts[&s.notes[0].id], id);
    assert!(r.pending_edit(&s.notes[0].id).is_err());
    ingest(&mut r, "15", vec![put("37", "15", "重新公开")]);
    assert_eq!(r.snapshot().unwrap().notes.len(), 2);
    ingest(
        &mut r,
        "16",
        vec![json!({"type":"mdNote","status":"purged","tag":16,"id":37})],
    );
    assert_eq!(r.snapshot().unwrap().notes.len(), 1);
}

#[test]
fn local_notebooks_and_other_accounts_are_out_of_scope() {
    let dir = tempfile::tempdir().unwrap();
    let local_db = Store::open(dir.path()).unwrap();
    let mut saved = local_db.load().unwrap();
    saved
        .notes
        .push(fixture_note("本地".into(), "不传".into(), "0".into()));
    local_db.commit(&saved).unwrap();
    assert!(Replica::open(dir.path(), Uuid::nil()).is_err());
    let mut a = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let mut b = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let request = a.pull().unwrap();
    assert!(
        b.apply_response(&request, &page("10", "", true, vec![]))
            .is_err()
    );
    let id = seed(&mut a);
    let e = a
        .edit_markdown(&id, "10", 0, "A".into(), "x".into())
        .unwrap();
    assert!(b.acknowledge(&e, &ack(11)).is_err());
    assert!(b.snapshot().unwrap().notes.is_empty());
    assert!(
        a.edit_markdown(&saved.notes[0].id, "10", 0, "A".into(), "x".into())
            .is_err()
    );
    assert_eq!(local_db.load().unwrap().notes, saved.notes);
    ingest(&mut a, "11", vec![put("37", "11", "手机")]);
    assert!(a.acknowledge(&e, &ack(12)).is_err());
    let state = a.snapshot().unwrap();
    assert!(state.profile.notebook.conflicts.is_empty());
    assert!(state.profile.notebook.review.contains(&id));
    assert_eq!(state.notes.len(), 1);
}

#[test]
fn advanced_notes_and_attachments_cannot_be_downgraded() {
    let dir = tempfile::tempdir().unwrap();
    let mut r = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let mut rows = Vec::new();
    for (i, (field, value)) in [
        ("type", json!("note")),
        ("type", json!("handNote")),
        ("type", json!("mindMap")),
        ("type", json!("futureKind")),
        ("setting", json!({"data":[{}]})),
        ("extraInfo", json!(r#"{"attachments":[{}]}"#)),
        ("extraInfo", json!("[]")),
        ("subNotes", json!([{}])),
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = put(&(i + 100).to_string(), "10", "内容");
        row[field] = value;
        rows.push(row);
    }
    ingest(&mut r, "10", rows);
    for n in r.snapshot().unwrap().notes {
        assert!(
            r.edit_markdown(&n.id, "10", 0, "改写".into(), "abc".into())
                .is_err()
        );
    }
    assert!(r.snapshot().unwrap().profile.notebook.dirty.is_empty());
}

#[test]
fn updating_an_image_note_preserves_the_image_metadata() {
    use hc_cloud::notes::images::{Attachment, attachments};

    let dir = tempfile::tempdir().unwrap();
    let mut replica = Replica::open(dir.path(), Uuid::new_v4()).unwrap();
    let body = "![](https://com.miui.notes/image/previous.jpg?size=full)";
    let mut bound = put("77", "10", body);
    bound["extraInfo"] = json!(
        r#"{"attachments":[{"digest":"previous.jpg","fileId":"existing_77","mimeType":"image/jpeg","fileSize":868,"legacy":true}]}"#
    );
    ingest(&mut replica, "10", vec![bound]);
    let key = replica.snapshot().unwrap().notes[0].id.clone();
    let image = Attachment {
        digest: "another.jpg".into(),
        file_id: "new_77".into(),
        mime_type: "image/jpeg".into(),
        file_size: 93,
        other: Default::default(),
    };
    let edit = replica
        .edit_markdown_with_images(
            &key,
            "10",
            0,
            "图片".into(),
            format!("{body}\n![](https://com.miui.notes/image/another.jpg?size=full)"),
            &[image],
        )
        .unwrap();
    let extra = edit.source_fields();
    let rows = attachments(extra).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows["previous.jpg"].other["legacy"], true);
    assert_eq!(rows["another.jpg"].file_id, "new_77");
    assert_eq!(extra["setting"]["totalSize"], 961);
    assert_eq!(
        attachments(replica.pending_edit(&key).unwrap().source_fields()).unwrap(),
        rows
    );
}
