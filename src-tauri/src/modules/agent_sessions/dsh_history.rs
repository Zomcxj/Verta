//! dsh's transcript: the session log, mapped onto the pane's block vocabulary.
//!
//! dsh keeps no index and no transcript table: the log is the record. It is a sequence of
//! `{type, seq, time, data}` records, one per line, and dsh compresses each append on its own, so
//! the file is thousands of zstd frames back to back. `dsh.rs` already streams it for usage and
//! already knows which of the numbered logs is the newest; this module reuses both rather than
//! reading the format a second way.
//!
//! Nothing here writes, spawns or calls a model: opening a transcript is a read of the file.
//!
//! The log's `seq` is monotonic within a session, so it is the block identity and the page cursor:
//! the live adapter (`dsh_chat.rs`) sees the same records with the same `seq` and can therefore
//! hand the pane a block the history page already drew without drawing it twice.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;

use super::chat_service::ContextUsage;
use super::conversation::{
    Block, ConversationPage, ToolBlock, TurnStat, TurnTally, TurnUsage,
};
use super::panel::{PanelJob, SessionPanel};

/// The most records one read decodes. The largest log on this machine holds 14,973; this is a
/// guard against a corrupt file, not a limit a real session reaches.
const MAX_RECORDS: usize = 200_000;
/// How much of one message's text reaches the pane.
const MAX_TEXT: usize = 32_000;
/// How much of one tool result reaches the pane.
const MAX_TOOL: usize = 16_000;
/// How many background jobs a panel carries, newest first.
const MAX_JOBS: usize = 12;
/// How many decoded sessions stay cached. The pane polls the panel every four seconds while it is
/// visible, and one of these logs is 9.8 MB: decoding it per poll is not an option.
const MAX_CACHED: usize = 8;

/// One decoded record: the envelope fields every reader needs, and the record itself for the ones
/// that need `type` and `data` together (`usage::dsh_usage_of_line` takes the whole line).
struct Record {
    seq: u64,
    at_ms: i64,
    kind: String,
    value: Value,
}

impl Record {
    fn data(&self) -> &Value {
        &self.value["data"]
    }
}

/// One turn's blocks: everything the reader sees under a single user message.
struct Run {
    /// The `seq` of the record that opened the run. It is the page cursor.
    /// `dead_code` on the field alone, not the struct: the struct itself is read (its `blocks` are),
    /// and only this one field has no non-test reader yet - the tests' `*_at` twins are compiled out
    /// of the library build. Delete the allow with the module allows when the commands land.
    #[allow(dead_code)]
    seq: u64,
    blocks: Vec<Block>,
}

/// The provider route the session last ran on, from its newest `model/selection`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Route {
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) effort: Option<String>,
}

/// Everything one session's log says, derived in a single pass.
pub(crate) struct Transcript {
    runs: Vec<Run>,
    turns: Vec<TurnStat>,
    /// The route-matched context figure, which the live adapter reports while nothing is attached.
    pub(crate) context: ContextUsage,
    jobs: Vec<PanelJob>,
    pub(crate) route: Option<Route>,
    pub(crate) title: Option<String>,
    // `dead_code` on these three fields alone: `route()` hands the whole transcript to the live
    // adapter (plan 2), which is what reads them, and it is the only reader that will. The tests
    // read them, but their `*_at` twins are compiled out of the library build, so the library sees
    // no reader at all. Delete these the day `route()`'s allow goes - both are plan 2's callers.
    #[allow(dead_code)]
    pub(crate) cwd: Option<String>,
    /// `Some("subagent")` for a delegated session, which `session/resume` refuses.
    #[allow(dead_code)]
    pub(crate) origin: Option<String>,
    #[allow(dead_code)]
    pub(crate) agent_preset: Option<String>,
    pub(crate) permission: Option<String>,
}

/// The log one session id names, proved by its header.
pub(crate) fn log_for(root: &Path, id: &str) -> Result<PathBuf, String> {
    super::delete::validate_session_id(id)?;
    super::dsh::session_log(root, id).ok_or_else(|| format!("dsh 里找不到会话 {id}"))
}

/// Every record of one log, oldest first.
///
/// A read that lands while dsh is appending sees a half-written final frame. The records before it
/// are complete and are kept: the pane shows the conversation as of the last commit, which is the
/// same thing the log's own reader does.
fn records(log: &Path) -> Result<Vec<Record>, String> {
    let file = std::fs::File::open(log)
        .map_err(|error| format!("无法打开 dsh 会话 {}：{error}", log.display()))?;
    let compressed = log.extension().and_then(|ext| ext.to_str()) == Some("zstd");
    let mut reader: Box<dyn BufRead> = if compressed {
        // The streaming decoder walks every frame in the file; `single_frame` is what would stop
        // it at the first one, and the first one is just the header.
        match zstd::stream::read::Decoder::new(file) {
            Ok(decoder) => Box::new(BufReader::new(decoder)),
            Err(error) => {
                return Err(format!("无法解开 dsh 会话 {}：{error}", log.display()));
            }
        }
    } else {
        Box::new(BufReader::new(file))
    };
    let mut found = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let Ok(value) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            continue;
        };
        // The header is the first line and carries no `seq`.
        if kind == "session" {
            continue;
        }
        let Some(seq) = value.get("seq").and_then(Value::as_u64) else {
            continue;
        };
        let at_ms = value.get("time").and_then(Value::as_i64).unwrap_or(0);
        found.push(Record {
            seq,
            at_ms,
            kind: kind.to_string(),
            value,
        });
        if found.len() >= MAX_RECORDS {
            break;
        }
    }
    Ok(found)
}

/// Folds one whole log into the runs, turns, jobs and header facts the pane reads.
fn fold(header: &Value, records: &[Record]) -> Transcript {
    let mut transcript = Transcript {
        runs: Vec::new(),
        turns: Vec::new(),
        context: ContextUsage {
            used: 0,
            window: None,
            model: None,
        },
        jobs: Vec::new(),
        route: None,
        title: None,
        cwd: header.get("cwd").and_then(Value::as_str).map(str::to_string),
        origin: header.get("origin").and_then(Value::as_str).map(str::to_string),
        agent_preset: header
            .get("agentPreset")
            .and_then(Value::as_str)
            .map(str::to_string),
        permission: None,
    };
    let mut tally = TurnTally::default();
    // Where each tool call's block lives, so its result settles the same block.
    let mut tools: HashMap<String, (usize, usize)> = HashMap::new();
    // The jobs that are running, by job id, so a settlement closes the same row.
    let mut running: HashMap<String, usize> = HashMap::new();
    for record in records {
        match record.kind.as_str() {
            "user/message" => {
                transcript.runs.push(Run {
                    seq: record.seq,
                    blocks: Vec::new(),
                });
                let run = transcript.runs.len() - 1;
                push_user(&mut transcript.runs[run].blocks, record);
                tally.user(record.at_ms);
            }
            "assistant/message" => {
                let run = current_run(&mut transcript.runs, record.seq);
                push_assistant(&mut transcript.runs[run].blocks, record);
                if let Some(usage) = super::usage::dsh_usage_of_line(&record.value) {
                    let model = usage.model.clone();
                    let provider = usage.provider.clone();
                    if route_matches(&transcript.route, provider.as_deref(), model.as_deref()) {
                        if let Some(used) = prompt_tokens(&usage.tokens) {
                            transcript.context.used = used;
                            transcript.context.model = model.clone();
                        }
                    }
                    tally.assistant(record.at_ms, usage.tokens.output, None, model.as_deref());
                }
            }
            "tool/call" => {
                let run = current_run(&mut transcript.runs, record.seq);
                let call = record
                    .data()
                    .get("callId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let blocks = &mut transcript.runs[run].blocks;
                let index = blocks.len();
                blocks.push(Block {
                    id: format!("dsh:tool:{call}"),
                    turn_id: None,
                    role: "tool".into(),
                    kind: "tool".into(),
                    at_ms: record.at_ms,
                    text: None,
                    tool: Some(ToolBlock {
                        name: record
                            .data()
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string(),
                        status: "pending".into(),
                        input: record.data().get("arguments").map(clamp_json),
                        output: None,
                        child_session_id: None,
                    }),
                    raw: None,
                });
                if !call.is_empty() {
                    tools.insert(call, (run, index));
                }
            }
            "tool/result" => {
                let message = &record.data()["message"];
                let call = message
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some((run, index)) = tools.get(call).copied() else {
                    continue;
                };
                if let Some(block) = transcript
                    .runs
                    .get_mut(run)
                    .and_then(|run| run.blocks.get_mut(index))
                {
                    if let Some(tool) = block.tool.as_mut() {
                        let failed = message.get("isError").and_then(Value::as_bool) == Some(true);
                        tool.status = if failed { "error" } else { "completed" }.into();
                        tool.output =
                            Some(clamp(&content_text(&message["content"]), MAX_TOOL));
                    }
                }
            }
            "model/selection" => {
                let data = record.data();
                let provider = data.get("provider").and_then(Value::as_str).unwrap_or_default();
                let model = data.get("model").and_then(Value::as_str).unwrap_or_default();
                if !provider.is_empty() && !model.is_empty() {
                    transcript.route = Some(Route {
                        provider: provider.to_string(),
                        model: model.to_string(),
                        effort: data
                            .get("reasoningEffort")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    });
                }
            }
            "request/context" => {
                let data = record.data();
                let provider = data.get("provider").and_then(Value::as_str);
                let model = data.get("model").and_then(Value::as_str);
                if route_matches(&transcript.route, provider, model) {
                    if let Some(window) = data.get("contextWindow").and_then(Value::as_u64) {
                        transcript.context.window = Some(window);
                        transcript.context.model = model.map(str::to_string);
                    }
                }
            }
            "permission/preset" => {
                transcript.permission = record
                    .data()
                    .get("preset")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            "session/title" => {
                if let Some(title) = record.data().get("title").and_then(Value::as_str) {
                    transcript.title = Some(title.to_string());
                }
            }
            "job/registered" => {
                let data = record.data();
                let id = data.get("jobId").and_then(Value::as_str).unwrap_or_default();
                if id.is_empty() {
                    continue;
                }
                running.insert(id.to_string(), transcript.jobs.len());
                transcript.jobs.push(PanelJob {
                    id: id.to_string(),
                    kind: data
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("job")
                        .to_string(),
                    title: clamp(data.get("label").and_then(Value::as_str).unwrap_or(""), 160),
                    status: "running".into(),
                    since_ms: data
                        .get("startedAt")
                        .and_then(Value::as_i64)
                        .unwrap_or(record.at_ms),
                    child_session_id: None,
                    // dsh has no method to read a job's output or to kill it, so the row carries no
                    // control: `None` is what tells the pane not to draw one.
                    cancel: None,
                });
            }
            "job/settled" => {
                let data = record.data();
                let id = data.get("jobId").and_then(Value::as_str).unwrap_or_default();
                if let Some(index) = running.remove(id) {
                    if let Some(job) = transcript.jobs.get_mut(index) {
                        job.status = data
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("completed")
                            .to_string();
                    }
                }
            }
            _ => {}
        }
    }
    transcript.turns = tally.finish();
    // Running work first, then the most recent settlements; the pane's strip is one row per job.
    transcript.jobs.reverse();
    transcript.jobs.truncate(MAX_JOBS);
    transcript
}

/// Whether a usage or context record is for the route the session is currently on.
///
/// Pairing by recency alone shows the wrong denominator: this machine's largest session has its
/// last `request/context` on a different route from its newest selection.
fn route_matches(route: &Option<Route>, provider: Option<&str>, model: Option<&str>) -> bool {
    match (route, provider, model) {
        (Some(route), Some(provider), Some(model)) => {
            route.provider == provider && route.model == model
        }
        _ => false,
    }
}

/// The prompt occupancy of one model call: what was sent, which is input plus cache reads.
/// `totalTokens` includes the answer and is not what the window holds.
fn prompt_tokens(tokens: &super::usage::UsageTokens) -> Option<u64> {
    (tokens.unsplit == 0).then(|| tokens.input + tokens.cache_read)
}

fn current_run(runs: &mut Vec<Run>, seq: u64) -> usize {
    if runs.is_empty() {
        runs.push(Run {
            seq,
            blocks: Vec::new(),
        });
    }
    runs.len() - 1
}

fn push_user(blocks: &mut Vec<Block>, record: &Record) {
    let data = record.data();
    let items = data.get("content").and_then(Value::as_array);
    let Some(items) = items else {
        if let Some(text) = data.get("content").and_then(Value::as_str) {
            blocks.push(text_block(record, 0, "user", "text", clamp(text, MAX_TEXT)));
        }
        return;
    };
    for (index, item) in items.iter().enumerate() {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("text");
        match kind {
            "text" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    blocks.push(text_block(record, index, "user", "text", clamp(text, MAX_TEXT)));
                }
            }
            "image" => {
                let attachment = &item["attachment"];
                let mime = attachment
                    .get("mediaType")
                    .and_then(Value::as_str)
                    .unwrap_or("image/unknown");
                // The same shape the pi reader gives an image: the text names the media type, which
                // is what the pane matches to draw it, and the id is what `conversation_image`
                // resolves the bytes by.
                blocks.push(Block {
                    id: format!("dsh:{}:{}", record.seq, index),
                    turn_id: None,
                    role: "user".into(),
                    kind: "file".into(),
                    at_ms: record.at_ms,
                    text: Some(format!("image ({mime})")),
                    tool: None,
                    raw: Some(item.to_string()),
                });
            }
            "file" => {
                let name = item
                    .get("name")
                    .or_else(|| item.get("filename"))
                    .and_then(Value::as_str)
                    .unwrap_or("file");
                blocks.push(Block {
                    id: format!("dsh:{}:{}", record.seq, index),
                    turn_id: None,
                    role: "user".into(),
                    kind: "file".into(),
                    at_ms: record.at_ms,
                    text: Some(name.to_string()),
                    tool: None,
                    raw: Some(item.to_string()),
                });
            }
            _ => {}
        }
    }
}

fn push_assistant(blocks: &mut Vec<Block>, record: &Record) {
    let content = &record.data()["message"]["content"];
    let Some(items) = content.as_array() else {
        return;
    };
    for (index, item) in items.iter().enumerate() {
        match item.get("type").and_then(Value::as_str).unwrap_or_default() {
            "text" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    blocks.push(text_block(record, index, "assistant", "text", clamp(text, MAX_TEXT)));
                }
            }
            "reasoning" => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    blocks.push(text_block(
                        record,
                        index,
                        "assistant",
                        "reasoning",
                        clamp(text, MAX_TEXT),
                    ));
                }
            }
            // A `tool-call` item is the same call the `tool/call` record carries, which is the one
            // with the arguments and the result. Drawing both put every call on screen twice.
            _ => {}
        }
    }
}

fn text_block(record: &Record, index: usize, role: &str, kind: &str, text: String) -> Block {
    Block {
        id: format!("dsh:{}:{}", record.seq, index),
        turn_id: None,
        role: role.into(),
        kind: kind.into(),
        at_ms: record.at_ms,
        text: Some(text),
        tool: None,
        raw: None,
    }
}

/// The text of one content array, as a tool result's own message carries it.
fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn clamp(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end])
}

fn clamp_json(value: &Value) -> String {
    match value {
        Value::String(text) => clamp(text, MAX_TOOL),
        other => clamp(&other.to_string(), MAX_TOOL),
    }
}

/// One page of a session's transcript, newest page first.
///
/// A page counts runs - one user message and everything the agent wrote under it - so a page is
/// whole messages rather than half of one. `cursor` is the `seq` of the oldest run the pane already
/// holds; a cursor that no longer names a run (the log was replaced) is refused rather than
/// guessed at, and the pane resyncs.
// The readers below are this module's whole reason to exist: Task 8 of plan 1 gives each one its
// caller (`agent_conversation`, `chat_turns`, `chat_turn_tokens`, `chat_context`, `agent_panel`,
// `conversation_image`), and until then the tests' `*_at` twins are compiled out of the library
// build, so a non-test `cargo check` sees no caller for any of them. Each allow is temporary in
// exactly the way `dsh::session_log`'s was: delete it with plan 2's Task 3 Step 5, when the
// commands land, so a real later disuse is caught again. `route` and `attachment_root` below name
// their own livelier date.
#[allow(dead_code)]
pub(crate) fn page(
    root: &Path,
    id: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<ConversationPage, String> {
    let transcript = transcript(root, id)?;
    let take = limit.max(1) as usize;
    let end = match cursor {
        Some(cursor) => {
            let at = cursor
                .parse::<u64>()
                .map_err(|_| format!("dsh 页游标无效：{cursor}"))?;
            transcript
                .runs
                .iter()
                .position(|run| run.seq == at)
                .ok_or_else(|| format!("dsh 页游标已失效：{cursor}"))?
        }
        None => transcript.runs.len(),
    };
    let start = end.saturating_sub(take);
    let mut blocks = Vec::new();
    for run in &transcript.runs[start..end] {
        blocks.extend(run.blocks.iter().cloned());
    }
    let has_more = start > 0 && !blocks.is_empty();
    Ok(ConversationPage {
        blocks,
        has_more,
        next_cursor: has_more.then(|| transcript.runs[start].seq.to_string()),
        pi_settings: None,
    })
}

/// One turn per user message, with what the answers under it spent.
#[allow(dead_code)]
pub(crate) fn turns(root: &Path, id: &str) -> Result<Vec<TurnStat>, String> {
    Ok(transcript(root, id)?.turns.clone())
}

/// What the turns after `since_ms` wrote, for the speed of the turn the pane watched.
#[allow(dead_code)]
pub(crate) fn turn_tokens(root: &Path, id: &str, since_ms: i64) -> Result<TurnUsage, String> {
    let transcript = transcript(root, id)?;
    let relevant: Vec<&TurnStat> = transcript
        .turns
        .iter()
        .filter(|turn| turn.at_ms >= since_ms)
        .collect();
    Ok(TurnUsage {
        output: relevant.iter().map(|turn| turn.tokens).sum(),
        model: relevant.last().and_then(|turn| turn.model.clone()),
    })
}

/// The route-matched context figure. A route that does not match reports no window rather than a
/// wrong denominator, and a session with no selection at all reports nothing.
#[allow(dead_code)]
pub(crate) fn context(root: &Path, id: &str) -> Result<ContextUsage, String> {
    Ok(transcript(root, id)?.context.clone())
}

/// The session's background jobs, as the panel strip draws them.
#[allow(dead_code)]
pub(crate) fn panel(root: &Path, id: &str) -> Result<SessionPanel, String> {
    Ok(SessionPanel {
        jobs: transcript(root, id)?.jobs.clone(),
    })
}

/// The route and header facts the live adapter needs before it spawns anything.
// The live adapter is plan 2's (`dsh_chat.rs`); until it lands nothing outside the tests calls this,
// and `-D warnings` fails on that. Delete the allow when `dsh_open` and `dsh_state` call it.
#[allow(dead_code)]
pub(crate) fn route(root: &Path, id: &str) -> Result<Arc<Transcript>, String> {
    transcript(root, id)
}

/// One image block's bytes as a `data:` URL, read from the attachment store on demand.
///
/// The block id is `dsh:<seq>:<index>`; the attachment id inside it is the only thing that becomes
/// a path, and it is checked as 64 hex characters before anything is opened. A block that is not an
/// image of this session answers `None`, which the pane draws as a missing image rather than an
/// error.
#[allow(dead_code)]
pub(crate) fn image(
    attachments: &Path,
    root: &Path,
    id: &str,
    block_id: &str,
) -> Result<Option<String>, String> {
    let Some((seq, index)) = image_block(block_id) else {
        return Ok(None);
    };
    let log = log_for(root, id)?;
    let records = records(&log)?;
    let Some(record) = records.iter().find(|record| record.seq == seq) else {
        return Ok(None);
    };
    if record.kind != "user/message" {
        return Ok(None);
    }
    let Some(item) = record
        .data()
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items.get(index))
    else {
        return Ok(None);
    };
    if item.get("type").and_then(Value::as_str) != Some("image") {
        return Ok(None);
    }
    let attachment = &item["attachment"];
    let mime = attachment
        .get("mediaType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !super::conversation::image_mime(mime) {
        return Ok(None);
    }
    let reference = attachment
        .get("attachmentId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(hex) = reference.strip_prefix("sha256:") else {
        return Ok(None);
    };
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let object = attachments
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..]);
    // The store's own layout is the only path this builds, and it is proved inside the attachment
    // root before the file is opened: the id came from the log, not from this process.
    let canonical_root = std::fs::canonicalize(attachments).map_err(|error| {
        format!("无法解析 dsh 附件目录 {}：{error}", attachments.display())
    })?;
    let Ok(canonical) = std::fs::canonicalize(&object) else {
        return Ok(None);
    };
    if !canonical.starts_with(&canonical_root) {
        return Ok(None);
    }
    let Ok(bytes) = std::fs::read(&canonical) else {
        return Ok(None);
    };
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(Some(format!("data:{mime};base64,{encoded}")))
}

/// The `seq` and content index an image block id names.
#[allow(dead_code)]
fn image_block(block_id: &str) -> Option<(u64, usize)> {
    let rest = block_id.strip_prefix("dsh:")?;
    let (seq, index) = rest.split_once(':')?;
    Some((seq.parse().ok()?, index.parse().ok()?))
}

struct Cached {
    size: u64,
    modified_ms: u128,
    transcript: Arc<Transcript>,
}

fn cache() -> &'static Mutex<Vec<(String, Cached)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, Cached)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn modified_ms(metadata: &std::fs::Metadata) -> u128 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_millis())
}

/// The decoded transcript of one session, decoded again only when the log itself changed.
///
/// The pane polls the panel every four seconds while it is visible, and this machine's largest log
/// is 9.8 MB of zstd frames: decoding it per poll would be the pane's own cost. A dsh generation is
/// never rewritten, only appended to, so size and mtime are the whole fingerprint.
// `dead_code` only because the library build sees no caller yet: `route()` is the one cross-module
// entry point here, and plan 2 calls it - with its own `#[allow(dead_code)]` on `route`, that
// allow is what covers this function too, so the pair goes together when plan 2 wires `route`.
#[allow(dead_code)]
pub(crate) fn transcript(root: &Path, id: &str) -> Result<Arc<Transcript>, String> {
    let log = log_for(root, id)?;
    let metadata = std::fs::metadata(&log)
        .map_err(|error| format!("无法读取 dsh 会话 {}：{error}", log.display()))?;
    let stamp = (metadata.len(), modified_ms(&metadata));
    let key = log.to_string_lossy().to_string();
    {
        let cache = cache().lock().expect("dsh transcript cache");
        if let Some((_, entry)) = cache.iter().find(|(seen, _)| seen == &key) {
            if entry.size == stamp.0 && entry.modified_ms == stamp.1 {
                return Ok(Arc::clone(&entry.transcript));
            }
        }
    }
    let header = super::dsh::log_header(&log)
        .ok_or_else(|| format!("无法读取 dsh 会话 {id} 的记录头"))?;
    let transcript = Arc::new(fold(&header, &records(&log)?));
    let mut cache = cache().lock().expect("dsh transcript cache");
    cache.retain(|(seen, _)| seen != &key);
    cache.push((
        key,
        Cached {
            size: stamp.0,
            modified_ms: stamp.1,
            transcript: Arc::clone(&transcript),
        },
    ));
    // Newest first: the sessions the reader opened most recently are the ones that stay.
    let len = cache.len();
    if len > MAX_CACHED {
        cache.drain(..len - MAX_CACHED);
    }
    Ok(transcript)
}

/// The attachment store under one dsh home: `<home>/attachments/v1`.
// The `conversation_image` command reaches it in plan 2's task, through the live adapter's home
// lookup, so until then nothing outside the tests calls this one either. Delete the allow with the
// one on `route` when that command's dsh arm lands.
#[allow(dead_code)]
pub(crate) fn attachment_root(home: &Path) -> PathBuf {
    home.join("attachments").join("v1")
}

// Test-facing twins of the readers above: the tests below reach each reader through `*_at` rather
// than its own name. Test build only, and nothing outside this module's tests uses them: the readers
// they wrap are `pub(crate)` for the commands that land in Task 8, these are not.
#[cfg(test)]
fn page_at(root: &Path, id: &str, cursor: Option<&str>, limit: u32) -> Result<ConversationPage, String> {
    page(root, id, cursor, limit)
}

#[cfg(test)]
fn turns_at(root: &Path, id: &str) -> Result<Vec<TurnStat>, String> {
    turns(root, id)
}

#[cfg(test)]
fn turn_tokens_at(root: &Path, id: &str, since_ms: i64) -> Result<TurnUsage, String> {
    turn_tokens(root, id, since_ms)
}

#[cfg(test)]
fn context_at(root: &Path, id: &str) -> Result<ContextUsage, String> {
    context(root, id)
}

#[cfg(test)]
fn image_at(
    attachments: &Path,
    root: &Path,
    id: &str,
    block_id: &str,
) -> Result<Option<String>, String> {
    image(attachments, root, id, block_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn header(id: &str) -> Value {
        json!({
            "type": "session", "version": 4, "id": id, "cwd": "F:\\proj",
            "createdAt": 1_791_083_494_000i64, "isSeeded": false, "delegationDepth": 0,
        })
    }

    fn event(kind: &str, seq: u64, at_ms: i64, data: Value) -> Value {
        json!({ "type": kind, "seq": seq, "time": at_ms, "data": data })
    }

    /// Writes one log into a fresh store and hands back the store root and the session id.
    fn store(records: &[Value]) -> (tempfile::TempDir, PathBuf, String) {
        let root = tempfile::tempdir().expect("temp root");
        let directory = root.path().join("--proj--").join("encoded");
        std::fs::create_dir_all(&directory).expect("session dir");
        let mut bytes = Vec::new();
        for record in std::iter::once(&header("session-1")).chain(records.iter()) {
            let mut line = serde_json::to_string(record).expect("json");
            line.push('\n');
            bytes.extend(zstd::stream::encode_all(line.as_bytes(), 3).expect("frame"));
        }
        std::fs::write(directory.join("session.v4.jsonl.zstd"), bytes).expect("write log");
        let root_path = root.path().to_path_buf();
        (root, root_path, "session-1".to_string())
    }

    fn user(seq: u64, at_ms: i64, text: &str) -> Value {
        event("user/message", seq, at_ms, json!({
            "content": [{ "type": "text", "text": text }]
        }))
    }

    fn answer(seq: u64, at_ms: i64, model: &str, text: &str, output: u64) -> Value {
        event("assistant/message", seq, at_ms, json!({
            "message": {
                "role": "assistant",
                "id": "m-1",
                "source": { "kind": "model", "provider": "deepseek-account", "model": model },
                "content": [{ "type": "text", "text": text }],
            },
            "usage": { "inputTokens": 100, "outputTokens": output, "cacheReadTokens": 20,
                       "cacheWriteTokens": 0, "totalTokens": 120 + output },
        }))
    }

    #[test]
    fn reads_every_frame_of_a_multi_frame_log() {
        let (_root, root, id) = store(&[
            user(1, 1_791_083_552_809, "hello"),
            answer(3, 1_791_083_553_000, "deepseek-flash", "hi there", 7),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        let texts: Vec<&str> = transcript.runs.iter()
            .flat_map(|run| run.blocks.iter())
            .filter_map(|block| block.text.as_deref())
            .collect();
        assert_eq!(texts, vec!["hello", "hi there"]);
    }

    #[test]
    fn a_user_message_and_its_answer_are_one_run() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "one"),
            answer(2, 2_000, "deepseek-flash", "first", 5),
            user(3, 3_000, "two"),
            answer(4, 4_000, "deepseek-flash", "second", 6),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        assert_eq!(transcript.runs.len(), 2);
        assert_eq!(transcript.runs[0].seq, 1);
        assert_eq!(transcript.runs[1].seq, 3);
    }

    #[test]
    fn reasoning_is_a_block_and_a_tool_call_pairs_with_its_result() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "look"),
            event("assistant/message", 2, 2_000, json!({
                "message": {
                    "role": "assistant", "id": "m-1",
                    "source": { "kind": "model", "provider": "deepseek-account", "model": "deepseek-flash" },
                    "content": [
                        { "type": "reasoning", "text": "thinking" },
                        { "type": "tool-call", "id": "call-1", "name": "pwsh", "arguments": "{}" },
                    ],
                },
            })),
            event("tool/call", 3, 3_000, json!({
                "turn": 1, "step": 1, "callId": "call-1", "name": "pwsh",
                "arguments": "{\"command\":\"dir\"}",
            })),
            event("tool/result", 4, 4_000, json!({
                "turn": 1, "step": 1,
                "message": {
                    "role": "tool", "toolCallId": "call-1", "id": "m-2", "isError": false,
                    "content": [{ "type": "text", "text": "a.txt" }],
                },
            })),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        let blocks: Vec<&Block> = transcript.runs.iter().flat_map(|run| run.blocks.iter()).collect();
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert_eq!(blocks[1].kind, "reasoning");
        assert_eq!(blocks[1].text.as_deref(), Some("thinking"));
        let tool = blocks[2].tool.as_ref().expect("tool block");
        assert_eq!(tool.name, "pwsh");
        assert_eq!(tool.status, "completed");
        assert_eq!(tool.output.as_deref(), Some("a.txt"));
        assert!(tool.input.as_deref().is_some_and(|input| input.contains("dir")));
        // The `tool-call` item inside the assistant message is the same call, and is not drawn twice.
        assert_eq!(blocks.iter().filter(|block| block.kind == "tool").count(), 1);
    }

    #[test]
    fn a_failed_tool_result_is_an_error_status() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "run"),
            event("tool/call", 2, 2_000, json!({ "callId": "c", "name": "pwsh", "arguments": "{}" })),
            event("tool/result", 3, 3_000, json!({
                "message": { "role": "tool", "toolCallId": "c", "isError": true,
                             "content": [{ "type": "text", "text": "boom" }] },
            })),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        let tool = transcript.runs[0].blocks.last().and_then(|block| block.tool.as_ref()).expect("tool");
        assert_eq!(tool.status, "error");
        assert_eq!(tool.output.as_deref(), Some("boom"));
    }

    #[test]
    fn a_tool_call_with_no_result_stays_pending() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "run"),
            event("tool/call", 2, 2_000, json!({ "callId": "c", "name": "pwsh", "arguments": "{}" })),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        let tool = transcript.runs[0].blocks.last().and_then(|block| block.tool.as_ref()).expect("tool");
        assert_eq!(tool.status, "pending");
    }

    #[test]
    fn an_answer_before_any_user_message_still_opens_a_run() {
        // `current_run` opens a run when there is none: a log whose first records are an answer (a
        // session resumed from a prefix, or a log read from a point the reader did not expect) must
        // not lose its blocks, and the run's `seq` is the record that opened it.
        let (_root, root, id) = store(&[
            answer(2, 2_000, "deepseek-flash", "orphan", 4),
            user(3, 3_000, "then me"),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        assert_eq!(transcript.runs.len(), 2, "{:?}", transcript.runs.len());
        assert_eq!(transcript.runs[0].seq, 2);
        assert_eq!(transcript.runs[0].blocks[0].text.as_deref(), Some("orphan"));
        assert_eq!(transcript.runs[1].seq, 3);
        assert_eq!(transcript.runs[1].blocks[0].text.as_deref(), Some("then me"));
    }

    #[test]
    fn a_torn_final_frame_keeps_the_records_before_it() {
        let (root, path, id) = store(&[
            user(1, 1_000, "hello"),
            answer(2, 2_000, "deepseek-flash", "hi", 3),
        ]);
        let log = path.join("--proj--").join("encoded").join("session.v4.jsonl.zstd");
        let mut bytes = std::fs::read(&log).expect("read");
        // Half a frame: what a read lands on while dsh is appending.
        bytes.extend(&[0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58, 0x11, 0x00, 0x00]);
        std::fs::write(&log, bytes).expect("rewrite");
        let transcript = transcript(root.path(), &id).expect("transcript");
        assert_eq!(transcript.runs.len(), 1);
        assert_eq!(transcript.runs[0].blocks.len(), 2);
    }

    #[test]
    fn pages_backwards_by_run_and_hands_the_next_cursor() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "one"),
            answer(2, 2_000, "deepseek-flash", "a", 1),
            user(3, 3_000, "two"),
            answer(4, 4_000, "deepseek-flash", "b", 1),
            user(5, 5_000, "three"),
            answer(6, 6_000, "deepseek-flash", "c", 1),
        ]);
        let newest = page_at(&root, &id, None, 2).expect("page");
        assert_eq!(newest.blocks.len(), 4, "{:?}", newest.blocks);
        assert!(newest.has_more);
        let cursor = newest.next_cursor.clone().expect("cursor");
        let older = page_at(&root, &id, Some(&cursor), 2).expect("older page");
        assert_eq!(older.blocks.len(), 2);
        assert!(!older.has_more);
        assert!(older.next_cursor.is_none());
        assert_eq!(older.blocks[0].text.as_deref(), Some("one"));
    }

    #[test]
    fn a_stale_cursor_is_refused_rather_than_guessed() {
        let (_root, root, id) = store(&[user(1, 1_000, "one")]);
        let error = page_at(&root, &id, Some("9999"), 10).expect_err("refused");
        assert!(error.contains("9999"), "{error}");
    }

    #[test]
    fn context_pairs_a_usage_only_with_its_own_route() {
        // A dsh answer's route is read from `data.message.source.{provider, model}` (the shape
        // `usage.rs`'s own dsh test uses), not from the model alone, so the answer has to carry both
        // to be paired with the selection above it.
        let routed = |seq: u64, at_ms: i64, provider: &str, model: &str, output: u64| {
            event("assistant/message", seq, at_ms, json!({
                "message": {
                    "role": "assistant",
                    "id": "m-1",
                    "source": { "kind": "model", "provider": provider, "model": model },
                    "content": [{ "type": "text", "text": "hello" }],
                },
                "usage": { "inputTokens": 100, "outputTokens": output, "cacheReadTokens": 20,
                           "cacheWriteTokens": 0, "totalTokens": 120 + output },
            }))
        };
        let (_root, root, id) = store(&[
            event("model/selection", 1, 1_000, json!({ "provider": "p1", "model": "m1" })),
            event("request/context", 2, 2_000, json!({
                "provider": "p1", "model": "m1", "contextWindow": 1_000_000,
            })),
            routed(3, 3_000, "p1", "m1", 5),
            // A newer selection on another route; its own answer keeps the window it ran against.
            event("model/selection", 4, 4_000, json!({ "provider": "p2", "model": "m2" })),
            routed(5, 5_000, "p2", "m2", 5),
            // A context record on the first route that is not the newest selection's is not paired
            // with the usage: the window and the figure belong to the same route.
            event("request/context", 6, 6_000, json!({
                "provider": "p1", "model": "m1", "contextWindow": 128_000,
            })),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        // The newest usage on the selection's own route: `window` and `model` as above, and the
        // occupancy of the prompt that ran against it. The record on `p1` after the switch neither
        // sets the window nor takes the model name off it.
        assert_eq!(transcript.context.window, Some(1_000_000));
        assert_eq!(transcript.context.used, 120);
        assert_eq!(transcript.context.model.as_deref(), Some("m2"));
    }

    #[test]
    fn a_session_on_another_route_reports_no_ring() {
        let (_root, root, id) = store(&[
            event("model/selection", 1, 1_000, json!({ "provider": "p1", "model": "m1" })),
            answer(2, 2_000, "m-other", "hello", 5),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        assert_eq!(transcript.context.window, None);
        assert_eq!(transcript.context.used, 0);
    }

    #[test]
    fn jobs_are_running_until_settled_and_carry_no_cancel_control() {
        let (_root, root, id) = store(&[
            event("job/registered", 1, 1_000, json!({
                "jobId": "pwsh-1", "owner": "session-1", "kind": "pwsh",
                "label": "Get-ChildItem", "startedAt": 1_000,
            })),
            event("job/registered", 2, 2_000, json!({
                "jobId": "pwsh-2", "owner": "session-1", "kind": "pwsh",
                "label": "dotnet build", "startedAt": 2_000,
            })),
            event("job/settled", 3, 3_000, json!({
                "jobId": "pwsh-1", "status": "completed", "finishedAt": 3_000,
            })),
        ]);
        let transcript = transcript(&root, &id).expect("transcript");
        let running = transcript.jobs.iter().find(|job| job.id == "pwsh-2").expect("running job");
        assert_eq!(running.status, "running");
        let settled = transcript.jobs.iter().find(|job| job.id == "pwsh-1").expect("settled job");
        assert_eq!(settled.status, "completed");
        assert!(transcript.jobs.iter().all(|job| job.cancel.is_none()));
        assert_eq!(settled.title, "Get-ChildItem");
    }

    #[test]
    fn turns_fold_one_entry_per_user_message() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "one"),
            answer(2, 2_500, "deepseek-flash", "a", 30),
            answer(3, 4_000, "deepseek-flash", "b", 20),
            user(4, 10_000, "two"),
            answer(5, 11_000, "deepseek-flash", "c", 7),
        ]);
        let turns = turns_at(&root, &id).expect("turns");
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].tokens, 50);
        assert_eq!(turns[0].ms, 3_000);
        assert_eq!(turns[0].model.as_deref(), Some("deepseek-flash"));
        // dsh records no writing window, so there is no active figure to divide by.
        assert_eq!(turns[0].active_ms, None);
        assert_eq!(turns[1].tokens, 7);
    }

    #[test]
    fn turn_tokens_counts_the_turns_after_a_stamp() {
        let (_root, root, id) = store(&[
            user(1, 1_000, "one"),
            answer(2, 2_000, "deepseek-flash", "a", 30),
            user(3, 10_000, "two"),
            answer(4, 11_000, "deepseek-flash", "b", 7),
        ]);
        let usage = turn_tokens_at(&root, &id, 9_000).expect("usage");
        assert_eq!(usage.output, 7);
        assert_eq!(usage.model.as_deref(), Some("deepseek-flash"));
    }

    #[test]
    fn the_prompt_occupancy_is_input_plus_cache_read_and_not_the_total() {
        // `answer()` writes input 100, cacheRead 20, output = the argument, total 120 + output.
        // `totalTokens` includes the answer and is not what the window holds.
        let (_root, root, id) = store(&[
            event("model/selection", 1, 500, json!({ "provider": "deepseek-account", "model": "deepseek-flash" })),
            event("request/context", 2, 900, json!({
                "provider": "deepseek-account", "model": "deepseek-flash", "contextWindow": 1_000_000,
            })),
            user(3, 1_000, "one"),
            answer(4, 2_000, "deepseek-flash", "a", 7),
        ]);
        let context = context_at(&root, &id).expect("context");
        assert_eq!(context.used, 120);
        assert_eq!(context.window, Some(1_000_000));
    }

    #[test]
    fn a_context_record_on_another_route_does_not_set_the_window() {
        // The real large session on this machine has exactly this shape: a newest selection on one
        // route and a newest `request/context` on another. Pairing by recency shows the wrong
        // denominator.
        let (_root, root, id) = store(&[
            event("model/selection", 1, 500, json!({ "provider": "p2", "model": "m2" })),
            event("request/context", 2, 900, json!({
                "provider": "p1", "model": "m1", "contextWindow": 128_000,
            })),
            user(3, 1_000, "one"),
            answer(4, 2_000, "m2", "a", 7),
        ]);
        let context = context_at(&root, &id).expect("context");
        assert_eq!(context.window, None);
        assert_eq!(context.used, 0);
    }

    #[test]
    fn one_overlong_message_is_clamped_without_splitting_a_character() {
        let long = "好".repeat(MAX_TEXT); // 3 bytes each, well past MAX_TEXT bytes
        let (_root, root, id) = store(&[
            user(1, 1_000, &long),
        ]);
        let page = page_at(&root, &id, None, 10).expect("page");
        let text = page.blocks[0].text.as_deref().expect("text");
        assert!(text.len() < long.len(), "{}", text.len());
        assert!(text.ends_with('\u{2026}'), "{}", &text[text.len() - 8..]);
    }

    #[test]
    fn a_subagent_header_and_its_route_are_reported() {
        let root = tempfile::tempdir().expect("temp root");
        let directory = root.path().join("--proj--").join("encoded");
        std::fs::create_dir_all(&directory).expect("session dir");
        let mut subagent = header("session-1");
        subagent["origin"] = json!("subagent");
        subagent["agentPreset"] = json!("standard");
        let mut bytes = Vec::new();
        for record in [
            subagent,
            event("model/selection", 1, 1_000, json!({
                "provider": "deepseek-account", "model": "deepseek-flash",
                "reasoningEffort": "high",
            })),
            event("permission/preset", 2, 2_000, json!({ "preset": "workspace-write" })),
        ] {
            let mut line = serde_json::to_string(&record).expect("json");
            line.push('\n');
            bytes.extend(zstd::stream::encode_all(line.as_bytes(), 3).expect("frame"));
        }
        std::fs::write(directory.join("session.v4.jsonl.zstd"), bytes).expect("write");
        let transcript = transcript(root.path(), "session-1").expect("transcript");
        assert_eq!(transcript.origin.as_deref(), Some("subagent"));
        assert_eq!(transcript.agent_preset.as_deref(), Some("standard"));
        assert_eq!(transcript.permission.as_deref(), Some("workspace-write"));
        let route = transcript.route.clone().expect("route");
        assert_eq!(route.provider, "deepseek-account");
        assert_eq!(route.model, "deepseek-flash");
        assert_eq!(route.effort.as_deref(), Some("high"));
        assert_eq!(transcript.cwd.as_deref(), Some("F:\\proj"));
    }

    #[test]
    fn the_cache_is_dropped_when_the_log_grows() {
        let (root, path, id) = store(&[user(1, 1_000, "one")]);
        let first = transcript(root.path(), &id).expect("first");
        assert_eq!(first.runs.len(), 1);
        let log = path.join("--proj--").join("encoded").join("session.v4.jsonl.zstd");
        let mut bytes = std::fs::read(&log).expect("read");
        // One record, so `let` rather than the `for` this was written as: `clippy::single_element_loop`
        // is a `-D warnings` gate here.
        let record = user(2, 2_000, "two");
        let mut line = serde_json::to_string(&record).expect("json");
        line.push('\n');
        bytes.extend(zstd::stream::encode_all(line.as_bytes(), 3).expect("frame"));
        std::fs::write(&log, bytes).expect("append");
        let second = transcript(root.path(), &id).expect("second");
        assert_eq!(second.runs.len(), 2);
    }

    #[test]
    fn an_image_block_resolves_its_attachment_and_refuses_a_malformed_one() {
        let home = tempfile::tempdir().expect("temp home");
        let root = home.path().join("sessions");
        let directory = root.join("--proj--").join("encoded");
        std::fs::create_dir_all(&directory).expect("session dir");
        // The object store is keyed by the digest's own hex: `<home>/attachments/v1/objects/<2>/<64>`.
        let digest = "ab".to_string() + &"cd".repeat(31);
        let objects = home.path().join("attachments").join("v1").join("objects").join("ab");
        std::fs::create_dir_all(&objects).expect("objects dir");
        std::fs::write(objects.join(&digest[2..]), b"\x89PNG\r\n\x1a\nrest").expect("object");
        let mut bytes = Vec::new();
        for record in [
            header("session-1"),
            event("user/message", 1, 1_000, json!({
                "content": [
                    { "type": "text", "text": "look" },
                    { "type": "image", "attachment": {
                        "attachmentId": format!("sha256:{digest}"),
                        "mediaType": "image/png", "bytes": 12, "name": "shot.png",
                    }},
                ],
            })),
        ] {
            let mut line = serde_json::to_string(&record).expect("json");
            line.push('\n');
            bytes.extend(zstd::stream::encode_all(line.as_bytes(), 3).expect("frame"));
        }
        std::fs::write(directory.join("session.v4.jsonl.zstd"), bytes).expect("write");
        let url = image_at(&home.path().join("attachments").join("v1"), &root, "session-1", "dsh:1:1")
            .expect("read")
            .expect("an image");
        assert!(url.starts_with("data:image/png;base64,"), "{url}");
        // An id that is not one of this session's image blocks reads nothing.
        assert!(image_at(&home.path().join("attachments").join("v1"), &root, "session-1", "dsh:1:0")
            .expect("read")
            .is_none());
        assert!(image_at(&home.path().join("attachments").join("v1"), &root, "session-1", "nonsense")
            .expect("read")
            .is_none());
    }
}
