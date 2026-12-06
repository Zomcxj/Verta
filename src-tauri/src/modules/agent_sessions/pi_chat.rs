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
    streaming: bool,
    cwd: String,
    app: AppHandle,
    session_id: String,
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
        child, stdin, next_id: 1, pending: HashMap::new(), ui_requests: HashMap::new(), streaming: false, cwd: cwd.to_string(),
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
            if let Some(id) = record["id"].as_str() {
                let method = record["method"].as_str().unwrap_or_default();
                if matches!(method, "select" | "confirm" | "input" | "editor") {
                    session.ui_requests.insert(id.to_string(), record.clone());
                }
            }
            let _ = session.app.emit("pi://event", json!({ "sessionId": session.session_id, "record": record }));
        }
        Some("extension_ui_response") => {
            let id = record["id"].as_str().unwrap_or_default();
            session.ui_requests.remove(id);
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

fn request(session_id: &str, command: Value) -> Result<Value, String> {
    let command_name = command["type"].as_str().unwrap_or("unknown").to_owned();
    let (receiver, id, pid, timeout) = {
        let mut registry = sessions().lock().expect("pi sessions");
        let session = registry.get_mut(session_id).ok_or("pi is not running for this session")?;
        let timeout = if session.next_id == 1 { STARTUP_TIMEOUT } else { COMMAND_TIMEOUT };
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
        let mut command = json!({ "type": "prompt", "message": prompt, "streamingBehavior": "followUp" });
        if !images.is_empty() { command["images"] = Value::Array(images); }
        request(&session_id, command).map(|_| ())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_abort(session_id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || write_only(&session_id, json!({ "type": "abort", "id": "verta-abort" })))
        .await.map_err(|error| error.to_string())?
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
