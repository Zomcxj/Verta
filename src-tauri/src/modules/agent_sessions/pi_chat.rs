//! One RPC process per Pi session, with requests and session events routed to its pane.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

const PROGRAM: &str = "pi";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a prompt waits for an acknowledgement it may never get (see `takes_silence`).
const PROMPT_ACK_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiState {
    pub running: bool,
    pub model: Option<Value>,
    pub thinking_level: String,
    pub is_streaming: bool,
    pub models: Vec<Value>,
    pub context_usage: Option<Value>,
}

struct Pending {
    response: std::sync::mpsc::Sender<Result<Value, String>>,
}

struct Session {
    child: Child,
    stdin: ChildStdin,
    next_id: u64,
    pending: HashMap<String, Pending>,
    ui_requests: HashMap<String, Value>,
    /**
     * A `ask_user` call the extension is about to turn into one dialog per question.
     *
     * Pi asks several questions in one tool call, then opens a dialog for each. The pane draws
     * them as one card instead, the way claude does, so the call's questions are held here while
     * the dialogs that follow are withheld from the pane. Answering the card replays the answers
     * into those dialogs in order, and the tool sees one result as it always expected.
     */
    held: Option<HeldAsk>,
    streaming: bool,
    cwd: String,
    app: AppHandle,
    session_id: String,
}

/// An `ask_user` call whose dialogs are being answered by one card in the pane.
struct HeldAsk {
    /// The call's questions, in the order the extension will open dialogs for them.
    questions: Vec<Value>,
    /// The dialog the extension is blocked on right now, withheld from the pane.
    open: Option<(String, Value)>,
    /**
     * Answers still to hand to dialogs that have not opened yet.
     *
     * Pi opens one dialog and waits for its answer before opening the next, so they cannot all be
     * answered at once. Submitting the card answers the open dialog and queues the rest; each
     * dialog that arrives afterwards takes the next answer and never reaches the pane.
     */
    pending: Vec<String>,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn pi_program() -> Result<std::path::PathBuf, String> {
    let program = which::which(PROGRAM).map_err(|_| "pi is not installed on this machine (no `pi` on PATH)".to_string())?;
    #[cfg(windows)]
    if program.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("cmd")) {
        return Ok(program);
    }
    Ok(program)
}

fn rpc_args(session_file: &Path) -> Vec<String> {
    vec![
        "--mode".into(),
        "rpc".into(),
        "--session".into(),
        session_file.to_string_lossy().into_owned(),
    ]
}

fn start(app: &AppHandle, session_id: &str, cwd: &str) -> Result<(), String> {
    super::delete::validate_session_id(session_id)?;
    let root = super::pi::default_root().ok_or("cannot locate the home directory, so the pi store is unknown")?;
    let session_file = super::pi::session_path(&root, session_id)?;
    let actual_cwd = super::pi::session_cwd(&root, session_id)?;
    if Path::new(cwd) != Path::new(&actual_cwd) {
        return Err("Pi session working directory does not match its recorded directory".into());
    }
    let program = pi_program()?;
    let cwd_path = Path::new(cwd);
    if !cwd_path.is_dir() {
        return Err(format!("Pi session working directory does not exist: {}", cwd_path.display()));
    }
    #[cfg(windows)]
    let mut command = if program.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("cmd")) {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(&program);
        command
    } else {
        Command::new(&program)
    };
    #[cfg(not(windows))]
    let mut command = Command::new(&program);
    command.args(rpc_args(&session_file))
        .current_dir(cwd_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::modules::proc::hide_console(&mut command);
    let mut child = command.spawn().map_err(|error| format!("cannot start pi: {error}"))?;
    let stdin = child.stdin.take().ok_or("pi started without stdin")?;
    let stdout = child.stdout.take().ok_or("pi started without stdout")?;
    let pid = child.id();
    sessions().lock().expect("pi sessions").insert(session_id.into(), Session {
        child, stdin, next_id: 1, pending: HashMap::new(), ui_requests: HashMap::new(),
        held: None, streaming: false, cwd: cwd.to_string(),
        app: app.clone(), session_id: session_id.into(),
    });
    let watched = session_id.to_string();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(record) = serde_json::from_str::<Value>(&line) else { continue };
            let mut registry = sessions().lock().expect("pi sessions");
            let Some(session) = registry.get_mut(&watched).filter(|session| session.child.id() == pid) else { break };
            process_record(session, &record);
        }
        let mut registry = sessions().lock().expect("pi sessions");
        if registry.get(&watched).is_some_and(|session| session.child.id() != pid) { return; }
        if let Some(mut session) = registry.remove(&watched) {
            for (_, pending) in session.pending.drain() {
                let _ = pending.response.send(Err("pi exited before answering the command".into()));
            }
            let _ = session.app.emit("pi://exit", json!({ "sessionId": watched }));
            let _ = session.child.try_wait();
        }
    });
    Ok(())
}

fn process_record(session: &mut Session, record: &Value) {
    match record["type"].as_str() {
        Some("response") => {
            let id = record["id"].as_str().unwrap_or_default();
            if let Some(pending) = session.pending.remove(id) {
                let result = if record["success"].as_bool() == Some(true) {
                    Ok(record.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    Err(record["error"].as_str().unwrap_or("Pi command failed").to_string())
                };
                let _ = pending.response.send(result);
            }
            if record["command"].as_str() == Some("prompt")
                && record["success"].as_bool() == Some(true)
                && record.pointer("/data/disposition").and_then(Value::as_str) != Some("handled")
            {
                session.streaming = true;
            }
        }
        Some("extension_ui_request") => {
            let method = record["method"].as_str().unwrap_or_default();
            let id = record["id"].as_str().unwrap_or_default();
            // A dialog belonging to a held `ask_user` call is answered by the pane's one card. The
            // first one is held back (the card stands for it); the rest are answered from the queue
            // the card filled, so the extension only ever sees the dialogs it opened.
            if matches!(method, "select" | "confirm" | "input" | "editor") {
                if let Some(held) = session.held.as_mut() {
                    if let Some(value) = held.pending.first().cloned() {
                        held.pending.remove(0);
                        let response = answer_dialog(id, method, &value);
                        let _ = writeln!(session.stdin, "{response}")
                            .and_then(|_| session.stdin.flush());
                        if held.pending.is_empty() {
                            session.held = None;
                        }
                        return;
                    }
                    if held.open.is_none() {
                        // Nothing to answer with yet: this is the dialog the card is standing in
                        // for, so it waits here instead of being drawn a second time.
                        held.open = Some((id.to_string(), record.clone()));
                        session.ui_requests.insert(id.to_string(), record.clone());
                        return;
                    }
                }
                session.ui_requests.insert(id.to_string(), record.clone());
            }
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("extension_ui_response") => {
            let id = record["id"].as_str().unwrap_or_default();
            session.ui_requests.remove(id);
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("tool_execution_start") => {
            // Pi announces the whole `ask_user` call before it opens any dialog, so the questions
            // are known up front. Holding them here is what lets the pane draw one card for all of
            // them instead of one dialog per question.
            if record["toolName"].as_str() == Some("ask_user") {
                let questions = record
                    .pointer("/args/questions")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                // One card for the whole call, drawn from the announcement rather than from the
                // first dialog: the dialogs arrive one at a time, and waiting for one is waiting
                // for the extension to start running what it has already told us about.
                if !questions.is_empty() {
                    let card = questions_for_card(&questions);
                    session.held = Some(HeldAsk { questions, open: None, pending: Vec::new() });
                    // The card the pane draws is announced as one request, under the tool call's id.
                    let _ = session.app.emit("pi://event", json!({
                        "sessionId": session.session_id,
                        "record": {
                            "type": "extension_ui_request",
                            "id": format!("ask:{}", record["toolCallId"].as_str().unwrap_or_default()),
                            "method": "select",
                            "questions": card,
                        },
                    }));
                    return;
                }
            }
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("agent_start") => {
            session.streaming = true;
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("agent_end") => {
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("agent_settled") => {
            session.streaming = false;
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some(_) => { let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record })); }
        None => {}
    }
}

/// Whether this command can be taken without being answered.
///
/// `prompt` is the one. A prompt that arrives while Pi is announcing `agent_settled` is deferred
/// and replayed when that announcement is over, and the replay never answers the command it came
/// from. Waiting on that answer turned a message Pi had already taken into "send failed" half a
/// minute later, while the agent was answering it - and the message was never lost, so retrying
/// would have delivered it twice. The stream says how the turn went, so silence is acceptance.
fn takes_silence(command_name: &str) -> bool {
    command_name == "prompt"
}

fn request(session_id: &str, command: Value) -> Result<Value, String> {
    let command_name = command["type"].as_str().unwrap_or("unknown").to_owned();
    let (receiver, id, pid, timeout) = {
        let mut registry = sessions().lock().expect("pi sessions");
        let session = registry.get_mut(session_id).ok_or("pi is not running for this session")?;
        let timeout = if session.next_id == 1 {
            STARTUP_TIMEOUT
        } else if takes_silence(&command_name) {
            // A prompt Pi takes is answered in milliseconds; one it defers is never answered at
            // all, so a short wait is all this is worth.
            PROMPT_ACK_TIMEOUT
        } else {
            COMMAND_TIMEOUT
        };
        let id = format!("verta-{}", session.next_id);
        session.next_id += 1;
        let (sender, receiver) = std::sync::mpsc::channel();
        session.pending.insert(id.clone(), Pending { response: sender });
        let mut command = command;
        command["id"] = Value::String(id.clone());
        if let Err(error) = writeln!(session.stdin, "{command}").and_then(|_| session.stdin.flush()) {
            session.pending.remove(&id);
            return Err(format!("cannot write to pi: {error}"));
        }
        (receiver, id, session.child.id(), timeout)
    };
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(error) => {
            if let Some(session) = sessions().lock().expect("pi sessions").get_mut(session_id)
                .filter(|session| session.child.id() == pid)
            {
                session.pending.remove(&id);
            }
            if takes_silence(&command_name) {
                return Ok(Value::Null);
            }
            Err(format!("Pi command {command_name} ({id}) did not complete: {error}"))
        }
    }
}

fn ensured(app: &AppHandle, session_id: &str, cwd: &str) -> Result<(), String> {
    let _start = start_lock().lock().expect("pi start lock");
    let registry = sessions().lock().expect("pi sessions");
    if let Some(session) = registry.get(session_id) {
        if Path::new(cwd) != Path::new(&session.cwd) {
            return Err("this Pi session is already open from another working directory".into());
        }
    } else {
        drop(registry);
        start(app, session_id, cwd)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn pi_state(app: AppHandle, session_id: String, cwd: String) -> Result<PiState, String> {
    ensured(&app, &session_id, &cwd)?;
    let state_session_id = session_id.clone();
    let (state, catalogue, stats) = tauri::async_runtime::spawn_blocking(move || {
        let state = request(&session_id, json!({ "type": "get_state" }))?;
        let catalogue = request(&session_id, json!({ "type": "get_available_models" }))?;
        let stats = request(&session_id, json!({ "type": "get_session_stats" }))?;
        Ok::<_, String>((state, catalogue, stats))
    }).await.map_err(|error| error.to_string())??;
    let running = sessions().lock().expect("pi sessions").get(&state_session_id).is_some_and(|session| session.streaming);
    Ok(PiState {
        is_streaming: running,
        running,
        model: state.get("model").cloned(),
        thinking_level: state["thinkingLevel"].as_str().unwrap_or("off").into(),
        models: catalogue["models"].as_array().cloned().unwrap_or_default(),
        context_usage: stats.get("contextUsage").cloned(),
    })
}

#[tauri::command]
pub async fn pi_send(app: AppHandle, session_id: String, cwd: String, text: String, attachments: Option<Vec<super::attachment::Attachment>>) -> Result<(), String> {
    ensured(&app, &session_id, &cwd)?;
    let mut images = Vec::new();
    let mut prompt = text;
    for attachment in attachments.unwrap_or_default() {
        let current = super::attachment::describe(Path::new(&attachment.path))?;
        if current.kind != attachment.kind || current.mime != attachment.mime || current.size != attachment.size {
            return Err(format!("attachment changed after it was selected: {}", attachment.path));
        }
        match attachment.kind {
            super::attachment::AttachmentKind::Image => {
                let data = super::attachment::base64_of(Path::new(&attachment.path))?;
                images.push(json!({ "type": "image", "data": data, "mimeType": attachment.mime }));
            }
            super::attachment::AttachmentKind::Text => {
                let body = super::attachment::text_of(Path::new(&attachment.path))?;
                prompt.push_str(&format!("\n\n<file name=\"{}\">\n{body}\n</file>", attachment.name));
            }
            super::attachment::AttachmentKind::Pdf => return Err("Pi does not support PDF message attachments".into()),
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        // A message written while the agent is mid-run must not wait for the whole run to stop:
        // pi's `followUp` holds it until the agent settles, which is exactly what made a reply
        // look minutes late. `steer` delivers it after the current turn's tool calls, before the
        // next model call, and an idle agent takes a plain prompt and starts at once.
        let streaming = sessions()
            .lock()
            .expect("pi sessions")
            .get(&session_id)
            .is_some_and(|session| session.streaming);
        let mut command = json!({ "type": "prompt", "message": prompt });
        if streaming {
            command["streamingBehavior"] = json!("steer");
        }
        if !images.is_empty() { command["images"] = Value::Array(images); }
        match request(&session_id, command.clone()) {
            Ok(_) => Ok(()),
            // The run may have started between the check and the write. pi refuses a prompt with
            // no streaming behaviour then, and the reader's message is sent again as a steer
            // rather than dropped.
            Err(error) if error.contains("stream") => {
                command["streamingBehavior"] = json!("steer");
                request(&session_id, command).map(|_| ())
            }
            Err(error) => Err(error),
        }
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_abort(session_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || write_only(&session_id, json!({ "type": "abort", "id": "verta-abort" })))
        .await.map_err(|error| error.to_string())?
}

/// The pid of the pi process this session runs, when it is running.
pub(crate) fn child_pid(session_id: &str) -> Option<u32> {
    sessions()
        .lock()
        .expect("pi sessions")
        .get(session_id)
        .map(|session| session.child.id())
}

/// Stop a shell the agent left running in this session.
///
/// pi has no handle for it: the command was backgrounded by the shell itself, so the process is
/// what is left. Only a process running under this session's own pi child can be stopped, which is
/// what keeps a pid read out of a transcript from naming something else.
#[tauri::command]
pub async fn pi_kill_process(session_id: String, pid: u32) -> Result<(), String> {
    let root = child_pid(&session_id).ok_or("pi is not running for this session")?;
    tauri::async_runtime::spawn_blocking(move || super::procs::kill_tree(pid, root))
        .await
        .map_err(|error| error.to_string())?
}

/// The held `ask_user` call's questions, shaped for the pane's one card.
///
/// The card takes a list of `{ title, method, options }` records - the same shape the extension
/// sends one dialog at a time - so the pane needs no second way to read a question.
fn questions_for_card(questions: &[Value]) -> Vec<Value> {
    questions
        .iter()
        .map(|question| {
            let header = question["header"].as_str().unwrap_or_default();
            let text = question["question"].as_str().unwrap_or_default();
            // The card's own title is `header`, and its field title is the question itself; keeping
            // both is what the extension's `title` field does, joined by a blank line.
            let title = if header.is_empty() {
                text.to_string()
            } else {
                format!("{header}\n\n{text}")
            };
            let options: Vec<Value> = question["options"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let label = item["label"].as_str().unwrap_or_default();
                            let description = item["description"].as_str().unwrap_or_default();
                            if description.is_empty() {
                                Value::String(label.to_string())
                            } else {
                                Value::String(format!("{label} — {description}"))
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            json!({ "title": title, "method": "select", "options": options })
        })
        .collect()
}

/// One dialog's answer, in the shape the extension reads back.
fn answer_dialog(id: &str, method: &str, value: &str) -> Value {
    match method {
        "confirm" => json!({
            "type": "extension_ui_response",
            "id": id,
            "confirmed": value == "true" || value == "yes",
        }),
        _ => json!({ "type": "extension_ui_response", "id": id, "value": value }),
    }
}

/// Answer the held `ask_user` call: one answer per question, handed to the dialogs in order.
///
/// The dialog the extension is blocked on now takes the first answer; the rest are queued for the
/// dialogs it has not opened yet, which take them as they arrive.
#[tauri::command]
pub async fn pi_answer_ask(session_id: String, answers: Vec<String>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut registry = sessions().lock().expect("pi sessions");
        let session = registry.get_mut(&session_id).ok_or("pi is not running for this session")?;
        let held = session.held.as_mut().ok_or("there is no held question for this session")?;
        // Every dialog the call opens has to be answered, or the extension stays blocked: a skip
        // (no answers) still answers each one, with an empty value.
        let mut rest = answers;
        rest.resize(held.questions.len(), String::new());
        if let Some((id, dialog)) = held.open.take() {
            let value = if rest.is_empty() { String::new() } else { rest.remove(0) };
            let method = dialog["method"].as_str().unwrap_or_default();
            session.ui_requests.remove(&id);
            writeln!(session.stdin, "{}", answer_dialog(&id, method, &value))
                .and_then(|_| session.stdin.flush())
                .map_err(|error| format!("cannot write to pi: {error}"))?;
        }
        held.pending = rest;
        if held.pending.is_empty() {
            session.held = None;
        }
        Ok(())
    }).await.map_err(|error| error.to_string())?
}

fn write_only(session_id: &str, command: Value) -> Result<(), String> {
    let mut registry = sessions().lock().expect("pi sessions");
    let session = registry.get_mut(session_id).ok_or("pi is not running for this session")?;
    writeln!(session.stdin, "{command}").and_then(|_| session.stdin.flush()).map_err(|error| format!("cannot write to pi: {error}"))
}

#[tauri::command]
pub async fn pi_set_model(session_id: String, provider: String, model_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || request(&session_id, json!({ "type": "set_model", "provider": provider, "modelId": model_id })).map(|_| ()))
        .await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_set_thinking(session_id: String, level: String) -> Result<(), String> {
    const LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if !LEVELS.contains(&level.as_str()) { return Err(format!("unknown Pi thinking level: {level}")); }
    tauri::async_runtime::spawn_blocking(move || request(&session_id, json!({ "type": "set_thinking_level", "level": level })).map(|_| ()))
        .await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_extension_reply(session_id: String, request_id: String, value: Option<String>, confirmed: Option<bool>, cancelled: bool) -> Result<(), String> {
    let request_record = sessions().lock().expect("pi sessions").get(&session_id)
        .and_then(|session| session.ui_requests.get(&request_id).cloned())
        .ok_or("the Pi extension request is no longer pending")?;
    let method = request_record["method"].as_str().unwrap_or_default();
    let mut reply = json!({ "type": "extension_ui_response", "id": request_id });
    if cancelled { reply["cancelled"] = json!(true); }
    if !cancelled {
        match method {
            "select" | "input" | "editor" => reply["value"] = json!(value.ok_or("a value is required")?),
            "confirm" => reply["confirmed"] = json!(confirmed.ok_or("a confirmation choice is required")?),
            _ => return Err("unsupported Pi extension request".into()),
        }
    }
    let mut registry = sessions().lock().expect("pi sessions");
    let session = registry.get_mut(&session_id).ok_or("pi is not running for this session")?;
    writeln!(session.stdin, "{reply}").and_then(|_| session.stdin.flush()).map_err(|error| format!("cannot reply to Pi extension: {error}"))?;
    session.ui_requests.remove(&request_id);
    Ok(())
}

#[tauri::command]
pub async fn pi_close(session_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut session = {
            let mut registry = sessions().lock().expect("pi sessions");
            registry.remove(&session_id)
        };
        if let Some(mut session) = session.take() {
            drop(session.stdin);
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if session.child.try_wait().map_err(|error| error.to_string())?.is_some() { return Ok(()); }
                std::thread::sleep(Duration::from_millis(25));
            }
            super::claude_chat::kill_tree(session.child.id());
        }
        Ok(())
    }).await.map_err(|error| error.to_string())?
}

pub fn kill_all() {
    let mut registry = sessions().lock().expect("pi sessions");
    for (_, session) in registry.drain() {
        drop(session.stdin);
        super::claude_chat::kill_tree(session.child.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_prompt_may_go_unanswered() {
        // Pi defers a prompt that lands while it announces `agent_settled`, and the replay never
        // answers the command. Every other command has to answer, or a broken one reads as success.
        assert!(takes_silence("prompt"));
        assert!(!takes_silence("set_model"));
        assert!(!takes_silence("get_state"));
        assert!(!takes_silence("abort"));
    }
}
