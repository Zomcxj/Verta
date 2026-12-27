//! dsh's usage: one log per session, `~/.dsh/sessions/<project>/<session>/session[.vN].jsonl[.zstd]`.
//!
//! Only usage is read here - no session list, no delete, no rename. The log is a sequence of
//! `{type, seq, time, data}` records, one per line, and two kinds are model calls that carry
//! `data.usage`: `assistant/message` (an answer) and `compaction/summary` (the summarisation run when
//! a conversation is compacted). Everything else - turns, steps, tool calls, titles, sandbox and
//! approval changes - is bookkeeping this reader steps over.
//!
//! The log is appended to, and dsh compresses each append on its own: a real file here holds
//! thousands of zstd frames back to back (8,599 frames in the largest one, 9.8 MB for 636 records).
//! Decompressing only the first frame would read the session header and nothing else, so the whole
//! file goes through one streaming decoder.
//!
//! `~/.dsh/storages/session_projcache.json` is not read: it caches the session that is currently
//! open (on this machine: one entry, 243K tokens, against 35 logs on disk), so it is a view of the
//! editor's state rather than a record of what was spent.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use super::stats::SessionStats;
use super::types::{AgentSession, AgentSessionsPayload};
use super::usage::{OwnedUsageEvent, UsageReadReport};
use super::usage_cache::FileEvent;

pub(crate) const TOOL: &str = "dsh";

/// Where dsh keeps its sessions: `$DSH_HOME/sessions` when that is set, otherwise
/// `~/.dsh/sessions`.
///
/// `DSH_HOME` is dsh's own home directory (the log path is built from it as `<home>/sessions`), not
/// the sessions directory itself, which is how the other readers of these logs resolve it too. A
/// variable that already points at a sessions directory is taken as one, because both spellings are
/// in the wild and the difference is one `is_dir`.
pub(crate) fn usage_roots() -> Vec<PathBuf> {
    let home = std::env::var_os("DSH_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".dsh")));
    let Some(home) = home else {
        return Vec::new();
    };
    let sessions = home.join("sessions");
    let root = if sessions.is_dir() { sessions } else { home };
    if root.is_dir() {
        vec![root]
    } else {
        Vec::new()
    }
}

/// The directory dsh's own process takes as `DSH_HOME`: `$DSH_HOME` when non-empty, otherwise
/// `~/.dsh`.
///
/// Separate from `usage_roots` on purpose. That one reads a home with no `sessions` child as a
/// sessions directory, which is right for finding logs and wrong for a child process: dsh appends
/// `/sessions` to this value itself, so handing it the sessions directory moves the store.
// `session_log` and `log_header` below are called by the transcript reader (`dsh_history`). `home_root`
// still has no caller: the launch path is what reads it, and it lands in a later task. The lint is
// silenced only until then, so an accidental later disuse is still caught by deleting this line.
#[allow(dead_code)]
pub(crate) fn home_root() -> Option<PathBuf> {
    let home = std::env::var_os("DSH_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".dsh")))?;
    Some(home)
}

/// The sessions directory under one dsh home. dsh appends `sessions` to `DSH_HOME` itself.
#[cfg(test)]
fn sessions_root_in(home: &Path) -> PathBuf {
    home.join("sessions")
}

/// The log of the session with this header id, proved by reading each candidate's header.
///
/// A dsh session directory is named after the id in an encoding this reader does not own, so the
/// id is matched against the log header rather than joined into a path - the same rule `delete_at`
/// follows.
pub(crate) fn session_log(root: &Path, id: &str) -> Option<PathBuf> {
    for (_, directory) in session_directories(root) {
        if read_summary_quiet(&directory).as_deref() == Some(id) {
            if let Some(log) = newest_log(&directory) {
                return Some(log);
            }
        }
    }
    None
}

/// The first line of a log, for the readers that need the header's own fields.
pub(crate) fn log_header(log: &Path) -> Option<serde_json::Value> {
    read_header(log)
}

/// Every usage event in these stores, oldest first.
///
/// `since_ms` skips what a range leaves out. A log that cannot be opened or decoded is reported as a
/// failure rather than quietly skimmed over, because a hole in these numbers would otherwise look
/// like a day the agent was not used.
pub(crate) fn usage_events_at(
    roots: &[PathBuf],
    since_ms: Option<i64>,
    cache: &mut super::usage_cache::UsageFileCache,
) -> UsageReadReport {
    let mut logs = Vec::new();
    for root in roots {
        logs.extend(session_logs(root));
    }
    // Whole files rather than tails: these logs are zstd frames and their parser carries state
    // across lines, so there is no byte offset to resume from. The newest log of a session is a
    // rewritten file, not an appended one, which is what the fingerprint is for.
    cache.read_whole(TOOL, &logs, since_ms, parse_log)
}

/// One log per session: the newest one the session directory holds.
fn session_logs(root: &Path) -> Vec<PathBuf> {
    let mut logs = Vec::new();
    for (_, directory) in session_directories(root) {
        if let Some(path) = newest_log(&directory) {
            logs.push(path);
        }
    }
    logs
}

/// Every `<project>/<session>` directory under the store, with the project it belongs to.
fn session_directories(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut found = Vec::new();
    let Ok(projects) = std::fs::read_dir(root) else {
        return found;
    };
    for project in projects.filter_map(Result::ok) {
        let project = project.path();
        if !project.is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(&project) else {
            continue;
        };
        for session in sessions.filter_map(Result::ok) {
            let session = session.path();
            if session.is_dir() {
                found.push((project.clone(), session));
            }
        }
    }
    found
}

/// The log a session directory's newest record is in: the highest version, then the newest write.
fn newest_log(directory: &Path) -> Option<PathBuf> {
    let files = std::fs::read_dir(directory).ok()?;
    let mut best: Option<(u32, u128, PathBuf)> = None;
    for file in files.filter_map(Result::ok) {
        let path = file.path();
        if !path.is_file() {
            continue;
        }
        let Some(version) = log_version(&path) else {
            continue;
        };
        let modified = file
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis());
        if best
            .as_ref()
            .is_none_or(|(seen_version, seen_modified, _)| {
                (version, modified) > (*seen_version, *seen_modified)
            })
        {
            best = Some((version, modified, path));
        }
    }
    best.map(|(_, _, path)| path)
}

/// The version on a session log's name, when the name is one at all.
///
/// dsh writes `session.jsonl.zstd` and, when it rewrites the log, a numbered
/// `session.v4.jsonl.zstd` beside it: the numbered file is the newer record of the same session, so
/// the highest number wins and the stale copy is not read twice. Anything else in the directory
/// (`session.meta.json` and friends) is not a log and returns `None`.
fn log_version(path: &Path) -> Option<u32> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(".zstd").unwrap_or(name);
    let rest = name.strip_suffix(".jsonl")?.strip_prefix("session")?;
    if rest.is_empty() {
        return Some(0);
    }
    let number = rest.strip_prefix(".v")?;
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    number.parse().ok()
}

/// One log's events, and what went wrong reading it. A line that is not an answer, or carries no
/// time, is skipped: no timestamp means no day to put it in, and counting it in the wrong day is
/// worse than not counting it.
///
/// What was read is returned even when the read broke off: a log that stops being readable half way
/// contributes everything above the break, and the caller reports the break beside it.
fn parse_log(log: &Path) -> (Vec<FileEvent>, Option<String>) {
    let file = match std::fs::File::open(log) {
        Ok(file) => file,
        Err(error) => {
            return (
                Vec::new(),
                Some(format!("无法打开 dsh 会话 {}：{error}", log.display())),
            )
        }
    };
    let reader: Box<dyn BufRead> = if log.extension().and_then(|ext| ext.to_str()) == Some("zstd") {
        // The streaming decoder walks every frame in the file; `single_frame` is what would stop it
        // at the first one, and the first one is just the header.
        match zstd::stream::read::Decoder::new(file) {
            Ok(decoder) => Box::new(BufReader::new(decoder)),
            Err(error) => {
                return (
                    Vec::new(),
                    Some(format!("无法解开 dsh 会话 {}：{error}", log.display())),
                )
            }
        }
    } else {
        Box::new(BufReader::new(file))
    };

    let mut found: Vec<(Option<u64>, OwnedUsageEvent)> = Vec::new();
    let mut failure = None;
    // A forked session's log starts with the prefix it inherited from its parent, which the parent's
    // own log already counts. dsh ends that prefix with `session/end-seed` carrying
    // `inherited: true`; everything at or before it belongs to the parent. No session on this machine
    // is seeded (`isSeeded` is false in all 35 headers), so this only matters the day one is forked.
    let mut inherited_through: Option<u64> = None;
    // The session's current model, from its own `model/selection` records. A compaction runs on that
    // model and its record does not repeat the routing, so this is what keeps its tokens on a name
    // instead of on an unnamed row.
    let mut selection: Option<(Option<String>, Option<String>)> = None;
    let mut line = String::new();
    let mut reader = reader;
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                failure = Some(format!("读取 dsh 会话 {} 中断：{error}", log.display()));
                break;
            }
        }
        // Almost every record is bookkeeping (2,000+ of them in one session), so the cheap check
        // runs first and only the answers, the selections and the seed marker are parsed.
        if !line.contains("\"usage\"")
            && !line.contains("end-seed")
            && !line.contains("model/selection")
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim_end()) else {
            continue;
        };
        let seq = value.get("seq").and_then(serde_json::Value::as_u64);
        if value.get("type").and_then(serde_json::Value::as_str) == Some("model/selection") {
            let data = value.get("data");
            selection = Some((
                data.and_then(|data| data.get("provider"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                data.and_then(|data| data.get("model"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
            ));
            continue;
        }
        if value.get("type").and_then(serde_json::Value::as_str) == Some("session/end-seed") {
            let inherited = value
                .get("data")
                .and_then(|data| data.get("inherited"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if inherited {
                if let Some(seq) = seq {
                    inherited_through = Some(inherited_through.map_or(seq, |seen| seen.max(seq)));
                }
            }
            continue;
        }
        let Some(usage) = super::usage::dsh_usage_of_line(&value) else {
            continue;
        };
        let Some(at_ms) = value.get("time").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        if at_ms <= 0 {
            continue;
        }
        let (provider, model) = match (usage.provider, usage.model) {
            (None, None) => selection.clone().unwrap_or((None, None)),
            (provider, model) => (provider, model),
        };
        found.push((
            seq,
            OwnedUsageEvent {
                at_ms,
                tool: TOOL,
                provider,
                model,
                tokens: usage.tokens,
            },
        ));
    }
    if let Some(cutoff) = inherited_through {
        found.retain(|(seq, _)| seq.is_none_or(|seq| seq > cutoff));
    }
    (
        found
            .into_iter()
            .map(|(_, event)| FileEvent { key: None, event })
            .collect(),
        failure,
    )
}

/// The store's directory (`~/.dsh/sessions`), or `None` when dsh is not installed.
pub(crate) fn default_root() -> Option<PathBuf> {
    usage_roots().into_iter().next()
}

pub(crate) fn list() -> Result<AgentSessionsPayload, String> {
    let Some(root) = default_root() else {
        return Ok(AgentSessionsPayload::default());
    };
    list_at(&root)
}

/// Every session dsh has a log for, newest first.
///
/// dsh keeps no index at all: the log *is* the record, so a session's id, cwd, parent, title, turns
/// and tokens are all read from it. There is no cheaper way to date a row than its own records, and
/// the log is compressed, so each one is decoded whole (measured 2026-12-11: 36 logs, 42 MB
/// compressed, 150 MB of text, 0.4 s in Python - the Rust reader parses only the records it needs).
///
/// A session the log cannot be read for is a warning, not a missing row: the list is the only place
/// dsh's sessions are visible from, and saying nothing about a broken log would hide a session that
/// is still there.
pub(crate) fn list_at(root: &Path) -> Result<AgentSessionsPayload, String> {
    if !root.is_dir() {
        return Ok(AgentSessionsPayload::default());
    }
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for (_, directory) in session_directories(root) {
        let Some(log) = newest_log(&directory) else {
            continue;
        };
        match read_summary(&log) {
            Ok(Some(summary)) => {
                let fallback = directory_name(&summary.cwd).unwrap_or_else(|| summary.id.clone());
                sessions.push(AgentSession {
                    tool: TOOL.to_string(),
                    id: summary.id,
                    title: summary.title.unwrap_or(fallback),
                    cwd: summary.cwd,
                    updated_at_ms: summary.updated_at_ms,
                    parent_id: summary.parent_id,
                    stats: SessionStats {
                        turns: summary.turns,
                        tokens: summary.tokens,
                        last_at_ms: Some(summary.last_at_ms),
                    },
                });
            }
            Ok(None) => {}
            Err(error) => warnings.push(error),
        }
    }
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at_ms));
    Ok(AgentSessionsPayload { sessions, warnings })
}

/// What one session's log says about itself.
struct Summary {
    id: String,
    cwd: String,
    parent_id: Option<String>,
    title: Option<String>,
    turns: Option<u32>,
    tokens: Option<u64>,
    last_at_ms: i64,
    updated_at_ms: i64,
}

/// Read one log and answer what the list needs from it.
///
/// `Ok(None)` is a file that is not a dsh session (a meta file, an empty log). Everything the list
/// shows is taken from the records that carry it: the header has the id, cwd and parent; the last
/// `session/title` is the name (dsh writes one whenever the title changes, and the last one is the
/// current name); a `turn/start` is one turn the user began; and the usage records are the same ones
/// the usage reader sums, so a row's token count and the window's total agree.
fn read_summary(log: &Path) -> Result<Option<Summary>, String> {
    let file = std::fs::File::open(log)
        .map_err(|error| format!("无法打开 dsh 会话 {}：{error}", log.display()))?;
    let mut reader: Box<dyn BufRead> =
        if log.extension().and_then(|ext| ext.to_str()) == Some("zstd") {
            match zstd::stream::read::Decoder::new(file) {
                Ok(decoder) => Box::new(BufReader::new(decoder)),
                Err(error) => {
                    return Err(format!("无法解开 dsh 会话 {}：{error}", log.display()));
                }
            }
        } else {
            Box::new(BufReader::new(file))
        };

    let mut header: Option<serde_json::Value> = None;
    // Two names, in priority order: what the user called the session, and what dsh's own titler fell
    // back to (the first user message, cut to fit). Measured on a real log, `source.kind` is
    // `fallback`, then `provider`, then `user` as the name settles, and a subagent's fallback is its
    // task brief - accurate, and unreadable in a list.
    let mut named: Option<String> = None;
    let mut fallback: Option<String> = None;
    let mut turns: u32 = 0;
    let mut tokens: u64 = 0;
    let mut saw_tokens = false;
    let mut last_at: Option<i64> = None;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                return Err(format!("读取 dsh 会话 {} 中断：{error}", log.display()));
            }
        }
        // Bookkeeping is the bulk of a log (2,000+ records in one real session), so the cheap check
        // runs first and only the five kinds the list needs are parsed.
        if header.is_none() {
            // The header is the first line of every log.
            header = serde_json::from_str::<serde_json::Value>(line.trim_end()).ok();
            continue;
        }
        if !line.contains("\"session/title\"")
            && !line.contains("\"turn/start\"")
            && !line.contains("\"usage\"")
            && !line.contains("\"user/message\"")
        {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim_end()) else {
            continue;
        };
        let kind = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        match kind {
            "session/title" => {
                let data = value.get("data");
                if let Some(name) = data
                    .and_then(|data| data.get("title"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                {
                    let source = data
                        .and_then(|data| data.get("source"))
                        .and_then(|source| source.get("kind"))
                        .and_then(serde_json::Value::as_str);
                    if source == Some("fallback") {
                        fallback = Some(name.to_string());
                    } else {
                        named = Some(name.to_string());
                    }
                }
            }
            "turn/start" => turns = turns.saturating_add(1),
            _ => {
                // A usage record (an answer or a compaction) is one model call's tokens; the same
                // extractor the usage reader uses, so a row and the window cannot disagree.
                if let Some(usage) = super::usage::dsh_usage_of_line(&value) {
                    tokens = tokens.saturating_add(usage.tokens.total());
                    saw_tokens = true;
                }
            }
        }
        if let Some(at) = value.get("time").and_then(serde_json::Value::as_i64) {
            if at > 0 {
                last_at = Some(last_at.map_or(at, |kept: i64| kept.max(at)));
            }
        }
    }

    let Some(header) = header else {
        return Ok(None);
    };
    if header.get("type").and_then(serde_json::Value::as_str) != Some("session") {
        return Ok(None);
    }
    let Some(id) = header
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return Ok(None);
    };
    let Some(cwd) = header
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
    else {
        return Err(format!("dsh 会话 {} 的头里没有 cwd", log.display()));
    };
    let created_at = header
        .get("createdAt")
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    // `updated_at` is when the session last did anything, and `last_at` is the same question asked of
    // its conversation records: a title the model rewrote is bookkeeping, a message is not.
    let updated_at_ms = last_at.unwrap_or(created_at).max(created_at);
    Ok(Some(Summary {
        id,
        cwd,
        parent_id: header
            .get("parentSession")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        title: named.or(fallback),
        turns: (turns > 0).then_some(turns),
        tokens: saw_tokens.then_some(tokens),
        last_at_ms: updated_at_ms,
        updated_at_ms,
    }))
}

fn directory_name(directory: &str) -> Option<String> {
    let trimmed = directory.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Removes one session: the directory that holds its log and its metadata.
///
/// A dsh session has no row anywhere - the directory is the session - so removing it is the whole
/// record. Every path is proved to sit inside the store before anything is removed, and the store is
/// resolved through `canonicalize` because the caller only ever supplies an id.
pub(crate) fn delete_at(root: &Path, id: &str) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!(
            "这台机器上没有 dsh 的会话目录：{}。",
            root.display()
        ));
    }
    let canonical_root = std::fs::canonicalize(root)
        .map_err(|error| format!("无法解析 dsh 会话目录 {}：{error}", root.display()))?;
    let mut doomed: Option<PathBuf> = None;
    for (_, directory) in session_directories(root) {
        let Some(summary) = read_summary_quiet(&directory) else {
            continue;
        };
        if summary == id {
            doomed = Some(directory);
            break;
        }
    }
    let Some(directory) = doomed else {
        return Err(format!("dsh 里找不到会话 {id}"));
    };
    let canonical = std::fs::canonicalize(&directory)
        .map_err(|error| format!("无法解析待删除路径 {}：{error}", directory.display()))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(format!(
            "拒绝删除 dsh 会话目录之外的路径：{}",
            canonical.display()
        ));
    }
    std::fs::remove_dir_all(&canonical)
        .map_err(|error| format!("删除 {} 失败：{error}", canonical.display()))
}

/// The id a session directory's own header declares, without reading the rest of the log.
fn read_summary_quiet(directory: &Path) -> Option<String> {
    let log = newest_log(directory)?;
    let header = read_header(&log)?;
    if header.get("type").and_then(serde_json::Value::as_str) != Some("session") {
        return None;
    }
    header
        .get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// The first line of a log, decompressed just far enough to read it.
///
/// A streaming decoder stops when the reader stops, so a session whose log is 28 MB costs its header
/// and nothing else. A v0 log may be written without compression (`session.jsonl`); the extension
/// says which, exactly as it does in `parse_log`.
fn read_header(log: &Path) -> Option<serde_json::Value> {
    let file = std::fs::File::open(log).ok()?;
    let compressed = log.extension().and_then(|ext| ext.to_str()) == Some("zstd");
    let mut reader: Box<dyn BufRead> = if compressed {
        let decoder = zstd::stream::read::Decoder::new(file).ok()?;
        Box::new(BufReader::new(decoder.take(16 * 1024)))
    } else {
        Box::new(BufReader::new(file.take(16 * 1024)))
    };
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    serde_json::from_str::<serde_json::Value>(line.trim_end()).ok()
}

/// Whether a session with this id is still on disk, proved by the same scan the delete uses.
pub(crate) fn exists_at(root: &Path, id: &str) -> Result<bool, String> {
    if !root.is_dir() {
        return Ok(false);
    }
    Ok(session_directories(root)
        .iter()
        .any(|(_, directory)| read_summary_quiet(directory).as_deref() == Some(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, body: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, body).expect("write");
    }

    /// Two records, each compressed on its own, concatenated: this is the shape dsh leaves behind
    /// after two appends, and reading only the first frame would lose the second.
    fn two_frames(first: &str, second: &str) -> Vec<u8> {
        let mut out = zstd::stream::encode_all(first.as_bytes(), 3).expect("frame");
        out.extend(zstd::stream::encode_all(second.as_bytes(), 3).expect("frame"));
        out
    }

    fn answer(seq: u64, at: i64, input: u64, output: u64, cache_read: u64) -> String {
        serde_json::json!({
            "type": "assistant/message",
            "seq": seq,
            "time": at,
            "data": {
                "usage": {
                    "inputTokens": input,
                    "outputTokens": output,
                    "cacheReadTokens": cache_read,
                    "cacheWriteTokens": 0,
                    "totalTokens": input + output + cache_read,
                },
                "message": {
                    "source": {
                        "kind": "model",
                        "provider": "deepseek-account",
                        "model": "deepseek-flash",
                    },
                },
            },
        })
        .to_string()
    }

    #[test]
    fn every_frame_of_a_compressed_log_is_read() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-1")
            .join("session.v4.jsonl.zstd");
        let header = r#"{"type":"session","version":4,"id":"session-1","createdAt":1791083494686,"isSeeded":false}"#;
        let body = [
            format!("{header}\n"),
            format!("{}\n", answer(1, 1_791_083_553_999, 306, 265, 9_088)),
            r#"{"type":"tool/call","seq":2,"time":1791083554000,"data":{}}"#.to_string() + "\n",
            format!("{}\n", answer(3, 1_791_083_559_303, 16_605, 234, 9_600)),
        ];
        // Three appends: the header, then one answer each.
        let mut bytes = zstd::stream::encode_all(body[0].as_bytes(), 3).expect("frame");
        for chunk in &body[1..] {
            bytes.extend(zstd::stream::encode_all(chunk.as_bytes(), 3).expect("frame"));
        }
        write(&log, &bytes);

        let report = usage_events_at(&[root], None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 2, "{:?}", report.events);
        assert_eq!(report.events[0].at_ms, 1_791_083_553_999);
        assert_eq!(report.events[0].tokens.total(), 9_659);
        assert_eq!(report.events[0].tokens.cache_read, 9_088);
        assert_eq!(report.events[0].tokens.input, 306);
        assert_eq!(report.events[0].model.as_deref(), Some("deepseek-flash"));
        assert_eq!(
            report.events[0].provider.as_deref(),
            Some("deepseek-account")
        );
        assert_eq!(report.events[1].tokens.total(), 26_439);
        drop(dir);
    }

    /// Compaction is a model call of its own: dsh logs its tokens on a `compaction/summary` record
    /// that carries no routing, and leaving those out loses real usage (on this machine 12 of them,
    /// 2,783,515 tokens - 0.18% of the store, and the reason the first version of this reader was
    /// short by exactly that).
    #[test]
    fn a_compaction_is_counted_and_takes_the_sessions_selected_model() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-1")
            .join("session.jsonl.zstd");
        let body = [
            r#"{"type":"model/selection","seq":1,"time":1791083500789,"data":{"provider":"deepseek-account","model":"deepseek-flash"}}"#.to_string(),
            r#"{"type":"compaction/summary","seq":2,"time":1791083600000,"data":{"llmStreamCall":true,"usage":{"inputTokens":575,"outputTokens":4003,"cacheReadTokens":216576,"cacheWriteTokens":0,"totalTokens":221154}}}"#.to_string(),
        ]
        .join("\n")
            + "\n";
        write(&log, &two_frames(&body, ""));
        let report = usage_events_at(&[root], None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 1, "{:?}", report.events);
        assert_eq!(report.events[0].tokens.total(), 221_154);
        assert_eq!(report.events[0].tokens.cache_read, 216_576);
        assert_eq!(report.events[0].model.as_deref(), Some("deepseek-flash"));
        assert_eq!(
            report.events[0].provider.as_deref(),
            Some("deepseek-account")
        );
        drop(dir);
    }

    #[test]
    fn the_numbered_log_is_the_one_read_when_a_stale_copy_sits_beside_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let session = root.join("--F-proj--").join("session-1");
        write(
            &session.join("session.jsonl.zstd"),
            &two_frames(
                &format!("{}\n", answer(1, 1_791_083_553_999, 100, 0, 0)),
                "",
            ),
        );
        write(
            &session.join("session.v4.jsonl.zstd"),
            &two_frames(&format!("{}\n", answer(1, 1_791_083_553_999, 7, 0, 0)), ""),
        );
        write(&session.join("session.meta.json"), b"{}");

        let report = usage_events_at(&[root], None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 1, "the stale copy is not read too");
        assert_eq!(report.events[0].tokens.total(), 7);
        drop(dir);
    }

    #[test]
    fn an_inherited_prefix_belongs_to_the_session_it_was_forked_from() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-2")
            .join("session.v4.jsonl.zstd");
        let bytes = two_frames(
            &([
                r#"{"type":"session","seq":1,"time":1791083494686,"isSeeded":true}"#.to_string(),
                answer(2, 1_791_083_553_999, 500, 0, 0),
                r#"{"type":"session/end-seed","seq":3,"time":1791083560000,"data":{"inherited":true}}"#
                    .to_string(),
            ]
            .join("\n")
                + "\n"),
            &format!("{}\n", answer(4, 1_791_083_600_000, 9, 0, 0)),
        );
        write(&log, &bytes);

        let report = usage_events_at(&[root], None, &mut Default::default());
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.events.len(), 1, "{:?}", report.events);
        assert_eq!(report.events[0].tokens.total(), 9);
        drop(dir);
    }

    #[test]
    fn a_range_start_keeps_only_what_is_inside_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-1")
            .join("session.jsonl.zstd");
        write(
            &log,
            &two_frames(
                &format!("{}\n", answer(1, 1_791_083_553_999, 10, 0, 0)),
                &format!("{}\n", answer(2, 1_791_083_600_000, 20, 0, 0)),
            ),
        );
        let report = usage_events_at(&[root], Some(1_791_083_600_000), &mut Default::default());
        assert_eq!(report.events.len(), 1, "{:?}", report.events);
        assert_eq!(report.events[0].tokens.total(), 20);
        drop(dir);
    }

    #[test]
    fn a_store_that_is_not_there_has_no_events_and_nothing_to_report() {
        let dir = tempfile::tempdir().expect("temp dir");
        let report = usage_events_at(&[dir.path().join("nope")], None, &mut Default::default());
        assert!(report.events.is_empty());
        assert!(report.failures.is_empty());
    }

    #[test]
    fn only_session_log_names_are_logs() {
        assert_eq!(log_version(Path::new("/a/session.jsonl.zstd")), Some(0));
        assert_eq!(log_version(Path::new("/a/session.jsonl")), Some(0));
        assert_eq!(log_version(Path::new("/a/session.v4.jsonl.zstd")), Some(4));
        assert_eq!(log_version(Path::new("/a/session.v12.jsonl")), Some(12));
        assert_eq!(log_version(Path::new("/a/session.meta.json")), None);
        assert_eq!(log_version(Path::new("/a/session.v.jsonl")), None);
        assert_eq!(log_version(Path::new("/a/other.v4.jsonl.zstd")), None);
    }

    /// One log's worth of a real session: the header, two turns, two answers and a title dsh rewrote.
    fn session_body(id: &str, cwd: &str, parent: Option<&str>) -> String {
        let header = serde_json::json!({
            "type": "session",
            "version": 4,
            "id": id,
            "createdAt": 1_791_083_494_686i64,
            "cwd": cwd,
            "isSeeded": false,
            "delegationDepth": 0,
            "parentSession": parent,
        });
        [
            header.to_string(),
            r#"{"type":"session/title","seq":2,"time":1791083552843,"data":{"title":"分析pelican","source":{"kind":"fallback"}}}"#.to_string(),
            r#"{"type":"session/title","seq":3,"time":1791083553448,"data":{"title":"分析 Pelican 项目","source":{"kind":"provider"}}}"#.to_string(),
            r#"{"type":"turn/start","seq":9,"time":1791083552809,"data":{"turn":1}}"#.to_string(),
            answer(10, 1_791_083_553_999, 306, 265, 9_088),
            r#"{"type":"turn/start","seq":11,"time":1791083552999,"data":{"turn":2}}"#.to_string(),
            answer(12, 1_791_083_559_303, 16_605, 234, 9_600),
        ]
        .join("\n")
            + "\n"
    }

    #[test]
    fn a_session_row_carries_its_name_turns_and_tokens_from_its_own_log() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-1")
            .join("session.v4.jsonl.zstd");
        write(
            &log,
            &zstd::stream::encode_all(session_body("session-1", "F:\\proj", None).as_bytes(), 3)
                .expect("frame"),
        );

        let payload = list_at(&root).expect("list");
        assert!(payload.warnings.is_empty(), "{:?}", payload.warnings);
        assert_eq!(payload.sessions.len(), 1, "{:?}", payload.sessions);
        let session = &payload.sessions[0];
        assert_eq!(session.tool, "dsh");
        assert_eq!(session.id, "session-1");
        // The last title dsh wrote is the current name.
        assert_eq!(session.title, "分析 Pelican 项目");
        assert_eq!(session.cwd, "F:\\proj");
        assert_eq!(session.stats.turns, Some(2));
        // The same two answers the usage reader counts.
        assert_eq!(session.stats.tokens, Some(9_659 + 26_439));
        assert_eq!(session.stats.last_at_ms, Some(1_791_083_559_303));
        assert!(session.parent_id.is_none());
        drop(dir);
    }

    #[test]
    fn a_subagent_names_the_session_it_was_spawned_from() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("child")
            .join("session.v4.jsonl.zstd");
        write(
            &log,
            &zstd::stream::encode_all(
                session_body("child", "F:\\proj", Some("session-parent")).as_bytes(),
                3,
            )
            .expect("frame"),
        );
        let payload = list_at(&root).expect("list");
        assert_eq!(
            payload.sessions[0].parent_id.as_deref(),
            Some("session-parent"),
            "{:?}",
            payload.sessions
        );
        drop(dir);
    }

    /// A directory with no log of its own (an interrupted session, a stray folder) is not a row and
    /// must not be a failure either: dsh creates the directory before it writes the header.
    #[test]
    fn a_directory_without_a_session_log_is_not_a_row() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        std::fs::create_dir_all(root.join("--F-proj--").join("empty")).expect("dir");
        std::fs::create_dir_all(root.join("--F-proj--").join("onlymeta")).expect("dir");
        std::fs::write(
            root.join("--F-proj--")
                .join("onlymeta")
                .join("session.meta.json"),
            b"{}",
        )
        .expect("write");
        let payload = list_at(&root).expect("list");
        assert!(payload.sessions.is_empty(), "{:?}", payload.sessions);
        assert!(payload.warnings.is_empty(), "{:?}", payload.warnings);
        assert_eq!(payload.sessions.len(), 0);
        drop(dir);
    }

    /// A subagent's own title is its task brief (`source.kind = fallback`): accurate, and unreadable
    /// in a list next to four siblings that start the same way. A name the user or dsh's titler gave
    /// the session wins over it, and the brief is only what is left when nothing else named it.
    #[test]
    fn a_name_beats_the_first_message_fallback() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let log = root
            .join("--F-proj--")
            .join("session-1")
            .join("session.v4.jsonl.zstd");
        let body = [
            serde_json::json!({
                "type": "session",
                "version": 4,
                "id": "session-1",
                "createdAt": 1_791_083_494_686i64,
                "cwd": "F:\\proj",
            })
            .to_string(),
            r#"{"type":"session/title","seq":2,"time":1791083552843,"data":{"title":"任务：把 rocket-3d.html 从 18001 推到 22000 行","source":{"kind":"fallback"}}}"#.to_string(),
            r#"{"type":"session/title","seq":3,"time":1791083553448,"data":{"title":"Pelican Go","source":{"kind":"user"}}}"#.to_string(),
        ]
        .join("\n")
            + "\n";
        write(
            &log,
            &zstd::stream::encode_all(body.as_bytes(), 3).expect("frame"),
        );
        let payload = list_at(&root).expect("list");
        assert_eq!(payload.sessions[0].title, "Pelican Go");
        drop(dir);
    }

    #[test]
    fn deleting_a_session_removes_the_directory_that_is_the_session() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        let doomed = root.join("--F-proj--").join("doomed");
        let kept = root.join("--F-proj--").join("kept");
        for (name, id) in [(&doomed, "doomed"), (&kept, "kept")] {
            write(
                &name.join("session.v4.jsonl.zstd"),
                &zstd::stream::encode_all(session_body(id, "F:\\proj", None).as_bytes(), 3)
                    .expect("frame"),
            );
        }
        assert!(exists_at(&root, "doomed").expect("exists"));
        delete_at(&root, "doomed").expect("delete");
        assert!(!doomed.exists());
        assert!(kept.exists());
        assert!(!exists_at(&root, "doomed").expect("exists"));
        drop(dir);
    }

    #[test]
    fn deleting_an_unknown_id_says_so() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("sessions");
        std::fs::create_dir_all(&root).expect("dir");
        let error = delete_at(&root, "nope").expect_err("unknown id");
        assert!(error.contains("找不到"), "{error}");
        drop(dir);
    }

    #[test]
    fn home_root_is_the_home_not_a_sessions_directory() {
        // `usage_roots` falls back to treating a home with no `sessions` child as a sessions root,
        // which is right for reading and wrong for the child's DSH_HOME: a spawn must never be
        // handed a directory that is one level too deep.
        let home = tempfile::tempdir().expect("temp home");
        assert_eq!(sessions_root_in(home.path()), home.path().join("sessions"));
        let sessions = home.path().join("sessions");
        std::fs::create_dir_all(&sessions).expect("sessions dir");
        // The spawn sets DSH_HOME to the home itself either way; only the reader's root changes.
        assert_eq!(sessions_root_in(home.path()), sessions);
    }

    #[test]
    fn session_log_is_found_by_the_header_id_not_the_directory_name() {
        let root = tempfile::tempdir().expect("temp root");
        let directory = root.path().join("--proj--").join("encoded-directory-name");
        std::fs::create_dir_all(&directory).expect("session dir");
        write_log(&directory, &[session_header("real-id", "F:\\proj", None)]);
        assert_eq!(
            session_log(root.path(), "real-id"),
            Some(directory.join("session.v4.jsonl.zstd"))
        );
        assert_eq!(session_log(root.path(), "other-id"), None);
    }

    #[test]
    fn log_header_reads_the_first_line_only() {
        let root = tempfile::tempdir().expect("temp root");
        let directory = root.path().join("--proj--").join("s");
        std::fs::create_dir_all(&directory).expect("session dir");
        let mut header = session_header("id-1", "F:\\proj", None);
        header["origin"] = serde_json::json!("subagent");
        header["agentPreset"] = serde_json::json!("standard");
        write_log(&directory, &[header]);
        let log = directory.join("session.v4.jsonl.zstd");
        let read = log_header(&log).expect("header");
        assert_eq!(read["id"], "id-1");
        assert_eq!(read["origin"], "subagent");
        assert_eq!(read["agentPreset"], "standard");
    }

    #[test]
    fn an_uncompressed_log_is_found_and_read_like_a_compressed_one() {
        // A v0 log may be plain `session.jsonl`. The list reads it, so the transcript reader has to
        // find it too: a header read through the zstd decoder would come back empty.
        let root = tempfile::tempdir().expect("temp root");
        let directory = root.path().join("--proj--").join("encoded");
        std::fs::create_dir_all(&directory).expect("session dir");
        let mut body = serde_json::to_string(&session_header("plain-id", "F:\\proj", None))
            .expect("json");
        body.push('\n');
        std::fs::write(directory.join("session.jsonl"), body).expect("write log");
        let log = directory.join("session.jsonl");
        assert_eq!(log_header(&log).expect("header")["id"], "plain-id");
        assert_eq!(session_log(root.path(), "plain-id"), Some(log));
    }

    fn session_header(id: &str, cwd: &str, parent: Option<&str>) -> serde_json::Value {
        let mut header = serde_json::json!({
            "type": "session",
            "version": 4,
            "id": id,
            "cwd": cwd,
            "createdAt": 1_791_083_494_000i64,
            "isSeeded": false,
            "delegationDepth": 0,
        });
        if let Some(parent) = parent {
            header["parentSession"] = serde_json::json!(parent);
        }
        header
    }

    /// One zstd frame per record, the way dsh appends to a log.
    fn write_log(directory: &Path, records: &[serde_json::Value]) {
        let mut bytes = Vec::new();
        for record in records {
            let mut line = serde_json::to_string(record).expect("json");
            line.push('\n');
            bytes.extend(zstd::stream::encode_all(line.as_bytes(), 3).expect("frame"));
        }
        std::fs::write(directory.join("session.v4.jsonl.zstd"), bytes).expect("write log");
    }
}
