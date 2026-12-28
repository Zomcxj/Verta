//! What a session is running beside its conversation: the model it is set to, and the work that
//! outlived the message that started it.
//!
//! A background shell and a subagent both keep running after the tool call that began them has
//! finished, so the transcript cannot show them: its last block already says `completed`. They are
//! recorded separately - opencode writes a `job` row per background unit and a `session.model` on
//! the session itself - and this module reads both, read-only, from the store that is already on
//! disk. Nothing here needs the service: a pane opened on a stopped service still knows which model
//! the session used and what it left running.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rusqlite::Connection;
use serde::Serialize;

/// More than this many jobs is not a panel, it is a log: the newest ones are what is running.
const MAX_JOBS: usize = 12;

/// One unit of work the session started and has not finished.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelJob {
    /// The store's own id for the unit (`sh_...` for a shell, the message id for an agent).
    pub id: String,
    /// "shell" | "agent" | whatever else the store calls it.
    pub kind: String,
    /// What it is doing: the command line for a shell, the session title for a subagent.
    pub title: String,
    pub status: String,
    pub since_ms: i64,
    /// The child session a subagent runs as, when the store names one.
    pub child_session_id: Option<String>,
    /// How the pane can stop it: `job` (opencode's own job table), `task` (claude's `stop_task`
    /// control request), `turn` (the running turn's own stop, which takes the tool with it) or
    /// `pid` (a pi shell matching its recorded launch and the session's tracking job).
    /// `None` when there is no way to stop this one on its own.
    pub cancel: Option<String>,
}

/// What a session has running.
///
/// The model and the effort used to travel with it, and nothing read them: the composer's own
/// model control asks the service for the same value and shows it beside the box. A field every
/// reader ignores is a contract that only looks like one, so it is gone.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPanel {
    pub jobs: Vec<PanelJob>,
}

/// The model and the running jobs of one opencode session.
pub fn opencode_panel(store: &Path, session_id: &str) -> Result<SessionPanel, String> {
    // The project's own read-only opener, which sets a busy timeout: opencode writes to this
    // database while the pane reads it, and a plain read-only connection answers `SQLITE_BUSY` the
    // moment it lands in the middle of a write.
    let conn = super::opencode::open_read_only(store)?;
    let panel = SessionPanel {
        jobs: running_jobs(&conn, session_id)?,
    };
    Ok(panel)
}

/// The jobs this session left running.
///
/// `session_id` is the session the work belongs to. A subagent is also a child session, and the
/// store names it in `child_session_id`; its title is the child's own, so a row that only has an id
/// still says something a reader can act on.
fn running_jobs(conn: &Connection, session_id: &str) -> Result<Vec<PanelJob>, String> {
    if !table_exists(conn, "job") {
        return Ok(Vec::new());
    }
    let mut statement = conn
        .prepare(
            "SELECT id, kind, title, status, time_created, child_session_id \
             FROM job WHERE session_id = ?1 AND status = 'running' \
             ORDER BY time_created DESC LIMIT ?2",
        )
        .map_err(|error| format!("cannot read the job table: {error}"))?;
    let rows = statement
        .query_map(rusqlite::params![session_id, MAX_JOBS as i64], |row| {
            Ok(PanelJob {
                id: row.get(0)?,
                kind: row.get(1)?,
                title: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                status: row.get(3)?,
                since_ms: row.get(4)?,
                child_session_id: row.get(5)?,
                cancel: Some("job".to_string()),
            })
        })
        .map_err(|error| format!("cannot read the job table: {error}"))?;
    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(row.map_err(|error| format!("cannot read a job row: {error}"))?);
    }
    Ok(jobs)
}

/// Whether this store has the table at all: a store from before it existed is not an error.
fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .is_ok()
}

/// How much of a transcript is read when looking for background tasks.
///
/// A transcript grows to tens of megabytes and the pane asks every few seconds, so only the tail
/// is parsed: a task that was started further back than this has been running for an hour, and a
/// row left out is cheaper than re-reading the file each time.
const TRANSCRIPT_TAIL: u64 = 2 << 20;

/// How much of a pi session is read for its background work.
///
/// The same reasoning as the claude tail: the work being looked for is the newest thing in the
/// file, and a session that has run for weeks is not worth parsing to find it.
const PI_SESSION_TAIL: u64 = 2 << 20;

/// One thing a session started in the background, as its own transcript names it.
#[derive(Clone)]
struct Launched {
    kind: &'static str,
    title: String,
    /// When the tool call that started it was written, or 0 when the transcript has no timestamp.
    called_ms: i64,
    at_ms: i64,
}

/// The background work a claude session has running, as its transcript records it.
///
/// The CLI keeps its task table inside its own process, so the transcript is the only durable
/// record of it, and it writes both kinds of background work the same way: the call is answered at
/// once with an id, and the work goes on without the call. A `Bash` call with `run_in_background`
/// answers `Command running in background with ID: <id>`; an `Agent` call - claude's subagent,
/// which is asynchronous too - answers `Async agent launched successfully ... agentId: <id>`. That
/// id is over once a `TaskStop` names it or a task notification says it ended, and a notification
/// can name several at once. Whatever is left is still running - including work from a session that
/// has since exited, which the CLI reports as a notification on the next resume, so it does not
/// linger here either.
pub fn claude_panel(transcript: &Path, own_since: Option<i64>) -> Result<SessionPanel, String> {
    // The transcript is named after its session, which is what the CLI's own process registry
    // keys the tasks it started by.
    let session = transcript
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default()
        .to_string();
    let (tasks, notifications) = cached_tasks(transcript, || claude_tasks(transcript))?;
    let mut stopped: HashSet<String> = HashSet::new();
    for (orphaned, ids) in &notifications {
        for task in ids {
            // A process that starts on a session finds the work another process began and writes it
            // off as "didn't finish before the previous session ended". Work this app's own live
            // process started is still running inside it, so that notice is not about that work -
            // but work that began before our process did came from one that has since gone, and the
            // notice is right about it.
            let ours = *orphaned
                && own_since.is_some_and(|since| {
                    tasks
                        .iter()
                        .any(|(id, launched)| id == task && launched.at_ms >= since)
                });
            if !ours {
                stopped.insert(task.clone());
            }
        }
    }
    let mut seen: HashSet<String> = HashSet::new();
    let owned = |task: &str| super::claude_chat::owns_task(&session, task);
    let jobs: Vec<PanelJob> = tasks
        .iter()
        .rev()
        .filter(|(id, _)| !stopped.contains(id) && seen.insert(id.clone()))
        // A task belongs to the process that launched it, and every one of these is a child of a
        // claude process. With none of ours running there is nothing left that could be running
        // them, and one launched before our process started came from a process that has since
        // gone - which is what a transcript kept across days accumulates, eight rows deep.
        .filter(|(_, launched)| own_since.is_some_and(|since| launched.at_ms >= since))
        .map(|(id, launched)| PanelJob {
            id: id.clone(),
            kind: launched.kind.to_string(),
            title: launched.title.clone(),
            status: "running".to_string(),
            since_ms: launched.at_ms,
            child_session_id: None,
            // Only the work this app's own process was told it started can be stopped by it: a
            // `stop_task` names a task in *that* process's table, and the same transcript is
            // written by a terminal's process too. A row that is not ours is still shown - it is
            // running - but it carries no control rather than a button that would stop nothing.
            cancel: if owned(id) {
                Some("task".to_string())
            } else {
                None
            },
        })
        .take(MAX_JOBS)
        .collect();
    Ok(SessionPanel { jobs })
}

/// The background work a claude transcript records, parsed.
///
/// The panel is read every four seconds and the transcript can be megabytes, so the parse is kept
/// and only redone when the file itself changed. What is *not* cached is the answer to "is this
/// ours": that comes from this app's own process, not from the file.
fn claude_tasks(transcript: &Path) -> Result<Tasks, String> {
    let text = read_tail(transcript, TRANSCRIPT_TAIL)?;
    let mut started: HashMap<String, Launched> = HashMap::new();
    let mut tasks: Vec<(String, Launched)> = Vec::new();
    // Work that ended on its own, or with the session that started it, is announced on a line of
    // its own rather than in a tool result - and one notice can name several tasks. Whether such a
    // notice is about *this* process's work depends on when this process started, which is not a
    // property of the file: the notices are returned and judged by the caller.
    let mut notifications: Notices = Vec::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let at = value
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        if let Some(items) = value
            .pointer("/message/content")
            .and_then(serde_json::Value::as_array)
        {
            for item in items {
                match item.get("type").and_then(serde_json::Value::as_str) {
                    Some("tool_use") => {
                        let name = item.get("name").and_then(serde_json::Value::as_str);
                        let input = item.get("input").cloned().unwrap_or_default();
                        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let text_of = |key: &str| {
                            input
                                .get(key)
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        };
                        if name == Some("Bash")
                            && input
                                .get("run_in_background")
                                .and_then(serde_json::Value::as_bool)
                                == Some(true)
                        {
                            let title = text_of("command");
                            // The first line that names a call is the call. The transcript repeats
                            // every tool use in the harness's own request blobs, and those carry no
                            // timestamp at all: letting one of them overwrite the launch time made
                            // the task look older than this process and dropped a live row.
                            if at > 0 {
                                started.entry(id.to_string()).or_insert(Launched {
                                    kind: "shell",
                                    title,
                                    called_ms: at,
                                    at_ms: at,
                                });
                            }
                        }
                        // A subagent is launched, not awaited: the call returns an id at once and
                        // the agent keeps working, so it is background work like a shell is.
                        if name == Some("Agent") {
                            let title = match text_of("description") {
                                description if !description.is_empty() => description,
                                _ => text_of("prompt"),
                            };
                            if at > 0 {
                                started.entry(id.to_string()).or_insert(Launched {
                                    kind: "agent",
                                    title,
                                    called_ms: at,
                                    at_ms: at,
                                });
                            }
                        }
                        // The agent stopping a task it started is the usual end, and it is
                        // unconditional: nothing has to be compared against a clock.
                        if name == Some("TaskStop") {
                            let task = text_of("task_id");
                            if !task.is_empty() {
                                notifications.push((false, vec![task]));
                            }
                        }
                    }
                    Some("tool_result") => {
                        let Some(call) =
                            item.get("tool_use_id").and_then(serde_json::Value::as_str)
                        else {
                            continue;
                        };
                        let Some(launched) = started.get(call) else {
                            continue;
                        };
                        let result = tool_result_text(item);
                        let task = background_task_id(&result).or_else(|| async_agent_id(&result));
                        if let Some(task) = task {
                            tasks.push((task, launched.clone()));
                        }
                    }
                    _ => {}
                }
            }
        }
        // Work that ended on its own, or with the session that started it, is announced on a line
        // of its own rather than in a tool result - and one notice can name several tasks.
        if line.contains("<task-notification>") {
            // A process that starts on a session finds the work another process began and writes it
            // off as "didn't finish before the previous session ended". Work this app's own live
            // process started is still running inside it, so that notice is not about that work -
            // but work that began before our process did came from one that has since gone, and the
            // notice is right about it. Without that line every old subagent stayed in the strip
            // for as long as the pane kept a process of its own.
            let orphaned = line.contains("previous session ended");
            notifications.push((orphaned, tag_texts(line, "task-id")));
        }
    }
    Ok((tasks, notifications))
}

/// A pi session's background work, parsed.
///
/// Kept per version of the file, like the claude parse: the panel asks every four seconds and the
/// answer only changes when pi writes something. Whether a pid is still alive is deliberately not
/// part of it - that changes without the file changing, and a frozen answer is a row that outlives
/// its process.
fn pi_launches(session: &Path) -> Result<Launches, String> {
    let text = read_tail(session, PI_SESSION_TAIL)?;
    // The call's own timestamp and the result's, kept together: a printed pid is trusted only
    // when its creation time falls between the two.
    let mut calls: HashMap<String, (String, String, i64)> = HashMap::new();
    let mut launched: Vec<(String, Launched)> = Vec::new();
    let mut finished: HashSet<String> = HashSet::new();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let at = value
            .get("timestamp")
            .and_then(serde_json::Value::as_str)
            .and_then(super::stats::iso_ms)
            .unwrap_or(0);
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("message") => {
                let message = &value["message"];
                let body = match message.get("content") {
                    Some(serde_json::Value::Array(items)) => items
                        .iter()
                        .map(|item| {
                            item.get("text")
                                .or_else(|| item.get("thinking"))
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                    Some(serde_json::Value::String(text)) => text.clone(),
                    _ => String::new(),
                };
                let call = message
                    .get("toolCallId")
                    .and_then(serde_json::Value::as_str);
                let call_at = call
                    .and_then(|call| calls.get(call))
                    .map(|(_, _, called)| *called)
                    .unwrap_or(at);
                if message.get("role").and_then(serde_json::Value::as_str) == Some("toolResult") {
                    if let Some(run) = async_subagent_run(&body) {
                        launched.push((
                            run.0,
                            Launched {
                                kind: "agent",
                                title: run.1,
                                called_ms: call_at,
                                at_ms: at,
                            },
                        ));
                    }
                    // A shell that printed a pid and came back is still running if that pid is
                    // still there: the agent backgrounds the command itself, because pi has no
                    // other way to leave one going.
                    if let Some(call) = call {
                        if let Some((name, command, called)) = calls.get(call) {
                            if name == "bash" && backgrounds(command) {
                                for pid in pids_in(&body) {
                                    launched.push((
                                        format!("pid:{pid}"),
                                        Launched {
                                            kind: "shell",
                                            title: command.clone(),
                                            called_ms: *called,
                                            at_ms: at,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
                if let Some(items) = message.get("content").and_then(serde_json::Value::as_array) {
                    for item in items {
                        if item.get("type").and_then(serde_json::Value::as_str) != Some("toolCall")
                        {
                            continue;
                        }
                        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
                            continue;
                        };
                        let name = item
                            .get("name")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("tool")
                            .to_string();
                        let command = item
                            .pointer("/arguments/command")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        calls.insert(id.to_string(), (name, command, at));
                    }
                }
            }
            Some("custom_message")
                if value.get("customType").and_then(serde_json::Value::as_str)
                    == Some("subagent-notify") =>
            {
                finished.extend(subagent_runs(&value));
            }
            _ => {}
        }
    }
    Ok((launched, finished))
}

/// The recorded creation window of every pid the session printed from a backgrounding call.
///
/// A pid can be printed more than once in a transcript, so every usable window is kept: the row
/// and the stop both accept the pid when its creation time falls inside any one of them.
fn pi_launch_windows(
    launched: &[(String, Launched)],
    finished: &HashSet<String>,
) -> HashMap<u32, Vec<super::procs::CreatedWindow>> {
    let mut windows: HashMap<u32, Vec<super::procs::CreatedWindow>> = HashMap::new();
    for (id, launch) in launched {
        if finished.contains(id) {
            continue;
        }
        let Some(pid) = id
            .strip_prefix("pid:")
            .and_then(|pid| pid.parse::<u32>().ok())
        else {
            continue;
        };
        let Some(window) = super::procs::CreatedWindow::new(launch.called_ms, launch.at_ms) else {
            continue;
        };
        let entry = windows.entry(pid).or_default();
        if !entry.contains(&window) {
            entry.push(window);
        }
    }
    windows
}

/// The ten-figure pid windows `pid` was printed with in this session, for the stop command.
pub(crate) fn pi_stop_windows(
    session: &Path,
    pid: u32,
) -> Result<Vec<super::procs::CreatedWindow>, String> {
    if pid == 0 {
        return Err("that pid is not a shell the agent started".to_string());
    }
    // A stop must not trust a same-size rewrite hidden by the panel's coarse cache stamp.
    let (launched, finished) = pi_launches(session)?;
    pi_launch_windows(&launched, &finished)
        .remove(&pid)
        .filter(|windows| !windows.is_empty())
        .ok_or_else(|| {
            format!("the Pi session has no recorded launch with a usable time for process {pid}")
        })
}

/// A cached parse: the file's length, the second it was written, and what was read from it.
type Cached<T> = (u64, i64, T);

/// The work a transcript records: what was launched, and the notices that ended it.
type Tasks = (Vec<(String, Launched)>, Notices);

/// The endings a transcript announces: `(about a previous process, task ids)`.
type Notices = Vec<(bool, Vec<String>)>;

/// A pi session's launches and the runs its own notices ended.
type Launches = (Vec<(String, Launched)>, HashSet<String>);

/// A parsed transcript, keyed by the file it came from.
fn task_cache() -> &'static Mutex<HashMap<std::path::PathBuf, Cached<Tasks>>> {
    static CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf, Cached<Tasks>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The file's own stamp: its length and the second it was last written.
fn stamp(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    let written = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    Some((meta.len(), written))
}

/// Parse a transcript, or hand back the parse of the file as it already is.
///
/// The panel is read every four seconds, and a claude transcript runs to megabytes: parsing it
/// again when nothing was written is work that produces the same answer. The parse is what is
/// kept, not the answer to "is this ours" - that comes from this app's own process, not the file.
fn cached_tasks(
    path: &Path,
    read: impl FnOnce() -> Result<Tasks, String>,
) -> Result<Tasks, String> {
    let Some(stamp) = stamp(path) else {
        return read();
    };
    if let Some((len, written, tasks)) = task_cache().lock().expect("task cache").get(path) {
        if (*len, *written) == stamp {
            return Ok(tasks.clone());
        }
    }
    let tasks = read()?;
    let mut cache = task_cache().lock().expect("task cache");
    // One entry per session the pane has looked at, and a bound so a long-running app cannot grow
    // it without end.
    if cache.len() >= 32 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp.0, stamp.1, tasks.clone()));
    Ok(tasks)
}

/// A pi session's launches, kept until the file changes.
fn launch_cache() -> &'static Mutex<HashMap<std::path::PathBuf, Cached<Launches>>> {
    static CACHE: OnceLock<Mutex<HashMap<std::path::PathBuf, Cached<Launches>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_launches(
    path: &Path,
    read: impl FnOnce() -> Result<Launches, String>,
) -> Result<Launches, String> {
    let Some(stamp) = stamp(path) else {
        return read();
    };
    if let Some((len, written, launches)) = launch_cache().lock().expect("launch cache").get(path) {
        if (*len, *written) == stamp {
            return Ok(launches.clone());
        }
    }
    let launches = read()?;
    let mut cache = launch_cache().lock().expect("launch cache");
    if cache.len() >= 32 {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), (stamp.0, stamp.1, launches.clone()));
    Ok(launches)
}

/// The background work a pi session has running.
///
/// pi records its asynchronous subagents in the session file: the `subagent` call answers
/// `Async: <agent> [<id>]` and a later `subagent-notify` entry names the run that finished. Its
/// shells are the other way round - pi has no background mode, so a shell the agent left running
/// is an ordinary `bash` call that returned while the process it started kept going. There is no
/// registry of those, so the pid the command printed is shown only while it is still running and
/// its creation time falls between the recorded call and its result. Without job membership
/// (including after a pane close) the row is read-only.
fn pi_panel(session: &Path, session_id: &str) -> Result<SessionPanel, String> {
    let job = super::pi_chat::tracking(session_id);
    let live = super::procs::live_pids();
    pi_rows(session, &live, |pid, windows| {
        super::procs::same_process(pid, windows, job.as_ref(), live.get(&pid).copied())
    })
}

fn pi_rows(
    session: &Path,
    live: &HashMap<u32, u32>,
    access: impl Fn(u32, &[super::procs::CreatedWindow]) -> super::procs::ShellAccess,
) -> Result<SessionPanel, String> {
    let (launched, finished) = cached_launches(session, || pi_launches(session))?;
    let windows = pi_launch_windows(&launched, &finished);
    // One process-table read for the whole panel: both the printed pids and the subagents' status
    // pids are judged against this same set.
    let mut seen: HashSet<&str> = HashSet::new();
    let mut checks = 0usize;
    let mut jobs = Vec::new();
    for (id, launched) in launched.iter().rev() {
        if finished.contains(id) || !seen.insert(id.as_str()) {
            continue;
        }
        let pid = id.strip_prefix("pid:");
        let mut cancel = None;
        if let Some(pid) = pid {
            let Ok(pid) = pid.parse::<u32>() else {
                continue;
            };
            // `nohup` hands a backgrounded shell to init the moment the call returns, so it is
            // never under pi's own tree. The recorded call/result window is what says the number
            // still names that shell, and it is the same check the stop recomputes from the file.
            if !live.contains_key(&pid) {
                log::debug!("pi shell {pid} is no longer running; row left out");
                continue;
            }
            // Only the first few live candidates pay for a creation-time read. A transcript can
            // print more pids than the strip shows, and the pane asks every four seconds. Skip the
            // excess shells, not the loop: a subagent row costs no creation-time read and must
            // still appear.
            if checks >= MAX_JOBS {
                continue;
            }
            checks += 1;
            let Some(windows) = windows.get(&pid) else {
                continue;
            };
            match access(pid, windows) {
                super::procs::ShellAccess::Hidden => continue,
                super::procs::ShellAccess::ReadOnly => (),
                super::procs::ShellAccess::Stop => cancel = Some("pid".into()),
            }
        } else if pi_run_over(id, live) {
            continue;
        }
        jobs.push(PanelJob {
            // A shell is named by its pid, which is what stopping it needs; a subagent has no
            // handle outside pi, so its row is a report rather than a control.
            id: pid.unwrap_or(id).to_string(),
            kind: launched.kind.to_string(),
            // One command can leave more than one process behind, so the row says which.
            title: match pid {
                Some(pid) => format!("{} (pid {pid})", launched.title.trim()),
                None => launched.title.clone(),
            },
            status: "running".to_string(),
            since_ms: launched.at_ms,
            child_session_id: None,
            cancel,
        });
        if jobs.len() >= MAX_JOBS {
            break;
        }
    }
    Ok(SessionPanel { jobs })
}

/// Whether a pi async run is over, from the run's own status file.
///
/// The session file only learns a run ended from a `subagent-notify`, and a runner killed outright
/// (with the app, say) never writes one: measured here, two rows stayed "running" for half an
/// hour after their processes were gone. The status file is the truth: a terminal state, or a pid
/// that is no longer there, means nothing is running.
fn pi_run_over(run: &str, live: &HashMap<u32, u32>) -> bool {
    let Some(dir) = super::pi::run_dir(run) else {
        return false;
    };
    let Ok(body) = std::fs::read_to_string(dir.join("status.json")) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&body) else {
        return false;
    };
    let state = value
        .get("state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let pid_alive = match value.get("pid").and_then(serde_json::Value::as_u64) {
        Some(pid) => live.contains_key(&(pid as u32)),
        // Nothing to check the process against: the state alone decides.
        None => true,
    };
    run_state_over(state, pid_alive)
}

/// Whether a run's recorded state and process say it is over.
fn run_state_over(state: &str, pid_alive: bool) -> bool {
    if matches!(
        state,
        "complete"
            | "completed"
            | "failed"
            | "cancelled"
            | "canceled"
            | "error"
            | "timeout"
            | "timed_out"
            | "stopped"
            | "aborted"
    ) {
        return true;
    }
    // Still says it is running, but the process that would be doing it is gone.
    !pid_alive
}

/// The id and agent name in `Async: <agent> [<id>]`, which is how pi answers a subagent call.
fn async_subagent_run(text: &str) -> Option<(String, String)> {
    let rest = text.split("Async:").nth(1)?;
    let (name, tail) = rest.trim().split_once('[')?;
    let id: String = tail.chars().take_while(|ch| *ch != ']').collect();
    let id = id.trim().to_string();
    if id.is_empty() {
        return None;
    }
    let name = name.trim().to_string();
    Some((
        id,
        if name.is_empty() {
            "subagent".to_string()
        } else {
            name
        },
    ))
}

/// The runs a `subagent-notify` entry says are over.
fn subagent_runs(value: &serde_json::Value) -> Vec<String> {
    let mut runs = Vec::new();
    if let Some(items) = value
        .pointer("/details/runs")
        .and_then(serde_json::Value::as_array)
    {
        for item in items {
            let dir = item
                .get("asyncDir")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if let Some(name) = dir
                .rsplit(['/', '\\'])
                .next()
                .filter(|name| !name.is_empty())
            {
                runs.push(name.to_string());
            }
        }
    }
    // The same id is written in the notice's own text, which is what remains if the details are
    // ever reshaped: `async-subagent-runs\<id>` is the run's directory.
    if runs.is_empty() {
        for part in value
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .split("async-subagent-runs")
            .skip(1)
        {
            let id: String = part
                .trim_start_matches(['\\', '/'])
                .chars()
                .take_while(|ch| ch.is_ascii_hexdigit() || *ch == '-')
                .collect();
            if !id.is_empty() {
                runs.push(id);
            }
        }
    }
    runs
}

/// Whether a shell command leaves something running after it returns.
///
/// pi has no background mode, so the only way an agent leaves a shell going is to background it in
/// the command itself; that is what this looks for, and the pid printed by the command is what
/// decides whether it is still alive.
fn backgrounds(command: &str) -> bool {
    let trailing = command.lines().any(|line| {
        let line = line.trim();
        // A command handed to a shell inside quotes ends its line with the quote, not with the
        // `&`: `bash -c 'sleep 300 &'` backgrounds exactly as much as `sleep 300 &` does, and
        // reading only the raw last character missed every one of those.
        let line = line.trim_end_matches(['"', '\'', '`', ' ']);
        if line.starts_with('#') {
            return false;
        }
        // `a && b` ends a line with `&` and backgrounds nothing; `a 2>&1 &` does. The `&` has to
        // be an operator of its own, not half of one.
        line.strip_suffix('&')
            .is_some_and(|head| !head.ends_with('&') && !head.ends_with('>'))
    });
    // `nohup`/`setsid`/`disown` are matched as whole words: a command that merely mentions them
    // in a comment or an echo is not backgrounding anything.
    let detached = command
        .split(|ch: char| !ch.is_alphanumeric())
        .any(|word| matches!(word, "nohup" | "setsid" | "disown"));
    trailing || detached
}

/// The pids a command's own output names.
fn pids_in(text: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    let lower = text.to_lowercase();
    for (at, _) in lower.match_indices("pid") {
        // `rapid`, `vapid` and `torpid` all contain it, and the number after one of those is not a
        // process. The word has to start here.
        if at > 0
            && lower[..at]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        let rest = lower[at + 3..].trim_start_matches(['=', ':', ' ', '\t']);
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(pid) = digits.parse::<u32>() {
            if pid > 0 && !pids.contains(&pid) {
                pids.push(pid);
            }
        }
    }
    pids
}

/// The text of a tool result, whether it came as one string or as content blocks.
fn tool_result_text(item: &serde_json::Value) -> String {
    match item.get("content") {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The task id in `Command running in background with ID: <id>.`, if this is that sentence.
fn background_task_id(result: &str) -> Option<String> {
    let rest = result
        .split("Command running in background with ID:")
        .nth(1)?;
    let id: String = rest
        .trim_start()
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// The agent id in `Async agent launched successfully ... agentId: <id>`.
fn async_agent_id(result: &str) -> Option<String> {
    let rest = result.split("agentId:").nth(1)?;
    let id: String = rest
        .trim_start()
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
        .collect();
    (!id.is_empty()).then_some(id)
}

/// Every text between `<tag>` and `</tag>` on a line: one notice can name several tasks.
fn tag_texts(line: &str, tag: &str) -> Vec<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut texts = Vec::new();
    for part in line.split(&open).skip(1) {
        let text = part.split(&close).next().unwrap_or("").trim();
        if !text.is_empty() {
            texts.push(text.to_string());
        }
    }
    texts
}

/// The last `limit` bytes of a file, starting on a line boundary.
fn read_tail(path: &Path, limit: u64) -> Result<String, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let length = file
        .metadata()
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?
        .len();
    let start = length.saturating_sub(limit);
    file.seek(SeekFrom::Start(start))
        .map_err(|error| format!("cannot seek {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(length - start)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes).to_string();
    if start == 0 {
        return Ok(text);
    }
    // The first line is cut in half by the window, so it is dropped rather than misparsed.
    Ok(match text.find('\n') {
        Some(at) => text[at + 1..].to_string(),
        None => String::new(),
    })
}

/// The panel of one session.
///
/// claude keeps no job table: its background work lives inside one process, and the transcript is
/// the only record of it, so that is what is read here. A session with no transcript yet is an
/// empty panel rather than an error, so the caller does not have to special-case the tool.
#[tauri::command]
pub async fn agent_panel(tool: String, session_id: String) -> Result<SessionPanel, String> {
    match tool.as_str() {
        "opencode" => {
            let store = super::opencode::default_db_path()
                .ok_or("cannot locate the home directory, so the opencode store is unknown")?;
            crate::modules::fs::blocking(move || opencode_panel(&store, &session_id)).await
        }
        "zcode" => {
            let store = super::zcode::default_db_path()
                .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
            crate::modules::fs::blocking(move || super::zcode_history::panel(&store, &session_id))
                .await
        }
        "claude" => {
            let root = dirs::home_dir()
                .map(|home| home.join(".claude"))
                .ok_or("cannot locate the home directory, so the claude store is unknown")?;
            // When this app's own process started decides what a "previous session ended" notice
            // means: about work it began, or about work another process left behind.
            let own_since = super::claude_chat::own_since(&session_id);
            crate::modules::fs::blocking(move || {
                let Some(transcript) = super::conversation::claude_transcript(&root, &session_id)
                else {
                    return Ok(SessionPanel::default());
                };
                claude_panel(&transcript, own_since)
            })
            .await
        }
        // pi writes its asynchronous subagents into the session file, and its shells are ordinary
        // commands the agent backgrounded itself. A printed pid is shown only while its creation
        // time falls inside the call/result window the session recorded for it, which is the same
        // check the stop uses.
        "pi" => {
            let root = super::pi::default_root()
                .ok_or("cannot locate the home directory, so the pi store is unknown")?;
            crate::modules::fs::blocking(move || {
                let Ok(session) = super::pi::session_path(&root, &session_id) else {
                    return Ok(SessionPanel::default());
                };
                pi_panel(&session, &session_id)
            })
            .await
        }
        // dsh's jobs are log records: `job/registered` opens a row and `job/settled` closes it.
        // There is no method to read a job's output or to kill it, so no row carries a control.
        "dsh" => {
            let root = super::dsh::default_root()
                .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
            crate::modules::fs::blocking(move || dsh_panel(&root, &session_id)).await
        }
        // Codex exposes no per-job stop handle for thread tool calls; do not invent one.
        "codex" => Ok(SessionPanel::default()),
        other => Err(format!("unsupported tool: {other}")),
    }
}

/// dsh's panel for one session, from its log. Split out so a test can point it at a temp store:
/// `default_root` reads the user's own `~/.dsh`, and a test must not.
pub(super) fn dsh_panel(root: &Path, session_id: &str) -> Result<SessionPanel, String> {
    super::dsh_history::panel(root, session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn store(sql: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("opencode.db");
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(sql).expect("schema");
        (dir, path)
    }

    const SCHEMA: &str = "
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            title TEXT,
            model TEXT,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            title TEXT,
            model TEXT,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE job (
            notification_id TEXT,
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            child_session_id TEXT,
            kind TEXT NOT NULL,
            title TEXT,
            status TEXT NOT NULL,
            time_created INTEGER NOT NULL DEFAULT 0,
            time_updated INTEGER NOT NULL DEFAULT 0
        );
    ";

    #[test]
    fn reads_the_background_work_that_outlived_its_message() {
        // The transcript cannot show these: the tool call that started them already says
        // `completed`. The panel is where they stay visible.
        let (_dir, path) = store(SCHEMA);
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(
            r#"
            INSERT INTO session (id) VALUES ('ses_1');
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_1', 'ses_1', 'shell', 'pnpm dev', 'running', 100, NULL);
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('msg_1', 'ses_1', 'agent', '调研 X (@explore subagent)', 'running', 200, 'ses_child');
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_2', 'ses_1', 'shell', 'pnpm build', 'completed', 300, NULL);
            INSERT INTO job (id, session_id, kind, title, status, time_created, child_session_id)
            VALUES ('sh_3', 'ses_other', 'shell', 'other session', 'running', 400, NULL);
            "#,
        )
        .expect("rows");

        let panel = opencode_panel(&path, "ses_1").expect("panel");
        // Newest first, this session only, and only what is still running.
        assert_eq!(panel.jobs.len(), 2);
        assert_eq!(panel.jobs[0].id, "msg_1");
        assert_eq!(panel.jobs[0].kind, "agent");
        assert_eq!(panel.jobs[0].child_session_id.as_deref(), Some("ses_child"));
        assert_eq!(panel.jobs[1].id, "sh_1");
        assert_eq!(panel.jobs[1].title, "pnpm dev");
        assert_eq!(panel.jobs[1].status, "running");
    }

    #[test]
    fn a_store_without_the_tables_is_an_empty_panel_not_an_error() {
        // An older store, or a fresh one: the pane still draws, with nothing to report.
        let (_dir, path) = store("CREATE TABLE session_v2 (id TEXT);");
        let panel = opencode_panel(&path, "ses_1").expect("panel");
        assert_eq!(panel, SessionPanel::default());
    }

    /// One line of a claude transcript: a background Bash call and the answer that names its task.
    fn background_start(call: &str, task: &str, command: &str, at: &str) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "assistant",
                "timestamp": at,
                "message": { "role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": call,
                    "name": "Bash",
                    "input": { "command": command, "run_in_background": true },
                }]},
            }),
            serde_json::json!({
                "type": "user",
                "timestamp": at,
                "message": { "role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": call,
                    "content": format!("Command running in background with ID: {task}. Output is being written to: C:\\Temp\\{task}.output."),
                }]},
            }),
        )
    }

    #[test]
    fn a_background_shell_is_a_job_until_the_task_is_stopped() {
        // Measured on this machine: claude's transcript is the only place a background shell is
        // written down - the call itself already says `completed` when the reader looks at it.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            background_start(
                "call_1",
                "abc123",
                "exec sleep 3600",
                "2026-12-08T16:58:00.000Z",
            ),
        )
        .expect("fixture");

        // A task this process never started is shown but carries no control: `stop_task` names a
        // task in the process that launched it, and this transcript is written by a terminal's
        // process as well.
        let panel = claude_panel(&path, Some(0)).expect("panel");
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].cancel, None);

        // The process's own stdout is what says it started one, and then the × is offered.
        super::super::claude_chat::remember_owned("session", "abc123");
        let panel = claude_panel(&path, Some(0)).expect("panel");
        assert_eq!(panel.jobs[0].id, "abc123");
        assert_eq!(panel.jobs[0].kind, "shell");
        assert_eq!(panel.jobs[0].title, "exec sleep 3600");
        assert_eq!(panel.jobs[0].cancel.as_deref(), Some("task"));

        // A `TaskStop` naming it is the agent's own way of ending it.
        let mut text = std::fs::read_to_string(&path).expect("read");
        text.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-12-08T17:01:00.000Z",
                "message": { "role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": "call_stop",
                    "name": "TaskStop",
                    "input": { "task_id": "abc123" },
                }]},
            })
        ));
        std::fs::write(&path, text).expect("write");
        assert!(claude_panel(&path, Some(0)).expect("panel").jobs.is_empty());
    }

    #[test]
    fn a_task_notification_ends_the_job_even_with_no_task_stop() {
        // A shell that died with the session that started it is announced this way, and without
        // reading it the row would outlive the process it names.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        let mut text = background_start(
            "call_1",
            "def456",
            "while true; do sleep 3600; done",
            "2026-12-08T17:00:00.000Z",
        );
        text.push_str(&format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-12-09T01:00:00.000Z",
                "origin": { "kind": "task-notification" },
                "message": {
                    "role": "user",
                    "content": "<task-notification>\n<task-id>def456</task-id>\n<status>stopped</status>\n</task-notification>",
                },
            })
        ));
        std::fs::write(&path, text).expect("fixture");
        assert!(claude_panel(&path, Some(0)).expect("panel").jobs.is_empty());
    }

    #[test]
    fn a_foreground_bash_call_is_not_a_job() {
        // The pane showed four shells in a session that had none: only a call that asked to run
        // in the background starts a task, and nothing else may be read as one.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "timestamp": "2026-12-08T16:58:00.000Z",
                    "message": { "role": "assistant", "content": [{
                        "type": "tool_use",
                        "id": "call_1",
                        "name": "Bash",
                        "input": { "command": "pnpm test &" },
                    }]},
                })
            ),
        )
        .expect("fixture");
        assert!(claude_panel(&path, Some(0)).expect("panel").jobs.is_empty());
    }

    /// One line of a claude transcript: an `Agent` call and the answer that names its task.
    fn agent_start(call: &str, agent: &str, description: &str, at: &str) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "assistant",
                "timestamp": at,
                "message": { "role": "assistant", "content": [{
                    "type": "tool_use",
                    "id": call,
                    "name": "Agent",
                    "input": { "description": description, "prompt": "do the thing", "subagent_type": "general-purpose" },
                }]},
            }),
            serde_json::json!({
                "type": "user",
                "timestamp": at,
                "message": { "role": "user", "content": [{
                    "type": "tool_result",
                    "tool_use_id": call,
                    "content": format!("Async agent launched successfully. (This tool result is internal metadata.)\nagentId: {agent} (internal ID - do not mention to user. Use SendMessage with to: '{agent}')\nThe agent is working in the background."),
                }]},
            }),
        )
    }

    #[test]
    fn a_subagent_is_a_job_because_the_call_returns_before_it_finishes() {
        // Measured on this machine: an `Agent` call answers at once - "Async agent launched
        // successfully ... agentId: <id>" - and the agent keeps working, so the call's own status
        // says `completed` while the work is still going. Two were started together and the pane
        // showed one, because only the one still awaiting its answer was ever seen.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}{}",
                agent_start(
                    "call_1",
                    "a585231e03babb57f",
                    "常驻3分钟代理甲",
                    "2026-12-09T02:19:05.000Z"
                ),
                agent_start(
                    "call_2",
                    "ade3fdd589491531e",
                    "常驻3分钟代理乙",
                    "2026-12-09T02:19:05.000Z"
                ),
            ),
        )
        .expect("fixture");

        let panel = claude_panel(&path, Some(0)).expect("panel");
        assert_eq!(panel.jobs.len(), 2);
        assert_eq!(panel.jobs[0].kind, "agent");
        assert_eq!(panel.jobs[0].title, "常驻3分钟代理乙");
        assert_eq!(panel.jobs[1].title, "常驻3分钟代理甲");
        // A subagent is stoppable exactly when this process was told it launched it.
        assert_eq!(panel.jobs[0].cancel, None);
        super::super::claude_chat::remember_owned("session", "ade3fdd589491531e");
        let panel = claude_panel(&path, Some(0)).expect("panel");
        assert_eq!(panel.jobs[0].cancel.as_deref(), Some("task"));
        assert_eq!(panel.jobs[1].cancel, None, "the other one is not ours");

        // One notice named both when the session stopped them, and both rows go with it.
        let mut text = std::fs::read_to_string(&path).expect("read");
        text.push_str(
            r#"{"type":"user","timestamp":"2026-12-09T02:19:13.000Z","message":{"role":"user","content":"<task-notification>\n<task-id>a0d2d57eb9ef9403b</task-id>\n<task-id>a585231e03babb57f</task-id>\n<status>stopped</status>\n</task-notification>"}}"#,
        );
        text.push('\n');
        std::fs::write(&path, text).expect("write");
        let panel = claude_panel(&path, Some(0)).expect("panel");
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].id, "ade3fdd589491531e");
    }

    #[test]
    fn an_orphan_notice_only_spares_the_work_our_own_process_began() {
        // Measured on this machine: a second claude process started on the same session writes
        // "2 background agents didn't finish before the previous session ended" for tasks the first
        // process began - and the first process is still running them. The same notice is right
        // about tasks that began before this process did: those belonged to a process that has
        // since gone, which is exactly what "the previous session ended" means.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        let mut text = agent_start(
            "call_1",
            "a69737c1720900c6f",
            "常驻3分钟代理庚",
            "2026-12-09T07:13:00.000Z",
        );
        text.push_str(
            r#"{"type":"user","timestamp":"2026-12-09T07:56:04.000Z","message":{"role":"user","content":"<task-notification>\n<task-id>a69737c1720900c6f</task-id>\n<status>stopped</status>\n<summary>1 background agent didn't finish before the previous session ended: \"常驻3分钟代理庚\" (a69737c1720900c6f)</summary>\n</task-notification>"}}"#,
        );
        text.push('\n');
        std::fs::write(&path, text).expect("fixture");
        let launched = super::super::stats::iso_ms("2026-12-09T07:13:00.000Z").expect("iso");

        // Our process started before the task: the notice is another process talking, the job stays.
        let panel = claude_panel(&path, Some(launched - 60_000)).expect("panel");
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].id, "a69737c1720900c6f");

        // Our process started after it: the task came from a process that is gone, so it goes too.
        assert!(claude_panel(&path, Some(launched + 60_000))
            .expect("panel")
            .jobs
            .is_empty());

        // No process of ours at all: nothing can be running the task, whatever the notice says.
        assert!(claude_panel(&path, None).expect("panel").jobs.is_empty());
    }

    #[test]
    fn a_task_from_a_process_that_is_gone_is_not_a_row_even_with_no_notice() {
        // A transcript kept across days: eight agents from earlier processes were still listed,
        // because the only thing that ever ends one is a notification and not every death writes
        // one. A task cannot outlive the process that launched it.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            agent_start(
                "call_1",
                "a585231e03babb57f",
                "常驻3分钟代理甲",
                "2026-12-09T02:19:05.000Z",
            ),
        )
        .expect("fixture");
        let launched = super::super::stats::iso_ms("2026-12-09T02:19:05.000Z").expect("iso");

        // Started before the task, with nothing having ended it: it is the pane's own work.
        assert_eq!(
            claude_panel(&path, Some(launched - 1_000))
                .expect("panel")
                .jobs
                .len(),
            1
        );
        // Started after it: that agent belonged to the process that is gone.
        assert!(claude_panel(&path, Some(launched + 1_000))
            .expect("panel")
            .jobs
            .is_empty());
    }

    /// One line of a pi session: a `subagent` call and the answer that names its run.
    fn pi_agent_start(call: &str, agent: &str, at: &str) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "message",
                "timestamp": at,
                "message": { "role": "assistant", "content": [{
                    "type": "toolCall",
                    "id": call,
                    "name": "subagent",
                    "arguments": { "agent": agent, "task": "say something" },
                }]},
            }),
            serde_json::json!({
                "type": "message",
                "timestamp": at,
                "message": { "role": "toolResult", "toolCallId": call, "content": [{
                    "type": "text",
                    "text": format!("Run fan-out: 1/64 used, 63 remaining\nAsync: {agent} [00000000-0000-4000-8000-00000000beef]\n\nDetached. Return control now."),
                }]},
            }),
        )
    }

    #[test]
    fn a_run_is_over_when_its_state_says_so_or_its_process_is_gone() {
        // Measured on this machine: two runners killed with the app left `state: running` behind,
        // and their rows stayed in the strip for half an hour after the pids were gone. The
        // session file never learns about it, because the notification is written by the runner.
        assert!(
            run_state_over("running", false),
            "the process is what runs it"
        );
        assert!(!run_state_over("running", true));
        assert!(run_state_over("complete", true));
        assert!(run_state_over("failed", false));
        // A state this build does not know, with its process still there, is still running.
        assert!(!run_state_over("steering", true));
    }

    #[test]
    fn a_pi_subagent_is_a_job_until_its_run_is_announced() {
        // pi answers a subagent call with `Async: <agent> [<id>]` and later writes a
        // `subagent-notify` entry naming the run; nothing else in its store mentions either.
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            pi_agent_start("c1", "delegate", "2026-12-09T01:15:33.000Z"),
        )
        .expect("fixture");

        let panel = pi_panel(&path, "fixture").expect("panel");
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].kind, "agent");
        assert_eq!(panel.jobs[0].title, "delegate");
        // pi exposes no way to stop a detached run, so the row reports rather than offers a control.
        assert_eq!(panel.jobs[0].cancel, None);

        let mut text = std::fs::read_to_string(&path).expect("read");
        text.push_str(
            r#"{"type":"custom_message","customType":"subagent-notify","timestamp":"2026-12-09T01:18:54.000Z","content":"Background task completed: **delegate**\n\nRetention-managed async directory: C:\\Temp\\async-subagent-runs\\00000000-0000-4000-8000-00000000beef","details":{"runs":[{"agent":"delegate","status":"completed","asyncDir":"C:\\Temp\\async-subagent-runs\\00000000-0000-4000-8000-00000000beef"}]}}"#,
        );
        text.push('\n');
        std::fs::write(&path, text).expect("write");
        assert!(pi_panel(&path, "fixture").expect("panel").jobs.is_empty());
    }

    fn pi_shell_fixture(call_at: &str, result_at: &str, pid: u32) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "message",
                    "timestamp": call_at,
                    "message": { "role": "assistant", "content": [{
                        "type": "toolCall",
                        "id": "c1",
                        "name": "bash",
                        "arguments": { "command": "nohup start_timer_shell A &\necho \"shell PID=$!\"" },
                    }]},
                }),
                serde_json::json!({
                    "type": "message",
                    "timestamp": result_at,
                    "message": { "role": "toolResult", "toolCallId": "c1", "content": [{
                        "type": "text",
                        "text": format!("A: PID {pid} | FIFO /tmp/a-in"),
                    }]},
                }),
            ),
        )
        .expect("fixture");
        (dir, path)
    }

    /// A harmless child of this test, killed when it goes out of scope.
    #[cfg(windows)]
    struct IdleChild(std::process::Child);

    #[cfg(windows)]
    impl IdleChild {
        fn spawn() -> Self {
            let mut command = std::process::Command::new("ping");
            command
                .args(["-n", "120", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            crate::modules::proc::hide_console(&mut command);
            Self(command.spawn().expect("spawn idle child"))
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }

        fn running(&mut self) -> bool {
            self.0.try_wait().expect("try_wait").is_none()
        }
    }

    #[cfg(windows)]
    impl Drop for IdleChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn the_shell_text_helpers_read_commands_and_pids_as_before() {
        assert_eq!(pids_in("A: PID 15010 | FIFO /tmp/a-in"), vec![15010]);
        // The word has to start: `rapid` and `torpid` are not processes.
        assert!(pids_in("a rapid 12 rise").is_empty());
        assert_eq!(pids_in("pid=42"), vec![42]);
        assert!(backgrounds("start_timer_shell A &"));
        assert!(!backgrounds("ls -la"));
        // A shell handed to a shell inside quotes ends its line with the quote: the `&` is still
        // there, and reading only the raw last character left that row out of the strip.
        assert!(backgrounds("bash -c 'sleep 300 &'"));
        assert!(backgrounds("nohup sleep 300 > /dev/null 2>&1 &"));
        assert!(!backgrounds("echo 'no background here'"));
        // `&&` ends a line with `&` and starts nothing in the background.
        assert!(!backgrounds("cargo build && cargo test"));
        // A redirect that ends the line is not a background operator either.
        assert!(!backgrounds("cargo test > log 2>&"));
        assert!(!backgrounds("echo done 2>&1"));
    }

    #[test]
    fn a_pi_launch_without_a_usable_window_produces_no_row() {
        let launched = vec![
            (
                "pid:42".to_string(),
                Launched {
                    kind: "shell",
                    title: "nohup sleep 300 &".to_string(),
                    called_ms: 1_000,
                    at_ms: 2_000,
                },
            ),
            (
                "pid:43".to_string(),
                Launched {
                    kind: "shell",
                    title: "nohup sleep 300 &".to_string(),
                    called_ms: 0,
                    at_ms: 0,
                },
            ),
        ];
        let mut finished = HashSet::new();
        let windows = pi_launch_windows(&launched, &finished);
        assert_eq!(windows.get(&42).map(Vec::len), Some(1));
        assert!(!windows.contains_key(&43));
        finished.insert("pid:42".to_string());
        assert!(pi_launch_windows(&launched, &finished).is_empty());
    }

    #[test]
    fn wave_a_pi_shell_row_and_stop_require_the_same_window_and_membership() {
        use super::super::procs::{shell_access, ShellAccess};
        let pid = 15015;
        let (_dir, path) =
            pi_shell_fixture("2000-01-01T00:00:00.000Z", "2030-01-01T00:00:00.000Z", pid);
        for member in [true, false] {
            let access = |pid, windows: &[_]| {
                shell_access(pid, windows, &member, |_| Some(1_700_000_000_000), |h| *h)
            };
            let panel = pi_rows(&path, &HashMap::from([(pid, 0)]), access).unwrap();
            assert_eq!(panel.jobs.len(), 1);
            assert_eq!(panel.jobs[0].kind, "shell");
            assert_eq!(panel.jobs[0].id, pid.to_string());
            assert_eq!(panel.jobs[0].cancel.as_deref(), member.then_some("pid"));
            let windows = pi_stop_windows(&path, pid).unwrap();
            assert_eq!(access(pid, &windows) == ShellAccess::Stop, member);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_pi_shell_created_after_the_recorded_window_is_not_shown_or_stopped() {
        // The same printed pid, in a window that closed before it started. The row is a memory
        // rather than a control, and the stop refuses instead of taking an unrelated process.
        let mut child = IdleChild::spawn();
        let pid = child.pid();
        let (_dir, path) =
            pi_shell_fixture("2000-01-01T00:00:00.000Z", "2001-01-01T00:00:00.000Z", pid);

        assert!(pi_panel(&path, "fixture").expect("panel").jobs.is_empty());
        let windows = pi_stop_windows(&path, pid).expect("the launch is recorded");
        assert!(super::super::procs::kill_own_tree(pid, &windows, None).is_err());
        assert!(child.running(), "a refused stop leaves the process alone");
    }

    #[cfg(windows)]
    #[test]
    fn a_pi_shell_created_before_a_future_launch_window_is_not_shown_or_stopped() {
        // The mirror of the case above: the process already existed when the recorded call began,
        // so the lower bound refuses it. This is the bound the review found covered only by the
        // pure window test.
        let mut child = IdleChild::spawn();
        let pid = child.pid();
        let (_dir, path) =
            pi_shell_fixture("2030-01-01T00:00:00.000Z", "2031-01-01T00:00:00.000Z", pid);

        assert!(pi_panel(&path, "fixture").expect("panel").jobs.is_empty());
        let windows = pi_stop_windows(&path, pid).expect("the launch is recorded");
        assert!(super::super::procs::kill_own_tree(pid, &windows, None).is_err());
        assert!(child.running(), "a refused stop leaves the process alone");
    }

    fn pi_shell_lines(call: &str, pid: u32, call_at: &str, result_at: &str) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "message",
                "timestamp": call_at,
                "message": { "role": "assistant", "content": [{
                    "type": "toolCall",
                    "id": call,
                    "name": "bash",
                    "arguments": { "command": "nohup start_timer_shell &" },
                }]},
            }),
            serde_json::json!({
                "type": "message",
                "timestamp": result_at,
                "message": { "role": "toolResult", "toolCallId": call, "content": [{
                    "type": "text",
                    "text": format!("shell PID {pid}"),
                }]},
            }),
        )
    }

    #[cfg(windows)]
    #[test]
    fn a_creation_check_budget_does_not_hide_subagent_rows() {
        let children: Vec<IdleChild> = (0..=MAX_JOBS).map(|_| IdleChild::spawn()).collect();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        let mut text = pi_agent_start("c0", "delegate", "2025-12-09T01:15:33.000Z");
        for (index, child) in children.iter().enumerate() {
            text.push_str(&pi_shell_lines(
                &format!("s{index}"),
                child.pid(),
                "2000-01-01T00:00:00.000Z",
                "2001-01-01T00:00:00.000Z",
            ));
        }
        std::fs::write(&path, text).expect("fixture");

        let panel = pi_panel(&path, "fixture").expect("panel");
        // Every shell fails the window on a creation check, so the check budget runs out before
        // the older subagent row is reached. The budget must skip the excess shells, not stop.
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].kind, "agent");
        assert_eq!(panel.jobs[0].title, "delegate");
    }

    #[cfg(windows)]
    #[test]
    fn the_app_process_named_by_a_transcript_is_never_a_stoppable_row() {
        // A tool result can name any number, and this is the one process a stop must never take
        // down. It is live and inside the window, so the self refusal is what has to hold.
        let mine = std::process::id();
        let (_dir, path) =
            pi_shell_fixture("2000-01-01T00:00:00.000Z", "2030-01-01T00:00:00.000Z", mine);
        assert!(pi_panel(&path, "fixture").expect("panel").jobs.is_empty());
        let windows = pi_stop_windows(&path, mine).expect("the launch is recorded");
        assert!(super::super::procs::kill_own_tree(mine, &windows, None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_pi_shell_without_recorded_timestamps_is_not_stoppable() {
        let child = IdleChild::spawn();
        let pid = child.pid();
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("session.jsonl");
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "type": "message",
                    "message": { "role": "assistant", "content": [{
                        "type": "toolCall",
                        "id": "c1",
                        "name": "bash",
                        "arguments": { "command": "nohup start_timer_shell A &" },
                    }]},
                }),
                serde_json::json!({
                    "type": "message",
                    "message": { "role": "toolResult", "toolCallId": "c1", "content": [{
                        "type": "text",
                        "text": format!("A: PID {pid}"),
                    }]},
                }),
            ),
        )
        .expect("fixture");
        assert!(pi_panel(&path, "fixture").expect("panel").jobs.is_empty());
        assert!(pi_stop_windows(&path, pid).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_pid_this_session_never_printed_has_no_stop_window() {
        // Cross-session evidence is not evidence: the requested session's own file has to name
        // the pid, or the stop is refused without touching anything.
        let child = IdleChild::spawn();
        let pid = child.pid();
        let (_dir, path) = pi_shell_fixture(
            "2000-01-01T00:00:00.000Z",
            "2030-01-01T00:00:00.000Z",
            15015,
        );
        assert!(pi_stop_windows(&path, pid).is_err());
    }

    #[test]
    fn dsh_panel_reads_only_the_root_it_is_given() {
        // A temp root with no sessions: the answer is an error naming the session, not
        // `unsupported tool`, and nothing outside the temp dir is touched.
        let root = tempfile::tempdir().expect("temp root");
        let panel = dsh_panel(root.path(), "missing-session");
        assert!(panel.is_err(), "a session that is not on disk is an error, not an empty panel");
        let error = panel.expect_err("error");
        assert!(!error.contains("unsupported tool"), "{error}");
        assert!(error.contains("missing-session"), "{error}");
    }

    #[tokio::test]
    async fn dsh_dispatch_reaches_the_dsh_arm_and_not_the_fallback() {
        // The guard is held across the await, so it is the async-aware lock: a std one would
        // deadlock against a second test taking it on another runtime worker. The env write
        // itself is still short: set, dispatch onto the blocking pool, restore.
        static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _held = ENV.lock().await;
        let root = tempfile::tempdir().expect("temp root");
        let previous = std::env::var_os("DSH_HOME");
        std::env::set_var("DSH_HOME", root.path());
        let result = agent_panel("dsh".into(), "missing-session".into()).await;
        match previous {
            Some(value) => std::env::set_var("DSH_HOME", value),
            None => std::env::remove_var("DSH_HOME"),
        }
        let error = result.expect_err("a missing session is an error");
        assert!(!error.contains("unsupported tool"), "{error}");
    }
}
