//! One session's transcript, normalized across the tools that keep one.
//!
//! opencode keeps messages in a SQLite store and claude keeps them as JSONL lines; the chat pane
//! renders neither, it renders [`Block`]s. Every read here is read-only and page-sized: a real
//! opencode session carries thousands of messages in a 585 MB store, and a real claude transcript
//! is 29 MB, so nothing loads a whole store or a whole file.
//!
//! opencode has two models and both are still in the store. `session_message` / `session_part` is
//! what it writes today; `message` / `part` is the older one, and **v2 holds a migrated copy of it**
//! (on this machine 4,077 of 4,422 v1 messages exist in both). So v2 is authoritative and v1 is
//! read only for the messages v2 does not have - a union would show that history twice.
//!
//! Assistant content in v2 has two shapes as well, split by message: either inline in
//! `session_message.data.content` (35,035 of 39,757 rows on this machine) or as `session_part`
//! rows (4,669 messages). No message uses both, and both are read.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

/// A part's JSON longer than this is truncated when shown raw, so a schema nobody has seen cannot
/// put an unbounded string into the pane.
const MAX_RAW_BYTES: usize = 4096;

/// How much of a running shell's own log a window shows: the end of it, not the whole of it.
const SHELL_TAIL_BYTES: u64 = 64 * 1024;

/// The default page, in messages. A message expands fully, so the blocks a page returns can be
/// several times this.
const DEFAULT_PAGE: u32 = 60;
const MAX_PAGE: u32 = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// "user" | "assistant" | "tool"
    pub role: String,
    /// "text" | "reasoning" | "tool" | "file" | "patch" | "unknown"
    pub kind: String,
    pub at_ms: i64,
    pub text: Option<String>,
    pub tool: Option<ToolBlock>,
    /// The original JSON, for a kind this build does not know.
    pub raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolBlock {
    pub name: String,
    pub status: String,
    pub input: Option<String>,
    pub output: Option<String>,
    /// The child session a subagent call runs as, when the store names one. OpenCode keeps it on
    /// the part's own metadata, and it is what opens that subagent's row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationPage {
    pub blocks: Vec<Block>,
    pub has_more: bool,
    /// Where the next older page starts, in a form only the reader that produced it understands.
    /// `None` when this page reached the beginning.
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pi_settings: Option<PiHistorySettings>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiHistorySettings {
    provider: Option<String>,
    model: Option<String>,
    thinking_level: Option<String>,
}

// ---------------------------------------------------------------------------
// opencode
// ---------------------------------------------------------------------------

/// One message, from whichever model holds it, before its content is expanded.
struct MessageHead {
    id: String,
    at_ms: i64,
    body: MessageBody,
}

enum MessageBody {
    /// A `session_message` row: its `type` is the role, and its `data` may hold the content.
    V2 { kind: String, data: String },
    /// A `message` row: the role is in its data, and its content is in the `part` table.
    V1 { role: String },
}

/// One page of an opencode session, oldest first, plus where the next older page starts.
///
/// The page is a run of **messages**, each expanded completely: every block of one message shares
/// its timestamp, so a page cut by time alone would drop the rest of the message it cut through.
pub fn opencode_page(
    store: &Path,
    session_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let conn = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot open the opencode store: {error}"))?;
    let (mut before_ms, mut before_id) = split_cursor(cursor);
    let has_v2 = table_exists(&conn, "session_message");
    let has_v2_parts = table_exists(&conn, "session_part");
    // A recalled turn is not deleted from the store: the service marks the session with the message
    // the conversation was rolled back to, and its own terminal stops drawing from there. This page
    // has to stop there too - measured on this machine, a pane that ignored the marker showed a
    // message the terminal beside it had already dropped as gone, and the two views of one session
    // read as two different conversations.
    let revert = revert_boundary(&conn, session_id);
    // The marker is the page's first cursor: asking for "newer than everything" from a rolled-back
    // session means asking for what precedes the rollback, so the window fills from there and
    // paging older keeps working. Filtering afterwards would leave a short page - or an empty one
    // that claims there is nothing older, which is a conversation the reader cannot scroll back to.
    if cursor.is_none() {
        if let Some((at_ms, at_id)) = &revert {
            before_ms = Some(*at_ms);
            before_id = Some(at_id.clone());
        }
    }
    // One more than the page, so "is there an older one" is answered by the query rather than
    // guessed from a full page.
    let want = i64::from(limit) + 1;

    let mut heads = v2_heads(
        &conn,
        session_id,
        before_ms,
        before_id.as_deref(),
        want,
        has_v2,
    )?;
    heads.extend(v1_heads(
        &conn,
        session_id,
        before_ms,
        before_id.as_deref(),
        want,
        has_v2,
    )?);
    heads.sort_by(|left, right| {
        right
            .at_ms
            .cmp(&left.at_ms)
            .then_with(|| right.id.cmp(&left.id))
    });
    // The boundary belongs to the current model: an id the store cannot place there is not one this
    // page can cut at, and dropping rows on a guess is worse than showing them. What survives is
    // everything the boundary sorts after - the messages written before the rollback - so an older
    // page keeps all of itself and a page reaching past the boundary keeps only its tail.
    if let Some((at_ms, at_id)) = revert {
        heads.retain(|head| (head.at_ms, &head.id) < (at_ms, &at_id));
    }

    let has_more = heads.len() as i64 > i64::from(limit);
    heads.truncate(limit as usize);
    let next_cursor = heads.last().map(|head| join_cursor(head.at_ms, &head.id));
    heads.reverse();

    let mut blocks = Vec::new();
    for head in &heads {
        expand(&conn, head, has_v2_parts, &mut blocks)?;
    }
    Ok(ConversationPage {
        blocks,
        has_more,
        next_cursor,
        pi_settings: None,
    })
}

/// The message a session was rolled back to, from the marker the service keeps on the session.
///
/// `session_v2.revert` is `{"messageID": "msg_…", "files": [...]}`, written by the service's own
/// revert; the message it names is where the conversation now ends, and it is the one the reader
/// re-edits. Every model of the store gets asked, because the marker outlives the schema change and
/// a session may carry it either way. The message's own stamp comes back with it: the page is a
/// window, so the boundary is compared by time rather than looked up among the rows on screen.
fn revert_boundary(conn: &Connection, session_id: &str) -> Option<(i64, String)> {
    for table in ["session_v2", "session"] {
        if !table_exists(conn, table) {
            continue;
        }
        let Ok(raw) = conn.query_row(
            &format!("SELECT revert FROM {table} WHERE id = ?1"),
            [session_id],
            |row| row.get::<_, Option<String>>(0),
        ) else {
            continue;
        };
        let Some(raw) = raw.filter(|text| !text.trim().is_empty()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(message) = value["messageID"].as_str().filter(|id| !id.is_empty()) else {
            continue;
        };
        for body in ["session_message", "message"] {
            if !table_exists(conn, body) {
                continue;
            }
            if let Ok(at_ms) = conn.query_row(
                &format!("SELECT time_created FROM {body} WHERE id = ?1"),
                [message],
                |row| row.get::<_, i64>(0),
            ) {
                return Some((at_ms, message.to_string()));
            }
        }
    }
    None
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get::<_, i64>(0),
    )
    .map(|count| count > 0)
    .unwrap_or(false)
}

/// The cursor an opencode page hands back: `"{time_created}:{message_id}"`.
fn join_cursor(at_ms: i64, id: &str) -> String {
    format!("{at_ms}:{id}")
}

/// The boundary a cursor names, or "the newest page" when there is none to read.
fn split_cursor(cursor: Option<&str>) -> (Option<i64>, Option<String>) {
    let Some(text) = cursor else {
        return (None, None);
    };
    let Some((at, id)) = text.split_once(':') else {
        return (None, None);
    };
    match at.parse::<i64>() {
        Ok(at_ms) if !id.is_empty() => (Some(at_ms), Some(id.to_string())),
        _ => (None, None),
    }
}

fn v2_heads(
    conn: &Connection,
    session_id: &str,
    before_ms: Option<i64>,
    before_id: Option<&str>,
    want: i64,
    has_v2: bool,
) -> Result<Vec<MessageHead>, String> {
    if !has_v2 {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT id, time_created, type, data FROM session_message
             WHERE session_id = ?1 AND (?2 IS NULL OR (time_created, id) < (?2, ?3))
             ORDER BY time_created DESC, id DESC
             LIMIT ?4",
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    let rows = stmt
        .query_map(
            rusqlite::params![session_id, before_ms, before_id, want],
            |row| {
                Ok(MessageHead {
                    id: row.get(0)?,
                    at_ms: row.get(1)?,
                    body: MessageBody::V2 {
                        kind: row.get(2)?,
                        data: row.get(3)?,
                    },
                })
            },
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read the opencode store: {error}"))
}

/// The messages the newer model does not hold.
///
/// `NOT EXISTS` is what keeps the migration from doubling the transcript; a store with no v2 table
/// has nothing to exclude.
fn v1_heads(
    conn: &Connection,
    session_id: &str,
    before_ms: Option<i64>,
    before_id: Option<&str>,
    want: i64,
    has_v2: bool,
) -> Result<Vec<MessageHead>, String> {
    let sql = if has_v2 {
        "SELECT m.id, m.time_created, m.data FROM message m
         WHERE m.session_id = ?1
           AND NOT EXISTS (SELECT 1 FROM session_message s WHERE s.id = m.id)
           AND (?2 IS NULL OR (m.time_created, m.id) < (?2, ?3))
         ORDER BY m.time_created DESC, m.id DESC
         LIMIT ?4"
    } else {
        "SELECT m.id, m.time_created, m.data FROM message m
         WHERE m.session_id = ?1 AND (?2 IS NULL OR (m.time_created, m.id) < (?2, ?3))
         ORDER BY m.time_created DESC, m.id DESC
         LIMIT ?4"
    };
    let mut stmt = conn
        .prepare(sql)
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    let rows = stmt
        .query_map(
            rusqlite::params![session_id, before_ms, before_id, want],
            |row| {
                let data: String = row.get(2)?;
                Ok(MessageHead {
                    id: row.get(0)?,
                    at_ms: row.get(1)?,
                    body: MessageBody::V1 {
                        role: role_of(&data),
                    },
                })
            },
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read the opencode store: {error}"))
}

fn role_of(message_data: &str) -> String {
    serde_json::from_str::<Value>(message_data)
        .ok()
        .and_then(|value| {
            value
                .get("role")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "assistant".to_string())
}

fn expand(
    conn: &Connection,
    head: &MessageHead,
    has_v2_parts: bool,
    out: &mut Vec<Block>,
) -> Result<(), String> {
    match &head.body {
        MessageBody::V1 { role } => expand_v1(conn, head, role, out),
        MessageBody::V2 { kind, data } => {
            expand_v2(conn, head, kind, data, has_v2_parts, out);
            Ok(())
        }
    }
}

fn expand_v1(
    conn: &Connection,
    head: &MessageHead,
    role: &str,
    out: &mut Vec<Block>,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(
            "SELECT id, time_created, data FROM part
             WHERE message_id = ?1 ORDER BY time_created, id",
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    let rows = stmt
        .query_map([&head.id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    for row in rows {
        let (id, at_ms, data) =
            row.map_err(|error| format!("cannot read the opencode store: {error}"))?;
        let Ok(part) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if let Some(block) = item_block(&id, role, at_ms, &part, &data) {
            out.push(block);
        }
    }
    Ok(())
}

fn expand_v2(
    conn: &Connection,
    head: &MessageHead,
    kind: &str,
    data: &str,
    has_v2_parts: bool,
    out: &mut Vec<Block>,
) {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return;
    };
    match kind {
        // The user's own words, and the files they attached. An attachment is a data URL of
        // unbounded size, so only what the file is gets through.
        "user" => {
            let text = value.get("text").and_then(Value::as_str).unwrap_or("");
            if !text.is_empty() {
                out.push(Block {
                    id: format!("{}:text", head.id),
                    turn_id: None,
                    role: "user".to_string(),
                    kind: "text".to_string(),
                    at_ms: head.at_ms,
                    text: Some(text.to_string()),
                    tool: None,
                    raw: None,
                });
            }
            if let Some(files) = value.get("files").and_then(Value::as_array) {
                for (index, file) in files.iter().enumerate() {
                    out.push(Block {
                        id: format!("{}:file:{index}", head.id),
                        turn_id: None,
                        role: "user".to_string(),
                        kind: "file".to_string(),
                        at_ms: head.at_ms,
                        text: Some(file_label(file)),
                        tool: None,
                        raw: None,
                    });
                }
            }
        }
        "assistant" => {
            let content = value.get("content").and_then(Value::as_array);
            if let Some(items) = content.filter(|items| !items.is_empty()) {
                for (index, item) in items.iter().enumerate() {
                    let id = format!("{}:content:{index}", head.id);
                    let raw = item.to_string();
                    if let Some(block) = item_block(&id, "assistant", head.at_ms, item, &raw) {
                        out.push(block);
                    }
                }
                return;
            }
            if has_v2_parts {
                expand_v2_parts(conn, head, out);
            }
        }
        // Bookkeeping and the tool's own notes, not the conversation.
        "idle" | "system" | "compaction" | "synthetic" | "model-switched" | "location-switched"
        | "agent-switched" | "skill" | "shell" => {}
        // A background unit a session started: a subagent's task. It is not the parent's
        // conversation, but it is what the parent is waiting for, so it is drawn as one line.
        "task" => {
            let title = ["description", "title", "prompt", "id"]
                .iter()
                .find_map(|key| value.get(*key).and_then(Value::as_str))
                .unwrap_or("task");
            let status = value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("running")
                .to_string();
            out.push(Block {
                id: format!("{}:task", head.id),
                turn_id: None,
                role: "tool".to_string(),
                kind: "tool".to_string(),
                at_ms: head.at_ms,
                text: None,
                tool: Some(ToolBlock {
                    name: value
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("subagent")
                        .to_string(),
                    status,
                    input: Some(title.to_string()),
                    output: value
                        .get("childSessionId")
                        .or_else(|| value.get("child_session_id"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    child_session_id: value
                        .get("childSessionId")
                        .or_else(|| value.get("child_session_id"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }),
                raw: None,
            });
        }
        _ => out.push(Block {
            id: format!("{}:unknown", head.id),
            turn_id: None,
            role: kind.to_string(),
            kind: "unknown".to_string(),
            at_ms: head.at_ms,
            text: None,
            tool: None,
            raw: Some(truncate(data)),
        }),
    }
}

/// The parts of a message that keeps them in the other table.
fn expand_v2_parts(conn: &Connection, head: &MessageHead, out: &mut Vec<Block>) {
    let Ok(mut stmt) = conn
        .prepare("SELECT ordinal, data FROM session_part WHERE message_id = ?1 ORDER BY ordinal")
    else {
        return;
    };
    let Ok(rows) = stmt.query_map([&head.id], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    }) else {
        return;
    };
    for row in rows.flatten() {
        let (ordinal, data) = row;
        let Ok(part) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        let id = format!("{}:part:{ordinal}", head.id);
        if let Some(block) = item_block(&id, "assistant", head.at_ms, &part, &data) {
            out.push(block);
        }
    }
}

/// One piece of content, from either model's shape: both are `{ type, ... }`.
fn item_block(id: &str, role: &str, at_ms: i64, item: &Value, raw: &str) -> Option<Block> {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let plain = |kind: &str, role: &str, text: Option<String>| Block {
        id: id.to_string(),
        turn_id: None,
        role: role.to_string(),
        kind: kind.to_string(),
        at_ms,
        text,
        tool: None,
        raw: None,
    };
    Some(match kind {
        // Bookkeeping, not content: turn boundaries and the token counts they carry.
        "step-start" | "step-finish" | "compaction" => return None,
        "text" => plain(
            "text",
            role,
            item.get("text").and_then(Value::as_str).map(str::to_string),
        ),
        "reasoning" => plain(
            "reasoning",
            role,
            item.get("text").and_then(Value::as_str).map(str::to_string),
        ),
        "tool" => tool_block(id, at_ms, item),
        "file" => plain("file", role, Some(file_label(item))),
        // The record of a file change. It carries the file names and a hash, never the diff: the
        // change itself is in the `tool` part that made it, so this says only what moved.
        "patch" => plain("patch", role, Some(patch_files(item))),
        _ => Block {
            id: id.to_string(),
            turn_id: None,
            role: role.to_string(),
            kind: "unknown".to_string(),
            at_ms,
            text: None,
            tool: None,
            raw: Some(truncate(raw)),
        },
    })
}

fn tool_block(id: &str, at_ms: i64, item: &Value) -> Block {
    let state = item.get("state").cloned().unwrap_or(Value::Null);
    Block {
        id: id.to_string(),
        turn_id: None,
        role: "tool".to_string(),
        kind: "tool".to_string(),
        at_ms,
        text: None,
        tool: Some(ToolBlock {
            name: item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string(),
            status: state
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            input: tool_input(state.get("input")),
            output: tool_output(&state),
            // A subagent runs as a child session, and opencode names it on the part's metadata.
            // Nothing else in the block is that id, and the pane needs it to open the row.
            child_session_id: state
                .get("metadata")
                .and_then(|meta| {
                    meta.get("sessionID")
                        .or_else(|| meta.get("sessionId"))
                        .or_else(|| meta.get("childSessionId"))
                })
                .and_then(Value::as_str)
                .filter(|id| id.starts_with("ses"))
                .map(str::to_string),
        }),
        raw: None,
    }
}

/// A call's arguments as text: an object serialised, or the raw string a streaming call carries
/// before its JSON has finished arriving.
fn tool_input(input: Option<&Value>) -> Option<String> {
    match input {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// A call's answer: v2 keeps it as content blocks, v1 as a string, and a failure as an error.
fn tool_output(state: &Value) -> Option<String> {
    if let Some(items) = state.get("content").and_then(Value::as_array) {
        let text = items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return Some(text);
        }
    }
    if let Some(text) = state.get("output").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    state.get("error").map(|error| {
        error
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string())
    })
}

/// What a file is, from either model's attachment shape. The payload is never included.
fn file_label(file: &Value) -> String {
    match (
        file.get("name")
            .or_else(|| file.get("filename"))
            .and_then(Value::as_str),
        file["mime"]
            .as_str()
            .or_else(|| image_uri(file).map(|(_, mime)| mime)),
    ) {
        (Some(name), Some(mime)) => format!("{name} ({mime})"),
        (Some(name), None) => name.to_string(),
        (None, Some(mime)) => format!("file ({mime})"),
        (None, None) => "file".to_string(),
    }
}

/// Whether a file part carries a picture this pane could draw on request.
///
/// The payload is a data URL of unbounded size, so a page never carries it: the pane draws the
/// name and asks for the bytes only when the reader clicks. `None` means the payload is not
/// something an `<img>` can take.
fn image_url_of(file: &Value) -> Option<String> {
    let mime = file["mime"].as_str();
    if mime.is_some_and(|mime| !image_mime(mime)) {
        return None;
    }
    if let Some((url, _)) = image_uri(file) {
        return Some(url.to_string());
    }
    image_data_url(mime?, file["data"].as_str()?)
}

fn image_uri(file: &Value) -> Option<(&str, &str)> {
    for url in [file["url"].as_str(), file["uri"].as_str()]
        .into_iter()
        .flatten()
    {
        if let Some((header, body)) = url
            .strip_prefix("data:")
            .and_then(|url| url.split_once(','))
        {
            let mime = header.split(';').next().unwrap_or_default();
            if image_mime(mime) && !body.is_empty() {
                return Some((url, mime));
            }
        }
    }
    None
}

pub(super) fn image_mime(mime: &str) -> bool {
    mime.strip_prefix("image/").is_some_and(|subtype| {
        !subtype.is_empty()
            && subtype.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-' | b'_')
            })
    })
}

fn image_data_url(mime: &str, data: &str) -> Option<String> {
    (image_mime(mime) && !data.trim().is_empty()).then(|| format!("data:{mime};base64,{data}"))
}

/// The files a `patch` part names, as one line.
fn patch_files(part: &Value) -> String {
    let files: Vec<&str> = part
        .get("files")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    match files.as_slice() {
        [] => "patch".to_string(),
        [only] => (*only).to_string(),
        many => truncate(&many.join(", ")),
    }
}

// ---------------------------------------------------------------------------
// claude
// ---------------------------------------------------------------------------

/// One page of the active pi branch, oldest first.
pub fn pi_page(
    root: &Path,
    session_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let path = super::pi::session_path(root, session_id)?;
    pi_page_at(&path, cursor, limit)
}

fn pi_page_at(path: &Path, cursor: Option<&str>, limit: u32) -> Result<ConversationPage, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let entries: Vec<Value> = content
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let by_id: HashMap<&str, &Value> = entries
        .iter()
        .filter_map(|entry| Some((entry.get("id")?.as_str()?, entry)))
        .collect();
    let (leaf, end) = match cursor.and_then(|id| by_id.get(id).copied()) {
        Some(entry) => {
            let mut branch = Vec::new();
            let mut current = Some(entry);
            while let Some(node) = current {
                branch.push(node);
                current = node
                    .get("parentId")
                    .and_then(Value::as_str)
                    .and_then(|id| by_id.get(id).copied());
            }
            branch.reverse();
            let end = branch
                .iter()
                .filter(|node| pi_entry_is_visible(node))
                .count();
            (Some(entry), Some(end))
        }
        None => (
            entries
                .iter()
                .rev()
                .find(|entry| entry["type"] != "session" && entry["id"].is_string()),
            None,
        ),
    };
    let Some(leaf) = leaf else {
        return Ok(ConversationPage {
            blocks: Vec::new(),
            has_more: false,
            next_cursor: None,
            pi_settings: None,
        });
    };
    let mut branch = Vec::new();
    let mut branch_ids = HashMap::new();
    let mut current = Some(leaf);
    while let Some(entry) = current {
        branch.push(entry);
        branch_ids.insert(entry["id"].as_str().unwrap_or_default(), entry);
        current = entry
            .get("parentId")
            .and_then(Value::as_str)
            .and_then(|id| by_id.get(id).copied());
    }
    branch.reverse();
    let pi_settings = cursor.is_none().then(|| pi_history_settings(&branch));
    let visible: Vec<_> = branch
        .into_iter()
        .filter(|entry| pi_entry_is_visible(entry))
        .collect();
    let take = limit.max(1) as usize;
    let end = end.unwrap_or(visible.len()).min(visible.len());
    let start = end.saturating_sub(take);
    let page = &visible[start..end];
    let next_cursor = start
        .checked_sub(1)
        .and_then(|index| visible[index].get("id")?.as_str().map(str::to_string));
    Ok(ConversationPage {
        blocks: pi_blocks(page, &branch_ids),
        has_more: start > 0,
        next_cursor,
        pi_settings,
    })
}

fn pi_history_settings(branch: &[&Value]) -> PiHistorySettings {
    let mut settings = PiHistorySettings {
        provider: None,
        model: None,
        thinking_level: None,
    };
    for entry in branch {
        let (provider, model) = match entry["type"].as_str() {
            Some("model_change") => (&entry["provider"], &entry["modelId"]),
            Some("message") if entry["message"]["role"] == "assistant" => {
                (&entry["message"]["provider"], &entry["message"]["model"])
            }
            Some("thinking_level_change") => {
                if let Some(level) = entry["thinkingLevel"].as_str() {
                    settings.thinking_level = Some(level.into());
                }
                continue;
            }
            _ => continue,
        };
        if let (Some(provider), Some(model)) = (provider.as_str(), model.as_str()) {
            settings.provider = Some(provider.into());
            settings.model = Some(model.into());
        }
    }
    settings
}

fn pi_entry_is_visible(entry: &Value) -> bool {
    match entry.get("type").and_then(Value::as_str) {
        Some("message") => matches!(
            entry.pointer("/message/role").and_then(Value::as_str),
            Some("user" | "assistant" | "toolResult")
        ),
        Some("compaction") => true,
        _ => false,
    }
}

fn pi_blocks(entries: &[&Value], branch: &HashMap<&str, &Value>) -> Vec<Block> {
    let mut results = HashMap::new();
    for entry in branch.values() {
        let message = &entry["message"];
        if message["role"].as_str() == Some("toolResult") {
            if let Some(id) = message["toolCallId"].as_str() {
                results.insert(
                    id.to_string(),
                    (
                        pi_tool_result_text(&message["content"]),
                        if message["isError"].as_bool() == Some(true) {
                            "error"
                        } else {
                            "completed"
                        }
                        .to_string(),
                    ),
                );
            }
        }
    }
    let mut blocks = Vec::new();
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) == Some("compaction") {
            blocks.push(Block {
                id: format!("{}:compaction", entry["id"].as_str().unwrap_or("")),
                turn_id: None,
                role: "assistant".into(),
                kind: "text".into(),
                at_ms: entry
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(super::stats::iso_ms)
                    .unwrap_or(0),
                text: entry["summary"].as_str().map(str::to_string),
                tool: None,
                raw: None,
            });
            continue;
        }
        let message = &entry["message"];
        // A tool result is folded into the call that asked for it (`results` above). Drawing the
        // result as its own text block is what put a raw shell dump in the middle of the answer.
        if message["role"].as_str() == Some("toolResult") {
            continue;
        }
        let role = match message["role"].as_str().unwrap_or("") {
            "user" => "user",
            "assistant" => "assistant",
            _ => continue,
        };
        let id = entry["id"].as_str().unwrap_or("");
        let at_ms = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .or_else(|| message["timestamp"].as_i64())
            .unwrap_or(0);
        let mut push_content = |index: usize, item: &Value| {
            let kind = item["type"].as_str().unwrap_or("text");
            match kind {
                "text" => {
                    if let Some(text) = item["text"].as_str() {
                        blocks.push(Block {
                            id: format!("{id}:{index}"),
                            turn_id: None,
                            role: role.into(),
                            kind: "text".into(),
                            at_ms,
                            text: Some(text.into()),
                            tool: None,
                            raw: None,
                        });
                    }
                }
                "thinking" => {
                    if let Some(text) = item["thinking"].as_str() {
                        blocks.push(Block {
                            id: format!("{id}:{index}"),
                            turn_id: None,
                            role: "assistant".into(),
                            kind: "reasoning".into(),
                            at_ms,
                            text: Some(text.into()),
                            tool: None,
                            raw: None,
                        });
                    }
                }
                "image" => blocks.push(Block {
                    id: format!("{id}:{index}"),
                    turn_id: None,
                    role: role.into(),
                    kind: "file".into(),
                    at_ms,
                    text: Some(format!(
                        "image ({})",
                        item["mimeType"].as_str().unwrap_or("image/unknown")
                    )),
                    tool: None,
                    raw: Some(item.to_string()),
                }),
                "toolCall" => {
                    let call = item["id"].as_str().unwrap_or("");
                    let result = results.get(call);
                    blocks.push(Block {
                        id: format!("{id}:{index}"),
                        turn_id: None,
                        role: "tool".into(),
                        kind: "tool".into(),
                        at_ms,
                        text: None,
                        tool: Some(ToolBlock {
                            name: item["name"].as_str().unwrap_or("tool").into(),
                            status: result
                                .map(|entry| entry.1.clone())
                                .unwrap_or_else(|| "pending".into()),
                            input: item.get("arguments").map(Value::to_string),
                            output: result.map(|entry| entry.0.clone()),
                            child_session_id: None,
                        }),
                        raw: None,
                    });
                }
                _ => {}
            }
        };
        match &message["content"] {
            Value::String(text) => blocks.push(Block {
                id: format!("{id}:0"),
                turn_id: None,
                role: role.into(),
                kind: "text".into(),
                at_ms,
                text: Some(text.clone()),
                tool: None,
                raw: None,
            }),
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    push_content(index, item);
                }
            }
            _ if role == "tool" => blocks.push(Block {
                id: format!("{id}:0"),
                turn_id: None,
                role: "tool".into(),
                kind: "text".into(),
                at_ms,
                text: Some(message["content"].as_str().unwrap_or("").into()),
                tool: None,
                raw: None,
            }),
            _ => {}
        }
    }
    blocks
}

fn pi_image_at(path: &Path, block_id: &str) -> Option<String> {
    let (entry_id, index) = block_id.rsplit_once(':')?;
    let index = index.parse::<usize>().ok()?;
    let content = std::fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["type"].as_str() != Some("message") || entry["id"].as_str() != Some(entry_id) {
            continue;
        }
        let item = entry.pointer("/message/content")?.as_array()?.get(index)?;
        if item["type"].as_str() != Some("image") {
            return None;
        }
        let mime = item["mimeType"].as_str()?;
        return image_data_url(mime, item["data"].as_str()?);
    }
    None
}

fn pi_tool_result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// One page of a claude session, oldest first.
///
/// The transcript is `projects/<flattened cwd>/<session-id>.jsonl`, and a session's file can sit
/// under a directory named after a cwd it does not report today - so the id is what is searched
/// for, not the project. The file is read from its end in growing windows: a real transcript is
/// tens of megabytes and only its tail is needed for a page.
pub fn claude_page(
    store_root: &Path,
    session_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let path = claude_transcript(store_root, session_id)
        .ok_or_else(|| format!("no transcript for session {session_id}"))?;
    let file_length = std::fs::metadata(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?
        .len();
    let length = cursor
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(file_length)
        .min(file_length);
    let mut window: u64 = 1 << 20;
    loop {
        let start = length.saturating_sub(window);
        let mut file = std::fs::File::open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        file.seek(SeekFrom::Start(start))
            .map_err(|error| format!("cannot seek {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(length - start)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let mut offset = start;
        let lines: Vec<_> = bytes
            .split_inclusive(|byte| *byte == b'\n')
            .map(|line| {
                let position = offset;
                offset += line.len() as u64;
                (position, line)
            })
            .skip(usize::from(start > 0))
            .collect();
        let (blocks, position, has_older_blocks) = claude_blocks(&lines, limit);
        if blocks.len() as u32 >= limit || start == 0 {
            let next_cursor = position.map(|position| position.to_string());
            return Ok(ConversationPage {
                blocks,
                has_more: has_older_blocks || start > 0,
                next_cursor,
                pi_settings: None,
            });
        }
        window = window.saturating_mul(4);
    }
}

/// The transcript file for a session, wherever the project directory that holds it is named.
///
/// `transcripts/` is searched beside `projects/` because both exist in the wild (the same note
/// `claude.rs` makes for the session list).
pub(crate) fn claude_transcript(store_root: &Path, session_id: &str) -> Option<std::path::PathBuf> {
    let key = (store_root.to_path_buf(), session_id.to_string());
    if let Some(hit) = transcript_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).cloned())
    {
        // The panel reads the same session every four seconds, and this lookup reads every project
        // directory of the store. The cached path is only answered while the file is still there:
        // a transcript deleted or moved between two reads is looked for again by the walk.
        if hit.is_file() {
            return Some(hit);
        }
    }
    let file = format!("{session_id}.jsonl");
    for folder in ["projects", "transcripts"] {
        let Ok(entries) = std::fs::read_dir(store_root.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(&file);
            if candidate.is_file() {
                remember_transcript(key, candidate.clone());
                return Some(candidate);
            }
        }
    }
    if let Ok(mut cache) = transcript_cache().lock() {
        cache.remove(&key);
    }
    None
}

/// Where each session's transcript was last found, so a poll does not walk every project directory.
fn transcript_cache() -> &'static Mutex<HashMap<(std::path::PathBuf, String), std::path::PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<(std::path::PathBuf, String), std::path::PathBuf>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remember_transcript(key: (std::path::PathBuf, String), path: std::path::PathBuf) {
    let Ok(mut cache) = transcript_cache().lock() else {
        return;
    };
    // One entry per session the pane has looked at, and a bound so a long-running app cannot grow
    // it without end.
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(key, path);
}

/// The content blocks in `lines`, oldest first, and whether the window holds more.
///
/// Lines are walked newest first because a tool's result arrives on a line of its own, after the
/// call it answers; remembering the results on the way back lets each call be given its own.
///
fn claude_blocks(lines: &[(u64, &[u8])], limit: u32) -> (Vec<Block>, Option<u64>, bool) {
    let mut results: HashMap<String, (String, String)> = HashMap::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut has_older_blocks = false;
    let mut oldest = None;
    for &(position, line) in lines.iter().rev() {
        let line = String::from_utf8_lossy(line);
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(message) = value.get("message") else {
            continue;
        };
        let content = message.get("content");
        // A tool's answer is not a message of its own.
        if let Some(items) = content.and_then(Value::as_array) {
            for item in items {
                if item.get("type").and_then(Value::as_str) == Some("tool_result") {
                    if let Some(id) = item.get("tool_use_id").and_then(Value::as_str) {
                        let output = tool_result_text(item);
                        let status = if item.get("is_error").and_then(Value::as_bool) == Some(true)
                        {
                            "error"
                        } else {
                            "completed"
                        };
                        results.insert(id.to_string(), (output, status.to_string()));
                    }
                }
            }
        }
        if kind != "user" && kind != "assistant" {
            continue;
        }
        // Resumed background jobs emit user records with an origin instead of isMeta.
        if value.get("isMeta").and_then(Value::as_bool) == Some(true)
            || (kind == "user"
                && value.pointer("/origin/kind").and_then(Value::as_str)
                    == Some("task-notification"))
        {
            continue;
        }
        let at_ms = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        let id = claude_line_id(&value, &line);
        let mut line_blocks = claude_line_blocks(&id, kind, at_ms, content, &results);
        if !line_blocks.is_empty() {
            if blocks.len() as u32 >= limit {
                has_older_blocks = true;
                break;
            }
            oldest = Some(position);
        }
        line_blocks.reverse();
        blocks.extend(line_blocks);
    }
    blocks.reverse();
    (blocks, oldest, has_older_blocks)
}

fn claude_line_id(value: &Value, line: &str) -> String {
    if let Some(id) = value["uuid"].as_str().filter(|id| !id.is_empty()) {
        return id.to_string();
    }
    // Older image records can lack both a UUID and a timestamp.
    let mut hash = DefaultHasher::new();
    line.trim().hash(&mut hash);
    format!("line-{:016x}", hash.finish())
}

fn claude_line_blocks(
    id_base: &str,
    kind: &str,
    at_ms: i64,
    content: Option<&Value>,
    results: &HashMap<String, (String, String)>,
) -> Vec<Block> {
    let mut out = Vec::new();
    let mut nested_images = Vec::new();
    let mut push = |kind: &str,
                    role: &str,
                    text: Option<String>,
                    tool: Option<ToolBlock>,
                    raw: Option<String>,
                    index: usize| {
        out.push(Block {
            id: format!("{id_base}-{index}"),
            turn_id: None,
            role: role.to_string(),
            kind: kind.to_string(),
            at_ms,
            text,
            tool,
            raw,
        });
    };
    match content {
        Some(Value::String(text)) => push("text", kind, Some(text.clone()), None, None, 0),
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => push(
                        "text",
                        kind,
                        item.get("text").and_then(Value::as_str).map(str::to_string),
                        None,
                        None,
                        index,
                    ),
                    "thinking" => push(
                        "reasoning",
                        kind,
                        item.get("thinking")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        None,
                        None,
                        index,
                    ),
                    // A picture the reader sent or a tool returned: a file block, so the pane draws
                    // it as one and asks for the bytes only when it is clicked.
                    "image" => {
                        let mime = item
                            .get("source")
                            .and_then(|source| source.get("media_type"))
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        push(
                            "file",
                            kind,
                            Some(format!("image ({mime})")),
                            None,
                            None,
                            index,
                        );
                    }
                    "tool_use" => {
                        let call = item.get("id").and_then(Value::as_str).unwrap_or("");
                        let answered = results.get(call);
                        push(
                            "tool",
                            "tool",
                            None,
                            Some(ToolBlock {
                                name: item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("tool")
                                    .to_string(),
                                status: answered
                                    .map(|(_, status)| status.clone())
                                    .unwrap_or_else(|| "pending".to_string()),
                                input: item.get("input").map(|input| input.to_string()),
                                output: answered.map(|(output, _)| output.clone()),
                                child_session_id: None,
                            }),
                            None,
                            index,
                        );
                    }
                    "tool_result" => {
                        if let Some(images) = item["content"].as_array() {
                            for (image_index, image) in images.iter().enumerate() {
                                if image["type"].as_str() != Some("image") {
                                    continue;
                                }
                                let mime = image["source"]["media_type"]
                                    .as_str()
                                    .unwrap_or("image/png");
                                nested_images.push(Block {
                                    id: format!("{id_base}-{index}:image:{image_index}"),
                                    turn_id: None,
                                    role: kind.to_string(),
                                    kind: "file".to_string(),
                                    at_ms,
                                    text: Some(format!("image ({mime})")),
                                    tool: None,
                                    raw: None,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    drop(push);
    out.extend(nested_images);
    out.sort_by_key(|block| {
        block
            .id
            .strip_prefix(&format!("{id_base}-"))
            .and_then(|suffix| suffix.split(':').next())
            .and_then(|index| index.parse::<usize>().ok())
            .unwrap_or(usize::MAX)
    });
    out
}

/// A tool result's content: a string, or a list of text blocks.
fn tool_result_text(item: &Value) -> String {
    match item.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn truncate(text: &str) -> String {
    if text.len() <= MAX_RAW_BYTES {
        return text.to_string();
    }
    let mut end = MAX_RAW_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The bytes of one picture in a transcript, as a data URL, for a block the reader clicked.
///
/// Read on demand rather than with the page: a page holds dozens of blocks and an attachment can be
/// megabytes, so a page that carried its pictures would be the whole conversation in one response.
#[tauri::command]
pub async fn conversation_image(
    tool: String,
    session_id: String,
    block_id: String,
) -> Result<Option<String>, String> {
    super::delete::validate_session_id(&session_id)?;
    match tool.as_str() {
        "codex" => {
            let db =
                super::codex::default_db_path().ok_or("cannot locate the Codex thread database")?;
            crate::modules::fs::blocking(move || {
                super::codex_history::image(&db, &session_id, &block_id).map(Some)
            })
            .await
        }
        "pi" => {
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            crate::modules::fs::blocking(move || {
                let path = super::pi::session_path(&root, &session_id)?;
                Ok(pi_image_at(&path, &block_id))
            })
            .await
        }
        "opencode" => {
            let store = super::opencode::default_db_path()
                .ok_or("cannot locate the home directory, so the opencode store is unknown")?;
            crate::modules::fs::blocking(move || opencode_image(&store, &session_id, &block_id))
                .await
        }
        "zcode" => {
            let store = super::zcode::default_db_path()
                .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
            crate::modules::fs::blocking(move || {
                super::zcode_history::image(&store, &session_id, &block_id)
            })
            .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || claude_image(&root, &session_id, &block_id)).await
        }
        "dsh" => {
            let home = super::dsh::home_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            let root = super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            let attachments = super::dsh_history::attachment_root(&home);
            crate::modules::fs::blocking(move || {
                super::dsh_history::image(&attachments, &root, &session_id, &block_id)
            })
            .await
        }
        other => Err(format!("unsupported tool: {other}")),
    }
}

pub(super) fn opencode_image(
    store: &Path,
    session_id: &str,
    block_id: &str,
) -> Result<Option<String>, String> {
    let conn = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot open the opencode store: {error}"))?;
    let target = block_id.rsplit_once(':').and_then(|(prefix, index)| {
        let (id, kind) = prefix.rsplit_once(':')?;
        Some((id, kind, index.parse::<u32>().ok()?))
    });
    let (row, entry) = match target {
        Some((id, kind @ ("file" | "content"), index)) if table_exists(&conn, "session_message") => {
            let field = if kind == "file" { "files" } else { "content" };
            (conn.query_row(
                "SELECT data FROM session_message WHERE id = ?1 AND session_id = ?2",
                [id, session_id],
                |row| row.get::<_, String>(0),
            ), Some((field, index as usize)))
        }
        Some((id, "part", ordinal)) if table_exists(&conn, "session_part") => (
            conn.query_row(
                "SELECT data FROM session_part WHERE message_id = ?1 AND session_id = ?2 AND ordinal = ?3",
                rusqlite::params![id, session_id, ordinal],
                |row| row.get::<_, String>(0),
            ),
            None,
        ),
        None if table_exists(&conn, "part") => (
            conn.query_row(
                "SELECT data FROM part WHERE id = ?1 AND session_id = ?2",
                [block_id, session_id],
                |row| row.get::<_, String>(0),
            ),
            None,
        ),
        _ => return Ok(None),
    };
    let Some(body) = row
        .optional()
        .map_err(|error| format!("cannot read the opencode store: {error}"))?
    else {
        return Ok(None);
    };
    let Ok(part) = serde_json::from_str::<Value>(&body) else {
        return Ok(None);
    };

    if let Some((field, index)) = entry {
        return Ok(image_url_of(&part[field][index]));
    }
    Ok(image_url_of(&part).or_else(|| {
        part["state"]["content"]
            .as_array()?
            .iter()
            .filter(|item| item["type"].as_str() == Some("file"))
            .find_map(image_url_of)
    }))
}

fn claude_image(root: &Path, session_id: &str, block_id: &str) -> Result<Option<String>, String> {
    let Some(path) = claude_transcript(root, session_id) else {
        return Ok(None);
    };
    let file = std::fs::File::open(&path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    for line in std::io::BufReader::new(file).split(b'\n') {
        let line = line.map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let line = String::from_utf8_lossy(&line);
        if !line.contains("\"image\"") {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let line_id = claude_line_id(&value, &line);
        let Some(suffix) = block_id.strip_prefix(&format!("{line_id}-")) else {
            continue;
        };
        let content = value["message"]["content"].as_array();
        let Some(content) = content else { continue };
        let image = if let Some((outer, nested)) = suffix.split_once(":image:") {
            let (Ok(outer), Ok(nested)) = (outer.parse::<usize>(), nested.parse::<usize>()) else {
                continue;
            };
            content
                .get(outer)
                .filter(|item| item["type"].as_str() == Some("tool_result"))
                .and_then(|item| item["content"].as_array()?.get(nested))
        } else {
            let Ok(index) = suffix.parse::<usize>() else {
                continue;
            };
            content.get(index)
        };
        if let Some(item) = image.filter(|item| item["type"].as_str() == Some("image")) {
            let source = &item["source"];
            return Ok(source["data"].as_str().and_then(|data| {
                image_data_url(source["media_type"].as_str().unwrap_or("image/png"), data)
            }));
        }
    }
    Ok(None)
}

/// What a recall removed from the agent's own store, as opposed to this pane's hidden copy.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecallOutcome {
    pub removed: usize,
}

/// Only persisted blocks can be taken back from an agent's store. Optimistic and question-receipt
/// ids belong to this pane alone.
fn persisted_block_ids(block_ids: &[String]) -> Vec<String> {
    block_ids
        .iter()
        .filter(|id| !id.starts_with("live:") && !id.starts_with("question-answer:"))
        .cloned()
        .collect()
}

/// Write whole JSONL lines back, keeping every raw line the recall did not rewrite.
///
/// A recall removes one turn and, for pi, relinks the entries below it. The rest of the file is
/// the reader's content: a line this build cannot parse, or a truncated tail left by a crash,
/// is copied through as it was rather than dropped because it was not understood.
fn write_jsonl_lines(path: &Path, lines: &[String], trailing_newline: bool) -> Result<(), String> {
    let mut out = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if trailing_newline && !lines.is_empty() {
        out.push('\n');
    }
    let mut temporary = path.to_path_buf();
    temporary.set_extension("recall.tmp");
    std::fs::write(&temporary, out)
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("cannot replace {}: {error}", path.display()))
}

/// Split a JSONL file into its original line strings, keeping whether it ended with a newline.
fn raw_lines(content: &str) -> (Vec<&str>, bool) {
    let trailing_newline = content.ends_with('\n');
    let mut lines: Vec<&str> = content.split('\n').collect();
    if trailing_newline {
        lines.pop();
    }
    (lines, trailing_newline)
}

fn opencode_recall(store: &Path, _session_id: &str, block_ids: &[String]) -> Result<usize, String> {
    let mut conn = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|error| format!("cannot open the opencode store: {error}"))?;
    conn.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|error| format!("cannot wait for the opencode store: {error}"))?;
    let has_v2 = table_exists(&conn, "session_message");
    let has_v2_parts = table_exists(&conn, "session_part");
    let has_v1 = table_exists(&conn, "message");
    let has_v1_parts = table_exists(&conn, "part");

    let mut messages = HashSet::new();
    for block_id in block_ids {
        let candidate = block_id.split(':').next().unwrap_or(block_id).to_string();
        if has_v2
            && row_exists(
                &conn,
                "SELECT COUNT(*) FROM session_message WHERE id = ?1",
                &candidate,
            )?
        {
            messages.insert(candidate.clone());
        }
        if has_v1
            && row_exists(
                &conn,
                "SELECT COUNT(*) FROM message WHERE id = ?1",
                &candidate,
            )?
        {
            messages.insert(candidate.clone());
        }
        if has_v1_parts {
            let message: Option<String> = conn
                .query_row(
                    "SELECT message_id FROM part WHERE id = ?1",
                    [&candidate],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| format!("cannot read the opencode store: {error}"))?;
            if let Some(message) = message {
                messages.insert(message);
            }
        }
    }
    if messages.is_empty() {
        return Ok(0);
    }

    let transaction = conn
        .transaction()
        .map_err(|error| format!("cannot start the opencode recall: {error}"))?;
    for message in &messages {
        // Children first: an old store may not declare foreign keys, but none should be left
        // pointing at a message this pane just took back.
        if has_v2_parts {
            transaction
                .execute("DELETE FROM session_part WHERE message_id = ?1", [message])
                .map_err(|error| format!("cannot remove an opencode part: {error}"))?;
        }
        if has_v2 {
            transaction
                .execute("DELETE FROM session_message WHERE id = ?1", [message])
                .map_err(|error| format!("cannot remove an opencode message: {error}"))?;
        }
        if has_v1_parts {
            transaction
                .execute("DELETE FROM part WHERE message_id = ?1", [message])
                .map_err(|error| format!("cannot remove an opencode part: {error}"))?;
        }
        if has_v1 {
            transaction
                .execute("DELETE FROM message WHERE id = ?1", [message])
                .map_err(|error| format!("cannot remove an opencode message: {error}"))?;
        }
    }
    transaction
        .commit()
        .map_err(|error| format!("cannot commit the opencode recall: {error}"))?;
    Ok(messages.len())
}

fn row_exists(conn: &Connection, sql: &str, id: &str) -> Result<bool, String> {
    conn.query_row(sql, [id], |row| row.get::<_, i64>(0))
        .map(|count| count > 0)
        .map_err(|error| format!("cannot read the opencode store: {error}"))
}

fn claude_recall(root: &Path, session_id: &str, block_ids: &[String]) -> Result<usize, String> {
    let Some(path) = claude_transcript(root, session_id) else {
        return Err("the Claude transcript for this session was not found".to_string());
    };
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let (lines, trailing_newline) = raw_lines(&content);
    let parsed: Vec<Option<Value>> = lines
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let mut remove = HashSet::new();
    let mut matched = HashSet::new();
    let mut calls = HashSet::new();
    for (index, value) in parsed.iter().enumerate() {
        let Some(value) = value else { continue };
        let id = claude_line_id(value, lines[index]);
        for block in block_ids {
            if block == &id || block.strip_prefix(&format!("{id}-")).is_some() {
                matched.insert(block.clone());
                remove.insert(index);
                if let Some(content) = value["message"]["content"].as_array() {
                    for item in content {
                        if item["type"].as_str() == Some("tool_use") {
                            if let Some(call) = item["id"].as_str() {
                                calls.insert(call.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    if matched.is_empty() {
        return Err("the Claude transcript has no record of the block being recalled".to_string());
    }
    // A tool's result is written as a later user line. It is not a message the reader typed, and
    // leaving it behind would leave the answer's machinery half in the transcript.
    for (index, value) in parsed.iter().enumerate() {
        if remove.contains(&index) {
            continue;
        }
        let Some(value) = value else { continue };
        let answers = value["message"]["content"]
            .as_array()
            .map(|content| {
                content.iter().any(|item| {
                    item["type"].as_str() == Some("tool_result")
                        && item["tool_use_id"]
                            .as_str()
                            .map(|id| calls.contains(id))
                            .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if answers {
            remove.insert(index);
        }
    }
    let kept: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| !remove.contains(index))
        .map(|(_, line)| (*line).to_string())
        .collect();
    write_jsonl_lines(&path, &kept, trailing_newline)?;
    Ok(remove.len())
}

// Match the reader's active branch. Call IDs can recur on sibling branches or later turns.
fn pi_include_folded_results(parsed: &[Option<Value>], remove: &mut HashSet<usize>) {
    let by_id: HashMap<_, _> = parsed
        .iter()
        .flatten()
        .filter_map(|entry| Some((entry["id"].as_str()?, entry)))
        .collect();
    let mut current = parsed
        .iter()
        .rev()
        .flatten()
        .find(|entry| entry["type"] != "session" && entry["id"].is_string());
    let mut branch = Vec::new();
    let mut seen = HashSet::new();
    while let Some(entry) = current {
        let Some(id) = entry["id"].as_str() else {
            break;
        };
        if !seen.insert(id) {
            break;
        }
        branch.push((
            parsed
                .iter()
                .position(|candidate| {
                    candidate
                        .as_ref()
                        .is_some_and(|candidate| std::ptr::eq(candidate, entry))
                })
                .unwrap_or(usize::MAX),
            id,
            entry,
        ));
        current = entry["parentId"]
            .as_str()
            .and_then(|parent| by_id.get(parent).copied());
    }
    let mut pending = HashSet::new();
    for (index, _id, entry) in branch.into_iter().rev() {
        if entry["type"] != "message" {
            continue;
        }
        let message = &entry["message"];
        if message["role"] == "toolResult" {
            if message["toolCallId"]
                .as_str()
                .is_some_and(|call| pending.remove(call))
            {
                remove.insert(index);
            }
            continue;
        }
        pending.clear();
        if message["role"] == "assistant" && remove.contains(&index) {
            if let Some(items) = message["content"].as_array() {
                pending.extend(
                    items
                        .iter()
                        .filter(|item| item["type"] == "toolCall")
                        .filter_map(|item| item["id"].as_str())
                        .filter(|call| !call.is_empty()),
                );
            }
        }
    }
}

fn pi_recall(root: &Path, session_id: &str, block_ids: &[String]) -> Result<usize, String> {
    let path = super::pi::session_path(root, session_id)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let (lines, trailing_newline) = raw_lines(&content);
    let parsed: Vec<Option<Value>> = lines
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let requested: HashSet<String> = block_ids
        .iter()
        .filter_map(|id| {
            let id = id.split(':').next().unwrap_or(id);
            (!id.is_empty()).then(|| id.to_string())
        })
        .collect();
    if requested.is_empty() {
        return Ok(0);
    }
    // A requested id that the file no longer holds is not an apparent success: the pane believed
    // it had a persisted turn to take back. Some ids may be absent from a partly written turn,
    // but none of them present means the boundary is not here.
    let mut indices_by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, value) in parsed.iter().enumerate() {
        if let Some(id) = value.as_ref().and_then(|entry| entry["id"].as_str()) {
            indices_by_id.entry(id).or_default().push(index);
        }
    }
    if requested.iter().any(|id| {
        indices_by_id
            .get(id.as_str())
            .is_some_and(|indices| indices.len() != 1)
    }) {
        return Err(
            "the Pi session has ambiguous duplicate ids for the recalled block".to_string(),
        );
    }
    let by_id: HashMap<&str, usize> = indices_by_id
        .iter()
        .filter_map(|(id, indices)| (indices.len() == 1).then_some((*id, indices[0])))
        .collect();
    let mut branch_indices = HashSet::new();
    let mut current = parsed.iter().enumerate().rev().find_map(|(index, value)| {
        let entry = value.as_ref()?;
        (entry["type"] != "session" && entry["id"].is_string()).then_some(index)
    });
    while let Some(index) = current {
        if !branch_indices.insert(index) {
            break;
        }
        let Some(entry) = parsed[index].as_ref() else {
            break;
        };
        if entry["id"].as_str().is_some_and(|id| {
            indices_by_id
                .get(id)
                .is_some_and(|indices| indices.len() != 1)
        }) {
            return Err("the Pi active branch contains an ambiguous duplicate id".to_string());
        }
        let Some(parent) = entry["parentId"].as_str() else {
            break;
        };
        if indices_by_id
            .get(parent)
            .is_some_and(|indices| indices.len() != 1)
        {
            return Err("the Pi active branch has an ambiguous duplicate parent id".to_string());
        }
        current = by_id.get(parent).copied();
    }
    let mut remove: HashSet<usize> = branch_indices
        .into_iter()
        .filter(|index| {
            parsed[*index]
                .as_ref()
                .and_then(|entry| entry["id"].as_str())
                .is_some_and(|id| requested.contains(id))
        })
        .collect();
    if remove.is_empty() {
        return Err("the Pi session has no record of the block being recalled".to_string());
    }
    pi_include_folded_results(&parsed, &mut remove);
    let removed_ids: HashSet<String> = remove
        .iter()
        .filter_map(|index| {
            parsed[*index]
                .as_ref()?
                .get("id")?
                .as_str()
                .map(str::to_string)
        })
        .collect();
    let parents: HashMap<String, String> = parsed
        .iter()
        .filter_map(|value| {
            let entry = value.as_ref()?;
            let id = entry["id"].as_str()?;
            if indices_by_id
                .get(id)
                .is_none_or(|indices| indices.len() != 1)
            {
                return None;
            }
            let parent = entry["parentId"].as_str()?;
            Some((id.to_string(), parent.to_string()))
        })
        .collect();
    let surviving: HashSet<String> = parsed
        .iter()
        .enumerate()
        .filter(|(index, _)| !remove.contains(index))
        .filter_map(|(_, value)| value.as_ref()?.get("id")?.as_str().map(str::to_string))
        .collect();
    let mut kept = Vec::new();
    let mut removed = 0;
    for (index, (line, value)) in lines.iter().zip(parsed.iter()).enumerate() {
        // A line this build cannot parse is still the reader's content: it is copied through
        // verbatim rather than dropped because it was not understood.
        let Some(value) = value else {
            kept.push((*line).to_string());
            continue;
        };
        if value.get("id").and_then(Value::as_str).is_none() {
            kept.push((*line).to_string());
            continue;
        };
        if remove.contains(&index) {
            removed += 1;
            continue;
        }
        let parent = value.get("parentId").and_then(Value::as_str);
        // Only an entry whose parent disappeared is serialized again; every other line keeps the
        // exact spelling the agent wrote.
        let Some(parent) = parent.filter(|parent| removed_ids.contains(*parent)) else {
            kept.push((*line).to_string());
            continue;
        };
        let mut ancestor = parent;
        let mut seen = HashSet::new();
        while seen.insert(ancestor.to_string()) {
            if indices_by_id
                .get(ancestor)
                .is_some_and(|indices| indices.len() != 1)
            {
                return Err("the Pi parent chain has an ambiguous duplicate id".to_string());
            }
            let Some(next) = parents.get(ancestor) else {
                break;
            };
            ancestor = next;
        }
        let mut entry = value.clone();
        match nearest_surviving(parent, &parents, &surviving) {
            Some(replacement) => entry["parentId"] = Value::String(replacement),
            None => {
                if let Some(object) = entry.as_object_mut() {
                    object.remove("parentId");
                }
            }
        }
        let mut rewritten = entry.to_string();
        if line.ends_with('\r') {
            rewritten.push('\r');
        }
        kept.push(rewritten);
    }
    if removed == 0 {
        return Ok(0);
    }
    let removed_last = remove.contains(&(parsed.len().saturating_sub(1)));
    write_jsonl_lines(&path, &kept, trailing_newline || removed_last)?;
    Ok(removed)
}

/// The closest ancestor still in the file, walking the original parent chain and never looping.
fn nearest_surviving(
    parent: &str,
    parents: &HashMap<String, String>,
    surviving: &HashSet<String>,
) -> Option<String> {
    let mut current = parent;
    let mut seen = HashSet::new();
    while seen.insert(current.to_string()) {
        let next = parents.get(current)?;
        if surviving.contains(next) {
            return Some(next.clone());
        }
        current = next;
    }
    None
}

/// Take a sent message and everything the agent answered with it out of the agent's own store.
///
/// The pane keeps its own tombstone as well, because an optimistic message has no store row yet;
/// this call is what makes the recall survive a re-read instead of only hiding the local copy.
#[tauri::command]
pub async fn chat_recall(
    app: tauri::AppHandle,
    tool: String,
    session_id: String,
    block_ids: Vec<String>,
) -> Result<RecallOutcome, String> {
    let block_ids = persisted_block_ids(&block_ids);
    if block_ids.is_empty() {
        return Ok(RecallOutcome { removed: 0 });
    }
    if let Some(refusal) = recall_refusal(&tool) {
        return Err(refusal);
    }
    let removed = match tool.as_str() {
        "codex" => super::codex_chat::recall(app, session_id, block_ids).await?,
        "pi" => {
            // Pi owns its session file while the RPC child is alive. The close and the rewrite are
            // one step under the session's gate, so nothing can start a fresh pi on the file
            // between them; a close that did not verify its process refuses the rewrite.
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            let recall_session = session_id.clone();
            crate::modules::fs::blocking(move || {
                super::pi_chat::with_recall(&recall_session, || {
                    pi_recall(&root, &recall_session, &block_ids)
                })
            })
            .await?
        }
        "claude" => {
            super::claude_chat::claude_close(session_id.clone()).await?;
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || claude_recall(&root, &session_id, &block_ids))
                .await?
        }
        "opencode" => {
            // Through the service, not by deleting rows: it holds the conversation in memory too,
            // and a turn removed behind its back comes back with the next write. The first block
            // id names the message the turn starts at, which is the boundary it takes - but a block
            // id is `<message id>:<part>`, and the service knows only the message.
            let boundary = block_ids
                .first()
                .map(|id| id.split(':').next().unwrap_or(id).to_string());
            match (boundary, super::chat_service::endpoint_for_recall()) {
                (Some(message_id), Ok(service)) => {
                    // A turn still being written is stopped first: the service holds the
                    // conversation in memory and keeps streaming into it, so reverting under a
                    // running turn left the reader watching a reply to a message they had just
                    // taken back - and the next write put it all back.
                    let _ = super::chat_service::interrupt(&service, &session_id).await;
                    super::chat_service::revert_turn(&service, &session_id, &message_id).await?;
                    block_ids.len()
                }
                // No service is a state the composer already explains; the store is still the
                // reader's, so fall back to the delete rather than refusing the recall outright.
                _ => {
                    let store = super::opencode::default_db_path().ok_or(
                        "cannot locate the home directory, so the opencode store is unknown",
                    )?;
                    crate::modules::fs::blocking(move || {
                        opencode_recall(&store, &session_id, &block_ids)
                    })
                    .await?
                }
            }
        }
        // dsh has no rewind: its log is never rewritten, and a local tombstone would leave the pane
        // disagreeing with the store and with the dsh client. zcode's rewind forks or edits the
        // conversation rather than taking a message back out. Both are refused before the match,
        // by `recall_refusal`, so the pane and the store never tell two different stories.
        other => return Err(format!("unsupported tool: {other}")),
    };
    Ok(RecallOutcome { removed })
}

/// The pane's own refusal for the tools whose store cannot take a sent message back out.
///
/// `None` for every tool that can, so the caller goes on to its own branch. A single place for the
/// two panel-only tools keeps their message identical and makes the refusal testable without an
/// `AppHandle`.
pub(super) fn recall_refusal(tool: &str) -> Option<String> {
    match tool {
        "dsh" => Some("dsh 不支持撤回：这个面板只读取它的会话记录，不改写。".to_string()),
        "zcode" => Some("zcode 不支持撤回：这个面板只读取它的会话记录，不改写。".to_string()),
        _ => None,
    }
}

/// What one turn wrote, and what wrote it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsage {
    pub output: u64,
    /// The model that wrote the turn, as the store names it; absent when the store does not say.
    pub model: Option<String>,
}

/// The output tokens a turn wrote and the model behind them, so a finished turn can say what it
/// ran on and how fast it went.
///
/// A turn is what the agent wrote after the message the reader sent, and the store is the only
/// place that counts it: a transcript block carries text, not usage.
#[tauri::command]
pub async fn chat_turn_tokens(
    tool: String,
    session_id: String,
    since_ms: i64,
) -> Result<TurnUsage, String> {
    match tool.as_str() {
        "codex" => {
            let db =
                super::codex::default_db_path().ok_or("cannot locate the Codex thread database")?;
            crate::modules::fs::blocking(move || {
                let turns = super::codex_history::turns(&db, &session_id)?;
                let relevant: Vec<_> = turns.iter().filter(|turn| turn.at_ms >= since_ms).collect();
                Ok(TurnUsage {
                    output: relevant.iter().map(|turn| turn.tokens).sum(),
                    model: relevant.last().and_then(|turn| turn.model.clone()),
                })
            })
            .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || claude_turn_tokens(&root, &session_id, since_ms))
                .await
        }
        "dsh" => {
            let root = super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            crate::modules::fs::blocking(move || {
                super::dsh_history::turn_tokens(&root, &session_id, since_ms)
            })
            .await
        }
        "pi" => {
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            crate::modules::fs::blocking(move || pi_turn_tokens(&root, &session_id, since_ms)).await
        }
        "opencode" => {
            let service = super::chat_service::endpoint_for_recall()?;
            super::chat_service::turn_output_tokens(&service, &session_id, since_ms).await
        }
        "zcode" => {
            let store = super::zcode::default_db_path()
                .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
            crate::modules::fs::blocking(move || {
                super::zcode_history::turn_tokens(&store, &session_id, since_ms)
            })
            .await
        }
        other => Err(format!("unsupported tool: {other}")),
    }
}

/// The output tokens in Claude's transcript after `since_ms`, and the model that wrote them.
fn claude_turn_tokens(root: &Path, session_id: &str, since_ms: i64) -> Result<TurnUsage, String> {
    let mut usage = TurnUsage {
        output: 0,
        model: None,
    };
    let Some(path) = claude_transcript(root, session_id) else {
        return Ok(usage);
    };
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    // Claude writes one line per content block, and every line repeats the whole message's usage:
    // summing the lines would count a thinking-plus-tool answer three times. Credit each message id
    // only the usage it has not been credited yet, which is also right if a streamed line grows.
    let mut credited: HashMap<String, u64> = HashMap::new();
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["type"].as_str() != Some("assistant") {
            continue;
        }
        let at = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if at < since_ms {
            continue;
        }
        let tokens = value["message"]["usage"]["output_tokens"]
            .as_u64()
            .unwrap_or(0);
        let id = value["message"]["id"].as_str().unwrap_or("");
        if id.is_empty() {
            usage.output += tokens;
        } else {
            let seen = credited.entry(id.to_string()).or_insert(0);
            usage.output += tokens.saturating_sub(*seen);
            *seen = (*seen).max(tokens);
        }
        if let Some(model) = value["message"]["model"].as_str() {
            usage.model = Some(model.to_string());
        }
    }
    Ok(usage)
}

/// The output tokens in Pi's session after `since_ms`, and the model that wrote them.
fn pi_turn_tokens(root: &Path, session_id: &str, since_ms: i64) -> Result<TurnUsage, String> {
    let path = super::pi::session_path(root, session_id)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut usage = TurnUsage {
        output: 0,
        model: None,
    };
    for line in content.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["type"].as_str() != Some("message")
            || entry["message"]["role"].as_str() != Some("assistant")
        {
            continue;
        }
        let at = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if at < since_ms {
            continue;
        }
        usage.output += entry["message"]["usage"]["output"].as_u64().unwrap_or(0);
        if let Some(model) = entry["message"]["model"].as_str() {
            usage.model = Some(model.to_string());
        }
    }
    Ok(usage)
}

/// What one turn came to: how long it took, how much it wrote, and on which model.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStat {
    /// The time of the turn's last rendered block, which is the block it belongs under.
    pub at_ms: i64,
    /// Wall clock, from the message the reader sent to the answer's last word.
    pub ms: i64,
    /// Time spent writing, when the store records a streaming window for it.
    pub active_ms: Option<i64>,
    pub tokens: u64,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

/// The child session a job id names, read from the store when the row itself did not carry it.
///
/// opencode keeps a row per background unit in its `job` table, and that row names the child
/// session the work runs as. A row built from a transcript part carries the id itself; this is for
/// the ones that do not.
fn opencode_child_of(store: &Path, job_id: &str) -> Option<String> {
    let conn = super::opencode::open_read_only(store).ok()?;
    let from_job: Option<String> = conn
        .query_row(
            "SELECT child_session_id FROM job WHERE id = ?1",
            [job_id],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    from_job.filter(|id| !id.is_empty())
}

/// What a subagent did, as text: its own transcript, which no store shows beside the parent's.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub title: String,
    pub text: String,
    /// The runner is still writing: the row has been read, but the conversation is not there yet.
    /// This is not an error, and the pane must not say it is.
    pub pending: bool,
}

/// Whether a value from the pane can be used as a path segment.
///
/// A job id names a file (`agent-<id>.jsonl`, `<run>/run-0/session.jsonl`), and a session id names
/// a directory. They arrive over IPC from the webview, so they are held to the shape these stores
/// actually issue: letters, digits, `-`, `_` and `.`, with no separator and no `..`.
fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
}

/// The work behind one background row, read from wherever that tool keeps it.
///
/// A subagent is a session of its own in every one of the three, and the parent's transcript only
/// says that it was launched: claude writes it under `<session>/subagents/agent-<id>.jsonl`, pi
/// under its async run directory, opencode as a child session. This reads that record so the row
/// can be opened rather than only counted.
#[tauri::command]
pub async fn chat_job_view(
    tool: String,
    session_id: String,
    job_id: String,
    child: Option<String>,
    kind: Option<String>,
) -> Result<JobView, String> {
    // Both ids end up in a path, and they come from the webview: anything that is not a plain
    // segment is refused here rather than resolved against a directory.
    if !safe_segment(&session_id) {
        return Err(format!("refusing a session id of that shape: {session_id}"));
    }
    if !safe_segment(&job_id) {
        return Err(format!("refusing a job id of that shape: {job_id}"));
    }
    let title = job_id.clone();
    // For the line a failure leaves: both ids are moved into the readers below.
    let (logged_job, logged_session) = (job_id.clone(), session_id.clone());
    // A shell is a different record from a subagent: what it printed, not a conversation.
    if kind.as_deref() == Some("shell") {
        // The three ids are moved into the reader, so the match below keeps its own.
        let (shell_tool, shell_session, shell_job) =
            (tool.clone(), session_id.clone(), job_id.clone());
        let view = crate::modules::fs::blocking(move || {
            shell_job_view(&shell_tool, &shell_session, &shell_job)
        })
        .await;
        if let Err(error) = &view {
            log::warn!("cannot open the shell {logged_job} of {tool} in {logged_session}: {error}");
        }
        return view;
    }
    let view = match tool.as_str() {
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || {
                let path = claude_subagent_transcript(&root, &session_id, &job_id)
                    .ok_or("claude kept no transcript for this subagent")?;
                Ok(JobView {
                    title,
                    text: claude_subagent_text(&path)?,
                    pending: false,
                })
            })
            .await
        }
        "pi" => {
            crate::modules::fs::blocking(move || {
                // A run that has only just started has written nothing to read yet: the runner writes
                // the task and the events first, and the conversation as it goes. What it was asked is
                // still worth showing, so the row is not a dead click in the first seconds.
                let Some(path) = pi_subagent_output(&session_id, &job_id) else {
                    let text = pi_run_task(&job_id).unwrap_or_default();
                    return Ok(JobView {
                        title,
                        text,
                        pending: true,
                    });
                };
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                // pi runs a subagent as a session of its own, so that file is read the way the pane
                // reads any pi session: the conversation, tools included, and no harness records. The
                // runner's transcript is the same conversation in another shape; its log is plain text.
                let text = if name == "session.jsonl" {
                    match pi_page_at(&path, None, 120) {
                        Ok(page) if !page.blocks.is_empty() => blocks_text(&page.blocks),
                        _ => std::fs::read_to_string(&path)
                            .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
                    }
                } else if name.ends_with("_transcript.jsonl") {
                    pi_transcript_text(&path)?
                } else {
                    std::fs::read_to_string(&path)
                        .map_err(|error| format!("cannot read {}: {error}", path.display()))?
                };
                let pending = text.trim().is_empty();
                Ok(JobView {
                    title,
                    text,
                    pending,
                })
            })
            .await
        }
        "opencode" => {
            let store = super::opencode::default_db_path()
                .ok_or("cannot locate the home directory, so the opencode store is unknown")?;
            crate::modules::fs::blocking(move || {
                // A subagent runs as a child session, and the row does not always carry its id: the
                // panel names it when the store does, a part's own output names it, and the job
                // table has a row of its own. All three are tried before giving up.
                let child = child
                    .filter(|id| !id.is_empty())
                    .or_else(|| job_id.starts_with("ses").then(|| job_id.clone()))
                    .or_else(|| opencode_child_of(&store, &job_id))
                    .ok_or("this job has no child session to read")?;
                let page = opencode_page(&store, &child, None, 80)?;
                // The subagent's session begins with the harness's own preamble; the window shows
                // what it was asked and what it did.
                let blocks: Vec<Block> = page
                    .blocks
                    .into_iter()
                    .map(|mut block| {
                        if block.role == "user" {
                            block.text = block
                                .text
                                .as_deref()
                                .map(without_subagent_preamble)
                                .filter(|text| !text.is_empty())
                                .map(str::to_string);
                        }
                        block
                    })
                    .collect();
                Ok(JobView {
                    title,
                    text: blocks_text(&blocks),
                    pending: false,
                })
            })
            .await
        }
        other => Err(format!("unsupported tool: {other}")),
    };
    // A record with no words of its own is not something to open: the subagent only ran tools, and
    // an empty window reads as a broken one.
    let view = match view {
        Ok(view) if view.text.trim().is_empty() => Err("this subagent wrote nothing".to_string()),
        other => other,
    };
    // A read that fails is worth a line of its own: the pane shows the reader why, and this is
    // what says which store and which id it happened to when the reader reports it.
    if let Err(error) = &view {
        log::warn!("cannot open the job {logged_job} of {tool} in {logged_session}: {error}");
    }
    view
}

/// What a background shell printed, from wherever its tool keeps it.
///
/// A shell is not a conversation: opencode keeps the output on the job row itself, claude writes it
/// to the task file its own CLI names, and pi has nothing at all - the command was backgrounded by
/// the shell, so the process is the only thing left and its pid is all that can be said.
fn shell_job_view(tool: &str, session_id: &str, job_id: &str) -> Result<JobView, String> {
    let title = job_id.to_string();
    let text = match tool {
        "opencode" => opencode_shell_text(job_id)?,
        "claude" => {
            let path = claude_task_output(session_id, job_id)
                .ok_or("claude kept no output for this shell")?;
            tail_text(&path, SHELL_TAIL_BYTES)?
        }
        "pi" => {
            let pid = job_id
                .parse::<u32>()
                .map_err(|_| "this row is not a process".to_string())?;
            let alive = super::procs::running(pid);
            format!(
                "pid {pid} - {}\n\npi keeps no output for a command the shell backgrounded itself, so the process is the record.",
                if alive { "still running" } else { "gone" }
            )
        }
        other => return Err(format!("unsupported tool: {other}")),
    };
    Ok(JobView {
        title,
        text,
        pending: false,
    })
}

/// What an opencode background shell has printed so far.
///
/// The job row carries no output while the shell runs - the row is deleted once it ends - but the
/// part that started it names the shell's own id in its metadata, and the notice the call answered
/// with names the file the output is streaming to. That file is the live record.
fn opencode_shell_text(job_id: &str) -> Result<String, String> {
    let store = super::opencode::default_db_path()
        .ok_or("cannot locate the home directory, so the opencode store is unknown")?;
    // The project's own opener: opencode writes while this reads, and the busy timeout is what
    // keeps a read that lands mid-write from failing outright.
    let conn = super::opencode::open_read_only(&store)?;
    let part: Option<String> = conn
        .query_row(
            "SELECT data FROM session_part WHERE type = 'tool' AND data LIKE ?1 \
             ORDER BY rowid DESC LIMIT 1",
            [format!("%\"shellID\":\"{job_id}\"%")],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| format!("cannot read the part that started this shell: {error}"))?;
    if let Some(part) = part {
        let value: Value = serde_json::from_str(&part).unwrap_or(Value::Null);
        let said = value["state"]["content"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        for line in said.lines() {
            if let Some(path) = line.trim().strip_prefix("Output is streaming to: ") {
                let path = Path::new(path.trim());
                if path.is_file() {
                    return tail_text(path, SHELL_TAIL_BYTES);
                }
            }
        }
        if !said.trim().is_empty() {
            return Ok(said);
        }
    }
    let row: Option<(Option<String>, String)> = conn
        .query_row(
            "SELECT output, status FROM job WHERE id = ?1",
            [job_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| format!("cannot read the job row: {error}"))?;
    match row {
        Some((output, status)) => Ok(output
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| format!("(no output yet - {status})"))),
        None => Err("the store no longer lists this job".to_string()),
    }
}

/// The end of a file, which is where a command that is still running has its output.
///
/// A dev server or a long test run writes far more than a window can show, and the part worth
/// reading is the last of it.
fn tail_text(path: &Path, max_bytes: u64) -> Result<String, String> {
    let read = |error: std::io::Error| format!("cannot read {}: {error}", path.display());
    let mut file = std::fs::File::open(path).map_err(read)?;
    let len = file.metadata().map_err(read)?.len();
    let skip = len.saturating_sub(max_bytes);
    if skip > 0 {
        file.seek(SeekFrom::Start(skip)).map_err(read)?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(read)?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    if skip == 0 {
        return Ok(text);
    }
    // A cut in the middle of a line is not worth showing.
    Ok(match text.find('\n') {
        Some(at) => text[at + 1..].to_string(),
        None => text,
    })
}

/// The file claude's CLI writes a background shell's output to.
///
/// The path is `<temp>/claude/<hash>/<session>/tasks/<id>.output`, and the hash is the CLI's own
/// name for the working directory, so the directory is found rather than computed.
fn claude_task_output(session_id: &str, task_id: &str) -> Option<std::path::PathBuf> {
    for temp in super::temp_roots() {
        let Ok(entries) = std::fs::read_dir(temp.join("claude")) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry
                .path()
                .join(session_id)
                .join("tasks")
                .join(format!("{task_id}.output"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// A claude subagent's own transcript: `<session>/subagents/agent-<id>.jsonl`, under whichever
/// project directory holds that session.
fn claude_subagent_transcript(
    root: &Path,
    session_id: &str,
    agent: &str,
) -> Option<std::path::PathBuf> {
    let file = format!("agent-{agent}.jsonl");
    let entries = std::fs::read_dir(root.join("projects")).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(session_id).join("subagents").join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// A subagent transcript as lines a reader can follow: what it was asked, what it said, what it ran.
fn claude_subagent_text(path: &Path) -> Result<String, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut out = String::new();
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        // Only the conversation is the subagent's record. The same file carries the harness talking
        // to itself - the request blobs, the tool table, the queue notes - and a reader who asked
        // to see what the subagent did does not want any of that.
        if !matches!(value["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        let role = value["message"]["role"].as_str().unwrap_or("");
        // A subagent's own transcript writes its prompt as a plain string on the first line, and
        // everything it does as blocks. Reading only arrays dropped the one message that says what
        // it was asked to do, so the window showed the work without the task.
        if let Some(text) = value["message"]["content"].as_str() {
            if !text.is_empty() {
                out.push_str(&format!("{role}: {text}\n\n"));
            }
            continue;
        }
        let Some(items) = value["message"]["content"].as_array() else {
            continue;
        };
        // The two sides' words, and nothing else: thinking and the tool calls (with what they
        // printed) are the work behind the reply, which the pane's own transcript already shows.
        for item in items {
            if item["type"].as_str() != Some("text") {
                continue;
            }
            if let Some(text) = item["text"].as_str().filter(|text| !text.is_empty()) {
                out.push_str(&format!("{role}: {text}\n\n"));
            }
        }
    }
    if out.trim().is_empty() {
        return Err("this subagent wrote nothing".to_string());
    }
    Ok(out)
}

/// The log pi's async runner left for one subagent, in the temp directory it names by user.
///
/// `output-0.log` is the runner's summary - the task and the last words - so the subagent's own
/// session is preferred when the run directory names it: that is the whole conversation, tools
/// included, which is what a reader opening the row wants to see.
fn pi_subagent_output(session_id: &str, run: &str) -> Option<std::path::PathBuf> {
    // A subagent is a session of its own, and pi keeps it beside its parent: the parent's session
    // directory holds one folder per run, and `run-0/session.jsonl` is that subagent's whole
    // conversation. That is what a reader opening the row wants, so it is looked for first.
    if let Some(root) = super::pi::default_root() {
        // `default_root` is the sessions directory itself (`~/.pi/agent/sessions`), so its
        // children are the project directories. Asking for a `sessions` folder under it found
        // nothing at all, which is why a subagent's own session was never reached.
        let projects = root.join("sessions");
        let projects = if projects.is_dir() { projects } else { root };
        if let Ok(projects) = std::fs::read_dir(projects) {
            for project in projects.flatten() {
                // The run is under *this* session's own directory, so the path is asked for
                // directly: the window re-reads it every second and a half, and walking every
                // session of every project to find one folder is what made that read expensive.
                let own = project
                    .path()
                    .join(session_id)
                    .join(run)
                    .join("run-0")
                    .join("session.jsonl");
                if own.is_file() {
                    return Some(own);
                }
                // The runner's transcript, which it keeps in a folder beside the sessions.
                let artifacts = project.path().join("subagent-artifacts");
                if let Ok(entries) = std::fs::read_dir(&artifacts) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with(run) && name.ends_with("_transcript.jsonl") {
                            return Some(entry.path());
                        }
                    }
                }
            }
        }
    }
    // The runner's own summary, which is all that is left when the session was not kept.
    for temp in super::temp_roots() {
        let Ok(entries) = std::fs::read_dir(&temp) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("pi-subagents-user-") {
                continue;
            }
            let dir = entry.path().join("async-subagent-runs").join(run);
            let output = dir.join("output-0.log");
            if output.is_file() {
                return Some(output);
            }
            // The run's own notes, when the runner kept them instead.
            let Ok(files) = std::fs::read_dir(&dir) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().to_string();
                if name.starts_with("subagent-log-") && name.ends_with(".md") {
                    return Some(file.path());
                }
            }
        }
    }
    None
}

/// A subagent's prompt without the preamble the tool injects into its session.
///
/// OpenCode starts every subagent with one sentence of its own - "You are a subagent spawned by
/// another session." - and then the task the parent gave it. The reader opening the row wants the
/// task; the harness talking to itself is noise on the first line.
fn without_subagent_preamble(text: &str) -> &str {
    const PREAMBLE: &str = "You are a subagent spawned by another session.";
    match text.trim_start().strip_prefix(PREAMBLE) {
        Some(rest) => rest.trim_start_matches(['\n', '\r', ' ', '\t']),
        None => text,
    }
}

/// What a pi subagent run was asked, from the runner's own record of it.
///
/// Before the conversation exists there is still a task: the runner writes it into `status.json`
/// as the step's name, prefixed with the agent it runs. That is what a row opened in the first
/// seconds of a run can honestly show.
fn pi_run_task(run: &str) -> Option<String> {
    let dir = super::pi::run_dir(run)?;
    let body = std::fs::read_to_string(dir.join("status.json")).ok()?;
    pi_run_task_text(&body)
}

/// The task named in a runner's `status.json`, or `None` while the runner has not written it.
fn pi_run_task_text(body: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(body).ok()?;
    let step = value
        .get("steps")
        .and_then(Value::as_array)
        .and_then(|steps| steps.first())
        .cloned()
        .unwrap_or(Value::Null);
    let name = step
        .get("sessionName")
        .or_else(|| step.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() {
        return None;
    }
    // `sessionName` is spelled "<agent>: <task>"; the agent is the row's own title already.
    let task = match name.split_once(": ") {
        Some((_, rest)) if !rest.trim().is_empty() => rest.trim(),
        _ => name,
    };
    Some(format!("user: {task}\n"))
}

/// pi's own transcript of one subagent run, as conversation.
///
/// The runner writes a line per message with the role and the words beside it, and its own system
/// turns in the same stream: what the subagent was asked and what it said is the record, and the
/// rest is the harness.
fn pi_transcript_text(path: &Path) -> Result<String, String> {
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut out = String::new();
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = value
            .get("role")
            .and_then(Value::as_str)
            .or_else(|| value.pointer("/message/role").and_then(Value::as_str))
            .unwrap_or("");
        if role != "user" && role != "assistant" {
            continue;
        }
        let text = value
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                let items = value.pointer("/message/content")?.as_array()?;
                Some(
                    items
                        .iter()
                        .filter_map(|item| item.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            })
            .unwrap_or_default();
        if !text.trim().is_empty() {
            out.push_str(&format!("{role}: {text}\n\n"));
        }
    }
    if out.trim().is_empty() {
        return Err("this subagent wrote nothing".to_string());
    }
    Ok(out)
}

/// Transcript blocks as text, for the tools whose store is already parsed into them.
fn blocks_text(blocks: &[Block]) -> String {
    let mut out = String::new();
    for block in blocks {
        // The two sides' words, and nothing else: the window answers "what did it say", so the
        // tool calls, their output and the thinking around them - which the pane's own transcript
        // already shows in full - are left out.
        if block.kind != "text" {
            continue;
        }
        let Some(text) = block.text.as_deref().filter(|text| !text.is_empty()) else {
            continue;
        };
        out.push_str(&format!("{}: {text}\n\n", block.role));
    }
    out
}

/// One entry per turn of a session, oldest first, so every answer can say what it cost.
///
/// The store is the only place this survives a restart: the pane measures a turn while it watches
/// it, but a transcript reopened later has nothing but what was written down.
#[tauri::command]
pub async fn chat_turns(tool: String, session_id: String) -> Result<Vec<TurnStat>, String> {
    match tool.as_str() {
        "codex" => {
            let db =
                super::codex::default_db_path().ok_or("cannot locate the Codex thread database")?;
            crate::modules::fs::blocking(move || super::codex_history::turns(&db, &session_id))
                .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || claude_turns(&root, &session_id)).await
        }
        "pi" => {
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            crate::modules::fs::blocking(move || pi_turns(&root, &session_id)).await
        }
        "dsh" => {
            let root = super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            crate::modules::fs::blocking(move || super::dsh_history::turns(&root, &session_id))
                .await
        }
        "opencode" => {
            let service = super::chat_service::endpoint_for_recall()?;
            super::chat_service::turns(&service, &session_id).await
        }
        "zcode" => {
            let store = super::zcode::default_db_path()
                .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
            crate::modules::fs::blocking(move || super::zcode_history::turns(&store, &session_id))
                .await
        }
        other => Err(format!("unsupported tool: {other}")),
    }
}

/// Folds a run of messages into one turn per message the reader sent.
#[derive(Default)]
pub(super) struct TurnTally {
    user_ms: Option<i64>,
    last_ms: i64,
    active_ms: Option<i64>,
    /// How much of the turn went by while a tool was running, for a store that keeps no window of
    /// its own: what is left of the clock is the closest honest figure for the writing.
    wait_ms: i64,
    /// Whether the clock less that wait may be reported as the writing window.
    ///
    /// Only where the tools' own waiting is written down (claude). pi records no tool timing, so
    /// its clock is the queue and every tool plus the answer: reporting it as a window is what
    /// turned a one-line answer after a three-minute shell into `0 tok/s`.
    clock_is_window: bool,
    tokens: u64,
    model: Option<String>,
    turns: Vec<TurnStat>,
}

impl TurnTally {
    pub(super) fn user(&mut self, at: i64) {
        self.flush();
        self.user_ms = Some(at);
    }

    pub(super) fn assistant(&mut self, at: i64, tokens: u64, active: Option<i64>, model: Option<&str>) {
        if self.user_ms.is_none() {
            self.user_ms = Some(at);
        }
        self.last_ms = at;
        self.tokens += tokens;
        // Each assistant message is one model call, and the tools in between are not writing time,
        // so a turn's writing time is the sum of its calls' own windows.
        if let Some(active) = active {
            self.active_ms = Some(self.active_ms.unwrap_or(0) + active);
        }
        if let Some(model) = model {
            self.model = Some(model.to_string());
        }
    }

    /// Note that the turn spent this long inside a tool call.
    fn waited(&mut self, ms: i64) {
        if ms > 0 {
            self.wait_ms += ms;
        }
    }

    fn flush(&mut self) {
        let Some(user_ms) = self.user_ms.take() else {
            return;
        };
        if self.last_ms == 0 {
            return;
        }
        let clock = (self.last_ms - user_ms).max(0);
        let wait = std::mem::take(&mut self.wait_ms);
        let active = match self.active_ms.take() {
            Some(active) => Some(active),
            // No window of the store's own: the clock less the time spent waiting on tools. A
            // shell that ran for minutes is not the model writing, and dividing by it read as a
            // fraction of the truth - but leaving the figure out altogether left the line with no
            // speed at all, which reads as a bug of its own.
            None if self.clock_is_window => (clock > wait).then_some(clock - wait),
            None => None,
        };
        self.turns.push(TurnStat {
            at_ms: self.last_ms,
            ms: clock,
            active_ms: active,
            tokens: std::mem::take(&mut self.tokens),
            model: self.model.take(),
            turn_id: None,
        });
        self.last_ms = 0;
    }

    pub(super) fn finish(mut self) -> Vec<TurnStat> {
        self.flush();
        self.turns
    }
}

/// Whether a claude `user` line is a tool result rather than something the reader typed.
///
/// The CLI writes a tool's result as a `user` line, so counting every `user` line as a new turn
/// would split one answer into several.
fn claude_tool_result(value: &Value) -> bool {
    value["message"]["content"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"].as_str() == Some("tool_result"))
    })
}

/// Whether this assistant line carries a tool call, which is where a turn starts waiting.
fn claude_has_tool_use(value: &Value) -> bool {
    value["message"]["content"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item["type"].as_str() == Some("tool_use"))
    })
}

/// One entry per turn of Claude's transcript.
fn claude_turns(root: &Path, session_id: &str) -> Result<Vec<TurnStat>, String> {
    let Some(path) = claude_transcript(root, session_id) else {
        return Ok(Vec::new());
    };
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut tally = TurnTally {
        clock_is_window: true,
        ..TurnTally::default()
    };
    // The usage already credited per message id, because one message is written as several lines
    // that each repeat its whole usage.
    let mut credited: HashMap<String, u64> = HashMap::new();
    // When the tool call the turn is waiting on was written, so the wait can be taken out of the
    // clock: claude keeps no writing window, and a turn that sat in a shell for minutes is not the
    // model writing for minutes.
    let mut waiting_since: Option<i64> = None;
    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let at = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if at == 0 {
            continue;
        }
        match value["type"].as_str() {
            Some("user") => {
                // A tool result answers the turn the agent is already in; it does not start one.
                if claude_tool_result(&value) {
                    if let Some(started) = waiting_since.take() {
                        tally.waited(at - started);
                    }
                    continue;
                }
                tally.user(at);
                credited.clear();
                waiting_since = None;
            }
            Some("assistant") => {
                let tokens = value["message"]["usage"]["output_tokens"]
                    .as_u64()
                    .unwrap_or(0);
                let id = value["message"]["id"].as_str().unwrap_or("");
                let add = if id.is_empty() {
                    tokens
                } else {
                    let seen = credited.entry(id.to_string()).or_insert(0);
                    let fresh = tokens.saturating_sub(*seen);
                    *seen = (*seen).max(tokens);
                    fresh
                };
                // The transcript records when a message finished, not how long it streamed. Its
                // lines are not written as the blocks finish either: measured on a real session,
                // one message's four lines arrived within 190 ms of each other after a reply that
                // took seconds, so their span is not a writing window and a rate over it read as
                // thousands of tokens a second. There is no window here, and the pane measures the
                // one turn it watches instead of inventing one for the rest.
                // The first line that carries a tool call is when the waiting starts; the tool's
                // answer is the user line above.
                if waiting_since.is_none() && claude_has_tool_use(&value) {
                    waiting_since = Some(at);
                }
                tally.assistant(at, add, None, value["message"]["model"].as_str());
            }
            _ => {}
        }
    }
    Ok(tally.finish())
}

/// One entry per turn of Pi's session.
fn pi_turns(root: &Path, session_id: &str) -> Result<Vec<TurnStat>, String> {
    let path = super::pi::session_path(root, session_id)?;
    let content = std::fs::read_to_string(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut tally = TurnTally::default();
    for line in content.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if entry["type"].as_str() != Some("message") {
            continue;
        }
        let at = entry
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if at == 0 {
            continue;
        }
        match entry["message"]["role"].as_str() {
            Some("user") => tally.user(at),
            Some("assistant") => {
                // pi records how long the model call took, and that is not a writing window: it
                // begins before the call and ends when the reply is done, so the minutes this
                // agent spends waiting - a question, a shell it started - are inside it. Measured
                // on this session: a turn that answered in one line over a three-minute wait
                // records 173 s, which divided two tokens reads 0 tok/s. pi keeps no window this
                // pane can divide by, so there is none here: the pane's own timing of the turn it
                // watched is what fills it in, and a turn it did not watch shows no rate at all
                // rather than a fraction of the truth.
                tally.assistant(
                    at,
                    entry["message"]["usage"]["output"].as_u64().unwrap_or(0),
                    None,
                    entry["message"]["model"].as_str(),
                );
            }
            _ => {}
        }
    }
    Ok(tally.finish())
}

/// One page of a session's transcript, normalized for the chat pane.
///
/// Read-only: the store is opened `SQLITE_OPEN_READ_ONLY` and a transcript file is only read.
#[tauri::command]
pub async fn agent_conversation(
    tool: String,
    session_id: String,
    cursor: Option<String>,
    limit: Option<u32>,
) -> Result<ConversationPage, String> {
    let limit = limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    match tool.as_str() {
        "codex" => {
            let db =
                super::codex::default_db_path().ok_or("cannot locate the Codex thread database")?;
            crate::modules::fs::blocking(move || {
                super::codex_history::page(&db, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        "pi" => {
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            crate::modules::fs::blocking(move || {
                pi_page(&root, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        "opencode" => {
            let store = super::opencode::default_db_path()
                .ok_or("cannot locate the home directory, so the opencode store is unknown")?;
            crate::modules::fs::blocking(move || {
                opencode_page(&store, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        "zcode" => {
            let store = super::zcode::default_db_path()
                .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
            crate::modules::fs::blocking(move || {
                super::zcode_history::page(&store, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || {
                claude_page(&root, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        "dsh" => {
            let root = super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            crate::modules::fs::blocking(move || {
                super::dsh_history::page(&root, &session_id, cursor.as_deref(), limit)
            })
            .await
        }
        other => Err(format!("unsupported tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn pi_pages_follow_only_the_selected_branch_and_use_an_older_entry_cursor() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"session","id":"s1"}"#, "\n",
            r#"{"type":"message","id":"root","parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"root"}}"#, "\n",
            r#"{"type":"message","id":"branch-a","parentId":"root","timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":"branch a"}}"#, "\n",
            r#"{"type":"message","id":"branch-b","parentId":"root","timestamp":"2026-01-01T00:00:02Z","message":{"role":"user","content":"branch b"}}"#, "\n"
        )).expect("fixture");

        let latest = pi_page_at(&path, None, 1).expect("latest page");
        assert_eq!(latest.blocks[0].text.as_deref(), Some("branch b"));
        assert_eq!(latest.next_cursor.as_deref(), Some("root"));
        assert!(latest.has_more);

        let older = pi_page_at(&path, latest.next_cursor.as_deref(), 10).expect("older page");
        let text: Vec<_> = older
            .blocks
            .iter()
            .filter_map(|block| block.text.as_deref())
            .collect();
        assert_eq!(text, ["root"]);
        assert!(!text.contains(&"branch a"));
        assert!(!older.has_more);
    }

    #[test]
    fn pi_turns_tool_results_and_images_into_shared_blocks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"message","id":"u","parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":[{"type":"text","text":"look"},{"type":"image","mimeType":"image/png","data":"abc"}]}}"#, "\n",
            r#"{"type":"message","id":"a","parentId":"u","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"call-1","name":"read","arguments":{"path":"a"}}]}}"#, "\n",
            r#"{"type":"message","id":"t","parentId":"a","timestamp":"2026-01-01T00:00:02Z","message":{"role":"toolResult","toolCallId":"call-1","content":[{"type":"text","text":"found"}]}}"#
        )).expect("fixture");

        let page = pi_page_at(&path, None, 10).expect("page");
        let image = page
            .blocks
            .iter()
            .find(|block| block.kind == "file")
            .expect("image");
        assert_eq!(image.id, "u:1");
        let raw: Value =
            serde_json::from_str(image.raw.as_deref().expect("image raw")).expect("image JSON");
        assert_eq!(raw["type"].as_str(), Some("image"));
        assert_eq!(raw["mimeType"].as_str(), Some("image/png"));
        assert_eq!(raw["data"].as_str(), Some("abc"));
        let tool = page
            .blocks
            .iter()
            .find(|block| block.kind == "tool")
            .expect("tool");
        assert_eq!(
            tool.tool.as_ref().and_then(|tool| tool.output.as_deref()),
            Some("found")
        );
        // The result lives inside the call, not as a text block of its own: a raw shell dump in
        // the middle of the answer is exactly what the fold is meant to keep out.
        assert!(page
            .blocks
            .iter()
            .all(|block| block.role != "tool" || block.kind == "tool"));
    }

    #[test]
    fn pi_image_data_is_returned_only_for_its_recorded_content_block() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            r#"{"type":"message","id":"user-1","parentId":null,"message":{"role":"user","content":[{"type":"image","mimeType":"image/jpeg","data":"YWJj"}]}}"#,
        )
        .expect("fixture");

        assert_eq!(
            pi_image_at(&path, "user-1:0").as_deref(),
            Some("data:image/jpeg;base64,YWJj")
        );
        assert_eq!(pi_image_at(&path, "user-1:1"), None);
    }

    const V1_TABLES: &str = "
        CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT
        );
        CREATE TABLE part (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT
        );";

    const V2_TABLES: &str = "
        CREATE TABLE session_message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            type TEXT NOT NULL,
            seq INTEGER,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT
        );
        CREATE TABLE session_part (
            message_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            ordinal INTEGER NOT NULL,
            type TEXT NOT NULL,
            call_id TEXT,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT
        );";

    fn empty_store() -> (tempfile::TempDir, PathBuf, Connection) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        let conn = Connection::open(&path).expect("open");
        (dir, path, conn)
    }

    fn v1_message(conn: &Connection, id: &str, session: &str, role: &str, at: i64) {
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![
                id,
                session,
                at,
                format!("{{\"role\":\"{role}\",\"time\":{{\"created\":{at}}}}}")
            ],
        )
        .expect("insert message");
    }

    fn v1_part(conn: &Connection, id: &str, message: &str, session: &str, at: i64, data: &str) {
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            rusqlite::params![id, message, session, at, data],
        )
        .expect("insert part");
    }

    fn v2_message(conn: &Connection, id: &str, session: &str, kind: &str, at: i64, data: &str) {
        conn.execute(
            "INSERT INTO session_message
                (id, session_id, type, seq, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, 0, ?4, ?4, ?5)",
            rusqlite::params![id, session, kind, at, data],
        )
        .expect("insert session message");
    }

    fn v2_part(
        conn: &Connection,
        message: &str,
        session: &str,
        ordinal: i64,
        kind: &str,
        at: i64,
        data: &str,
    ) {
        conn.execute(
            "INSERT INTO session_part
                (message_id, session_id, ordinal, type, call_id, time_created, time_updated, data)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5, ?6)",
            rusqlite::params![message, session, ordinal, kind, at, data],
        )
        .expect("insert session part");
    }

    /// A store holding only the older model: the reader must work with no v2 table at all.
    fn v1_fixture() -> (tempfile::TempDir, PathBuf) {
        let (dir, path, conn) = empty_store();
        conn.execute_batch(V1_TABLES).expect("tables");
        v1_message(&conn, "m1", "ses_1", "user", 1000);
        v1_message(&conn, "m2", "ses_1", "assistant", 2000);
        v1_part(&conn, "p0", "m1", "ses_1", 1000, r#"{"type":"step-start"}"#);
        v1_part(
            &conn,
            "p1",
            "m1",
            "ses_1",
            1001,
            r#"{"type":"text","text":"hello"}"#,
        );
        v1_part(
            &conn,
            "p2",
            "m2",
            "ses_1",
            2000,
            r#"{"type":"tool","tool":"edit","callID":"c1","state":{"status":"completed","input":{"filePath":"a.rs"},"output":"done"}}"#,
        );
        v1_part(
            &conn,
            "p3",
            "m2",
            "ses_1",
            2001,
            &format!(
                r#"{{"type":"file","mime":"image/png","filename":"shot.png","url":"data:image/png;base64,{}"}}"#,
                "A".repeat(4 * 1024 * 1024)
            ),
        );
        v1_part(
            &conn,
            "p4",
            "m2",
            "ses_1",
            2002,
            r#"{"type":"weird-new-type","payload":"future"}"#,
        );
        v1_part(
            &conn,
            "p5",
            "m2",
            "ses_1",
            2003,
            r#"{"type":"step-finish","tokens":{"total":10}}"#,
        );
        v1_part(
            &conn,
            "p6",
            "m2",
            "ses_1",
            2004,
            r#"{"type":"patch","hash":"fc41c022","files":["D:/work/a.rs","D:/work/b.rs"]}"#,
        );
        drop(conn);
        (dir, path)
    }

    /// A session in today's model: one message with inline content, one with `session_part` rows.
    fn v2_fixture() -> (tempfile::TempDir, PathBuf) {
        let (dir, path, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        v2_message(
            &conn,
            "msg_1",
            "ses_v2",
            "user",
            1000,
            &format!(
                r#"{{"time":{{"created":1000}},"text":"what broke?","files":[{{"data":"{}","mime":"image/png","name":"shot.png"}}]}}"#,
                "A".repeat(4 * 1024 * 1024)
            ),
        );
        v2_message(
            &conn,
            "msg_2",
            "ses_v2",
            "assistant",
            2000,
            r#"{"content":[{"type":"text","text":"looking"}]}"#,
        );
        v2_message(
            &conn,
            "msg_3",
            "ses_v2",
            "assistant",
            3000,
            r#"{"content":[]}"#,
        );
        v2_part(
            &conn,
            "msg_3",
            "ses_v2",
            0,
            "reasoning",
            3000,
            r#"{"type":"reasoning","text":"hmm"}"#,
        );
        v2_part(
            &conn,
            "msg_3",
            "ses_v2",
            1,
            "tool",
            3000,
            r#"{"type":"tool","id":"c1","name":"shell","state":{"status":"completed","input":{"command":"ls"},"content":[{"type":"text","text":"ok"}]}}"#,
        );
        v2_part(
            &conn,
            "msg_3",
            "ses_v2",
            2,
            "text",
            3000,
            r#"{"type":"text","text":"done"}"#,
        );
        drop(conn);
        (dir, path)
    }

    /// One message in both models, one only in the older one.
    fn migrated_fixture() -> (tempfile::TempDir, PathBuf) {
        let (dir, path, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        v1_message(&conn, "msg_shared", "ses_both", "assistant", 1000);
        v1_part(
            &conn,
            "p_shared",
            "msg_shared",
            "ses_both",
            1000,
            r#"{"type":"text","text":"the same reply"}"#,
        );
        v2_message(
            &conn,
            "msg_shared",
            "ses_both",
            "assistant",
            1000,
            r#"{"content":[{"type":"text","text":"the same reply"}]}"#,
        );
        v1_message(&conn, "msg_old", "ses_both", "assistant", 500);
        v1_part(
            &conn,
            "p_old",
            "msg_old",
            "ses_both",
            500,
            r#"{"type":"text","text":"only in v1"}"#,
        );
        drop(conn);
        (dir, path)
    }

    /// Two messages written in the same millisecond.
    fn same_ms_fixture() -> (tempfile::TempDir, PathBuf) {
        let (dir, path, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        for (id, text) in [("msg_a", "first"), ("msg_b", "second")] {
            v2_message(
                &conn,
                id,
                "ses_ms",
                "assistant",
                1000,
                &format!(r#"{{"content":[{{"type":"text","text":"{text}"}}]}}"#),
            );
        }
        drop(conn);
        (dir, path)
    }

    /// A call whose arguments have not finished arriving.
    fn streaming_input_fixture() -> (tempfile::TempDir, PathBuf) {
        let (dir, path, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        v2_message(
            &conn,
            "msg_s",
            "ses_stream",
            "assistant",
            1000,
            r#"{"content":[]}"#,
        );
        v2_part(
            &conn,
            "msg_s",
            "ses_stream",
            0,
            "tool",
            1000,
            r#"{"type":"tool","id":"c1","name":"shell","state":{"status":"streaming","input":"{\"command\": \"ls\""}}"#,
        );
        drop(conn);
        (dir, path)
    }

    #[test]
    fn a_v2_session_reads_inline_content_and_parts_alike() {
        let (_temp, store) = v2_fixture();
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        let kinds: Vec<&str> = page.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["text", "file", "text", "reasoning", "tool", "text"],
            "inline content and parts both reach the page"
        );
        assert_eq!(page.blocks[0].role, "user");
        assert!(!page.has_more);
    }

    /// A store whose session was rolled back to `msg_2`: the service keeps the messages and marks
    /// the point, which is what its own terminal draws to.
    fn reverted_fixture(boundary: &str) -> (tempfile::TempDir, PathBuf) {
        let (dir, path) = v2_fixture();
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch("CREATE TABLE session_v2 (id TEXT PRIMARY KEY, revert TEXT);")
            .expect("session table");
        conn.execute(
            "INSERT INTO session_v2 (id, revert) VALUES ('ses_v2', ?1)",
            rusqlite::params![format!("{{\"messageID\":\"{boundary}\",\"files\":[]}}")],
        )
        .expect("marker");
        drop(conn);
        (dir, path)
    }

    #[test]
    fn a_reverted_session_stops_at_the_message_the_rollback_named() {
        // Reported as "会话对不上": the terminal beside the pane drew to the rollback point while the
        // pane kept drawing the messages after it, so one session read as two conversations. The
        // named message is the one the reader is re-editing, so it is gone from the page along with
        // everything after it, and only what preceded it is still drawn.
        let (_temp, store) = reverted_fixture("msg_2");
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        let ids: Vec<&str> = page.blocks.iter().map(|block| block.id.as_str()).collect();
        assert!(
            ids.iter().all(|id| id.starts_with("msg_1")),
            "the rolled-back message and everything after it are gone: {ids:?}"
        );
        assert_eq!(page.blocks.len(), 2, "the message before it is still read");
    }

    #[test]
    fn a_rollback_to_the_first_message_leaves_an_empty_page() {
        let (_temp, store) = reverted_fixture("msg_1");
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        assert!(page.blocks.is_empty());
        assert!(!page.has_more, "there is nothing older to ask for either");
    }

    #[test]
    fn a_rolled_back_session_pages_back_from_the_marker() {
        // The marker is the first page's cursor, so the window fills from the rollback point instead
        // of being filtered empty: a page whose rows were all recalled but that still claims there
        // is nothing older is a conversation the reader cannot scroll back to. Before the marker
        // became the cursor this asked for the newest row, dropped it as recalled, and reported an
        // empty page with nothing older.
        let (_temp, store) = reverted_fixture("msg_3");
        let first = opencode_page(&store, "ses_v2", None, 1).expect("first");
        let ids: Vec<&str> = first.blocks.iter().map(|block| block.id.as_str()).collect();
        assert!(ids.iter().all(|id| id.starts_with("msg_2")), "{ids:?}");
        assert!(first.has_more, "the page before it is still reachable");
        let older =
            opencode_page(&store, "ses_v2", first.next_cursor.as_deref(), 1).expect("older");
        let ids: Vec<&str> = older.blocks.iter().map(|block| block.id.as_str()).collect();
        assert!(ids.iter().all(|id| id.starts_with("msg_1")), "{ids:?}");
    }

    #[test]
    fn a_marker_this_store_cannot_place_cuts_nothing() {
        // The boundary belongs to the current model. An id the page cannot find is not one to cut
        // at, and dropping rows on a guess is worse than showing them.
        let (_temp, store) = reverted_fixture("msg_that_never_existed");
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        assert_eq!(page.blocks.len(), 6);
    }

    #[test]
    fn a_session_with_no_marker_is_read_whole() {
        let (_temp, store) = v2_fixture();
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        assert_eq!(page.blocks.len(), 6);
    }

    #[test]
    fn a_v2_attachment_carries_no_payload() {
        let (_temp, store) = v2_fixture();
        let page = opencode_page(&store, "ses_v2", None, 60).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        assert_eq!(file.text.as_deref(), Some("shot.png (image/png)"));
        assert!(
            file.text.as_ref().map(|text| text.len()).unwrap_or(0) < 200,
            "the 4 MiB data URL must not survive into the block"
        );
        let picture = opencode_image(&store, "ses_v2", &file.id)
            .unwrap()
            .expect("picture");
        assert_eq!(
            picture
                .strip_prefix("data:image/png;base64,")
                .unwrap()
                .len(),
            4 * 1024 * 1024
        );
        assert!(opencode_image(&store, "another_session", &file.id)
            .unwrap()
            .is_none());
    }

    #[test]
    fn an_opencode_subagent_part_names_the_session_it_runs_as() {
        // Measured on this machine: a subagent call's part carries the child session in its own
        // metadata (`state.metadata.sessionID`), while the part's id is a message id plus an
        // ordinal. Without that id the row cannot be opened - the job table has it, the transcript
        // does not - which is why an opencode subagent's row did nothing when clicked.
        let part = serde_json::json!({
            "type": "tool",
            "name": "subagent",
            "state": {
                "status": "completed",
                "input": { "agent": "general", "description": "常驻计时器B5" },
                "metadata": {
                    "sessionID": "ses_da6099286ffeZnxsd0Fm0EDdDr",
                    "status": "running",
                    "truncated": false
                }
            }
        });
        let block = item_block("msg_1:part:3", "assistant", 1, &part, "").expect("block");
        let tool = block.tool.expect("a tool part is a tool block");
        assert_eq!(tool.name, "subagent");
        assert_eq!(
            tool.child_session_id.as_deref(),
            Some("ses_da6099286ffeZnxsd0Fm0EDdDr"),
            "the child session is the metadata's, not the part's id"
        );

        // A tool with no such metadata says nothing rather than guessing.
        let plain = serde_json::json!({
            "type": "tool",
            "name": "bash",
            "state": { "status": "completed", "input": { "command": "ls" } }
        });
        let block = item_block("msg_1:part:4", "assistant", 2, &plain, "").expect("block");
        assert_eq!(block.tool.expect("tool").child_session_id, None);
    }

    #[test]
    fn opencode_history_images_find_inline_content_and_the_exact_part() {
        let (_temp, store, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        v2_message(
            &conn,
            "msg_inline",
            "ses_1",
            "assistant",
            1000,
            r#"{"content":[{"type":"file","uri":"data:image/png;base64,AAAA"}]}"#,
        );
        v2_message(
            &conn,
            "msg_split",
            "ses_1",
            "assistant",
            2000,
            r#"{"content":[]}"#,
        );
        v2_part(
            &conn,
            "msg_split",
            "ses_1",
            9,
            "file",
            2000,
            r#"{"type":"file","uri":"data:image/jpeg;base64,BBBB","mime":"image/jpeg"}"#,
        );
        drop(conn);
        let page = opencode_page(&store, "ses_1", None, 10).expect("page");
        let files: Vec<_> = page
            .blocks
            .iter()
            .filter(|block| block.kind == "file")
            .collect();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].text.as_deref(), Some("file (image/png)"));
        assert_eq!(
            opencode_image(&store, "ses_1", &files[0].id)
                .unwrap()
                .as_deref(),
            Some("data:image/png;base64,AAAA")
        );
        assert_eq!(
            opencode_image(&store, "ses_1", &files[1].id)
                .unwrap()
                .as_deref(),
            Some("data:image/jpeg;base64,BBBB")
        );
    }

    #[test]
    fn a_message_v1_also_has_is_not_shown_twice() {
        let (_temp, store) = migrated_fixture();
        let page = opencode_page(&store, "ses_both", None, 60).expect("page");
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(
            texts
                .iter()
                .filter(|text| **text == "the same reply")
                .count(),
            1,
            "v2 is authoritative for a message it holds"
        );
    }

    #[test]
    fn a_message_only_v1_has_still_shows() {
        let (_temp, store) = migrated_fixture();
        let page = opencode_page(&store, "ses_both", None, 60).expect("page");
        assert!(
            page.blocks
                .iter()
                .any(|b| b.text.as_deref() == Some("only in v1")),
            "v1 still supplies the messages v2 does not have"
        );
    }

    #[test]
    fn a_page_never_splits_one_message() {
        let (_temp, store) = v2_fixture();
        let first = opencode_page(&store, "ses_v2", None, 1).expect("first");
        // The newest message owns three blocks; a page of one message keeps all three.
        assert_eq!(first.blocks.len(), 3);
        assert!(first.has_more);
        let older =
            opencode_page(&store, "ses_v2", first.next_cursor.as_deref(), 60).expect("older");
        assert!(!older.blocks.is_empty());
        assert!(older
            .blocks
            .iter()
            .all(|block| first.blocks.iter().all(|first| first.id != block.id)));
    }

    #[test]
    fn two_messages_in_one_millisecond_both_survive_paging() {
        let (_temp, store) = same_ms_fixture();
        let first = opencode_page(&store, "ses_ms", None, 1).expect("first");
        let second =
            opencode_page(&store, "ses_ms", first.next_cursor.as_deref(), 1).expect("second");
        assert_eq!(first.blocks.len(), 1);
        assert_eq!(second.blocks.len(), 1);
        assert_ne!(first.blocks[0].id, second.blocks[0].id);
    }

    #[test]
    fn a_streaming_tool_input_that_is_still_a_string_does_not_break_the_block() {
        let (_temp, store) = streaming_input_fixture();
        let page = opencode_page(&store, "ses_stream", None, 60).expect("page");
        let tool = page
            .blocks
            .iter()
            .find(|b| b.kind == "tool")
            .expect("tool block");
        let tool = tool.tool.as_ref().expect("payload");
        assert_eq!(tool.status, "streaming");
        assert!(tool.input.as_deref().unwrap_or("").contains("command"));
    }

    #[test]
    fn a_v1_store_with_no_v2_table_still_reads() {
        let (_temp, store) = v1_fixture();
        let page = opencode_page(&store, "ses_1", None, 60).expect("page");
        let kinds: Vec<&str> = page.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["text", "tool", "file", "unknown", "patch"]);
        assert_eq!(page.blocks[0].role, "user");
        assert_eq!(page.blocks[0].text.as_deref(), Some("hello"));
        assert!(!page.has_more);
    }

    #[test]
    fn a_v1_file_part_carries_no_payload() {
        let (_temp, store) = v1_fixture();
        let page = opencode_page(&store, "ses_1", None, 60).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        assert_eq!(file.text.as_deref(), Some("shot.png (image/png)"));
        assert!(file.raw.is_none());
        assert!(opencode_image(&store, "ses_1", &file.id)
            .unwrap()
            .unwrap()
            .starts_with("data:image/png;base64,"));
    }

    #[test]
    fn an_unknown_part_type_becomes_raw_text_bounded() {
        let (_temp, store) = v1_fixture();
        let page = opencode_page(&store, "ses_1", None, 60).expect("page");
        let unknown = page
            .blocks
            .iter()
            .find(|b| b.kind == "unknown")
            .expect("unknown block");
        assert!(unknown.raw.as_ref().expect("raw").len() <= MAX_RAW_BYTES);
    }

    #[test]
    fn a_patch_part_names_the_files_it_changed_and_claims_no_diff() {
        let (_temp, store) = v1_fixture();
        let page = opencode_page(&store, "ses_1", None, 60).expect("page");
        let patch = page
            .blocks
            .iter()
            .find(|b| b.kind == "patch")
            .expect("patch block");
        assert_eq!(
            patch.text.as_deref(),
            Some("D:/work/a.rs, D:/work/b.rs"),
            "the file names are all the part carries"
        );
        assert!(patch.raw.is_none(), "a known kind is not dumped as JSON");
    }

    #[test]
    fn a_page_reports_more_and_where_to_continue() {
        let (_temp, store) = v1_fixture();
        let first = opencode_page(&store, "ses_1", None, 1).expect("first page");
        assert!(first.has_more);
        let cursor = first.next_cursor.expect("cursor");
        let next = opencode_page(&store, "ses_1", Some(&cursor), 5).expect("second page");
        assert!(!next.blocks.is_empty());
        assert!(!next.has_more, "the older message is the last one");
        assert!(next
            .blocks
            .iter()
            .all(|block| first.blocks.iter().all(|first| first.id != block.id)));
    }

    /// A transcript under a project directory the session's own cwd does not name.
    fn claude_fixture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let projects = dir.path().join("projects").join("C--elsewhere");
        std::fs::create_dir_all(&projects).expect("project dir");
        let lines = [
            r#"{"type":"mode","mode":"normal","sessionId":"ses-abc"}"#,
            r#"{"type":"user","isMeta":false,"timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"fix the login bug"}}"#,
            r#"{"type":"user","isMeta":true,"timestamp":"2026-11-11T01:00:01.000Z","message":{"role":"user","content":"<system-reminder>injected</system-reminder>"}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:05.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"look at the form"},{"type":"tool_use","id":"t1","name":"Bash","input":{"cmd":"ls"}}]}}"#,
            r#"{"type":"user","timestamp":"2026-11-11T01:00:06.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok","is_error":false}]}}"#,
        ];
        std::fs::write(projects.join("ses-abc.jsonl"), lines.join("\n") + "\n")
            .expect("write transcript");
        let root = dir.path().to_path_buf();
        (dir, root)
    }

    #[test]
    fn claude_transcript_lookup_is_not_answered_from_a_stale_cache() {
        let (temp, root) = claude_fixture();
        let first = claude_transcript(&root, "ses-abc").expect("transcript");
        assert_eq!(claude_transcript(&root, "ses-abc").expect("again"), first);

        // Deleted between two reads: the cached path is gone, so the answer is "no transcript"
        // rather than a path that no longer holds one.
        std::fs::remove_file(&first).expect("remove");
        assert_eq!(claude_transcript(&root, "ses-abc"), None);

        // Moved to another project directory (a session resumed from a different folder): the walk
        // finds it where it now lives.
        let moved = temp.path().join("projects").join("D--elsewhere");
        std::fs::create_dir_all(&moved).expect("project dir");
        let moved = moved.join("ses-abc.jsonl");
        std::fs::write(&moved, "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n")
            .expect("write");
        assert_eq!(claude_transcript(&root, "ses-abc"), Some(moved));
    }

    #[test]
    fn claude_reads_backwards_and_keeps_only_content_lines() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        let kinds: Vec<&str> = page.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["text", "reasoning", "tool"]);
        assert_eq!(page.blocks[0].role, "user");
    }

    #[test]
    fn claude_counts_a_message_once_and_a_tool_result_is_not_a_new_turn() {
        let dir = tempfile::tempdir().expect("temp dir");
        let projects = dir.path().join("projects").join("C--elsewhere");
        std::fs::create_dir_all(&projects).expect("project dir");
        // One message is written as several lines, each repeating the whole message's usage, and a
        // tool result is a user line that answers the turn rather than starting a new one.
        let lines = [
            r#"{"type":"user","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"go"}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:05.000Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":100},"content":[{"type":"thinking","thinking":"plan"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:05.100Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":100},"content":[{"type":"text","text":"on it"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:05.200Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":100},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
            r#"{"type":"user","timestamp":"2026-11-11T01:00:06.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:08.000Z","message":{"id":"m2","model":"opus","usage":{"output_tokens":50},"content":[{"type":"text","text":"done"}]}}"#,
        ];
        std::fs::write(projects.join("ses-abc.jsonl"), lines.join("\n") + "\n")
            .expect("write transcript");
        let root = dir.path().to_path_buf();

        let turns = claude_turns(&root, "ses-abc").expect("turns");
        assert_eq!(turns.len(), 1, "a tool result must not start a second turn");
        assert_eq!(turns[0].tokens, 150, "a message's usage is counted once");
        assert_eq!(turns[0].model.as_deref(), Some("opus"));
        assert_eq!(
            turns[0].at_ms,
            super::super::stats::iso_ms("2026-11-11T01:00:08.000Z").expect("iso")
        );
        // No window of the store's own, so the clock less the 800 ms the tool took.
        assert_eq!(
            turns[0].active_ms,
            Some(7_200),
            "the turn's clock less its tool wait"
        );

        let usage = claude_turn_tokens(&root, "ses-abc", 0).expect("usage");
        assert_eq!(
            usage.output, 150,
            "the same message is counted once per turn"
        );
    }

    #[test]
    fn a_message_written_in_parts_records_no_window_of_its_own() {
        // A message is one line per content block, and the CLI writes them together when the reply
        // is done: measured on a real session, four lines of one message arrived within 190 ms of
        // each other. Their span is not a writing window, so no rate is claimed for a stored turn -
        // the pane times the turn it watches instead.
        let dir = tempfile::tempdir().expect("temp dir");
        let projects = dir.path().join("projects").join("C--elsewhere");
        std::fs::create_dir_all(&projects).expect("project dir");
        let lines = [
            r#"{"type":"user","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":[{"type":"text","text":"go"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:10.000Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":300},"content":[{"type":"thinking","thinking":"hm"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:10.060Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":300},"content":[{"type":"text","text":"half"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:10.190Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":300},"content":[{"type":"text","text":"done"}]}}"#,
        ];
        std::fs::write(projects.join("ses-abc.jsonl"), lines.join("\n") + "\n")
            .expect("write transcript");
        let root = dir.path().to_path_buf();

        let turns = claude_turns(&root, "ses-abc").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].tokens, 300, "one message, one usage");
        assert_eq!(
            turns[0].ms, 10_190,
            "the turn's own clock is still recorded"
        );
        // Lines written together are no window of their own, so the clock is what is left - and
        // this turn ran no tools, so nothing is taken out of it.
        assert_eq!(turns[0].active_ms, Some(10_190));
    }

    #[test]
    fn an_id_that_could_walk_out_of_its_directory_is_refused() {
        // Both ids name a path segment: a job id becomes `agent-<id>.jsonl`, a session id becomes a
        // directory. They arrive over IPC, so the shape these stores issue is what is accepted.
        assert!(safe_segment("a5610c8c187fd78ad"));
        assert!(safe_segment("ses_db1c2e1b8ffeAmgvRycoqp6ZJm"));
        assert!(safe_segment("7b1b48a3-062f-46b9-97c0-d1aaafae142c"));
        assert!(!safe_segment(""));
        assert!(!safe_segment(".."));
        assert!(!safe_segment("../../etc/passwd"));
        assert!(!safe_segment("a/b"));
        assert!(!safe_segment("a\\b"));
        assert!(!safe_segment(&"x".repeat(200)));
    }

    #[test]
    fn a_running_shell_shows_the_end_of_its_log() {
        // A dev server writes more than a window can show, and the part worth reading is the last
        // of it. The read starts at the end, so a huge log costs the same as a small one.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("shell.out");
        let body = "filler line\n".repeat(SHELL_TAIL_BYTES as usize / 4) + "the last line\n";
        std::fs::write(&path, body).expect("write log");

        let text = tail_text(&path, SHELL_TAIL_BYTES).expect("tail");
        assert!(text.ends_with("the last line\n"));
        assert!(
            text.starts_with("filler line"),
            "the cut lands on a line boundary"
        );
        assert!(
            text.len() <= SHELL_TAIL_BYTES as usize + 8,
            "only the end is read"
        );
    }

    #[test]
    fn a_turn_that_sat_in_a_shell_is_not_timed_as_writing() {
        // claude keeps no writing window, and a turn that waited three minutes on a shell is not
        // three minutes of writing: the clock less the wait is what the rate divides by.
        let dir = tempfile::tempdir().expect("temp dir");
        let projects = dir.path().join("projects").join("C--elsewhere");
        std::fs::create_dir_all(&projects).expect("project dir");
        let lines = [
            r#"{"type":"user","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"run it"}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:00:02.000Z","message":{"id":"m1","model":"opus","usage":{"output_tokens":200},"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#,
            r#"{"type":"user","timestamp":"2026-11-11T01:03:02.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"done"}]}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-11T01:03:04.000Z","message":{"id":"m2","model":"opus","usage":{"output_tokens":100},"content":[{"type":"text","text":"finished"}]}}"#,
        ];
        std::fs::write(projects.join("ses-abc.jsonl"), lines.join("\n") + "\n")
            .expect("write transcript");
        let root = dir.path().to_path_buf();

        let turns = claude_turns(&root, "ses-abc").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].ms, 184_000,
            "three minutes and four seconds of clock"
        );
        assert_eq!(
            turns[0].active_ms,
            Some(4_000),
            "the 180 s shell is not writing time"
        );
    }

    #[test]
    fn a_subagent_transcript_keeps_the_prompt_it_was_given() {
        // A subagent's own transcript writes its prompt as a plain string on the first line and
        // everything it does as content blocks. Reading only blocks dropped the one message that
        // says what it was asked to do, so the window showed the work without the task.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("agent-abc.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"api-request-blob","message":{"role":"user","content":[{"type":"text","text":"The following deferred tools are now available"}]}}"#, "\n",
                r#"{"type":"user","message":{"role":"user","content":"用 Bash 前台跑 180 秒"}}"#, "\n",
                r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"plan"},{"type":"text","text":"开始"},{"type":"tool_use","name":"Bash","input":{"command":"sleep 180"}}]}}"#, "\n",
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"done"}]}}"#, "\n"
            ),
        )
        .expect("fixture");

        let text = claude_subagent_text(&path).expect("text");
        assert!(
            text.contains("user: 用 Bash 前台跑 180 秒"),
            "the prompt is the point of it"
        );
        assert!(text.contains("assistant: 开始"));
        // The window is the two sides' words: the call it made and what that call printed are the
        // work behind the reply, which the pane's own transcript already shows.
        assert!(!text.contains("[Bash]"), "a tool call is not a reply");
        assert!(!text.contains("plan"), "thinking is not a reply");
        // The harness's own request blobs are in the same file and are not the conversation.
        assert!(
            !text.contains("deferred tools"),
            "the injected preamble is not the record"
        );
    }

    #[test]
    fn a_pi_subagent_transcript_reads_as_conversation_without_its_system_turns() {
        // The runner's transcript carries the harness's own system turns beside the conversation.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("run_transcript.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"recordType":"message","role":"system","text":"You are a subagent.","sourceEventType":"message_end"}"#, "\n",
                r#"{"recordType":"message","role":"user","text":"只读分析 src/","message":{"role":"user","content":[{"type":"text","text":"只读分析 src/"}]}}"#, "\n",
                r#"{"recordType":"message","role":"assistant","text":"好的","message":{"role":"assistant","content":[{"type":"text","text":"好的"}]}}"#, "\n"
            ),
        )
        .expect("fixture");

        let text = pi_transcript_text(&path).expect("text");
        assert!(text.contains("user: 只读分析 src/"));
        assert!(text.contains("assistant: 好的"));
        assert!(
            !text.contains("You are a subagent."),
            "the harness's own turn is not the record"
        );
    }

    #[test]
    fn a_subagent_prompt_is_shown_without_the_preamble_the_tool_injects() {
        // OpenCode opens every subagent session with one sentence of its own before the task.
        let injected = "You are a subagent spawned by another session.\n只读分析 src/ 的融合算法";
        assert_eq!(
            without_subagent_preamble(injected),
            "只读分析 src/ 的融合算法"
        );
        // A prompt of the reader's own, or one that only looks similar, is left alone.
        assert_eq!(without_subagent_preamble("只读分析 src/"), "只读分析 src/");
        assert_eq!(
            without_subagent_preamble("You are a subagent spawned by another session"),
            "You are a subagent spawned by another session"
        );
    }

    #[test]
    fn claude_tool_result_images_are_paged_as_metadata_and_read_by_exact_nested_index() {
        let (_temp, root) = claude_fixture();
        let path = claude_transcript(&root, "ses-abc").expect("transcript");
        std::fs::write(&path, concat!(
            r#"{"type":"assistant","uuid":"call-row","message":{"content":[{"type":"tool_use","id":"read-1","name":"Read","input":{"file_path":"shot.png"}}]}}"#, "\n",
            r#"{"type":"user","uuid":"result-row","message":{"content":[{"type":"tool_result","tool_use_id":"read-1","content":[{"type":"text","text":"two screenshots"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"BBBB"}}]},{"type":"image","source":{"type":"base64","media_type":"image/webp","data":"CCCC"}}]}}"#, "\n"
        )).expect("fixture");

        let page = claude_page(&root, "ses-abc", None, 10).expect("page");
        let images: Vec<_> = page.blocks.iter().filter(|block| block.kind == "file").collect();
        assert_eq!(images.len(), 3, "tool result pictures must have preview rows");
        assert_eq!(page.blocks[0].tool.as_ref().unwrap().output.as_deref(), Some("two screenshots"));
        for (block, expected) in images.iter().zip([
            "data:image/png;base64,AAAA",
            "data:image/jpeg;base64,BBBB",
            "data:image/webp;base64,CCCC",
        ]) {
            assert!(block.raw.is_none());
            assert_eq!(claude_image(&root, "ses-abc", &block.id).unwrap().as_deref(), Some(expected));
            assert_eq!(claude_image(&root, "another-session", &block.id).unwrap(), None);
        }
        let serialized = serde_json::to_string(&page).unwrap();
        assert!(!serialized.contains("base64"));
        let latest = claude_page(&root, "ses-abc", None, 1).expect("latest");
        assert_eq!(latest.blocks.len(), 3, "all image rows stay in their message");
        assert_eq!(claude_image(&root, "ses-abc", "result-row-0:image:0").unwrap(), None);
        assert_eq!(claude_image(&root, "ses-abc", "result-row-0:image:99").unwrap(), None);
    }

    #[test]
    fn claude_history_images_can_be_looked_up_without_a_uuid_or_timestamp() {
        let (_temp, root) = claude_fixture();
        let path = claude_transcript(&root, "ses-abc").expect("transcript");
        let lines = [
            r#"{"type":"user","uuid":"with-uuid","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"BBBB"}}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"CCCC"}}]}}"#,
        ];
        std::fs::write(path, lines.join("\r\n")).expect("write transcript");
        let page = claude_page(&root, "ses-abc", None, 10).expect("page");
        assert_eq!(page.blocks.len(), 3);
        assert_eq!(page.blocks[0].id, "with-uuid-0");
        assert_ne!(page.blocks[1].id, page.blocks[2].id);
        let latest = claude_page(&root, "ses-abc", None, 1).expect("latest");
        let older = claude_page(&root, "ses-abc", latest.next_cursor.as_deref(), 1).expect("older");
        assert!(latest.has_more);
        assert_eq!(latest.blocks[0].id, page.blocks[2].id);
        assert_eq!(older.blocks[0].id, page.blocks[1].id);
        for (block, image) in page.blocks.iter().zip([
            "data:image/png;base64,AAAA",
            "data:image/jpeg;base64,BBBB",
            "data:image/png;base64,CCCC",
        ]) {
            assert_eq!(block.kind, "file");
            assert!(block.raw.is_none());
            assert_eq!(
                claude_image(&root, "ses-abc", &block.id)
                    .unwrap()
                    .as_deref(),
                Some(image)
            );
        }
    }

    #[test]
    fn a_meta_user_line_is_not_shown_as_something_the_user_typed() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        assert!(
            !page.blocks.iter().any(|b| b
                .text
                .as_deref()
                .unwrap_or("")
                .contains("system-reminder")),
            "system-reminder lines are injected, not typed"
        );
    }

    #[test]
    fn a_background_task_notification_is_not_a_user_message() {
        let lines = [
            r#"{"type":"user","uuid":"prompt","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"<task-notification>Help me interpret this</task-notification>"}}"#,
            r#"{"type":"user","uuid":"notice","timestamp":"2026-11-11T01:00:01.000Z","origin":{"kind":"task-notification"},"promptSource":"system","rowSource":"harness","message":{"role":"user","content":"<task-notification><status>stopped</status><summary>Background shell did not finish</summary></task-notification>"}}"#,
        ];
        let lines = [(0, lines[0].as_bytes()), (1, lines[1].as_bytes())];
        let (blocks, _, has_more) = claude_blocks(&lines, 1);
        assert!(!has_more);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id, "prompt-0");
    }

    #[test]
    fn a_tool_use_picks_up_the_result_that_answers_it() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        let tool = page
            .blocks
            .iter()
            .find(|b| b.kind == "tool")
            .expect("tool block");
        let tool = tool.tool.as_ref().expect("tool payload");
        assert_eq!(tool.name, "Bash");
        assert_eq!(tool.status, "completed");
        assert_eq!(tool.output.as_deref(), Some("ok"));
    }

    #[test]
    fn the_transcript_is_found_under_another_project_directory() {
        let (_temp, root) = claude_fixture();
        assert!(claude_page(&root, "ses-abc", None, 50).is_ok());
    }

    #[test]
    fn recall_removes_the_opencode_turn_from_both_message_models() {
        let (_temp, store, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}"))
            .expect("tables");
        v2_message(&conn, "u1", "ses_1", "user", 1000, r#"{"role":"user"}"#);
        v2_message(&conn, "a1", "ses_1", "assistant", 2000, r#"{"content":[]}"#);
        v2_part(
            &conn,
            "a1",
            "ses_1",
            0,
            "text",
            2000,
            r#"{"type":"text","text":"sure"}"#,
        );
        v1_message(&conn, "u1", "ses_1", "user", 1000);
        v1_message(&conn, "a1", "ses_1", "assistant", 2000);
        v1_part(
            &conn,
            "p1",
            "a1",
            "ses_1",
            2000,
            r#"{"type":"text","text":"sure"}"#,
        );
        drop(conn);
        let removed = opencode_recall(
            &store,
            "ses_1",
            &["u1:text".to_string(), "a1:part:0".to_string()],
        )
        .expect("recall");
        assert_eq!(removed, 2);
        let check = Connection::open(&store).expect("reopen");
        for table in ["session_message", "session_part", "message", "part"] {
            let count: i64 = check
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("count");
            assert_eq!(count, 0, "{table} should be empty");
        }
    }

    #[test]
    fn recall_removes_the_claude_lines_that_produced_the_blocks() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        let ids: Vec<String> = page.blocks.iter().map(|block| block.id.clone()).collect();
        let removed = claude_recall(&root, "ses-abc", &ids).expect("recall");
        assert_eq!(removed, 3);
        assert!(claude_page(&root, "ses-abc", None, 50)
            .expect("page")
            .blocks
            .is_empty());
    }

    #[test]
    fn a_pi_run_that_has_not_named_its_task_is_not_an_error() {
        assert_eq!(pi_run_task_text("{}"), None);
        assert_eq!(
            pi_run_task_text(r#"{"steps":[{"sessionName":"agent: do it"}]}"#).as_deref(),
            Some("user: do it\n"),
        );
    }

    #[test]
    fn recall_removes_a_pi_turn_and_repairs_the_parent_chain() {
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let path = project.join("session.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"session","id":"s1"}"#, "\n",
            r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"go"}}"#, "\n",
            r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":"sure"}}"#, "\n",
            r#"{"type":"message","id":"u2","parentId":"a1","message":{"role":"user","content":"next"}}"#, "\n",
        ))
        .expect("write session");
        let removed =
            pi_recall(dir.path(), "s1", &["u1:0".to_string(), "a1:0".to_string()]).expect("recall");
        assert_eq!(removed, 2);
        let content = std::fs::read_to_string(&path).expect("reread");
        assert!(!content.contains("\"id\":\"u1\""));
        assert!(!content.contains("\"parentId\":\"a1\""));
        assert!(content.contains("\"id\":\"u2\""));
    }

    #[test]
    fn pi_recall_removes_folded_results_only_for_their_own_call_and_repairs_the_next_parent() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        let retained = concat!(
            r#"{"type":"session","id":"s1"}"#,
            "\n",
            r#"{"type":"message","id":"prev","parentId":null,"message":{"role":"assistant","content":[{"type":"toolCall","name":"read","id":"call"}]}}"#,
            "\n",
            r#"{ "type": "message", "id":"old", "parentId":"prev", "message":{"role":"toolResult","toolCallId":"call","content":"keep"} }"#,
            "\n",
        );
        let recalled = concat!(
            r#"{"type":"message","id":"u1","parentId":"old","message":{"role":"user","content":"go"}}"#,
            "\n",
            r#"{"type":"message","id":"a1","parentId":"u1","message":{"role":"assistant","content":[{"type":"toolCall","name":"read","id":"call"},{"type":"toolCall","name":"list","id":"other"}]}}"#,
            "\n",
            r#"{"type":"message","id":"r1","parentId":"a1","message":{"role":"toolResult","toolCallId":"call","content":"result one"}}"#,
            "\n",
            r#"{"type":"message","id":"r2","parentId":"r1","message":{"role":"toolResult","toolCallId":"other","content":"result two"}}"#,
            "\n",
        );
        let next = r#"{"type":"message","id":"u2","parentId":"r2","message":{"role":"user","content":"next"}}"#;
        std::fs::write(&path, format!("{retained}{recalled}{next}\n")).unwrap();
        let removed = pi_recall(
            dir.path(),
            "s1",
            &["u1:0".into(), "a1:0".into(), "a1:1".into()],
        )
        .unwrap();
        assert_eq!(
            removed, 4,
            "two hidden results belong to the removed call entry"
        );
        let content = std::fs::read_to_string(path).unwrap();
        let rest = content
            .strip_prefix(retained)
            .expect("old call with same id must be untouched");
        let row: Value = serde_json::from_str(rest).expect("only the next user entry remains");
        assert_eq!(row["id"], "u2");
        assert_eq!(row["parentId"], "old");
    }

    #[test]
    fn pi_recall_keeps_sibling_results_and_crlf_on_repaired_lines() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        let rows = [
            r#"{"type":"session","id":"s1"}"#,
            r#"{"type":"message","id":"a","message":{"role":"assistant","content":[{"type":"toolCall","id":"call"}]}}"#,
            r#"{"type":"message","id":"sibling","parentId":"a","message":{"role":"toolResult","toolCallId":"call"}}"#,
            r#"{"type":"message","id":"result","parentId":"a","message":{"role":"toolResult","toolCallId":"call"}}"#,
            r#"{"type":"message","id":"next","parentId":"result","message":{"role":"user","content":"next"}}"#,
        ];
        std::fs::write(&path, rows.join("\r\n") + "\r\n").unwrap();
        assert_eq!(pi_recall(dir.path(), "s1", &["a:0".into()]).unwrap(), 2);
        let content = std::fs::read_to_string(path).unwrap();
        assert_eq!(content.matches("\r\n").count(), 3);
        assert!(content.contains("sibling"));
        assert!(!content.contains("parentId"));
    }

    #[test]
    fn pi_recall_refuses_a_recalled_id_shared_with_a_foreign_branch() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        std::fs::write(&path, concat!(
            r#"{"type":"session","id":"s1"}"#, "\n",
            r#"{"type":"message","id":"dup","parentId":null,"message":{"role":"assistant","content":"foreign"}}"#, "\n",
            r#"{"type":"message","id":"dup","parentId":null,"message":{"role":"user","content":"unrelated duplicate"}}"#, "\n",
            r#"{"type":"message","id":"dup","parentId":"dup","message":{"role":"user","content":"remove"}}"#, "\n",
        )).unwrap();
        let original = std::fs::read_to_string(&path).unwrap();
        assert!(pi_recall(dir.path(), "s1", &["dup:0".into()]).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn pi_recall_refuses_an_ambiguous_parent_before_rewriting_anything() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        let original = concat!(
            r#"{"type":"session","id":"s1"}"#,
            "\n",
            r#"{"type":"message","id":"root","parentId":null,"message":{"role":"user","content":"root"}}"#,
            "\n",
            r#"{"type":"message","id":"dup","parentId":"root","message":{"role":"assistant","content":"original ancestor"}}"#,
            "\n",
            r#"{"type":"message","id":"dup","parentId":"root","message":{"role":"user","content":"foreign duplicate"}}"#,
            "\n",
            r#"{"type":"message","id":"target","parentId":"dup","message":{"role":"user","content":"remove"}}"#,
            "\n",
        );
        std::fs::write(&path, original).unwrap();

        assert!(pi_recall(dir.path(), "s1", &["target:0".into()]).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn pi_recall_refuses_an_ambiguous_duplicate_requested_id_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        let original = concat!(
            r#"{"type":"session","id":"s1"}"#,
            "\n",
            r#"{"type":"message","id":"dup","parentId":null,"message":{"role":"user","content":"target"}}"#,
            "\n",
            r#"{"type":"message","id":"dup","parentId":null,"message":{"role":"user","content":"foreign duplicate"}}"#,
            "\n",
            r#"{"type":"message","id":"leaf","parentId":"dup","message":{"role":"assistant","content":"latest"}}"#,
            "\n",
        );
        std::fs::write(&path, original).unwrap();

        assert!(pi_recall(dir.path(), "s1", &["dup:0".into()]).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn pi_recall_does_not_repair_an_already_missing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let path = project.join("session.jsonl");
        let retained = concat!(
            r#"{"type":"session","id":"s1"}"#,
            "\r\n",
            r#"{ "type":"message", "id":"other", "parentId":"missing", "message":{"role":"user","content":"unrelated"} }"#,
            "\r\n",
        );
        let target = r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"go"}}"#;
        std::fs::write(&path, format!("{retained}{target}\r\n")).unwrap();
        assert_eq!(pi_recall(dir.path(), "s1", &["u1:0".into()]).unwrap(), 1);
        assert_eq!(std::fs::read_to_string(path).unwrap(), retained);
    }

    #[test]
    fn a_pi_recall_keeps_unrelated_lines_and_a_truncated_tail_verbatim() {
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let path = project.join("session.jsonl");
        let header = "{ \"type\": \"session\", \"id\": \"s1\" }";
        let malformed = "this line is not json";
        let truncated = r#"{"type":"message","id":"u3","parentId":"u2""#;
        std::fs::write(
            &path,
            format!(
                "{header}\n\
                 {{\"type\":\"message\",\"id\":\"u1\",\"parentId\":null,\"message\":{{\"role\":\"user\",\"content\":\"go\"}}}}\n\
                 {{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"message\":{{\"role\":\"assistant\",\"content\":\"sure\"}}}}\n\
                 {malformed}\n\
                 {{\"type\":\"message\",\"id\":\"u2\",\"parentId\":\"a1\",\"message\":{{\"role\":\"user\",\"content\":\"next\"}}}}\n\
                 {truncated}"
            ),
        )
        .expect("write session");
        let removed =
            pi_recall(dir.path(), "s1", &["u1:0".to_string(), "a1:0".to_string()]).expect("recall");
        assert_eq!(removed, 2);
        let content = std::fs::read_to_string(&path).expect("reread");
        assert!(
            content.contains(header),
            "an untouched line kept its spelling"
        );
        assert!(
            content.contains(malformed),
            "a line that does not parse was not dropped"
        );
        assert!(
            content.ends_with(truncated),
            "a truncated tail was not dropped"
        );
        assert!(!content.contains("\"parentId\":\"a1\""));
        assert!(content.contains("\"id\":\"u2\""));
    }

    #[test]
    fn a_pi_recall_refuses_a_parent_cycle_instead_of_looping() {
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        let path = project.join("session.jsonl");
        std::fs::write(
            &path,
            concat!(
                r#"{"type":"session","id":"s1"}"#, "\n",
                r#"{"type":"message","id":"r1","parentId":"r2","message":{"role":"user","content":"x"}}"#, "\n",
                r#"{"type":"message","id":"r2","parentId":"r1","message":{"role":"assistant","content":"y"}}"#, "\n",
                r#"{"type":"message","id":"a1","parentId":"r1","message":{"role":"user","content":"z"}}"#, "\n",
            ),
        )
        .expect("write session");
        let removed =
            pi_recall(dir.path(), "s1", &["r1:0".to_string(), "r2:0".to_string()]).expect("recall");
        assert_eq!(removed, 2);
        let content = std::fs::read_to_string(&path).expect("reread");
        assert!(content.contains("\"id\":\"a1\""));
        assert!(!content.contains("\"parentId\":\"r1\""));
    }

    #[test]
    fn a_pi_recall_reports_an_absent_boundary() {
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        std::fs::write(
            project.join("session.jsonl"),
            concat!(
                r#"{"type":"session","id":"s1"}"#, "\n",
                r#"{"type":"message","id":"u1","parentId":null,"message":{"role":"user","content":"go"}}"#, "\n",
            ),
        )
        .expect("write session");
        assert!(pi_recall(dir.path(), "s1", &["missing:0".to_string()]).is_err());
    }

    #[test]
    fn a_claude_recall_keeps_lines_it_cannot_parse() {
        let dir = tempfile::tempdir().expect("temp dir");
        let projects = dir.path().join("projects").join("C--elsewhere");
        std::fs::create_dir_all(&projects).expect("project dir");
        let path = projects.join("ses-abc.jsonl");
        let malformed = "not a json line";
        std::fs::write(
            &path,
            format!(
                "{}\n{malformed}\n{}\n",
                r#"{"type":"user","uuid":"u1","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"go"}}"#,
                r#"{"type":"assistant","uuid":"a1","timestamp":"2026-11-11T01:00:05.000Z","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}"#,
            ),
        )
        .expect("write transcript");
        let root = dir.path().to_path_buf();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        let ids: Vec<String> = page.blocks.iter().map(|block| block.id.clone()).collect();
        let removed = claude_recall(&root, "ses-abc", &ids).expect("recall");
        assert_eq!(removed, 2);
        let content = std::fs::read_to_string(&path).expect("reread");
        assert!(
            content.contains(malformed),
            "an unparseable line was not dropped"
        );
        assert!(!content.contains("\"uuid\":\"u1\""));
        assert!(claude_recall(&root, "ses-abc", &["missing".to_string()]).is_err());
    }

    #[test]
    fn a_turns_tokens_are_counted_from_the_moment_it_started() {
        // The pane measures the turn's wall clock itself; the tokens are the store's, and only the
        // ones written after the reader's message count. Guessing from characters would be a
        // number that looks measured and is not.
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        std::fs::write(
            project.join("session.jsonl"),
            concat!(
                r#"{"type":"session","id":"s1"}"#, "
",
                r#"{"type":"message","id":"a0","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"assistant","content":"old","usage":{"input":10,"output":7}}}"#, "
",
                r#"{"type":"message","id":"u1","timestamp":"2026-11-11T01:01:00.000Z","message":{"role":"user","content":"go"}}"#, "
",
                r#"{"type":"message","id":"a1","timestamp":"2026-11-11T01:01:10.000Z","message":{"role":"assistant","model":"glm-5.3-flash","content":"one","usage":{"input":10,"output":5}}}"#, "
",
                r#"{"type":"message","id":"a2","timestamp":"2026-11-11T01:01:20.000Z","message":{"role":"assistant","model":"glm-5.3-flash","content":"two","usage":{"input":10,"output":8}}}"#, "
",
            ),
        )
        .expect("write session");
        let since = super::super::stats::iso_ms("2026-11-11T01:01:00.000Z").expect("iso");
        let usage = pi_turn_tokens(dir.path(), "s1", since).expect("tokens");
        assert_eq!(usage.output, 13);
        assert_eq!(usage.model.as_deref(), Some("glm-5.3-flash"));
        // Nothing was written after the whole session: a turn with no words has no figure.
        let later = super::super::stats::iso_ms("2026-11-11T02:00:00.000Z").expect("iso");
        assert_eq!(
            pi_turn_tokens(dir.path(), "s1", later).expect("tokens"),
            TurnUsage {
                output: 0,
                model: None
            }
        );
    }

    #[test]
    fn a_pi_turn_reports_no_writing_window_of_its_own() {
        // `durationMs` is the model call's whole span, waiting included: measured on this
        // machine, a turn that answered in one line over a three-minute wait records 173 s, which
        // divides two tokens into 0 tok/s. pi keeps no window a rate can divide by, so the store
        // gives none and the pane's own timing of the turn it watched fills it in.
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        std::fs::write(
            project.join("session.jsonl"),
            concat!(
                r#"{"type":"session","id":"s1"}"#, "
",
                r#"{"type":"message","id":"u1","timestamp":"2026-11-11T01:00:00.000Z","message":{"role":"user","content":"go"}}"#, "
",
                r#"{"type":"message","id":"a1","timestamp":"2026-11-11T01:02:53.000Z","message":{"role":"assistant","model":"glm-5.3-flash","durationMs":173293,"content":"one","usage":{"input":10,"output":2,"reasoning":1}}}"#, "
",
            ),
        )
        .expect("write session");
        let turns = pi_turns(dir.path(), "s1").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].tokens, 2,
            "the store's output field, as the others use it"
        );
        assert_eq!(
            turns[0].active_ms, None,
            "the call's whole span is not writing time, and a rate over it read 0"
        );
        assert_eq!(
            turns[0].ms, 173_000,
            "the turn's own clock is still recorded"
        );
    }

    #[test]
    fn a_claude_page_can_have_older_messages_in_the_same_read_window() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 2).expect("page");
        assert_eq!(page.blocks.len(), 2);
        assert!(page.blocks.iter().all(|block| block.role != "user"));
        assert!(page.has_more, "the prompt is on the older page");
        let cursor = page.next_cursor.expect("cursor");
        let next = claude_page(&root, "ses-abc", Some(&cursor), 1).expect("older");
        assert_eq!(next.blocks.len(), 1);
        assert_eq!(next.blocks[0].text.as_deref(), Some("fix the login bug"));
        assert!(!next.has_more, "the prompt is the first message");
    }

    /// `recall_refusal` names both panel-only tools in the pane's own words: neither store can take
    /// a sent message back out, and a local tombstone would leave the pane and the store telling
    /// two different stories.
    #[test]
    fn recall_refuses_dsh_and_zcode_with_their_own_message() {
        for tool in ["dsh", "zcode"] {
            let refusal = recall_refusal(tool).expect("recall must refuse");
            assert!(
                refusal.contains("不支持撤回"),
                "unexpected refusal for {tool}: {refusal}"
            );
        }
        for tool in ["opencode", "claude", "pi", "codex"] {
            assert!(
                recall_refusal(tool).is_none(),
                "{tool} keeps its recall"
            );
        }
    }
}
