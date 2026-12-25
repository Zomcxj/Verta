//! codex's stored history: one thread's rollout, paged, timed, costed and pictured.
//!
//! The session list already reads `state_<n>.sqlite` for a thread's name and directory, and the
//! usage window reads the same rollouts for their token records. This module is the third reader:
//! the transcript a chat pane draws, the per-turn stats under it, the context reading beside the
//! composer, and the one picture a reader clicks.
//!
//! A rollout is an append-only JSONL file. Modern codex writes the conversation twice - as
//! `event_msg` `item_completed` items and as `response_item` records - so a page reads one shape,
//! never both. The canonical item events win when the file has them; older rollouts fall back to
//! the response records.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use rusqlite::OptionalExtension;
use serde_json::Value;

use super::codex_rollout::Rollout;
use super::conversation::{Block, ConversationPage, ToolBlock, TurnStat};
use super::stats::iso_ms;

/// The default page, in items. One item expands to every block it carries, so a page can be a few
/// times this in blocks.
const PAGE_WINDOW: u64 = 256 * 1024;
const MAX_PAGE: u32 = 200;
const MAX_PAGE_BYTES: usize = 4 * 1024 * 1024;
const ITEM_TOO_LARGE: &str = "a single Codex history item is too large for the 4 MiB page limit";
/// A picture a reader clicked is read into a data URL, so it has to stay a picture and not a whole
/// disk: the bound is checked before the read and again on the bytes.
const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
/// Base64 expands by 4/3, and the data URL header is a few dozen bytes.
const MAX_INLINE_IMAGE_URL_BYTES: usize = (MAX_IMAGE_BYTES as usize) * 4 / 3 + 4096;

/// The boundary between a rollout's legacy part and its modern part, cached per logical stream.
///
/// A resumed rollout starts as `response_item` records and continues with `event_msg` items. The
/// first canonical event marks where the modern part begins; everything before it is read in the
/// legacy shape, everything after in the canonical one. The key is the resolved regions, so a
/// grown segment or a different lineage is scanned again. The cache keeps a legacy-only rollout
/// from being scanned to its end on every page.
type FormatKey = Vec<(PathBuf, u64)>;
type FormatCache = HashMap<FormatKey, Option<u64>>;
static FORMAT_CACHE: OnceLock<Mutex<FormatCache>> = OnceLock::new();

/// What the database knows about a thread before its rollout is read.
pub(crate) struct ThreadInfo {
    pub path: PathBuf,
    /// The canonical codex home the rollout lives in. Every resolved lineage source must stay here.
    pub home: PathBuf,
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// The thread's row, its rollout, and the guards a rollout path has to pass.
///
/// `rollout_path` is a value from the database, so it is treated as one: the path is resolved and
/// has to stay inside the Codex home the database lives in, and it has to be a file. A row that
/// names something else is refused rather than opened.
pub(crate) fn info(db: &Path, session_id: &str) -> Result<ThreadInfo, String> {
    super::delete::validate_session_id(session_id)
        .map_err(|_| format!("invalid session id: {session_id}"))?;
    let conn = super::codex::open_read_only(db)?;
    let row = conn
        .query_row(
            "select rollout_path, cwd, model, reasoning_effort from threads where id = ?1",
            [session_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|error| format!("cannot read codex thread {session_id}: {error}"))?;
    let Some((rollout, cwd, model, effort)) = row else {
        return Err(format!("codex has no thread {session_id}"));
    };
    let rollout = rollout
        .map(|path| super::codex::strip_windows_prefix(&path))
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| format!("codex thread {session_id} has no rollout path"))?;
    let home = db.parent().ok_or_else(|| {
        format!(
            "the codex database {} has no parent directory",
            db.display()
        )
    })?;
    let home = std::fs::canonicalize(home)
        .map_err(|error| format!("cannot resolve the codex home {}: {error}", home.display()))?;
    let canonical = std::fs::canonicalize(&rollout)
        .map_err(|error| format!("cannot resolve codex rollout {rollout}: {error}"))?;
    if !canonical.starts_with(&home) {
        return Err(format!(
            "codex rollout {rollout} is outside the codex home {}",
            home.display()
        ));
    }
    if !canonical.is_file() {
        return Err(format!("codex rollout {rollout} is not a file"));
    }
    Ok(ThreadInfo {
        // Kept canonical (the long prefix on Windows) because every reader opens it; only `cwd`
        // is shown to the user, so only `cwd` is stripped.
        path: canonical,
        home,
        cwd: cwd
            .map(|cwd| super::codex::strip_windows_prefix(&cwd))
            .unwrap_or_default(),
        model: clean(model),
        effort: clean(effort),
    })
}

fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// One page of a thread's transcript, oldest first.
pub(crate) fn page(
    db: &Path,
    session_id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let info = info(db, session_id)?;
    let rollout = Rollout::load(&info.path, &info.home)?;
    page_at(&rollout, cursor, limit)
}

/// A cursor is `offset:fingerprint`, where the fingerprint binds it to the stable lineage identity.
///
/// The frontend treats the cursor as an opaque string, so a bare decimal is deliberately refused:
/// accepting one would let a cursor minted against another lineage (or another thread) resolve to a
/// different page here without saying so. A cursor minted before an ordinary append still matches,
/// because the current segment's volatile length is not part of the fingerprint.
fn format_cursor(offset: u64, rollout: &Rollout) -> String {
    format!("{offset}:{:016x}", rollout.fingerprint())
}

fn parse_cursor(text: &str, rollout: &Rollout) -> Result<u64, String> {
    let (offset, tag) = text
        .split_once(':')
        .ok_or_else(|| format!("invalid cursor: {text}"))?;
    let offset = offset
        .parse::<u64>()
        .map_err(|_| format!("invalid cursor: {text}"))?;
    let fingerprint =
        u64::from_str_radix(tag, 16).map_err(|_| format!("invalid cursor: {text}"))?;
    if fingerprint != rollout.fingerprint() {
        return Err(format!(
            "cursor {text} belongs to a different rollout history"
        ));
    }
    Ok(offset)
}

fn page_at(
    rollout: &Rollout,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let limit = limit.clamp(1, MAX_PAGE) as usize;
    let length = rollout.len();
    let end = match cursor {
        None => length,
        Some(text) => {
            let end = parse_cursor(text, rollout)?;
            if end > length {
                return Err(format!("cursor {end} is past the end of the rollout"));
            }
            if end > 0 && !rollout.is_line_boundary(end)? {
                return Err(format!("cursor {end} is not on a line boundary"));
            }
            end
        }
    };
    if end == 0 {
        return Ok(empty_page());
    }
    let boundary = format_boundary(rollout)?;
    let mut scan_end = end;
    let mut selected = Vec::new();
    let mut block_bytes = 0;
    let mut block_count = 0;
    let mut has_more = false;
    while scan_end > 0 && selected.len() < limit {
        let start = scan_end.saturating_sub(PAGE_WINDOW);
        let lines = rollout.read_window(start, scan_end)?;
        let next_end = lines.first().map(|(offset, _)| *offset).unwrap_or(start);
        if next_end >= scan_end {
            return Err("Codex history scan cursor did not advance".into());
        }
        let mut page_full = false;
        for (offset, raw) in lines.iter().rev() {
            let Ok(value) = serde_json::from_slice::<Value>(raw) else {
                continue;
            };
            let modern = boundary.is_some_and(|boundary| *offset >= boundary);
            let built = if modern {
                canonical_unit(&value).map(|blocks| BuiltUnit {
                    blocks,
                    call_id: None,
                })
            } else {
                legacy_unit(&value)
            };
            let Some(built) = built else { continue };
            let mut unit = Unit {
                offset: *offset,
                blocks: built.blocks,
                call_id: built.call_id,
            };
            if let Some(call) = &unit.call_id {
                // Resolve one call at a time, including fragments outside this window. Never
                // retain the outputs of all 200 possible calls before applying the page budget.
                let outputs = forward_outputs(
                    rollout,
                    (*offset + raw.len() as u64 + 1).min(length),
                    &HashSet::from([call.clone()]),
                );
                let mut outputs = match outputs {
                    Ok(outputs) => outputs,
                    Err(error) if error == ITEM_TOO_LARGE && !selected.is_empty() => {
                        has_more = true;
                        page_full = true;
                        break;
                    }
                    Err(error) => return Err(error),
                };
                if let Some(output) = outputs.remove(call) {
                    if let Some(tool) = unit.blocks.iter_mut().find_map(|block| block.tool.as_mut())
                    {
                        if !output.is_empty() {
                            tool.output = Some(output);
                        }
                        if tool.status == "pending" {
                            tool.status = "completed".to_string();
                        }
                    }
                }
            }
            let more_in_stream = *offset > 0;
            let cursor = more_in_stream.then(|| format_cursor(*offset, rollout));
            let envelope = page_envelope_bytes(more_in_stream, cursor.as_deref())?;
            let unit_bytes =
                serialized_bytes(&unit.blocks)? - 2 - unit.blocks.len().saturating_sub(1);
            let count = block_count + unit.blocks.len();
            if envelope + block_bytes + unit_bytes + count.saturating_sub(1) > MAX_PAGE_BYTES {
                if selected.is_empty() {
                    return Err(ITEM_TOO_LARGE.into());
                }
                has_more = true;
                page_full = true;
                break;
            }
            block_bytes += unit_bytes;
            block_count = count;
            selected.push(unit);
            has_more = more_in_stream;
            if selected.len() >= limit {
                break;
            }
        }
        if !page_full && selected.len() < limit && next_end == 0 {
            has_more = false;
        }
        if page_full || selected.len() >= limit || next_end == 0 {
            break;
        }
        scan_end = next_end;
    }
    if selected.is_empty() {
        return Ok(empty_page());
    }
    let next_cursor =
        has_more.then(|| format_cursor(selected.last().expect("selected unit").offset, rollout));
    Ok(page_for_units(selected, has_more, next_cursor))
}

fn page_for_units(
    units: Vec<Unit>,
    has_more: bool,
    next_cursor: Option<String>,
) -> ConversationPage {
    let mut blocks = Vec::new();
    for unit in units.into_iter().rev() {
        blocks.extend(unit.blocks);
    }
    ConversationPage {
        blocks,
        has_more,
        next_cursor,
        pi_settings: None,
    }
}

fn serialized_bytes(value: &impl serde::Serialize) -> Result<usize, String> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)
        .map_err(|error| format!("cannot measure Codex history page: {error}"))?;
    Ok(counter.0)
}

fn page_envelope_bytes(has_more: bool, cursor: Option<&str>) -> Result<usize, String> {
    serialized_bytes(&ConversationPage {
        blocks: Vec::new(),
        has_more,
        next_cursor: cursor.map(str::to_string),
        pi_settings: None,
    })
}

fn empty_page() -> ConversationPage {
    ConversationPage {
        blocks: Vec::new(),
        has_more: false,
        next_cursor: None,
        pi_settings: None,
    }
}

/// The byte offset where the modern part of a rollout begins, or `None` for a legacy-only file.
///
/// The first `item_completed` is the modern marker, and the boundary is moved back to the turn
/// start (`task_started` or `turn_context`) that introduced it. That keeps the response records of
/// the first modern turn on the modern side, so they are ignored as duplicates rather than drawn
/// beside their canonical items. The scan stops at that first item, so a modern file is read for a
/// few lines and a mixed file only for its legacy prefix.
fn format_boundary(rollout: &Rollout) -> Result<Option<u64>, String> {
    let key = rollout.regions_key();
    let cache = FORMAT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let cached = cache.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(boundary) = cached.get(&key) {
            return Ok(*boundary);
        }
    }
    let boundary = scan_format_boundary(rollout)?;
    let mut cached = cache.lock().unwrap_or_else(|poison| poison.into_inner());
    if cached.len() >= 256 {
        cached.clear();
    }
    cached.insert(key, boundary);
    Ok(boundary)
}

fn scan_format_boundary(rollout: &Rollout) -> Result<Option<u64>, String> {
    let mut turn_start: Option<(String, u64)> = None;
    let mut found: Option<Option<u64>> = None;
    rollout.for_each_line(|start, line| {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        let payload = value.get("payload").unwrap_or(&Value::Null);
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "turn_context" => {
                if let Some(turn) = payload.get("turn_id").and_then(Value::as_str) {
                    turn_start = Some((turn.to_string(), start));
                }
            }
            "event_msg" => match payload.get("type").and_then(Value::as_str).unwrap_or("") {
                "task_started" => {
                    if let Some(turn) = payload.get("turn_id").and_then(Value::as_str) {
                        turn_start = Some((turn.to_string(), start));
                    }
                }
                "item_completed" => {
                    let turn = payload.get("turn_id").and_then(Value::as_str).unwrap_or("");
                    found = Some(Some(match &turn_start {
                        Some((started_turn, started_at)) if started_turn == turn => *started_at,
                        _ => start,
                    }));
                    return false;
                }
                _ => {}
            },
            _ => {}
        }
        true
    })?;
    Ok(found.unwrap_or(None))
}

struct Unit {
    offset: u64,
    blocks: Vec<Block>,
    /// The call this unit is, when it is a legacy `function_call` whose output may be newer.
    call_id: Option<String>,
}

#[cfg(test)]
thread_local! {
    static UNIT_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
impl Clone for Unit {
    fn clone(&self) -> Self {
        UNIT_CLONES.with(|count| count.set(count.get() + 1));
        Self {
            offset: self.offset,
            blocks: self.blocks.clone(),
            call_id: self.call_id.clone(),
        }
    }
}

struct BuiltUnit {
    blocks: Vec<Block>,
    call_id: Option<String>,
}

fn canonical_unit(value: &Value) -> Option<Vec<Block>> {
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("item_completed") {
        return None;
    }
    let turn = payload.get("turn_id").and_then(Value::as_str)?;
    let item = payload.get("item")?;
    let item_id = item.get("id").and_then(Value::as_str)?;
    let at_ms = payload
        .get("completed_at_ms")
        .and_then(Value::as_i64)
        .or_else(|| payload.get("started_at_ms").and_then(Value::as_i64))
        .or_else(|| timestamp_ms(value))
        .unwrap_or(0);
    let blocks = item_blocks(turn, item_id, at_ms, item)
        .into_iter()
        .map(|mut block| {
            block.turn_id = Some(turn.to_string());
            block
        })
        .collect::<Vec<_>>();
    if blocks.is_empty() {
        None
    } else {
        Some(blocks)
    }
}

fn legacy_unit(value: &Value) -> Option<BuiltUnit> {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = value.get("payload")?;
    let turn = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|meta| meta.get("turn_id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let item_id = payload.get("id").and_then(Value::as_str)?;
    let at_ms = timestamp_ms(value).unwrap_or(0);
    match payload.get("type").and_then(Value::as_str)? {
        "function_call_output" => None,
        "function_call" => {
            let call = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
            let status = payload
                .get("status")
                .and_then(Value::as_str)
                .filter(|status| !status.is_empty())
                .unwrap_or("pending");
            Some(BuiltUnit {
                blocks: vec![Block {
                    id: block_id(turn, item_id, 0),
                    turn_id: (!turn.is_empty()).then(|| turn.to_string()),
                    role: "tool".to_string(),
                    kind: "tool".to_string(),
                    at_ms,
                    text: None,
                    tool: Some(ToolBlock {
                        name: payload
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string(),
                        status: status.to_string(),
                        input: payload
                            .get("arguments")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        output: None,
                        child_session_id: None,
                    }),
                    raw: None,
                }],
                call_id: (!call.is_empty()).then(|| call.to_string()),
            })
        }
        "message" => {
            let role = payload.get("role").and_then(Value::as_str)?;
            if role != "user" && role != "assistant" {
                return None;
            }
            let blocks = content_blocks(turn, item_id, at_ms, role, payload.get("content"));
            if blocks.is_empty() {
                None
            } else {
                Some(BuiltUnit {
                    blocks,
                    call_id: None,
                })
            }
        }
        "reasoning" => {
            let blocks = reasoning_blocks(turn, item_id, at_ms, payload);
            if blocks.is_empty() {
                None
            } else {
                Some(BuiltUnit {
                    blocks,
                    call_id: None,
                })
            }
        }
        _ => None,
    }
}

/// The outputs of `missing` calls, read forward from `from`.
///
/// A legacy rollout can interleave parallel calls: call A, call B, output A, output B. A page whose
/// boundary falls between call A and output A would otherwise show A with no result. This reads
/// every fragment in file order, and never turns an output into a block of its own.
fn forward_outputs(
    rollout: &Rollout,
    from: u64,
    missing: &HashSet<String>,
) -> Result<HashMap<String, String>, String> {
    let mut found = HashMap::new();
    if missing.is_empty() {
        return Ok(found);
    }
    let mut bytes = 0usize;
    let mut too_large = false;
    rollout.for_each_line_from(from, |_, line| {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return true;
        };
        let Some((call, output)) = function_output(&value) else {
            return true;
        };
        if missing.contains(call) {
            let separator =
                !output.is_empty() && found.get(call).is_some_and(|s: &String| !s.is_empty());
            let added = output.len() + usize::from(separator);
            if added > MAX_PAGE_BYTES - bytes {
                too_large = true;
                return false;
            }
            bytes += added;
            let entry = found.entry(call.to_string()).or_insert_with(String::new);
            if separator {
                entry.push('\n');
            }
            entry.push_str(output);
        }
        true
    })?;
    if too_large {
        Err(ITEM_TOO_LARGE.into())
    } else {
        Ok(found)
    }
}

fn function_output(value: &Value) -> Option<(&str, &str)> {
    if value.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = value.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("function_call_output") {
        return None;
    }
    Some((
        payload.get("call_id").and_then(Value::as_str)?,
        payload.get("output").and_then(Value::as_str).unwrap_or(""),
    ))
}

fn item_blocks(turn: &str, item_id: &str, at_ms: i64, item: &Value) -> Vec<Block> {
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "UserMessage" => content_blocks(turn, item_id, at_ms, "user", item.get("content")),
        "AgentMessage" => content_blocks(turn, item_id, at_ms, "assistant", item.get("content")),
        "Reasoning" => reasoning_blocks(turn, item_id, at_ms, item),
        "CommandExecution" => command_blocks(turn, item_id, at_ms, item),
        "PatchApply" | "FileChange" | "ApplyPatch" => file_blocks(turn, item_id, at_ms, item),
        // Compaction and anything this build does not know are the harness, not the conversation.
        _ => Vec::new(),
    }
}

fn block_id(turn: &str, item: &str, index: usize) -> String {
    format!("codex:{turn}:{item}:{index}")
}

fn content_blocks(
    turn: &str,
    item_id: &str,
    at_ms: i64,
    role: &str,
    content: Option<&Value>,
) -> Vec<Block> {
    let mut blocks = Vec::new();
    match content {
        Some(Value::String(text)) => {
            if emitted_text(role, text) {
                blocks.push(text_block(
                    block_id(turn, item_id, 0),
                    turn,
                    role,
                    at_ms,
                    text,
                ));
            }
        }
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                let id = block_id(turn, item_id, index);
                match item.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" | "Text" | "input_text" | "output_text" => {
                        if let Some(text) = item.get("text").and_then(Value::as_str) {
                            if emitted_text(role, text) {
                                blocks.push(text_block(id, turn, role, at_ms, text));
                            }
                        }
                    }
                    kind if kind.contains("image") => {
                        blocks.push(image_block(id, turn, role, at_ms, item));
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    blocks
}

/// Whether a text item is the conversation rather than the harness talking to itself.
///
/// Codex wraps the workspace and an interruption in user records (`<environment_context>`,
/// `<turn_aborted>`) and wraps a pasted picture in `<image ...>`/`</image>`. The real words and the
/// picture beside them are the conversation; the wrappers are not.
fn is_harness_text(text: &str) -> bool {
    let text = text.trim_start();
    [
        "<environment_context",
        "<turn_aborted",
        "<user_instructions",
        "<image ",
        "<image>",
        "</image",
    ]
    .iter()
    .any(|prefix| text.starts_with(prefix))
}

/// Whether a text item is drawn. A user's empty or harness text is not; an assistant's empty text
/// is not either, but its whitespace is left alone.
fn emitted_text(role: &str, text: &str) -> bool {
    if role == "user" {
        !text.trim().is_empty() && !is_harness_text(text)
    } else {
        !text.is_empty()
    }
}

fn user_content_is_real(content: &Value) -> bool {
    match content {
        Value::String(text) => emitted_text("user", text),
        Value::Array(items) => items.iter().any(|item| {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if kind.contains("image") {
                return true;
            }
            matches!(kind, "text" | "Text" | "input_text" | "output_text")
                && item
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| emitted_text("user", text))
        }),
        _ => false,
    }
}

/// Whether this content index is a user text block the page actually emitted.
fn emitted_user_text(content: &Value, index: usize) -> bool {
    match content {
        Value::String(text) => index == 0 && emitted_text("user", text),
        Value::Array(items) => items.get(index).is_some_and(|item| {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            matches!(kind, "text" | "Text" | "input_text" | "output_text")
                && item
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| emitted_text("user", text))
        }),
        _ => false,
    }
}

fn text_block(id: String, turn: &str, role: &str, at_ms: i64, text: &str) -> Block {
    Block {
        id,
        turn_id: Some(turn.to_string()),
        role: role.to_string(),
        kind: "text".to_string(),
        at_ms,
        text: Some(text.to_string()),
        tool: None,
        raw: None,
    }
}

fn image_block(id: String, turn: &str, role: &str, at_ms: i64, item: &Value) -> Block {
    Block {
        id,
        turn_id: Some(turn.to_string()),
        role: role.to_string(),
        kind: "file".to_string(),
        at_ms,
        text: Some(image_label(item)),
        tool: None,
        raw: None,
    }
}

fn image_label(item: &Value) -> String {
    if let Some(path) = item.get("path").and_then(Value::as_str) {
        let mime = image_mime(Path::new(path));
        if mime != "image" {
            return format!("image ({mime})");
        }
    }
    if let Some(url) = item.get("image_url").and_then(Value::as_str) {
        if let Some(mime) = data_url_mime(url) {
            return format!("image ({mime})");
        }
    }
    "image".to_string()
}

fn reasoning_blocks(turn: &str, item_id: &str, at_ms: i64, item: &Value) -> Vec<Block> {
    let mut blocks = Vec::new();
    // The canonical item carries `summary_text`; the response record carries `summary` entries.
    let summary_text: Vec<&str> = item
        .get("summary_text")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !summary_text.is_empty() {
        for (index, text) in summary_text.into_iter().enumerate() {
            if !text.is_empty() {
                blocks.push(reasoning_block(
                    block_id(turn, item_id, index),
                    turn,
                    at_ms,
                    text,
                ));
            }
        }
        return blocks;
    }
    if let Some(items) = item.get("summary").and_then(Value::as_array) {
        for (index, summary) in items.iter().enumerate() {
            if let Some(text) = summary
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                blocks.push(reasoning_block(
                    block_id(turn, item_id, index),
                    turn,
                    at_ms,
                    text,
                ));
            }
        }
    }
    blocks
}

fn reasoning_block(id: String, turn: &str, at_ms: i64, text: &str) -> Block {
    Block {
        id,
        turn_id: Some(turn.to_string()),
        role: "assistant".to_string(),
        kind: "reasoning".to_string(),
        at_ms,
        text: Some(text.to_string()),
        tool: None,
        raw: None,
    }
}

fn command_blocks(turn: &str, item_id: &str, at_ms: i64, item: &Value) -> Vec<Block> {
    let command = match item.get("command") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    let has_command = !command.is_empty();
    let output = item
        .get("aggregated_output")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string);
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut blocks = vec![Block {
        id: block_id(turn, item_id, 0),
        turn_id: None,
        role: "tool".to_string(),
        kind: "tool".to_string(),
        at_ms,
        text: None,
        tool: Some(ToolBlock {
            name: "shell".to_string(),
            status,
            input: has_command.then_some(command),
            output,
            child_session_id: None,
        }),
        raw: None,
    }];
    // A parsed command that wrote a file is the file change beside the call.
    if let Some(commands) = item.get("parsed_cmd").and_then(Value::as_array) {
        for (index, command) in commands.iter().enumerate() {
            let kind = command.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(
                kind,
                "write" | "edit" | "create" | "delete" | "patch" | "apply_patch"
            ) {
                continue;
            }
            let Some(path) = command
                .get("path")
                .and_then(Value::as_str)
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            blocks.push(file_block(
                block_id(turn, item_id, index + 1),
                turn,
                at_ms,
                path,
            ));
        }
    }
    blocks
}

fn file_blocks(turn: &str, item_id: &str, at_ms: i64, item: &Value) -> Vec<Block> {
    let mut paths: Vec<String> = Vec::new();
    for key in ["path", "file", "filename"] {
        if let Some(path) = item
            .get(key)
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
        {
            paths.push(path.to_string());
        }
    }
    for key in ["files", "paths", "changes"] {
        if let Some(entries) = item.get(key).and_then(Value::as_array) {
            for entry in entries {
                if let Some(path) = entry.as_str() {
                    if !path.is_empty() {
                        paths.push(path.to_string());
                    }
                } else if let Some(path) = entry.get("path").and_then(Value::as_str) {
                    if !path.is_empty() {
                        paths.push(path.to_string());
                    }
                }
            }
        }
    }
    paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| file_block(block_id(turn, item_id, index), turn, at_ms, &path))
        .collect()
}

fn file_block(id: String, turn: &str, at_ms: i64, path: &str) -> Block {
    Block {
        id,
        turn_id: Some(turn.to_string()),
        role: "tool".to_string(),
        kind: "file".to_string(),
        at_ms,
        text: Some(path.to_string()),
        tool: None,
        raw: None,
    }
}

fn timestamp_ms(value: &Value) -> Option<i64> {
    value
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(iso_ms)
}

/// One entry per turn, oldest first, from what codex recorded as it ran.
///
/// A turn's wall clock is the recorded duration. Its writing window is the sum of the model
/// items' own `started_at_ms`/`completed_at_ms` windows - reasoning and the answer - and never the
/// command windows: a shell that ran for minutes is not the model writing. A rollout that records
/// no such window leaves `active_ms` empty rather than dividing by the turn's clock.
pub(crate) fn turns(db: &Path, session_id: &str) -> Result<Vec<TurnStat>, String> {
    let info = info(db, session_id)?;
    let rollout = Rollout::load(&info.path, &info.home)?;
    turns_at(&rollout)
}

#[derive(Default)]
struct TurnAcc {
    started_ms: Option<i64>,
    completed_ms: Option<i64>,
    duration_ms: Option<i64>,
    last_item_ms: Option<i64>,
    last_assistant_ms: Option<i64>,
    last_rendered_ms: Option<i64>,
    first_user_ms: Option<i64>,
    active_ms: i64,
    has_active: bool,
    tokens: u64,
    seen: HashSet<String>,
    model: Option<String>,
}

fn turns_at(rollout: &Rollout) -> Result<Vec<TurnStat>, String> {
    let boundary = format_boundary(rollout)?;
    let mut turns: HashMap<String, TurnAcc> = HashMap::new();
    rollout.for_each_line(|offset, raw| {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            return true;
        };
        let modern = boundary.is_some_and(|boundary| offset >= boundary);
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "turn_context" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                let Some(turn) = payload.get("turn_id").and_then(Value::as_str) else {
                    return true;
                };
                let acc = turns.entry(turn.to_string()).or_default();
                if let Some(model) = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                {
                    acc.model = Some(model.to_string());
                }
            }
            "event_msg" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                let Some(kind) = payload.get("type").and_then(Value::as_str) else {
                    return true;
                };
                let Some(turn) = payload.get("turn_id").and_then(Value::as_str) else {
                    return true;
                };
                let acc = turns.entry(turn.to_string()).or_default();
                match kind {
                    "task_started" => {
                        acc.started_ms = payload
                            .get("started_at")
                            .and_then(Value::as_i64)
                            .map(|seconds| seconds * 1000);
                    }
                    "task_complete" | "turn_aborted" => {
                        let started = payload
                            .get("started_at")
                            .and_then(Value::as_i64)
                            .map(|seconds| seconds * 1000);
                        acc.started_ms = started.or(acc.started_ms);
                        acc.completed_ms = payload
                            .get("completed_at")
                            .and_then(Value::as_i64)
                            .map(|seconds| seconds * 1000);
                        acc.duration_ms = payload.get("duration_ms").and_then(Value::as_i64);
                        if let Some(completed) = acc.completed_ms {
                            bump(&mut acc.last_item_ms, completed);
                        }
                    }
                    "item_completed" => {
                        if modern {
                            if let Some(at) = canonical_unit(&value)
                                .and_then(|blocks| blocks.last().map(|block| block.at_ms))
                                .filter(|at| *at > 0)
                            {
                                acc.last_rendered_ms = Some(at);
                            }
                        }
                        let item = payload.get("item").unwrap_or(&Value::Null);
                        let item_kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                        let started = payload.get("started_at_ms").and_then(Value::as_i64);
                        let completed = payload.get("completed_at_ms").and_then(Value::as_i64);
                        if let Some(completed) = completed {
                            bump(&mut acc.last_item_ms, completed);
                        }
                        if matches!(item_kind, "Reasoning" | "AgentMessage") {
                            if let (Some(started), Some(completed)) = (started, completed) {
                                let window = completed - started;
                                if window > 0 {
                                    acc.active_ms += window;
                                    acc.has_active = true;
                                }
                            }
                        }
                        if item_kind == "AgentMessage" {
                            if let Some(completed) = completed {
                                bump(&mut acc.last_assistant_ms, completed);
                            }
                        }
                    }
                    _ => {}
                }
            }
            "token_usage_record" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                let Some(turn) = payload.get("turn_id").and_then(Value::as_str) else {
                    return true;
                };
                let acc = turns.entry(turn.to_string()).or_default();
                let repeated = payload
                    .get("response_id")
                    .and_then(Value::as_str)
                    .is_some_and(|response| !acc.seen.insert(response.to_string()));
                if repeated {
                    return true;
                }
                if let Some(tokens) = super::usage::codex_usage_of_record(payload) {
                    acc.tokens += tokens.output + tokens.reasoning;
                }
                if acc.model.is_none() {
                    acc.model = payload
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|model| !model.is_empty())
                        .map(str::to_string);
                }
            }
            "response_item" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                let Some(kind) = payload.get("type").and_then(Value::as_str) else {
                    return true;
                };
                let Some(turn) = payload
                    .get("internal_chat_message_metadata_passthrough")
                    .and_then(|meta| meta.get("turn_id"))
                    .and_then(Value::as_str)
                else {
                    return true;
                };
                let acc = turns.entry(turn.to_string()).or_default();
                let at = timestamp_ms(&value);
                if !modern {
                    if let Some(at) = legacy_unit(&value)
                        .and_then(|unit| unit.blocks.last().map(|block| block.at_ms))
                        .filter(|at| *at > 0)
                    {
                        acc.last_rendered_ms = Some(at);
                    }
                }
                match kind {
                    "message" => match payload.get("role").and_then(Value::as_str) {
                        Some("user") => {
                            if let Some(at) = at {
                                if acc.first_user_ms.is_none()
                                    && user_content_is_real(
                                        payload.get("content").unwrap_or(&Value::Null),
                                    )
                                {
                                    acc.first_user_ms = Some(at);
                                }
                            }
                        }
                        Some("assistant") => {
                            if let Some(at) = at {
                                bump(&mut acc.last_assistant_ms, at);
                                bump(&mut acc.last_item_ms, at);
                            }
                        }
                        _ => {}
                    },
                    "reasoning" => {
                        if let Some(at) = at {
                            bump(&mut acc.last_item_ms, at);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        true
    })?;

    // Keep the turn id beside the stat so equal stamps have a deterministic order: the map's order
    // is not stable, and sub-second turns make ties more likely.
    let mut stats: Vec<(i64, String, TurnStat)> = turns
        .into_iter()
        .filter_map(|(turn, acc)| {
            // Pair at the endpoint the transcript actually draws, not a later legacy copy or task
            // bookkeeping record. The native duration and writing windows remain independent.
            let at_ms = acc.last_rendered_ms.or_else(|| {
                [acc.completed_ms, acc.last_assistant_ms, acc.last_item_ms]
                    .into_iter()
                    .flatten()
                    .max()
                    .or(acc.started_ms)
            })?;
            if at_ms == 0 {
                return None;
            }
            let ms = acc
                .duration_ms
                .or_else(|| match (acc.completed_ms, acc.started_ms) {
                    (Some(completed), Some(started)) => Some((completed - started).max(0)),
                    _ => None,
                })
                .or_else(|| match (acc.last_item_ms, acc.started_ms) {
                    (Some(last), Some(started)) => Some((last - started).max(0)),
                    _ => None,
                })
                .or_else(|| match (acc.last_assistant_ms, acc.first_user_ms) {
                    (Some(last), Some(first)) => Some((last - first).max(0)),
                    _ => None,
                })
                .unwrap_or(0);
            Some((
                at_ms,
                turn.clone(),
                TurnStat {
                    at_ms,
                    ms,
                    active_ms: acc.has_active.then_some(acc.active_ms).filter(|ms| *ms > 0),
                    tokens: acc.tokens,
                    model: acc.model,
                    turn_id: Some(turn.clone()),
                },
            ))
        })
        .collect();
    stats.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(stats.into_iter().map(|(_, _, stat)| stat).collect())
}

fn bump(slot: &mut Option<i64>, value: i64) {
    let current = *slot;
    *slot = Some(current.map_or(value, |current| current.max(value)));
}

/// How much of the model's context the thread is using, from the last `token_count` event.
///
/// The ring shows what the next call carries: the last call's total, which is its input plus the
/// reply that is now part of the conversation. `input_tokens` already contains the cached part, so
/// nothing cached is added. The window is the model's own context window.
pub(crate) fn usage(
    db: &Path,
    session_id: &str,
) -> Result<Option<super::chat_service::ContextUsage>, String> {
    let info = info(db, session_id)?;
    let rollout = Rollout::load(&info.path, &info.home)?;
    let Some((used, window)) = last_context(&rollout)? else {
        return Ok(None);
    };
    // One fact, one source: the ring names the model the same retained history records. The state
    // database is only a fallback for a rollout that never wrote a model.
    let model = last_model(&rollout)?.or(info.model);
    Ok(Some(super::chat_service::ContextUsage {
        used,
        window,
        model,
    }))
}

/// The newest model the logical history itself records.
///
/// `turn_context` and `token_usage_record` both carry it and both are written as a turn runs, so a
/// reverse window scan finds one cheaply. Reading it from the same stream as the transcript keeps the
/// ring and the turn stat from naming different models after a revert.
fn last_model(rollout: &Rollout) -> Result<Option<String>, String> {
    let mut model = None;
    rollout.for_each_line(|_, raw| {
        if let Ok(value) = serde_json::from_slice::<Value>(raw) {
            if let Some(found) = model_of(&value) {
                model = Some(found);
            }
        }
        true
    })?;
    Ok(model)
}

fn model_of(value: &Value) -> Option<String> {
    let payload = value.get("payload")?;
    let kind = value.get("type").and_then(Value::as_str)?;
    if !matches!(kind, "turn_context" | "token_usage_record") {
        return None;
    }
    payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
}

fn last_context(rollout: &Rollout) -> Result<Option<(u64, Option<u64>)>, String> {
    let mut latest = None;
    rollout.for_each_line(|_, raw| {
        if let Ok(value) = serde_json::from_slice::<Value>(raw) {
            if is_token_count(&value) {
                latest = Some(context_usage_of_last(&value));
            }
        }
        true
    })?;
    Ok(latest.flatten())
}

fn is_token_count(value: &Value) -> bool {
    value.get("type").and_then(Value::as_str) == Some("event_msg")
        && value.pointer("/payload/type").and_then(Value::as_str) == Some("token_count")
}

fn context_usage_of_last(value: &Value) -> Option<(u64, Option<u64>)> {
    let info = value.pointer("/payload/info")?;
    // Only the last call's usage is the current context. The cumulative total is the thread's whole
    // life, not what the next call has to carry.
    let usage = info.get("last_token_usage")?;
    // The last call's total is what the next call has to carry: its input plus its reply, which is
    // already part of the conversation. Cached input is a subset of input, so it is never added. A
    // rollout written before `total_tokens` existed is the one case where input alone is the figure.
    let used = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .or_else(|| usage.get("input_tokens").and_then(Value::as_u64))?;
    let window = info.get("model_context_window").and_then(Value::as_u64);
    Some((used, window))
}

/// The user messages of one turn, in the shape each part of the rollout wrote them.
#[derive(Default)]
struct TurnUsers {
    /// Whether the turn has any canonical `item_completed` at all. A turn that does is read in the
    /// canonical shape, even if a particular page only saw its response records.
    has_canonical: bool,
    canonical: Vec<UserRecord>,
    legacy: Vec<UserRecord>,
}

struct UserRecord {
    id: String,
    content: Value,
    /// Whether this record carries real words or a picture, rather than only harness XML.
    real: bool,
}

/// Every user record of `turn`, from both shapes, in file order.
///
/// The canonical item ids and the response message ids are not the same value, so the two shapes
/// are correlated by their real-user ordinal and, for pictures, by the image ordinal inside the
/// message. That is what lets a canonical `local_image` whose temp file is gone fall back to the
/// inline `input_image` of the same user message instead of a neighbour's picture.
fn turn_users(rollout: &Rollout, turn: &str) -> Result<TurnUsers, String> {
    let mut users = TurnUsers::default();
    rollout.for_each_line(|_, raw| {
        let Ok(value) = serde_json::from_slice::<Value>(raw) else {
            return true;
        };
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "event_msg" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                if payload.get("type").and_then(Value::as_str) != Some("item_completed") {
                    return true;
                }
                if payload.get("turn_id").and_then(Value::as_str) != Some(turn) {
                    return true;
                }
                users.has_canonical = true;
                let item = payload.get("item").unwrap_or(&Value::Null);
                if item.get("type").and_then(Value::as_str) != Some("UserMessage") {
                    return true;
                }
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    return true;
                };
                let content = item.get("content").cloned().unwrap_or(Value::Null);
                let real = user_content_is_real(&content);
                users.canonical.push(UserRecord {
                    id: id.to_string(),
                    content,
                    real,
                });
            }
            "response_item" => {
                let payload = value.get("payload").unwrap_or(&Value::Null);
                if payload.get("type").and_then(Value::as_str) != Some("message") {
                    return true;
                }
                if payload.get("role").and_then(Value::as_str) != Some("user") {
                    return true;
                }
                let line_turn = payload
                    .get("internal_chat_message_metadata_passthrough")
                    .and_then(|meta| meta.get("turn_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if line_turn != turn {
                    return true;
                }
                let Some(id) = payload.get("id").and_then(Value::as_str) else {
                    return true;
                };
                let content = payload.get("content").cloned().unwrap_or(Value::Null);
                let real = user_content_is_real(&content);
                users.legacy.push(UserRecord {
                    id: id.to_string(),
                    content,
                    real,
                });
            }
            _ => {}
        }
        true
    })?;
    Ok(users)
}

/// One picture the reader clicked, as the exact data URL a pane can draw.
///
/// A page never carries the bytes: a pasted image can be megabytes, and a page holds dozens of
/// blocks. This reads the one record the block id names and returns its payload. A canonical
/// `local_image` can name a temp file that has already been removed; the same user message's
/// inline `input_image` record is the fallback, correlated by real-user ordinal and image ordinal
/// so a neighbour's picture is never returned.
pub(crate) fn image(db: &Path, session_id: &str, block_id: &str) -> Result<String, String> {
    let info = info(db, session_id)?;
    let rollout = Rollout::load(&info.path, &info.home)?;
    let parsed =
        parse_block_id(block_id).ok_or_else(|| format!("cannot parse block id {block_id}"))?;
    let users = turn_users(&rollout, parsed.turn)?;

    if users.has_canonical {
        let Some(record) = users
            .canonical
            .iter()
            .find(|record| record.id == parsed.item)
        else {
            return Err(format!("no canonical user message for block {block_id}"));
        };
        let Some(item) = content_item(&record.content, parsed.index) else {
            return Err(format!("block {block_id} is not an image"));
        };
        if !is_image_item(item) {
            return Err(format!("block {block_id} is not an image"));
        }
        return match image_url(item) {
            Ok(url) => Ok(url),
            Err(error) => inline_image_for_ordinal(&users, record, parsed.index).ok_or(error),
        };
    }

    let Some(record) = users.legacy.iter().find(|record| record.id == parsed.item) else {
        return Err(format!("no user message for block {block_id}"));
    };
    let Some(item) = content_item(&record.content, parsed.index) else {
        return Err(format!("block {block_id} is not an image"));
    };
    if !is_image_item(item) {
        return Err(format!("block {block_id} is not an image"));
    }
    image_url(item)
}

struct BlockRef<'a> {
    turn: &'a str,
    item: &'a str,
    index: usize,
}

fn parse_block_id(block_id: &str) -> Option<BlockRef<'_>> {
    let rest = block_id.strip_prefix("codex:")?;
    let mut parts = rest.splitn(3, ':');
    let turn = parts.next()?;
    let item = parts.next()?;
    let index = parts.next()?.parse::<usize>().ok()?;
    Some(BlockRef { turn, item, index })
}

fn content_item(content: &Value, index: usize) -> Option<&Value> {
    match content {
        Value::Array(items) => items.get(index),
        Value::String(_) if index == 0 => Some(content),
        _ => None,
    }
}

fn is_image_item(item: &Value) -> bool {
    item.get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.contains("image"))
}

fn image_ordinal(content: &Value, index: usize) -> Option<usize> {
    let items = content.as_array()?;
    if !is_image_item(items.get(index)?) {
        return None;
    }
    Some(
        items
            .iter()
            .take(index)
            .filter(|item| is_image_item(item))
            .count(),
    )
}

fn nth_image(content: &Value, ordinal: usize) -> Option<&Value> {
    content
        .as_array()?
        .iter()
        .filter(|item| is_image_item(item))
        .nth(ordinal)
}

/// The inline picture of the user message that corresponds to `canonical`.
///
/// The two shapes are correlated by the message's ordinal among the turn's real user messages,
/// then by the picture's ordinal inside that message. If either ordinal is missing, there is no
/// fallback: an unrelated picture is worse than no picture.
fn inline_image_for_ordinal(
    users: &TurnUsers,
    canonical: &UserRecord,
    index: usize,
) -> Option<String> {
    if !canonical.real {
        return None;
    }
    let ordinal = users
        .canonical
        .iter()
        .filter(|record| record.real)
        .position(|record| record.id == canonical.id)?;
    let legacy = users
        .legacy
        .iter()
        .filter(|record| record.real)
        .nth(ordinal)?;
    let image_ordinal = image_ordinal(&canonical.content, index)?;
    let item = nth_image(&legacy.content, image_ordinal)?;
    image_url(item).ok()
}

fn image_url(content: &Value) -> Result<String, String> {
    if let Some(path) = content.get("path").and_then(Value::as_str) {
        let path = validate_image_path(path)?;
        return data_url_from_file(&path);
    }
    if let Some(url) = content.get("image_url").and_then(Value::as_str) {
        return inline_image_url(url);
    }
    Err("this block is not an image".to_string())
}

/// A recorded local picture path is data from the rollout, so it is held to what a legitimate
/// clipboard image is: an absolute local path, never a network share, a device or a relative path.
fn validate_image_path(raw: &str) -> Result<PathBuf, String> {
    let stripped = super::codex::strip_windows_prefix(raw);
    if stripped.starts_with("\\\\") || stripped.starts_with("//") {
        return Err("the recorded image path is a network path".to_string());
    }
    if stripped.starts_with("\\\\.\\")
        || stripped.starts_with("\\\\?\\")
        || stripped.starts_with("UNC\\")
        || stripped.starts_with("UNC/")
    {
        return Err("the recorded image path is a network path".to_string());
    }
    let path = Path::new(&stripped);
    if path.is_relative() {
        return Err("the recorded image path is relative".to_string());
    }
    Ok(path.to_path_buf())
}

fn data_url_from_file(path: &Path) -> Result<String, String> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| format!("cannot read image {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!(
            "the recorded image {} is not a file",
            path.display()
        ));
    }
    if metadata.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "the recorded image {} is too large",
            path.display()
        ));
    }
    let mime = image_mime(path);
    if mime == "image" {
        return Err(format!(
            "{} is not a picture this build can read",
            path.display()
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|error| format!("cannot read image {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(format!(
            "the recorded image {} is too large",
            path.display()
        ));
    }
    Ok(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

/// An inline picture is already a data URL, so it is bounded and its MIME is checked rather than
/// trusted. The payload must be non-empty and must declare an `image/` type.
fn inline_image_url(url: &str) -> Result<String, String> {
    if !url.starts_with("data:") {
        return Err("the recorded image is not an inline data URL".to_string());
    }
    if url.len() > MAX_INLINE_IMAGE_URL_BYTES {
        return Err("the recorded inline image is too large".to_string());
    }
    if data_url_mime(url).is_none() {
        return Err("the recorded inline image has no image MIME type".to_string());
    }
    let payload = url
        .split_once(',')
        .map(|(_, payload)| payload)
        .unwrap_or("");
    if payload.trim().is_empty() {
        return Err("the recorded inline image is empty".to_string());
    }
    Ok(url.to_string())
}

fn image_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| extension.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("svg") => "image/svg+xml",
        _ => "image",
    }
}

fn data_url_mime(url: &str) -> Option<&str> {
    let header = url.strip_prefix("data:")?.split_once(',')?.0;
    let mime = header.split(';').next()?;
    mime.starts_with("image/").then_some(mime)
}

struct WantedBlock {
    item: String,
    index: usize,
    block: String,
}

/// The turn a recalled user block belongs to, validated against the rollout itself.
///
/// A recalled block is persisted by the pane, and its id carries the turn it was written in. That
/// claim is checked here: the item has to still be a user message of that turn in this rollout, and
/// the content index has to be a user text block the page actually emitted. A fabricated index, an
/// empty or unknown item, a harness wrapper or an image-only index is an error, not a guessed turn.
pub(crate) fn turn_boundary(
    db: &Path,
    session_id: &str,
    block_ids: &[String],
) -> Result<String, String> {
    let info = info(db, session_id)?;
    if block_ids.is_empty() {
        return Err("no block ids were given".to_string());
    }
    let mut turn: Option<String> = None;
    let mut wanted: Vec<WantedBlock> = Vec::new();
    for block in block_ids {
        let parsed =
            parse_block_id(block).ok_or_else(|| format!("cannot parse block id {block}"))?;
        if parsed.turn.is_empty() {
            return Err(format!("block id {block} has no turn id"));
        }
        match &turn {
            Some(seen) if seen != parsed.turn => {
                return Err("the block ids belong to more than one turn".to_string());
            }
            Some(_) => {}
            None => turn = Some(parsed.turn.to_string()),
        }
        wanted.push(WantedBlock {
            item: parsed.item.to_string(),
            index: parsed.index,
            block: block.clone(),
        });
    }
    let turn = turn.ok_or_else(|| "no turn id was recorded".to_string())?;
    let rollout = Rollout::load(&info.path, &info.home)?;
    let users = turn_users(&rollout, &turn)?;
    for wanted in &wanted {
        let record = if users.has_canonical {
            users
                .canonical
                .iter()
                .find(|record| record.id == wanted.item)
        } else {
            users.legacy.iter().find(|record| record.id == wanted.item)
        };
        let Some(record) = record else {
            return Err(format!(
                "cannot resolve block {} to a user message in turn {turn}",
                wanted.block
            ));
        };
        if !emitted_user_text(&record.content, wanted.index) {
            return Err(format!(
                "block {} is not an emitted user text block in turn {turn}",
                wanted.block
            ));
        }
    }
    Ok(turn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};
    use serde_json::{json, Value};

    fn home() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    fn state_db(home: &Path) -> PathBuf {
        let path = home.join("state_5.sqlite");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                rollout_path TEXT,
                cwd TEXT,
                model TEXT,
                reasoning_effort TEXT
            );",
        )
        .expect("schema");
        path
    }

    fn insert_thread(
        db: &Path,
        id: &str,
        rollout: &Path,
        cwd: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        let conn = Connection::open(db).expect("open");
        conn.execute(
            "INSERT INTO threads (id, rollout_path, cwd, model, reasoning_effort)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, rollout.to_string_lossy(), cwd, model, effort],
        )
        .expect("insert");
    }

    fn rollout_path(home: &Path, name: &str) -> PathBuf {
        home.join("sessions/2026/12/12")
            .join(format!("rollout-{name}.jsonl"))
    }

    fn write_rollout(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        let mut body = String::new();
        for line in lines {
            body.push_str(&line.to_string());
            body.push('\n');
        }
        std::fs::write(path, body).expect("write");
    }

    fn thread_in(home: &Path, lines: &[Value]) -> (PathBuf, PathBuf) {
        let db = state_db(home);
        let rollout = rollout_path(home, "fixture");
        write_rollout(&rollout, lines);
        insert_thread(
            &db,
            "thread-a",
            &rollout,
            r"\\?\F:\proj",
            Some("gpt-5"),
            Some("high"),
        );
        (db, rollout)
    }

    fn thread_with(lines: &[Value]) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let home = home();
        let (db, rollout) = thread_in(home.path(), lines);
        (home, db, rollout)
    }

    fn modern_lines() -> Vec<Value> {
        vec![
            json!({"timestamp":"2026-12-12T03:49:56.827Z","type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"timestamp":"2026-12-12T03:49:56.827Z","type":"turn_context","payload":{"turn_id":"t1","model":"gpt-5","effort":"high"}}),
            json!({"timestamp":"2026-12-12T03:49:56.827Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000,"model_context_window":100000}}),
            json!({"timestamp":"2026-12-12T03:49:56.827Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"hello"}]},"started_at_ms":1000000,"completed_at_ms":1000000}}),
            // The same message in the legacy shape. A page must not draw it twice.
            json!({"timestamp":"2026-12-12T03:49:56.827Z","type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"hello"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"timestamp":"2026-12-12T03:49:56.927Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"Reasoning","id":"r1","summary_text":["thinking"]},"started_at_ms":1000100,"completed_at_ms":1000200}}),
            json!({"timestamp":"2026-12-12T03:49:57.027Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"a1","content":[{"type":"Text","text":"hi"}]},"started_at_ms":1000300,"completed_at_ms":1000400}}),
            json!({"timestamp":"2026-12-12T03:49:57.127Z","type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"CommandExecution","id":"c1","command":["cmd","/C","echo hi"],"status":"completed","aggregated_output":"hi\n","exit_code":0},"started_at_ms":1000500,"completed_at_ms":1001000}}),
            json!({"timestamp":"2026-12-12T03:49:57.227Z","type":"token_usage_record","payload":{"turn_id":"t1","response_id":"resp1","model":"gpt-5","usage":{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}}}),
            json!({"timestamp":"2026-12-12T03:49:57.327Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":800,"cache_write_input_tokens":0,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":800,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100},"last_usage_includes_reasoning":false,"model_context_window":100000}}}),
            json!({"timestamp":"2026-12-12T03:49:57.427Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","started_at":1000,"completed_at":1010,"duration_ms":10000,"time_to_first_token_ms":500}}),
        ]
    }

    fn legacy_lines() -> Vec<Value> {
        vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-4"}}),
            json!({"type":"response_item","payload":{"type":"message","id":"d1","role":"developer","content":[{"type":"input_text","text":"developer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"run"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call","id":"f1","name":"exec_command","arguments":"{\"cmd\":\"ls\"}","call_id":"call1","status":"completed","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","id":"o1","call_id":"call1","output":"file.txt","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"a1","role":"assistant","content":[{"type":"output_text","text":"done"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ]
    }

    #[test]
    fn info_reads_the_thread_and_strips_only_the_cwd() {
        let (_home, db, rollout) = thread_with(&[json!({"type":"session_meta","payload":{}})]);
        let info = info(&db, "thread-a").expect("info");
        // The cwd is shown to the user, so the long-path prefix is stripped.
        assert_eq!(info.cwd, r"F:\proj");
        assert_eq!(info.model.as_deref(), Some("gpt-5"));
        assert_eq!(info.effort.as_deref(), Some("high"));
        // The rollout is opened for I/O, so it stays canonical (the long prefix on Windows).
        assert_eq!(
            info.path,
            std::fs::canonicalize(&rollout).expect("canonical")
        );
    }

    #[test]
    fn info_refuses_a_rollout_outside_the_codex_home() {
        let home = home();
        let db = state_db(home.path());
        let outside = tempfile::tempdir().expect("outside");
        let rollout = outside.path().join("rollout-x.jsonl");
        std::fs::write(&rollout, "{}\n").expect("write");
        insert_thread(&db, "thread-a", &rollout, r"C:\x", None, None);
        assert!(info(&db, "thread-a").is_err());
    }

    #[test]
    fn info_refuses_a_rollout_that_is_not_there() {
        let home = home();
        let db = state_db(home.path());
        let missing = home.path().join("sessions/missing.jsonl");
        insert_thread(&db, "thread-a", &missing, r"C:\x", None, None);
        assert!(info(&db, "thread-a").is_err());
    }

    #[test]
    fn an_invalid_session_id_is_refused() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        assert!(info(&db, "../x").is_err());
        assert!(page(&db, "../x", None, 10).is_err());
        assert!(turns(&db, "../x").is_err());
        assert!(usage(&db, "../x").is_err());
        assert!(image(&db, "../x", "codex:t1:u1:0").is_err());
        assert!(turn_boundary(&db, "../x", &["codex:t1:u1:0".to_string()]).is_err());
    }

    #[test]
    fn a_missing_thread_is_an_error() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        assert!(page(&db, "nope", None, 10).is_err());
    }

    #[test]
    fn a_modern_rollout_pages_the_canonical_items_once() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        let page = page(&db, "thread-a", None, 50).expect("page");
        assert!(page.pi_settings.is_none());
        let texts: Vec<_> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(texts, ["hello", "thinking", "hi"]);
        assert_eq!(
            page.blocks
                .iter()
                .filter(|b| b.role == "user" && b.kind == "text")
                .count(),
            1,
            "the response_item copy is not a second message",
        );
        let tool = page.blocks.iter().find(|b| b.kind == "tool").expect("tool");
        let tool = tool.tool.as_ref().expect("tool body");
        assert_eq!(tool.name, "shell");
        assert_eq!(tool.input.as_deref(), Some("cmd /C echo hi"));
        assert_eq!(tool.output.as_deref(), Some("hi\n"));
        assert_eq!(tool.status, "completed");
        assert_eq!(page.blocks[0].id, "codex:t1:u1:0");
        assert!(page
            .blocks
            .iter()
            .all(|block| block.turn_id.as_deref() == Some("t1")));
        assert_eq!(
            serde_json::to_value(&page.blocks[0]).expect("serialized block")["turnId"],
            "t1"
        );
    }

    #[test]
    fn a_legacy_rollout_folds_tool_results_into_the_call() {
        let (_home, db, _rollout) = thread_with(&legacy_lines());
        let page = page(&db, "thread-a", None, 50).expect("page");
        let tool = page.blocks.iter().find(|b| b.kind == "tool").expect("tool");
        let tool = tool.tool.as_ref().expect("tool body");
        assert_eq!(tool.name, "exec_command");
        assert_eq!(tool.input.as_deref(), Some(r#"{"cmd":"ls"}"#));
        assert_eq!(tool.output.as_deref(), Some("file.txt"));
        assert_eq!(tool.status, "completed");
        assert!(
            page.blocks
                .iter()
                .all(|b| b.text.as_deref() != Some("file.txt")),
            "the result is not a text block of its own",
        );
        assert!(
            page.blocks
                .iter()
                .all(|b| b.text.as_deref() != Some("developer")),
            "developer material is not the conversation",
        );
    }

    #[test]
    fn a_page_carries_image_metadata_and_the_bytes_are_read_only_on_request() {
        let home = home();
        let db = state_db(home.path());
        let rollout = rollout_path(home.path(), "image");
        let image_path = home.path().join("clip.png");
        let bytes = b"\x89PNG\r\n\x1a\nfixture";
        std::fs::write(&image_path, bytes).expect("image");
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"look"},{"type":"local_image","path":image_path.to_string_lossy().to_string()}]},"started_at_ms":1000,"completed_at_ms":1000}}),
        ];
        write_rollout(&rollout, &lines);
        insert_thread(&db, "thread-a", &rollout, r"C:\x", None, None);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        assert_eq!(file.text.as_deref(), Some("image (image/png)"));
        assert!(file.raw.is_none(), "a page never carries the bytes");
        let url = image(&db, "thread-a", &file.id).expect("image data");
        let expected = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes),
        );
        assert_eq!(url, expected);
    }

    #[test]
    fn a_legacy_inline_image_is_returned_exactly_as_recorded() {
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,YWJj","detail":"high"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let page = page(&db, "thread-a", None, 50).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        assert_eq!(
            image(&db, "thread-a", &file.id).expect("image"),
            "data:image/png;base64,YWJj",
        );
    }

    #[test]
    fn followup_many_legacy_calls_page_under_one_total_response_budget() {
        let mut lines = vec![json!({"type":"session_meta","payload":{}})];
        for index in 0..6 {
            lines.push(json!({"type":"response_item","payload":{
                "type":"function_call","id":format!("f{index}"),
                "call_id":format!("call{index}"),"name":"shell","arguments":"{}",
            }}));
        }
        for index in 0..6 {
            for fragment in ["first", "second"] {
                lines.push(json!({"type":"response_item","payload":{
                    "type":"function_call_output","id":format!("o{index}-{fragment}"),
                    "call_id":format!("call{index}"),"output":format!("{fragment}{}", "x".repeat(500_000)),
                }}));
            }
        }
        let (_home, db, _) = thread_with(&lines);
        let mut cursor = None;
        let mut expected = 6;
        loop {
            let result = page(&db, "thread-a", cursor.as_deref(), 200).unwrap();
            assert!(serde_json::to_vec(&result).unwrap().len() <= MAX_PAGE_BYTES);
            for block in result.blocks.iter().rev() {
                expected -= 1;
                assert_eq!(block.id, format!("codex::f{expected}:0"));
                let output = block.tool.as_ref().unwrap().output.as_deref().unwrap();
                assert_eq!(output.len(), 1_000_012);
                assert!(output.starts_with("first"));
                assert_eq!(&output[500_005..500_012], "\nsecond");
            }
            if !result.has_more {
                break;
            }
            assert_ne!(cursor, result.next_cursor);
            cursor = result.next_cursor;
        }
        assert_eq!(expected, 0);
    }

    #[test]
    fn followup_forward_output_budget_is_shared_across_calls() {
        let mut lines = vec![json!({"type":"session_meta","payload":{}})];
        let mut calls = HashSet::new();
        for index in 0..4 {
            let call = format!("call{index}");
            calls.insert(call.clone());
            lines.push(json!({"type":"response_item","payload":{
                "type":"function_call_output","id":format!("o{index}"),
                "call_id":call,"output":"x".repeat(1_100_000),
            }}));
        }
        let (home, _, path) = thread_with(&lines);
        let rollout = Rollout::load(&path, &std::fs::canonicalize(home.path()).unwrap()).unwrap();
        assert!(
            forward_outputs(&rollout, 0, &calls).is_err(),
            "the budget is not per call"
        );
    }

    #[test]
    fn followup_exact_page_budget_includes_multiblock_escaping_and_cursor() {
        let (_home, db, _) = thread_with(&modern_lines());
        let current = page(&db, "thread-a", None, 200).unwrap();
        for has_more in [true, false] {
            let cursor = has_more.then(|| "18446744073709551615:0123456789abcdef".to_string());
            let mut blocks = current.blocks.clone();
            blocks[0].text = Some("\"\\\n\r\t\u{0000}中文".repeat(20));
            let measured = page_envelope_bytes(has_more, cursor.as_deref()).unwrap()
                + blocks
                    .iter()
                    .map(|block| serialized_bytes(block).unwrap())
                    .sum::<usize>()
                + blocks.len()
                - 1;
            let actual = ConversationPage {
                blocks,
                has_more,
                next_cursor: cursor,
                pi_settings: None,
            };
            assert_eq!(measured, serde_json::to_vec(&actual).unwrap().len());
        }

        let mut lines = vec![json!({"type":"session_meta","payload":{}})];
        for index in 0..2 {
            lines.push(json!({"type":"event_msg","payload":{
                "type":"item_completed","turn_id":"t1","item":{
                    "type":"AgentMessage","id":format!("a{index}"),"content":[
                        {"type":"Text","text":"\u{0000}".repeat(200_000)},
                        {"type":"Text","text":"\"\\".repeat(300_000)},
                    ],
                },
            }}));
        }
        let (_home, db, _) = thread_with(&lines);
        let first = page(&db, "thread-a", None, 200).unwrap();
        assert_eq!(first.blocks.len(), 2, "never split the multi-block item");
        assert!(serde_json::to_vec(&first).unwrap().len() <= MAX_PAGE_BYTES);
        assert!(first
            .blocks
            .iter()
            .all(|block| block.id.starts_with("codex:t1:a1:")));
        let second = page(&db, "thread-a", first.next_cursor.as_deref(), 200).unwrap();
        assert_eq!(second.blocks.len(), 2);
        assert!(second
            .blocks
            .iter()
            .all(|block| block.id.starts_with("codex:t1:a0:")));
    }

    #[test]
    fn followup_forward_outputs_refuses_aggregate_before_copying() {
        let chunk = "x".repeat(1_100_000);
        let mut lines = vec![json!({"type":"session_meta","payload":{}})];
        for index in 0..4 {
            lines.push(json!({"type":"response_item","payload":{
                "type":"function_call_output","id":format!("o{index}"),
                "call_id":"call1","output":chunk,
            }}));
        }
        let (home, _, path) = thread_with(&lines);
        let rollout = Rollout::load(&path, &std::fs::canonicalize(home.path()).unwrap()).unwrap();
        let result = forward_outputs(&rollout, 0, &HashSet::from(["call1".to_string()]));
        assert!(
            result.is_err(),
            "all output fragments must share a hard byte budget"
        );
        let error = result.err().unwrap();
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn followup_page_selection_moves_units_instead_of_cloning_the_prefix() {
        let (_home, db, _) = thread_with(&modern_lines());
        UNIT_CLONES.with(|count| count.set(0));
        let result = page(&db, "thread-a", None, 200).unwrap();
        assert_eq!(result.blocks.len(), 4);
        UNIT_CLONES.with(|count| assert_eq!(count.get(), 0, "page selection must not clone units"));
    }

    #[test]
    fn followup_cross_window_outputs_are_complete_in_file_order() {
        let mut lines = legacy_lines();
        lines.truncate(5);
        lines.push(json!({"type":"response_item","payload":{
            "type":"function_call_output","id":"o0","call_id":"call1","output":"first",
        }}));
        lines.push(json!({"type":"telemetry","payload":{"padding":"x".repeat(300_000)}}));
        lines.push(json!({"type":"response_item","payload":{
            "type":"function_call_output","id":"o1","call_id":"call1","output":"second",
        }}));
        lines.push(json!({"type":"response_item","payload":{
            "type":"function_call_output","id":"o2","call_id":"call1","output":"third",
        }}));
        let (_home, db, _) = thread_with(&lines);
        let result = page(&db, "thread-a", None, 1).expect("complete call");
        assert_eq!(result.blocks.len(), 1);
        assert_eq!(
            result.blocks[0].tool.as_ref().unwrap().output.as_deref(),
            Some("first\nsecond\nthird")
        );
    }

    #[test]
    fn followup_oversized_older_call_does_not_poison_a_pageable_newer_call() {
        let mut lines = legacy_lines();
        lines.truncate(4);
        for (id, size) in [("old", 5 * 1024 * 1024), ("new", 1_000_000)] {
            lines.push(json!({"type":"response_item","payload":{
                "type":"function_call","id":id,"call_id":id,"name":"shell","arguments":"{}",
            }}));
            lines.push(json!({"type":"telemetry","payload":{"padding":"x".repeat(300_000)}}));
            lines.push(json!({"type":"response_item","payload":{
                "type":"function_call_output","id":format!("o-{id}"),"call_id":id,
                "output":"x".repeat(size),
            }}));
        }
        let (_home, db, _) = thread_with(&lines);
        let result = page(&db, "thread-a", None, 200).expect("newer item still fits");
        assert_eq!(result.blocks.len(), 1);
        assert_eq!(result.blocks[0].id, "codex::new:0");
        assert!(result.has_more);
        let error = page(&db, "thread-a", result.next_cursor.as_deref(), 200)
            .expect_err("the older item itself must be refused");
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn paging_large_tool_outputs_caps_the_response_without_splitting_or_losing_items() {
        let mut lines = vec![json!({"type":"session_meta","payload":{"session_id":"thread-a"}})];
        let output = "x\n".repeat(100_000);
        for index in 0..16 {
            lines.push(json!({"type":"event_msg", "payload": {
                "type":"item_completed", "turn_id":"t1", "completed_at_ms": 1000 + index,
                "item": {"type":"CommandExecution", "id":format!("c{index}"),
                    "command":["echo"], "status":"completed", "aggregated_output":output},
            }}));
        }
        let (_home, db, _) = thread_with(&lines);
        let mut cursor = None;
        let mut expected = 16;
        loop {
            let page = page(&db, "thread-a", cursor.as_deref(), 60).expect("page");
            let bytes = serde_json::to_vec(&page).unwrap().len();
            assert!(
                bytes <= 4 * 1024 * 1024,
                "page transferred {bytes} bytes including JSON escapes"
            );
            for block in page.blocks.iter().rev() {
                expected -= 1;
                assert_eq!(block.id, format!("codex:t1:c{expected}:0"));
                assert_eq!(
                    block.tool.as_ref().unwrap().output.as_ref().unwrap().len(),
                    200_000
                );
            }
            if !page.has_more {
                break;
            }
            assert!(page.next_cursor.is_some() && cursor != page.next_cursor);
            cursor = page.next_cursor;
        }
        assert_eq!(expected, 0);
    }

    #[test]
    fn paging_refuses_a_single_item_over_the_response_cap() {
        let output = "x".repeat(5 * 1024 * 1024);
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"event_msg", "payload": {
                "type": "item_completed", "turn_id": "t1", "completed_at_ms": 1000,
                "item": {"type": "CommandExecution", "id":"too-large",
                    "command":["echo"], "status":"completed", "aggregated_output":output},
            }}),
        ];
        let (_home, db, _) = thread_with(&lines);
        let error = page(&db, "thread-a", None, 1).expect_err("the item must be refused");
        assert!(error.contains("too large"), "{error}");
    }

    #[test]
    fn paging_sparse_history_keeps_cursor_progress_and_item_identity() {
        let mut lines = vec![json!({
            "type":"session_meta",
            "payload":{"session_id":"thread-a"}
        })];
        for index in 0..20_000 {
            lines.push(json!({"type":"telemetry", "payload":{"sequence":index}}));
        }
        for index in 0..3 {
            lines.push(json!({"type":"event_msg", "payload": {
                "type": "item_completed", "turn_id": "t1", "completed_at_ms": 1000 + index,
                "item": {"type": "AgentMessage", "id":format!("a{index}"),
                    "content":[{"type":"Text", "text":format!("item-{index}")}]},
            }}));
        }
        let (_home, db, _) = thread_with(&lines);
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let current = page(&db, "thread-a", cursor.as_deref(), 1).expect("page");
            seen.extend(current.blocks.iter().map(|block| block.id.clone()));
            if !current.has_more {
                break;
            }
            let next = current.next_cursor.expect("cursor for older items");
            assert_ne!(cursor.as_deref(), Some(next.as_str()));
            cursor = Some(next);
        }
        seen.reverse();
        assert_eq!(seen, ["codex:t1:a0:0", "codex:t1:a1:0", "codex:t1:a2:0"]);
    }

    #[test]
    fn paging_a_near_limit_image_line_with_tail_records_keeps_complete_items() {
        let image_url = format!("data:image/png;base64,{}", "A".repeat(16_750_000));
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1",
            "item":{"type":"UserMessage","id":"images","content":[
                {"type":"input_image","image_url":image_url},
                {"type":"input_image","image_url":image_url},
            ]}}}),
            json!({"type":"telemetry","payload":{"padding":"x".repeat(200_000)}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1",
                "item":{"type":"AgentMessage","id":"new","content":[{"type":"Text","text":"newest"}]}}}),
        ];
        assert!(serde_json::to_vec(&lines[1]).unwrap().len() < 32 * 1024 * 1024);
        let (_home, db, _) = thread_with(&lines);
        let newest =
            page(&db, "thread-a", None, 1).expect("newer message after a legal large line");
        assert_eq!(newest.blocks.len(), 1);
        assert_eq!(newest.blocks[0].id, "codex:t1:new:0");
        assert!(newest.has_more);
        let older =
            page(&db, "thread-a", newest.next_cursor.as_deref(), 1).expect("whole image item");
        assert_eq!(older.blocks.len(), 2);
        assert!(older
            .blocks
            .iter()
            .all(|block| block.kind == "file" && block.id.starts_with("codex:t1:images:")));
        assert!(serde_json::to_vec(&older).unwrap().len() < MAX_PAGE_BYTES);
        assert!(
            image(&db, "thread-a", &older.blocks[0].id).is_ok(),
            "image bytes remain available on demand"
        );
    }

    #[test]
    fn rollout_reader_refuses_an_unbounded_line() {
        let home = home();
        let rollout = rollout_path(home.path(), "unbounded-line");
        std::fs::create_dir_all(rollout.parent().expect("parent")).expect("dir");
        let line = format!(
            "{}",
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}})
        );
        let oversized = json!({
            "type":"telemetry",
            "payload":{"data":"x".repeat(33 * 1024 * 1024)}
        });
        std::fs::write(&rollout, format!("{line}\n{oversized}\n")).expect("write");
        let loaded = Rollout::load(&rollout, &std::fs::canonicalize(home.path()).expect("home"))
            .expect("rollout");
        let error = loaded
            .for_each_line(|_, _| true)
            .expect_err("the line reader must have a hard bound");
        assert!(error.contains("line"), "{error}");
    }

    #[test]
    fn paging_a_long_rollout_loses_nothing_and_repeats_nothing() {
        let mut lines = vec![json!({"type":"session_meta","payload":{"session_id":"thread-a"}})];
        for index in 0..10 {
            lines.push(json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":format!("a{index}"),"content":[{"type":"Text","text":format!("{index}:{}", "x".repeat(5000))}]},"started_at_ms":1000 + index,"completed_at_ms":1001 + index}}));
        }
        let (_home, db, _rollout) = thread_with(&lines);

        let mut cursor: Option<String> = None;
        let mut pages = Vec::new();
        loop {
            let page = page(&db, "thread-a", cursor.as_deref(), 3).expect("page");
            let texts: Vec<String> = page.blocks.iter().filter_map(|b| b.text.clone()).collect();
            pages.push(texts);
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            assert!(cursor.is_some(), "has_more without a cursor");
        }
        pages.reverse();
        let all: Vec<String> = pages.into_iter().flatten().collect();
        assert_eq!(all.len(), 10, "{all:?}");
        for (index, text) in all.iter().enumerate() {
            assert!(
                text.starts_with(&format!("{index}:")),
                "out of order: {text:?}"
            );
            assert_eq!(text.len(), format!("{index}:").len() + 5000);
        }
    }

    #[test]
    fn an_invalid_cursor_is_refused() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        assert!(page(&db, "thread-a", Some("not-a-number"), 10).is_err());
        // A bare decimal is an old positional cursor: refused, never silently reinterpreted.
        assert!(page(&db, "thread-a", Some("1"), 10).is_err());
        assert!(page(&db, "thread-a", Some("999999999"), 10).is_err());
        assert!(page(&db, "thread-a", Some("1:zzzz"), 10).is_err());

        let first = page(&db, "thread-a", None, 1).expect("page");
        let cursor = first.next_cursor.expect("older page cursor");
        assert!(page(&db, "thread-a", Some(&cursor), 10).is_ok());
        let (offset, tag) = cursor.split_once(':').expect("offset:tag");
        let wrong = format!(
            "{offset}:{:016x}",
            u64::from_str_radix(tag, 16).expect("fingerprint") ^ 1,
        );
        let error = page(&db, "thread-a", Some(&wrong), 10).unwrap_err();
        assert!(error.contains("different rollout history"), "{error}");
    }

    #[test]
    fn the_page_limit_is_clamped() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        let one = page(&db, "thread-a", None, 0).expect("page");
        assert_eq!(one.blocks.len(), 1);
        assert_eq!(one.blocks[0].kind, "tool");
        let many = page(&db, "thread-a", None, 500).expect("page");
        assert_eq!(many.blocks.len(), 4);
    }

    #[test]
    fn a_turn_reports_its_own_windows_and_never_counts_a_slow_tool_as_writing() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 1, "{turns:?}");
        let turn = &turns[0];
        assert_eq!(turn.ms, 10_000);
        // Reasoning 100 ms + AgentMessage 100 ms; the 500 ms command is tool time, not writing.
        assert_eq!(turn.active_ms, Some(200));
        assert_eq!(turn.tokens, 150);
        assert_eq!(turn.model.as_deref(), Some("gpt-5"));
        assert_eq!(turn.turn_id.as_deref(), Some("t1"));
        assert_eq!(
            serde_json::to_value(turn).expect("serialized turn")["turnId"],
            "t1"
        );
        assert_eq!(
            turn.at_ms, 1_001_000,
            "the final rendered command anchors this turn's stat"
        );
    }

    #[test]
    fn an_aborted_turn_is_still_a_turn() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1","started_at":1000,"completed_at":1005,"duration_ms":5000}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].ms, 5000);
        assert_eq!(turns[0].active_ms, None);
    }

    #[test]
    fn a_legacy_turn_uses_its_messages_when_no_task_events_were_recorded() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"timestamp":"2026-12-12T03:49:56.000Z","type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"run"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"timestamp":"2026-12-12T03:49:58.000Z","type":"response_item","payload":{"type":"message","id":"a1","role":"assistant","content":[{"type":"output_text","text":"done"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].ms, 2000);
        assert_eq!(turns[0].active_ms, None);
    }

    #[test]
    fn a_repeated_usage_record_is_counted_once() {
        let mut lines = modern_lines();
        lines.push(json!({"type":"token_usage_record","payload":{"turn_id":"t1","response_id":"resp1","model":"gpt-5","usage":{"input_tokens":1000,"output_tokens":100,"reasoning_output_tokens":50,"total_tokens":1100}}}));
        let (_home, db, _rollout) = thread_with(&lines);
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns[0].tokens, 150);
    }

    #[test]
    fn context_usage_reads_the_last_total_without_adding_cached_input() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        assert_eq!(
            usage.used, 1100,
            "the last total is what the next call carries; cached input is a subset, not an addition",
        );
        assert_eq!(usage.window, Some(100_000));
        assert_eq!(usage.model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn a_rollout_without_a_token_count_has_no_context_reading() {
        let (_home, db, _rollout) = thread_with(&[json!({"type":"session_meta","payload":{}})]);
        assert!(usage(&db, "thread-a").expect("usage").is_none());
    }

    #[test]
    fn a_recalled_user_block_resolves_to_its_turn() {
        let (_home, db, _rollout) = thread_with(&modern_lines());
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t1:u1:0".to_string()]).expect("turn"),
            "t1",
        );
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:a1:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:missing:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &[]).is_err());
    }

    #[test]
    fn a_legacy_user_block_resolves_to_its_turn() {
        let (_home, db, _rollout) = thread_with(&legacy_lines());
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t1:u1:0".to_string()]).expect("turn"),
            "t1",
        );
    }

    #[test]
    fn the_shared_prefix_helper_is_used_for_paths() {
        assert_eq!(
            super::super::codex::strip_windows_prefix(r"\\?\F:\proj"),
            r"F:\proj",
        );
        assert_eq!(
            super::super::codex::strip_windows_prefix(r"\\.\pipe\x"),
            r"pipe\x",
        );
    }

    #[test]
    fn a_legacy_message_that_mentions_the_canonical_event_is_still_legacy() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"item_completed"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"a1","role":"assistant","content":[{"type":"output_text","text":"done"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<_> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(texts, ["item_completed", "done"]);
    }

    #[test]
    fn a_canonical_local_image_falls_back_to_the_same_turns_inline_image() {
        let home = home();
        let missing_one = home.path().join("missing-one.png");
        let missing_two = home.path().join("missing-two.png");
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"local_image","path":missing_one.to_string_lossy().to_string()},{"type":"text","text":"one"}]},"started_at_ms":1000,"completed_at_ms":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u2","content":[{"type":"local_image","path":missing_two.to_string_lossy().to_string()},{"type":"text","text":"two"}]},"started_at_ms":1001,"completed_at_ms":1001}}),
            json!({"type":"response_item","payload":{"type":"message","id":"r1","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AAA","detail":"high"},{"type":"input_text","text":"one"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"r2","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,BBB","detail":"high"},{"type":"input_text","text":"two"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            // A different turn's image must never be the fallback.
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t2","item":{"type":"UserMessage","id":"u3","content":[{"type":"local_image","path":missing_one.to_string_lossy().to_string()},{"type":"text","text":"three"}]},"started_at_ms":2000,"completed_at_ms":2000}}),
            json!({"type":"response_item","payload":{"type":"message","id":"r3","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,CCC","detail":"high"},{"type":"input_text","text":"three"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t2"}}}),
        ];
        let (db, _rollout) = thread_in(home.path(), &lines);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let files: Vec<_> = page.blocks.iter().filter(|b| b.kind == "file").collect();
        assert_eq!(files.len(), 3, "{:?}", page.blocks);
        assert_eq!(
            image(&db, "thread-a", &files[0].id).expect("u1 image"),
            "data:image/png;base64,AAA",
        );
        assert_eq!(
            image(&db, "thread-a", &files[1].id).expect("u2 image"),
            "data:image/png;base64,BBB",
        );
        assert_eq!(
            image(&db, "thread-a", &files[2].id).expect("u3 image"),
            "data:image/png;base64,CCC",
        );
        // A text block is not an image and must not borrow a neighbour's picture.
        assert!(image(&db, "thread-a", "codex:t1:u1:1").is_err());
    }

    #[test]
    fn legacy_paging_keeps_a_call_and_its_late_output_together() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u0","role":"user","content":[{"type":"input_text","text":"start"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call","id":"f-a","name":"exec_command","arguments":"{\"cmd\":\"a\"}","call_id":"call-a","status":"completed","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call","id":"f-b","name":"exec_command","arguments":"{\"cmd\":\"b\"}","call_id":"call-b","status":"completed","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"a-between","role":"assistant","content":[{"type":"output_text","text":"between"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","id":"o-a","call_id":"call-a","output":"output-a","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","id":"o-b","call_id":"call-b","output":"output-b","internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"a-done","role":"assistant","content":[{"type":"output_text","text":"done"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);

        let mut cursor: Option<String> = None;
        let mut pages = Vec::new();
        loop {
            let page = page(&db, "thread-a", cursor.as_deref(), 1).expect("page");
            pages.push(page.clone());
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
        }

        let mut outputs = HashMap::new();
        for page in &pages {
            for block in &page.blocks {
                if let Some(tool) = &block.tool {
                    if tool.name == "exec_command" {
                        outputs.insert(block.id.clone(), tool.output.clone());
                    }
                }
            }
        }
        assert_eq!(outputs.len(), 2, "each call appears once: {outputs:?}");
        assert!(
            outputs
                .values()
                .any(|output| output.as_deref() == Some("output-a")),
            "{outputs:?}",
        );
        assert!(
            outputs
                .values()
                .any(|output| output.as_deref() == Some("output-b")),
            "{outputs:?}",
        );
    }

    #[test]
    fn a_resumed_rollout_reads_old_turns_legacy_and_new_turns_canonical() {
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            // Old turn: no canonical items at all.
            json!({"type":"response_item","payload":{"type":"message","id":"old-u","role":"user","content":[{"type":"input_text","text":"old question"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-old"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"old-a","role":"assistant","content":[{"type":"output_text","text":"old answer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-old"}}}),
            // New turn: canonical items plus the response records that duplicate them.
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t-new","started_at":2000}}),
            json!({"type":"turn_context","payload":{"turn_id":"t-new","model":"gpt-5"}}),
            json!({"type":"response_item","payload":{"type":"message","id":"new-u-resp","role":"user","content":[{"type":"input_text","text":"new question"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-new"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-new","item":{"type":"UserMessage","id":"new-u","content":[{"type":"text","text":"new question"}]},"started_at_ms":2000,"completed_at_ms":2000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-new","item":{"type":"AgentMessage","id":"new-a","content":[{"type":"Text","text":"new answer"}]},"started_at_ms":2001,"completed_at_ms":2002}}),
            json!({"type":"response_item","payload":{"type":"message","id":"new-a-resp","role":"assistant","content":[{"type":"output_text","text":"new answer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-new"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<_> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(
            texts,
            ["old question", "old answer", "new question", "new answer"],
        );
        assert_eq!(
            texts.iter().filter(|text| **text == "new question").count(),
            1,
        );
        assert_eq!(
            texts.iter().filter(|text| **text == "new answer").count(),
            1
        );

        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t-old:old-u:0".to_string()]).expect("old"),
            "t-old",
        );
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t-new:new-u:0".to_string()]).expect("new"),
            "t-new",
        );
    }

    #[test]
    fn harness_user_xml_is_not_a_message() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            // Legacy harness wrapper before the real user message.
            json!({"type":"response_item","payload":{"type":"message","id":"env","role":"user","content":[{"type":"input_text","text":"<environment_context>\n  <cwd>C:\\x</cwd>\n</environment_context>"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"real question"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"response_item","payload":{"type":"message","id":"a1","role":"assistant","content":[{"type":"output_text","text":"answer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            // A modern canonical harness message is not drawn either.
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t2","started_at":2000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t2","item":{"type":"UserMessage","id":"abort","content":[{"type":"text","text":"<turn_aborted>\nThe user interrupted the previous turn.\n</turn_aborted>"}]},"started_at_ms":2000,"completed_at_ms":2000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t2","item":{"type":"UserMessage","id":"u2","content":[{"type":"text","text":"second question"}]},"started_at_ms":2001,"completed_at_ms":2001}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<_> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(texts, ["real question", "answer", "second question"]);
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:env:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t2:abort:0".to_string()]).is_err());
    }

    #[test]
    fn the_last_token_count_is_the_only_context_reading() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000},"model_context_window":100000}}}),
            // The newest event has only the cumulative total: it is not the current context.
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":9999},"model_context_window":100000}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        assert!(usage(&db, "thread-a").expect("usage").is_none());
    }

    #[test]
    fn the_last_token_count_wins_over_an_earlier_one() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000},"model_context_window":100000}}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":2000},"model_context_window":100000}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        // No `total_tokens` at all: the legacy shape, where input is the only figure recorded.
        assert_eq!(usage.used, 2000);
    }

    #[test]
    fn the_last_total_is_read_instead_of_input_or_the_cumulative_total() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":800,"total_tokens":1100},"total_token_usage":{"input_tokens":9999,"cached_input_tokens":800,"total_tokens":10999},"model_context_window":100000}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        assert_eq!(
            usage.used, 1100,
            "the last total with no cached addition and no cumulative total",
        );
    }

    #[test]
    fn an_image_path_is_guarded_before_it_is_read() {
        let home = home();
        let dir = home.path().join("dir.png");
        std::fs::create_dir_all(&dir).expect("dir");
        let huge = home.path().join("huge.png");
        let file = std::fs::File::create(&huge).expect("huge");
        file.set_len(17 * 1024 * 1024).expect("length");
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"unc","content":[{"type":"local_image","path":r"\\server\share\x.png"}]},"started_at_ms":1000,"completed_at_ms":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"rel","content":[{"type":"local_image","path":"clip.png"}]},"started_at_ms":1001,"completed_at_ms":1001}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"dir","content":[{"type":"local_image","path":dir.to_string_lossy().to_string()}]},"started_at_ms":1002,"completed_at_ms":1002}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"huge","content":[{"type":"local_image","path":huge.to_string_lossy().to_string()}]},"started_at_ms":1003,"completed_at_ms":1003}}),
        ];
        let (db, _rollout) = thread_in(home.path(), &lines);
        let page = page(&db, "thread-a", None, 50).expect("page");
        let files: Vec<_> = page.blocks.iter().filter(|b| b.kind == "file").collect();
        assert_eq!(files.len(), 4, "{:?}", page.blocks);
        let network = image(&db, "thread-a", &files[0].id).unwrap_err();
        assert!(network.contains("network"), "{network}");
        let relative = image(&db, "thread-a", &files[1].id).unwrap_err();
        assert!(relative.contains("relative"), "{relative}");
        let not_file = image(&db, "thread-a", &files[2].id).unwrap_err();
        assert!(not_file.contains("not a file"), "{not_file}");
        let too_large = image(&db, "thread-a", &files[3].id).unwrap_err();
        assert!(too_large.contains("large"), "{too_large}");
    }

    #[test]
    fn an_inline_image_must_be_an_image_data_url() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_image","image_url":"data:text/plain;base64,YWJj"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let page = page(&db, "thread-a", None, 50).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        let error = image(&db, "thread-a", &file.id).unwrap_err();
        assert!(error.contains("MIME") || error.contains("image"), "{error}");
    }

    #[test]
    fn an_inline_image_payload_is_bounded() {
        let huge = format!("data:image/png;base64,{}", "A".repeat(24 * 1024 * 1024));
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_image","image_url":huge}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let page = page(&db, "thread-a", None, 50).expect("page");
        let file = page
            .blocks
            .iter()
            .find(|b| b.kind == "file")
            .expect("file block");
        let result = image(&db, "thread-a", &file.id);
        assert!(result.is_err(), "a huge inline payload must be refused");
        let error = result.unwrap_err();
        assert!(error.contains("large"), "{error}");
    }

    #[test]
    fn turn_boundary_resolves_only_emitted_user_text() {
        let lines = vec![
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"local_image","path":r"C:\x\one.png"},{"type":"text","text":"one"}]},"started_at_ms":1000,"completed_at_ms":1000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"empty","content":[{"type":"text","text":""}]},"started_at_ms":1001,"completed_at_ms":1001}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"unknown","content":[{"type":"weird","text":"x"}]},"started_at_ms":1002,"completed_at_ms":1002}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"harness","content":[{"type":"text","text":"<environment_context>\n</environment_context>"}]},"started_at_ms":1003,"completed_at_ms":1003}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"a1","content":[{"type":"Text","text":"answer"}]},"started_at_ms":1004,"completed_at_ms":1005}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t1:u1:1".to_string()]).expect("text"),
            "t1",
        );
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:u1:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:u1:99".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:empty:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:unknown:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:harness:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &["codex:t1:a1:0".to_string()]).is_err());
        assert!(turn_boundary(&db, "thread-a", &[]).is_err());
    }

    /// Gives every line the global `ordinal` a paginated rollout carries.
    fn numbered(lines: Vec<Value>) -> Vec<Value> {
        lines
            .into_iter()
            .enumerate()
            .map(|(ordinal, mut line)| {
                if let Value::Object(map) = &mut line {
                    map.insert("ordinal".to_string(), json!(ordinal));
                }
                line
            })
            .collect()
    }

    /// The byte offset where the line carrying `ordinal` starts, read from the written file.
    fn byte_offset_of_ordinal(path: &Path, ordinal: u64) -> u64 {
        let raw = std::fs::read(path).expect("rollout bytes");
        let mut start = 0usize;
        for (index, byte) in raw.iter().enumerate() {
            if *byte == b'\n' {
                let value: Value = serde_json::from_slice(&raw[start..index]).expect("line json");
                if value.get("ordinal").and_then(Value::as_u64) == Some(ordinal) {
                    return start as u64;
                }
                start = index + 1;
            }
        }
        panic!("ordinal {ordinal} not found");
    }

    /// A paginated source with one old turn (user, answer, image, stats, context) then the
    /// recalled marker turn that a revert cuts away.
    fn paginated_source(marker: &str, image: &Path) -> Vec<Value> {
        numbered(vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated"}}),
            json!({"type":"turn_context","payload":{"turn_id":"t-old","model":"gpt-5"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t-old","started_at":1000,"model_context_window":100000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-old","item":{"type":"UserMessage","id":"u-old","content":[{"type":"text","text":"old question"},{"type":"local_image","path":image.to_string_lossy().to_string()}]},"started_at_ms":1000000,"completed_at_ms":1000000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-old","item":{"type":"AgentMessage","id":"a-old","content":[{"type":"Text","text":"old answer"}]},"started_at_ms":1001000,"completed_at_ms":1002000}}),
            json!({"type":"token_usage_record","payload":{"turn_id":"t-old","response_id":"resp-old","model":"gpt-5","usage":{"input_tokens":10,"output_tokens":10,"reasoning_output_tokens":5}}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":1234},"model_context_window":100000}}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t-old","started_at":1000,"completed_at":1010,"duration_ms":10000}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t-marker","started_at":2000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-marker","item":{"type":"UserMessage","id":"u-marker","content":[{"type":"text","text":marker}]},"started_at_ms":2000000,"completed_at_ms":2000000}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-marker","item":{"type":"AgentMessage","id":"a-marker","content":[{"type":"Text","text":"marker answer"}]},"started_at_ms":2001000,"completed_at_ms":2002000}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t-marker","started_at":2000,"completed_at":2010,"duration_ms":10000}}),
        ])
    }

    /// Writes the current segment: a paginated header whose `history_base` cuts at `cutoff`, plus
    /// the settings event a revert leaves behind.
    fn write_leaf(
        path: &Path,
        header_thread: &str,
        base_thread: &str,
        end_ordinal: u64,
        cutoff: u64,
    ) {
        let leaf = vec![
            json!({"type":"session_meta","ordinal":end_ordinal,"payload":{"session_id":header_thread,"id":header_thread,"history_mode":"paginated","history_base":{"thread_id":base_thread,"end_ordinal_exclusive":end_ordinal,"end_byte_offset":cutoff}}}),
            json!({"type":"event_msg","ordinal":end_ordinal + 1,"payload":{"type":"thread_settings_applied","thread_id":header_thread}}),
        ];
        write_rollout(path, &leaf);
    }

    /// The source is intact but the current rollout path is a tiny paginated segment whose
    /// `history_base` cuts just before the marker turn.
    fn reverted_fixture(home: &Path, marker: &str) -> (PathBuf, PathBuf, PathBuf, u64, u64) {
        let db = state_db(home);
        let image = home.join("old.png");
        std::fs::write(&image, b"\x89PNG\r\n\x1a\nold").expect("image");
        let source = paginated_source(marker, &image);
        let marker_ordinal = source
            .iter()
            .position(|line| {
                line.pointer("/payload/type").and_then(Value::as_str) == Some("task_started")
                    && line.pointer("/payload/turn_id").and_then(Value::as_str) == Some("t-marker")
            })
            .expect("marker turn") as u64;
        let source_path = rollout_path(home, "2026-12-12T03-49-46-thread-a");
        write_rollout(&source_path, &source);
        let cutoff = byte_offset_of_ordinal(&source_path, marker_ordinal);
        let leaf_path = rollout_path(home, "2026-12-12T07-37-52-thread-a_01a2692f-dead-beef");
        write_leaf(&leaf_path, "thread-a", "thread-a", marker_ordinal, cutoff);
        insert_thread(&db, "thread-a", &leaf_path, r"C:\x", None, None);
        (db, leaf_path, source_path, marker_ordinal, cutoff)
    }

    fn reverted_thread(home: &Path, marker: &str) -> (PathBuf, PathBuf, u64) {
        let (db, leaf, _source, marker_ordinal, _cutoff) = reverted_fixture(home, marker);
        (db, leaf, marker_ordinal)
    }

    #[test]
    fn a_reverted_segment_reads_the_source_prefix_and_drops_the_marker_turn() {
        let home = home();
        let (db, _leaf, marker_ordinal) = reverted_thread(home.path(), "MARKER_ONE");

        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert!(texts.contains(&"old question"), "{texts:?}");
        assert!(texts.contains(&"old answer"), "{texts:?}");
        assert!(
            !texts.iter().any(|text| text.contains("MARKER_ONE")),
            "{texts:?}"
        );
        assert!(
            !texts.iter().any(|text| text.contains("marker answer")),
            "{texts:?}"
        );
        assert!(
            !page
                .blocks
                .iter()
                .any(|block| block.id.contains("t-marker")),
            "the recalled turn contributes no block: {:?}",
            page.blocks,
        );
        let exact: Vec<(String, String, Option<String>)> = page
            .blocks
            .iter()
            .map(|block| (block.role.clone(), block.kind.clone(), block.text.clone()))
            .collect();
        assert_eq!(
            exact,
            vec![
                (
                    "user".to_string(),
                    "text".to_string(),
                    Some("old question".to_string())
                ),
                (
                    "user".to_string(),
                    "file".to_string(),
                    Some("image (image/png)".to_string())
                ),
                (
                    "assistant".to_string(),
                    "text".to_string(),
                    Some("old answer".to_string())
                ),
            ],
            "exactly the kept blocks, in order",
        );

        let file = page
            .blocks
            .iter()
            .find(|block| block.kind == "file")
            .expect("old image");
        let expected = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nold"),
        );
        assert_eq!(
            image(&db, "thread-a", &file.id).expect("old image bytes"),
            expected
        );

        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 1, "only the kept turn has stats: {turns:?}");
        assert_eq!(turns[0].tokens, 15);
        assert_eq!(
            turns[0].at_ms, 1_002_000,
            "the retained answer anchors its stat, not later task bookkeeping"
        );

        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        assert_eq!(usage.used, 1234, "the kept prefix's last context reading");

        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t-old:u-old:0".to_string()]).expect("old turn"),
            "t-old",
        );
        assert!(
            turn_boundary(&db, "thread-a", &["codex:t-marker:u-marker:0".to_string()]).is_err(),
            "the recalled turn is not recallable again",
        );
        assert_eq!(marker_ordinal, 8);
    }

    #[test]
    fn a_fast_turn_is_stamped_at_its_latest_actual_end_not_the_whole_second() {
        // A sub-second turn: `task_complete` records a whole second (1001 s), while the answer
        // finished later in that same second. The stat must carry the precise end, or a user block
        // stamped in between is paired after its own turn and the pane shows a blank.
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-5"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1000}}),
            json!({"timestamp":"2026-12-12T03:49:56.900Z","type":"response_item","payload":{"type":"message","id":"u1","role":"user","content":[{"type":"input_text","text":"quick"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"a1","content":[{"type":"Text","text":"done"}]},"started_at_ms":1001500,"completed_at_ms":1001900}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","started_at":1000,"completed_at":1001,"duration_ms":900}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 1, "{turns:?}");
        assert_eq!(turns[0].ms, 900, "the recorded wall clock is unchanged");
        assert_eq!(
            turns[0].at_ms, 1_001_900,
            "the latest actual end wins over the whole-second task_complete",
        );
    }

    #[test]
    fn a_modern_turn_stat_uses_its_rendered_endpoint_not_a_later_legacy_copy() {
        for legacy_first in [false, true] {
            let canonical = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"AgentMessage","id":"a1","content":[{"type":"Text","text":"done"}]},"started_at_ms":1797079387100_i64,"completed_at_ms":1797079387166_i64}});
            let legacy = json!({"timestamp":"2026-12-12T12:43:07.173Z","type":"response_item","payload":{"type":"message","id":"a1","role":"assistant","content":[{"type":"output_text","text":"done"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t1"}}});
            let mut lines = vec![
                json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
                json!({"type":"turn_context","payload":{"turn_id":"t1","model":"gpt-5"}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t1","started_at":1797079348_i64}}),
                json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t1","item":{"type":"UserMessage","id":"u1","content":[{"type":"text","text":"question"}]},"completed_at_ms":1797079348807_i64}}),
            ];
            lines.extend(if legacy_first {
                [legacy, canonical]
            } else {
                [canonical, legacy]
            });
            lines.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"t1","started_at":1797079348_i64,"completed_at":1797079388_i64,"duration_ms":38643}}));
            let (_home, db, _rollout) = thread_with(&lines);
            let page = page(&db, "thread-a", None, 10).expect("page");
            let stats = turns(&db, "thread-a").expect("turns");
            assert_eq!(stats.len(), 1);
            assert_eq!(page.blocks.last().expect("answer").at_ms, 1_797_079_387_166);
            assert_eq!(
                stats[0].at_ms, 1_797_079_387_166,
                "the stat must fit the interval drawn for its canonical answer"
            );
            assert_eq!(
                stats[0].ms, 38643,
                "the native duration is not changed to fit the row"
            );
            assert_eq!(stats[0].active_ms, Some(66));
        }
    }

    fn repoint(db: &Path, rollout: &Path) {
        let conn = Connection::open(db).expect("open");
        conn.execute(
            "UPDATE threads SET rollout_path = ?1 WHERE id = 'thread-a'",
            params![rollout.to_string_lossy()],
        )
        .expect("repoint");
    }

    #[test]
    fn a_missing_source_rollout_is_refused() {
        let home = home();
        let (db, _leaf, source, _ordinal, _cutoff) =
            reverted_fixture(home.path(), "MARKER_MISSING");
        std::fs::remove_file(&source).expect("remove source");
        assert!(page(&db, "thread-a", None, 10).is_err());
        assert!(turns(&db, "thread-a").is_err());
        assert!(usage(&db, "thread-a").is_err());
    }

    #[test]
    fn a_cutoff_that_moved_to_another_ordinal_is_refused() {
        let home = home();
        let (db, leaf, _source, ordinal, cutoff) = reverted_fixture(home.path(), "MARKER_MOVED");
        write_leaf(&leaf, "thread-a", "thread-a", ordinal + 3, cutoff);
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_cutoff_inside_a_line_is_refused() {
        let home = home();
        let (db, leaf, _source, ordinal, cutoff) = reverted_fixture(home.path(), "MARKER_SPLIT");
        write_leaf(&leaf, "thread-a", "thread-a", ordinal, cutoff + 1);
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_source_from_another_thread_is_refused() {
        let home = home();
        let (db, _leaf, source, _ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_THREAD");
        let body = std::fs::read_to_string(&source).expect("source");
        // Same byte length, so the cutoff still lines up; only the header's thread changes.
        std::fs::write(&source, body.replace("thread-a", "thread-b")).expect("rewrite");
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn an_invalid_base_thread_id_is_refused() {
        let home = home();
        let (db, leaf, _source, ordinal, cutoff) = reverted_fixture(home.path(), "MARKER_BADID");
        write_leaf(&leaf, "thread-a", "bad/id", ordinal, cutoff);
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn an_ambiguous_history_base_is_refused() {
        let home = home();
        let (db, _leaf, source, _ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_DUP");
        let duplicate = rollout_path(home.path(), "2026-12-12T03-49-47-thread-a_dupeseg");
        std::fs::copy(&source, &duplicate).expect("copy source");
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_source_outside_the_codex_home_is_not_followed() {
        let home = home();
        let outside = tempfile::tempdir().expect("outside");
        let (db, _leaf, source, _ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_OUT");
        std::fs::copy(
            &source,
            outside
                .path()
                .join("rollout-2026-12-12T03-49-46-thread-a.jsonl"),
        )
        .expect("copy outside");
        std::fs::remove_file(&source).expect("remove in-home source");
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_cursor_is_bound_to_the_lineage_and_survives_an_ordinary_append() {
        let home = home();
        let (db, leaf, source, ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_CURSOR");
        let first = page(&db, "thread-a", None, 1).expect("page");
        let cursor = first.next_cursor.expect("older cursor");
        assert!(page(&db, "thread-a", Some(&cursor), 10).is_ok());

        // An ordinary append to the current segment must not invalidate an older cursor.
        let appended = json!({"type":"event_msg","ordinal":ordinal + 2,"payload":{"type":"thread_settings_applied","thread_id":"thread-a"}}).to_string();
        let mut bytes = std::fs::read(&leaf).expect("leaf");
        bytes.extend_from_slice(format!("{appended}\n").as_bytes());
        std::fs::write(&leaf, &bytes).expect("append");
        assert!(
            page(&db, "thread-a", Some(&cursor), 10).is_ok(),
            "an ordinary append keeps an older cursor valid",
        );

        // A revert that writes a new segment and cuts elsewhere is a new lineage: the old cursor is
        // refused rather than silently resolving to a different page.
        let earlier_cut = byte_offset_of_ordinal(&source, 6);
        let leaf_two = rollout_path(home.path(), "2026-12-12T13-00-00-thread-a_revert2");
        write_leaf(&leaf_two, "thread-a", "thread-a", 6, earlier_cut);
        repoint(&db, &leaf_two);
        let error = page(&db, "thread-a", Some(&cursor), 10).unwrap_err();
        assert!(error.contains("different rollout history"), "{error}");

        // A same-lineage cursor past the end is still refused.
        let second = page(&db, "thread-a", None, 1).expect("page");
        let current = second.next_cursor.expect("cursor");
        let (offset, tag) = current.split_once(':').expect("offset:tag");
        let past = format!(
            "{}:{tag}",
            offset.parse::<u64>().expect("offset") + 1_000_000,
        );
        assert!(page(&db, "thread-a", Some(&past), 10).is_err());
    }

    #[test]
    fn paging_across_the_join_reads_each_kept_item_once() {
        let home = home();
        let (db, _leaf, _source, _ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_PAGES");
        let mut cursor: Option<String> = None;
        let mut texts: Vec<String> = Vec::new();
        loop {
            let page = page(&db, "thread-a", cursor.as_deref(), 1).expect("page");
            for block in &page.blocks {
                if let Some(text) = &block.text {
                    texts.push(text.clone());
                }
            }
            if !page.has_more {
                break;
            }
            cursor = page.next_cursor;
            assert!(cursor.is_some(), "has_more without a cursor");
        }
        assert_eq!(
            texts
                .iter()
                .filter(|text| text.as_str() == "old question")
                .count(),
            1
        );
        assert_eq!(
            texts
                .iter()
                .filter(|text| text.as_str() == "old answer")
                .count(),
            1
        );
        assert!(
            !texts.iter().any(|text| text.contains("MARKER_PAGES")),
            "{texts:?}"
        );
    }

    #[test]
    fn a_nested_lineage_is_folded_and_only_its_marker_is_dropped() {
        let home = home();
        let (db, _leaf_one, _source, old_marker, old_cutoff) =
            reverted_fixture(home.path(), "MARKER_OLD");
        let mid = rollout_path(home.path(), "2026-12-12T09-00-00-thread-a_midsegment");
        let lines = vec![
            json!({"type":"session_meta","ordinal":old_marker,"payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated","history_base":{"thread_id":"thread-a","end_ordinal_exclusive":old_marker,"end_byte_offset":old_cutoff}}}),
            json!({"type":"event_msg","ordinal":old_marker + 1,"payload":{"type":"thread_settings_applied","thread_id":"thread-a"}}),
            json!({"type":"event_msg","ordinal":old_marker + 2,"payload":{"type":"task_started","turn_id":"t-mid","started_at":3000}}),
            json!({"type":"event_msg","ordinal":old_marker + 3,"payload":{"type":"item_completed","turn_id":"t-mid","item":{"type":"UserMessage","id":"u-mid","content":[{"type":"text","text":"mid question"}]},"started_at_ms":3000000,"completed_at_ms":3000000}}),
            json!({"type":"event_msg","ordinal":old_marker + 4,"payload":{"type":"item_completed","turn_id":"t-mid","item":{"type":"AgentMessage","id":"a-mid","content":[{"type":"Text","text":"mid answer"}]},"started_at_ms":3001000,"completed_at_ms":3002000}}),
            json!({"type":"event_msg","ordinal":old_marker + 5,"payload":{"type":"task_complete","turn_id":"t-mid","started_at":3000,"completed_at":3010,"duration_ms":10000}}),
            json!({"type":"event_msg","ordinal":old_marker + 6,"payload":{"type":"task_started","turn_id":"t-marker2","started_at":4000}}),
            json!({"type":"event_msg","ordinal":old_marker + 7,"payload":{"type":"item_completed","turn_id":"t-marker2","item":{"type":"UserMessage","id":"u-marker2","content":[{"type":"text","text":"SECOND_MARKER"}]},"started_at_ms":4000000,"completed_at_ms":4000000}}),
            json!({"type":"event_msg","ordinal":old_marker + 8,"payload":{"type":"task_complete","turn_id":"t-marker2","started_at":4000,"completed_at":4010,"duration_ms":10000}}),
        ];
        write_rollout(&mid, &lines);
        let second_marker = old_marker + 6;
        let mid_cutoff = byte_offset_of_ordinal(&mid, second_marker);
        let leaf_two = rollout_path(home.path(), "2026-12-12T11-00-00-thread-a_endsegment");
        write_leaf(
            &leaf_two,
            "thread-a",
            "midsegment",
            second_marker,
            mid_cutoff,
        );
        repoint(&db, &leaf_two);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        for kept in ["old question", "old answer", "mid question", "mid answer"] {
            assert!(texts.contains(&kept), "missing {kept}: {texts:?}");
        }
        assert!(
            !texts.iter().any(|text| text.contains("MARKER_OLD")),
            "{texts:?}"
        );
        assert!(
            !texts.iter().any(|text| text.contains("SECOND_MARKER")),
            "{texts:?}"
        );

        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 2, "only the two kept turns: {turns:?}");
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t-mid:u-mid:0".to_string()]).expect("mid"),
            "t-mid",
        );
        assert!(turn_boundary(
            &db,
            "thread-a",
            &["codex:t-marker2:u-marker2:0".to_string()]
        )
        .is_err());

        // A cached source still has to belong to the conversation, not just have the right segment
        // suffix and cutoff. A foreign thread cannot enter the lineage on the next read.
        let original = std::fs::read_to_string(&mid).expect("mid segment");
        std::fs::write(&mid, original.replace("thread-a", "thread-b")).expect("foreign header");
        assert!(super::page(&db, "thread-a", None, 50).is_err());
    }

    #[test]
    fn a_cyclic_lineage_is_refused() {
        let home = home();
        let db = state_db(home.path());
        let ordinal = 5u64;
        let mut cutoff = 0u64;
        for _ in 0..16 {
            let header = json!({"type":"session_meta","ordinal":ordinal,"payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated","history_base":{"thread_id":"thread-a","end_ordinal_exclusive":ordinal,"end_byte_offset":cutoff}}}).to_string();
            let prior = json!({"ordinal":ordinal - 1,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-a"}}).to_string();
            let next = (header.len() + 1 + prior.len() + 1) as u64;
            if next == cutoff {
                break;
            }
            cutoff = next;
        }
        let segment = |path: &Path| {
            let header = json!({"type":"session_meta","ordinal":ordinal,"payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated","history_base":{"thread_id":"thread-a","end_ordinal_exclusive":ordinal,"end_byte_offset":cutoff}}}).to_string();
            let prior = json!({"ordinal":ordinal - 1,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-a"}}).to_string();
            let next = json!({"ordinal":ordinal,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-a"}}).to_string();
            std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
            std::fs::write(path, format!("{header}\n{prior}\n{next}\n")).expect("write segment");
        };
        let first = rollout_path(home.path(), "2026-12-12T03-49-46-thread-a");
        let second = rollout_path(home.path(), "2026-12-12T03-49-47-thread-a_cyclic");
        segment(&first);
        segment(&second);
        insert_thread(&db, "thread-a", &first, r"C:\x", None, None);
        let error = page(&db, "thread-a", None, 10).unwrap_err();
        assert!(
            error.contains("cyclic") || error.contains("lineage"),
            "{error}"
        );
    }

    #[test]
    fn a_huge_line_before_the_cutoff_is_refused_without_buffering() {
        let home = home();
        let db = state_db(home.path());
        let huge = "x".repeat(8 * 1024 * 1024 + 16);
        let source_lines = vec![
            json!({"type":"session_meta","ordinal":0,"payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated"}}),
            json!({"type":"event_msg","ordinal":1,"payload":{"type":"item_completed","turn_id":"t-old","item":{"type":"UserMessage","id":"u-old","content":[{"type":"text","text":huge}]},"started_at_ms":1,"completed_at_ms":1}}),
            json!({"type":"event_msg","ordinal":2,"payload":{"type":"task_started","turn_id":"t-marker","started_at":2}}),
        ];
        let source = rollout_path(home.path(), "2026-12-12T03-49-46-thread-a");
        write_rollout(&source, &source_lines);
        let cutoff = byte_offset_of_ordinal(&source, 2);
        let leaf = rollout_path(home.path(), "2026-12-12T07-37-52-thread-a_huge");
        write_leaf(&leaf, "thread-a", "thread-a", 2, cutoff);
        insert_thread(&db, "thread-a", &leaf, r"C:\x", None, None);
        // The line before the cutoff is larger than the validation cap: refused, not buffered.
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_malformed_current_header_is_refused() {
        let cases = [
            "{\"type\":\"session_meta\"",
            "{\"type\":\"event_msg\",\"payload\":{}}",
            "{\"type\":\"session_meta\",\"payload\":[]}",
        ];
        for first in cases {
            let home = home();
            let db = state_db(home.path());
            let rollout = rollout_path(home.path(), "fixture");
            std::fs::create_dir_all(rollout.parent().expect("parent")).expect("dir");
            let tail = json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t","item":{"type":"AgentMessage","id":"a","content":[{"type":"Text","text":"tail"}]},"started_at_ms":1,"completed_at_ms":1}}).to_string();
            std::fs::write(&rollout, format!("{first}\n{tail}\n")).expect("rollout");
            insert_thread(&db, "thread-a", &rollout, r"C:\x", None, None);
            let error = page(&db, "thread-a", None, 10).unwrap_err();
            assert!(
                error.contains("session header") || error.contains("cannot parse"),
                "{first}: {error}",
            );
        }
    }

    #[test]
    fn a_torn_leaf_tail_still_reads_the_retained_prefix() {
        let home = home();
        let (db, leaf, _source, ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_TORN");
        let mut bytes = std::fs::read(&leaf).expect("leaf");
        bytes.extend_from_slice(
            format!(
                "{{\"type\":\"event_msg\",\"ordinal\":{},\"payload\":{{",
                ordinal + 2
            )
            .as_bytes(),
        );
        std::fs::write(&leaf, &bytes).expect("torn tail");
        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert!(texts.contains(&"old question"), "{texts:?}");
        assert!(texts.contains(&"old answer"), "{texts:?}");
        assert!(
            !texts.iter().any(|text| text.contains("MARKER_TORN")),
            "{texts:?}"
        );
    }

    #[test]
    fn a_continuation_leaf_draws_its_canonical_turn_once() {
        let home = home();
        let db = state_db(home.path());
        let image = home.path().join("old.png");
        std::fs::write(&image, b"\x89PNG\r\n\x1a\nold").expect("image");
        let source_lines = paginated_source("MARKER_CONT", &image);
        let marker_ordinal = source_lines
            .iter()
            .position(|line| {
                line.pointer("/payload/type").and_then(Value::as_str) == Some("task_started")
                    && line.pointer("/payload/turn_id").and_then(Value::as_str) == Some("t-marker")
            })
            .expect("marker turn") as u64;
        let source = rollout_path(home.path(), "2026-12-12T03-49-46-thread-a");
        write_rollout(&source, &source_lines);
        let cutoff = byte_offset_of_ordinal(&source, marker_ordinal);

        // The leaf carries a full turn in both shapes: canonical items plus the duplicate response
        // records the same turn writes. Only the canonical items may be drawn.
        let leaf = rollout_path(home.path(), "2026-12-12T07-37-52-thread-a_continuation");
        let lines = vec![
            json!({"type":"session_meta","ordinal":marker_ordinal,"payload":{"session_id":"thread-a","id":"thread-a","history_mode":"paginated","history_base":{"thread_id":"thread-a","end_ordinal_exclusive":marker_ordinal,"end_byte_offset":cutoff}}}),
            json!({"type":"turn_context","ordinal":marker_ordinal + 1,"payload":{"turn_id":"t-new","model":"gpt-5"}}),
            json!({"type":"event_msg","ordinal":marker_ordinal + 2,"payload":{"type":"task_started","turn_id":"t-new","started_at":5000}}),
            json!({"type":"response_item","ordinal":marker_ordinal + 3,"payload":{"type":"message","id":"new-u-resp","role":"user","content":[{"type":"input_text","text":"new question"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-new"}}}),
            json!({"type":"event_msg","ordinal":marker_ordinal + 4,"payload":{"type":"item_completed","turn_id":"t-new","item":{"type":"UserMessage","id":"new-u","content":[{"type":"text","text":"new question"}]},"started_at_ms":5000100,"completed_at_ms":5000100}}),
            json!({"type":"event_msg","ordinal":marker_ordinal + 5,"payload":{"type":"item_completed","turn_id":"t-new","item":{"type":"AgentMessage","id":"new-a","content":[{"type":"Text","text":"new answer"}]},"started_at_ms":5000200,"completed_at_ms":5000300}}),
            json!({"type":"response_item","ordinal":marker_ordinal + 6,"payload":{"type":"message","id":"new-a-resp","role":"assistant","content":[{"type":"output_text","text":"new answer"}],"internal_chat_message_metadata_passthrough":{"turn_id":"t-new"}}}),
            json!({"type":"event_msg","ordinal":marker_ordinal + 7,"payload":{"type":"task_complete","turn_id":"t-new","started_at":5000,"completed_at":5010,"duration_ms":10000}}),
        ];
        write_rollout(&leaf, &lines);
        insert_thread(&db, "thread-a", &leaf, r"C:\x", None, None);

        let page = page(&db, "thread-a", None, 50).expect("page");
        let texts: Vec<&str> = page
            .blocks
            .iter()
            .filter_map(|b| b.text.as_deref())
            .collect();
        assert_eq!(
            texts,
            [
                "old question",
                "image (image/png)",
                "old answer",
                "new question",
                "new answer",
            ],
            "the duplicate response records are not drawn",
        );
        assert_eq!(
            texts.iter().filter(|text| **text == "new question").count(),
            1,
        );
        assert_eq!(
            texts.iter().filter(|text| **text == "new answer").count(),
            1
        );
        assert!(
            !texts.iter().any(|text| text.contains("MARKER_CONT")),
            "{texts:?}"
        );

        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 2, "old and continuation turns: {turns:?}");
        assert_eq!(
            turn_boundary(&db, "thread-a", &["codex:t-new:new-u:0".to_string()]).expect("new turn"),
            "t-new",
        );
    }

    #[test]
    fn a_zero_history_base_is_refused() {
        let home_one = home();
        let (db, leaf, _source, _ordinal, _cutoff) =
            reverted_fixture(home_one.path(), "MARKER_ZERO");
        write_leaf(&leaf, "thread-a", "thread-a", 0, 0);
        assert!(page(&db, "thread-a", None, 10).is_err());

        let home_two = home();
        let (db_two, leaf_two, _source_two, _ordinal_two, cutoff_two) =
            reverted_fixture(home_two.path(), "MARKER_ZERO2");
        write_leaf(&leaf_two, "thread-a", "thread-a", 0, cutoff_two);
        assert!(page(&db_two, "thread-a", None, 10).is_err());
    }

    #[test]
    fn a_source_without_paginated_history_mode_is_refused() {
        let home = home();
        let db = state_db(home.path());
        let source_lines = numbered(vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a","id":"thread-a"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t-old","started_at":1}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-old","item":{"type":"UserMessage","id":"u-old","content":[{"type":"text","text":"old"}]},"started_at_ms":1,"completed_at_ms":1}}),
        ]);
        let source = rollout_path(home.path(), "2026-12-12T03-49-46-thread-a");
        write_rollout(&source, &source_lines);
        let cutoff = byte_offset_of_ordinal(&source, 2);
        let leaf = rollout_path(home.path(), "2026-12-12T07-37-52-thread-a_nomode");
        write_leaf(&leaf, "thread-a", "thread-a", 2, cutoff);
        insert_thread(&db, "thread-a", &leaf, r"C:\x", None, None);
        assert!(page(&db, "thread-a", None, 10).is_err());
    }

    #[test]
    fn usage_names_the_model_the_retained_history_records() {
        let home = home();
        let (db, _leaf, _source, _ordinal, _cutoff) = reverted_fixture(home.path(), "MARKER_MODEL");
        let conn = Connection::open(&db).expect("open");
        conn.execute(
            "UPDATE threads SET model = 'db-model' WHERE id = 'thread-a'",
            [],
        )
        .expect("model");
        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        assert_eq!(
            usage.model.as_deref(),
            Some("gpt-5"),
            "the retained history records gpt-5; the database is only a fallback",
        );
    }

    #[test]
    fn usage_falls_back_to_the_database_model_only_when_the_history_has_none() {
        let home = home();
        let db = state_db(home.path());
        let rollout = rollout_path(home.path(), "fixture");
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":42},"model_context_window":1000}}}),
        ];
        write_rollout(&rollout, &lines);
        insert_thread(&db, "thread-a", &rollout, r"C:\x", Some("db-model"), None);
        let usage = usage(&db, "thread-a").expect("usage").expect("some usage");
        assert_eq!(usage.model.as_deref(), Some("db-model"));
    }

    #[test]
    fn turn_stat_ties_are_ordered_by_turn_id() {
        let lines = vec![
            json!({"type":"session_meta","payload":{"session_id":"thread-a"}}),
            json!({"type":"turn_context","payload":{"turn_id":"t-b","model":"b"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-b","item":{"type":"AgentMessage","id":"a-b","content":[{"type":"Text","text":"b"}]},"started_at_ms":2000,"completed_at_ms":2000}}),
            json!({"type":"turn_context","payload":{"turn_id":"t-a","model":"a"}}),
            json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"t-a","item":{"type":"AgentMessage","id":"a-a","content":[{"type":"Text","text":"a"}]},"started_at_ms":2000,"completed_at_ms":2000}}),
        ];
        let (_home, db, _rollout) = thread_with(&lines);
        let turns = turns(&db, "thread-a").expect("turns");
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].model.as_deref(), Some("a"), "{turns:?}");
        assert_eq!(turns[1].model.as_deref(), Some("b"), "{turns:?}");
    }
}
