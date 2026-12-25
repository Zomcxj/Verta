//! One RPC process per Pi session, with requests and session events routed to its pane.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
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

/// Whether this app launched the Pi CLI through a wrapper process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchKind {
    Direct,
    Wrapped,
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
    app: SessionApp,
    session_id: String,
    launch: LaunchKind,
    generation: u64,
    eof: bool,
    tracking: Option<super::procs::TrackingJob>,
}

#[cfg(not(test))]
type SessionApp = AppHandle;

// The registry retains a real app handle in production. Tests can supply the official mock
// runtime without creating a native event loop or starting the application.
#[cfg(test)]
#[derive(Clone)]
enum SessionApp {
    Native(AppHandle),
    Mock(AppHandle<tauri::test::MockRuntime>),
}

#[cfg(test)]
impl From<AppHandle> for SessionApp {
    fn from(app: AppHandle) -> Self {
        Self::Native(app)
    }
}

#[cfg(test)]
impl SessionApp {
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) -> tauri::Result<()> {
        match self {
            Self::Native(app) => app.emit(event, payload),
            Self::Mock(app) => app.emit(event, payload),
        }
    }
}

/// What a close that could not verify the exit still owns.
///
/// The `Child` handle is kept so the process can be addressed again: dropping it left a live pi
/// with no way for this app to end it, and the next ensure started a second writer on the file.
struct Survivor<C = Child, I = ChildStdin, T = super::procs::VerifiedChild> {
    child: C,
    stdin: Option<I>,
    launch: LaunchKind,
    /// A wrapper's direct children; `None` means the table could not be read, which is unknown.
    children: Option<Vec<T>>,
}

impl From<Session> for Survivor {
    fn from(session: Session) -> Self {
        for pending in session.pending.into_values() {
            let _ = pending.response.send(Err(CLOSED_BEFORE_ANSWER.into()));
        }
        Self {
            child: session.child,
            stdin: Some(session.stdin),
            launch: session.launch,
            children: None,
        }
    }
}

fn survivors() -> &'static Mutex<HashMap<String, Survivor>> {
    static SURVIVORS: OnceLock<Mutex<HashMap<String, Survivor>>> = OnceLock::new();
    SURVIVORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The next session generation: a reader thread may only clear the session it was started for.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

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
    pending: Vec<Option<String>>,
}

fn held_dialog(
    held: &mut Option<HeldAsk>,
    requests: &mut HashMap<String, Value>,
    writer: &mut impl Write,
    record: &Value,
) -> Result<bool, String> {
    let id = record["id"].as_str().unwrap_or_default();
    let method = record["method"].as_str().unwrap_or_default();
    if let Some(ask) = held.as_mut() {
        if let Some(value) = ask.pending.first().cloned() {
            // Retain the arrived dialog if writing fails so the card can retry its response.
            ask.open = Some((id.to_string(), record.clone()));
            requests.insert(id.to_string(), record.clone());
            writeln!(writer, "{}", answer_dialog(id, method, value.as_deref()))
                .and_then(|_| writer.flush())
                .map_err(|error| format!("cannot write to pi: {error}"))?;
            ask.open = None;
            requests.remove(id);
            ask.pending.remove(0);
            if value.is_none() || ask.pending.is_empty() {
                *held = None;
            }
            return Ok(true);
        }
        if ask.open.is_none() {
            ask.open = Some((id.to_string(), record.clone()));
            requests.insert(id.to_string(), record.clone());
            return Ok(true);
        }
    }
    Ok(false)
}

fn reply_held(
    held: &mut Option<HeldAsk>,
    requests: &mut HashMap<String, Value>,
    writer: &mut impl Write,
    answers: Vec<String>,
) -> Result<(), String> {
    let ask = held
        .as_mut()
        .ok_or("there is no held question for this session")?;
    let mut rest = if answers.is_empty() {
        vec![None]
    } else {
        let mut answers = answers;
        answers.resize(ask.questions.len(), String::new());
        answers.into_iter().map(Some).collect::<Vec<_>>()
    };
    if let Some((id, dialog)) = ask.open.as_ref() {
        let value = rest.remove(0);
        writeln!(
            writer,
            "{}",
            answer_dialog(
                id,
                dialog["method"].as_str().unwrap_or_default(),
                value.as_deref()
            )
        )
        .and_then(|_| writer.flush())
        .map_err(|error| format!("cannot write to pi: {error}"))?;
        requests.remove(id);
        ask.open = None;
    }
    ask.pending = rest;
    if ask.pending.is_empty() {
        *held = None;
    }
    Ok(())
}

fn sessions() -> &'static Mutex<HashMap<String, Session>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// The gate a session's recall holds while it closes pi and rewrites the file.
///
/// A recall is two steps that must not be interrupted: the process is ended, then its file is
/// replaced. Anything that would start or talk to pi for that session waits until both are done,
/// so a `state` or `send` that was already in flight cannot put a fresh process on a file that is
/// halfway rewritten.
#[derive(Default)]
struct GateState {
    readers: usize,
    recalling: bool,
    close_epoch: u64,
}

#[derive(Default)]
struct GateInner {
    state: Mutex<GateState>,
    changed: Condvar,
}

impl GateInner {
    fn epoch(&self) -> u64 {
        self.state.lock().expect("pi session gate").close_epoch
    }

    fn queued(self: &Arc<Self>, epoch: u64) -> Result<ReadGuard, String> {
        let read = self.read();
        if self.epoch() != epoch {
            return Err(CLOSED_BEFORE_ANSWER.into());
        }
        Ok(read)
    }

    fn close(self: &Arc<Self>) -> WriteGuard {
        let mut write = self.write();
        write.closing = true;
        write
    }

    fn read(self: &Arc<Self>) -> ReadGuard {
        let mut state = self.state.lock().expect("pi session gate");
        while state.recalling {
            state = self.changed.wait(state).expect("pi session gate");
        }
        state.readers += 1;
        ReadGuard {
            inner: Arc::clone(self),
        }
    }

    fn write(self: &Arc<Self>) -> WriteGuard {
        let mut state = self.state.lock().expect("pi session gate");
        while state.recalling || state.readers > 0 {
            state = self.changed.wait(state).expect("pi session gate");
        }
        state.recalling = true;
        WriteGuard {
            inner: Arc::clone(self),
            closing: false,
        }
    }
}

struct ReadGuard {
    inner: Arc<GateInner>,
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().expect("pi session gate");
        state.readers = state.readers.saturating_sub(1);
        if state.readers == 0 {
            self.inner.changed.notify_all();
        }
    }
}

struct WriteGuard {
    inner: Arc<GateInner>,
    closing: bool,
}

impl Drop for WriteGuard {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().expect("pi session gate");
        if self.closing {
            state.close_epoch = state.close_epoch.wrapping_add(1);
        }
        state.recalling = false;
        self.inner.changed.notify_all();
    }
}

/// The gates live as long as a reader or writer does; a session with no work has no entry.
fn gates() -> &'static Mutex<HashMap<String, Weak<GateInner>>> {
    static GATES: OnceLock<Mutex<HashMap<String, Weak<GateInner>>>> = OnceLock::new();
    GATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn gate_for(session_id: &str) -> Arc<GateInner> {
    let mut gates = gates().lock().expect("pi session gates");
    gates.retain(|_, gate| gate.strong_count() > 0);
    if let Some(gate) = gates.get(session_id).and_then(Weak::upgrade) {
        return gate;
    }
    let gate = Arc::new(GateInner::default());
    gates.insert(session_id.to_string(), Arc::downgrade(&gate));
    gate
}

#[derive(Default)]
struct Lifecycle {
    work: std::sync::RwLock<()>,
    stopping: std::sync::atomic::AtomicBool,
}

impl Lifecycle {
    fn enter(&self) -> Result<std::sync::RwLockReadGuard<'_, ()>, String> {
        let guard = self.work.read().expect("pi lifecycle");
        if self.stopping.load(Ordering::Acquire) {
            return Err("Pi is shutting down".into());
        }
        Ok(guard)
    }

    fn shutdown(&self, drain: impl FnOnce()) {
        self.stopping.store(true, Ordering::Release);
        // Join only ownership changes, never pending RPC answers. No new owner can enter now.
        drop(self.work.write().expect("pi lifecycle"));
        drain();
    }
}

fn lifecycle() -> &'static Lifecycle {
    static LIFE: OnceLock<Lifecycle> = OnceLock::new();
    LIFE.get_or_init(Lifecycle::default)
}

/// Whether a close's survivor is verified gone: its owner exited and every child it recorded is
/// gone. Unknown children are never treated as gone.
fn survivor_gone(owner_exited: bool, children_known: bool, children_alive: &[bool]) -> bool {
    owner_exited && children_known && children_alive.iter().all(|alive| !alive)
}

/// Refuse to start or close while a survivor from an earlier failed close is unverified.
///
/// A survivor whose owner and recorded children are all verifiably gone is removed here; a live
/// one, or one whose children could not be read, is an error. Checks use the retained handles.
fn ensure_no_survivor(session_id: &str) -> Result<(), String> {
    let mut survivors = survivors().lock().expect("pi survivors");
    let Some(survivor) = survivors.get_mut(session_id) else {
        return Ok(());
    };
    let owner_exited = survivor
        .child
        .try_wait()
        .map_err(|error| {
            format!("cannot check the previous pi process: {error}; refusing to start another")
        })?
        .is_some();
    let children_known = survivor.launch == LaunchKind::Direct || survivor.children.is_some();
    let children_alive = match survivor.children.as_deref() {
        Some(children) => {
            let mut alive = Vec::new();
            for child in children {
                alive.push(child.running().map_err(|error| {
                    format!(
                        "cannot verify whether pi is still running: {error}; refusing to start another"
                    )
                })?);
            }
            alive
        }
        None => Vec::new(),
    };
    if survivor_gone(owner_exited, children_known, &children_alive) {
        survivors.remove(session_id);
        Ok(())
    } else {
        Err("the previous pi process is still running or cannot be verified stopped; refusing to start another pi".to_string())
    }
}

/// The direct children a close may stop, or a refusal when a wrapper's topology is unknown.
///
/// A direct launch needs no table at all. A `cmd` shim does: an unreadable or empty child list
/// cannot prove that the agent under it was captured before the shim exits and reparents it.
fn wrapper_children<T>(
    launch: LaunchKind,
    table: Result<Vec<T>, String>,
) -> Result<Vec<T>, String> {
    match launch {
        LaunchKind::Direct => Ok(Vec::new()),
        LaunchKind::Wrapped => {
            let children = table
                .map_err(|error| format!("cannot read the Pi wrapper's process table: {error}"))?;
            if children.is_empty() {
                return Err(
                    "the Pi wrapper has no verified child process; cannot verify pi exited"
                        .to_string(),
                );
            }
            Ok(children)
        }
    }
}

impl<C, I, T> Survivor<C, I, T> {
    fn capture_before_wait(
        &mut self,
        exiting: bool,
        capture: impl FnOnce(&C, bool) -> Result<Vec<T>, String>,
    ) -> Result<(), String> {
        if self.children.is_none() {
            self.children = Some(match (self.launch, exiting) {
                (LaunchKind::Direct, false) => Vec::new(),
                (LaunchKind::Direct, true) => capture(&self.child, false)?,
                (LaunchKind::Wrapped, _) => {
                    wrapper_children(self.launch, capture(&self.child, !exiting))?
                }
            });
        }
        drop(self.stdin.take());
        Ok(())
    }

    fn stop_children(&self, stop: impl Fn(&T) -> Result<(), String>) -> Vec<String> {
        self.children
            .iter()
            .flatten()
            .rev()
            .filter_map(|child| stop(child).err())
            .collect()
    }
}

fn pi_program() -> Result<std::path::PathBuf, String> {
    let program = which::which(PROGRAM)
        .map_err(|_| "pi is not installed on this machine (no `pi` on PATH)".to_string())?;
    #[cfg(windows)]
    if program
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cmd"))
    {
        return Ok(program);
    }
    Ok(program)
}

struct LaunchPlan {
    executable: PathBuf,
    prefix_args: Vec<OsString>,
    via_cmd: bool,
    kind: LaunchKind,
}

fn launch_plan(program: &Path, node: Option<&Path>) -> Result<LaunchPlan, String> {
    let is_cmd = program
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cmd"));
    if !is_cmd {
        return Ok(LaunchPlan {
            executable: program.to_path_buf(),
            prefix_args: Vec::new(),
            via_cmd: false,
            kind: LaunchKind::Direct,
        });
    }

    let managed_launcher = program.with_file_name("pi-launcher.js");
    if managed_launcher.is_file() {
        let node = node.ok_or("node is required to launch the managed Pi wrapper directly")?;
        return Ok(LaunchPlan {
            executable: node.to_path_buf(),
            prefix_args: vec![managed_launcher.into_os_string()],
            via_cmd: false,
            kind: LaunchKind::Wrapped,
        });
    }

    Ok(LaunchPlan {
        executable: program.to_path_buf(),
        prefix_args: Vec::new(),
        via_cmd: true,
        kind: LaunchKind::Wrapped,
    })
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
    ensure_no_survivor(session_id)?;
    if sessions()
        .lock()
        .expect("pi sessions")
        .contains_key(session_id)
    {
        return Err("this Pi session is already running".to_string());
    }
    super::delete::validate_session_id(session_id)?;
    let root = super::pi::default_root()
        .ok_or("cannot locate the home directory, so the pi store is unknown")?;
    let session_file = super::pi::session_path(&root, session_id)?;
    let actual_cwd = super::pi::session_cwd(&root, session_id)?;
    if Path::new(cwd) != Path::new(&actual_cwd) {
        return Err("Pi session working directory does not match its recorded directory".into());
    }
    let program = pi_program()?;
    let node = which::which("node").ok();
    let LaunchPlan {
        executable,
        prefix_args,
        via_cmd,
        kind: launch,
    } = launch_plan(&program, node.as_deref())?;
    let cwd_path = Path::new(cwd);
    if !cwd_path.is_dir() {
        return Err(format!(
            "Pi session working directory does not exist: {}",
            cwd_path.display()
        ));
    }
    // Recorded now, not read back from a process table when the close runs. The close has to know
    // a shim is there even when the table cannot answer.
    #[cfg(windows)]
    let mut command = if via_cmd {
        let mut command = Command::new("cmd");
        command.arg("/C").arg(&program);
        command
    } else {
        Command::new(&executable)
    };
    #[cfg(not(windows))]
    let mut command = Command::new(&executable);
    command
        .args(prefix_args)
        .args(rpc_args(&session_file))
        .current_dir(cwd_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::modules::proc::hide_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start pi: {error}"))?;
    #[cfg(windows)]
    let tracking = super::procs::TrackingJob::assign(&child, launch == LaunchKind::Wrapped)
        .inspect_err(|error| log::warn!("Pi shell stops unavailable: {error}"))
        .ok();
    #[cfg(not(windows))]
    let tracking = None;
    let stdin = child.stdin.take().ok_or("pi started without stdin")?;
    let stdout = child.stdout.take().ok_or("pi started without stdout")?;
    let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
    sessions().lock().expect("pi sessions").insert(
        session_id.into(),
        Session {
            child,
            stdin,
            next_id: 1,
            pending: HashMap::new(),
            ui_requests: HashMap::new(),
            held: None,
            streaming: false,
            cwd: cwd.to_string(),
            #[cfg(test)]
            app: app.clone().into(),
            #[cfg(not(test))]
            app: app.clone(),
            session_id: session_id.into(),
            launch,
            generation,
            eof: false,
            tracking,
        },
    );
    let watched = session_id.to_string();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let mut registry = sessions().lock().expect("pi sessions");
            let Some(session) = registry
                .get_mut(&watched)
                .filter(|session| session.generation == generation)
            else {
                break;
            };
            process_record(session, &record);
        }
        let mut registry = sessions().lock().expect("pi sessions");
        if !reader_matches(
            registry.get(&watched).map(|session| session.generation),
            generation,
        ) {
            return;
        }
        let session = registry.get_mut(&watched).expect("matching reader");
        session.eof = true;
        let pending = std::mem::take(&mut session.pending);
        let app = session.app.clone();
        if eof_proves_exit(
            session.launch,
            matches!(session.child.try_wait(), Ok(Some(_))),
        ) {
            registry.remove(&watched);
        }
        drop(registry);
        for command in pending.into_values() {
            let _ = command.response.send(Err(EXITED_BEFORE_ANSWER.into()));
        }
        let _ = app.emit("pi://exit", json!({ "sessionId": watched }));
    });
    Ok(())
}

/// A reader may clear the session only when it is still the process it was started for.
fn reader_matches(current_generation: Option<u64>, expected_generation: u64) -> bool {
    current_generation == Some(expected_generation)
}

fn eof_proves_exit(launch: LaunchKind, exited: bool) -> bool {
    launch == LaunchKind::Direct && exited
}

fn process_record(session: &mut Session, record: &Value) {
    match record["type"].as_str() {
        Some("response") => {
            let id = record["id"].as_str().unwrap_or_default();
            if let Some(pending) = session.pending.remove(id) {
                let result = if record["success"].as_bool() == Some(true) {
                    Ok(record.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    Err(record["error"]
                        .as_str()
                        .unwrap_or("Pi command failed")
                        .to_string())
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
                match held_dialog(
                    &mut session.held,
                    &mut session.ui_requests,
                    &mut session.stdin,
                    record,
                ) {
                    Ok(true) => return,
                    Err(error) => {
                        log::warn!("{error}");
                        return;
                    }
                    Ok(false) => {}
                }
                session.ui_requests.insert(id.to_string(), record.clone());
            }
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
        Some("extension_ui_response") => {
            let id = record["id"].as_str().unwrap_or_default();
            session.ui_requests.remove(id);
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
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
                    session.held = Some(HeldAsk {
                        questions,
                        open: None,
                        pending: Vec::new(),
                    });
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
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
        Some("agent_start") => {
            session.streaming = true;
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
        Some("agent_end") => {
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
        Some("agent_settled") => {
            session.streaming = false;
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
        Some(_) => {
            let _ = session.app.emit(
                "pi://event",
                json!({ "sessionId": session.session_id, "record": record }),
            );
        }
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
        let _work = lifecycle().enter()?;
        let mut registry = sessions().lock().expect("pi sessions");
        let session = registry
            .get_mut(session_id)
            .ok_or("pi is not running for this session")?;
        if session.eof {
            return Err(EXITED_BEFORE_ANSWER.into());
        }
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
        session
            .pending
            .insert(id.clone(), Pending { response: sender });
        let mut command = command;
        command["id"] = Value::String(id.clone());
        if let Err(error) = writeln!(session.stdin, "{command}").and_then(|_| session.stdin.flush())
        {
            session.pending.remove(&id);
            return Err(format!("cannot write to pi: {error}"));
        }
        (receiver, id, session.child.id(), timeout)
    };
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(error) => {
            if let Some(session) = sessions()
                .lock()
                .expect("pi sessions")
                .get_mut(session_id)
                .filter(|session| session.child.id() == pid)
            {
                session.pending.remove(&id);
            }
            if takes_silence(&command_name) {
                return Ok(Value::Null);
            }
            Err(format!(
                "Pi command {command_name} ({id}) did not complete: {error}"
            ))
        }
    }
}

fn ensured(app: &AppHandle, session_id: &str, cwd: &str) -> Result<(), String> {
    let _work = lifecycle().enter()?;
    let _start = start_lock().lock().expect("pi start lock");
    ensure_no_survivor(session_id)?;
    let mut registry = sessions().lock().expect("pi sessions");
    if let Some(session) = registry.get_mut(session_id) {
        if Path::new(cwd) != Path::new(&session.cwd) {
            return Err("this Pi session is already open from another working directory".into());
        }
        if !session.eof {
            return Ok(());
        }
        if !eof_proves_exit(
            session.launch,
            matches!(session.child.try_wait(), Ok(Some(_))),
        ) {
            return Err(
                "Pi output closed but its exit is unverified; close this session first".into(),
            );
        }
        registry.remove(session_id);
    }
    drop(registry);
    start(app, session_id, cwd)
}

#[tauri::command]
pub async fn pi_state(app: AppHandle, session_id: String, cwd: String) -> Result<PiState, String> {
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        // Held across the whole question, so a recall either finishes before pi is asked or starts
        // after the answer is in hand. The gate is what stops a state read from restarting pi
        // halfway through the rewrite.
        let Ok(_read) = gate.queued(epoch) else {
            return state_from_answer(Err(CLOSED_BEFORE_ANSWER.into()), false);
        };
        ensured(&app, &session_id, &cwd)?;
        let ask = |session: &str| -> Result<(Value, Value, Value), String> {
            Ok((
                request(session, json!({ "type": "get_state" }))?,
                request(session, json!({ "type": "get_available_models" }))?,
                request(session, json!({ "type": "get_session_stats" }))?,
            ))
        };
        let answer = ask(&session_id);
        let streaming = sessions()
            .lock()
            .expect("pi sessions")
            .get(&session_id)
            .is_some_and(|session| session.streaming);
        // A process closed under the question is a state, not a reason to start another one: a
        // recall closes pi to rewrite the file, and a pane that is closing must stay closed. The
        // pane re-asks after a recall if it still wants the answer.
        state_from_answer(answer, streaming)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The state a set of answers describes, with an explicitly not-running one for a closed process.
fn state_from_answer(
    answer: Result<(Value, Value, Value), String>,
    streaming: bool,
) -> Result<PiState, String> {
    let (state, catalogue, stats) = match answer {
        Ok(answers) => answers,
        Err(error) if closed_by_us(&error) => {
            return Ok(PiState {
                running: false,
                is_streaming: false,
                model: None,
                thinking_level: "off".into(),
                models: Vec::new(),
                context_usage: None,
            })
        }
        Err(other) => return Err(other),
    };
    Ok(PiState {
        is_streaming: streaming,
        running: streaming,
        model: state.get("model").cloned(),
        thinking_level: state["thinkingLevel"].as_str().unwrap_or("off").into(),
        models: catalogue["models"].as_array().cloned().unwrap_or_default(),
        context_usage: stats.get("contextUsage").cloned(),
    })
}

/// Whether an error is the process going away under a command rather than the command failing.
fn closed_by_us(error: &str) -> bool {
    error == CLOSED_BEFORE_ANSWER || error == EXITED_BEFORE_ANSWER
}

#[tauri::command]
pub async fn pi_send(
    app: AppHandle,
    session_id: String,
    cwd: String,
    text: String,
    attachments: Option<Vec<super::attachment::Attachment>>,
) -> Result<(), String> {
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    let mut images = Vec::new();
    let mut prompt = text;
    for attachment in attachments.unwrap_or_default() {
        let current = super::attachment::describe(Path::new(&attachment.path))?;
        if current.kind != attachment.kind
            || current.mime != attachment.mime
            || current.size != attachment.size
        {
            return Err(format!(
                "attachment changed after it was selected: {}",
                attachment.path
            ));
        }
        match attachment.kind {
            super::attachment::AttachmentKind::Image => {
                let data = super::attachment::base64_of(Path::new(&attachment.path))?;
                images.push(json!({ "type": "image", "data": data, "mimeType": attachment.mime }));
            }
            super::attachment::AttachmentKind::Text => {
                let body = super::attachment::text_of(Path::new(&attachment.path))?;
                prompt.push_str(&format!(
                    "\n\n<file name=\"{}\">\n{body}\n</file>",
                    attachment.name
                ));
            }
            super::attachment::AttachmentKind::Pdf => {
                return Err("Pi does not support PDF message attachments".into())
            }
        }
    }
    tauri::async_runtime::spawn_blocking(move || {
        // Held from ensure through the write: a send that lands while a recall is rewriting this
        // session waits for the file, then talks to the pi that was started after it.
        let _read = gate.queued(epoch)?;
        ensured(&app, &session_id, &cwd)?;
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
        if !images.is_empty() {
            command["images"] = Value::Array(images);
        }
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
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_abort(session_id: String) -> Result<(), String> {
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        queued_writer(&session_id, epoch, || {
            write_only(&session_id, json!({ "type": "abort", "id": "verta-abort" }))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) fn tracking(session_id: &str) -> Option<super::procs::TrackingJob> {
    sessions()
        .lock()
        .expect("pi sessions")
        .get(session_id)
        .filter(|session| !session.eof)
        .and_then(|session| session.tracking.clone())
}

/// Only a recorded launch in the current session's private tracking job can be stopped.
#[tauri::command]
pub async fn pi_kill_process(session_id: String, pid: u32) -> Result<(), String> {
    super::delete::validate_session_id(&session_id)?;
    let root = super::pi::default_root()
        .ok_or("cannot locate the home directory, so the pi store is unknown")?;
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        let _read = gate.queued(epoch)?;
        let _work = lifecycle().enter()?;
        let session_file = super::pi::session_path(&root, &session_id)?;
        let windows = super::panel::pi_stop_windows(&session_file, pid)?;
        super::procs::kill_own_tree(pid, &windows, tracking(&session_id).as_ref())
    })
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
fn answer_dialog(id: &str, method: &str, value: Option<&str>) -> Value {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return json!({
            "type": "extension_ui_response",
            "id": id,
            "cancelled": true,
        });
    };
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
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        queued_writer(&session_id, epoch, || {
            let _work = lifecycle().enter()?;
            let mut registry = sessions().lock().expect("pi sessions");
            let session = registry
                .get_mut(&session_id)
                .ok_or("pi is not running for this session")?;
            reply_held(
                &mut session.held,
                &mut session.ui_requests,
                &mut session.stdin,
                answers,
            )
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn write_only(session_id: &str, command: Value) -> Result<(), String> {
    let _work = lifecycle().enter()?;
    let mut registry = sessions().lock().expect("pi sessions");
    let session = registry
        .get_mut(session_id)
        .ok_or("pi is not running for this session")?;
    writeln!(session.stdin, "{command}")
        .and_then(|_| session.stdin.flush())
        .map_err(|error| format!("cannot write to pi: {error}"))
}

fn queued_writer<R>(
    session_id: &str,
    epoch: u64,
    operation: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    let gate = gate_for(session_id);
    let _read = gate.queued(epoch)?;
    operation()
}

#[tauri::command]
pub async fn pi_set_model(
    session_id: String,
    provider: String,
    model_id: String,
) -> Result<(), String> {
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        queued_writer(&session_id, epoch, || {
            request(
                &session_id,
                json!({ "type": "set_model", "provider": provider, "modelId": model_id }),
            )
            .map(|_| ())
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_set_thinking(session_id: String, level: String) -> Result<(), String> {
    const LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if !LEVELS.contains(&level.as_str()) {
        return Err(format!("unknown Pi thinking level: {level}"));
    }
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        queued_writer(&session_id, epoch, || {
            request(
                &session_id,
                json!({ "type": "set_thinking_level", "level": level }),
            )
            .map(|_| ())
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_extension_reply(
    session_id: String,
    request_id: String,
    value: Option<String>,
    confirmed: Option<bool>,
    cancelled: bool,
) -> Result<(), String> {
    let gate = gate_for(&session_id);
    let epoch = gate.epoch();
    tauri::async_runtime::spawn_blocking(move || {
        queued_writer(&session_id, epoch, || {
            let _work = lifecycle().enter()?;
            let request_record = sessions()
                .lock()
                .expect("pi sessions")
                .get(&session_id)
                .and_then(|session| session.ui_requests.get(&request_id).cloned())
                .ok_or("the Pi extension request is no longer pending")?;
            let method = request_record["method"].as_str().unwrap_or_default();
            let mut reply = json!({ "type": "extension_ui_response", "id": request_id });
            if cancelled {
                reply["cancelled"] = json!(true);
            }
            if !cancelled {
                match method {
                    "select" | "input" | "editor" => {
                        reply["value"] = json!(value.ok_or("a value is required")?)
                    }
                    "confirm" => {
                        reply["confirmed"] =
                            json!(confirmed.ok_or("a confirmation choice is required")?)
                    }
                    _ => return Err("unsupported Pi extension request".into()),
                }
            }
            let mut registry = sessions().lock().expect("pi sessions");
            let session = registry
                .get_mut(&session_id)
                .ok_or("pi is not running for this session")?;
            writeln!(session.stdin, "{reply}")
                .and_then(|_| session.stdin.flush())
                .map_err(|error| format!("cannot reply to Pi extension: {error}"))?;
            session.ui_requests.remove(&request_id);
            Ok(())
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn pi_close(session_id: String) -> Result<(), String> {
    let gate = gate_for(&session_id);
    tauri::async_runtime::spawn_blocking(move || {
        let _write = gate.close();
        let _work = lifecycle().enter()?;
        close_session(&session_id)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Close pi and rewrite its session file as one uninterruptible step for this session.
///
/// A recall is a close followed by a rewrite; anything that would ensure, start, state or send
/// waits for the gate, so no fresh pi can be put on the file between those two steps.
pub(crate) fn with_recall<R>(
    session_id: &str,
    rewrite: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    let gate = gate_for(session_id);
    let _write = gate.write();
    let _work = lifecycle().enter()?;
    close_session(session_id)?;
    rewrite()
}

/// End the one process this app spawned for the session, and say whether it really exited.
fn close_session(session_id: &str) -> Result<(), String> {
    let previous = survivors().lock().expect("pi survivors").remove(session_id);
    let mut survivor = if let Some(previous) = previous {
        previous
    } else {
        let session = sessions().lock().expect("pi sessions").remove(session_id);
        let Some(session) = session else {
            return Ok(());
        };
        Survivor::from(session)
    };
    match close_owned(&mut survivor) {
        Ok(()) => Ok(()),
        Err(error) => {
            // The handle that could still end the process is kept. Dropping it here was the reason
            // a reported failure left a live writer that the next ensure could not see.
            survivors()
                .lock()
                .expect("pi survivors")
                .insert(session_id.to_string(), survivor);
            Err(error)
        }
    }
}

/// Close a session's owned process, preserving what a failed close must still control.
fn close_owned(owner: &mut Survivor) -> Result<(), String> {
    owner.capture_before_wait(false, super::procs::verified_children)?;
    let owner_exited = wait_for_exit(&mut owner.child, Duration::from_secs(2))?;
    let mut failures = owner.stop_children(super::procs::VerifiedChild::stop);
    let child = &mut owner.child;
    if !owner_exited {
        if let Err(error) = child.kill() {
            if child.try_wait().ok().flatten().is_none() {
                failures.push(format!("cannot stop pi: {error}"));
            }
        }
        match wait_for_exit(child, Duration::from_secs(2)) {
            Ok(true) => {}
            Ok(false) => failures.push("pi did not exit after being stopped".to_string()),
            Err(error) => failures.push(error),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Wait for a child to exit, answering whether it did within the timeout.
fn wait_for_exit(child: &mut Child, timeout: Duration) -> Result<bool, String> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if child
            .try_wait()
            .map_err(|error| error.to_string())?
            .is_some()
        {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Why a command never got its answer: the process it was sent to was closed first.
const CLOSED_BEFORE_ANSWER: &str = "pi was closed before answering the command";
/// Why a command never got its answer: the process exited on its own first.
const EXITED_BEFORE_ANSWER: &str = "pi exited before answering the command";

/// End every survivor a failed close could not verify, and every live session.
fn end_owner(mut owner: Survivor) {
    if let Err(error) = owner.capture_before_wait(true, super::procs::verified_children) {
        log::warn!("cannot verify Pi descendants on exit: {error}");
    }
    for error in owner.stop_children(super::procs::VerifiedChild::stop) {
        log::warn!("cannot stop a Pi child on exit: {error}");
    }
    let _ = owner.child.kill();
    let _ = owner.child.try_wait();
}

pub fn kill_all() {
    lifecycle().shutdown(drain_owners);
}

fn drain_owners() {
    // Full app exit is the one place the whole tree goes: the work a session left running has no
    // owner to come back to. A recall or a pane close is the opposite and ends only the process
    // this app spawned (see `close_session`). Survivors are part of this: a failed close still
    // owns the process it could not verify, and exit must not leak it.
    let survivors: Vec<Survivor> = {
        let mut survivors = survivors().lock().expect("pi survivors");
        survivors.drain().map(|(_, survivor)| survivor).collect()
    };
    let active = std::mem::take(&mut *sessions().lock().expect("pi sessions"));
    survivors
        .into_iter()
        .chain(active.into_values().map(Survivor::from))
        .for_each(end_owner);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    #[ignore = "inert stdin recorder used only by isolated Pi dispatcher tests"]
    fn pi_reply_stdin_recorder() {
        let output = std::env::var_os("VERTA_PI_REPLY_TEST_OUTPUT").unwrap();
        let lines = std::env::var("VERTA_PI_REPLY_TEST_LINES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(1);
        let mut input = std::io::stdin().lock();
        let mut output_text = String::new();
        for _ in 0..lines {
            let mut line = String::new();
            if input.read_line(&mut line).unwrap() == 0 {
                break;
            }
            output_text.push_str(&line);
        }
        std::fs::write(output, output_text).unwrap();
    }

    struct ReplyFixture {
        id: String,
        directory: tempfile::TempDir,
    }

    pub(crate) fn native_pending_count(session_id: &str) -> usize {
        sessions().lock().unwrap()[session_id]
            .ui_requests
            .keys()
            .filter(|id| id.starts_with("question-request"))
            .count()
    }

    impl ReplyFixture {
        fn new(app: &AppHandle<tauri::test::MockRuntime>, held: bool) -> Self {
            Self::new_with_request_ids(app, held, &["question-request"])
        }

        fn new_with_request_ids(
            app: &AppHandle<tauri::test::MockRuntime>,
            held: bool,
            request_ids: &[&str],
        ) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let id = format!(
                "isolated-pi-reply-{}",
                NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
            );
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "modules::agent_sessions::pi_chat::tests::pi_reply_stdin_recorder",
                    "--ignored",
                ])
                .env("VERTA_PI_REPLY_TEST_OUTPUT", directory.path().join("stdin"))
                .env("VERTA_PI_REPLY_TEST_LINES", request_ids.len().to_string())
                .current_dir(directory.path())
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn inert Pi stdin recorder");
            let stdin = child.stdin.take().unwrap();
            let request = dialog(request_ids[0]);
            let mut requests = request_ids
                .iter()
                .map(|id| ((*id).to_string(), dialog(id)))
                .collect::<HashMap<_, _>>();
            requests.insert("unrelated".into(), dialog("unrelated"));
            let session = Session {
                child,
                stdin,
                next_id: 0,
                pending: HashMap::new(),
                ui_requests: requests,
                held: held.then(|| HeldAsk {
                    questions: vec![json!({})],
                    open: Some((request_ids[0].to_string(), request)),
                    pending: vec![],
                }),
                streaming: false,
                cwd: directory.path().to_string_lossy().into_owned(),
                app: SessionApp::Mock(app.clone()),
                session_id: id.clone(),
                launch: LaunchKind::Direct,
                generation: 0,
                eof: false,
                tracking: None,
            };
            assert!(sessions()
                .lock()
                .unwrap()
                .insert(id.clone(), session)
                .is_none());
            Self { id, directory }
        }

        fn requests(&self) -> HashMap<String, Value> {
            sessions().lock().unwrap()[&self.id].ui_requests.clone()
        }

        fn recorded(&self) -> String {
            let mut registry = sessions().lock().unwrap();
            let child = &mut registry.get_mut(&self.id).unwrap().child;
            assert!(wait_for_exit(child, Duration::from_secs(10)).unwrap());
            assert!(child.wait().unwrap().success());
            std::fs::read_to_string(self.directory.path().join("stdin")).unwrap()
        }
    }

    impl Drop for ReplyFixture {
        fn drop(&mut self) {
            if let Some(mut session) = sessions().lock().unwrap().remove(&self.id) {
                let _ = session.child.kill();
                let _ = session.child.wait();
            }
        }
    }

    enum NativeMode {
        AskSubmit,
        AskSkip,
        ExtensionSubmit,
        ExtensionSkip,
        ExtensionStale,
        ExtensionMulti,
    }

    pub(crate) struct NativeFixture {
        fixture: ReplyFixture,
        _app: tauri::App<tauri::test::MockRuntime>,
        mode: NativeMode,
    }

    impl NativeFixture {
        pub fn new_retry(extension: bool) -> Self {
            let fixture = if extension { Self::new_extension(false) } else { Self::new(false) };
            let mut registry = sessions().lock().unwrap();
            let child = &mut registry.get_mut(&fixture.fixture.id).unwrap().child;
            child.kill().unwrap();
            child.wait().unwrap();
            fixture
        }

        pub fn recovery(&self) -> Box<dyn FnOnce() + Send> {
            let id = self.fixture.id.clone();
            let directory = self.fixture.directory.path().to_path_buf();
            let before = self.fixture.requests();
            let held_before = {
                let registry = sessions().lock().unwrap();
                registry[&id].held.as_ref().map(|held| (
                    held.questions.clone(), held.open.clone(), held.pending.clone()
                ))
            };
            Box::new(move || {
                let mut registry = sessions().lock().unwrap();
                let session = registry.get_mut(&id).unwrap();
                assert_eq!(session.ui_requests, before);
                assert_eq!(session.held.as_ref().map(|held| (
                    held.questions.clone(), held.open.clone(), held.pending.clone()
                )), held_before);
                assert!(!directory.join("stdin").exists(), "failed write delivered no stdin");
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "modules::agent_sessions::pi_chat::tests::pi_reply_stdin_recorder", "--ignored"])
                    .env("VERTA_PI_REPLY_TEST_OUTPUT", directory.join("stdin"))
                    .current_dir(&directory)
                    .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
                    .spawn().expect("restore inert Pi recorder");
                session.stdin = child.stdin.take().unwrap();
                session.child = child;
            })
        }

        pub fn new(skip: bool) -> Self {
            let app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .expect("build isolated Pi mock app");
            let fixture = ReplyFixture::new(app.handle(), true);
            Self {
                fixture,
                _app: app,
                mode: if skip {
                    NativeMode::AskSkip
                } else {
                    NativeMode::AskSubmit
                },
            }
        }

        pub fn new_extension(skip: bool) -> Self {
            let app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .expect("build isolated Pi mock app");
            let fixture = ReplyFixture::new(app.handle(), false);
            Self {
                fixture,
                _app: app,
                mode: if skip {
                    NativeMode::ExtensionSkip
                } else {
                    NativeMode::ExtensionSubmit
                },
            }
        }

        pub fn new_extension_stale() -> Self {
            let app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .expect("build isolated Pi mock app");
            let fixture = ReplyFixture::new(app.handle(), false);
            Self {
                fixture,
                _app: app,
                mode: NativeMode::ExtensionStale,
            }
        }

        pub fn new_extension_multi() -> Self {
            let app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .expect("build isolated Pi mock app");
            let fixture = ReplyFixture::new_with_request_ids(
                app.handle(),
                false,
                &["question-request-1", "question-request-2"],
            );
            Self {
                fixture,
                _app: app,
                mode: NativeMode::ExtensionMulti,
            }
        }

        pub fn command(&self) -> &'static str {
            match self.mode {
                NativeMode::AskSubmit | NativeMode::AskSkip => "pi_answer_ask",
                NativeMode::ExtensionSubmit
                | NativeMode::ExtensionSkip
                | NativeMode::ExtensionStale
                | NativeMode::ExtensionMulti => "pi_extension_reply",
            }
        }

        pub fn body(&self) -> Value {
            match self.mode {
                NativeMode::AskSubmit => json!({
                    "sessionId": self.fixture.id,
                    "answers": ["A\nB"],
                }),
                NativeMode::AskSkip => json!({
                    "sessionId": self.fixture.id,
                    "answers": [],
                }),
                NativeMode::ExtensionSubmit => json!({
                    "sessionId": self.fixture.id,
                    "requestId": "question-request",
                    "value": "A\nB",
                    "confirmed": null,
                    "cancelled": false,
                }),
                NativeMode::ExtensionSkip => json!({
                    "sessionId": self.fixture.id,
                    "requestId": "question-request",
                    "value": "A\nB",
                    "confirmed": null,
                    "cancelled": true,
                }),
                NativeMode::ExtensionStale => json!({
                    "sessionId": self.fixture.id,
                    "requestId": "missing",
                    "cancelled": true,
                }),
                NativeMode::ExtensionMulti => json!({
                    "sessionId": self.fixture.id,
                    "requestIds": ["question-request-1", "question-request-2"],
                }),
            }
        }

        pub fn verify(&self) {
            if matches!(self.mode, NativeMode::ExtensionStale) {
                assert_eq!(
                    self.fixture.requests(),
                    HashMap::from([
                        ("question-request".into(), dialog("question-request")),
                        ("unrelated".into(), dialog("unrelated")),
                    ])
                );
                assert!(
                    !self.fixture.directory.path().join("stdin").exists(),
                    "stale Pi extension reply must write nothing to stdin"
                );
                return;
            }
            if matches!(self.mode, NativeMode::ExtensionMulti) {
                assert_eq!(
                    self.fixture.requests(),
                    HashMap::from([("unrelated".into(), dialog("unrelated"))])
                );
                assert_eq!(
                    self.fixture.recorded(),
                    format!(
                        "{}\n{}\n",
                        json!({"type":"extension_ui_response", "id":"question-request-1", "value":"First"}),
                        json!({"type":"extension_ui_response", "id":"question-request-2", "value":"Second"}),
                    )
                );
                return;
            }
            assert_eq!(
                self.fixture.requests(),
                HashMap::from([("unrelated".into(), dialog("unrelated"))])
            );
            assert!(sessions().lock().unwrap()[&self.fixture.id].held.is_none());
            let expected = match self.mode {
                NativeMode::AskSkip | NativeMode::ExtensionSkip => {
                    json!({"type":"extension_ui_response", "id":"question-request", "cancelled":true})
                }
                NativeMode::AskSubmit | NativeMode::ExtensionSubmit => {
                    json!({"type":"extension_ui_response", "id":"question-request", "value":"A\nB"})
                }
                NativeMode::ExtensionStale => unreachable!(),
                NativeMode::ExtensionMulti => unreachable!(),
            };
            assert_eq!(self.fixture.recorded(), format!("{expected}\n"));
        }
    }

    fn reply_invoke(command: &str, body: Value) -> tauri::webview::InvokeRequest {
        tauri::webview::InvokeRequest {
            cmd: command.into(),
            callback: tauri::ipc::CallbackFn(0),
            error: tauri::ipc::CallbackFn(1),
            url: "http://tauri.localhost".parse().unwrap(),
            body: tauri::ipc::InvokeBody::Json(body),
            headers: Default::default(),
            invoke_key: tauri::test::INVOKE_KEY.into(),
        }
    }

    #[test]
    fn pi_reply_dispatcher_routes_camel_case_answers_and_cancellation() {
        #[cfg(windows)]
        let _guard = survivor_test_lock();
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![pi_answer_ask, pi_extension_reply])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        for held in [true, false] {
            for cancelled in [false, true] {
                let fixture = ReplyFixture::new(app.handle(), held);
                let command = if held {
                    "pi_answer_ask"
                } else {
                    "pi_extension_reply"
                };
                let body = if held {
                    json!({"sessionId": fixture.id, "answers": if cancelled { vec![] } else { vec!["A\nB"] }})
                } else {
                    json!({"sessionId": fixture.id, "requestId": "question-request", "value": "A\nB", "confirmed": null, "cancelled": cancelled})
                };
                tauri::test::assert_ipc_response(
                    &webview,
                    reply_invoke(command, body.clone()),
                    Ok::<_, Value>(Value::Null),
                );
                assert_eq!(
                    fixture.requests(),
                    HashMap::from([("unrelated".into(), dialog("unrelated"))])
                );
                assert!(sessions().lock().unwrap()[&fixture.id].held.is_none());
                let expected = if cancelled {
                    json!({"type":"extension_ui_response", "id":"question-request", "cancelled":true})
                } else {
                    json!({"type":"extension_ui_response", "id":"question-request", "value":"A\nB"})
                };
                let output = fixture.recorded();
                assert_eq!(output, format!("{expected}\n"));
                tauri::test::assert_ipc_response(
                    &webview,
                    reply_invoke(command, body),
                    Err::<Value, _>(json!(if held {
                        "there is no held question for this session"
                    } else {
                        "the Pi extension request is no longer pending"
                    })),
                );
                assert_eq!(
                    fixture.requests(),
                    HashMap::from([("unrelated".into(), dialog("unrelated"))])
                );
                assert_eq!(fixture.recorded(), output);
            }
        }
    }

    #[test]
    fn pi_reply_dispatcher_errors_preserve_pending_requests_and_write_nothing() {
        #[cfg(windows)]
        let _guard = survivor_test_lock();
        let app = tauri::test::mock_builder()
            .invoke_handler(tauri::generate_handler![pi_answer_ask, pi_extension_reply])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let fixture = ReplyFixture::new(app.handle(), true);
        let before = fixture.requests();
        for (command, body, error) in [
            (
                "pi_extension_reply",
                json!({"sessionId": fixture.id, "requestId": "missing", "cancelled": true}),
                "the Pi extension request is no longer pending",
            ),
            (
                "pi_extension_reply",
                json!({"sessionId": fixture.id, "requestId": "question-request", "cancelled": false}),
                "a value is required",
            ),
        ] {
            tauri::test::assert_ipc_response(
                &webview,
                reply_invoke(command, body),
                Err::<Value, _>(json!(error)),
            );
            assert_eq!(fixture.requests(), before);
        }
        for (command, body) in [
            (
                "pi_answer_ask",
                json!({"sessionId": fixture.id, "answers": [7]}),
            ),
            (
                "pi_answer_ask",
                json!({"session_id": fixture.id, "answers": []}),
            ),
            (
                "pi_extension_reply",
                json!({"sessionId": fixture.id, "requestId": "question-request", "cancelled": "true"}),
            ),
            (
                "pi_extension_reply",
                json!({"sessionId": fixture.id, "request_id": "question-request", "cancelled": true}),
            ),
        ] {
            assert!(tauri::test::get_ipc_response(&webview, reply_invoke(command, body)).is_err());
            assert_eq!(fixture.requests(), before);
            let registry = sessions().lock().unwrap();
            let held = registry[&fixture.id].held.as_ref().unwrap();
            assert_eq!(held.open.as_ref().unwrap().0, "question-request");
            assert!(held.pending.is_empty());
        }
        assert!(!fixture.directory.path().join("stdin").exists());
        // A valid reply after all errors proves neither the held request nor its writer was lost.
        tauri::test::assert_ipc_response(
            &webview,
            reply_invoke(
                "pi_answer_ask",
                json!({"sessionId": fixture.id, "answers": []}),
            ),
            Ok::<_, Value>(Value::Null),
        );
        assert_eq!(
            written(fixture.recorded().as_bytes()),
            vec![
                json!({"type":"extension_ui_response", "id":"question-request", "cancelled":true})
            ]
        );
    }

    fn two_held_questions() -> Option<HeldAsk> {
        Some(HeldAsk {
            questions: vec![json!({}), json!({})],
            open: None,
            pending: vec![],
        })
    }

    fn dialog(id: &str) -> Value {
        json!({ "id": id, "method": "select", "type": "extension_ui_request" })
    }

    fn written(bytes: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn held_skip_before_or_after_dialog_cancels_once_and_leaves_next_dialog_independent() {
        for early in [true, false] {
            let mut held = two_held_questions();
            let mut requests = HashMap::new();
            let mut output = Vec::new();
            if !early {
                assert!(
                    held_dialog(&mut held, &mut requests, &mut output, &dialog("first")).unwrap()
                );
            }
            reply_held(&mut held, &mut requests, &mut output, vec![]).unwrap();
            if early {
                assert!(
                    held_dialog(&mut held, &mut requests, &mut output, &dialog("first")).unwrap()
                );
            }
            assert!(held.is_none());
            assert!(requests.is_empty());
            assert_eq!(
                written(&output),
                vec![json!({ "type": "extension_ui_response", "id": "first", "cancelled": true })]
            );
            assert!(!held_dialog(
                &mut held,
                &mut requests,
                &mut output,
                &dialog("independent")
            )
            .unwrap());
            assert_eq!(written(&output).len(), 1);
        }
    }

    #[test]
    fn held_answers_reach_each_dialog_in_order_before_or_after_first_dialog() {
        for early in [true, false] {
            let mut held = two_held_questions();
            let mut requests = HashMap::new();
            let mut output = Vec::new();
            if !early {
                held_dialog(&mut held, &mut requests, &mut output, &dialog("one")).unwrap();
            }
            reply_held(
                &mut held,
                &mut requests,
                &mut output,
                vec!["A".into(), "B".into()],
            )
            .unwrap();
            if early {
                held_dialog(&mut held, &mut requests, &mut output, &dialog("one")).unwrap();
            }
            held_dialog(&mut held, &mut requests, &mut output, &dialog("two")).unwrap();
            assert!(held.is_none());
            assert!(requests.is_empty());
            assert_eq!(
                written(&output),
                vec![
                    json!({ "type": "extension_ui_response", "id": "one", "value": "A" }),
                    json!({ "type": "extension_ui_response", "id": "two", "value": "B" }),
                ]
            );
        }
    }

    #[test]
    fn failed_held_reply_keeps_the_open_dialog_and_pending_answer() {
        for early in [true, false] {
            let mut held = two_held_questions();
            let mut requests = HashMap::new();
            let mut output = Vec::new();
            if !early {
                held_dialog(&mut held, &mut requests, &mut output, &dialog("one")).unwrap();
            }
            let mut broken = std::io::Cursor::new([0u8; 0]);
            if early {
                reply_held(&mut held, &mut requests, &mut output, vec![]).unwrap();
                assert!(
                    held_dialog(&mut held, &mut requests, &mut broken, &dialog("one")).is_err()
                );
                assert_eq!(held.as_ref().unwrap().pending, vec![None]);
                assert_eq!(
                    held.as_ref()
                        .unwrap()
                        .open
                        .as_ref()
                        .map(|(id, _)| id.as_str()),
                    Some("one")
                );
                assert!(requests.contains_key("one"));
            } else {
                assert!(reply_held(&mut held, &mut requests, &mut broken, vec![]).is_err());
                assert_eq!(
                    held.as_ref()
                        .unwrap()
                        .open
                        .as_ref()
                        .map(|(id, _)| id.as_str()),
                    Some("one")
                );
                assert!(requests.contains_key("one"));
            }
            reply_held(&mut held, &mut requests, &mut output, vec![]).unwrap();
            assert!(held.is_none());
            assert!(requests.is_empty());
            assert_eq!(
                written(&output),
                vec![json!({ "type": "extension_ui_response", "id": "one", "cancelled": true })]
            );
        }
    }

    #[test]
    fn empty_held_answer_is_a_cancellation_response() {
        let response = answer_dialog("dialog-1", "select", Some(""));
        assert_eq!(
            response,
            json!({
                "type": "extension_ui_response",
                "id": "dialog-1",
                "cancelled": true,
            }),
            "a skipped Pi question must be cancelled, not answered with an empty value"
        );
    }

    #[test]
    fn only_a_prompt_may_go_unanswered() {
        // Pi defers a prompt that lands while it announces `agent_settled`, and the replay never
        // answers the command. Every other command has to answer, or a broken one reads as success.
        assert!(takes_silence("prompt"));
        assert!(!takes_silence("set_model"));
        assert!(!takes_silence("get_state"));
        assert!(!takes_silence("abort"));
    }

    #[test]
    fn a_recall_holds_the_session_until_the_rewrite_is_done() {
        let gate = gate_for("gate-test-rewrite");
        let held = gate.write();
        let (started, started_rx) = std::sync::mpsc::channel();
        let (read_done, read_rx) = std::sync::mpsc::channel();
        let reader_gate = Arc::clone(&gate);
        let reader = std::thread::spawn(move || {
            started.send(()).expect("reader started");
            let _read = reader_gate.read();
            read_done.send(()).expect("reader done");
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reader started");
        assert!(
            read_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "a state or send reached pi while the rewrite was held"
        );
        drop(held);
        read_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reader released after the rewrite");
        reader.join().expect("reader thread");
    }

    #[test]
    fn a_recall_runs_before_a_waiting_ensure_can_start_pi_again() {
        let gate = gate_for("gate-test-with-recall");
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            with_recall("gate-test-with-recall", || {
                entered.send(()).expect("recall entered");
                release_rx.recv().expect("recall released");
                Ok::<_, String>(7)
            })
        });
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("recall started");
        let (read_done, read_rx) = std::sync::mpsc::channel();
        let reader_gate = Arc::clone(&gate);
        let reader = std::thread::spawn(move || {
            let _read = reader_gate.read();
            read_done.send(()).expect("reader done");
        });
        assert!(
            read_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "ensure got past a recall that was still rewriting"
        );
        release.send(()).expect("release recall");
        assert_eq!(writer.join().expect("recall thread"), Ok(7));
        read_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reader after recall");
        reader.join().expect("reader thread");
    }

    #[test]
    fn a_closed_process_is_reported_not_running_without_being_restarted() {
        let state = state_from_answer(Err(CLOSED_BEFORE_ANSWER.into()), false)
            .expect("a closed process is a state");
        assert!(!state.running);
        assert!(!state.is_streaming);
        assert!(state.model.is_none());
        assert!(closed_by_us(EXITED_BEFORE_ANSWER));
        // Only the exact reasons count: a command that merely mentions one is a real failure.
        assert!(state_from_answer(Err(format!("{CLOSED_BEFORE_ANSWER}: detail")), false).is_err());
    }

    /// The survivor map and the registry are process-global; the tests that touch them take turns.
    #[cfg(windows)]
    static SURVIVOR_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[cfg(windows)]
    fn survivor_test_lock() -> std::sync::MutexGuard<'static, ()> {
        SURVIVOR_TEST_LOCK.lock().expect("survivor test lock")
    }

    /// A harmless child this test owns, killed when it goes out of scope.
    #[cfg(windows)]
    struct IdleChild(Option<std::process::Child>);

    #[cfg(windows)]
    impl IdleChild {
        fn spawn() -> Self {
            let mut command = Command::new("ping");
            command
                .args(["-n", "30", "127.0.0.1"])
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            crate::modules::proc::hide_console(&mut command);
            Self(Some(command.spawn().expect("spawn idle child")))
        }

        fn pid(&self) -> u32 {
            self.0.as_ref().expect("child").id()
        }

        fn into_child(mut self) -> std::process::Child {
            self.0.take().expect("child")
        }
    }

    #[cfg(windows)]
    impl Drop for IdleChild {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[cfg(windows)]
    fn exited_child() -> std::process::Child {
        let mut command = Command::new("cmd");
        command
            .args(["/C", "exit", "0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::modules::proc::hide_console(&mut command);
        let mut child = command.spawn().expect("spawn exited child");
        child.wait().expect("reap exited child");
        child
    }

    #[test]
    fn a_known_shim_refuses_an_unreadable_or_empty_table() {
        assert!(wrapper_children::<u32>(
            LaunchKind::Wrapped,
            Err("process table unavailable".into())
        )
        .is_err());
        assert!(wrapper_children::<u32>(LaunchKind::Wrapped, Ok(Vec::new())).is_err());
        assert_eq!(
            wrapper_children(LaunchKind::Wrapped, Ok(vec![7])).expect("one child"),
            vec![7]
        );
        // A direct launch never consults the table at all.
        assert!(
            wrapper_children::<u32>(LaunchKind::Direct, Err("this must not be read".into()))
                .expect("direct close")
                .is_empty()
        );
    }

    #[test]
    fn managed_pi_cmd_uses_node_launcher_directly_so_cli_is_the_owned_wrapper_child() {
        let root = tempfile::tempdir().unwrap();
        let shim = root.path().join("pi.cmd");
        let launcher = root.path().join("pi-launcher.js");
        let node = root.path().join("node.exe");
        std::fs::write(&shim, "@ECHO off\r\nnode pi-launcher.js %*\r\n").unwrap();
        std::fs::write(&launcher, "process.exit(0);\n").unwrap();

        let plan = launch_plan(&shim, Some(&node)).unwrap();
        assert_eq!(plan.executable, node);
        assert_eq!(plan.prefix_args, vec![launcher.into_os_string()]);
        assert!(!plan.via_cmd);
        assert_eq!(plan.kind, LaunchKind::Wrapped);
    }

    #[test]
    fn ordinary_cmd_and_native_programs_keep_their_existing_launch_modes() {
        let root = tempfile::tempdir().unwrap();
        let shim = root.path().join("ordinary.cmd");
        let native = root.path().join("pi.exe");
        std::fs::write(&shim, "@ECHO off\r\n").unwrap();
        let cmd_plan = launch_plan(&shim, None).unwrap();
        assert_eq!(cmd_plan.executable, shim);
        assert!(cmd_plan.via_cmd);
        assert_eq!(cmd_plan.kind, LaunchKind::Wrapped);

        let native_plan = launch_plan(&native, None).unwrap();
        assert_eq!(native_plan.executable, native);
        assert!(!native_plan.via_cmd);
        assert_eq!(native_plan.kind, LaunchKind::Direct);
    }

    struct Input<'a>(&'a std::cell::Cell<bool>);

    impl Drop for Input<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    #[test]
    fn wave_a_failed_shim_capture_retains_stdin_and_retry_only_stops_pi() {
        let open = std::cell::Cell::new(true);
        let mut owner = Survivor {
            child: 7,
            launch: LaunchKind::Wrapped,
            stdin: Some(Input(&open)),
            children: None,
        };
        for result in [Err("table".into()), Ok(vec![])] {
            assert!(owner.capture_before_wait(false, |_, _| result).is_err());
            assert!(open.get(), "failed close must own unreleased stdin");
        }
        owner
            .capture_before_wait(false, |_, direct| {
                assert!(open.get());
                Ok(if direct {
                    vec!["pi"]
                } else {
                    vec!["pi", "background shell"]
                })
            })
            .unwrap();
        assert!(!open.get());
        owner
            .capture_before_wait(false, |_, _| panic!("never reopen a verified handle"))
            .unwrap();
        let stopped = std::cell::RefCell::new(Vec::new());
        assert!(owner
            .stop_children(|child| {
                stopped.borrow_mut().push(*child);
                Ok(())
            })
            .is_empty());
        assert_eq!(*stopped.borrow(), vec!["pi"]);
    }

    #[test]
    fn wave_a_exit_captures_before_releasing_normal_or_failed_owner() {
        for retry in [false, true] {
            let open = std::cell::Cell::new(true);
            let mut owner = Survivor {
                child: 7,
                launch: LaunchKind::Wrapped,
                stdin: Some(Input(&open)),
                children: None,
            };
            if retry {
                assert!(owner
                    .capture_before_wait(false, |_, _| Err("table".into()))
                    .is_err());
            }
            owner
                .capture_before_wait(true, |_, direct| {
                    assert!(open.get(), "exit capture lost stdin");
                    assert!(!direct);
                    Ok(vec![8, 9])
                })
                .unwrap();
            assert!(!open.get());
            assert_eq!(owner.children, Some(vec![8, 9]));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_close_keeps_the_child_for_the_next_start_to_refuse() {
        let _guard = survivor_test_lock();
        let child = IdleChild::spawn();
        let pid = child.pid();
        let mut survivor = Survivor {
            child: child.into_child(),
            stdin: None,
            children: None,
            launch: LaunchKind::Wrapped,
        };
        let error = survivor
            .capture_before_wait(false, |_, _| Err("process table unavailable".into()))
            .expect_err("a shim with an unreadable table cannot be verified stopped");
        assert!(error.contains("process table"), "{error}");
        assert_eq!(survivor.child.id(), pid);
        assert!(survivor.children.is_none());
        survivors()
            .lock()
            .expect("pi survivors")
            .insert("failed-close-test".into(), survivor);

        assert!(ensure_no_survivor("failed-close-test").is_err());
        let survivor = survivors()
            .lock()
            .expect("pi survivors")
            .remove("failed-close-test")
            .expect("retained survivor");
        let mut child = survivor.child;
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(windows)]
    #[test]
    fn a_verified_dead_survivor_is_cleared_before_the_next_start() {
        let _guard = survivor_test_lock();
        let child = exited_child();
        survivors().lock().expect("pi survivors").insert(
            "gone-survivor".into(),
            Survivor {
                child,
                stdin: None,
                launch: LaunchKind::Direct,
                children: Some(Vec::new()),
            },
        );
        assert!(ensure_no_survivor("gone-survivor").is_ok());
        assert!(survivors()
            .lock()
            .expect("pi survivors")
            .get("gone-survivor")
            .is_none());
    }

    #[cfg(windows)]
    #[test]
    fn an_unverified_shim_survivor_blocks_the_next_start() {
        let _guard = survivor_test_lock();
        let child = exited_child();
        survivors().lock().expect("pi survivors").insert(
            "unknown-survivor".into(),
            Survivor {
                child,
                stdin: None,
                launch: LaunchKind::Wrapped,
                children: None,
            },
        );
        assert!(ensure_no_survivor("unknown-survivor").is_err());
        assert!(survivors()
            .lock()
            .expect("pi survivors")
            .remove("unknown-survivor")
            .is_some());
    }

    #[cfg(windows)]
    #[test]
    fn a_live_shim_child_keeps_the_survivor_unverified() {
        let _guard = survivor_test_lock();
        let live = IdleChild::spawn();
        let child = exited_child();
        survivors().lock().expect("pi survivors").insert(
            "live-child-survivor".into(),
            Survivor {
                child,
                stdin: None,
                launch: LaunchKind::Wrapped,
                children: Some(vec![super::super::procs::test_child_handle(
                    live.0.as_ref().unwrap(),
                )]),
            },
        );
        assert!(ensure_no_survivor("live-child-survivor").is_err());
        assert!(survivors()
            .lock()
            .expect("pi survivors")
            .remove("live-child-survivor")
            .is_some());
    }

    #[cfg(windows)]
    #[test]
    fn kill_all_takes_a_survivor_it_still_owns() {
        let _guard = survivor_test_lock();
        let child = IdleChild::spawn();
        let pid = child.pid();
        survivors().lock().expect("pi survivors").insert(
            "kill-all-survivor".into(),
            Survivor {
                child: child.into_child(),
                stdin: None,
                launch: LaunchKind::Direct,
                children: Some(Vec::new()),
            },
        );
        Lifecycle::default().shutdown(drain_owners);
        assert!(survivors()
            .lock()
            .expect("pi survivors")
            .get("kill-all-survivor")
            .is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if !super::super::procs::running(pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("survivor {pid} survived kill_all");
    }

    #[test]
    fn a_late_reader_only_removes_its_own_generation() {
        assert!(reader_matches(Some(4), 4));
        assert!(!reader_matches(Some(5), 4));
        assert!(!reader_matches(None, 4));
    }

    #[test]
    fn wave_a_eof_alone_does_not_prove_the_writer_exited() {
        assert!(!eof_proves_exit(LaunchKind::Direct, false));
        assert!(!eof_proves_exit(LaunchKind::Wrapped, true));
        assert!(eof_proves_exit(LaunchKind::Direct, true));
    }

    #[test]
    fn wave_a_queued_requests_cannot_ensure_after_close_but_recall_can_refresh() {
        let gate = gate_for("delayed-request");
        let state = gate.epoch();
        let send = gate.epoch();
        drop(gate_for("delayed-request").close());
        assert!(gate.queued(state).is_err());
        assert!(gate.queued(send).is_err());
        let fresh = gate.epoch();
        assert!(gate.queued(fresh).is_ok());
        with_recall("delayed-request", || Ok(())).unwrap();
        assert!(gate.queued(fresh).is_ok());
    }

    #[test]
    fn wave_a_every_pi_writer_waits_for_recall_and_old_epochs_stay_closed() {
        let gate = gate_for("all-writers-recall");
        let queued_epoch = gate.epoch();
        let held = gate.write();
        let (started, started_rx) = std::sync::mpsc::channel();
        let (finished, finished_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            started.send(()).unwrap();
            let accepted = queued_writer("all-writers-recall", queued_epoch, || Ok(())).is_ok();
            finished.send(accepted).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(
            finished_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err(),
            "Pi writer crossed an active recall"
        );
        drop(held);
        assert!(
            finished_rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "recall refresh should admit a newly queued operation"
        );
        writer.join().unwrap();

        let stale_epoch = gate.epoch();
        drop(gate.close());
        let touched = std::sync::atomic::AtomicBool::new(false);
        assert!(
            queued_writer("all-writers-recall", stale_epoch, || {
                touched.store(true, Ordering::Release);
                Ok(())
            })
            .is_err(),
            "every stale writer must stay closed after pane close"
        );
        assert!(
            !touched.load(Ordering::Acquire),
            "closed pane writer reached its RPC operation"
        );
        assert!(
            gate.queued(gate.epoch()).is_ok(),
            "a fresh pane reopen may start a new Pi process"
        );
    }

    #[test]
    fn wave_a_shutdown_waits_for_inflight_close_and_excludes_new_work() {
        let life = Lifecycle::default();
        let saved = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let close = life.enter().unwrap();
            let shutdown = scope.spawn(|| life.shutdown(|| assert!(saved.load(Ordering::Acquire))));
            while !life.stopping.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            saved.store(true, Ordering::Release);
            drop(close);
            shutdown.join().unwrap();
            assert!(life.enter().is_err());
        });
    }
}
