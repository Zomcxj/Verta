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

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

use super::chat_service::PermissionRequest;

/// The program the pane drives. Resolved through `PATH` (`which` honours `PATHEXT` on Windows, so
/// this finds npm's `claude.cmd`).
const CLAUDE_PROGRAM: &str = "claude";

/// What the pane needs to know before it offers a send button.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeState {
    pub installed: bool,
    /// Whether *this app* has a process for the session. A turn started in a terminal is not
    /// reported here: the pane only ever reflects what it started itself.
    pub running: bool,
    /// Whether another claude process is working on the session, which is a reason not to start
    /// a second one: two processes appending to one transcript overwrite each other's turns.
    pub busy: bool,
    pub pending: Vec<PermissionRequest>,
}

/// The flags one resumed session runs with.
///
/// `--session-id` is not among them: naming an existing session again exits 1, and every session
/// this pane opens already exists. `--permission-mode` is not among them either - the user's own
/// setting decides when a tool has to ask.
pub(crate) fn claude_args(session_id: &str) -> Vec<String> {
    [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompts",
        "host",
        "--resume",
        session_id,
    ]
    .iter()
    .map(|arg| (*arg).to_string())
    .collect()
}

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
pub(crate) fn control_response(
    request_id: &str,
    allow: bool,
    input: Option<Value>,
) -> String {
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
    /// `can_use_tool` requests the CLI is blocked on, kept here so a pane that was closed and
    /// reopened can still be told what is pending.
    pending: Vec<PermissionRequest>,
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Start a process for a session and follow its output.
fn spawn(app: &AppHandle, session_id: &str, cwd: &str) -> Result<(Child, ChildStdin), String> {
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
        .args(claude_args(session_id))
        .current_dir(Path::new(cwd))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::modules::proc::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start claude: {error}"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or("claude started without a stdin")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("claude started without a stdout")?;

    let watched = session_id.to_string();
    let handle = app.clone();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            remember_pending(&watched, &line);
            let _ = handle.emit(
                "claude://event",
                serde_json::json!({ "sessionId": watched, "line": line }),
            );
        }
        // The process is gone (finished, stopped, or crashed). Whatever it was waiting on is
        // moot, and the entry must not outlive it.
        let mut registry = sessions().lock().expect("claude sessions");
        if let Some(mut session) = registry.remove(&watched) {
            let _ = session.child.try_wait();
        }
        let _ = handle.emit(
            "claude://exit",
            serde_json::json!({ "sessionId": watched }),
        );
    });
    Ok((child, stdin))
}

/// Record a tool request in the registry, so `claude_state` can report it.
fn remember_pending(session_id: &str, line: &str) {
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if value.get("type").and_then(Value::as_str) != Some("control_request") {
        return;
    }
    let Some(request) = value.get("request") else {
        return;
    };
    if request.get("subtype").and_then(Value::as_str) != Some("can_use_tool") {
        return;
    }
    let Some(request_id) = value.get("request_id").and_then(Value::as_str) else {
        return;
    };
    let pending = permission_request(request_id, request);
    let mut registry = sessions().lock().expect("claude sessions");
    if let Some(session) = registry.get_mut(session_id) {
        session.pending.push(pending);
    }
}

fn write_line(session_id: &str, line: &str) -> Result<(), String> {
    let mut registry = sessions().lock().expect("claude sessions");
    let session = registry
        .get_mut(session_id)
        .ok_or("claude is not running for this session")?;
    session
        .stdin
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|error| format!("cannot write to claude: {error}"))?;
    session
        .stdin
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
    refuse_if_busy(busy_now().as_deref(), &session_id)?;
    // Built before the process is started: an unreadable attachment must not leave a child behind.
    let line = user_line_with(&text, &attachments.unwrap_or_default())?;
    let started = sessions().lock().expect("claude sessions").contains_key(&session_id);
    if !started {
        let (child, stdin) = spawn(&app, &session_id, &cwd)?;
        sessions()
            .lock()
            .expect("claude sessions")
            .insert(
                session_id.clone(),
                Session {
                    child,
                    stdin,
                    pending: Vec::new(),
                },
            );
    }
    write_line(&session_id, &line)
}

#[tauri::command]
pub async fn claude_stop(session_id: String) -> Result<(), String> {
    let session = sessions()
        .lock()
        .expect("claude sessions")
        .remove(&session_id);
    match session {
        Some(session) => {
            kill_tree(session.child.id());
            Ok(())
        }
        // Nothing running is not a failure: the button was pressed on a turn that just ended.
        None => Ok(()),
    }
}

#[tauri::command]
pub async fn claude_permission_reply(
    session_id: String,
    request_id: String,
    decision: String,
    input: Option<Value>,
) -> Result<(), String> {
    let allow = match decision.as_str() {
        "allow" => true,
        "deny" => false,
        other => return Err(format!("unknown claude permission decision: {other}")),
    };
    {
        let mut registry = sessions().lock().expect("claude sessions");
        let session = registry
            .get_mut(&session_id)
            .ok_or("claude is not running for this session")?;
        session.pending.retain(|request| request.id != request_id);
    }
    write_line(
        &session_id,
        &control_response(&request_id, allow, input),
    )
}

#[tauri::command]
pub async fn claude_close(session_id: String) -> Result<(), String> {
    claude_stop(session_id).await
}

#[tauri::command]
pub async fn claude_state(session_id: String) -> Result<ClaudeState, String> {
    let registry = sessions().lock().expect("claude sessions");
    let session = registry.get(&session_id);
    Ok(ClaudeState {
        installed: claude_program().is_some(),
        running: session.is_some(),
        busy: is_busy(busy_now().as_deref(), &session_id),
        pending: session.map(|session| session.pending.clone()).unwrap_or_default(),
    })
}

/// Kill every process this app started. Called on the way out: a destructor is not guaranteed.
pub fn kill_all() {
    let mut registry = sessions().lock().expect("claude sessions");
    for (_, session) in registry.drain() {
        kill_tree(session.child.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flags_resume_an_existing_session_and_ask_the_host() {
        let args = claude_args("2f1c0b1e-0000-4000-8000-000000000000");
        assert!(args.contains(&"--resume".to_string()));
        assert!(args.contains(&"--permission-prompts".to_string()));
        assert!(args.contains(&"host".to_string()));
        assert!(args.contains(&"--include-partial-messages".to_string()));
        assert!(
            !args.contains(&"--permission-mode".to_string()),
            "the user's own setting decides when a tool asks"
        );
        assert!(
            !args.contains(&"--session-id".to_string()),
            "naming an existing session again exits 1"
        );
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
        assert!(!line.contains('\n'), "one line, or the stream desynchronises");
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
