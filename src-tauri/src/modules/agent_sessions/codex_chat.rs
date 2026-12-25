//! Codex app-server transport for one locally stored thread.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
#[cfg(not(windows))]
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::attachment::{self, Attachment, AttachmentKind};
use super::chat_service::ContextUsage;

type Responses = HashMap<u64, mpsc::Sender<Result<Value, String>>>;
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexState {
    installed: bool,
    running: bool,
    model: Option<String>,
    effort: Option<String>,
    models: Vec<Value>,
    context_usage: Option<ContextUsage>,
    pending: Vec<Value>,
    catalogue_error: Option<String>,
}

#[cfg(windows)]
type CodexChild = crate::modules::proc::job::JobProcess;
#[cfg(not(windows))]
type CodexChild = Child;

struct Session<C = CodexChild> {
    child: Arc<Mutex<C>>,
    writer: Option<mpsc::Sender<Value>>,
    next_id: u64,
    pending: Responses,
    requests: HashMap<String, Value>,
    turn: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    models: Vec<Value>,
    usage: Option<ContextUsage>,
    loaded: bool,
    catalogue_error: Option<String>,
}

impl<C> Session<C> {
    fn connected(&self) -> Result<(), String> {
        self.writer.as_ref().map(|_| ()).ok_or_else(|| {
            "Codex connection is closed; close the retained owner before reconnecting".into()
        })
    }

    fn send(&self, value: Value) -> Result<(), String> {
        self.connected()?;
        self.writer
            .as_ref()
            .expect("connected Codex writer")
            .send(value)
            .map_err(|error| format!("Codex writer is closed: {error}"))
    }
}

fn disconnect<C>(session: &mut Session<C>, reason: &str) {
    session.writer.take();
    session.loaded = false;
    session.turn = None;
    session.requests.clear();
    fail_pending(&mut session.pending, reason);
}

fn transport_ended<C>(
    registry: &Mutex<HashMap<String, Session<C>>>,
    session_id: &str,
    owner: &Arc<Mutex<C>>,
    reason: &str,
) -> bool {
    let mut registry = registry.lock().expect("Codex sessions");
    let Some(session) = registry
        .get_mut(session_id)
        .filter(|session| Arc::ptr_eq(&session.child, owner))
    else {
        return false;
    };
    // EOF closes the transport, not necessarily the process that still owns the rollout.
    disconnect(session, reason);
    true
}

fn close_owner_with<C>(
    registry: &Mutex<HashMap<String, Session<C>>>,
    session_id: &str,
    stop: impl FnOnce(&mut C) -> Result<(), String>,
) -> Result<(), String> {
    let owner = {
        let mut registry = registry.lock().expect("Codex sessions");
        let Some(session) = registry.get_mut(session_id) else {
            return Ok(());
        };
        disconnect(session, "Codex was closed before answering the request");
        Arc::clone(&session.child)
    };
    // Keep the registry entry visible while stopping, but let the reader drain without this lock.
    stop(&mut owner.lock().expect("Codex child"))?;
    let mut registry = registry.lock().expect("Codex sessions");
    if registry
        .get(session_id)
        .is_some_and(|session| Arc::ptr_eq(&session.child, &owner))
    {
        registry.remove(session_id);
    }
    Ok(())
}

fn reuse_or_close_with<C>(
    registry: &Mutex<HashMap<String, Session<C>>>,
    session_id: &str,
    close: impl FnOnce(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let (reusable, exists) = {
        let registry = registry.lock().expect("Codex sessions");
        let session = registry.get(session_id);
        match session {
            Some(session) if session.loaded && session.connected().is_ok() => (true, true),
            Some(_) => (false, true),
            None => (false, false),
        }
    };
    if reusable {
        return Ok(true);
    }
    if exists {
        close(session_id)?;
    }
    Ok(false)
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Clone)]
struct Options {
    model: String,
    effort: Option<String>,
}

fn options() -> &'static Mutex<HashMap<String, Options>> {
    static OPTIONS: OnceLock<Mutex<HashMap<String, Options>>> = OnceLock::new();
    OPTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn database() -> Result<std::path::PathBuf, String> {
    super::codex::default_db_path().ok_or_else(|| "cannot locate the Codex thread database".into())
}

fn write_queued(mut stdin: impl Write, writes: mpsc::Receiver<Value>) -> Result<(), String> {
    for value in writes {
        write_line(&mut stdin, &value)?;
    }
    Ok(())
}

fn write_line(stdin: &mut impl Write, value: &Value) -> Result<(), String> {
    writeln!(stdin, "{value}")
        .and_then(|_| stdin.flush())
        .map_err(|error| format!("cannot write to Codex: {error}"))
}

fn request(session_id: &str, method: &str, params: Value) -> Result<Value, String> {
    let (tx, rx) = mpsc::channel();
    let (id, owner) = {
        let mut registry = sessions().lock().expect("Codex sessions");
        let session = registry
            .get_mut(session_id)
            .ok_or("Codex is not connected to this thread")?;
        session.connected()?;
        let id = session.next_id;
        session.next_id += 1;
        session.pending.insert(id, tx);
        if let Err(error) = session.send(json!({ "id": id, "method": method, "params": params })) {
            session.pending.remove(&id);
            disconnect(session, &error);
            return Err(error);
        }
        (id, Arc::clone(&session.child))
    };
    let result = rx.recv_timeout(TIMEOUT);
    if result.is_err() {
        if let Some(session) = sessions()
            .lock()
            .expect("Codex sessions")
            .get_mut(session_id)
            .filter(|session| Arc::ptr_eq(&session.child, &owner))
        {
            session.pending.remove(&id);
        }
    }
    let result = result.map_err(|error| format!("Codex {method} did not answer: {error}"))??;
    if method == "thread/revert" {
        if let Some(session) = sessions()
            .lock()
            .expect("Codex sessions")
            .get_mut(session_id)
            .filter(|session| Arc::ptr_eq(&session.child, &owner))
        {
            successful_revert(session);
        }
    }
    Ok(result)
}

fn clear_reverted_usage(usage: &mut Option<ContextUsage>) {
    *usage = None;
}

fn successful_revert<C>(session: &mut Session<C>) {
    clear_reverted_usage(&mut session.usage);
}

fn process_reverted(
    turn: &mut Option<String>,
    requests: &mut HashMap<String, Value>,
    usage: &mut Option<ContextUsage>,
) {
    *turn = None;
    requests.clear();
    clear_reverted_usage(usage);
}

fn fail_pending(pending: &mut Responses, reason: &str) {
    for (_, response) in pending.drain() {
        let _ = response.send(Err(reason.into()));
    }
}

fn supported_request(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "item/tool/requestUserInput"
            | "execCommandApproval"
            | "applyPatchApproval"
    )
}

fn belongs_to_thread(record: &Value, session_id: &str) -> bool {
    let params = &record["params"];
    params["threadId"]
        .as_str()
        .or_else(|| params["thread"]["id"].as_str())
        .is_none_or(|id| id == session_id)
}

fn process_record<C>(session: &mut Session<C>, record: &Value) -> bool {
    if session.connected().is_err() {
        return false;
    }
    if record.get("method").is_none() {
        if let Some(id) = record["id"].as_u64() {
            if let Some(response) = session.pending.remove(&id) {
                let result = match record.get("error") {
                    Some(error) => Err(error["message"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| error.to_string())),
                    None => Ok(record["result"].clone()),
                };
                let _ = response.send(result);
            }
        }
        return false;
    }
    let method = record["method"].as_str().unwrap_or_default();
    let params = &record["params"];
    if record.get("id").is_some() {
        if supported_request(method) {
            session
                .requests
                .insert(record["id"].to_string(), record.clone());
        } else {
            // A request left unanswered blocks its turn. Unknown capabilities are explicitly refused.
            let _ = session.send(json!({ "id": record["id"], "error": {
                "code": -32601, "message": format!("Verta cannot answer Codex request {method}")
            } }));
        }
    }
    match method {
        "turn/started" => session.turn = params["turn"]["id"].as_str().map(str::to_string),
        "turn/completed" => {
            if session
                .turn
                .as_deref()
                .is_some_and(|id| params["turn"]["id"].as_str() != Some(id))
            {
                return true;
            }
            session.turn = None;
            session.requests.clear();
        }
        "thread/reverted" => {
            process_reverted(&mut session.turn, &mut session.requests, &mut session.usage)
        }
        "serverRequest/resolved" => {
            session.requests.remove(&params["requestId"].to_string());
        }
        "thread/tokenUsage/updated" => {
            let usage = &params["tokenUsage"];
            if let Some(used) = usage["last"]["totalTokens"]
                .as_u64()
                .or_else(|| usage["last"]["inputTokens"].as_u64())
            {
                session.usage = Some(ContextUsage {
                    used,
                    window: usage["modelContextWindow"].as_u64(),
                    model: session.model.clone(),
                });
            }
        }
        "thread/settings/updated" => {
            session.model = params["threadSettings"]["model"]
                .as_str()
                .map(str::to_string);
            session.effort = params["threadSettings"]["effort"]
                .as_str()
                .map(str::to_string);
        }
        _ => {}
    }
    true
}

fn ensure(app: &AppHandle, session_id: &str, cwd: &str) -> Result<(), String> {
    let _start = start_lock().lock().expect("Codex startup");
    let info = super::codex_history::info(&database()?, session_id)?;
    if Path::new(cwd) != Path::new(&info.cwd) || !Path::new(cwd).is_dir() {
        return Err("Codex thread working directory does not match its recorded directory".into());
    }
    crate::modules::workspace::authorize_user_spawn_cwd(
        &app.state::<crate::modules::workspace::WorkspaceRegistry>(),
        Some(cwd),
        &crate::modules::workspace::WorkspaceEnv::Local,
    )?;
    if reuse_or_close_with(sessions(), session_id, close_inner)? {
        return Ok(());
    }
    let program = which::which("codex")
        .map_err(|_| "Codex is not installed on this machine (no `codex` on PATH)")?;
    let (child, stdin, stdout) = spawn_codex(&program, cwd)?;
    let (writer, writes) = mpsc::channel::<Value>();
    let owner = Arc::new(Mutex::new(child));
    sessions().lock().expect("Codex sessions").insert(
        session_id.into(),
        Session {
            child: Arc::clone(&owner),
            writer: Some(writer),
            next_id: 1,
            pending: HashMap::new(),
            requests: HashMap::new(),
            turn: None,
            model: info.model,
            effort: info.effort,
            models: Vec::new(),
            usage: None,
            loaded: false,
            catalogue_error: None,
        },
    );
    // The writer owns the pipe, so a blocked write cannot prevent the reader draining stdout.
    let writer_session = session_id.to_string();
    let writer_owner = Arc::clone(&owner);
    std::thread::spawn(move || {
        if let Err(error) = write_queued(stdin, writes) {
            transport_ended(sessions(), &writer_session, &writer_owner, &error);
        }
    });
    let watched = session_id.to_string();
    let emitter = app.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if !belongs_to_thread(&record, &watched) {
                continue;
            }
            let mut registry = sessions().lock().expect("Codex sessions");
            let Some(session) = registry
                .get_mut(&watched)
                .filter(|session| Arc::ptr_eq(&session.child, &owner))
            else {
                break;
            };
            if process_record(session, &record) {
                let _ = emitter.emit(
                    "codex://event",
                    json!({ "sessionId": watched, "record": record }),
                );
            }
        }
        if transport_ended(
            sessions(),
            &watched,
            &owner,
            "Codex connection closed before answering the request",
        ) {
            let _ = emitter.emit("codex://exit", json!({ "sessionId": watched }));
        }
    });
    let initialize = (|| {
        request(
            session_id,
            "initialize",
            json!({
                "clientInfo": { "name": "verta", "title": "Verta", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": true, "requestAttestation": false }
            }),
        )?;
        {
            let mut registry = sessions().lock().expect("Codex sessions");
            let session = registry
                .get_mut(session_id)
                .ok_or("Codex exited during initialization")?;
            session.send(json!({ "method": "initialized" }))?;
        }
        let resumed = request(
            session_id,
            "thread/resume",
            json!({ "threadId": session_id, "excludeTurns": true }),
        )?;
        let recent = if resumed["thread"]["status"]["type"].as_str() == Some("active") {
            request(
                session_id,
                "thread/turns/list",
                json!({ "threadId": session_id, "limit": 1, "sortDirection": "desc" }),
            )?
        } else {
            json!({ "data": [] })
        };
        let mut catalogue_params = json!({ "limit": 200, "includeHidden": false });
        if let Some(provider) = resumed["modelProvider"].as_str() {
            catalogue_params["modelProvider"] = json!(provider);
        }
        let catalogue = request(session_id, "model/list", catalogue_params);
        let mut registry = sessions().lock().expect("Codex sessions");
        let session = registry
            .get_mut(session_id)
            .ok_or("Codex exited during resume")?;
        session.connected()?;
        session.model = resumed["model"]
            .as_str()
            .map(str::to_string)
            .or_else(|| session.model.clone());
        session.effort = resumed["reasoningEffort"]
            .as_str()
            .map(str::to_string)
            .or_else(|| session.effort.clone());
        match catalogue {
            Ok(catalogue) => {
                session.models = catalogue["data"].as_array().cloned().unwrap_or_default()
            }
            Err(error) => session.catalogue_error = Some(error),
        }
        session.turn = recent["data"]
            .as_array()
            .and_then(|turns| {
                turns
                    .iter()
                    .find(|turn| turn["status"].as_str() == Some("inProgress"))
            })
            .and_then(|turn| turn["id"].as_str())
            .map(str::to_string)
            .or_else(|| session.turn.clone());
        if let Some(chosen) = options().lock().expect("Codex options").get(session_id) {
            session.model = Some(chosen.model.clone());
            session.effort = chosen.effort.clone();
        }
        session.loaded = true;
        Ok::<_, String>(())
    })();
    if initialize.is_err() {
        let _ = close_inner(session_id);
    }
    initialize
}

fn snapshot(session_id: &str) -> Result<CodexState, String> {
    let registry = sessions().lock().expect("Codex sessions");
    let session = registry
        .get(session_id)
        .ok_or("Codex is not connected to this thread")?;
    session.connected()?;
    Ok(CodexState {
        installed: true,
        running: session.turn.is_some(),
        model: session.model.clone(),
        effort: session.effort.clone(),
        models: session.models.clone(),
        context_usage: session.usage.clone(),
        pending: session.requests.values().cloned().collect(),
        catalogue_error: session.catalogue_error.clone(),
    })
}

#[tauri::command]
pub async fn codex_state(
    app: AppHandle,
    session_id: String,
    cwd: String,
) -> Result<CodexState, String> {
    crate::modules::fs::blocking(move || {
        ensure(&app, &session_id, &cwd)?;
        let mut state = snapshot(&session_id)?;
        if state.context_usage.is_none() {
            state.context_usage = super::codex_history::usage(&database()?, &session_id)?;
        }
        Ok(state)
    })
    .await
}

fn turn_params(session_id: &str, input: Value, model: Option<&str>, effort: Option<&str>) -> Value {
    let mut params = json!({ "threadId": session_id, "input": input });
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    if let Some(effort) = effort {
        params["effort"] = json!(effort);
    }
    params
}

fn input_parts(text: &str, attachments: &[Attachment]) -> Result<Value, String> {
    let mut body = text.to_string();
    let mut parts = Vec::new();
    for picked in attachments {
        let described = attachment::describe(Path::new(&picked.path))?;
        match described.kind {
            AttachmentKind::Image => {
                parts.push(json!({ "type": "localImage", "path": described.path }))
            }
            AttachmentKind::Text => body.push_str(&format!(
                "\n\n<file name={:?}>\n{}\n</file>",
                described.name,
                attachment::text_of(Path::new(&described.path))?
            )),
            AttachmentKind::Pdf => {
                return Err(
                    "Codex cannot accept a PDF in this composer; attach images or text instead"
                        .into(),
                )
            }
        }
    }
    if !body.is_empty() {
        parts.insert(
            0,
            json!({ "type": "text", "text": body, "text_elements": [] }),
        );
    }
    if parts.is_empty() {
        return Err("cannot send an empty Codex message".into());
    }
    Ok(json!(parts))
}

#[tauri::command]
pub async fn codex_send(
    app: AppHandle,
    session_id: String,
    cwd: String,
    text: String,
    attachments: Vec<Attachment>,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        for attachment in &attachments {
            crate::modules::workspace::authorize_read(
                &app.state::<crate::modules::workspace::WorkspaceRegistry>(),
                Path::new(&attachment.path),
            )?;
        }
        let input = input_parts(&text, &attachments)?;
        ensure(&app, &session_id, &cwd)?;
        let (turn, model, effort) = {
            let registry = sessions().lock().expect("Codex sessions");
            let session = registry.get(&session_id).ok_or("Codex is not connected")?;
            (
                session.turn.clone(),
                session.model.clone(),
                session.effort.clone(),
            )
        };
        if let Some(turn) = turn {
            if let Err(error) = request(
                &session_id,
                "turn/steer",
                json!({ "threadId": session_id, "expectedTurnId": turn, "input": input }),
            ) {
                let recent = request(
                    &session_id,
                    "thread/turns/list",
                    json!({ "threadId": session_id, "limit": 1, "sortDirection": "desc" }),
                )?;
                if recent["data"].as_array().is_some_and(|turns| {
                    turns
                        .iter()
                        .any(|turn| turn["status"].as_str() == Some("inProgress"))
                }) {
                    return Err(error);
                }
                let started = request(
                    &session_id,
                    "turn/start",
                    turn_params(&session_id, input, model.as_deref(), effort.as_deref()),
                )?;
                remember_started(&session_id, &started);
            }
        } else {
            let started = request(
                &session_id,
                "turn/start",
                turn_params(&session_id, input, model.as_deref(), effort.as_deref()),
            )?;
            remember_started(&session_id, &started);
        }
        Ok(())
    })
    .await
}

fn remember_started(session_id: &str, result: &Value) {
    if let Some(session) = sessions()
        .lock()
        .expect("Codex sessions")
        .get_mut(session_id)
    {
        if session.connected().is_ok() && result["turn"]["status"].as_str() == Some("inProgress") {
            session.turn = result["turn"]["id"].as_str().map(str::to_string);
        }
    }
}

#[tauri::command]
pub async fn codex_interrupt(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        if sessions()
            .lock()
            .expect("Codex sessions")
            .get(&session_id)
            .is_none_or(|session| session.turn.is_none())
        {
            return Err("no Codex turn is running".into());
        }
        interrupt(&session_id)
    })
    .await
}

fn interrupt(session_id: &str) -> Result<(), String> {
    let turn = {
        let registry = sessions().lock().expect("Codex sessions");
        let session = registry.get(session_id).ok_or("Codex is not connected")?;
        session.connected()?;
        session.turn.clone()
    };
    if let Some(turn) = turn {
        request(
            session_id,
            "turn/interrupt",
            json!({ "threadId": session_id, "turnId": turn }),
        )?;
    }
    Ok(())
}

#[tauri::command]
pub async fn codex_set_options(
    session_id: String,
    model: String,
    effort: Option<String>,
) -> Result<(), String> {
    let mut registry = sessions().lock().expect("Codex sessions");
    let session = registry
        .get_mut(&session_id)
        .ok_or("Codex is not connected to this thread")?;
    session.connected()?;
    let entry = session
        .models
        .iter()
        .find(|entry| entry["model"].as_str() == Some(&model));
    if model.is_empty() || (entry.is_none() && session.model.as_deref() != Some(&model)) {
        return Err("Codex did not offer this model".into());
    }
    if let Some(effort) = &effort {
        let supported = entry.and_then(|entry| entry["supportedReasoningEfforts"].as_array());
        if !supported.is_some_and(|levels| {
            levels
                .iter()
                .any(|level| level["reasoningEffort"].as_str() == Some(effort))
        }) {
            return Err("Codex did not offer this reasoning effort for the selected model".into());
        }
    }
    session.model = Some(model);
    session.effort = effort;
    options().lock().expect("Codex options").insert(
        session_id,
        Options {
            model: session.model.clone().unwrap_or_default(),
            effort: session.effort.clone(),
        },
    );
    Ok(())
}

fn approval_result(
    request: &Value,
    decision: &str,
    answers: Option<&Value>,
) -> Result<Value, String> {
    if !matches!(decision, "once" | "always" | "reject") {
        return Err("unknown Codex approval decision".into());
    }
    let allow = decision != "reject";
    match request["method"].as_str().unwrap_or_default() {
        "item/tool/requestUserInput" => {
            let mut values = serde_json::Map::new();
            if allow {
                for question in request["params"]["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = question["id"].as_str() else {
                        continue;
                    };
                    let value = answers.and_then(|answers| answers.get(id));
                    let entries = match value {
                        Some(Value::String(text)) => vec![json!(text)],
                        Some(Value::Array(entries)) => entries
                            .iter()
                            .filter(|entry| entry.is_string())
                            .cloned()
                            .collect(),
                        _ => Vec::new(),
                    };
                    values.insert(id.into(), json!({ "answers": entries }));
                }
            }
            Ok(json!({ "answers": values }))
        }
        "item/permissions/requestApproval" => {
            let mut permissions = serde_json::Map::new();
            if allow {
                if let Some(requested) = request["params"]["permissions"].as_object() {
                    for (key, value) in requested {
                        if !value.is_null() {
                            permissions.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
            Ok(
                json!({ "permissions": permissions, "scope": if decision == "always" { "session" } else { "turn" } }),
            )
        }
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => Ok(
            json!({ "decision": if !allow { "decline" } else if decision == "always" { "acceptForSession" } else { "accept" } }),
        ),
        "execCommandApproval" | "applyPatchApproval" => Ok(
            json!({ "decision": if !allow { "abort" } else if decision == "always" { "approved_for_session" } else { "approved" } }),
        ),
        _ => Err("Verta cannot answer this Codex request".into()),
    }
}

#[tauri::command]
pub async fn codex_permission_reply(
    session_id: String,
    request_id: String,
    decision: String,
    answers: Option<Value>,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let mut registry = sessions().lock().expect("Codex sessions");
        let session = registry
            .get_mut(&session_id)
            .ok_or("Codex is not connected")?;
        session.connected()?;
        let request = session
            .requests
            .get(&request_id)
            .ok_or("Codex request is no longer pending")?;
        let result = approval_result(request, &decision, answers.as_ref())?;
        session.send(json!({ "id": request["id"], "result": result }))?;
        session.requests.remove(&request_id);
        Ok(())
    })
    .await
}

pub async fn recall(
    app: AppHandle,
    session_id: String,
    block_ids: Vec<String>,
) -> Result<usize, String> {
    crate::modules::fs::blocking(move || {
        let db = database()?;
        let info = super::codex_history::info(&db, &session_id)?;
        let user_block = block_ids
            .first()
            .ok_or("no persisted user block was supplied")?;
        let boundary = super::codex_history::turn_boundary(
            &db,
            &session_id,
            std::slice::from_ref(user_block),
        )?;
        ensure(&app, &session_id, &info.cwd)?;
        interrupt(&session_id)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while sessions()
            .lock()
            .expect("Codex sessions")
            .get(&session_id)
            .is_some_and(|session| session.turn.is_some())
        {
            if std::time::Instant::now() >= deadline {
                return Err("Codex did not finish stopping; the thread was not reverted".into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        request(
            &session_id,
            "thread/revert",
            json!({ "threadId": session_id, "beforeTurnId": boundary }),
        )?;
        Ok(block_ids.len())
    })
    .await
}

fn close_inner(session_id: &str) -> Result<(), String> {
    close_owner_with(sessions(), session_id, |child| {
        stop_tree_with(child, poll_tree)
    })
}

trait OwnedTree {
    fn launcher_exited(&mut self) -> Result<bool, String>;
    fn job_empty(&self) -> Result<bool, String>;
    fn terminate(&mut self) -> Result<(), String>;
}

fn tree_exited(tree: &mut impl OwnedTree) -> Result<bool, String> {
    let launcher_exited = tree.launcher_exited()?;
    Ok(tree.job_empty()? && launcher_exited)
}

fn poll_tree(tree: &mut impl OwnedTree) -> Result<bool, String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if tree_exited(tree)? {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
impl OwnedTree for CodexChild {
    fn launcher_exited(&mut self) -> Result<bool, String> {
        CodexChild::launcher_exited(self)
            .map_err(|error| format!("cannot query Codex launcher: {error}"))
    }
    fn job_empty(&self) -> Result<bool, String> {
        CodexChild::job_empty(self).map_err(|error| format!("cannot query Codex job: {error}"))
    }
    fn terminate(&mut self) -> Result<(), String> {
        CodexChild::terminate(self).map_err(|error| format!("cannot stop Codex job: {error}"))
    }
}

#[cfg(not(windows))]
impl OwnedTree for CodexChild {
    fn launcher_exited(&mut self) -> Result<bool, String> {
        self.try_wait()
            .map(|status| status.is_some())
            .map_err(|error| error.to_string())
    }
    fn job_empty(&self) -> Result<bool, String> {
        Ok(true)
    }
    fn terminate(&mut self) -> Result<(), String> {
        super::claude_chat::kill_tree(self.id());
        Ok(())
    }
}

#[cfg(windows)]
fn windows_launch_line(program: &Path) -> Result<(std::ffi::OsString, bool), String> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = program.as_os_str().encode_wide().collect();
    let shim = program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    // cmd expands even quoted percent variables. Refuse ambiguous paths rather than alter execution.
    let forbidden = if shim {
        "\0\"\r\n%!^&|<>()"
    } else {
        "\0\"\r\n"
    };
    if path
        .iter()
        .any(|unit| forbidden.encode_utf16().any(|bad| bad == *unit))
    {
        return Err("Codex executable path cannot be safely quoted".into());
    }
    let mut line = std::ffi::OsString::from(if shim { "cmd.exe /D /S /C \"\"" } else { "\"" });
    line.push(program);
    line.push(if shim {
        "\" app-server --listen stdio://\""
    } else {
        "\" app-server --listen stdio://"
    });
    Ok((line, shim))
}

#[cfg(windows)]
fn spawn_codex(
    program: &Path,
    cwd: &str,
) -> Result<(CodexChild, std::io::PipeWriter, std::io::PipeReader), String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let (line, shim) = windows_launch_line(program)?;
    let application = if shim {
        let mut buffer = vec![0u16; 32768];
        let length =
            unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        if length == 0 || length >= buffer.len() {
            return Err(format!(
                "cannot locate Windows command interpreter: {}",
                std::io::Error::last_os_error()
            ));
        }
        std::path::PathBuf::from(std::ffi::OsString::from_wide(&buffer[..length])).join("cmd.exe")
    } else {
        program.to_path_buf()
    };
    crate::modules::proc::job::spawn_owned(application.as_os_str(), &line, Path::new(cwd))
        .map_err(|error| format!("cannot start Codex in an owned Windows job: {error}"))
}

#[cfg(not(windows))]
fn spawn_codex(
    program: &Path,
    cwd: &str,
) -> Result<
    (
        CodexChild,
        std::process::ChildStdin,
        std::process::ChildStdout,
    ),
    String,
> {
    let mut child = Command::new(program)
        .args(["app-server", "--listen", "stdio://"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start Codex app-server: {error}"))?;
    let stdin = child.stdin.take().ok_or("Codex started without stdin")?;
    let stdout = child.stdout.take().ok_or("Codex started without stdout")?;
    Ok((child, stdin, stdout))
}

fn stop_tree_with<T: OwnedTree>(
    tree: &mut T,
    mut poll: impl FnMut(&mut T) -> Result<bool, String>,
) -> Result<(), String> {
    if poll(tree)? {
        return Ok(());
    }
    tree.terminate()?;
    if poll(tree)? {
        return Ok(());
    }
    Err("Codex job exit could not be confirmed; the owner is retained for close retry".into())
}

#[tauri::command]
pub async fn codex_close(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("Codex startup");
        close_inner(&session_id)
    })
    .await
}

pub fn kill_all() {
    let _start = start_lock().lock().expect("Codex startup");
    let ids: Vec<_> = sessions()
        .lock()
        .expect("Codex sessions")
        .keys()
        .cloned()
        .collect();
    for id in ids {
        let _ = close_inner(&id);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[ignore = "inert stdin recorder invoked by the isolated pipe test"]
    fn codex_pipe_recorder() {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        println!(
            "CODEX_PIPE_CAPTURE:{}",
            serde_json::to_string(&line).unwrap()
        );
    }

    #[tokio::test]
    async fn permission_command_reaches_child_stdin_through_production_writer() {
        let fixture = PermissionReplyFixture::new();
        let pipe = PermissionPipeCapture::new(&fixture);
        assert!(fixture.pending());
        fixture.reply().await.unwrap();
        let line = pipe.receive();
        let expected =
            json!({"id":"permission-request","result":{"answers":{"choice":{"answers":["A\nB"]}}}});
        assert_eq!(line, format!("{expected}\n"));
        assert!(!fixture.pending());
    }

    struct PermissionPipeCapture {
        id: String,
        received: Arc<Mutex<mpsc::Receiver<String>>>,
        writing: Option<std::thread::JoinHandle<Result<(), String>>>,
        reading: Option<std::thread::JoinHandle<()>>,
    }

    impl PermissionPipeCapture {
        fn new(fixture: &PermissionReplyFixture) -> Self {
            let executable = std::env::current_exe().unwrap();
            let filter = "modules::agent_sessions::codex_chat::tests::codex_pipe_recorder";
            #[cfg(windows)]
            let (child, stdin, stdout) = crate::modules::proc::job::spawn_owned(
                executable.as_os_str(),
                std::ffi::OsStr::new(&format!(
                    "\"{}\" --exact {filter} --ignored --nocapture",
                    executable.display()
                )),
                &std::env::temp_dir(),
            )
            .unwrap();
            #[cfg(not(windows))]
            let (child, stdin, stdout) = {
                let mut child = Command::new(executable)
                    .args(["--exact", filter, "--ignored", "--nocapture"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let stdin = child.stdin.take().unwrap();
                let stdout = child.stdout.take().unwrap();
                (child, stdin, stdout)
            };
            let owner = Arc::new(Mutex::new(child));
            let (writer, writes) = mpsc::channel();
            {
                let mut registry = sessions().lock().unwrap();
                let session = registry.get_mut(&fixture.id).unwrap();
                stop_tree_with(&mut *session.child.lock().unwrap(), poll_tree).unwrap();
                session.child = owner;
                session.writer = Some(writer);
            }
            let writing = std::thread::spawn(move || write_queued(stdin, writes));
            let (capture, received) = mpsc::channel();
            let reading = std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(value) = line.strip_prefix("CODEX_PIPE_CAPTURE:") {
                        let _ = capture.send(serde_json::from_str::<String>(value).unwrap());
                        break;
                    }
                }
            });
            Self {
                id: fixture.id.clone(),
                received: Arc::new(Mutex::new(received)),
                writing: Some(writing),
                reading: Some(reading),
            }
        }

        fn receive(&self) -> String {
            self.received
                .lock().unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("child must receive JSONL within deadline")
        }
    }

    impl Drop for PermissionPipeCapture {
        fn drop(&mut self) {
            if let Some(session) = sessions().lock().unwrap().get_mut(&self.id) {
                session.writer = None;
            }
            self.writing.take().unwrap().join().unwrap().unwrap();
            self.reading.take().unwrap().join().unwrap();
        }
    }

    // A disposable test-runner process supplies the real registry's concrete child type.
    // The deliberately nonexistent test filter runs no tests, agents, or startup/config code.
    struct PermissionReplyFixture {
        id: String,
        writes: mpsc::Receiver<Value>,
    }

    impl PermissionReplyFixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = format!(
                "isolated-permission-reply-{}",
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let executable = std::env::current_exe().unwrap();
            #[cfg(windows)]
            let child = {
                let line = format!(
                    "\"{}\" --exact __codex_permission_reply_no_such_test__",
                    executable.display()
                );
                let (child, stdin, stdout) = crate::modules::proc::job::spawn_owned(
                    executable.as_os_str(),
                    std::ffi::OsStr::new(&line),
                    &std::env::temp_dir(),
                )
                .expect("spawn disposable test runner in an owned job");
                drop((stdin, stdout));
                child
            };
            #[cfg(not(windows))]
            let child = Command::new(executable)
                .args(["--exact", "__codex_permission_reply_no_such_test__"])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn disposable test runner");
            let mut session = fixture_with_child(child);
            let (writer, writes) = mpsc::channel();
            session.writer = Some(writer);
            session.requests.insert(
                serde_json::to_string("permission-request").unwrap(),
                json!({
                    "id": "permission-request", "method": "item/tool/requestUserInput",
                    "params": { "questions": [{ "id": "choice" }] },
                }),
            );
            assert!(sessions()
                .lock()
                .unwrap()
                .insert(id.clone(), session)
                .is_none());
            Self { id, writes }
        }

        async fn reply(&self) -> Result<(), String> {
            codex_permission_reply(
                self.id.clone(),
                serde_json::to_string("permission-request").unwrap(),
                "once".into(),
                Some(json!({ "choice": "A\nB" })),
            )
            .await
        }

        fn pending(&self) -> bool {
            sessions().lock().unwrap()[&self.id]
                .requests
                .contains_key(&serde_json::to_string("permission-request").unwrap())
        }
    }

    impl Drop for PermissionReplyFixture {
        fn drop(&mut self) {
            let session = sessions().lock().unwrap().remove(&self.id);
            if let Some(session) = session {
                stop_tree_with(&mut *session.child.lock().unwrap(), poll_tree)
                    .expect("reap disposable test runner");
            }
        }
    }

    pub(crate) fn native_pending_count(session_id: &str) -> usize {
        sessions().lock().unwrap().get(session_id).unwrap().requests.len()
    }

    pub(crate) struct NativeFixture {
        // Close and join the pipe threads before the registry fixture reaps its child.
        pipe: Option<PermissionPipeCapture>,
        fixture: PermissionReplyFixture,
        skip: bool,
        stale: bool,
        recovery_writer: Mutex<Option<mpsc::Sender<Value>>>,
    }

    impl NativeFixture {
        pub fn new_retry() -> Self {
            let mut fixture = Self::new(false);
            let (writer, receiver) = mpsc::channel();
            drop(receiver);
            *fixture.recovery_writer.get_mut().unwrap() = sessions().lock().unwrap().get_mut(&fixture.fixture.id).unwrap().writer.replace(writer);
            fixture
        }

        pub fn recovery(&self) -> Box<dyn FnOnce() + Send> {
            let id = self.fixture.id.clone();
            let before = sessions().lock().unwrap()[&id].requests.clone();
            let writer = self.recovery_writer.lock().unwrap().take().unwrap();
            let received = Arc::clone(&self.pipe.as_ref().unwrap().received);
            Box::new(move || {
                let mut registry = sessions().lock().unwrap();
                let session = registry.get_mut(&id).unwrap();
                assert_eq!(session.requests, before);
                assert!(matches!(received.lock().unwrap().try_recv(), Err(mpsc::TryRecvError::Empty)));
                session.writer = Some(writer);
            })
        }

        pub fn new(skip: bool) -> Self {
            let fixture = PermissionReplyFixture::new();
            let pipe = Some(PermissionPipeCapture::new(&fixture));
            Self {
                pipe,
                fixture,
                skip,
                stale: false,
                recovery_writer: Mutex::new(None),
            }
        }

        pub fn new_stale() -> Self {
            Self {
                pipe: None,
                fixture: PermissionReplyFixture::new(),
                skip: false,
                stale: true,
                recovery_writer: Mutex::new(None),
            }
        }

        pub fn command(&self) -> &'static str {
            "codex_permission_reply"
        }

        pub fn body(&self) -> Value {
            if self.stale {
                return json!({
                    "sessionId": self.fixture.id,
                    "requestId": serde_json::to_string("stale-request").unwrap(),
                    "decision": "once",
                    "answers": { "choice": "A\nB" },
                });
            }
            let request_id = serde_json::to_string("permission-request").unwrap();
            let (decision, answers) = if self.skip {
                ("reject", Value::Null)
            } else {
                ("once", json!({ "choice": "A\nB" }))
            };
            json!({
                "sessionId": self.fixture.id,
                "requestId": request_id,
                "decision": decision,
                "answers": answers,
            })
        }

        pub fn verify(&self) {
            if self.stale {
                assert!(
                    self.fixture.pending(),
                    "stale reply must retain pending Codex request"
                );
                assert!(matches!(
                    self.fixture.writes.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                return;
            }
            assert!(!self.fixture.pending());
            let jsonl = self.pipe.as_ref().unwrap().receive();
            assert!(jsonl.ends_with('\n'));
            assert_eq!(jsonl.bytes().filter(|&byte| byte == b'\n').count(), 1);
            let expected = if self.skip {
                json!({ "id": "permission-request", "result": { "answers": {} } })
            } else {
                json!({ "id": "permission-request", "result": {
                    "answers": { "choice": { "answers": ["A\nB"] } },
                } })
            };
            assert_eq!(jsonl, format!("{expected}\n"));
            assert_eq!(serde_json::from_str::<Value>(&jsonl).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn native_submit_and_skip_verify_child_stdin() {
        for skip in [false, true] {
            let fixture = NativeFixture::new(skip);
            let body = fixture.body();
            codex_permission_reply(
                body["sessionId"].as_str().unwrap().into(),
                body["requestId"].as_str().unwrap().into(),
                body["decision"].as_str().unwrap().into(),
                body.get("answers")
                    .filter(|value| !value.is_null())
                    .cloned(),
            )
            .await
            .unwrap();
            fixture.verify();
        }
    }

    #[tokio::test]
    async fn codex_permission_reply_looks_up_the_requested_registry_entry() {
        let fixture = PermissionReplyFixture::new();
        let result = codex_permission_reply(
            format!("{}-missing", fixture.id),
            serde_json::to_string("permission-request").unwrap(),
            "once".into(),
            None,
        )
        .await;
        assert_eq!(result, Err("Codex is not connected".into()));
        assert!(fixture.pending());
        assert!(matches!(
            fixture.writes.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn codex_reply_dispatcher_deserializes_arguments_and_reaches_registry() {
        let fixture = PermissionReplyFixture::new();
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![codex_permission_reply])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let invoke = |body| tauri::webview::InvokeRequest {
            cmd: "codex_permission_reply".into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        };
        let body = json!({"sessionId": fixture.id, "requestId": serde_json::to_string("permission-request").unwrap(), "decision":"once", "answers":{"choice":"A\nB"}});
        tauri::test::assert_ipc_response(
            &webview,
            invoke(body.clone()),
            Ok::<_, Value>(Value::Null),
        );
        assert!(!fixture.pending());
        let queued = fixture.writes.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            queued["result"]["answers"]["choice"]["answers"],
            json!(["A\nB"])
        );
        tauri::test::assert_ipc_response(
            &webview,
            invoke(body),
            Err::<Value, _>(json!("Codex request is no longer pending")),
        );
    }

    #[tokio::test]
    async fn codex_permission_reply_writes_jsonl_removes_pending_and_rejects_stale_reply() {
        let fixture = PermissionReplyFixture::new();
        assert_eq!(fixture.reply().await, Ok(()));
        let value = fixture.writes.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut jsonl = Vec::new();
        write_line(&mut jsonl, &value).unwrap();
        assert_eq!(jsonl.last(), Some(&b'\n'));
        assert_eq!(jsonl.iter().filter(|&&byte| byte == b'\n').count(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&jsonl).unwrap(),
            json!({ "id": "permission-request", "result": {
                "answers": { "choice": { "answers": ["A\nB"] } },
            } })
        );
        assert!(!fixture.pending());
        assert_eq!(
            fixture.reply().await,
            Err("Codex request is no longer pending".into())
        );
        assert!(matches!(
            fixture.writes.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn codex_permission_reply_failed_send_retains_pending_request() {
        let mut fixture = PermissionReplyFixture::new();
        let (_unused_sender, replacement) = mpsc::channel();
        drop(std::mem::replace(&mut fixture.writes, replacement));
        let error = fixture.reply().await.unwrap_err();
        assert!(error.starts_with("Codex writer is closed:"), "{error}");
        assert!(fixture.pending());
    }

    #[test]
    #[ignore = "requires captured ChatPane IPC fixture and an isolated output directory"]
    fn question_ipc_probe_codex() {
        let fixture = std::env::var_os("VERTA_QUESTION_IPC_FIXTURE").expect("IPC fixture path");
        let calls: Vec<Value> =
            serde_json::from_slice(&std::fs::read(fixture).expect("read IPC fixture"))
                .expect("IPC fixture array");
        assert_eq!(calls.len(), 6, "submit and skip for each agent");
        let calls: Vec<_> = calls
            .iter()
            .filter(|call| call["command"] == "codex_permission_reply")
            .collect();
        assert_eq!(calls.len(), 2);
        let mut output = Vec::new();
        for (call, skip) in calls.into_iter().zip([false, true]) {
            let request_id = if skip { "req-skip" } else { "req-submit" };
            let decision = if skip { "reject" } else { "once" };
            let answers = if skip {
                Value::Null
            } else {
                json!({ "format": "Brief", "sections": "API" })
            };
            assert_eq!(
                call["args"],
                json!({
                    "sessionId": "isolated-codex", "requestId": serde_json::to_string(request_id).unwrap(),
                    "decision": decision, "answers": answers,
                })
            );
            let args = &call["args"];
            let request = json!({
                "id": serde_json::from_str::<Value>(args["requestId"].as_str().unwrap()).unwrap(), "method": "item/tool/requestUserInput",
                "params": { "questions": [
                    { "id": "format", "question": "Format?", "options": [{ "label": "Brief" }, { "label": "Detailed" }] },
                    { "id": "sections", "question": "Sections?", "multiSelect": true, "options": [{ "label": "API" }, { "label": "Notes" }] },
                ] },
            });
            let result = approval_result(
                &request,
                args["decision"].as_str().unwrap(),
                args.get("answers").filter(|value| !value.is_null()),
            )
            .expect("convert captured Codex answer");
            output.push(json!({ "id": request["id"], "result": result }));
        }
        let directory = std::path::PathBuf::from(
            std::env::var_os("VERTA_QUESTION_RPC_OUTPUT").expect("RPC output directory"),
        );
        std::fs::create_dir_all(&directory).expect("create probe output directory");
        std::fs::write(
            directory.join("codex.json"),
            serde_json::to_vec_pretty(&output).unwrap(),
        )
        .expect("write Codex probe output");
    }

    #[test]
    fn a_turn_preserves_saved_security_policy_and_carries_only_requested_overrides() {
        let params = turn_params(
            "thread-a",
            json!([{ "type": "text", "text": "hello", "text_elements": [] }]),
            Some("model-a"),
            Some("high"),
        );
        assert_eq!(params["threadId"], "thread-a");
        assert_eq!(params["model"], "model-a");
        assert_eq!(params["effort"], "high");
        assert!(params.get("approvalPolicy").is_none());
        assert!(params.get("sandboxPolicy").is_none());
        assert!(turn_params("t", json!([]), None, None)
            .get("model")
            .is_none());
    }

    #[test]
    fn approvals_answer_the_protocol_that_asked_instead_of_auto_granting() {
        let command = json!({ "method": "item/commandExecution/requestApproval", "params": {} });
        assert_eq!(
            approval_result(&command, "once", None).unwrap(),
            json!({ "decision": "accept" })
        );
        assert_eq!(
            approval_result(&command, "reject", None).unwrap(),
            json!({ "decision": "decline" })
        );
        assert!(approval_result(&command, "anything", None).is_err());
        let permissions = json!({ "method": "item/permissions/requestApproval", "params": { "permissions": { "network": { "enabled": true } } } });
        assert_eq!(
            approval_result(&permissions, "reject", None).unwrap(),
            json!({ "permissions": {}, "scope": "turn" })
        );
        assert_eq!(
            approval_result(&permissions, "once", None).unwrap(),
            json!({ "permissions": { "network": { "enabled": true } }, "scope": "turn" })
        );
    }

    #[test]
    fn a_question_reply_uses_question_ids_and_never_grants_a_tool() {
        let request = json!({ "method": "item/tool/requestUserInput", "params": { "questions": [{ "id": "choice" }] } });
        assert_eq!(
            approval_result(&request, "once", Some(&json!({ "choice": "A" }))).unwrap(),
            json!({ "answers": { "choice": { "answers": ["A"] } } })
        );
        assert_eq!(
            approval_result(&request, "reject", None).unwrap(),
            json!({ "answers": {} })
        );
        assert!(approval_result(&json!({ "method": "unknown" }), "once", None).is_err());
    }

    #[test]
    fn an_exit_answers_waiters_instead_of_dropping_their_channels() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut pending = std::collections::HashMap::from([(1, tx)]);
        fail_pending(&mut pending, "Codex closed");
        assert_eq!(rx.recv().unwrap().unwrap_err(), "Codex closed");
        assert!(pending.is_empty());
    }

    #[test]
    fn child_thread_notifications_cannot_settle_the_parent_turn() {
        assert!(!belongs_to_thread(
            &json!({ "method": "turn/completed", "params": { "threadId": "child" } }),
            "parent"
        ));
        assert!(belongs_to_thread(
            &json!({ "method": "turn/started", "params": { "threadId": "parent" } }),
            "parent"
        ));
        assert!(belongs_to_thread(
            &json!({ "id": 1, "result": {} }),
            "parent"
        ));
    }

    #[test]
    fn thread_reverted_notification_clears_live_usage() {
        let mut session = fixture_session();
        session.turn = Some("turn".into());
        session.requests.insert("request".into(), json!({}));
        assert!(process_record(
            &mut session,
            &json!({ "method": "thread/reverted", "params": { "threadId": "thread-a" } })
        ));
        assert!(session.turn.is_none() && session.requests.is_empty());
        assert!(session.usage.is_none());
    }

    #[test]
    fn successful_revert_response_clears_live_usage_without_notification() {
        let mut session = fixture_session();
        let (tx, rx) = mpsc::channel();
        session.pending.insert(1, tx);
        assert!(!process_record(
            &mut session,
            &json!({ "id": 1, "result": { "thread": { "id": "thread-a" } } })
        ));
        rx.recv().unwrap().unwrap();
        successful_revert(&mut session);
        assert!(session.usage.is_none());
    }

    #[test]
    fn eof_retains_owner_without_waiting_and_disables_the_live_write_queue() {
        let mut session = fixture_session();
        let (writer, writes) = mpsc::channel();
        session.writer = Some(writer);
        session.turn = Some("running".into());
        session.requests.insert("approval".into(), json!({}));
        let (response, answer) = mpsc::channel();
        session.pending.insert(1, response);
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        let _busy_child = owner.lock().unwrap();
        assert!(transport_ended(
            &registry,
            "thread",
            &owner,
            "EOF is not exit"
        ));
        assert_eq!(answer.recv().unwrap().unwrap_err(), "EOF is not exit");
        let registry = registry.lock().unwrap();
        let session = registry.get("thread").expect("EOF must retain the owner");
        assert!(Arc::ptr_eq(&session.child, &owner));
        assert!(!session.loaded && session.turn.is_none() && session.requests.is_empty());
        assert!(session.connected().is_err());
        assert!(session.send(json!({ "method": "turn/start" })).is_err());
        assert!(writes.try_recv().is_err());
    }

    #[test]
    fn failed_close_retains_the_exact_owner_for_retry() {
        let session = fixture_session();
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        for reason in ["try_wait failed", "exit not confirmed", "wait failed"] {
            assert_eq!(
                close_owner_with(&registry, "thread", |_| Err(reason.into())),
                Err(reason.into())
            );
            let registry = registry.lock().unwrap();
            let retained = registry
                .get("thread")
                .expect("failed close must remain retryable");
            assert!(Arc::ptr_eq(&retained.child, &owner));
            assert!(retained.connected().is_err());
        }
        let mut stopped = false;
        close_owner_with(&registry, "thread", |_| {
            stopped = true;
            Ok(())
        })
        .unwrap();
        assert!(stopped);
        assert!(registry.lock().unwrap().is_empty());
    }

    #[test]
    fn a_reconnect_retries_a_retained_disconnected_owner_before_replacement() {
        let mut previous = fixture_session();
        let previous_owner = Arc::clone(&previous.child);
        disconnect(&mut previous, "synthetic transport EOF");
        let registry = Mutex::new(HashMap::from([("thread".into(), previous)]));
        let failed = reuse_or_close_with(&registry, "thread", |id| {
            close_owner_with(&registry, id, |_| Err("job exit not confirmed".into()))
        });
        assert_eq!(failed, Err("job exit not confirmed".into()));
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &previous_owner
        ));

        let result = reuse_or_close_with(&registry, "thread", |id| {
            close_owner_with(&registry, id, |_| Ok(()))
        });
        assert_eq!(result, Ok(false));
        assert!(registry.lock().unwrap().is_empty());
    }

    #[test]
    fn a_connected_loaded_owner_is_reused_without_closing() {
        let session = fixture_session();
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert_eq!(
            reuse_or_close_with(&registry, "thread", |_| panic!("must reuse loaded owner")),
            Ok(true)
        );
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &owner
        ));
    }

    #[test]
    fn an_unloaded_owner_must_close_before_startup_and_absent_owners_need_no_close() {
        let mut session = fixture_session();
        session.loaded = false;
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert_eq!(
            reuse_or_close_with(&registry, "thread", |id| {
                close_owner_with(&registry, id, |_| Ok(()))
            }),
            Ok(false)
        );
        assert!(registry.lock().unwrap().is_empty());
        assert_eq!(
            reuse_or_close_with(&registry, "thread", |_| panic!("no owner to close")),
            Ok(false)
        );
    }

    #[test]
    fn close_keeps_a_disconnected_owner_visible_without_holding_the_registry_lock() {
        let mut session = fixture_session();
        let owner = Arc::clone(&session.child);
        let (response, answer) = mpsc::channel();
        session.pending.insert(1, response);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        close_owner_with(&registry, "thread", |_| {
            let sessions = registry
                .try_lock()
                .expect("stop must not hold the session registry");
            let retained = sessions
                .get("thread")
                .expect("ensure must still see the closing owner");
            assert!(retained.connected().is_err());
            drop(sessions);
            assert!(answer.recv().unwrap().is_err());
            assert!(transport_ended(
                &registry,
                "thread",
                &owner,
                "EOF during close"
            ));
            Ok(())
        })
        .unwrap();
        assert!(registry.lock().unwrap().is_empty());
    }

    #[test]
    fn stale_reader_and_close_completion_cannot_clear_a_replacement_owner() {
        let session = fixture_session();
        let old = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        let replacement = fixture_session();
        let new = Arc::clone(&replacement.child);
        close_owner_with(&registry, "thread", |_| {
            registry
                .lock()
                .unwrap()
                .insert("thread".into(), replacement);
            assert!(!transport_ended(&registry, "thread", &old, "stale EOF"));
            Ok(())
        })
        .unwrap();
        let registry = registry.lock().unwrap();
        let session = registry.get("thread").unwrap();
        assert!(Arc::ptr_eq(&session.child, &new));
        assert!(session.connected().is_ok());
        assert!(session.loaded);
    }

    struct TreeFixture {
        shell_exited: bool,
        empty: Result<bool, String>,
        stopped: bool,
    }

    impl OwnedTree for TreeFixture {
        fn launcher_exited(&mut self) -> Result<bool, String> {
            Ok(self.shell_exited)
        }
        fn job_empty(&self) -> Result<bool, String> {
            self.empty.clone()
        }
        fn terminate(&mut self) -> Result<(), String> {
            self.stopped = true;
            Ok(())
        }
    }

    #[test]
    fn exited_shell_with_live_appserver_is_not_an_empty_tree() {
        let mut tree = TreeFixture {
            shell_exited: true,
            empty: Ok(false),
            stopped: false,
        };
        assert!(!tree_exited(&mut tree).unwrap());
        assert!(!tree.stopped);
    }

    #[test]
    fn job_query_failure_after_shell_exit_retains_both_handles_for_retry() {
        let session = fixture_with_child(TreeFixture {
            shell_exited: true,
            empty: Err("job query failed".into()),
            stopped: false,
        });
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert_eq!(
            close_owner_with(&registry, "thread", |tree| stop_tree_with(
                tree,
                tree_exited
            )),
            Err("job query failed".into())
        );
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &owner
        ));
        assert!(!owner.lock().unwrap().stopped);
        owner.lock().unwrap().empty = Ok(true);
        close_owner_with(&registry, "thread", |tree| {
            stop_tree_with(tree, tree_exited)
        })
        .unwrap();
        assert!(registry.lock().unwrap().is_empty());
    }

    #[test]
    fn job_timeout_after_shell_exit_retains_owner_until_empty_is_verified() {
        let session = fixture_with_child(TreeFixture {
            shell_exited: true,
            empty: Ok(false),
            stopped: false,
        });
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert!(close_owner_with(&registry, "thread", |tree| stop_tree_with(
            tree,
            tree_exited
        ))
        .is_err());
        assert!(owner.lock().unwrap().stopped);
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &owner
        ));
        assert!(registry.lock().unwrap()["thread"].connected().is_err());
        owner.lock().unwrap().empty = Ok(true);
        close_owner_with(&registry, "thread", |tree| {
            stop_tree_with(tree, tree_exited)
        })
        .unwrap();
        assert!(registry.lock().unwrap().is_empty());
    }

    #[test]
    fn only_an_empty_job_and_exited_launcher_complete_close() {
        let mut tree = TreeFixture {
            shell_exited: true,
            empty: Ok(true),
            stopped: false,
        };
        stop_tree_with(&mut tree, tree_exited).unwrap();
        assert!(!tree.stopped);
        tree.shell_exited = false;
        assert!(!tree_exited(&mut tree).unwrap());
    }

    #[test]
    fn terminating_one_job_requires_rechecking_it_and_leaves_other_owners_alone() {
        let tree = || TreeFixture {
            shell_exited: true,
            empty: Ok(false),
            stopped: false,
        };
        let session = fixture_with_child(tree());
        let other = fixture_with_child(tree());
        let other_owner = Arc::clone(&other.child);
        let registry = Mutex::new(HashMap::from([
            ("thread".into(), session),
            ("other".into(), other),
        ]));
        let mut polls = 0;
        close_owner_with(&registry, "thread", |tree| {
            stop_tree_with(tree, |tree| {
                polls += 1;
                if tree.stopped {
                    tree.empty = Ok(true);
                }
                tree_exited(tree)
            })
        })
        .unwrap();
        assert_eq!(polls, 2);
        let registry = registry.lock().unwrap();
        assert!(!registry.contains_key("thread"));
        assert!(Arc::ptr_eq(&registry["other"].child, &other_owner));
        assert!(registry["other"].connected().is_ok());
        assert!(!other_owner.lock().unwrap().stopped);
    }

    #[test]
    fn query_error_after_termination_is_not_treated_as_exit() {
        let session = fixture_with_child(TreeFixture {
            shell_exited: true,
            empty: Ok(false),
            stopped: false,
        });
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert_eq!(
            close_owner_with(&registry, "thread", |tree| stop_tree_with(tree, |tree| {
                if tree.stopped {
                    tree.empty = Err("post-stop query failed".into());
                }
                tree_exited(tree)
            })),
            Err("post-stop query failed".into())
        );
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &owner
        ));
        assert!(owner.lock().unwrap().stopped);
    }

    #[test]
    fn termination_failure_keeps_the_job_owner_retryable() {
        struct Refused;
        impl OwnedTree for Refused {
            fn launcher_exited(&mut self) -> Result<bool, String> {
                Ok(true)
            }
            fn job_empty(&self) -> Result<bool, String> {
                Ok(false)
            }
            fn terminate(&mut self) -> Result<(), String> {
                Err("job termination denied".into())
            }
        }
        let session = fixture_with_child(Refused);
        let owner = Arc::clone(&session.child);
        let registry = Mutex::new(HashMap::from([("thread".into(), session)]));
        assert_eq!(
            close_owner_with(&registry, "thread", |tree| stop_tree_with(
                tree,
                tree_exited
            )),
            Err("job termination denied".into())
        );
        assert!(Arc::ptr_eq(
            &registry.lock().unwrap()["thread"].child,
            &owner
        ));
        assert!(registry.lock().unwrap()["thread"].connected().is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires explicitly authorized isolated Codex runtime"]
    fn isolated_codex_runtime_creates_a_disposable_thread_and_confirms_job_exit() {
        let root = std::fs::canonicalize(
            std::env::var_os("VERTA_CODEX_SMOKE_ROOT").expect("explicit smoke root"),
        )
        .unwrap();
        let root_plain = std::path::PathBuf::from(super::super::codex::strip_windows_prefix(
            &root.to_string_lossy(),
        ));
        let home =
            std::fs::canonicalize(std::env::var_os("CODEX_HOME").expect("isolated CODEX_HOME"))
                .unwrap();
        let home_plain = std::path::PathBuf::from(super::super::codex::strip_windows_prefix(
            &home.to_string_lossy(),
        ));
        let cwd = std::fs::canonicalize(root.join("workspace")).unwrap();
        assert_eq!(home, root.join("codex-home"));
        assert!(
            home.read_dir().unwrap().next().is_none(),
            "home must be empty before launch"
        );
        assert!(
            cwd.read_dir().unwrap().next().is_none(),
            "workspace must be empty before launch"
        );
        std::fs::write(
            home.join("config.toml"),
            r#"model = "isolated-no-model"
model_provider = "isolated-smoke"
cli_auth_credentials_store = "file"
[model_providers.isolated-smoke]
name = "Isolated offline smoke"
base_url = "http://127.0.0.1:9/v1"
wire_api = "responses"
requires_openai_auth = false
"#,
        )
        .unwrap();
        assert!(
            std::env::vars_os().all(|(key, _)| {
                let key = key.to_string_lossy().to_ascii_uppercase();
                !["API_KEY", "TOKEN", "CREDENTIAL", "OPENAI"]
                    .iter()
                    .any(|part| key.contains(part))
                    && (key == "CODEX_HOME"
                        || key.starts_with("VERTA_CODEX_SMOKE_")
                        || !key.contains("CODEX"))
            }),
            "runtime must not inherit credential environment variables"
        );
        let program = std::path::PathBuf::from(
            std::env::var_os("VERTA_CODEX_SMOKE_PROGRAM").expect("explicit installed program"),
        );
        assert!(program.is_absolute() && program.is_file());
        let (mut child, mut stdin, stdout) =
            spawn_codex(&program, cwd.to_str().unwrap()).expect("owned Codex launch");
        assert!(
            !child.job_empty().unwrap(),
            "new launcher must belong to the owned job"
        );
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(value) = serde_json::from_str::<Value>(&line) {
                    if tx.send(value).is_err() {
                        break;
                    }
                }
            }
        });
        let mut rpc = |id: u64, method: &str, params: Value| {
            write_line(
                &mut stdin,
                &json!({ "id": id, "method": method, "params": params }),
            )
            .unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                let record = rx
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .expect("bounded Codex response");
                if record["id"].as_u64() == Some(id) {
                    assert!(
                        record.get("error").is_none(),
                        "{method}: {}",
                        record["error"]
                    );
                    if method == "initialize" {
                        write_line(&mut stdin, &json!({ "method": "initialized" })).unwrap();
                    }
                    break record["result"].clone();
                }
            }
        };
        let initialized = rpc(
            1,
            "initialize",
            json!({
                "clientInfo": { "name": "verta-isolated-smoke", "version": "1" },
                "capabilities": { "experimentalApi": true, "requestAttestation": false }
            }),
        );
        println!("isolated initialize: {}", initialized["userAgent"]);
        let created = rpc(
            2,
            "thread/start",
            json!({ "cwd": cwd, "approvalPolicy": "never", "sandbox": "read-only" }),
        );
        let id = created["thread"]["id"]
            .as_str()
            .expect("temporary thread id");
        println!("created isolated thread: {id}");
        let loaded = rpc(
            3,
            "thread/read",
            json!({ "threadId": id, "includeTurns": false }),
        );
        let files: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        drop(rpc);
        drop(stdin);
        stop_tree_with(&mut child, poll_tree).expect("confirmed whole-job shutdown");
        assert!(child.launcher_exited().unwrap() && child.job_empty().unwrap());
        reader.join().unwrap();
        assert_eq!(loaded["thread"]["id"].as_str(), Some(id));
        assert_eq!(loaded["thread"]["cwd"], created["thread"]["cwd"]);
        assert!(
            files
                .iter()
                .any(|name| name.to_string_lossy().starts_with("state_")
                    && name.to_string_lossy().ends_with(".sqlite")),
            "thread metadata must be written under the isolated home"
        );
        let rollout = std::path::PathBuf::from(super::super::codex::strip_windows_prefix(
            loaded["thread"]["path"]
                .as_str()
                .expect("thread rollout path"),
        ));
        assert!(
            rollout.starts_with(&root_plain),
            "rollout must stay inside disposable root"
        );
        assert!(
            rollout.starts_with(&home_plain),
            "rollout path must stay inside isolated Codex home"
        );
        let parent = rollout.parent().unwrap();
        std::fs::create_dir_all(parent).unwrap();
        let parent = std::fs::canonicalize(parent).unwrap();
        assert!(
            parent.starts_with(&home),
            "rollout parent must stay inside isolated Codex home"
        );
        let rollout = parent.join(rollout.file_name().unwrap());
        let mut transcript = std::fs::File::create(&rollout).unwrap();
        writeln!(transcript, "{}", json!({
            "type":"session_meta", "payload":{"session_id":id,"id":id,"history_mode":"paginated"}
        })).unwrap();
        writeln!(transcript, "{}", json!({
            "timestamp":"2026-12-16T00:00:00Z", "type":"event_msg", "payload":{
                "type":"item_completed", "turn_id":"verta-smoke-turn", "started_at_ms":1000, "completed_at_ms":1000,
                "item":{"type":"UserMessage","id":"verta-smoke-user","content":[{"type":"text","text":"synthetic panel smoke user"}]}
            }
        })).unwrap();
        writeln!(transcript, "{}", json!({
            "timestamp":"2026-12-16T00:00:01Z", "type":"event_msg", "payload":{
                "type":"item_completed", "turn_id":"verta-smoke-turn", "started_at_ms":2000, "completed_at_ms":2001,
                "item":{"type":"AgentMessage","id":"verta-smoke-assistant","content":[{"type":"Text","text":"synthetic panel smoke answer"}]}
            }
        })).unwrap();
        drop(transcript);
        let db = home.join(
            files
                .iter()
                .find(|name| {
                    name.to_string_lossy().starts_with("state_")
                        && name.to_string_lossy().ends_with(".sqlite")
                })
                .unwrap(),
        );
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection.execute(
            "INSERT INTO threads (id, rollout_path, created_at, updated_at, source, model_provider, cwd, sandbox_policy, approval_mode, model, reasoning_effort, name, title, updated_at_ms, tokens_used, archived, first_user_message, attached_thread_parent_id)
             VALUES (?1, ?2, 1797431327, 1797431327, 'vscode', 'isolated-smoke', ?3, '{\"type\":\"readOnly\"}', 'never', 'isolated-no-model', NULL, 'isolated panel smoke', 'isolated panel smoke', 1797431327000, 0, 0, 'synthetic panel smoke user', NULL)",
            rusqlite::params![id, rollout.to_string_lossy(), cwd.to_string_lossy()],
        ).unwrap();
        let row_count: i64 = connection
            .query_row("SELECT count(*) FROM threads WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(row_count, 1);
        drop(connection);
        let listed =
            super::super::codex::list_at(&db, Some(&home)).expect("panel session-list reader");
        assert!(
            listed.sessions.iter().any(|session| session.id == id),
            "temporary thread must appear in panel session list"
        );
        let page =
            super::super::codex_history::page(&db, id, None, 20).expect("panel history reader");
        let text: Vec<_> = page
            .blocks
            .iter()
            .filter_map(|block| block.text.as_deref())
            .collect();
        assert!(text.contains(&"synthetic panel smoke user"), "{text:?}");
        assert!(text.contains(&"synthetic panel smoke answer"), "{text:?}");
        println!("isolated thread read and launcher/job exit confirmed; no prompt sent");
    }

    #[cfg(windows)]
    #[test]
    fn windows_launch_quotes_spaces_and_refuses_shell_expansion_paths() {
        let (line, shim) =
            windows_launch_line(Path::new(r"C:\Program Files\工具\codex.cmd")).unwrap();
        assert!(shim);
        assert_eq!(
            line,
            r#"cmd.exe /D /S /C ""C:\Program Files\工具\codex.cmd" app-server --listen stdio://""#
        );
        let (line, shim) = windows_launch_line(Path::new(r"C:\Program Files\codex.exe")).unwrap();
        assert!(!shim);
        assert_eq!(
            line,
            r#""C:\Program Files\codex.exe" app-server --listen stdio://"#
        );
        for path in [
            r"C:\%unknown%\codex.cmd",
            r"C:\a&b\codex.bat",
            "C:\\bad\"\\codex.exe",
            "bad\0.exe",
        ] {
            assert!(windows_launch_line(Path::new(path)).is_err(), "{path:?}");
        }
    }

    fn fixture_session() -> Session<()> {
        fixture_with_child(())
    }

    fn fixture_with_child<C>(child: C) -> Session<C> {
        let (writer, _rx) = mpsc::channel();
        Session {
            child: Arc::new(Mutex::new(child)),
            writer: Some(writer),
            next_id: 1,
            pending: HashMap::new(),
            requests: HashMap::new(),
            turn: None,
            model: None,
            effort: None,
            models: Vec::new(),
            loaded: true,
            catalogue_error: None,
            usage: Some(ContextUsage {
                used: 42,
                window: Some(100),
                model: Some("model".into()),
            }),
        }
    }
}
