//! Sending into an opencode session through the service that already runs it.
//!
//! opencode keeps a service on the loopback interface to hold its sessions, and that service is the
//! only thing allowed to write them: this app reads the store (see `conversation.rs`) and never
//! writes it. The service's own v2 API is what this module speaks - `prompt` to send, `interrupt`
//! to stop, the permission and form routes to reply, and `GET /api/event` for what happens next.
//!
//! Where the service is and what password opens it is already known to this app: `service_turns.rs`
//! reads `service.json` beside the service's state and authenticates with HTTP Basic. This module
//! reuses that, re-reading the file before every request so a service that restarted under a new
//! password is picked up rather than failing until the app restarts.
//!
//! The event stream is forwarded, not interpreted: one subscription per session, and every payload
//! for that session goes to the frontend as a `chat://event`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tauri::{AppHandle, Emitter};

use super::claude;
use super::service_turns::{self, ServiceEndpoint, SERVICE_USER};

/// How long a one-shot request may take. The event stream deliberately has no such bound.
const ONESHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// An answer larger than this is not one of these endpoints' answers.
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
/// The first wait before reconnecting a dropped event stream; doubles up to `MAX_BACKOFF`.
const FIRST_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// A tool call waiting for a decision.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub id: String,
    pub action: String,
    pub resources: Vec<String>,
    pub message: Option<String>,
    /// The original Claude tool input, including the choices for AskUserQuestion.
    pub input: Option<Value>,
}

/// What a subscription reports to the pane.
pub(crate) enum WatchSignal<'a> {
    /// The stream is open (again): anything that happened while it was down has to be re-read.
    Connected,
    /// One event for this session, as the service sent it.
    Event(&'a str),
    /// The stream ended or failed; a reconnect is being scheduled.
    Disconnected,
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// Where the service is, or a sentence saying it is not running.
/// Percent-encode a value for a query string.
///
/// Only what a query cannot carry literally is escaped; this is not a general URL encoder, and it
/// is not used on paths (`path_segment` is what those go through).
fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let keep =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if keep {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn endpoint() -> Result<ServiceEndpoint, String> {
    let state = dirs::home_dir()
        .map(|home| home.join(service_turns::SERVICE_FILE))
        .ok_or("cannot locate the home directory, so the opencode service is unknown")?;
    endpoint_at(&state)
}

fn endpoint_at(state_file: &std::path::Path) -> Result<ServiceEndpoint, String> {
    service_turns::read_endpoint(state_file).ok_or_else(|| {
        "opencode's service is not running; open the session in opencode first".to_string()
    })
}

fn client(timeout: Option<Duration>) -> Result<reqwest::Client, String> {
    // Before the client is built: reqwest here has no bundled TLS provider, so a client built
    // without one fails and every request would read as a failure of the service.
    crate::modules::tls::ensure_crypto_provider();
    let mut builder = reqwest::Client::builder()
        // Loopback only. A proxy would carry the password elsewhere, and a redirect would carry
        // the authorization header to another origin.
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none());
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .build()
        .map_err(|error| format!("cannot build the service client: {error}"))
}

/// One path segment, percent-encoded: ids are `[A-Za-z0-9_-]` today, but a path is not the place
/// to find out what an id contains tomorrow.
fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// Turn a non-success answer into the sentence the service wrote, so the pane can show it.
async fn expect_success(response: reqwest::Response) -> Result<reqwest::Response, String> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = String::from_utf8_lossy(&read_bounded_body(response).await?).into_owned();
    let message = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            ["message", "error", "detail"].iter().find_map(|key| {
                value
                    .get(key)
                    .and_then(|item| item.as_str())
                    .map(str::to_string)
            })
        })
        .unwrap_or_else(|| body.trim().chars().take(200).collect());
    if message.is_empty() {
        Err(format!("the opencode service answered {status}"))
    } else {
        Err(format!("the opencode service answered {status}: {message}"))
    }
}

async fn read_json(response: reqwest::Response) -> Result<serde_json::Value, String> {
    let response = expect_success(response).await?;
    let body = read_bounded_body(response).await?;
    serde_json::from_slice(&body)
        .map_err(|error| format!("cannot read the service's answer: {error}"))
}

async fn read_bounded_body(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES)
    {
        return Err("the opencode service answered more than this endpoint should".to_string());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("cannot read the service's answer: {error}"))?
    {
        if chunk.len() > MAX_RESPONSE_BYTES as usize - body.len() {
            return Err("the opencode service answered more than this endpoint should".to_string());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// One-shot requests
// ---------------------------------------------------------------------------

/// Send one message into a session.
///
/// `steer` delivers before the agent's next model call, so a message typed while it works is not
/// held until the whole turn ends.
///
/// Attachments travel as `file:` URLs rather than as bytes: the service runs on this machine and
/// opens them itself, so a 10 MB PDF costs nothing to send and the agent reads it the way it reads
/// any other file in the project. The service's own limit is 20 MB per file.
pub async fn send_prompt(
    service: &ServiceEndpoint,
    session_id: &str,
    text: &str,
    attachments: &[super::attachment::Attachment],
) -> Result<(), String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let mut body = serde_json::json!({ "text": text, "delivery": "steer" });
    if !attachments.is_empty() {
        let files: Vec<serde_json::Value> = attachments
            .iter()
            .map(|attachment| {
                serde_json::json!({
                    "uri": super::attachment::file_url(std::path::Path::new(&attachment.path)),
                    "name": attachment.name,
                })
            })
            .collect();
        body["files"] = serde_json::Value::Array(files);
    }
    let response = client
        .post(format!(
            "{}/api/session/{}/prompt",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

/// Stop the session's agent. `false` means nothing was running.
pub async fn interrupt(service: &ServiceEndpoint, session_id: &str) -> Result<bool, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let response = client
        .post(format!(
            "{}/api/session/{}/interrupt",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    let value = read_json(response).await?;
    // The answer is documented as `{ interrupted }`; the API's other routes wrap theirs in `data`,
    // so both shapes are accepted rather than guessing one and reading the other as "not running".
    let body = value.get("data").unwrap_or(&value);
    Ok(body
        .get("interrupted")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}

/// The service's own address, for a caller outside this module.
pub(crate) fn endpoint_for_recall() -> Result<ServiceEndpoint, String> {
    endpoint()
}

/// Take one turn back, through the service that owns the session.
///
/// The service keeps the conversation in memory as well as in its store, so deleting rows behind
/// its back leaves it holding a turn the store no longer has - and the next thing it writes puts
/// the turn back. `revert/stage` names the boundary, `revert/commit` applies it, and both are the
/// service's own idea of what a rollback is.
pub async fn revert_turn(
    service: &ServiceEndpoint,
    session_id: &str,
    message_id: &str,
) -> Result<(), String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let staged = client
        .post(format!(
            "{}/api/session/{}/revert/stage",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        // `files: false` keeps the reader's files: taking a message back is not undoing the work
        // it did, and a rollback that also reverted edits would be a much bigger promise.
        .body(serde_json::json!({ "messageID": message_id, "files": false }).to_string())
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(staged).await?;
    let committed = client
        .post(format!(
            "{}/api/session/{}/revert/commit",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(committed).await.map(|_| ())
}

/// The permission requests this session is waiting on.
pub async fn permissions(
    service: &ServiceEndpoint,
    session_id: &str,
) -> Result<Vec<PermissionRequest>, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let response = client
        .get(format!(
            "{}/api/session/{}/permission",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    let value = read_json(response).await?;
    let items = value
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items.iter().map(permission_from_json).collect())
}

fn permission_from_json(item: &serde_json::Value) -> PermissionRequest {
    PermissionRequest {
        id: item
            .get("id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        action: item
            .get("action")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        resources: item
            .get("resources")
            .and_then(serde_json::Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        message: item
            .get("message")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        input: None,
    }
}

/// Answer a permission request: `once`, `always` or `reject`.
pub async fn reply_permission(
    service: &ServiceEndpoint,
    session_id: &str,
    request_id: &str,
    decision: &str,
) -> Result<(), String> {
    if !matches!(decision, "once" | "always" | "reject") {
        return Err(format!("unknown permission decision: {decision}"));
    }
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let response = client
        .post(format!(
            "{}/api/session/{}/permission/{}/reply",
            service.url,
            path_segment(session_id),
            path_segment(request_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "decision": decision }).to_string())
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

// ---------------------------------------------------------------------------
// The event stream
// ---------------------------------------------------------------------------

/// Split whatever has arrived into complete SSE payloads, keeping the incomplete tail in `buffer`.
///
/// A payload is the block between two blank lines, with its `data:` lines joined; the tail stays in
/// the buffer because a chunk boundary lands wherever the network put it.
pub(crate) fn take_sse_events(buffer: &mut Vec<u8>) -> Vec<String> {
    let mut events = Vec::new();
    while let Some((end, separator)) = find_separator(buffer) {
        let block: Vec<u8> = buffer.drain(..end + separator).collect();
        let text = String::from_utf8_lossy(&block[..end]);
        let data: Vec<&str> = text
            .lines()
            .filter_map(|line| {
                line.strip_prefix("data:")
                    .map(|rest| rest.strip_prefix(' ').unwrap_or(rest))
            })
            .collect();
        if !data.is_empty() {
            events.push(data.join("\n"));
        }
    }
    events
}

/// Where the next blank line is, and how long it is (`\n\n` or `\r\n\r\n`).
fn find_separator(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer.windows(4).position(|window| window == b"\r\n\r\n");
    match (lf, crlf) {
        (Some(lf), Some(crlf)) => Some(if lf <= crlf { (lf, 2) } else { (crlf, 4) }),
        (Some(lf), None) => Some((lf, 2)),
        (None, Some(crlf)) => Some((crlf, 4)),
        (None, None) => None,
    }
}

/// The session an event belongs to, or `None` when it is not a session event.
pub(crate) fn event_session(payload: &str) -> Option<String> {
    let value: Value = serde_json::from_str(payload).ok()?;
    let data = &value["data"];
    data["sessionID"]
        .as_str()
        .or_else(|| data["form"]["sessionID"].as_str())
        .map(str::to_string)
}

/// One connection's worth of events, reported through `sink` until the service closes the stream.
pub(crate) async fn stream_once(
    service: &ServiceEndpoint,
    session_id: &str,
    sink: &mut (dyn FnMut(WatchSignal<'_>) + Send),
) -> Result<(), String> {
    // No total timeout: this stream is meant to stay open for as long as the service does.
    let client = client(None)?;
    let response = client
        .get(format!("{}/api/event", service.url))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    let mut response = expect_success(response).await?;
    sink(WatchSignal::Connected);
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let chunk = response
            .chunk()
            .await
            .map_err(|error| format!("the service's event stream broke: {error}"))?;
        let Some(chunk) = chunk else { break };
        buffer.extend_from_slice(&chunk);
        for payload in take_sse_events(&mut buffer) {
            if event_session(&payload).as_deref() == Some(session_id) {
                sink(WatchSignal::Event(&payload));
            }
        }
    }
    Ok(())
}

struct Watcher {
    handle: tauri::async_runtime::JoinHandle<()>,
    subscribers: usize,
}

fn watchers() -> &'static Mutex<HashMap<String, Watcher>> {
    static WATCHERS: OnceLock<Mutex<HashMap<String, Watcher>>> = OnceLock::new();
    WATCHERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return whether the underlying stream should be stopped after one panel leaves.
fn release_watcher(subscribers: &mut usize) -> bool {
    if *subscribers <= 1 {
        *subscribers = 0;
        true
    } else {
        *subscribers -= 1;
        false
    }
}

/// Start (or keep) one subscription for a session.
fn start_watch(app: AppHandle, session_id: String) {
    let mut registry = watchers().lock().expect("watcher registry");
    if let Some(watcher) = registry.get_mut(&session_id) {
        watcher.subscribers = watcher.subscribers.saturating_add(1);
        return;
    }
    let watched = session_id.clone();
    let handle = tauri::async_runtime::spawn(async move {
        let mut backoff = FIRST_BACKOFF;
        loop {
            let mut emit = |signal: WatchSignal<'_>| match signal {
                WatchSignal::Event(payload) => {
                    let _ = app.emit("chat://event", payload);
                }
                WatchSignal::Connected => {
                    let _ = app.emit("chat://watch", watch_state(&watched, "connected"));
                }
                WatchSignal::Disconnected => {
                    let _ = app.emit("chat://watch", watch_state(&watched, "disconnected"));
                }
            };
            let outcome = match endpoint() {
                Ok(service) => stream_once(&service, &watched, &mut emit).await,
                Err(error) => Err(error),
            };
            // The pane learns that a connection failed from the signal, not from a sentence: it
            // re-reads the newest page either way, which is what a missed event needs.
            let _ = outcome;
            if outcome.is_ok() {
                // The service closed the stream on its own: reconnect at the first delay again.
                backoff = FIRST_BACKOFF;
            }
            emit(WatchSignal::Disconnected);
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    });
    registry.insert(
        session_id,
        Watcher {
            handle,
            subscribers: 1,
        },
    );
}

fn watch_state(session_id: &str, state: &str) -> serde_json::Value {
    serde_json::json!({ "sessionId": session_id, "state": state })
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn chat_send(
    session_id: String,
    text: String,
    attachments: Option<Vec<super::attachment::Attachment>>,
) -> Result<(), String> {
    let service = endpoint()?;
    send_prompt(
        &service,
        &session_id,
        &text,
        &attachments.unwrap_or_default(),
    )
    .await
}

/// One session's model and the variants the service offers for it.
///
/// opencode keeps the choice on the session itself (`model: {id, providerID, variant}`) and the
/// variants come from the model catalogue for the session's own directory, so both are read from
/// the service rather than guessed from a config file.
pub async fn session_model(
    service: &ServiceEndpoint,
    session_id: &str,
    directory: Option<&str>,
) -> Result<serde_json::Value, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let session = read_json(
        client
            .get(format!(
                "{}/api/session/{}",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let model = session
        .get("data")
        .and_then(|data| data.get("model"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    // The session knows which project it belongs to, and the model catalogue is per directory.
    // Taken from the session rather than from the caller: a chat tab opened for an opencode
    // session does not always carry a directory, and an empty catalogue would offer no models.
    let directory = directory.map(str::to_string).or_else(|| {
        session
            .get("data")
            .and_then(|data| data.get("location"))
            .and_then(|location| location.get("directory"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    });
    let directory = directory.as_deref();

    // The variants are per model, and the catalogue is per directory: a model offered in one
    // project need not exist in another.
    // Built by hand rather than through `query`: this build of reqwest has that feature off, and
    // one parameter is not worth turning it on for.
    let url = match directory {
        Some(directory) => format!(
            "{}/api/model?directory={}",
            service.url,
            urlencode(directory)
        ),
        None => format!("{}/api/model", service.url),
    };
    let catalogue = read_json(
        client
            .get(url)
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;

    let wanted = (
        model.get("id").and_then(|id| id.as_str()),
        model.get("providerID").and_then(|id| id.as_str()),
    );
    let mut variants: Vec<String> = Vec::new();
    if let (Some(id), Some(provider)) = wanted {
        let items = catalogue
            .get("data")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        for item in items {
            let same = item.get("id").and_then(|value| value.as_str()) == Some(id)
                && item.get("providerID").and_then(|value| value.as_str()) == Some(provider);
            if !same {
                continue;
            }
            if let Some(list) = item.get("variants").and_then(serde_json::Value::as_array) {
                for variant in list {
                    if let Some(name) = variant.get("id").and_then(|value| value.as_str()) {
                        variants.push(name.to_string());
                    }
                }
            }
            break;
        }
    }

    Ok(serde_json::json!({
        "model": model.get("id").and_then(|value| value.as_str()),
        "providerID": model.get("providerID").and_then(|value| value.as_str()),
        "variant": model.get("variant").and_then(|value| value.as_str()),
        "variants": variants,
    }))
}

/// Every model the service offers for one directory, with the variants each one accepts.
///
/// The catalogue is per directory: a model configured in one project need not exist in another, so
/// the pane asks about the session's own.
pub async fn models_for(
    service: &ServiceEndpoint,
    directory: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let url = match directory {
        Some(directory) => format!(
            "{}/api/model?directory={}",
            service.url,
            urlencode(directory)
        ),
        None => format!("{}/api/model", service.url),
    };
    let catalogue = read_json(
        client
            .get(url)
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let items = catalogue
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(items
        .into_iter()
        .filter_map(|item| {
            let id = item.get("id").and_then(serde_json::Value::as_str)?;
            let provider = item.get("providerID").and_then(serde_json::Value::as_str)?;
            let variants: Vec<String> = item
                .get("variants")
                .and_then(serde_json::Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|variant| {
                            variant
                                .get("id")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(serde_json::json!({
                "id": id,
                "providerID": provider,
                "name": item
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(id),
                "variants": variants,
            }))
        })
        .collect())
}

#[tauri::command]
pub async fn chat_models(directory: Option<String>) -> Result<Vec<serde_json::Value>, String> {
    let service = endpoint()?;
    models_for(&service, directory.as_deref()).await
}

#[tauri::command]
pub async fn chat_model(
    session_id: String,
    directory: Option<String>,
) -> Result<serde_json::Value, String> {
    let service = endpoint()?;
    session_model(&service, &session_id, directory.as_deref()).await
}

/// How much of the model's context this session is using, and how much there is.
///
/// The session's own `tokens` are cumulative over its whole life (hundreds of millions on a long
/// one), so the current figure is the newest assistant message's `input` plus its cached read -
/// that is what the next call has to carry. The window comes from the model catalogue, which is
/// where this build's opencode keeps `limit.context`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub used: u64,
    pub window: Option<u64>,
    /// The model the figure belongs to, so a pane can say which window it is against.
    pub model: Option<String>,
}

/// One entry per turn of an opencode session, oldest first.
///
/// The figures are the ones opencode's own CLI prints, computed the way its `SessionTurn` module
/// computes them: a turn is every assistant message since the prompt that started it, the speed is
/// the turn's `output + reasoning` tokens over the sum of those messages' own streaming windows
/// (`firstToken` to `streamed`, which leaves the wait for the first token out of the division), and
/// the clock is the prompt's `created` to the last message's `completed`.
pub async fn turns(
    service: &ServiceEndpoint,
    session_id: &str,
) -> Result<Vec<super::conversation::TurnStat>, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let messages = read_json(
        client
            .get(format!(
                "{}/api/session/{}/message?limit=200",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let mut items = messages
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    items.sort_by_key(|message| {
        message
            .get("time")
            .and_then(|time| time.get("created"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
    });
    let mut turns: Vec<super::conversation::TurnStat> = Vec::new();
    // A turn is one prompt and every assistant message it took to answer it. Reading only the last
    // message measured one model call of a turn that may have made five, and left the reasoning
    // tokens out of the numerator; the CLI sums both, so a turn with tool calls read as a third of
    // what its own footer said.
    #[derive(Default)]
    struct TurnAcc {
        user_ms: Option<i64>,
        last_created: i64,
        last_completed: i64,
        tokens: u64,
        /// The summed streaming windows, and whether every message had one: the CLI shows no rate
        /// at all for a turn whose steps are not all measured, rather than a figure over the wrong
        /// denominator.
        stream: i64,
        streamed_all: bool,
        model: Option<String>,
    }
    impl TurnAcc {
        fn flush(&mut self, turns: &mut Vec<super::conversation::TurnStat>) {
            let Some(started) = self.user_ms.take() else {
                return;
            };
            if self.last_created == 0 {
                return;
            }
            let end = if self.last_completed > 0 {
                self.last_completed
            } else {
                self.last_created
            };
            turns.push(super::conversation::TurnStat {
                at_ms: self.last_created,
                ms: (end - started).max(0),
                active_ms: self
                    .streamed_all
                    .then_some(self.stream)
                    .filter(|ms| *ms > 0),
                tokens: std::mem::take(&mut self.tokens),
                model: self.model.take(),
                turn_id: None,
            });
            self.last_created = 0;
            self.last_completed = 0;
            self.stream = 0;
            self.streamed_all = false;
        }
    }
    let mut acc = TurnAcc::default();
    for message in &items {
        let time = message.get("time");
        let created = time
            .and_then(|time| time.get("created"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if created == 0 {
            continue;
        }
        // Only a message the reader typed starts a turn. A `synthetic` one - how opencode
        // delivers a subagent's or a shell's result - arrives *inside* the turn that is still
        // being answered, and the pane has no visible turn for it: starting one there produced a
        // second stat for a turn with no row to sit under, and every line below it then paired
        // with the wrong answer.
        if message.get("type").and_then(serde_json::Value::as_str) == Some("user") {
            acc.flush(&mut turns);
            acc.user_ms = Some(created);
            // A turn starts out fully measured; the first message without a window says otherwise.
            acc.streamed_all = true;
            continue;
        }
        if acc.user_ms.is_none() {
            continue;
        }
        // `idle`, `compaction` and the other bookkeeping rows are not the answer: letting one of
        // them update the turn would blank the tokens and push its own time into the line.
        if message.get("type").and_then(serde_json::Value::as_str) != Some("assistant") {
            continue;
        }
        acc.last_created = created;
        acc.last_completed = time
            .and_then(|time| time.get("completed"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(created);
        let tokens = message.get("tokens");
        for key in ["output", "reasoning"] {
            acc.tokens += tokens
                .and_then(|tokens| tokens.get(key))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
        }
        if let Some(model_id) = message
            .get("model")
            .and_then(|model| model.get("id"))
            .and_then(serde_json::Value::as_str)
        {
            acc.model = Some(model_id.to_string());
        }
        let first = time
            .and_then(|time| time.get("firstToken"))
            .and_then(serde_json::Value::as_i64);
        let streamed = time
            .and_then(|time| time.get("streamed"))
            .and_then(serde_json::Value::as_i64);
        match streamed {
            // Steps recorded before `firstToken` existed count from the request instead, which is
            // what the CLI measured for them before the field existed.
            Some(streamed) => acc.stream += (streamed - first.unwrap_or(created)).max(0),
            None => acc.streamed_all = false,
        }
    }
    acc.flush(&mut turns);
    Ok(turns)
}

/// The output tokens the assistant wrote after `since_ms`, which is one turn's worth, and the
/// model behind them.
///
/// The store is the only place that counts them: a transcript block carries text, not usage, and
/// guessing from characters would be a number that looks measured and is not.
pub async fn turn_output_tokens(
    service: &ServiceEndpoint,
    session_id: &str,
    since_ms: i64,
) -> Result<super::conversation::TurnUsage, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let messages = read_json(
        client
            .get(format!(
                "{}/api/session/{}/message?limit=50",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let items = messages
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut usage = super::conversation::TurnUsage {
        output: 0,
        model: None,
    };
    for message in &items {
        let created = message
            .get("time")
            .and_then(|time| time.get("created"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if created < since_ms {
            continue;
        }
        usage.output += message
            .get("tokens")
            .and_then(|tokens| tokens.get("output"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if let Some(model) = message
            .get("model")
            .and_then(|model| model.get("id"))
            .and_then(serde_json::Value::as_str)
        {
            usage.model = Some(model.to_string());
        }
    }
    Ok(usage)
}

pub async fn context_usage(
    service: &ServiceEndpoint,
    session_id: &str,
) -> Result<ContextUsage, String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let messages = read_json(
        client
            .get(format!(
                "{}/api/session/{}/message?limit=5",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;

    let items = messages
        .get("data")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    // The newest assistant message that carries a figure: the last one may still be streaming.
    let latest = items.iter().rev().find_map(|message| {
        let tokens = message.get("tokens")?;
        if tokens.is_null() {
            return None;
        }
        let input = tokens.get("input").and_then(serde_json::Value::as_u64)?;
        let cached = tokens
            .get("cache")
            .and_then(|cache| cache.get("read"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let model = message
            .get("model")
            .and_then(|model| model.get("id"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let provider = message
            .get("model")
            .and_then(|model| model.get("providerID"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        Some((input + cached, model, provider))
    });
    let Some((used, model, provider)) = latest else {
        return Ok(ContextUsage {
            used: 0,
            window: None,
            model: None,
        });
    };

    // The window is per model, and the catalogue is per directory; the session's own is used.
    let session = read_json(
        client
            .get(format!(
                "{}/api/session/{}",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let directory = session
        .get("data")
        .and_then(|data| data.get("location"))
        .and_then(|location| location.get("directory"))
        .and_then(serde_json::Value::as_str);
    let mut window = None;
    if let (Some(directory), Some(model), Some(provider)) =
        (directory, model.as_deref(), provider.as_deref())
    {
        let url = format!(
            "{}/api/model?directory={}",
            service.url,
            urlencode(directory)
        );
        if let Ok(catalogue) = read_json(
            client
                .get(url)
                .basic_auth(SERVICE_USER, Some(&service.password))
                .send()
                .await
                .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
        )
        .await
        {
            window = catalogue
                .get("data")
                .and_then(serde_json::Value::as_array)
                .and_then(|items| {
                    items.iter().find_map(|item| {
                        let same = item.get("id").and_then(serde_json::Value::as_str)
                            == Some(model)
                            && item.get("providerID").and_then(serde_json::Value::as_str)
                                == Some(provider);
                        if !same {
                            return None;
                        }
                        item.get("limit")
                            .and_then(|limit| limit.get("context"))
                            .and_then(serde_json::Value::as_u64)
                    })
                });
        }
    }

    Ok(ContextUsage {
        used,
        window,
        model,
    })
}

/// How much of the model's context a session is using, whichever store its tool keeps.
///
/// opencode answers from its service. claude keeps no such service: the figure is the newest
/// assistant line of its own transcript, and the window is not written there at all - so claude
/// reports the used figure and no percentage rather than inventing a window.
#[tauri::command]
pub async fn chat_context(
    session_id: String,
    tool: Option<String>,
) -> Result<ContextUsage, String> {
    if tool.as_deref() == Some("claude") {
        return crate::modules::fs::blocking(move || claude_context(&session_id)).await;
    }
    if tool.as_deref() == Some("dsh") {
        let root = super::dsh::default_root()
            .ok_or("cannot locate the home directory, so the dsh store is unknown")?;
        return crate::modules::fs::blocking(move || super::dsh_history::context(&root, &session_id))
            .await;
    }
    if tool.as_deref() == Some("zcode") {
        let store = super::zcode::default_db_path()
            .ok_or("cannot locate the home directory, so the zcode store is unknown")?;
        return crate::modules::fs::blocking(move || super::zcode_history::context(&store, &session_id))
            .await;
    }
    let service = endpoint()?;
    context_usage(&service, &session_id).await
}

fn claude_context(session_id: &str) -> Result<ContextUsage, String> {
    let root = claude::default_root().ok_or("找不到 Claude Code 会话目录的位置")?;
    let found = claude::context_usage_at(&root, session_id)?;
    // The window is not in the transcript; it is in the settings that pin one, when they do.
    let window = super::claude_chat::claude_defaults().context_window;
    Ok(match found {
        Some((used, model)) => ContextUsage {
            used,
            window,
            model,
        },
        None => ContextUsage {
            used: 0,
            window,
            model: None,
        },
    })
}

/// The directory an opencode session lives in, from the service.
///
/// The pane needs it for the model catalogue, and a chat tab does not always carry one.
#[tauri::command]
pub async fn chat_directory(session_id: String) -> Result<Option<String>, String> {
    let service = endpoint()?;
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let session = read_json(
        client
            .get(format!(
                "{}/api/session/{}",
                service.url,
                path_segment(&session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    Ok(session
        .get("data")
        .and_then(|data| data.get("location"))
        .and_then(|location| location.get("directory"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string))
}

/// Change the session's model from its next call on.
pub async fn set_session_model(
    service: &ServiceEndpoint,
    session_id: &str,
    provider: &str,
    model: &str,
    variant: Option<&str>,
) -> Result<(), String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let mut body = serde_json::json!({
        "model": { "id": model, "providerID": provider },
    });
    if let Some(variant) = variant {
        body["model"]["variant"] = serde_json::Value::String(variant.to_string());
    }
    let response = client
        .post(format!(
            "{}/api/session/{}/model",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

#[tauri::command]
pub async fn chat_set_model(
    session_id: String,
    provider: String,
    model: String,
    variant: Option<String>,
) -> Result<(), String> {
    let service = endpoint()?;
    set_session_model(&service, &session_id, &provider, &model, variant.as_deref()).await
}

/// The agents a session can run as, and the one it runs as now.
///
/// Only the primary, visible ones: the service also keeps `compaction`, `title` and `summary`
/// agents for its own use, and offering them as choices would be offering to break the session.
pub async fn agents(
    service: &ServiceEndpoint,
    session_id: &str,
) -> Result<(Vec<Value>, Option<String>), String> {
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let session = read_json(
        client
            .get(format!(
                "{}/api/session/{}",
                service.url,
                path_segment(session_id)
            ))
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let current = session
        .pointer("/data/agent")
        .and_then(Value::as_str)
        .map(str::to_string);
    let directory = session
        .pointer("/data/location/directory")
        .and_then(Value::as_str);
    let url = match directory {
        Some(directory) => format!(
            "{}/api/agent?location[directory]={}",
            service.url,
            urlencode(directory)
        ),
        None => format!("{}/api/agent", service.url),
    };
    let catalogue = read_json(
        client
            .get(url)
            .basic_auth(SERVICE_USER, Some(&service.password))
            .send()
            .await
            .map_err(|error| format!("cannot reach the opencode service: {error}"))?,
    )
    .await?;
    let agents = catalogue
        .get("data")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|agent| {
                    agent["mode"].as_str() == Some("primary")
                        && agent["hidden"].as_bool() != Some(true)
                })
                .map(|agent| {
                    serde_json::json!({
                        "id": agent["id"],
                        "name": agent["name"],
                        "description": agent["description"],
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok((agents, current))
}

/// Run the session as another agent from its next model call on.
pub async fn set_agent(
    service: &ServiceEndpoint,
    session_id: &str,
    agent: &str,
) -> Result<(), String> {
    if agent.trim().is_empty() {
        return Err("an agent name is required".to_string());
    }
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let response = client
        .post(format!(
            "{}/api/session/{}/agent",
            service.url,
            path_segment(session_id)
        ))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(serde_json::json!({ "agent": agent }).to_string())
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

/// Stop one of a session's background jobs: a shell it left running, or a subagent.
///
/// The job is the service's own unit, so it is the service that stops it; the pane only names the
/// id it read from the panel. A job that already ended is not an error - the next panel read says
/// so, which is the same outcome the reader wanted.
pub async fn cancel_job(service: &ServiceEndpoint, job_id: &str) -> Result<(), String> {
    if job_id.trim().is_empty() {
        return Err("a job id is required".to_string());
    }
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let response = client
        .post(format!(
            "{}/api/experimental/job/{}/cancel",
            service.url,
            path_segment(job_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

#[tauri::command]
pub async fn chat_cancel_job(job_id: String) -> Result<(), String> {
    cancel_job(&endpoint()?, &job_id).await
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChoices {
    pub agents: Vec<Value>,
    pub agent: Option<String>,
}

#[tauri::command]
pub async fn chat_agents(session_id: String) -> Result<AgentChoices, String> {
    let (agents, agent) = agents(&endpoint()?, &session_id).await?;
    Ok(AgentChoices { agents, agent })
}

#[tauri::command]
pub async fn chat_set_agent(session_id: String, agent: String) -> Result<(), String> {
    set_agent(&endpoint()?, &session_id, &agent).await
}

#[tauri::command]
pub async fn chat_interrupt(session_id: String) -> Result<bool, String> {
    let service = endpoint()?;
    interrupt(&service, &session_id).await
}

async fn list_forms(service: &ServiceEndpoint, session_id: &str) -> Result<Vec<Value>, String> {
    let response = client(Some(ONESHOT_TIMEOUT))?
        .get(format!(
            "{}/api/session/{}/form",
            service.url,
            path_segment(session_id)
        ))
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    let mut value = read_json(response).await?;
    let Value::Array(mut forms) = value["data"].take() else {
        return Err("invalid form list from the opencode service".into());
    };
    forms.retain(|form| {
        form["sessionID"].as_str() == Some(session_id)
            && form["id"].is_string()
            && form["title"].is_string()
            && form["fields"].is_array()
    });
    Ok(forms)
}

async fn reply_form(
    service: &ServiceEndpoint,
    session_id: &str,
    form_id: &str,
    answer: Option<&Map<String, Value>>,
) -> Result<(), String> {
    if !form_id.starts_with("frm_") || matches!(session_id, "" | "." | "..") {
        return Err("invalid opencode session or form ID".into());
    }
    let path = format!(
        "{}/api/session/{}/form/{}",
        service.url,
        path_segment(session_id),
        path_segment(form_id)
    );
    let client = client(Some(ONESHOT_TIMEOUT))?;
    let request = match answer {
        Some(answer) => client
            .post(format!("{path}/reply"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(serde_json::json!({ "answer": answer }).to_string()),
        None => client.delete(path),
    };
    let response = request
        .basic_auth(SERVICE_USER, Some(&service.password))
        .send()
        .await
        .map_err(|error| format!("cannot reach the opencode service: {error}"))?;
    expect_success(response).await.map(|_| ())
}

#[tauri::command]
pub async fn chat_forms(session_id: String) -> Result<Vec<Value>, String> {
    list_forms(&endpoint()?, &session_id).await
}

#[tauri::command]
pub async fn chat_form_reply(
    session_id: String,
    form_id: String,
    answer: Option<Map<String, Value>>,
) -> Result<(), String> {
    // Dispatcher tests route only their unique synthetic session to a loopback fixture,
    // never the user's service discovery file or running service.
    #[cfg(test)]
    {
        let service = reply_test_endpoints().lock().unwrap().get(&session_id).cloned();
        if let Some(service) = service {
            return reply_form(&service, &session_id, &form_id, answer.as_ref()).await;
        }
    }
    reply_form(&endpoint()?, &session_id, &form_id, answer.as_ref()).await
}

#[cfg(test)]
fn reply_test_endpoints() -> &'static Mutex<HashMap<String, ServiceEndpoint>> {
    static ENDPOINTS: OnceLock<Mutex<HashMap<String, ServiceEndpoint>>> = OnceLock::new();
    ENDPOINTS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[tauri::command]
pub async fn chat_permissions(session_id: String) -> Result<Vec<PermissionRequest>, String> {
    let service = endpoint()?;
    permissions(&service, &session_id).await
}

#[tauri::command]
pub async fn chat_permission_reply(
    session_id: String,
    request_id: String,
    decision: String,
) -> Result<(), String> {
    let service = endpoint()?;
    reply_permission(&service, &session_id, &request_id, &decision).await
}

#[tauri::command]
pub async fn chat_watch(app: AppHandle, session_id: String) -> Result<(), String> {
    start_watch(app, session_id);
    Ok(())
}

#[tauri::command]
pub async fn chat_unwatch(session_id: String) -> Result<(), String> {
    let mut registry = watchers().lock().expect("watcher registry");
    let should_abort = registry
        .get_mut(&session_id)
        .is_some_and(|watcher| release_watcher(&mut watcher.subscribers));
    if should_abort {
        if let Some(watcher) = registry.remove(&session_id) {
            watcher.handle.abort();
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    pub(crate) struct NativeFixture {
        id: String,
        skip: bool,
        retry: bool,
        fixture: Fixture,
    }

    impl NativeFixture {
        pub fn new(skip: bool) -> Self {
            let fixture = native_form_service(false);
            let id = format!(
                "isolated-native-{}-{}",
                if skip { "skip" } else { "submit" },
                fixture.url.rsplit(':').next().unwrap()
            );
            reply_test_endpoints()
                .lock()
                .unwrap()
                .insert(id.clone(), fixture.endpoint());
            Self {
                id,
                skip,
                retry: false,
                fixture,
            }
        }

        pub fn new_retry() -> Self {
            let fixture = native_form_service(true);
            let id = format!(
                "isolated-native-retry-{}",
                fixture.url.rsplit(':').next().unwrap()
            );
            reply_test_endpoints()
                .lock()
                .unwrap()
                .insert(id.clone(), fixture.endpoint());
            Self {
                id,
                skip: true,
                retry: true,
                fixture,
            }
        }

        pub fn command(&self) -> &'static str {
            "chat_form_reply"
        }

        pub fn body(&self) -> Value {
            if self.skip {
                serde_json::json!({
                    "sessionId": self.id,
                    "formId": "frm_skip",
                    "answer": Value::Null,
                })
            } else {
                serde_json::json!({
                    "sessionId": self.id,
                    "formId": "frm_submit",
                    "answer": { "choice": "Brief", "confirm": false },
                })
            }
        }

        pub fn verify(&self) {
            let all_requests = self.fixture.requests();
            let queries: Vec<_> = all_requests.iter().filter(|r| r.method == "GET").collect();
            assert_eq!(queries.len(), if self.retry { 3 } else { 2 });
            for query in queries {
                assert_eq!(query.path, format!("/api/session/{}/form", self.id));
            }
            let requests: Vec<_> = all_requests.iter().filter(|r| r.method != "GET").collect();
            let expected_len = if self.retry { 2 } else { 1 };
            assert_eq!(
                requests.len(),
                expected_len,
                "expected exactly {expected_len} OpenCode HTTP request(s)"
            );
            for request in &requests {
                assert_eq!(
                    request.authorization, "Basic b3BlbmNvZGU6cHc=",
                    "expected Basic auth header"
                );
                if self.skip {
                    assert_eq!(request.method, "DELETE");
                    assert_eq!(
                        request.path,
                        format!("/api/session/{}/form/frm_skip", self.id)
                    );
                    assert!(request.body.is_empty(), "DELETE body must be empty");
                } else {
                    assert_eq!(request.method, "POST");
                    assert_eq!(
                        request.path,
                        format!("/api/session/{}/form/frm_submit/reply", self.id)
                    );
                    assert_eq!(
                        serde_json::from_str::<Value>(&request.body).expect("OpenCode JSON body"),
                        serde_json::json!({ "answer": { "choice": "Brief", "confirm": false } })
                    );
                }
            }
        }
    }

    impl Drop for NativeFixture {
        fn drop(&mut self) {
            reply_test_endpoints().lock().unwrap().remove(&self.id);
        }
    }

    pub(crate) async fn native_pending(session_id: String) -> Result<Vec<Value>, String> {
        let endpoint = reply_test_endpoints().lock().unwrap().get(&session_id)
            .cloned().ok_or("unknown isolated session")?;
        list_forms(&endpoint, &session_id).await
    }

    #[tokio::test]
    #[ignore = "requires captured ChatPane IPC fixture and an isolated output directory"]
    async fn question_ipc_probe_opencode() {
        let fixture_path =
            std::env::var_os("VERTA_QUESTION_IPC_FIXTURE").expect("IPC fixture path");
        let calls: Vec<Value> =
            serde_json::from_slice(&std::fs::read(fixture_path).expect("read IPC fixture"))
                .expect("IPC fixture array");
        assert_eq!(calls.len(), 6, "submit and skip for each agent");
        let calls: Vec<_> = calls
            .iter()
            .filter(|call| call["command"] == "chat_form_reply")
            .collect();
        assert_eq!(calls.len(), 2);
        let fixture = fixture_service(vec![(204, ""), (204, "")]);
        for (call, skip) in calls.into_iter().zip([false, true]) {
            let form_id = if skip { "frm_skip" } else { "frm_submit" };
            let answer = if skip {
                Value::Null
            } else {
                serde_json::json!({ "format": "Brief", "sections": ["API", "Notes"] })
            };
            assert_eq!(
                call["args"],
                serde_json::json!({
                    "sessionId": "isolated-opencode", "formId": form_id, "answer": answer,
                })
            );
            let args = &call["args"];
            reply_form(
                &fixture.endpoint(),
                args["sessionId"].as_str().unwrap(),
                args["formId"].as_str().unwrap(),
                args["answer"].as_object(),
            )
            .await
            .expect("send captured OpenCode answer to loopback fixture");
        }
        let output: Vec<_> = fixture.requests().into_iter().map(|request| serde_json::json!({
            "method": request.method, "path": request.path,
            "body": if request.body.is_empty() { Value::Null } else { serde_json::from_str::<Value>(&request.body).expect("OpenCode JSON body") },
        })).collect();
        assert_eq!(output.len(), 2);
        let directory = std::path::PathBuf::from(
            std::env::var_os("VERTA_QUESTION_RPC_OUTPUT").expect("RPC output directory"),
        );
        std::fs::create_dir_all(&directory).expect("create probe output directory");
        std::fs::write(
            directory.join("opencode.json"),
            serde_json::to_vec_pretty(&output).unwrap(),
        )
        .expect("write OpenCode probe output");
    }

    /// The complete OpenCode reply command path uses the registered dispatcher and a loopback service.
    #[test]
    fn opencode_reply_dispatcher_routes_submit_skip_and_failure() {
        let fixture = fixture_service(vec![(204, ""), (404, "withdrawn"), (204, "")]);
        let id = format!("isolated-dispatch-{}", fixture.url.rsplit(':').next().unwrap());
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) { reply_test_endpoints().lock().unwrap().remove(&self.0); }
        }
        reply_test_endpoints().lock().unwrap().insert(id.clone(), fixture.endpoint());
        let _cleanup = Cleanup(id.clone());
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![chat_form_reply])
            .build(tauri::test::mock_context(tauri::test::noop_assets())).unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap();
        let invoke = |body| tauri::webview::InvokeRequest {
            cmd: "chat_form_reply".into(), callback: tauri::ipc::CallbackFn(0), error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(), body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(), invoke_key: tauri::test::INVOKE_KEY.into(),
        };
        let malformed = tauri::test::get_ipc_response(&webview, invoke(serde_json::json!({"sessionId":id,"formId":"frm_bad","answer":[]})));
        assert!(malformed.is_err());
        assert!(fixture.requests().is_empty());
        let answer = serde_json::json!({"choice":"Brief", "confirm":false});
        tauri::test::assert_ipc_response(&webview, invoke(serde_json::json!({"sessionId":id,"formId":"frm_submit","answer":answer})), Ok::<_, Value>(Value::Null));
        let skip = serde_json::json!({"sessionId":id,"formId":"frm_skip","answer":null});
        assert!(tauri::test::get_ipc_response(&webview, invoke(skip.clone())).is_err());
        tauri::test::assert_ipc_response(&webview, invoke(skip), Ok::<_, Value>(Value::Null));
        let requests = fixture.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, format!("/api/session/{id}/form/frm_submit/reply"));
        assert_eq!(serde_json::from_str::<Value>(&requests[0].body).unwrap(), serde_json::json!({"answer":answer}));
        for request in &requests[1..] {
            assert_eq!(request.method, "DELETE");
            assert_eq!(request.path, format!("/api/session/{id}/form/frm_skip"));
        }
    }

    #[derive(Debug, Clone)]
    struct Recorded {
        method: String,
        path: String,
        authorization: String,
        body: String,
    }

    struct Fixture {
        url: String,
        seen: Arc<Mutex<Vec<Recorded>>>,
        server: Option<std::thread::JoinHandle<()>>,
    }

    impl Fixture {
        fn endpoint(&self) -> ServiceEndpoint {
            ServiceEndpoint {
                url: self.url.clone(),
                password: "pw".to_string(),
            }
        }

        fn requests(&self) -> Vec<Recorded> {
            self.seen.lock().expect("seen").clone()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(server) = self.server.take() {
                let _ = server.join();
            }
        }
    }

    /// A loopback server answering `responses` in order, recording what it was asked.
    fn fixture_service(responses: Vec<(u16, &'static str)>) -> Fixture {
        fixture_service_inner(responses, false)
    }

    fn native_form_service(retry: bool) -> Fixture {
        fixture_service_inner(if retry { vec![(500, "temporary failure"), (204, "")] }
            else { vec![(204, "")] }, true)
    }

    fn fixture_service_inner(responses: Vec<(u16, &'static str)>, stateful: bool) -> Fixture {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback server");
        listener.set_nonblocking(true).expect("nonblocking accept");
        let address = listener.local_addr().expect("server address");
        let seen: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            let mut responses = responses.into_iter();
            let mut pending = true;
            loop {
                let deadline = Instant::now() + Duration::from_secs(120);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if (error.kind() == std::io::ErrorKind::WouldBlock
                                || error.raw_os_error() == Some(10035))
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("accept test request: {error}"),
                    }
                };
                stream.set_nonblocking(false).expect("blocking read");
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .expect("request timeout");
                let request = read_request(&mut stream);
                let text = String::from_utf8_lossy(&request).to_string();
                // Named apart from the response body this loop is about to send.
                let (head, request_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
                let mut lines = head.lines();
                let start = lines.next().unwrap_or_default();
                let mut parts = start.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let is_query = stateful && method == "GET";
                let (status, body) = if is_query {
                    let session_id = path.split('/').nth(3).unwrap();
                    let forms = if pending { vec![serde_json::json!({
                        "id": if session_id.contains("submit") { "frm_submit" } else { "frm_skip" },
                        "sessionID": session_id, "title": "Synthetic question", "fields": [],
                    })] } else { vec![] };
                    (200, serde_json::json!({"data": forms}).to_string())
                } else {
                    match responses.next() {
                        Some((status, body)) => (status, body.to_string()),
                        None => break,
                    }
                };
                if stateful && !is_query && status < 300 { pending = false; }
                let authorization = lines
                    .filter_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_string())
                    })
                    .next()
                    .unwrap_or_default();
                recorded.lock().expect("record").push(Recorded {
                    method,
                    path,
                    authorization,
                    body: request_body.to_string(),
                });
                use std::io::Write;
                let response = format!(
                    "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    if status < 300 { "OK" } else { "Error" },
                    body.len()
                );
                eprintln!("[fixture] sending: {:?}", response);
                let _ = stream.write_all(response.as_bytes());
                if stateful {
                    if is_query && !pending { break; }
                } else if responses.len() == 0 { break; }
            }
        });
        Fixture {
            url: format!("http://{address}"),
            seen,
            server: Some(server),
        }
    }

    fn read_request(stream: &mut std::net::TcpStream) -> Vec<u8> {
        use std::io::Read;
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while request.len() < 16 * 1024 {
            let count = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(_) => break,
            };
            request.extend_from_slice(&buffer[..count]);
            // A body is only complete once the header's length is satisfied; these requests are
            // small, so the first read that ends the headers is taken as the whole request.
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        request
    }

    #[tokio::test]
    async fn a_prompt_goes_to_the_sessions_prompt_route_with_basic_auth() {
        let fixture = fixture_service(vec![(204, "")]);
        send_prompt(&fixture.endpoint(), "ses_1", "hello", &[])
            .await
            .expect("send");
        let seen = fixture.requests();
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].path, "/api/session/ses_1/prompt");
        // `opencode:pw`, base64.
        assert_eq!(seen[0].authorization, "Basic b3BlbmNvZGU6cHc=");
        assert!(seen[0].body.contains("\"delivery\":\"steer\""));
        assert!(seen[0].body.contains("\"text\":\"hello\""));
    }

    #[tokio::test]
    async fn an_attached_file_travels_as_a_file_url_the_service_opens_itself() {
        use super::super::attachment::{Attachment, AttachmentKind};
        let fixture = fixture_service(vec![(204, "")]);
        let attachment = Attachment {
            path: r"D:\work\my spec.pdf".to_string(),
            name: "my spec.pdf".to_string(),
            mime: "application/pdf".to_string(),
            kind: AttachmentKind::Pdf,
            size: 1234,
        };
        send_prompt(&fixture.endpoint(), "ses_1", "read this", &[attachment])
            .await
            .expect("send");
        let seen = fixture.requests();
        // The bytes stay on disk: the service is local and opens the path itself.
        assert!(
            seen[0]
                .body
                .contains("\"uri\":\"file:///D:/work/my%20spec.pdf\""),
            "{}",
            seen[0].body
        );
        assert!(
            seen[0].body.contains("\"name\":\"my spec.pdf\""),
            "{}",
            seen[0].body
        );
        assert!(
            seen[0].body.contains("\"text\":\"read this\""),
            "{}",
            seen[0].body
        );
    }

    #[tokio::test]
    async fn a_message_with_nothing_attached_sends_no_files_field() {
        let fixture = fixture_service(vec![(204, "")]);
        send_prompt(&fixture.endpoint(), "ses_1", "hello", &[])
            .await
            .expect("send");
        assert!(!fixture.requests()[0].body.contains("files"));
    }

    #[tokio::test]
    async fn a_refused_prompt_carries_the_services_own_sentence() {
        let fixture = fixture_service(vec![(404, r#"{"message":"session not found"}"#)]);
        let error = send_prompt(&fixture.endpoint(), "ses_missing", "hello", &[])
            .await
            .expect_err("refused");
        assert!(error.contains("session not found"), "{error}");
    }

    #[tokio::test]
    async fn a_sessions_model_is_read_from_the_session_and_its_variants_from_the_catalogue() {
        let fixture = fixture_service(vec![
            (
                200,
                r#"{"data":{"id":"ses_1","model":{"id":"glm-5.3-flash","providerID":"workbuddy","variant":"max"}}}"#,
            ),
            (
                200,
                r#"{"data":[{"id":"glm-5.3-flash","providerID":"workbuddy","variants":[{"id":"high"},{"id":"max"}]}]}"#,
            ),
        ]);
        let seen = session_model(&fixture.endpoint(), "ses_1", Some(r"D:\VsPro\Verta"))
            .await
            .expect("model");
        assert_eq!(seen["model"], "glm-5.3-flash");
        assert_eq!(seen["providerID"], "workbuddy");
        assert_eq!(seen["variant"], "max");
        assert_eq!(seen["variants"], serde_json::json!(["high", "max"]));
        // The catalogue is asked about this session's directory: a model need not exist in another.
        assert!(
            fixture.requests()[1].path.contains("directory="),
            "{:?}",
            fixture.requests()[1].path
        );
    }

    #[tokio::test]
    async fn a_model_change_names_the_provider_the_model_and_the_variant() {
        let fixture = fixture_service(vec![(204, "")]);
        set_session_model(
            &fixture.endpoint(),
            "ses_1",
            "workbuddy",
            "gpt-6.2-sol",
            Some("xhigh"),
        )
        .await
        .expect("set");
        let seen = fixture.requests();
        assert_eq!(seen[0].path, "/api/session/ses_1/model");
        let body: serde_json::Value = serde_json::from_str(&seen[0].body).expect("json");
        assert_eq!(body["model"]["id"], "gpt-6.2-sol");
        assert_eq!(body["model"]["providerID"], "workbuddy");
        assert_eq!(body["model"]["variant"], "xhigh");
    }

    #[tokio::test]
    async fn a_turn_speed_sums_its_own_steps_the_way_the_cli_does() {
        // opencode's own `SessionTurn.tokensPerSecond` sums the turn's `output + reasoning` and
        // divides by the sum of its steps' streaming windows. Reading only the last message of a
        // turn that made two model calls read as a third of the CLI's figure.
        let fixture = fixture_service(vec![(
            200,
            concat!(
                r#"{"data":["#,
                r#"{"type":"user","time":{"created":1000}}"#,
                r#",{"type":"assistant","time":{"created":2000,"firstToken":2100,"streamed":2600,"completed":3000},"tokens":{"output":100,"reasoning":50},"model":{"id":"glm-5.3-flash"}}"#,
                r#",{"type":"assistant","time":{"created":4000,"firstToken":4100,"streamed":4600,"completed":5200},"tokens":{"output":20,"reasoning":10}}"#,
                r#",{"type":"user","time":{"created":9000}}"#,
                r#"]}"#
            ),
        )]);
        let turns = turns(&fixture.endpoint(), "ses_1").await.expect("turns");
        assert_eq!(turns.len(), 1, "the second prompt has no answer yet");
        assert_eq!(turns[0].tokens, 180, "output and reasoning of every step");
        assert_eq!(turns[0].active_ms, Some(1_000), "the two windows added up");
        assert_eq!(
            turns[0].ms, 4_200,
            "the prompt's created to the last message's completed"
        );
        assert_eq!(turns[0].at_ms, 4_000);
        assert_eq!(turns[0].model.as_deref(), Some("glm-5.3-flash"));
    }

    #[tokio::test]
    async fn a_turn_with_one_unmeasured_step_shows_no_speed() {
        // The CLI returns nothing rather than a figure over the wrong denominator, and a rate that
        // divides a whole turn by one message's window is exactly that.
        let fixture = fixture_service(vec![(
            200,
            concat!(
                r#"{"data":["#,
                r#"{"type":"user","time":{"created":1000}}"#,
                r#",{"type":"assistant","time":{"created":2000,"firstToken":2100,"streamed":2600,"completed":3000},"tokens":{"output":100,"reasoning":0}}"#,
                r#",{"type":"assistant","time":{"created":4000,"completed":5000},"tokens":{"output":20,"reasoning":0}}"#,
                r#"]}"#
            ),
        )]);
        let turns = turns(&fixture.endpoint(), "ses_1").await.expect("turns");
        assert_eq!(turns[0].tokens, 120, "the tokens are still counted");
        assert_eq!(
            turns[0].active_ms, None,
            "a step with no window leaves no honest rate"
        );
    }

    #[tokio::test]
    async fn a_subagent_result_stays_inside_the_turn_it_interrupted() {
        // opencode writes a subagent's result as a `synthetic` message. The pane draws no turn for
        // one, so a stat started there has no row to sit under and shifts every line below it -
        // measured here: a subagent finishing replaced the model, clock and rate of the answer the
        // reader was looking at. Its steps belong to the turn that is still being answered.
        let fixture = fixture_service(vec![(
            200,
            concat!(
                r#"{"data":["#,
                r#"{"type":"user","time":{"created":1000}}"#,
                r#",{"type":"assistant","time":{"created":2000,"firstToken":2100,"streamed":2600,"completed":3000},"tokens":{"output":100,"reasoning":0}}"#,
                r#",{"type":"synthetic","time":{"created":9000}}"#,
                r#",{"type":"assistant","time":{"created":9500,"firstToken":9600,"streamed":9900,"completed":10000},"tokens":{"output":40,"reasoning":0}}"#,
                r#"]}"#
            ),
        )]);
        let turns = turns(&fixture.endpoint(), "ses_1").await.expect("turns");
        assert_eq!(turns.len(), 1, "one visible turn, one stat");
        assert_eq!(
            turns[0].tokens, 140,
            "the answer after the notice is the same turn"
        );
    }

    #[test]
    fn a_directory_becomes_a_query_value_a_url_can_carry() {
        // A backslash is not legal in a query string, so it is escaped and the service decodes it
        // back; a space is escaped the same way.
        assert_eq!(urlencode("D:\\VsPro\\Verta"), "D:%5CVsPro%5CVerta");
        assert_eq!(urlencode("C:/work/a b"), "C:/work/a%20b");
    }

    #[tokio::test]
    async fn a_permission_reply_carries_the_decision() {
        let fixture = fixture_service(vec![(204, "")]);
        reply_permission(&fixture.endpoint(), "ses_1", "per_1", "once")
            .await
            .expect("reply");
        let seen = fixture.requests();
        assert_eq!(seen[0].path, "/api/session/ses_1/permission/per_1/reply");
        assert!(seen[0].body.contains("\"decision\":\"once\""));
    }

    #[tokio::test]
    async fn a_decision_the_service_does_not_know_is_refused_before_it_is_sent() {
        let fixture = fixture_service(vec![]);
        let error = reply_permission(&fixture.endpoint(), "ses_1", "per_1", "maybe")
            .await
            .expect_err("refused");
        assert!(error.contains("maybe"), "{error}");
        assert!(fixture.requests().is_empty(), "nothing was sent");
    }

    #[tokio::test]
    async fn chunked_service_json_is_bounded_even_without_content_length() {
        use std::io::Write;

        for size in [128, 4 * 1024 * 1024, 4 * 1024 * 1024 + 1] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback server");
            let address = listener.local_addr().expect("server address");
            let server = std::thread::spawn(move || -> std::io::Result<()> {
                let (mut stream, _) = listener.accept()?;
                stream.set_read_timeout(Some(Duration::from_secs(5)))?;
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                let _ = read_request(&mut stream);
                stream.write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )?;
                let json = "{\"ok\":true}";
                let body = format!("{json}{}", " ".repeat(size - json.len()));
                for chunk in body.as_bytes().chunks(32 * 1024) {
                    write!(stream, "{:X}\r\n", chunk.len())?;
                    stream.write_all(chunk)?;
                    stream.write_all(b"\r\n")?;
                }
                stream.write_all(b"0\r\n\r\n")
            });
            let response = client(Some(ONESHOT_TIMEOUT))
                .expect("client")
                .get(format!("http://{address}/large"))
                .send()
                .await
                .expect("response");
            assert_eq!(response.content_length(), None);
            let result = read_json(response).await;
            // An oversized response may be dropped before the fixture finishes writing.
            let written = server.join().expect("server thread");
            if size <= 4 * 1024 * 1024 {
                written.expect("complete allowed response");
                assert_eq!(
                    result.expect("allowed body"),
                    serde_json::json!({"ok": true})
                );
            } else {
                let error = result.expect_err("oversized body refused");
                assert!(error.contains("more than this endpoint should"), "{error}");
            }
        }
    }

    #[tokio::test]
    async fn oversized_chunked_error_body_is_bounded_before_formatting_service_error() {
        use std::io::Write;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback server");
        let address = listener.local_addr().expect("server address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("request");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("write timeout");
            let _ = read_request(&mut stream);
            stream
                .write_all(b"HTTP/1.1 500 Error\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                .expect("chunked response header");
            let json = "{\"message\":\"service failure\"}";
            let body = format!("{json}{}", " ".repeat(4 * 1024 * 1024 + 1 - json.len()));
            for chunk in body.as_bytes().chunks(32 * 1024) {
                write!(stream, "{:X}\r\n", chunk.len()).expect("chunk size");
                stream.write_all(chunk).expect("chunk body");
                stream.write_all(b"\r\n").expect("chunk end");
            }
            let _ = stream.write_all(b"0\r\n\r\n");
        });
        let response = client(Some(ONESHOT_TIMEOUT))
            .expect("client")
            .get(format!("http://{address}/error"))
            .send()
            .await
            .expect("response");
        assert_eq!(response.content_length(), None);
        let error = read_json(response)
            .await
            .expect_err("oversized error body refused");
        assert!(error.contains("more than this endpoint should"), "{error}");
        server.join().expect("server thread");
    }

    #[tokio::test]
    async fn pending_permissions_are_read_from_the_data_array() {
        let fixture = fixture_service(vec![(
            200,
            r#"{"data":[{"id":"per_1","action":"shell","resources":["rm -rf build"],"message":"delete build output"}]}"#,
        )]);
        let requests = permissions(&fixture.endpoint(), "ses_1")
            .await
            .expect("permissions");
        assert_eq!(
            requests,
            vec![PermissionRequest {
                id: "per_1".to_string(),
                action: "shell".to_string(),
                resources: vec!["rm -rf build".to_string()],
                message: Some("delete build output".to_string()),
                input: None,
            }]
        );
        assert_eq!(fixture.requests()[0].path, "/api/session/ses_1/permission");
    }

    #[tokio::test]
    async fn an_interrupt_answers_whether_anything_was_running() {
        for (body, expected) in [
            (r#"{"interrupted":true}"#, true),
            (r#"{"interrupted":false}"#, false),
            (r#"{"data":{"interrupted":true}}"#, true),
        ] {
            let fixture = fixture_service(vec![(200, body)]);
            assert_eq!(
                interrupt(&fixture.endpoint(), "ses_1")
                    .await
                    .expect("answer"),
                expected,
                "{body}"
            );
            assert_eq!(fixture.requests()[0].path, "/api/session/ses_1/interrupt");
        }
    }

    #[test]
    fn a_missing_service_file_says_so_instead_of_sending() {
        let dir = tempfile::tempdir().expect("temp dir");
        // No Debug on the endpoint on purpose (it holds a password), so the failure is matched.
        let error = match endpoint_at(&dir.path().join("service.json")) {
            Ok(_) => panic!("a service was found with no service file"),
            Err(error) => error,
        };
        assert!(error.contains("not running"), "{error}");
    }

    #[test]
    fn sse_payloads_are_split_on_the_blank_line_and_a_half_event_waits() {
        let mut buffer = b"data: {\"a\":1}\n\ndata: {\"b\":2}\n\ndata: {\"c\"".to_vec();
        assert_eq!(
            take_sse_events(&mut buffer),
            vec!["{\"a\":1}".to_string(), "{\"b\":2}".to_string()]
        );
        assert_eq!(buffer, b"data: {\"c\"");
    }

    #[test]
    fn sse_payloads_survive_crlf_and_several_data_lines() {
        let mut buffer = b"data: {\"a\":1}\r\n\r\ndata: one\r\ndata: two\r\n\r\n".to_vec();
        assert_eq!(
            take_sse_events(&mut buffer),
            vec!["{\"a\":1}".to_string(), "one\ntwo".to_string()]
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn an_open_code_watcher_stays_until_the_last_panel_unsubscribes() {
        let mut subscribers = 2;
        assert!(!release_watcher(&mut subscribers));
        assert_eq!(subscribers, 1);
        assert!(release_watcher(&mut subscribers));
        assert_eq!(subscribers, 0);
    }

    #[test]
    fn an_event_is_routed_by_the_session_it_names() {
        assert_eq!(
            event_session(r#"{"data":{"sessionID":"ses_1"}}"#),
            Some("ses_1".to_string())
        );
        assert_eq!(event_session(r#"{"data":{}}"#), None);
        assert_eq!(event_session("not json"), None);
        assert_eq!(
            event_session(r#"{"type":"form.created","data":{"form":{"sessionID":"ses_2"}}}"#),
            Some("ses_2".to_string())
        );
    }

    #[tokio::test]
    async fn forms_are_listed_answered_and_cancelled_within_their_own_session() {
        let fixture = fixture_service(vec![
            (
                200,
                r#"{"data":[{"id":"frm_1","sessionID":"ses_1","title":"Question","fields":[]},{"id":"frm_other","sessionID":"ses_other","title":"Other","fields":[]}]}"#,
            ),
            (204, ""),
            (204, ""),
        ]);
        let endpoint = fixture.endpoint();
        let forms = list_forms(&endpoint, "ses_1").await.expect("forms");
        assert_eq!(forms.len(), 1);
        assert_eq!(forms[0]["id"], "frm_1");

        let answer = serde_json::json!({"one":"b", "many":["a", "c"]});
        reply_form(&endpoint, "ses_1", "frm_1", answer.as_object())
            .await
            .expect("reply");
        reply_form(&endpoint, "ses_1", "frm_2", None)
            .await
            .expect("cancel");
        let requests = fixture.requests();
        assert_eq!(requests[0].path, "/api/session/ses_1/form");
        assert_eq!(requests[1].path, "/api/session/ses_1/form/frm_1/reply");
        assert_eq!(requests[1].method, "POST");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&requests[1].body).unwrap()["answer"],
            answer
        );
        assert_eq!(requests[2].path, "/api/session/ses_1/form/frm_2");
        assert_eq!(requests[2].method, "DELETE");
    }

    #[tokio::test]
    async fn a_stream_forwards_only_this_sessions_events() {
        let fixture = fixture_service(vec![(
            200,
            "data: {\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_1\",\"text\":\"hi\"}}\n\n\
             data: {\"type\":\"session.text.delta\",\"data\":{\"sessionID\":\"ses_other\",\"text\":\"no\"}}\n\n",
        )]);
        let mut signals: Vec<String> = Vec::new();
        {
            let mut sink = |signal: WatchSignal<'_>| match signal {
                WatchSignal::Connected => signals.push("connected".to_string()),
                WatchSignal::Disconnected => signals.push("disconnected".to_string()),
                WatchSignal::Event(payload) => signals.push(payload.to_string()),
            };
            stream_once(&fixture.endpoint(), "ses_1", &mut sink)
                .await
                .expect("stream");
        }
        assert_eq!(signals.len(), 2, "{signals:?}");
        assert_eq!(signals[0], "connected");
        assert!(signals[1].contains("ses_1"));
        assert!(!signals[1].contains("ses_other"));
    }

    #[tokio::test]
    async fn a_refused_event_stream_is_an_error_rather_than_an_idle_wait() {
        let fixture = fixture_service(vec![(401, r#"{"message":"Authentication required"}"#)]);
        let mut sink = |_signal: WatchSignal<'_>| {};
        let error = stream_once(&fixture.endpoint(), "ses_1", &mut sink)
            .await
            .expect_err("refused");
        assert!(error.contains("Authentication required"), "{error}");
    }

    #[test]
    fn an_id_is_percent_encoded_into_the_path() {
        assert_eq!(path_segment("ses_1"), "ses_1");
        assert_eq!(path_segment("a/b"), "a%2Fb");
        assert_eq!(path_segment("x y"), "x%20y");
    }
}
