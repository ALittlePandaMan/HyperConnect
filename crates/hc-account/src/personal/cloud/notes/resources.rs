use super::{FULL, NoteRow, NotesCommand, NotesState, SessionClient, UPDATE, decimal, timestamp};
use crate::{
    oidc::Failure,
    personal::cloud::access::{TODO_PATH as TODOS, Transport, parse},
};
use hc_cloud::notes::{
    delta::{DeletedPage, SyncError, created_entry},
    newer_tag,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

const MAX_PAGES: usize = 2_000;

#[derive(Clone)]
pub struct TodoRow {
    pub key: String,
    pub tag: String,
    pub text: String,
    pub finished: bool,
    pub editable: bool,
    pub can_complete: bool,
    sort: u64,
}

#[derive(Clone)]
struct Todo {
    row: TodoRow,
    entity: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TodoBatch<'a> {
    #[serde(borrow)]
    records: Vec<WireTodo<'a>>,
    has_more: bool,
    #[serde(borrow)]
    sync_token: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTodo<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
    #[serde(rename = "eTag")]
    #[serde(borrow)]
    tag: Option<&'a RawValue>,
    status: String,
    #[serde(borrow)]
    content_json: Option<&'a RawValue>,
}

fn scalar(field: &RawValue) -> Result<String, Failure> {
    let raw = field.get();
    let value = if raw.starts_with('"') {
        serde_json::from_str(raw).map_err(|_| Failure::Invalid)?
    } else if raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.to_owned()
    } else {
        return Err(Failure::Invalid);
    };
    if value.is_empty()
        || value.len() > 160
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(Failure::Invalid);
    }
    Ok(value)
}

fn wire_todo(record: WireTodo<'_>) -> Result<Option<Todo>, Failure> {
    if matches!(record.status.as_str(), "deleted" | "purged") {
        return Ok(None);
    }
    let key = scalar(record.id)?;
    let tag = scalar(record.tag.ok_or(Failure::Invalid)?)?;
    let mut content: Value =
        serde_json::from_str(record.content_json.ok_or(Failure::Invalid)?.get())
            .map_err(|_| Failure::Invalid)?;
    if let Some(text) = content.as_str() {
        content = serde_json::from_str(text).map_err(|_| Failure::Invalid)?;
    }
    let entity = content.get_mut("entity").ok_or(Failure::Invalid)?.take();
    if !entity.is_object() {
        return Err(Failure::Invalid);
    }
    if !entity["encryptInfo"].is_null() {
        return Ok(None);
    }
    let list = entity["listType"].as_u64().unwrap_or_default();
    let recurring = entity["remindRepeatType"].as_u64().unwrap_or_default() != 0;
    let text = entity["plainText"]
        .as_str()
        .filter(|value| !value.is_empty())
        .or_else(|| entity["content"].as_str())
        .unwrap_or_default()
        .to_owned();
    let finished =
        entity["isFinish"].as_u64() == Some(1) || entity["isFinish"].as_bool() == Some(true);
    Ok(Some(Todo {
        row: TodoRow {
            key,
            tag,
            text,
            finished,
            editable: list == 0
                && entity["audioFileName"].as_str().is_none_or(str::is_empty)
                && entity["assets"].as_array().is_none_or(Vec::is_empty),
            can_complete: !recurring,
            sort: entity["customSortId"].as_u64().unwrap_or_default(),
        },
        entity,
    }))
}

fn todo_text(text: &str) -> Result<&str, Failure> {
    let text = text.trim();
    if text.is_empty() || text.len() > 32 * 1024 || text.contains('\0') {
        return Err(Failure::Invalid);
    }
    Ok(text)
}

#[derive(Default)]
pub(super) struct Resources {
    deleted: BTreeMap<String, NoteRow>,
    todos: BTreeMap<String, Todo>,
    todo_cursor: Option<String>,
}

impl Resources {
    pub(super) async fn handle(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        command: NotesCommand,
    ) -> Result<NotesState, Failure> {
        session.verify_privacy(transport).await?;
        match command {
            NotesCommand::PullDeleted => self.read_deleted(session, transport, None).await,
            NotesCommand::Restore { key, tag } => {
                if !self.deleted.get(&key).is_some_and(|row| row.tag == tag) {
                    return Err(Failure::Invalid);
                }
                decimal(&key)?;
                let path = format!("{UPDATE}/{key}/restore");
                let ckey = Uuid::new_v4().to_string();
                let reply = session
                    .resource(
                        transport,
                        "notes_restore",
                        Method::POST,
                        &path,
                        &[("ckey", &ckey)],
                    )
                    .await?;
                parse::<serde::de::IgnoredAny>(&reply)?;
                let (id, version) = created_entry(&reply).map_err(|_| Failure::Invalid)?;
                if id != key || !newer_tag(&version, &tag) {
                    return Err(Failure::Invalid);
                }
                self.read_deleted(session, transport, Some(&key)).await
            }
            NotesCommand::PullTodos => self.read_todos(session, transport, None).await,
            NotesCommand::CreateTodo(text) => {
                let text = todo_text(&text)?;
                let now = timestamp()?;
                let max = self
                    .todos
                    .values()
                    .map(|item| item.row.sort)
                    .max()
                    .unwrap_or(0);
                let sort = max
                    .max(1_048_576)
                    .checked_add(1_048_576)
                    .ok_or(Failure::Invalid)?;
                let entity = json!({
                    "listType": 0, "content": text, "plainText": text, "isFinish": 0,
                    "markFinishTime": 0, "remindType": 0, "remindRepeatType": 0,
                    "remindTime": 0, "firstRemindTime": 0, "customSortId": sort,
                    "createTime": now, "lastModifiedTime": now, "inputType": 0,
                    "expireTime": 0, "hideType": 0, "folderId": 0, "colorLabel": 0,
                    "source": 0, "localStatus": 0, "serverStatus": 0,
                    "audioFileField": "", "audioFileName": "", "audioFileSize": 0,
                    "id": now, "assets": "[]"
                });
                self.write_todo(session, transport, TODOS, entity, None)
                    .await
            }
            NotesCommand::UpdateTodo {
                key,
                tag,
                text,
                finished,
            } => {
                let todo = self
                    .todos
                    .get(&key)
                    .filter(|item| item.row.tag == tag)
                    .ok_or(Failure::Invalid)?;
                let mut fields = todo.entity.clone();
                let fields = fields.as_object_mut().ok_or(Failure::Invalid)?;
                fields.remove("syncId");
                let now = timestamp()?;
                fields.insert("lastModifiedTime".to_string(), now.into());
                if let Some(text) = text {
                    if !todo.row.editable {
                        return Err(Failure::Invalid);
                    }
                    let text = todo_text(&text)?;
                    fields.insert("content".to_owned(), text.into());
                    fields.insert("plainText".to_owned(), text.into());
                }
                if let Some(finished) = finished {
                    if !todo.row.can_complete {
                        return Err(Failure::Invalid);
                    }
                    fields.insert("isFinish".to_owned(), u8::from(finished).into());
                    fields.insert(
                        "markFinishTime".to_owned(),
                        if finished { now } else { 0 }.into(),
                    );
                }
                let path = format!("{TODOS}/{key}/update");
                self.write_todo(
                    session,
                    transport,
                    &path,
                    Value::Object(std::mem::take(fields)),
                    Some((&key, &tag)),
                )
                .await
            }
            NotesCommand::DeleteTodo { key, tag } => {
                if !self.todos.get(&key).is_some_and(|item| item.row.tag == tag) {
                    return Err(Failure::Invalid);
                }
                let path = format!("{TODOS}/{key}/delete");
                let reply = session
                    .resource(
                        transport,
                        "todos_delete",
                        Method::POST,
                        &path,
                        &[("eTag", &tag)],
                    )
                    .await?;
                let data: Value = parse(&reply)?;
                if !data["conflictType"].is_null() || !data["conflictRecord"].is_null() {
                    return Err(Failure::Invalid);
                }
                self.read_todos(session, transport, Some(TodoReceipt::Removed(&key)))
                    .await
            }
            _ => Err(Failure::Invalid),
        }
    }

    async fn read_deleted(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        restored: Option<&str>,
    ) -> Result<NotesState, Failure> {
        let mut cursor = None::<String>;
        let mut seen = HashSet::new();
        let mut rows = BTreeMap::<String, NoteRow>::new();
        let path = format!("{FULL}/deleted");
        for _ in 0..MAX_PAGES {
            let mut query = vec![("limit", "100")];
            if let Some(cursor) = &cursor {
                query.push(("syncTag", cursor));
            }
            let reply = session
                .resource(transport, "notes_deleted", Method::GET, &path, &query)
                .await?;
            parse::<serde::de::IgnoredAny>(&reply)?;
            let page = DeletedPage::decode(&reply).map_err(|error| match error {
                SyncError::Protected => Failure::VerificationRequired,
                _ => Failure::Invalid,
            })?;
            for (note, deleted_at) in page.notes {
                if rows
                    .get(&note.id)
                    .is_some_and(|row| !newer_tag(&note.sync_tag, &row.tag))
                {
                    continue;
                }
                let key = note.id.clone();
                rows.insert(
                    key,
                    NoteRow {
                        folder: note.folder_id,
                        deleted: true,
                        modified_ms: deleted_at,
                        key: note.id,
                        tag: note.sync_tag,
                        revision: 0,
                        title: note.title,
                        body: note.body,
                        writable: false,
                        needs_confirmation: false,
                        pending: false,
                    },
                );
            }
            if let Some(token) = page.next {
                if !seen.insert(token.clone()) {
                    return Err(Failure::Invalid);
                }
                cursor = Some(token);
            } else {
                let absent = restored.is_none_or(|key| !rows.contains_key(key));
                self.deleted = rows;
                let entries = self.deleted.values().cloned().collect();
                if !absent {
                    return Err(Failure::Invalid);
                }
                return Ok(NotesState::Deleted {
                    entries,
                    restored: restored.is_some(),
                });
            }
        }
        Err(Failure::Invalid)
    }

    async fn read_todos(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        receipt: Option<TodoReceipt<'_>>,
    ) -> Result<NotesState, Failure> {
        let mut cursor = self.todo_cursor.clone();
        let mut todos = self.todos.clone();
        let mut seen = cursor.iter().cloned().collect::<HashSet<_>>();
        for _ in 0..MAX_PAGES {
            let mut query = vec![("limit", "100")];
            if let Some(cursor) = &cursor {
                query.push(("syncToken", cursor));
            }
            let reply = session
                .resource(transport, "todos", Method::GET, TODOS, &query)
                .await?;
            parse::<serde::de::IgnoredAny>(&reply)?;
            let data: &RawValue = serde_json::from_slice::<TodoEnvelope<'_>>(&reply)
                .map_err(|_| Failure::Invalid)?
                .data;
            let page: TodoBatch<'_> =
                serde_json::from_str(data.get()).map_err(|_| Failure::Invalid)?;
            if page.records.len() > 500 {
                return Err(Failure::Invalid);
            }
            for record in page.records {
                let key = scalar(record.id)?;
                if let Some(todo) = wire_todo(record)? {
                    todos.insert(key, todo);
                } else {
                    todos.remove(&key);
                }
            }
            if let Some(token) = page.sync_token {
                if token.get().len() > 8192
                    || (page.has_more && !seen.insert(token.get().to_owned()))
                {
                    return Err(Failure::Invalid);
                }
                cursor = Some(token.get().to_owned());
            } else if page.has_more {
                return Err(Failure::Invalid);
            }
            if !page.has_more {
                self.todo_cursor = cursor;
                self.todos = todos;
                let mut entries: Vec<_> =
                    self.todos.values().map(|todo| todo.row.clone()).collect();
                entries.sort_by(|a, b| {
                    (a.finished, std::cmp::Reverse(a.sort), &a.key).cmp(&(
                        b.finished,
                        std::cmp::Reverse(b.sort),
                        &b.key,
                    ))
                });
                let notice = match receipt {
                    Some(TodoReceipt::Saved(key, tag))
                        if self.todos.get(key).is_some_and(|todo| todo.row.tag == tag) =>
                    {
                        Some("待办已同步")
                    }
                    Some(TodoReceipt::Removed(key)) if !self.todos.contains_key(key) => {
                        Some("待办已删除")
                    }
                    Some(_) => Some("暂未核对到待办的云端变更，请刷新"),
                    None => None,
                };
                return Ok(NotesState::Todos { entries, notice });
            }
        }
        Err(Failure::Invalid)
    }

    async fn write_todo(
        &mut self,
        session: &SessionClient,
        transport: &Transport,
        path: &str,
        entity: Value,
        edit: Option<(&str, &str)>,
    ) -> Result<NotesState, Failure> {
        let record = json!({"type": "entity", "contentJson": entity}).to_string();
        let mut fields = vec![("record", record.as_str())];
        if let Some((_, tag)) = edit {
            fields.push(("eTag", tag));
        }
        let reply = session
            .resource(transport, "todo_save", Method::POST, path, &fields)
            .await?;
        parse::<serde::de::IgnoredAny>(&reply)?;
        let data: TodoAck<'_> = serde_json::from_str(
            serde_json::from_slice::<TodoEnvelope<'_>>(&reply)
                .map_err(|_| Failure::Invalid)?
                .data
                .get(),
        )
        .map_err(|_| Failure::Invalid)?;
        if data.conflict_type.is_some() || data.conflict_record.is_some() {
            return Err(Failure::Invalid);
        }
        let saved = data.record.ok_or(Failure::Invalid)?;
        let key = scalar(saved.id)?;
        let tag = scalar(saved.tag)?;
        if edit
            .is_some_and(|(previous_key, previous_tag)| key != previous_key || tag == previous_tag)
        {
            return Err(Failure::Invalid);
        }
        self.read_todos(session, transport, Some(TodoReceipt::Saved(&key, &tag)))
            .await
    }
}

#[derive(Deserialize)]
struct TodoEnvelope<'a> {
    #[serde(borrow)]
    data: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TodoAck<'a> {
    #[serde(borrow)]
    conflict_type: Option<&'a RawValue>,
    #[serde(borrow)]
    conflict_record: Option<&'a RawValue>,
    #[serde(borrow)]
    record: Option<TodoVersion<'a>>,
}

#[derive(Deserialize)]
struct TodoVersion<'a> {
    #[serde(borrow)]
    id: &'a RawValue,
    #[serde(rename = "eTag", borrow)]
    tag: &'a RawValue,
}

enum TodoReceipt<'a> {
    Saved(&'a str, &'a str),
    Removed(&'a str),
}
