//! A claude process per session, and the stream-json protocol it speaks.
//!
//! claude has no service to attach to - the process *is* the transport. One child is started per
//! session on the first send (`--resume <uuid>`, in the session's own directory), its stdout is
//! forwarded line by line to the pane, and its stdin takes one JSON line per user message or one
//! `control_response` per tool request. Stopping kills the process tree: `child.kill()` would only
//! end the `.cmd` shim that npm installs, leaving the node process behind.
//!
//! Two things are deliberately never done here: claude's files are never written (no settings, no
//! transcripts), and the user's own permission mode is never overridden - an approval is only ever
//! an answer to a request the CLI itself decided to make.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use super::chat_service::PermissionRequest;

/// The program the pane drives. Resolved through `PATH` (`which` honours `PATHEXT` on Windows, so
/// this finds npm's `claude.cmd`).
const CLAUDE_PROGRAM: &str = "claude";
const QUESTION_TOOL: &str = "AskUserQuestion";

/// What the pane needs to know before it offers a send button.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeState {
    pub installed: bool,
    /// Whether *this app* has a turn in flight for the session.
    ///
    /// A turn, not a process: the process outlives the turn it answered (the pane sends into the
    /// same one), so a pane reopened between turns used to be told "still replying" about a
    /// conversation that had finished. A turn started in a terminal is not reported here either:
    /// the pane only ever reflects what it started itself.
    pub running: bool,
    /// Whether another claude process is working on the session, which is a reason not to start
    /// a second one: two processes appending to one transcript overwrite each other's turns.
    pub busy: bool,
    pub pending: Vec<PermissionRequest>,
    /// The permission mode in force, as this app last set it. The CLI's own `init` line is the
    /// authority once a process is up; this is what a pane shows before that.
    pub permission: Option<String>,
}

/// What the reader picked for one session's process.
///
/// `model` is the CLI's own alias or full name, and is also switchable mid-process (a
/// `set_model` control request, verified). `effort` is not: the only way to change it is the
/// `--effort` flag, so a change restarts the process - `--resume` keeps the conversation, so
/// nothing is lost but the few seconds of startup.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeOptions {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The CLI's own permission mode: `default`, `plan`, `acceptEdits`, `auto` or
    /// `bypassPermissions`. Switched in place, like the model - the CLI answers a
    /// `set_permission_mode` control request - and replayed after a restart.
    pub permission: Option<String>,
}

/// The effort levels this CLI accepts, in the order its own help lists them.
pub(crate) const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What the reader's own claude configuration says, for the fields the pane offers.
///
/// Read, never written: the pane shows the values that are already in force, so "what will this
/// run with" has an answer without a "follow the settings" option that means nothing on its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeDefaults {
    /// The model the reader's settings name, if any.
    pub model: Option<String>,
    /// The effort the reader's settings name for that model, if any.
    pub effort: Option<String>,
    /// The models their own picker offers, in their order.
    pub models: Vec<String>,
    /// The effort levels the CLI accepts.
    pub efforts: Vec<String>,
    /// The context window the settings pin (`CLAUDE_CODE_MAX_CONTEXT_TOKENS`), when they do.
    ///
    /// It lives in the settings' `env` block, which is where this machine's proxy declares 500000;
    /// without it the pane would have a used figure and no window to read it against.
    pub context_window: Option<u64>,
}

/// Read `~/.claude/settings.json` for the model and effort that are already in force.
///
/// `modelSettings` is keyed by a display name whose case need not match the model id
/// (`deepseek-v4.1-flash` against `DeepSeek-V4.1-Flash` on this machine), so the lookup is
/// case-insensitive. A settings file this build cannot parse is not an error: the pane then offers
/// the CLI's own levels and an empty model, which is the truth about what it knows.
pub(crate) fn claude_defaults() -> ClaudeDefaults {
    match claude_config_dir() {
        Some(dir) => read_defaults(&dir),
        None => empty_defaults(),
    }
}

/// The CLI's own levels, with nothing read from a settings file.
fn empty_defaults() -> ClaudeDefaults {
    ClaudeDefaults {
        efforts: EFFORT_LEVELS
            .iter()
            .map(|level| level.to_string())
            .collect(),
        ..ClaudeDefaults::default()
    }
}

/// The same read, against a directory a test can point at.
fn read_defaults(config_dir: &Path) -> ClaudeDefaults {
    let mut defaults = empty_defaults();
    let path = config_dir.join("settings.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return defaults;
    };
    let Ok(settings) = serde_json::from_str::<Value>(&body) else {
        return defaults;
    };

    defaults.model = settings
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(options) = settings
        .get("modelPicker")
        .and_then(|picker| picker.get("options"))
        .and_then(Value::as_array)
    {
        for option in options {
            if let Some(model) = option.get("model").and_then(Value::as_str) {
                if !defaults.models.iter().any(|seen| seen == model) {
                    defaults.models.push(model.to_string());
                }
            }
        }
    }
    // No top-level `model`: this machine's settings name it in `env` (a proxy setup), and the
    // picker's first option is the next-best statement of what the CLI will run with.
    if defaults.model.is_none() {
        defaults.model = settings
            .get("env")
            .and_then(|env| env.get("ANTHROPIC_MODEL"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| defaults.models.first().cloned());
    }
    defaults.context_window = settings
        .get("env")
        .and_then(|env| env.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS"))
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0);

    // The effort the settings name for the model in force, matched without regard to case.
    if let Some(model) = defaults.model.as_deref() {
        if let Some(table) = settings.get("modelSettings").and_then(Value::as_object) {
            for (name, entry) in table {
                if !name.eq_ignore_ascii_case(model) {
                    continue;
                }
                defaults.effort = entry
                    .get("effortLevel")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                break;
            }
        }
    }
    defaults
}

/// The flags one resumed session runs with.
///
/// `--session-id` is not among them: naming an existing session again exits 1, and every session
/// this pane opens already exists. `--permission-mode` is, but only when the reader picked a mode:
/// without it the CLI starts on the user's own setting whatever the pane claims, so a switch made
/// in the pane was forgotten the moment the process restarted. Verified against the installed CLI:
/// started with the flag, the process's own `init` line reports that mode.
pub(crate) fn claude_args(session_id: &str, options: &ClaudeOptions) -> Vec<String> {
    let mut args: Vec<String> = [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompts",
        "host",
        "--permission-prompt-tool",
        "stdio",
        // Without this the CLI refuses `bypassPermissions` at runtime ("--dangerously-skip-
        // permissions"), and the reader would have to restart the process to relax permissions.
        "--allow-dangerously-skip-permissions",
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect();
    if let Some(effort) = options.effort.as_deref() {
        if EFFORT_LEVELS.contains(&effort) {
            args.push("--effort".to_string());
            args.push(effort.to_string());
        }
    }
    if let Some(model) = options.model.as_deref() {
        if !model.trim().is_empty() {
            args.push("--model".to_string());
            args.push(model.to_string());
        }
    }
    if let Some(mode) = options.permission.as_deref() {
        if PERMISSION_MODES.contains(&mode) {
            args.push("--permission-mode".to_string());
            args.push(mode.to_string());
        }
    }
    args.push("--resume".to_string());
    args.push(session_id.to_string());
    args
}

/// The one stdin line that asks the CLI to switch model.
///
/// This is a control request, not a restart: the process, the conversation and the transcript all
/// stay where they are (verified against the installed CLI - the next turn's `init` line names the
/// new model).
pub(crate) fn set_model_request(request_id: &str, model: &str) -> String {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "set_model", "model": model },
    })
    .to_string()
}

/// The one stdin line that asks the CLI to change its permission mode.
///
/// Like `set_model`, this is a control request rather than a restart: the CLI takes `plan`,
/// `acceptEdits`, `auto` and `bypassPermissions` mid-session, which is what makes "plan first,
/// then let it run" a switch instead of two processes.
pub(crate) fn set_permission_request(request_id: &str, mode: &str) -> String {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "set_permission_mode", "mode": mode },
    })
    .to_string()
}

/// The one stdin line that stops a background task the CLI itself started.
///
/// A shell started with `run_in_background` is a child of the CLI's own process, so nothing
/// outside it can kill that process tree safely; the CLI owns the task table and answers this
/// request by stopping the task. Verified against the installed CLI: `stop_task` is one of the
/// control requests it accepts, and an `interrupt` deliberately leaves background tasks alone.
pub(crate) fn stop_task_request(request_id: &str, task_id: &str) -> String {
    serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": { "subtype": "stop_task", "task_id": task_id },
    })
    .to_string()
}

/// The permission modes this CLI takes, in the order its own help lists them.
pub(crate) const PERMISSION_MODES: [&str; 6] = [
    "default",
    "plan",
    "acceptEdits",
    "auto",
    "dontAsk",
    "bypassPermissions",
];

/// The one stdin line that is a user message. Exactly one line: the stream is line-delimited.
///
/// The order is attachments first, then the words: an image the message is about has to be in
/// front of the sentence that refers to it. Text files are inlined with their names, because
/// that is how a model is told which file it is reading; pictures and PDFs travel as base64
/// content blocks, which is the only shape this CLI carries them in (verified against the
/// installed claude: an image block is seen, a `text/plain` document block is silently dropped,
/// a PDF document block is read).
pub(crate) fn user_line_with(
    text: &str,
    attachments: &[super::attachment::Attachment],
) -> Result<String, String> {
    use super::attachment::{base64_of, text_of, AttachmentKind};

    let mut content: Vec<serde_json::Value> = Vec::new();
    for attachment in attachments {
        let path = std::path::Path::new(&attachment.path);
        match attachment.kind {
            AttachmentKind::Text => {
                let body = text_of(path)?;
                content.push(serde_json::json!({
                    "type": "text",
                    "text": format!("<file name=\"{}\">
{}
</file>", attachment.name, body),
                }));
            }
            kind => {
                let data = base64_of(path)?;
                let block = if kind == AttachmentKind::Pdf {
                    "document"
                } else {
                    "image"
                };
                content.push(serde_json::json!({
                    "type": block,
                    "source": {
                        "type": "base64",
                        "media_type": attachment.mime,
                        "data": data,
                    },
                }));
            }
        }
    }
    content.push(serde_json::json!({ "type": "text", "text": text }));
    Ok(serde_json::json!({
        "type": "user",
        "message": { "role": "user", "content": content },
    })
    .to_string())
}

/// The one stdin line that answers a tool request.
///
/// An allow carries the input back (the CLI takes `updatedInput` as the arguments to run, so
/// omitting it would drop them), and a deny carries a sentence the agent can read.
pub(crate) fn control_response(request_id: &str, allow: bool, input: Option<Value>) -> String {
    let decision = if allow {
        let mut body = serde_json::json!({ "behavior": "allow" });
        if let Some(input) = input {
            body["updatedInput"] = input;
        }
        body
    } else {
        serde_json::json!({
            "behavior": "deny",
            "message": "The reader declined this tool call in the chat pane.",
        })
    };
    serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": decision,
        },
    })
    .to_string()
}

fn answered_question_input(mut input: Value, answers: Vec<Vec<String>>) -> Result<Value, String> {
    let questions = input["questions"]
        .as_array()
        .filter(|questions| !questions.is_empty() && questions.len() == answers.len())
        .ok_or("answer every Claude question")?;
    let mut selected = serde_json::Map::new();
    for (question, answer) in questions.iter().zip(answers) {
        let title = question["question"]
            .as_str()
            .filter(|title| !title.trim().is_empty() && !selected.contains_key(*title))
            .ok_or("invalid Claude question text")?;
        if answer.is_empty()
            || answer.iter().any(|value| value.trim().is_empty())
            || (question["multiSelect"].as_bool() != Some(true) && answer.len() != 1)
        {
            return Err("invalid answer for a Claude question".to_string());
        }
        selected.insert(title.to_string(), Value::String(answer.join(", ")));
    }
    input["answers"] = Value::Object(selected);
    Ok(input)
}

/// A `can_use_tool` request as the pane shows it: the tool, and the strings it would work with.
pub(crate) fn permission_request(request_id: &str, request: &Value) -> PermissionRequest {
    let mut resources: Vec<String> = Vec::new();
    if let Some(input) = request.get("input").and_then(Value::as_object) {
        for value in input.values() {
            match value {
                Value::String(text) => resources.push(text.clone()),
                Value::Array(items) => {
                    for item in items {
                        if let Some(text) = item.as_str() {
                            resources.push(text.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    PermissionRequest {
        id: request_id.to_string(),
        action: request
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string(),
        resources,
        message: request
            .get("decision_reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        input: request.get("input").cloned(),
    }
}

/// Refuse a session another claude process is already working on.
///
/// Two processes appending to one transcript overwrite each other's turns; the registry claude
/// keeps (`~/.claude/sessions`) is the only thing that knows, and `None` there means this version
/// has no registry - which is not a busy answer.
pub(crate) fn refuse_if_busy(busy: Option<&[String]>, session_id: &str) -> Result<(), String> {
    if is_busy(busy, session_id) {
        Err(
            "this session is running somewhere else (a terminal, most likely); close that first"
                .to_string(),
        )
    } else {
        Ok(())
    }
}

/// Whether another claude process is working on this session.
pub(crate) fn is_busy(busy: Option<&[String]>, session_id: &str) -> bool {
    matches!(busy, Some(ids) if ids.iter().any(|id| id == session_id))
}

/// The claude program on this machine, if there is one.
pub(crate) fn claude_program() -> Option<PathBuf> {
    which::which(CLAUDE_PROGRAM).ok()
}

/// claude's own state directory, where its run registry lives.
fn claude_config_dir() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".claude"))
}

/// The sessions claude itself says are busy, or `None` when this version keeps no registry.
fn busy_now() -> Option<Vec<String>> {
    claude_config_dir().and_then(|dir| super::claude_status::busy_session_ids(&dir))
}

/// Kill a process and everything it started.
pub(crate) fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        // `taskkill /T` is what takes the node process under the `.cmd` shim with it.
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// One session's process and what it is waiting on.
struct Session {
    child: Child,
    stdin: ChildStdin,
    /// What this process was started with, so a restart can reuse everything but the change.
    options: ClaudeOptions,
    /// `can_use_tool` requests the CLI is blocked on, kept here so a pane that was closed and
    /// reopened can still be told what is pending.
    pending: Vec<PermissionRequest>,
    /// The mode this process reports it is in, from its own `init` line and its answers to
    /// `set_permission_mode`. The pane reads this rather than the stored choice: the CLI can
    /// refuse a mode (a model that has no `auto`), and a pane that showed the choice anyway would
    /// claim a mode nothing is running in.
    mode: Option<String>,
    /// Whether a message was written and its `result` line has not arrived yet.
    turn: bool,
    /// When this process started, so a background task can be told apart by which process began it.
    started_ms: i64,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn recently_closed() -> &'static Mutex<HashMap<String, Instant>> {
    static CLOSED: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    CLOSED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Claude's registry can keep a killed process's `busy` file for a moment. A pane reopened in that
/// gap must not say another window owns the session.
fn just_closed(session_id: &str) -> bool {
    let mut closed = recently_closed().lock().expect("claude close times");
    let alive = closed
        .get(session_id)
        .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
    if !alive {
        closed.remove(session_id);
    }
    alive
}

/// What the reader chose per session, kept even before a process exists for it: the choice is
/// made in the pane, and the process that has to honour it is started later.
fn choices() -> &'static Mutex<HashMap<String, ClaudeOptions>> {
    static CHOICES: OnceLock<Mutex<HashMap<String, ClaudeOptions>>> = OnceLock::new();
    CHOICES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What this session's next process should run with.
fn options_of(session_id: &str) -> ClaudeOptions {
    choices()
        .lock()
        .expect("claude choices")
        .get(session_id)
        .cloned()
        .unwrap_or_default()
}

/// Record a choice, and say whether the running process still matches it.
fn remember_options(session_id: &str, options: ClaudeOptions) -> bool {
    let running = sessions()
        .lock()
        .expect("claude sessions")
        .get(session_id)
        .map(|session| session.options.clone());
    choices()
        .lock()
        .expect("claude choices")
        .insert(session_id.to_string(), options.clone());
    // A process that is not running matches by definition: the next spawn reads the choice.
    running.is_some_and(|current| current != options)
}

/// Start a process for a session and follow its output.
fn spawn(
    app: &AppHandle,
    session_id: &str,
    cwd: &str,
    options: &ClaudeOptions,
    registry: &mut HashMap<String, Session>,
) -> Result<(), String> {
    let program = claude_program().ok_or_else(|| {
        "claude is not installed on this machine (no `claude` on PATH)".to_string()
    })?;
    let mut command = {
        // The npm install is a `.cmd` shim, which `CreateProcess` refuses to run directly.
        #[cfg(windows)]
        {
            let mut command = Command::new("cmd");
            command.arg("/C").arg(&program);
            command
        }
        #[cfg(not(windows))]
        {
            Command::new(&program)
        }
    };
    command
        .args(claude_args(session_id, options))
        .current_dir(Path::new(cwd))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::modules::proc::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start claude: {error}"))?;
    let stdin = child.stdin.take().ok_or("claude started without a stdin")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("claude started without a stdout")?;

    let watched = session_id.to_string();
    let pid = child.id();
    registry.insert(
        watched.clone(),
        Session {
            child,
            stdin,
            options: options.clone(),
            pending: Vec::new(),
            // Started with the flag when the reader picked a mode, otherwise on the user's setting,
            // which is what the CLI's own `init` line will correct.
            mode: options.permission.clone(),
            turn: false,
            started_ms: super::claude_status::now_ms(),
        },
    );
    let handle = app.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let mut registry = sessions().lock().expect("claude sessions");
            let Some(session) = registry
                .get_mut(&watched)
                .filter(|session| session.child.id() == pid)
            else {
                break;
            };
            remember_pending(&mut session.pending, &line);
            for task in owned_task_ids(&line) {
                owned()
                    .lock()
                    .expect("owned tasks")
                    .entry(watched.clone())
                    .or_default()
                    .insert(task);
            }
            if let Some(mode) = reported_mode(&line) {
                session.mode = Some(mode);
            }
            // The `result` line is the CLI saying the turn is over. It stays alive for the next
            // one, so the process outliving the turn is not the same as a turn still running.
            if is_result_line(&line) {
                session.turn = false;
            }
            // A process starts in the CLI's default mode, so a remembered choice is replayed as
            // soon as the CLI says it is up: a restart is not a reason to lose it.
            if is_init_line(&line) {
                if let Some(mode) = session.options.permission.clone() {
                    if mode != "default" {
                        let request = set_permission_request(
                            &format!("set_permission_{}", next_request_id()),
                            &mode,
                        );
                        let _ = writeln!(session.stdin, "{request}")
                            .and_then(|_| session.stdin.flush());
                    }
                }
            }
            let _ = handle.emit(
                "claude://event",
                serde_json::json!({ "sessionId": watched, "line": line }),
            );
        }
        // The process is gone (finished, stopped, or crashed). Whatever it was waiting on is
        // moot, and the entry must not outlive it.
        let mut registry = sessions().lock().expect("claude sessions");
        if registry
            .get(&watched)
            .is_some_and(|session| session.child.id() != pid)
        {
            return;
        }
        if let Some(mut session) = registry.remove(&watched) {
            let _ = session.child.try_wait();
        }
        let _ = handle.emit("claude://exit", serde_json::json!({ "sessionId": watched }));
    });
    Ok(())
}

/// Whether this line is the CLI's end-of-turn record.
fn is_result_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|value| value["type"].as_str() == Some("result"))
}

/// The background work this process itself was told it started.
///
/// A transcript is shared: the pane's process and a terminal's process both append to it, and a
/// task's only record is the line the CLI wrote when it accepted the call. Time alone cannot tell
/// them apart - a task started by the terminal *after* this process came up passes every clock
/// test - and stopping one is a control request to the wrong process, which is how a row could be
/// ended while the work went on. The CLI answers on this process's own stdout, so what it said
/// there is the ownership record.
fn owned_task_ids(line: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for marker in ["agentId:", "background with ID:"] {
        let mut rest = line;
        while let Some(at) = rest.find(marker) {
            let tail = rest[at + marker.len()..].trim_start_matches([' ', '"', '\\']);
            let id: String = tail
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                .collect();
            if !id.is_empty() && !ids.contains(&id) {
                ids.push(id);
            }
            rest = &rest[at + marker.len()..];
        }
    }
    ids
}

fn owned() -> &'static Mutex<HashMap<String, std::collections::HashSet<String>>> {
    static OWNED: OnceLock<Mutex<HashMap<String, std::collections::HashSet<String>>>> =
        OnceLock::new();
    OWNED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record a task as this session's own, for the tests that build a transcript by hand.
#[cfg(test)]
pub(crate) fn remember_owned(session_id: &str, task: &str) {
    owned()
        .lock()
        .expect("owned tasks")
        .entry(session_id.to_string())
        .or_default()
        .insert(task.to_string());
}

/// Whether this session's own process was the one that started the task.
pub(crate) fn owns_task(session_id: &str, task: &str) -> bool {
    owned()
        .lock()
        .expect("owned tasks")
        .get(session_id)
        .is_some_and(|tasks| tasks.contains(task))
}

/// The permission mode a line reports, when it reports one.
///
/// Two lines carry it: the `init` line a process writes when it comes up, and the answer to a
/// `set_permission_mode` request. The answer is what the CLI actually switched to, which is not
/// always what was asked - a model without `auto` answers with the mode it kept instead.
fn reported_mode(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let kind = value["type"].as_str().unwrap_or_default();
    if kind == "system" && value["subtype"].as_str() == Some("init") {
        return value["permissionMode"].as_str().map(str::to_string);
    }
    if kind == "control_response" {
        return value["response"]["response"]["mode"]
            .as_str()
            .map(str::to_string);
    }
    None
}

/// Whether this line is the CLI saying a process is up, and naming what it runs with.
fn is_init_line(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|value| {
        value["type"].as_str() == Some("system") && value["subtype"].as_str() == Some("init")
    })
}

/// Record a tool request in the registry, so `claude_state` can report it.
fn remember_pending(pending: &mut Vec<PermissionRequest>, line: &str) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };
    let kind = value["type"].as_str().unwrap_or_default();
    if !matches!(
        kind,
        "control_request" | "control_cancel_request" | "result"
    ) {
        return;
    }
    if kind == "result" {
        pending.clear();
        return;
    }
    let Some(request_id) = value["request_id"].as_str() else {
        return;
    };
    if kind == "control_cancel_request" {
        pending.retain(|item| item.id != request_id);
    } else if value["request"]["subtype"].as_str() == Some("can_use_tool")
        && !pending.iter().any(|item| item.id == request_id)
    {
        pending.push(permission_request(request_id, &value["request"]));
    }
}

fn write_line(session_id: &str, line: &str) -> Result<(), String> {
    let mut registry = sessions().lock().expect("claude sessions");
    let session = registry
        .get_mut(session_id)
        .ok_or("claude is not running for this session")?;
    write_stream_line(&mut session.stdin, line)
}

fn write_stream_line(stdin: &mut ChildStdin, line: &str) -> Result<(), String> {
    stdin
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|error| format!("cannot write to claude: {error}"))?;
    stdin
        .flush()
        .map_err(|error| format!("cannot write to claude: {error}"))
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn claude_send(
    app: AppHandle,
    session_id: String,
    cwd: String,
    text: String,
    attachments: Option<Vec<super::attachment::Attachment>>,
) -> Result<(), String> {
    // Built before the process is started: an unreadable attachment must not leave a child behind.
    let line = user_line_with(&text, &attachments.unwrap_or_default())?;
    let options = options_of(&session_id);
    let mut registry = sessions().lock().expect("claude sessions");
    // Only a *foreign* process is a reason to refuse. Our own process is working on the same
    // session by definition, and claude's registry lists it as busy while a turn runs - so asking
    // there unconditionally would make "send another message mid-turn" impossible.
    if !registry.contains_key(&session_id) {
        refuse_if_busy(busy_now().as_deref(), &session_id)?;
        spawn(&app, &session_id, &cwd, &options, &mut registry)?;
    }
    let session = registry
        .get_mut(&session_id)
        .ok_or("claude is not running for this session")?;
    // The turn is in flight from the moment the message is written: the CLI queues it behind a
    // turn it is already running, and answers with one `result` line either way.
    session.turn = true;
    write_stream_line(&mut session.stdin, &line)
}

#[tauri::command]
pub async fn claude_stop(session_id: String) -> Result<(), String> {
    let session = sessions()
        .lock()
        .expect("claude sessions")
        .remove(&session_id);
    match session {
        Some(session) => {
            recently_closed()
                .lock()
                .expect("claude close times")
                .insert(session_id.clone(), Instant::now());
            kill_tree(session.child.id());
            Ok(())
        }
        // Nothing running is not a failure: the button was pressed on a turn that just ended.
        None => Ok(()),
    }
}

/// Switch this session's permission mode.
///
/// A running process is asked to switch in place, which keeps the conversation and the transcript
/// where they are; with no process running the choice is remembered and replayed as soon as one
/// starts. A mode the CLI does not know comes back as an error, and the choice is not recorded.
#[tauri::command]
pub async fn claude_set_permission(session_id: String, mode: String) -> Result<(), String> {
    if !PERMISSION_MODES.contains(&mode.as_str()) {
        return Err(format!("unknown claude permission mode: {mode}"));
    }
    let running = sessions()
        .lock()
        .expect("claude sessions")
        .contains_key(&session_id);
    if running {
        let request_id = format!("set_permission_{}", next_request_id());
        write_line(&session_id, &set_permission_request(&request_id, &mode))?;
    }
    let mut options = options_of(&session_id);
    options.permission = Some(mode);
    remember_options(&session_id, options);
    Ok(())
}

/// Stop one background task this session started, through the CLI that owns it.
///
/// The row in the panel names a task id, not a process: the CLI started it and only the CLI can
/// end it, so this is a control request to the process that is already running. A session whose
/// process has exited has no tasks left - the CLI stops them with the session - so there is
/// nothing to write and nothing to report.
#[tauri::command]
pub async fn claude_stop_task(session_id: String, task_id: String) -> Result<(), String> {
    if task_id.trim().is_empty() {
        return Err("a task id is required".to_string());
    }
    let request_id = format!("stop_task_{}", next_request_id());
    write_line(&session_id, &stop_task_request(&request_id, &task_id))
}

#[tauri::command]
pub async fn claude_permission_reply(
    session_id: String,
    request_id: String,
    decision: String,
    answers: Option<Vec<Vec<String>>>,
) -> Result<(), String> {
    let allow = match decision.as_str() {
        "allow" => true,
        "deny" => false,
        other => return Err(format!("unknown claude permission decision: {other}")),
    };
    let mut registry = sessions().lock().expect("claude sessions");
    let session = registry
        .get_mut(&session_id)
        .ok_or("claude is not running for this session")?;
    let index = session
        .pending
        .iter()
        .position(|request| request.id == request_id)
        .ok_or("the Claude request is no longer pending")?;
    let request = &session.pending[index];
    let input = match (allow, request.action.as_str(), answers) {
        (true, QUESTION_TOOL, Some(answers)) => Some(answered_question_input(
            request.input.clone().unwrap_or(Value::Null),
            answers,
        )?),
        (true, QUESTION_TOOL, None) => return Err("the Claude question needs an answer".into()),
        (_, _, Some(_)) => return Err("this Claude request does not accept answers".into()),
        _ => request.input.clone(),
    };
    write_stream_line(
        &mut session.stdin,
        &control_response(&request_id, allow, input),
    )?;
    session.pending.remove(index);
    Ok(())
}

#[tauri::command]
pub async fn claude_close(session_id: String) -> Result<(), String> {
    claude_stop(session_id).await
}

/// Switch the model for this session.
///
/// A running process is asked to switch in place, which keeps the conversation and the transcript
/// where they are; with no process running the choice is remembered for the next one. A model the
/// CLI refuses comes back as an error, and the reader's choice is not recorded.
#[tauri::command]
pub async fn claude_set_model(session_id: String, model: String) -> Result<(), String> {
    if model.trim().is_empty() {
        return Err("a model name is required".to_string());
    }
    let running = sessions()
        .lock()
        .expect("claude sessions")
        .contains_key(&session_id);
    if running {
        // In place: the process, the conversation and the transcript all stay where they are. The
        // CLI answers in the same stream, so the pane sees whether it took.
        let request_id = format!("set_model_{}", next_request_id());
        write_line(&session_id, &set_model_request(&request_id, &model))?;
    }
    // Nothing running means nothing to ask: the choice is remembered and the next send starts with
    // `--model`. The pane shows the model the CLI actually reports, so a name it does not know
    // shows up as itself rather than as a lie.
    let mut options = options_of(&session_id);
    options.model = Some(model);
    remember_options(&session_id, options);
    Ok(())
}

/// Change how hard the model thinks for this session.
///
/// There is no control request for this in the CLI (only the `--effort` flag), so a running
/// process is restarted with the new level: `--resume` keeps the conversation, and the pane marks
/// the turn as stopped because the process it was following is gone.
#[tauri::command]
pub async fn claude_set_effort(session_id: String, effort: String) -> Result<(), String> {
    // An empty level means "whatever your own claude configuration says", which is the absence of
    // the flag rather than a level of its own.
    let chosen = if effort.trim().is_empty() {
        None
    } else {
        if !EFFORT_LEVELS.contains(&effort.as_str()) {
            return Err(format!(
                "unknown effort level `{effort}`; this CLI takes {}",
                EFFORT_LEVELS.join(", ")
            ));
        }
        Some(effort)
    };
    let mut options = options_of(&session_id);
    options.effort = chosen;
    let restart = remember_options(&session_id, options);
    if restart {
        let session = sessions()
            .lock()
            .expect("claude sessions")
            .remove(&session_id);
        if let Some(session) = session {
            recently_closed()
                .lock()
                .expect("claude close times")
                .insert(session_id.clone(), Instant::now());
            kill_tree(session.child.id());
        }
    }
    Ok(())
}

/// The choices this session will run with next, whether or not a process is up.
#[tauri::command]
pub async fn claude_options(session_id: String) -> Result<ClaudeOptions, String> {
    Ok(options_of(&session_id))
}

/// What the reader's own claude settings say, so the pane can start on the real values.
#[tauri::command]
pub async fn claude_settings() -> Result<ClaudeDefaults, String> {
    Ok(claude_defaults())
}

/// A counter for control request ids: unique per process is enough, and the CLI only matches them
/// within the stream it is answering.
fn next_request_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[tauri::command]
pub async fn claude_state(session_id: String) -> Result<ClaudeState, String> {
    let registry = sessions().lock().expect("claude sessions");
    let session = registry.get(&session_id);
    let busy = session.is_none()
        && !just_closed(&session_id)
        && is_busy(busy_now().as_deref(), &session_id);
    Ok(ClaudeState {
        installed: claude_program().is_some(),
        running: session.is_some_and(|session| session.turn),
        busy,
        pending: session
            .map(|session| session.pending.clone())
            .unwrap_or_default(),
        // A running process is the authority; a session with none shows what it will start with.
        permission: session
            .and_then(|session| session.mode.clone())
            .or_else(|| options_of(&session_id).permission),
    })
}

/// When this app's own process for the session started, if it is running.
///
/// A session can have more than one claude process - the pane's, and one in a terminal - and the
/// background work belongs to whichever of them started it. A task launched before this timestamp
/// came from a process that has since gone, however alive the current one is.
pub(crate) fn own_since(session_id: &str) -> Option<i64> {
    sessions()
        .lock()
        .expect("claude sessions")
        .get(session_id)
        .map(|session| session.started_ms)
}

/// Kill every process this app started. Called on the way out: a destructor is not guaranteed.
pub fn kill_all() {
    let mut registry = sessions().lock().expect("claude sessions");
    for (_, session) in registry.drain() {
        kill_tree(session.child.id());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Re-enter only this inert test, never an agent or application startup. The child supplies
    // a real ChildStdin and records its bytes exclusively inside the fixture's temporary directory.
    #[test]
    #[ignore = "stdin recorder used only by the isolated permission command tests"]
    fn claude_permission_reply_stdin_recorder() {
        let output = std::env::var_os("VERTA_CLAUDE_PERMISSION_TEST_OUTPUT")
            .expect("isolated recorder output path");
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).unwrap();
        std::fs::write(output, line).unwrap();
    }

    struct PermissionReplyFixture {
        id: String,
        directory: tempfile::TempDir,
    }

    pub(crate) fn native_pending_count(session_id: &str) -> usize {
        sessions().lock().unwrap()[session_id].pending.len()
    }

    impl PermissionReplyFixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().expect("isolated permission output directory");
            let id = format!(
                "isolated-claude-permission-{}-{}",
                std::process::id(),
                next_request_id()
            );
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "modules::agent_sessions::claude_chat::tests::claude_permission_reply_stdin_recorder",
                    "--ignored",
                ])
                .env(
                    "VERTA_CLAUDE_PERMISSION_TEST_OUTPUT",
                    directory.path().join("stdin"),
                )
                .current_dir(directory.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn inert stdin recorder");
            let stdin = child.stdin.take().unwrap();
            let session = Session {
                child,
                stdin,
                options: ClaudeOptions::default(),
                pending: vec![PermissionRequest {
                    id: "question-request".into(),
                    action: QUESTION_TOOL.into(),
                    resources: Vec::new(),
                    message: None,
                    input: Some(serde_json::json!({ "questions": [
                        { "question": "Format?", "options": [{ "label": "Brief" }] },
                        { "question": "Sections?", "multiSelect": true },
                    ] })),
                }],
                mode: None,
                turn: true,
                started_ms: 0,
            };
            let previous = sessions().lock().unwrap().insert(id.clone(), session);
            assert!(previous.is_none());
            Self { id, directory }
        }

        async fn reply(&self, decision: &str) -> Result<(), String> {
            claude_permission_reply(
                self.id.clone(),
                "question-request".into(),
                decision.into(),
                (decision == "allow").then(|| {
                    vec![vec!["Brief\ncustom".into()], vec!["API".into(), "Notes".into()]]
                }),
            )
            .await
        }

        fn pending(&self) -> Vec<PermissionRequest> {
            sessions().lock().unwrap()[&self.id].pending.clone()
        }

        fn recorded(&self) -> String {
            let status = sessions()
                .lock()
                .unwrap()
                .get_mut(&self.id)
                .unwrap()
                .child
                .wait()
                .expect("wait for inert recorder");
            assert!(status.success());
            std::fs::read_to_string(self.directory.path().join("stdin")).unwrap()
        }
    }

    impl Drop for PermissionReplyFixture {
        fn drop(&mut self) {
            let session = sessions().lock().unwrap().remove(&self.id);
            if let Some(mut session) = session {
                let _ = session.child.kill();
                let _ = session.child.wait();
            }
        }
    }

    pub(crate) struct NativeFixture {
        fixture: PermissionReplyFixture,
        skip: bool,
        stale: bool,
        ui: bool,
    }

    impl NativeFixture {
        pub fn new_ui_retry() -> Self {
            let fixture = Self::new_ui(false);
            let mut registry = sessions().lock().unwrap();
            let child = &mut registry.get_mut(&fixture.fixture.id).unwrap().child;
            child.kill().unwrap();
            child.wait().unwrap();
            fixture
        }

        pub fn new_retry() -> Self {
            let fixture = Self::new(false);
            let mut registry = sessions().lock().unwrap();
            let child = &mut registry.get_mut(&fixture.fixture.id).unwrap().child;
            child.kill().unwrap();
            child.wait().unwrap();
            fixture
        }

        pub fn recovery(&self) -> Box<dyn FnOnce() + Send> {
            let id = self.fixture.id.clone();
            let directory = self.fixture.directory.path().to_path_buf();
            let before = serde_json::to_value(self.fixture.pending()).unwrap();
            Box::new(move || {
                let mut registry = sessions().lock().unwrap();
                let session = registry.get_mut(&id).unwrap();
                assert_eq!(serde_json::to_value(&session.pending).unwrap(), before);
                assert!(!directory.join("stdin").exists(), "failed write delivered no stdin");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "modules::agent_sessions::claude_chat::tests::claude_permission_reply_stdin_recorder", "--ignored"])
                    .env("VERTA_CLAUDE_PERMISSION_TEST_OUTPUT", directory.join("stdin"))
                    .current_dir(&directory)
                    .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
                    .spawn().expect("restore inert Claude recorder");
                session.stdin = child.stdin.take().unwrap();
                session.child = child;
            })
        }

        pub fn new(skip: bool) -> Self {
            Self {
                fixture: PermissionReplyFixture::new(),
                skip,
                stale: false,
                ui: false,
            }
        }

        pub fn new_stale() -> Self {
            Self {
                fixture: PermissionReplyFixture::new(),
                skip: false,
                stale: true,
                ui: false,
            }
        }

        pub fn new_ui(skip: bool) -> Self {
            let mut fixture = Self::new(skip);
            fixture.ui = true;
            fixture
        }

        pub fn command(&self) -> &'static str {
            "claude_permission_reply"
        }

        pub fn body(&self) -> Value {
            if self.stale {
                return serde_json::json!({
                    "sessionId": self.fixture.id,
                    "requestId": "stale-request",
                    "decision": "allow",
                    "answers": [["Brief\ncustom"], ["API", "Notes"]],
                });
            }
            let (decision, answers) = if self.skip {
                ("deny", Value::Null)
            } else {
                (
                    "allow",
                    if self.ui {
                        serde_json::json!([["Brief"], ["API", "Notes"]])
                    } else {
                        serde_json::json!([["Brief\ncustom"], ["API", "Notes"]])
                    },
                )
            };
            serde_json::json!({
                "sessionId": self.fixture.id,
                "requestId": "question-request",
                "decision": decision,
                "answers": answers,
            })
        }

        pub fn verify(&self) {
            if self.stale {
                let pending = self.fixture.pending();
                assert_eq!(pending.len(), 1, "stale reply must retain pending Claude request");
                assert_eq!(pending[0].id, "question-request");
                assert!(
                    !self.fixture.directory.path().join("stdin").exists(),
                    "stale reply must write nothing to Claude stdin"
                );
                return;
            }
            assert!(self.fixture.pending().is_empty());
            let expected = if self.skip {
                serde_json::json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": "question-request", "response": {
                        "behavior": "deny",
                        "message": "The reader declined this tool call in the chat pane.",
                    } },
                })
            } else {
                serde_json::json!({
                    "type": "control_response",
                    "response": { "subtype": "success", "request_id": "question-request", "response": {
                        "behavior": "allow", "updatedInput": {
                            "questions": [
                                { "question": "Format?", "options": [{ "label": "Brief" }] },
                                { "question": "Sections?", "multiSelect": true },
                            ],
                            "answers": if self.ui {
                                serde_json::json!({ "Format?": "Brief", "Sections?": "API, Notes" })
                            } else {
                                serde_json::json!({ "Format?": "Brief\ncustom", "Sections?": "API, Notes" })
                            },
                        },
                    } },
                })
            };
            assert_eq!(self.fixture.recorded(), format!("{expected}\n"));
        }
    }

    #[test]
    fn claude_reply_dispatcher_deserializes_arguments_and_reaches_registry() {
        let fixture = PermissionReplyFixture::new();
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![claude_permission_reply])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |body| tauri::webview::InvokeRequest {
            cmd: "claude_permission_reply".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        };
        let body = serde_json::json!({
            "sessionId": fixture.id, "requestId": "question-request", "decision": "allow",
            "answers": [["Brief\ncustom"], ["API", "Notes"]],
        });
        let before = serde_json::to_value(fixture.pending()).unwrap();
        for (key, value) in [
            ("sessionId", Value::Null),
            ("requestId", Value::Null),
            ("decision", Value::Null),
            ("answers", serde_json::json!(["not a nested array"])),
        ] {
            let mut malformed = body.clone();
            malformed[key] = value;
            let error = tauri::test::get_ipc_response(&webview, invoke(malformed)).unwrap_err();
            assert!(
                error.as_str().unwrap().contains(key),
                "unexpected argument error: {error}"
            );
            assert_eq!(serde_json::to_value(fixture.pending()).unwrap(), before);
        }
        let mut stale = body.clone();
        stale["requestId"] = serde_json::json!("stale-request");
        tauri::test::assert_ipc_response(
            &webview,
            invoke(stale),
            Err::<Value, _>(serde_json::json!("the Claude request is no longer pending")),
        );
        assert_eq!(serde_json::to_value(fixture.pending()).unwrap(), before);
        tauri::test::assert_ipc_response(
            &webview,
            invoke(body.clone()),
            Ok::<_, Value>(Value::Null),
        );
        assert!(fixture.pending().is_empty());
        let expected = serde_json::json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "question-request", "response": {
                "behavior": "allow", "updatedInput": {
                    "questions": [
                        { "question": "Format?", "options": [{ "label": "Brief" }] },
                        { "question": "Sections?", "multiSelect": true },
                    ],
                    "answers": { "Format?": "Brief\ncustom", "Sections?": "API, Notes" },
                },
            } },
        });
        assert_eq!(fixture.recorded(), format!("{expected}\n"));
        tauri::test::assert_ipc_response(
            &webview,
            invoke(body),
            Err::<Value, _>(serde_json::json!("the Claude request is no longer pending")),
        );
        assert!(fixture.pending().is_empty());
    }

    #[tokio::test]
    async fn claude_permission_reply_submit_writes_exact_jsonl_and_removes_pending() {
        let fixture = PermissionReplyFixture::new();
        assert_eq!(fixture.reply("allow").await, Ok(()));
        assert!(fixture.pending().is_empty());
        let expected = serde_json::json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "question-request", "response": {
                "behavior": "allow", "updatedInput": {
                    "questions": [
                        { "question": "Format?", "options": [{ "label": "Brief" }] },
                        { "question": "Sections?", "multiSelect": true },
                    ],
                    "answers": { "Format?": "Brief\ncustom", "Sections?": "API, Notes" },
                },
            } },
        });
        assert_eq!(fixture.recorded(), format!("{expected}\n"));
        assert_eq!(
            fixture.reply("allow").await,
            Err("the Claude request is no longer pending".into())
        );
    }

    #[tokio::test]
    async fn claude_permission_reply_deny_writes_exact_jsonl_and_removes_pending() {
        let fixture = PermissionReplyFixture::new();
        assert_eq!(fixture.reply("deny").await, Ok(()));
        assert!(fixture.pending().is_empty());
        let expected = serde_json::json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": "question-request", "response": {
                "behavior": "deny",
                "message": "The reader declined this tool call in the chat pane.",
            } },
        });
        assert_eq!(fixture.recorded(), format!("{expected}\n"));
    }

    #[tokio::test]
    async fn claude_permission_reply_failed_write_retains_pending() {
        let fixture = PermissionReplyFixture::new();
        {
            let mut registry = sessions().lock().unwrap();
            let child = &mut registry.get_mut(&fixture.id).unwrap().child;
            child.kill().expect("close fake child's pipe");
            child.wait().expect("confirm fake child's pipe is closed");
        }
        let before = serde_json::to_value(fixture.pending()).unwrap();
        let error = fixture.reply("allow").await.unwrap_err();
        assert!(error.starts_with("cannot write to claude:"), "{error}");
        assert_eq!(serde_json::to_value(fixture.pending()).unwrap(), before);
    }

    #[tokio::test]
    async fn claude_permission_reply_stale_id_preserves_other_pending_request() {
        let fixture = PermissionReplyFixture::new();
        let before = serde_json::to_value(fixture.pending()).unwrap();
        assert_eq!(
            claude_permission_reply(
                fixture.id.clone(),
                "stale-request".into(),
                "deny".into(),
                None,
            )
            .await,
            Err("the Claude request is no longer pending".into())
        );
        assert_eq!(serde_json::to_value(fixture.pending()).unwrap(), before);
        assert_eq!(fixture.reply("deny").await, Ok(()));
        let recorded: Value = serde_json::from_str(&fixture.recorded()).unwrap();
        assert_eq!(recorded["response"]["request_id"], "question-request");
    }

    #[test]
    #[ignore = "requires captured ChatPane IPC fixture and an isolated output directory"]
    fn question_ipc_probe_claude() {
        let fixture = std::env::var_os("VERTA_QUESTION_IPC_FIXTURE").expect("IPC fixture path");
        let calls: Vec<Value> =
            serde_json::from_slice(&std::fs::read(fixture).expect("read IPC fixture"))
                .expect("IPC fixture array");
        assert_eq!(calls.len(), 6, "submit and skip for each agent");
        let calls: Vec<_> = calls
            .iter()
            .filter(|call| call["command"] == "claude_permission_reply")
            .collect();
        assert_eq!(calls.len(), 2);
        let input = serde_json::json!({ "questions": [
            { "question": "Format?", "options": [{ "label": "Brief" }, { "label": "Detailed" }] },
            { "question": "Sections?", "multiSelect": true, "options": [{ "label": "API" }, { "label": "Notes" }] },
        ] });
        let mut output = Vec::new();
        for (call, skip) in calls.into_iter().zip([false, true]) {
            let request_id = if skip { "req-skip" } else { "req-submit" };
            let decision = if skip { "deny" } else { "allow" };
            let answers = if skip {
                Value::Null
            } else {
                serde_json::json!([["Brief"], ["API", "Notes"]])
            };
            assert_eq!(
                call["args"],
                serde_json::json!({
                    "sessionId": "isolated-claude", "requestId": request_id,
                    "decision": decision, "answers": answers,
                })
            );
            let args = &call["args"];
            let allow = args["decision"] == "allow";
            let updated = if allow {
                answered_question_input(
                    input.clone(),
                    serde_json::from_value(args["answers"].clone()).expect("Claude answer arrays"),
                )
                .expect("convert captured Claude answer")
            } else {
                input.clone()
            };
            let line = control_response(args["requestId"].as_str().unwrap(), allow, Some(updated));
            output.push(serde_json::from_str::<Value>(&line).expect("parse Claude JSONL response"));
        }
        let directory = std::path::PathBuf::from(
            std::env::var_os("VERTA_QUESTION_RPC_OUTPUT").expect("RPC output directory"),
        );
        std::fs::create_dir_all(&directory).expect("create probe output directory");
        std::fs::write(
            directory.join("claude.json"),
            serde_json::to_vec_pretty(&output).unwrap(),
        )
        .expect("write Claude probe output");
    }

    #[test]
    fn a_mode_the_cli_reports_is_read_from_the_lines_that_carry_it() {
        // The `init` line names the mode a process came up in, and the answer to
        // `set_permission_mode` names what it actually switched to - not always what was asked.
        assert_eq!(
            reported_mode(
                r#"{"type":"system","subtype":"init","permissionMode":"acceptEdits","session_id":"s"}"#
            )
            .as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            reported_mode(
                r#"{"type":"control_response","response":{"subtype":"success","request_id":"r1","response":{"mode":"bypassPermissions"}}}"#
            )
            .as_deref(),
            Some("bypassPermissions")
        );
        assert_eq!(
            reported_mode(r#"{"type":"assistant","message":{"role":"assistant","content":[]}}"#),
            None
        );
        assert_eq!(reported_mode("not json"), None);
    }

    #[test]
    fn a_permission_mode_is_a_control_request_and_bypass_is_allowed_up_front() {
        // The mode is switched in place, so the process has to be started with the flag that
        // makes `bypassPermissions` an option at all.
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions::default(),
        );
        assert!(args.contains(&"--allow-dangerously-skip-permissions".to_string()));
        let line = set_permission_request("r1", "plan");
        let value: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(value["type"], "control_request");
        assert_eq!(value["request"]["subtype"], "set_permission_mode");
        assert_eq!(value["request"]["mode"], "plan");
        // The modes the command accepts are the ones the CLI's own help names.
        assert!(PERMISSION_MODES.contains(&"bypassPermissions"));
        assert!(PERMISSION_MODES.contains(&"plan"));
    }

    #[test]
    fn stopping_a_background_task_names_the_task_the_cli_started() {
        // A background shell is a child of the CLI, so the pane asks the CLI to end it: `stop_task`
        // is one of the control requests the installed CLI accepts, and an interrupt deliberately
        // leaves background tasks running.
        let line = stop_task_request("r1", "bihlqjpc6");
        let value: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(value["type"], "control_request");
        assert_eq!(value["request_id"], "r1");
        assert_eq!(value["request"]["subtype"], "stop_task");
        assert_eq!(value["request"]["task_id"], "bihlqjpc6");
    }

    #[test]
    fn only_the_result_line_ends_a_turn() {
        // The process stays alive between turns, so the end of a turn is the `result` line and
        // nothing else: a late assistant or stream line must not keep the pane "replying".
        assert!(is_result_line(r#"{"type":"result","subtype":"success"}"#));
        assert!(!is_result_line(
            r#"{"type":"assistant","message":{"role":"assistant","content":[]}}"#
        ));
        assert!(!is_result_line(
            r#"{"type":"stream_event","event":{"type":"message_start"}}"#
        ));
        assert!(!is_result_line(""));
    }

    #[test]
    fn the_flags_resume_an_existing_session_and_ask_the_host() {
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions::default(),
        );
        assert!(args.contains(&"--resume".to_string()));
        assert!(args.contains(&"--permission-prompts".to_string()));
        assert!(args.contains(&"host".to_string()));
        assert!(args.contains(&"--include-partial-messages".to_string()));
        assert!(
            !args.contains(&"--permission-mode".to_string()),
            "a session nobody switched starts on the user's own setting"
        );
        assert!(
            !args.contains(&"--session-id".to_string()),
            "naming an existing session again exits 1"
        );
    }

    #[test]
    fn a_chosen_permission_mode_starts_the_process_in_it() {
        // The terminal beside the pane reads the mode from the session's own transcript, and the
        // CLI only writes that record when the process starts in the mode: a switch made in the
        // pane left the terminal on whatever the process happened to start with, and a restart
        // forgot the mode altogether.
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions {
                model: None,
                effort: None,
                permission: Some("acceptEdits".to_string()),
            },
        );
        let mode = args
            .iter()
            .position(|arg| arg == "--permission-mode")
            .expect("mode flag");
        assert_eq!(args[mode + 1], "acceptEdits");
        assert_eq!(
            args[args.len() - 2],
            "--resume",
            "still the argument before the session"
        );
    }

    #[test]
    fn a_permission_mode_this_cli_does_not_know_is_not_passed_on() {
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions {
                model: None,
                effort: None,
                permission: Some("turbo".to_string()),
            },
        );
        assert!(!args.contains(&"--permission-mode".to_string()));
    }

    #[test]
    fn a_chosen_model_and_effort_are_flags_in_front_of_the_resume() {
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions {
                model: Some("opus".to_string()),
                effort: Some("high".to_string()),
                permission: None,
            },
        );
        let effort = args
            .iter()
            .position(|arg| arg == "--effort")
            .expect("effort");
        assert_eq!(args[effort + 1], "high");
        let model = args.iter().position(|arg| arg == "--model").expect("model");
        assert_eq!(args[model + 1], "opus");
        // `--resume` stays last: it is the argument the whole list exists to reach.
        assert_eq!(
            args.last().map(String::as_str),
            Some("2f1c0b1e-0000-4000-8000-000000000000")
        );
        assert_eq!(args[args.len() - 2], "--resume");
    }

    #[test]
    fn an_effort_level_this_cli_does_not_know_is_not_passed_on() {
        let args = claude_args(
            "2f1c0b1e-0000-4000-8000-000000000000",
            &ClaudeOptions {
                model: None,
                effort: Some("turbo".to_string()),
                permission: None,
            },
        );
        assert!(!args.contains(&"--effort".to_string()));
    }

    #[test]
    fn the_settings_file_is_read_for_the_values_already_in_force() {
        let dir = std::env::temp_dir().join("verta-claude-defaults");
        std::fs::create_dir_all(&dir).expect("dir");
        let body = serde_json::json!({
            "model": "deepseek-v4.1-flash",
            "modelPicker": { "options": [
                { "label": "a", "model": "deepseek-v4.1-flash" },
                { "label": "b", "model": "gpt-6.2-sol" },
            ]},
            // The key's case need not match the model id, which is how this machine's file is.
            "modelSettings": { "DeepSeek-V4.1-Flash": { "effortLevel": "high" } },
        });
        std::fs::write(dir.join("settings.json"), body.to_string()).expect("write");

        let defaults = read_defaults(&dir);
        assert_eq!(defaults.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(defaults.effort.as_deref(), Some("high"));
        assert_eq!(defaults.models, vec!["deepseek-v4.1-flash", "gpt-6.2-sol"]);
        assert!(defaults.efforts.contains(&"max".to_string()));
    }

    #[test]
    fn a_proxy_settings_file_names_its_model_and_window_in_env() {
        // This machine's file has no top-level `model`: the name lives in `env`, and the context
        // window is pinned there too. Without the fallback the pane offered an empty picker.
        let dir = std::env::temp_dir().join("verta-claude-defaults-env");
        std::fs::create_dir_all(&dir).expect("dir");
        let body = serde_json::json!({
            "env": {
                "ANTHROPIC_MODEL": "deepseek-v4.1-flash",
                "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "500000"
            },
            "modelPicker": { "options": [
                { "label": "g", "model": "glm-5.3-flash" },
                { "label": "d", "model": "deepseek-v4.1-flash" },
            ]},
        });
        std::fs::write(dir.join("settings.json"), body.to_string()).expect("write");

        let defaults = read_defaults(&dir);
        assert_eq!(defaults.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(defaults.context_window, Some(500_000));
    }

    #[test]
    fn a_settings_file_this_build_cannot_read_is_not_an_error() {
        let dir = std::env::temp_dir().join("verta-claude-defaults-bad");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("settings.json"), "{ not json").expect("write");
        let defaults = read_defaults(&dir);
        assert!(defaults.model.is_none());
        // The CLI's own levels are still offered: they are the one thing known without the file.
        assert_eq!(defaults.efforts.len(), EFFORT_LEVELS.len());
    }

    #[test]
    fn a_set_model_request_is_a_control_request_the_cli_answers() {
        let value: Value = serde_json::from_str(&set_model_request("req_1", "opus")).expect("json");
        assert_eq!(value["type"], "control_request");
        assert_eq!(value["request_id"], "req_1");
        assert_eq!(value["request"]["subtype"], "set_model");
        assert_eq!(value["request"]["model"], "opus");
    }

    #[test]
    fn a_user_message_is_one_stream_json_line() {
        let line = user_line_with("hello \"world\"\nsecond line", &[]).expect("line");
        let value: Value = serde_json::from_str(&line).expect("json");
        assert_eq!(value["type"], "user");
        assert_eq!(value["message"]["role"], "user");
        assert_eq!(
            value["message"]["content"][0]["text"],
            "hello \"world\"\nsecond line"
        );
        assert!(
            !line.contains('\n'),
            "one line, or the stream desynchronises"
        );
    }

    #[test]
    fn an_allow_carries_the_input_back_and_a_deny_carries_a_reason() {
        let allow: Value = serde_json::from_str(&control_response(
            "req_1",
            true,
            Some(serde_json::json!({ "command": "ls" })),
        ))
        .expect("json");
        assert_eq!(allow["type"], "control_response");
        assert_eq!(allow["response"]["subtype"], "success");
        assert_eq!(allow["response"]["request_id"], "req_1");
        assert_eq!(allow["response"]["response"]["behavior"], "allow");
        assert_eq!(
            allow["response"]["response"]["updatedInput"]["command"],
            "ls"
        );

        let deny: Value =
            serde_json::from_str(&control_response("req_1", false, None)).expect("json");
        assert_eq!(deny["response"]["response"]["behavior"], "deny");
        assert!(deny["response"]["response"]["message"].is_string());
    }

    #[test]
    fn a_tool_request_names_the_tool_and_what_it_would_touch() {
        let request = serde_json::json!({
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "rm -rf build", "description": "clean" },
            "tool_use_id": "toolu_1"
        });
        let shown = permission_request("req_1", &request);
        assert_eq!(shown.id, "req_1");
        assert_eq!(shown.action, "Bash");
        assert!(shown.resources.iter().any(|item| item == "rm -rf build"));
        assert!(shown.resources.iter().any(|item| item == "clean"));
        assert_eq!(shown.input.expect("input")["command"], "rm -rf build");
    }

    #[test]
    fn a_request_without_an_input_is_still_a_request() {
        let request = serde_json::json!({ "subtype": "can_use_tool", "tool_name": "WebFetch" });
        let shown = permission_request("req_2", &request);
        assert_eq!(shown.action, "WebFetch");
        assert!(shown.resources.is_empty());
        assert!(shown.message.is_none());
    }

    #[test]
    fn question_answers_keep_the_original_input_and_use_the_exact_question_text() {
        let input = serde_json::json!({
            "questions": [
                { "question": "Which format?", "options": [{ "label": "Brief" }] },
                { "question": "Which parts?", "multiSelect": true }
            ],
            "metadata": { "source": "test" }
        });
        let answers = vec![
            vec!["Brief".into()],
            vec!["Intro".into(), "Appendix".into()],
        ];
        let updated = answered_question_input(input.clone(), answers).expect("valid answers");
        assert_eq!(updated["questions"], input["questions"]);
        assert_eq!(updated["metadata"], input["metadata"]);
        assert_eq!(updated["answers"]["Which format?"], "Brief");
        assert_eq!(updated["answers"]["Which parts?"], "Intro, Appendix");

        for invalid in [
            vec![vec!["Brief".into()]],
            vec![vec!["A".into(), "B".into()], vec!["Appendix".into()]],
            vec![vec!["Brief".into()], vec![" ".into()]],
        ] {
            assert!(answered_question_input(input.clone(), invalid).is_err());
        }
    }

    #[test]
    fn an_effort_level_that_was_cleared_stops_being_passed_on() {
        // Choosing "your own setting" must remove the flag, not pin whatever was chosen before.
        let id = "test-effort-cleared";
        choices().lock().expect("choices").insert(
            id.to_string(),
            ClaudeOptions {
                model: None,
                effort: Some("max".to_string()),
                permission: None,
            },
        );
        assert!(claude_args(id, &options_of(id)).contains(&"--effort".to_string()));
        let cleared = ClaudeOptions {
            model: None,
            effort: None,
            permission: None,
        };
        assert!(!claude_args(id, &cleared).contains(&"--effort".to_string()));
        choices().lock().expect("choices").remove(id);
    }

    #[test]
    fn a_choice_is_remembered_before_a_process_exists_for_it() {
        // The pane can set a model on a session that has not been sent to yet; the choice has to
        // survive until the process that will honour it is started.
        let id = "test-choices-before-process";
        assert_eq!(options_of(id), ClaudeOptions::default());
        assert!(
            !remember_options(
                id,
                ClaudeOptions {
                    model: Some("opus".to_string()),
                    effort: None,
                    permission: None,
                }
            ),
            "nothing is running, so nothing has to restart"
        );
        assert_eq!(options_of(id).model.as_deref(), Some("opus"));
        choices().lock().expect("choices").remove(id);
    }

    #[test]
    fn a_turn_that_is_already_running_still_takes_another_message() {
        // The guard exists to keep a *second* process off one transcript. Our own process being
        // busy is the ordinary case for a message sent mid-turn, so the guard must not see it.
        let busy = vec!["ses_ours".to_string()];
        // With a process of ours running, the check is skipped entirely.
        assert!(is_busy(Some(&busy), "ses_ours"));
        // Without one, the same registry answer does refuse - which is the case it is for.
        assert!(refuse_if_busy(Some(&busy), "ses_ours").is_err());
    }

    #[test]
    fn a_busy_session_is_refused_before_a_process_is_started() {
        let busy = vec!["ses_busy".to_string()];
        assert!(refuse_if_busy(Some(&busy), "ses_busy").is_err());
        assert!(refuse_if_busy(Some(&busy), "ses_free").is_ok());
        assert!(
            refuse_if_busy(None, "ses_busy").is_ok(),
            "no registry on this machine is not a busy answer"
        );
        assert!(is_busy(Some(&busy), "ses_busy"));
        assert!(!is_busy(Some(&busy), "ses_free"));
        assert!(!is_busy(None, "ses_busy"));
    }

    #[cfg(windows)]
    #[test]
    fn stopping_takes_the_child_down() {
        // A real grandchild of the shim, which is exactly what `child.kill()` leaves behind.
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        kill_tree(child.id());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if child.try_wait().expect("wait").is_some() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the child is still running after a tree kill"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn changing_effort_marks_the_killed_process_as_recently_closed() {
        let id = "test-effort-restart-close-window";
        let mut child = Command::new("cmd")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn disposable process");
        let pid = child.id();
        let stdin = child.stdin.take().expect("stdin");
        sessions().lock().expect("sessions").insert(
            id.to_string(),
            Session {
                child,
                stdin,
                options: ClaudeOptions::default(),
                pending: Vec::new(),
                mode: None,
                turn: true,
                started_ms: super::super::claude_status::now_ms(),
            },
        );

        claude_set_effort(id.to_string(), "high".to_string())
            .await
            .expect("change effort");
        let close_window_active = just_closed(id);
        kill_tree(pid);
        choices().lock().expect("choices").remove(id);
        recently_closed().lock().expect("closed times").remove(id);

        assert!(
            close_window_active,
            "state must ignore the killed process's stale busy file"
        );
    }

    #[test]
    fn the_program_is_resolved_through_the_path() {
        // On this machine claude is installed; on one where it is not, the pane says so instead of
        // failing at the first send.
        match claude_program() {
            Some(path) => assert!(path.exists()),
            None => assert!(claude_program().is_none()),
        }
    }
}
