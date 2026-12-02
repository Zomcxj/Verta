//! One session's transcript, normalized across the tools that keep one.
//!
//! opencode keeps messages in two tables of a SQLite store and claude keeps them as JSONL lines;
//! the chat pane renders neither, it renders [`Block`]s. Every read here is read-only and
//! page-sized: a real opencode session carries thousands of parts in a 585 MB store, and a real
//! claude transcript is 29 MB, so nothing loads a whole store or a whole file.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

/// A part's JSON longer than this is truncated when shown raw, so a schema nobody has seen cannot
/// put an unbounded string into the pane.
const MAX_RAW_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    pub id: String,
    /// "user" | "assistant" | "tool"
    pub role: String,
    /// "text" | "reasoning" | "tool" | "file" | "unknown"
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
    /// Where the next older page starts. `None` when this page reached the beginning.
    pub next_before_ms: Option<i64>,
}

/// One page of an opencode session, oldest first, plus where the next older page starts.
///
/// Only `part` rows are read; the role comes from the `message` row the part belongs to, cached
/// per page because a message owns several parts.
pub fn opencode_page(
    store: &Path,
    session_id: &str,
    before_ms: Option<i64>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let conn = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| format!("cannot open the opencode store: {error}"))?;
    let mut stmt = conn
        .prepare(
            "SELECT id, message_id, time_created, data FROM part
             WHERE session_id = ?1 AND (?2 IS NULL OR time_created < ?2)
             ORDER BY time_created DESC, id DESC
             LIMIT ?3",
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;
    let rows: Vec<(String, String, i64, String)> = stmt
        .query_map(
            rusqlite::params![session_id, before_ms, i64::from(limit)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|error| format!("cannot read the opencode store: {error}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("cannot read the opencode store: {error}"))?;

    let has_more = rows.len() as u32 == limit;
    let next_before_ms = rows.last().map(|row| row.2);
    let mut roles: HashMap<String, String> = HashMap::new();
    let mut blocks = Vec::with_capacity(rows.len());
    // The query walks backwards so the newest page is the cheap one; the pane reads forwards.
    for (id, message_id, at_ms, data) in rows.into_iter().rev() {
        let Ok(part) = serde_json::from_str::<Value>(&data) else {
            continue;
        };
        if let Some(block) = opencode_block(&conn, &mut roles, &id, &message_id, at_ms, &part, &data)
        {
            blocks.push(block);
        }
    }
    Ok(ConversationPage {
        blocks,
        has_more,
        next_before_ms,
    })
}

fn message_role(
    conn: &Connection,
    roles: &mut HashMap<String, String>,
    message_id: &str,
) -> String {
    if let Some(role) = roles.get(message_id) {
        return role.clone();
    }
    let role = conn
        .query_row("SELECT data FROM message WHERE id = ?1", [message_id], |row| {
            row.get::<_, String>(0)
        })
        .ok()
        .and_then(|data| serde_json::from_str::<Value>(&data).ok())
        .and_then(|value| {
            value
                .get("role")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "assistant".to_string());
    roles.insert(message_id.to_string(), role.clone());
    role
}

#[allow(clippy::too_many_arguments)]
fn opencode_block(
    conn: &Connection,
    roles: &mut HashMap<String, String>,
    id: &str,
    message_id: &str,
    at_ms: i64,
    part: &Value,
    data: &str,
) -> Option<Block> {
    let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
    let mut plain = |kind: &str, text: Option<String>| Block {
        id: id.to_string(),
        role: message_role(conn, roles, message_id),
        kind: kind.to_string(),
        at_ms,
        text,
        tool: None,
        raw: None,
    };
    Some(match kind {
        // Bookkeeping, not content: turn boundaries and the token counts they carry.
        "step-start" | "step-finish" | "compaction" => return None,
        "text" => plain("text", part.get("text").and_then(Value::as_str).map(str::to_string)),
        "reasoning" => plain(
            "reasoning",
            part.get("text").and_then(Value::as_str).map(str::to_string),
        ),
        "tool" => {
            let state = part.get("state").cloned().unwrap_or(Value::Null);
            Block {
                id: id.to_string(),
                role: "tool".to_string(),
                kind: "tool".to_string(),
                at_ms,
                text: None,
                tool: Some(ToolBlock {
                    name: part
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string(),
                    status: state
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    input: state.get("input").map(|input| input.to_string()),
                    output: state
                        .get("output")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }),
                raw: None,
            }
        }
        // The payload is a data URL of unbounded size; only what the file is gets through.
        "file" => plain(
            "file",
            Some(
                match (
                    part.get("filename").and_then(Value::as_str),
                    part.get("mime").and_then(Value::as_str),
                ) {
                    (Some(name), Some(mime)) => format!("{name} ({mime})"),
                    (Some(name), None) => name.to_string(),
                    _ => "file".to_string(),
                },
            ),
        ),
        // The record of a file change. It carries the file names and a hash, never the diff:
        // the change itself is in the `tool` part that made it, so this says only what moved.
        "patch" => plain("patch", Some(patch_files(part))),
        _ => Block {
            id: id.to_string(),
            role: message_role(conn, roles, message_id),
            kind: "unknown".to_string(),
            at_ms,
            text: None,
            tool: None,
            raw: Some(truncate(data)),
        },
    })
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
    before_ms: Option<i64>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let path = claude_transcript(store_root, session_id)
        .ok_or_else(|| format!("no transcript for session {session_id}"))?;
    let length = std::fs::metadata(&path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?
        .len();
    let mut window: u64 = 1 << 20;
    loop {
        let start = length.saturating_sub(window);
        let mut file = std::fs::File::open(&path)
            .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::Start(start))
            .map_err(|error| format!("cannot seek {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.split('\n').filter(|line| !line.trim().is_empty()).collect();
        if start > 0 && !lines.is_empty() {
            // The first line of a window that does not start at byte 0 is a fragment.
            lines.remove(0);
        }
        let blocks = claude_blocks(&lines, before_ms, limit);
        if blocks.len() as u32 >= limit || start == 0 {
            let next_before_ms = blocks.first().map(|block| block.at_ms);
            return Ok(ConversationPage {
                blocks,
                has_more: start > 0,
                next_before_ms,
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

/// The content blocks in `lines`, oldest first, at most `limit` of them.
///
/// Lines are walked newest first because a tool's result arrives on a line of its own, after the
/// call it answers; remembering the results on the way back lets each call be given its own.
fn claude_blocks(lines: &[&str], before_ms: Option<i64>, limit: u32) -> Vec<Block> {
    let mut results: HashMap<String, (String, String)> = HashMap::new();
    let mut blocks: Vec<Block> = Vec::new();
    for line in lines.iter().rev() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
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
        // A system-reminder is injected by the tool, not typed by the person reading this.
        if value.get("isMeta").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let at_ms = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if before_ms.is_some_and(|boundary| at_ms >= boundary) {
            continue;
        }
        let mut line_blocks = claude_line_blocks(&value, kind, at_ms, content, &results);
        line_blocks.reverse();
        blocks.extend(line_blocks);
        if blocks.len() as u32 >= limit {
            break;
        }
    }
    blocks.truncate(limit as usize);
    blocks.reverse();
    blocks
}

fn claude_line_blocks(
    value: &Value,
    kind: &str,
    at_ms: i64,
    content: Option<&Value>,
    results: &HashMap<String, (String, String)>,
) -> Vec<Block> {
    let id_base = value
        .get("uuid")
        .and_then(Value::as_str)
        .unwrap_or("line")
        .to_string();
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

/// The files a `patch` part names, as one line.
///
/// The part itself is `{ hash, files: [path] }` and holds no diff - the change is in the `tool`
/// part that made it - so this is what the pane can honestly show for it.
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

/// One page of a session's transcript, normalized for the chat pane.
///
/// Read-only: the store is opened `SQLITE_OPEN_READ_ONLY` and a transcript file is only read.
#[tauri::command]
pub async fn agent_conversation(
    tool: String,
    session_id: String,
    before_ms: Option<i64>,
    limit: Option<u32>,
) -> Result<ConversationPage, String> {
    let limit = limit.unwrap_or(200).clamp(1, 500);
    match tool.as_str() {
        "opencode" => {
            let store = super::opencode::default_db_path().ok_or(
                "cannot locate the home directory, so the opencode store is unknown",
            )?;
            crate::modules::fs::blocking(move || {
                opencode_page(&store, &session_id, before_ms, limit)
            })
            .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            crate::modules::fs::blocking(move || {
                claude_page(&root, &session_id, before_ms, limit)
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
    /// A store with the two tables opencode writes and the six parts the tests need.
    fn fixture_store() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE message (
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
            );",
        )
        .expect("create tables");

        let message = |id: &str, role: &str, at: i64| {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data)
                 VALUES (?1, 'ses_1', ?2, ?2, ?3)",
                rusqlite::params![
                    id,
                    at,
                    format!("{{\"role\":\"{role}\",\"time\":{{\"created\":{at}}}}}")
                ],
            )
            .expect("insert message");
        };
        message("m1", "user", 1000);
        message("m2", "assistant", 2000);

        let part = |id: &str, message_id: &str, at: i64, data: String| {
            conn.execute(
                "INSERT INTO part (id, message_id, session_id, time_created, time_updated, data)
                 VALUES (?1, ?2, 'ses_1', ?3, ?3, ?4)",
                rusqlite::params![id, message_id, at, data],
            )
            .expect("insert part");
        };
        part("p0", "m1", 1000, r#"{"type":"step-start"}"#.to_string());
        part("p1", "m1", 1001, r#"{"type":"text","text":"hello"}"#.to_string());
        part(
            "p2",
            "m2",
            2000,
            r#"{"type":"tool","tool":"edit","callID":"c1","state":{"status":"completed","input":{"filePath":"a.rs"},"output":"done"}}"#
                .to_string(),
        );
        // Four megabytes of payload: it must never reach a block.
        part(
            "p3",
            "m2",
            2001,
            format!(
                r#"{{"type":"file","mime":"image/png","filename":"shot.png","url":"data:image/png;base64,{}"}}"#,
                "A".repeat(4 * 1024 * 1024)
            ),
        );
        part(
            "p4",
            "m2",
            2002,
            r#"{"type":"weird-new-type","payload":"future"}"#.to_string(),
        );
        part(
            "p5",
            "m2",
            2003,
            r#"{"type":"step-finish","tokens":{"total":10}}"#.to_string(),
        );
        part(
            "p6",
            "m2",
            2004,
            r#"{"type":"patch","hash":"fc41c022","files":["D:/work/a.rs","D:/work/b.rs"]}"#
                .to_string(),
        );
        (dir, path)
    }

    #[test]
    fn a_page_holds_only_content_parts_in_display_order() {
        let (_temp, store) = fixture_store();
        let page = opencode_page(&store, "ses_1", None, 200).expect("page");
        let kinds: Vec<&str> = page.blocks.iter().map(|b| b.kind.as_str()).collect();
        assert_eq!(kinds, ["text", "tool", "file", "unknown", "patch"]);
        assert_eq!(page.blocks[0].role, "user");
        assert_eq!(page.blocks[0].text.as_deref(), Some("hello"));
        assert!(!page.has_more);
    }

    #[test]
    fn a_patch_part_names_the_files_it_changed_and_claims_no_diff() {
        let (_temp, store) = fixture_store();
        let page = opencode_page(&store, "ses_1", None, 200).expect("page");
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
    fn a_file_part_carries_no_payload() {
        let (_temp, store) = fixture_store();
        let page = opencode_page(&store, "ses_1", None, 200).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        assert_eq!(file.text.as_deref(), Some("shot.png (image/png)"));
        assert!(file.raw.is_none());
        assert!(
            file.text.as_ref().map(|text| text.len()).unwrap_or(0) < 200,
            "the 4 MiB data URL must not survive into the block"
        );
    }

    #[test]
    fn an_unknown_part_type_becomes_raw_text_bounded() {
        let (_temp, store) = fixture_store();
        let page = opencode_page(&store, "ses_1", None, 200).expect("page");
        let unknown = page
            .blocks
            .iter()
            .find(|b| b.kind == "unknown")
            .expect("unknown block");
        assert!(unknown.raw.as_ref().expect("raw").len() <= MAX_RAW_BYTES);
    }

    #[test]
    fn a_page_reports_more_and_where_to_continue() {
        let (_temp, store) = fixture_store();
        let first = opencode_page(&store, "ses_1", None, 2).expect("first page");
        assert!(first.has_more);
        let boundary = first.next_before_ms.expect("boundary");
        let next = opencode_page(&store, "ses_1", Some(boundary), 2).expect("second page");
        assert!(!next.blocks.is_empty());
        assert!(next.blocks.iter().all(|block| block.at_ms < boundary));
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
}
