use super::super::{CloudSession, live_fixture};

use super::*;

#[tokio::test]
#[ignore = "manual: reads the signed-in account's cloud trash and tasks without writing"]
async fn live_note_resources_read() {
    let (cloud, _) = live_fixture().await;
    let temp = tempfile::tempdir().unwrap();
    let mut reader = Reader::new(temp.path().to_owned(), cloud.account);
    let deleted = reader
        .handle(&cloud.service, &cloud.transport, NotesCommand::PullDeleted)
        .await;
    let todos = reader
        .handle(&cloud.service, &cloud.transport, NotesCommand::PullTodos)
        .await;
    for (name, result) in [("notes_deleted", deleted), ("todos", todos)] {
        let count = match result {
            NotesState::Deleted { entries, .. } => entries.len(),
            NotesState::Todos { entries, .. } => entries.len(),
            NotesState::TodoAccessRequired => {
                println!("check {name}=grant_unavailable");
                continue;
            }
            NotesState::Error(reason) | NotesState::AccessRequired(reason) => {
                panic!("{name}: {reason}")
            }
            _ => unreachable!(),
        };
        println!("check {name}=ok count={count}");
    }
}

async fn fresh(cloud: &CloudSession, reader: &mut Reader, label: &str) -> Option<NoteRow> {
    let mut page = reader
        .sync(&cloud.service, &cloud.transport, NotesCommand::Pull)
        .await
        .unwrap();
    for _ in 0..4 {
        if !page.has_more {
            break;
        }
        page = reader
            .sync(&cloud.service, &cloud.transport, NotesCommand::Pull)
            .await
            .unwrap();
    }
    assert!(!page.has_more);
    let mut matching = page
        .entries
        .into_iter()
        .filter(|n| !n.deleted && n.title == label);
    let found = matching.next();
    assert!(matching.next().is_none());
    found
}

#[tokio::test]
#[ignore = "manual: creates and edits a unique sample, then moves only that sample to recently deleted"]
async fn live_note_roundtrip() {
    let (cloud, id) = live_fixture().await;
    let label = format!("HC-check-{id}");
    let first = format!("笔记同步测试 {id}");
    let second = format!("# ==云端笔记功能==\n\n{first}\n- [x] **重新读取**\n> <u>验证格式</u>");
    let temp = tempfile::tempdir().unwrap();
    let reader = |stage: &str| Reader::new(temp.path().join(stage), cloud.account);
    let (s, t) = (&cloud.service, &cloud.transport);
    let mut create = reader("create");
    if fresh(&cloud, &mut create, &label).await.is_none() {
        let result = create
            .sync(
                s,
                t,
                NotesCommand::Create {
                    uuid: id.to_string(),
                    title: label.clone(),
                    body: first.clone(),
                    folder: "0".into(),
                },
            )
            .await;
        println!(
            "check create={:?}",
            result.as_ref().map(|p| p.saved && p.created.is_some())
        );
    }
    let mut edit = reader("independent");
    let row = fresh(&cloud, &mut edit, &label)
        .await
        .expect("created note missing on fresh read");
    assert!(row.writable && row.folder == "0" && (row.body == first || row.body == second));
    println!("check fresh_create=true");
    let mut offline = reader("before_edit");
    let old = fresh(&cloud, &mut offline, &label).await.unwrap();
    let mut reconciled = old.body != first;
    if row.body == first {
        let result = edit
            .sync(
                s,
                t,
                NotesCommand::Edit {
                    confirmed: false,
                    reconcile: false,
                    key: row.key,
                    tag: row.tag,
                    revision: row.revision,
                    title: label.clone(),
                    body: second.clone(),
                },
            )
            .await;
        println!("check update={:?}", result.as_ref().map(|p| p.saved));
    }
    if old.body == first {
        let concurrent = format!("## 另一设备的修改\n{first}");
        let recovery = offline
            .sync(
                s,
                t,
                NotesCommand::Edit {
                    confirmed: false,
                    reconcile: true,
                    key: old.key.clone(),
                    tag: old.tag,
                    revision: old.revision,
                    title: label.clone(),
                    body: concurrent.clone(),
                },
            )
            .await;
        reconciled = recovery.is_ok_and(|page| {
            !page.saved
                && page.entries.iter().any(|n| {
                    n.key == old.key
                        && n.body == concurrent
                        && n.writable
                        && n.pending
                        && n.needs_confirmation
                })
        });
        println!("check single_working_draft={reconciled}");
    }
    let mut trash = reader("trash");
    let row = fresh(&cloud, &mut trash, &label)
        .await
        .expect("missing on edit readback");
    assert!(row.writable && row.folder == "0" && (row.body == first || row.body == second));
    let updated = row.body == second;
    println!("check fresh_edit={updated}");
    let result = trash
        .sync(
            s,
            t,
            NotesCommand::Trash {
                key: row.key,
                tag: row.tag,
            },
        )
        .await;
    println!("check trash={:?}", result.as_ref().map(|_| ()));
    let gone = fresh(&cloud, &mut reader("after"), &label).await.is_none();
    println!("check fresh_after_trash_absent={gone}");
    assert!(updated && gone && result.is_ok() && reconciled);
}

#[tokio::test]
#[ignore = "manual: uploads a generated image, creates a unique note, then trashes only that note"]
async fn live_note_image_roundtrip() {
    let (cloud, id) = live_fixture().await;
    let label = format!("HC-image-check-{id}");
    let temp = tempfile::tempdir().unwrap();
    let reader = |stage: &str| Reader::new(temp.path().join(stage), cloud.account);
    let (session, transport) = (&cloud.service, &cloud.transport);
    let mut create = reader("create");
    assert!(fresh(&cloud, &mut create, &label).await.is_none());
    let mut buf = std::io::Cursor::new(Vec::new());
    let salt = id.as_bytes();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(80, 44, |x, y| {
        image::Rgb([salt[(x % 16) as usize], x as u8, y as u8])
    }))
    .write_to(&mut buf, image::ImageFormat::Png)
    .unwrap();
    let state = create
        .handle(
            session,
            transport,
            NotesCommand::PrepareImage {
                key: id.to_string(),
                request: 1,
                bytes: buf.into_inner(),
            },
        )
        .await;
    let (digest, preview) = match state {
        NotesState::ImagePrepared { digest, image, .. } => (digest, image),
        NotesState::ImageError { message, .. } => panic!("test image upload failed: {message}"),
        _ => panic!("unexpected upload response"),
    };
    println!("check local_image_preview=true");
    let body = format!(
        "![]({}{digest}?size=full)",
        hc_cloud::notes::images::IMAGE_PREFIX
    );
    let result = create
        .sync(
            session,
            transport,
            NotesCommand::Create {
                uuid: id.to_string(),
                title: label.clone(),
                body: body.clone(),
                folder: "0".into(),
            },
        )
        .await;
    println!(
        "check image_note_create={:?}",
        result.as_ref().map(|p| p.saved && p.created.is_some())
    );
    let mut independent = reader("independent");
    let row = fresh(&cloud, &mut independent, &label)
        .await
        .expect("test note missing");
    assert_eq!(row.body, body);
    let changed_body = format!("{body}\n验证图片之后继续编辑");
    let update = independent
        .sync(
            session,
            transport,
            NotesCommand::Edit {
                confirmed: false,
                reconcile: false,
                key: row.key.clone(),
                tag: row.tag,
                revision: row.revision,
                title: label.clone(),
                body: changed_body.clone(),
            },
        )
        .await;
    println!(
        "check image_note_edit={:?}",
        update.as_ref().map(|p| p.saved)
    );
    let mut readback = reader("readback");
    let row = fresh(&cloud, &mut readback, &label)
        .await
        .expect("test note missing after edit");
    let edited = row.body == changed_body;
    let state = readback
        .handle(
            session,
            transport,
            NotesCommand::ReadImage {
                key: row.key.clone(),
                digest,
            },
        )
        .await;
    let verified = matches!(state, NotesState::ImageRead{image,..}
        if image.width==80 && image.height==44 && image.bgra==preview.bgra);
    println!("check image_note_fresh_read={verified}");
    let result = readback
        .sync(
            session,
            transport,
            NotesCommand::Trash {
                key: row.key,
                tag: row.tag,
            },
        )
        .await;
    let gone = fresh(&cloud, &mut reader("after"), &label).await.is_none();
    println!("check trashed_only_sample={gone}");
    assert!(edited && verified && gone && result.is_ok());
}
