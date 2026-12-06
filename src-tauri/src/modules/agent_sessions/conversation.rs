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

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::BufRead;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

/// A part's JSON longer than this is truncated when shown raw, so a schema nobody has seen cannot
/// put an unbounded string into the pane.
const MAX_RAW_BYTES: usize = 4096;

/// The default page, in messages. A message expands fully, so the blocks a page returns can be
/// several times this.
const DEFAULT_PAGE: u32 = 60;
const MAX_PAGE: u32 = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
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
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationPage {
    pub blocks: Vec<Block>,
    pub has_more: bool,
    /// Where the next older page starts, in a form only the reader that produced it understands.
    /// `None` when this page reached the beginning.
    pub next_cursor: Option<String>,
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
    let (before_ms, before_id) = split_cursor(cursor);
    let has_v2 = table_exists(&conn, "session_message");
    let has_v2_parts = table_exists(&conn, "session_part");
    // One more than the page, so "is there an older one" is answered by the query rather than
    // guessed from a full page.
    let want = i64::from(limit) + 1;

    let mut heads = v2_heads(&conn, session_id, before_ms, before_id.as_deref(), want, has_v2)?;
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

    let has_more = heads.len() as i64 > i64::from(limit);
    heads.truncate(limit as usize);
    let next_cursor = heads
        .last()
        .map(|head| join_cursor(head.at_ms, &head.id));
    heads.reverse();

    let mut blocks = Vec::new();
    for head in &heads {
        expand(&conn, head, has_v2_parts, &mut blocks)?;
    }
    Ok(ConversationPage {
        blocks,
        has_more,
        next_cursor,
    })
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
        let (id, at_ms, data) = row.map_err(|error| format!("cannot read the opencode store: {error}"))?;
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
        _ => out.push(Block {
            id: format!("{}:unknown", head.id),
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
    let Ok(mut stmt) = conn.prepare(
        "SELECT ordinal, data FROM session_part WHERE message_id = ?1 ORDER BY ordinal",
    ) else {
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
        file.get("name").or_else(|| file.get("filename")).and_then(Value::as_str),
        file["mime"].as_str().or_else(|| image_uri(file).map(|(_, mime)| mime)),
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
    for url in [file["url"].as_str(), file["uri"].as_str()].into_iter().flatten() {
        if let Some((header, body)) = url.strip_prefix("data:").and_then(|url| url.split_once(',')) {
            let mime = header.split(';').next().unwrap_or_default();
            if image_mime(mime) && !body.is_empty() {
                return Some((url, mime));
            }
        }
    }
    None
}

fn image_mime(mime: &str) -> bool {
    mime.strip_prefix("image/").is_some_and(|subtype| {
        !subtype.is_empty() && subtype.bytes().all(|byte| {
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
    let length = cursor.and_then(|text| text.parse::<u64>().ok()).unwrap_or(file_length).min(file_length);
    let mut window: u64 = 1 << 20;
    loop {
        let start = length.saturating_sub(window);
        let mut file = std::fs::File::open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(start))
            .map_err(|error| format!("cannot seek {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(length - start).read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let mut offset = start;
        let lines: Vec<_> = bytes.split_inclusive(|byte| *byte == b'\n')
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
            });
        }
        window = window.saturating_mul(4);
    }
}

/// The transcript file for a session, wherever the project directory that holds it is named.
///
/// `transcripts/` is searched beside `projects/` because both exist in the wild (the same note
/// `claude.rs` makes for the session list).
fn claude_transcript(store_root: &Path, session_id: &str) -> Option<std::path::PathBuf> {
    let file = format!("{session_id}.jsonl");
    for folder in ["projects", "transcripts"] {
        let Ok(entries) = std::fs::read_dir(store_root.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(&file);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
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
    let mut push = |kind: &str, role: &str, text: Option<String>, tool: Option<ToolBlock>, raw: Option<String>, index: usize| {
        out.push(Block {
            id: format!("{id_base}-{index}"),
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
                        item.get("thinking").and_then(Value::as_str).map(str::to_string),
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
                            }),
                            None,
                            index,
                        );
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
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
        "opencode" => {
            let store = super::opencode::default_db_path().ok_or(
                "cannot locate the home directory, so the opencode store is unknown",
            )?;
            crate::modules::fs::blocking(move || {
                opencode_image(&store, &session_id, &block_id)
            })
            .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || claude_image(&root, &session_id, &block_id)).await
        }
        other => Err(format!("unsupported tool: {other}")),
    }
}

fn opencode_image(store: &Path, session_id: &str, block_id: &str) -> Result<Option<String>, String> {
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
    let Some(body) = row.optional().map_err(|error| format!("cannot read the opencode store: {error}"))? else {
        return Ok(None);
    };
    let Ok(part) = serde_json::from_str::<Value>(&body) else {
        return Ok(None);
    };

    if let Some((field, index)) = entry {
        return Ok(image_url_of(&part[field][index]));
    }
    Ok(image_url_of(&part).or_else(|| {
        part["state"]["content"].as_array()?.iter()
            .filter(|item| item["type"].as_str() == Some("file"))
            .find_map(image_url_of)
    }))
}

fn claude_image(root: &Path, session_id: &str, block_id: &str) -> Result<Option<String>, String> {
    let Some((id, index)) = block_id.rsplit_once('-') else {
        return Ok(None);
    };
    let Ok(index) = index.parse::<usize>() else {
        return Ok(None);
    };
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
        let item = &value["message"]["content"][index];
        if item["type"].as_str() == Some("image") && claude_line_id(&value, &line) == id {
            let source = &item["source"];
            return Ok(source["data"].as_str().and_then(|data| {
                image_data_url(source["media_type"].as_str().unwrap_or("image/png"), data)
            }));
        }
    }
    Ok(None)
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
        "opencode" => {
            let store = super::opencode::default_db_path().ok_or(
                "cannot locate the home directory, so the opencode store is unknown",
            )?;
            crate::modules::fs::blocking(move || {
                opencode_page(&store, &session_id, cursor.as_deref(), limit)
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
        other => Err(format!("unsupported tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
        v1_part(&conn, "p1", "m1", "ses_1", 1001, r#"{"type":"text","text":"hello"}"#);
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
        v2_message(&conn, "msg_3", "ses_v2", "assistant", 3000, r#"{"content":[]}"#);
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
        v2_message(&conn, "msg_s", "ses_stream", "assistant", 1000, r#"{"content":[]}"#);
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
        let picture = opencode_image(&store, "ses_v2", &file.id).unwrap().expect("picture");
        assert_eq!(picture.strip_prefix("data:image/png;base64,").unwrap().len(), 4 * 1024 * 1024);
        assert!(opencode_image(&store, "another_session", &file.id).unwrap().is_none());
    }

    #[test]
    fn opencode_history_images_find_inline_content_and_the_exact_part() {
        let (_temp, store, conn) = empty_store();
        conn.execute_batch(&format!("{V1_TABLES}{V2_TABLES}")).expect("tables");
        v2_message(&conn, "msg_inline", "ses_1", "assistant", 1000,
            r#"{"content":[{"type":"file","uri":"data:image/png;base64,AAAA"}]}"#);
        v2_message(&conn, "msg_split", "ses_1", "assistant", 2000, r#"{"content":[]}"#);
        v2_part(&conn, "msg_split", "ses_1", 9, "file", 2000,
            r#"{"type":"file","uri":"data:image/jpeg;base64,BBBB","mime":"image/jpeg"}"#);
        drop(conn);
        let page = opencode_page(&store, "ses_1", None, 10).expect("page");
        let files: Vec<_> = page.blocks.iter().filter(|block| block.kind == "file").collect();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].text.as_deref(), Some("file (image/png)"));
        assert_eq!(opencode_image(&store, "ses_1", &files[0].id).unwrap().as_deref(), Some("data:image/png;base64,AAAA"));
        assert_eq!(opencode_image(&store, "ses_1", &files[1].id).unwrap().as_deref(), Some("data:image/jpeg;base64,BBBB"));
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
            texts.iter().filter(|text| **text == "the same reply").count(),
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
        assert!(opencode_image(&store, "ses_1", &file.id).unwrap().unwrap().starts_with("data:image/png;base64,"));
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
    fn claude_reads_backwards_and_keeps_only_content_lines() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        let kinds: Vec<&str> = page.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["text", "reasoning", "tool"]);
        assert_eq!(page.blocks[0].role, "user");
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
            "data:image/png;base64,AAAA", "data:image/jpeg;base64,BBBB", "data:image/png;base64,CCCC",
        ]) {
            assert_eq!(block.kind, "file");
            assert!(block.raw.is_none());
            assert_eq!(claude_image(&root, "ses-abc", &block.id).unwrap().as_deref(), Some(image));
        }
    }

    #[test]
    fn a_meta_user_line_is_not_shown_as_something_the_user_typed() {
        let (_temp, root) = claude_fixture();
        let page = claude_page(&root, "ses-abc", None, 50).expect("page");
        assert!(
            !page
                .blocks
                .iter()
                .any(|b| b.text.as_deref().unwrap_or("").contains("system-reminder")),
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
}
