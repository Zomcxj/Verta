//! zcode's live runtime: one `zcode.cjs app-server --stdio` child per attached tab.
//!
//! The wire is newline-delimited JSON on stdio, line by line: a request carries `id` and `method`,
//! a response `id` alone, a notification `method` alone, and a server-to-client request both. The
//! server validates each line strictly and does not accept a `jsonrpc` member, so the frames written
//! here never carry one.
//!
//! Everything the pane is shown comes from the V4 conversation topic. Subscribing asks for one
//! topic (`conversation/<sessionId>`) and the server answers with an ACK only; the snapshot and
//! every later change arrive as `v4/conversation/frame` notifications, each a wire frame that is
//! either `complete` or a `fragment` of one. A frame's payload is a snapshot (a whole view) or a
//! list of deltas (row appends/upserts/removals, text appends and key-level state patches).
//!
//! Writes go through `v4/command`: one envelope with a stable `commandId`, the session it is for,
//! the command type and its payload. The ACK reports the command's verdict, not the resulting
//! state: state arrives on the topic like everything else.
//!
//! Nothing here reads zcode's credentials or provider configuration. The child reads its own
//! `~/.zcode` store; this process only points it at the bundled provider template and the program
//! it is launched from.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};

use super::chat_service::{ContextUsage, PermissionRequest};
use super::conversation::Block;

/// How much of one line is accepted; the sender's own limit is 16 MiB per logical frame, and a
/// fragment's base64 makes that a little larger on the wire.
const MAX_LINE: usize = 24 * 1024 * 1024;
/// How much of one block's text reaches the pane.
const MAX_TEXT: usize = 32_000;
/// How much of one tool result reaches the pane.
const MAX_TOOL: usize = 16_000;
/// The stderr tail kept beside the stderr thread, for the exit event.
const STDERR_TAIL: usize = 40;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// The client identity this pane uses on its single stdio connection.
const CLIENT_ID: &str = "verta";
/// The mode a desktop client registers with: continuous delivery, no phone replay semantics.
const CLIENT_MODE: &str = "desktop-continuous";
/// The connection this child belongs to; one child is one tab, so the name need only be stable.
const CONNECTION_ID: &str = "verta-1";

// ---------------------------------------------------------------------------
// Launch
// ---------------------------------------------------------------------------

/// One way to start zcode: the node interpreter, the agent bundle, the bundled provider template
/// and the working directory.
#[derive(Debug, Clone, PartialEq)]
struct Launch {
    application: PathBuf,
    command_line: String,
    bundled_provider: PathBuf,
    provider_dir: PathBuf,
}

/// The launch plan for this machine, or a sentence saying there is none.
///
/// zcode ships inside its desktop app (`%LOCALAPPDATA%\Programs\ZCode\resources\glm\zcode.cjs`) and
/// is not on PATH. The child is an ordinary node script; the same interpreter that runs this app's
/// build tools runs it. `ZCODE_AGENT_WORKDIR` is honoured the way zcode's own launcher honours it.
fn launch_plan() -> Result<Launch, String> {
    let node = which::which("node")
        .map_err(|_| "找不到 node：zcode 的 app-server 由 node 运行它的入口脚本".to_string())?;
    let resources = zcode_resources();
    let bundle = resources
        .as_ref()
        .map(|dir| dir.join("glm").join("zcode.cjs"))
        .filter(|path| path.is_file());
    let bundle = bundle.ok_or_else(|| {
        "找不到 zcode 的运行入口：%LOCALAPPDATA%\\Programs\\ZCode\\resources\\glm\\zcode.cjs 不在"
            .to_string()
    })?;
    let provider_dir = resources
        .as_ref()
        .map(|dir| dir.join("config").join("provider"))
        .unwrap_or_default();
    let bundled_provider = provider_dir.join("zcode-builtin.json");
    if !bundled_provider.is_file() {
        return Err(format!(
            "找不到 zcode 的内置 provider 模板：{}",
            bundled_provider.display()
        ));
    }
    Ok(Launch {
        command_line: format!(
            "\"{}\" \"{}\" app-server --stdio",
            node.display(),
            bundle.display()
        ),
        application: node,
        bundled_provider,
        provider_dir,
    })
}

/// Where zcode's Electron resources live on this machine.
fn zcode_resources() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ZCODE_AGENT_WORKDIR") {
        let path = PathBuf::from(dir);
        if path.join("glm").join("zcode.cjs").is_file() {
            return Some(path);
        }
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let path = local
        .join("Programs")
        .join("ZCode")
        .join("resources");
    path.join("glm").join("zcode.cjs").is_file().then_some(path)
}

/// The session's recorded cwd when it is a directory this process can start in, else the temp
/// directory: a child that cannot chdir must still start, because the workspace travels in the
/// subscribe envelope.
fn usable_cwd(cwd: &str) -> PathBuf {
    let path = PathBuf::from(cwd);
    if path.is_dir() {
        return path;
    }
    std::env::temp_dir()
}

// ---------------------------------------------------------------------------
// The wire
// ---------------------------------------------------------------------------

/// One classified line from the child.
#[derive(Debug)]
enum Routed {
    Response {
        id: String,
        result: Result<Value, String>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Ignored,
}

/// The pure half of the transport: the framing rules and the id counter.
#[derive(Default)]
struct Codec {
    next_id: u64,
    /// Fragment frames in flight, by `logicalFrameId`, until every piece has arrived.
    pending_fragments: HashMap<String, PendingFragments>,
}

/// The pieces of one logical frame that was sent split.
struct PendingFragments {
    frames: Vec<Option<Vec<u8>>>,
    total_bytes: usize,
    checksum: String,
    received: usize,
}

impl Codec {
    /// One stdout line, classified. A malformed line or one that is not an object is ignored.
    fn read_line(&mut self, line: &str) -> Routed {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            return Routed::Ignored;
        };
        let Some(object) = value.as_object() else {
            return Routed::Ignored;
        };
        let id = object.get("id").cloned();
        let method = object
            .get("method")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (id, method) {
            (Some(id), Some(method)) => Routed::ServerRequest {
                id,
                method,
                params: object.get("params").cloned().unwrap_or(Value::Null),
            },
            (Some(id), None) => {
                let result = match object.get("error") {
                    Some(error) => Err(error_message(error)),
                    None => Ok(object.get("result").cloned().unwrap_or(Value::Null)),
                };
                Routed::Response {
                    id: id_string(&id),
                    result,
                }
            }
            (None, Some(method)) => Routed::Notification {
                method,
                params: object.get("params").cloned().unwrap_or(Value::Null),
            },
            (None, None) => Routed::Ignored,
        }
    }

    /// The id of the next request this process sends.
    fn next_id(&mut self) -> String {
        self.next_id += 1;
        format!("zcode_{}", self.next_id)
    }
}

/// A JSON-RPC id as the string the pending map is keyed by.
fn id_string(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A `-32603` message as the server wrote it, which is the text the pane shows verbatim.
fn error_message(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("zcode 报了一个没有说明的错误");
    match error.get("code").and_then(Value::as_i64) {
        Some(code) => format!("{message}（{code}）"),
        None => message.to_string(),
    }
}

/// One text run, clamped the way the rest of the pane clamps it.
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

// ---------------------------------------------------------------------------
// Wire frames: complete or fragment assembly
// ---------------------------------------------------------------------------

/// One logical topic frame after its pieces (if any) have been put back together.
struct TopicFrame {
    payload: FramePayload,
}

/// What a topic frame carries: a whole snapshot or a list of deltas.
enum FramePayload {
    Snapshot(Value),
    Deltas(Vec<Value>),
}

/// Read one `v4/conversation/frame` notification's params, reassembling fragments.
///
/// A `complete` frame carries its `frame` inline. A `fragment` carries a numbered piece of a
/// logical frame's UTF-8 JSON bytes; the frame is reassembled here and only returned once every
/// piece has arrived and the bytes match the checksum the first piece named. A piece that cannot
/// be decoded, or a checksum that disagrees, drops the partial frame rather than handing the
/// caller a frame that is not the one that was sent.
fn read_topic_frame(codec: &mut Codec, params: &Value) -> Option<TopicFrame> {
    let kind = params.get("kind").and_then(Value::as_str)?;
    match kind {
        "complete" => {
            let frame = params.get("frame")?.clone();
            frame_payload(&frame)
        }
        "fragment" => {
            let logical = params.get("logicalFrameId").and_then(Value::as_str)?.to_string();
            let index = params.get("fragmentIndex").and_then(Value::as_u64)? as usize;
            let count = params.get("fragmentCount").and_then(Value::as_u64)? as usize;
            if count == 0 || index >= count {
                return None;
            }
            let data = params.get("dataBase64").and_then(Value::as_str)?;
            let bytes = decode_base64(data)?;
            let checksum = params
                .get("checksum")
                .and_then(|value| value.get("value"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let pending = codec.pending_fragments.entry(logical.clone()).or_insert_with(|| {
                PendingFragments {
                    frames: vec![None; count],
                    total_bytes: 0,
                    checksum: checksum.clone(),
                    received: 0,
                }
            });
            if pending.frames.len() != count {
                return None;
            }
            if pending.frames[index].is_none() {
                pending.total_bytes += bytes.len();
                pending.frames[index] = Some(bytes);
                pending.received += 1;
            }
            if pending.received < count {
                return None;
            }
            let pending = codec.pending_fragments.remove(&logical)?;
            let mut all = Vec::with_capacity(pending.total_bytes);
            for piece in pending.frames.iter().flatten() {
                all.extend_from_slice(piece);
            }
            if !checksum.is_empty() && format!("{:08x}", crc32(&all)) != pending.checksum {
                return None;
            }
            let frame: Value = serde_json::from_slice(&all).ok()?;
            frame_payload(&frame)
        }
        _ => None,
    }
}

/// The payload of one logical frame: `{kind: "snapshot", snapshot}` or `{kind: "deltas", deltas}`.
fn frame_payload(frame: &Value) -> Option<TopicFrame> {
    let payload = frame.get("payload")?;
    match payload.get("kind").and_then(Value::as_str)? {
        "snapshot" => Some(TopicFrame {
            payload: FramePayload::Snapshot(payload.get("snapshot")?.clone()),
        }),
        "deltas" => Some(TopicFrame {
            payload: FramePayload::Deltas(
                payload
                    .get("deltas")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
            ),
        }),
        _ => None,
    }
}

/// The standard base64 alphabet, decoded into bytes. None on anything that is not base64.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut buffer: u32 = 0;
    let mut bits = 0u8;
    for &byte in bytes {
        if byte == b'=' {
            break;
        }
        if byte.is_ascii_whitespace() {
            continue;
        }
        let digit = value(byte)?;
        buffer = (buffer << 6) | u32::from(digit);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// CRC-32 (IEEE), the checksum a fragment names.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = if crc & 1 == 1 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Reading the store: ownership and shape
// ---------------------------------------------------------------------------

/// Whether another process holds a runtime on this session.
///
/// zcode records its own runtime ownership in `session_runtime_presence`: one row per session and
/// owner, carrying the process id that holds it. A row whose process is gone is left behind by a
/// crash and does not count. A session with a live owner is refused for attaching and sending;
/// its history is still readable.
fn runtime_owner_alive(db: &Path, session_id: &str) -> Result<bool, String> {
    if !db.is_file() {
        return Ok(false);
    }
    let conn = super::zcode::open_read_only(db)?;
    let mut statement = conn
        .prepare("select process_id from session_runtime_presence where session_id = ?")
        .map_err(|error| format!("无法读取 zcode 的会话占用记录：{error}"))?;
    let rows = statement
        .query_map([session_id], |row| row.get::<_, i64>(0))
        .map_err(|error| format!("无法读取 zcode 的会话占用记录：{error}"))?;
    for row in rows.flatten() {
        if process_alive(row) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a process id names a process this machine can still see.
#[cfg(windows)]
fn process_alive(pid: i64) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    if pid <= 0 {
        return false;
    }
    // SAFETY: OpenProcess only queries the process; a null handle is a failed query, not a leak.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid as u32) };
    if handle.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: the handle was just opened and is closed right after the query.
    unsafe {
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

#[cfg(not(windows))]
fn process_alive(pid: i64) -> bool {
    pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
}

/// What the store says about one session before a runtime is attached to it.
struct StoredSession {
    directory: String,
    task_type: String,
    parent_id: Option<String>,
}

/// Read one session's row. None when the session is not in the store.
fn stored_session(db: &Path, session_id: &str) -> Result<Option<StoredSession>, String> {
    if !db.is_file() {
        return Ok(None);
    }
    let conn = super::zcode::open_read_only(db)?;
    let mut statement = conn
        .prepare(
            "select directory, task_type, parent_id from session \
              where id = ? and time_deleted is null",
        )
        .map_err(|error| format!("无法读取 zcode 的会话：{error}"))?;
    let row = statement
        .query_row([session_id], |row| {
            Ok(StoredSession {
                directory: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                task_type: row
                    .get::<_, Option<String>>(1)?
                    .unwrap_or_else(|| "interactive".to_string()),
                parent_id: row.get::<_, Option<String>>(2)?,
            })
        })
        .ok();
    Ok(row)
}

/// Whether the store marks a session as a subagent's.
fn is_subagent(session: &StoredSession) -> bool {
    session.parent_id.is_some()
        || (session.task_type != "interactive" && !session.task_type.is_empty())
}

// ---------------------------------------------------------------------------
// The live session
// ---------------------------------------------------------------------------

/// One attachment point in the pane, as the protocol carries it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZcodeEvent {
    pub session_id: String,
    /// Blocks the record settles. A tool result settles the call's own block, by its id.
    pub blocks: Vec<Block>,
    /// `Some` when the whole-agent status changed.
    pub running: Option<bool>,
    /// A card the pane must show, or the id of one the runtime withdrew.
    pub card: Option<PermissionRequest>,
    pub withdrawn: Option<String>,
}

/// The exit notice: the process is gone, and this is what it said last.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZcodeExit {
    pub session_id: String,
    pub stderr_tail: Vec<String>,
    /// True when this app closed it on purpose (stop or close), which is not a failure.
    pub expected: bool,
}

/// What the pane draws about one tab's runtime.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZcodeState {
    pub installed: bool,
    pub running: bool,
    pub ready: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context_usage: Option<ContextUsage>,
    pub pending: Vec<PermissionRequest>,
    pub error: Option<String>,
    /// Why this session cannot be sent to, when it cannot be: a subagent (its runtime is the
    /// parent's) or a session another process holds. The pane greys the composer with this.
    pub refusal: Option<String>,
}

/// The waiters of the requests this process has sent, by request id.
type Pending = Arc<Mutex<HashMap<String, mpsc::Sender<Result<Value, String>>>>>;

type Shared = Arc<Mutex<Session>>;

/// One tab's runtime.
struct Session {
    app: Option<AppHandle>,
    session_id: String,
    /// `None` in tests: a pure state-machine test has no process behind it.
    child: Option<Arc<Mutex<crate::modules::proc::job::JobProcess>>>,
    writer: Option<mpsc::Sender<Value>>,
    codec: Arc<Mutex<Codec>>,
    pending: Pending,
    /// The topic subscription this tab holds, once the subscribe ACK named it.
    subscription: Option<String>,
    /// The `logEpoch` the subscription returned; the CAS watermark for resync needs both.
    log_epoch: Option<String>,
    /// The workspace this session belongs to, as the envelope and subscribe carry it.
    workspace: Option<Value>,
    ready: bool,
    running: bool,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    context: Option<ContextUsage>,
    /// The cards the pane is showing, by interaction id. The payload is what `resolveInteraction`
    /// answers, so the option ids stay attached to the card that raised them.
    pending_cards: HashMap<String, PermissionRequest>,
    /// The blocks the pane has been told about, by id, so a row upsert can replace its own.
    blocks: HashMap<String, Block>,
    /// Set once this session is being closed on purpose, so its exit is not an error.
    closing: bool,
    error: Option<String>,
    /// A test-only mailbox: when set, events go here instead of through the application handle.
    #[cfg(test)]
    events: Option<mpsc::Sender<ZcodeEvent>>,
}

impl Session {
    fn connected(&self) -> Result<mpsc::Sender<Value>, String> {
        self.writer
            .clone()
            .ok_or_else(|| "zcode 已经关闭，需要重新连接".to_string())
    }
}

fn sessions() -> &'static Mutex<HashMap<String, Shared>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, Shared>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn start_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Whether this handle is still the one the registry holds.
fn current(session: &Shared) -> bool {
    let session_id = session.lock().expect("zcode session").session_id.clone();
    let registry = sessions().lock().expect("zcode sessions");
    match registry.get(&session_id) {
        Some(entry) => Arc::ptr_eq(entry, session),
        None => true,
    }
}

/// Start one child and wire its pipes: a writer thread, a reader thread and a stderr thread.
fn start_session(app: Option<AppHandle>, session_id: &str, cwd: &str) -> Result<Shared, String> {
    let launch = launch_plan()?;
    let directory = usable_cwd(cwd);
    // The child reads its own `~/.zcode` provider configuration; only the bundled template is
    // pointed at the install, because a node-start `app-server` has no Electron resource lookup.
    let env = [
        (
            OsString::from("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE"),
            launch.bundled_provider.as_os_str().to_os_string(),
        ),
        (
            OsString::from("ZCODE_BUILTIN_PROVIDER_BUNDLED_CONFIG_FILE"),
            launch.bundled_provider.as_os_str().to_os_string(),
        ),
        (
            OsString::from("ZCODE_BUILTIN_PROVIDER_BUNDLED_CONFIG_DIR"),
            launch.provider_dir.as_os_str().to_os_string(),
        ),
    ];
    let child = crate::modules::proc::job::spawn_owned_with(
        OsStr::new(&launch.application),
        OsStr::new(&launch.command_line),
        &directory,
        &env,
        true,
    )
    .map_err(|error| format!("无法启动 zcode：{error}"))?;
    let (writer, writes) = mpsc::channel::<Value>();
    let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
    let codec = Arc::new(Mutex::new(Codec::default()));
    let session: Shared = Arc::new(Mutex::new(Session {
        app,
        session_id: session_id.to_string(),
        child: Some(Arc::new(Mutex::new(child.process))),
        writer: Some(writer),
        codec: Arc::clone(&codec),
        pending: Arc::clone(&pending),
        subscription: None,
        log_epoch: None,
        workspace: None,
        ready: false,
        running: false,
        provider: None,
        model: None,
        effort: None,
        context: None,
        pending_cards: HashMap::new(),
        blocks: HashMap::new(),
        closing: false,
        error: None,
        #[cfg(test)]
        events: None,
    }));
    attach_threads(
        session.clone(),
        child.writer,
        child.reader,
        child.errors,
        writes,
        pending,
        codec,
    );
    Ok(session)
}

#[allow(clippy::too_many_arguments)]
fn attach_threads(
    session: Shared,
    stdin: std::io::PipeWriter,
    stdout: std::io::PipeReader,
    errors: Option<std::io::PipeReader>,
    writes: mpsc::Receiver<Value>,
    pending: Pending,
    codec: Arc<Mutex<Codec>>,
) {
    // One writer thread: a blocked write must never stop the reader from draining stdout.
    std::thread::spawn(move || {
        let mut stdin = stdin;
        for value in writes {
            if writeln!(stdin, "{value}").and_then(|_| stdin.flush()).is_err() {
                break;
            }
        }
    });
    let stderr = Arc::new(Mutex::new(std::collections::VecDeque::new()));
    // One reader thread: the child's stdout is protocol only.
    {
        let session = Arc::clone(&session);
        let pending = Arc::clone(&pending);
        let codec = Arc::clone(&codec);
        let stderr = Arc::clone(&stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.len() > MAX_LINE {
                    continue;
                }
                let routed = codec.lock().expect("zcode codec").read_line(&line);
                route_record(&session, routed);
            }
            for (_, waiter) in pending.lock().expect("zcode pending").drain() {
                let _ = waiter.send(Err("zcode 进程已退出".to_string()));
            }
            let tail = stderr.lock().expect("zcode stderr").iter().cloned().collect();
            let expected = session.lock().expect("zcode session").closing;
            emit_exit(&session, tail, expected);
        });
    }
    // One stderr thread, keeping only the tail.
    if let Some(errors) = errors {
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut tail = stderr.lock().expect("zcode stderr");
                if tail.len() == STDERR_TAIL {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        });
    }
}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

impl ZcodeEvent {
    fn blocks(session_id: &str, blocks: Vec<Block>) -> Self {
        ZcodeEvent {
            session_id: session_id.to_string(),
            blocks,
            running: None,
            card: None,
            withdrawn: None,
        }
    }

    fn status(session_id: &str, running: bool) -> Self {
        ZcodeEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: Some(running),
            card: None,
            withdrawn: None,
        }
    }

    fn card(session_id: &str, card: PermissionRequest) -> Self {
        ZcodeEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: None,
            card: Some(card),
            withdrawn: None,
        }
    }

    fn withdrawn(session_id: &str, id: String) -> Self {
        ZcodeEvent {
            session_id: session_id.to_string(),
            blocks: Vec::new(),
            running: None,
            card: None,
            withdrawn: Some(id),
        }
    }
}

fn emit(session: &Shared, events: Vec<ZcodeEvent>) {
    if events.is_empty() {
        return;
    }
    #[cfg(test)]
    {
        let state = session.lock().expect("zcode session");
        if let Some(sender) = &state.events {
            for event in events {
                let _ = sender.send(event);
            }
            return;
        }
    }
    let app = session.lock().expect("zcode session").app.clone();
    let Some(app) = app else {
        return;
    };
    if !current(session) {
        return;
    }
    for event in events {
        let _ = app.emit("zcode://event", event);
    }
}

fn emit_exit(session: &Shared, stderr_tail: Vec<String>, expected: bool) {
    let (app, payload) = {
        let state = session.lock().expect("zcode session");
        (
            state.app.clone(),
            ZcodeExit {
                session_id: state.session_id.clone(),
                stderr_tail,
                expected,
            },
        )
    };
    let Some(app) = app else {
        return;
    };
    if !current(session) {
        return;
    }
    let _ = app.emit("zcode://exit", payload);
}

// ---------------------------------------------------------------------------
// Requests, answers and the reader's dispatch
// ---------------------------------------------------------------------------

/// One request, answered or timed out. A timed-out request keeps running on the server; this only
/// drops the waiter, and the caller must not retry it blindly.
fn request(session: &Shared, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
    let (id, waiter) = {
        let state = session.lock().expect("zcode session");
        let writer = state.connected()?;
        let id = state.codec.lock().expect("zcode codec").next_id();
        let (sender, receiver) = mpsc::channel();
        state
            .pending
            .lock()
            .expect("zcode pending")
            .insert(id.clone(), sender);
        let mut frame = json!({ "id": id, "method": method });
        if !params.is_null() {
            frame["params"] = params;
        }
        if writer.send(frame).is_err() {
            state.pending.lock().expect("zcode pending").remove(&id);
            return Err("zcode 已经关闭，需要重新连接".into());
        }
        (id, receiver)
    };
    match waiter.recv_timeout(timeout) {
        Ok(result) => result,
        Err(_) => {
            session
                .lock()
                .expect("zcode session")
                .pending
                .lock()
                .expect("zcode pending")
                .remove(&id);
            Err(format!("zcode 的 {method} 没有在时限内回答"))
        }
    }
}

/// One classified line, dispatched.
fn route_record(session: &Shared, routed: Routed) {
    match routed {
        Routed::Response { id, result } => {
            let waiter = session
                .lock()
                .expect("zcode session")
                .pending
                .lock()
                .expect("zcode pending")
                .remove(&id);
            if let Some(waiter) = waiter {
                let _ = waiter.send(result);
            }
        }
        Routed::ServerRequest { id, method, params } => {
            let events = handle_server_request(session, id, method, params);
            emit(session, events);
        }
        Routed::Notification { method, params } => {
            let events = handle_notification(session, method, params);
            emit(session, events);
        }
        Routed::Ignored => {}
    }
}

/// A server request answered directly: the ones this adapter understands without the pane, and an
/// explicit refusal for the rest so a request that wants an answer cannot block the agent.
fn handle_server_request(
    session: &Shared,
    id: Value,
    method: String,
    _params: Value,
) -> Vec<ZcodeEvent> {
    let state = session.lock().expect("zcode session");
    let Some(writer) = state.writer.clone() else {
        return Vec::new();
    };
    match method.as_str() {
        "session/requestRuntimePreferences" => {
            let _ = writer.send(json!({
                "id": id,
                "result": { "nativeSearchEnhancementsEnabled": false },
            }));
        }
        "interaction/requestOfficialMcpAuthHeaders" => {
            let _ = writer.send(json!({ "id": id, "result": {} }));
        }
        other => {
            let _ = writer.send(json!({
                "id": id,
                "error": { "code": -32601, "message": format!("unsupported request: {other}") },
            }));
        }
    }
    Vec::new()
}

/// One notification: a topic frame, or bookkeeping this pane does not draw.
fn handle_notification(session: &Shared, method: String, params: Value) -> Vec<ZcodeEvent> {
    let mut state = session.lock().expect("zcode session");
    if state.closing {
        return Vec::new();
    }
    match method.as_str() {
        "v4/conversation/frame" => {
            let Some(frame) = read_topic_frame(&mut state.codec.lock().expect("zcode codec"), &params)
            else {
                return Vec::new();
            };
            match frame.payload {
                FramePayload::Snapshot(snapshot) => apply_snapshot(&mut state, &snapshot),
                FramePayload::Deltas(deltas) => apply_deltas(&mut state, &deltas),
            }
        }
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Snapshot and delta application
// ---------------------------------------------------------------------------

/// Apply one snapshot: the whole state, then every row in the window as blocks.
fn apply_snapshot(state: &mut Session, snapshot: &Value) -> Vec<ZcodeEvent> {
    let session_id = state.session_id.clone();
    state.provider = snapshot
        .pointer("/config/provider")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    state.model = snapshot
        .pointer("/config/model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    state.effort = snapshot
        .pointer("/config/thought")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    state.context = context_of(snapshot);
    state.running = phase_is_running(snapshot);
    state.ready = true;

    // A snapshot replaces what the pane holds: every block it had is rebuilt from the window.
    state.blocks.clear();
    let mut blocks = Vec::new();
    if let Some(window) = snapshot
        .pointer("/rows/window")
        .and_then(Value::as_array)
    {
        for row in window {
            if let Some(block) = block_of_row(row) {
                state.blocks.insert(block.id.clone(), block.clone());
                blocks.push(block);
            }
        }
    }

    let mut events = Vec::new();
    if !blocks.is_empty() {
        events.push(ZcodeEvent::blocks(&session_id, blocks));
    }
    events.push(ZcodeEvent::status(&session_id, state.running));
    events.extend(sync_cards_with(
        state,
        snapshot.get("pendingInteractions").and_then(Value::as_array),
    ));
    events
}

/// Apply one batch of deltas in the order the server sent them.
fn apply_deltas(state: &mut Session, deltas: &[Value]) -> Vec<ZcodeEvent> {
    let session_id = state.session_id.clone();
    let mut events = Vec::new();
    for delta in deltas {
        match delta.get("op").and_then(Value::as_str) {
            Some("row.appended") | Some("row.upserted") => {
                let Some(row) = delta.get("row") else { continue };
                if let Some(block) = block_of_row(row) {
                    state.blocks.insert(block.id.clone(), block.clone());
                    events.push(ZcodeEvent::blocks(&session_id, vec![block]));
                }
            }
            Some("row.removed") => {
                let from = delta.get("fromRowId").and_then(Value::as_u64).unwrap_or(0);
                state.blocks.retain(|_, block| row_id_of(block) < Some(from));
            }
            Some("row.delta") => {
                let Some(row_id) = delta.get("rowId").and_then(Value::as_u64) else {
                    continue;
                };
                let Some(path) = delta.get("path").and_then(Value::as_str) else {
                    continue;
                };
                let Some(append) = delta.get("append").and_then(Value::as_str) else {
                    continue;
                };
                let id = format!("zcode:row:{row_id}");
                let Some(block) = state.blocks.get_mut(&id) else {
                    continue;
                };
                if path == "text" {
                    let text = block.text.get_or_insert_with(String::new);
                    text.push_str(append);
                    let clamped = clamp(text, MAX_TEXT);
                    block.text = Some(clamped);
                    events.push(ZcodeEvent::blocks(&session_id, vec![block.clone()]));
                }
            }
            Some("state.updated") => {
                let patch = delta.get("patch").cloned().unwrap_or(Value::Null);
                events.extend(apply_state_patch(state, &patch));
            }
            _ => {}
        }
    }
    events
}

/// Apply one key-level state patch: each key present replaces that key whole.
fn apply_state_patch(state: &mut Session, patch: &Value) -> Vec<ZcodeEvent> {
    let session_id = state.session_id.clone();
    let mut events = Vec::new();
    if let Some(config) = patch.get("config") {
        if let Some(value) = config.get("provider").and_then(Value::as_str) {
            state.provider = (!value.is_empty()).then(|| value.to_string());
        }
        if let Some(value) = config.get("model").and_then(Value::as_str) {
            state.model = (!value.is_empty()).then(|| value.to_string());
        }
        if let Some(value) = config.get("thought").and_then(Value::as_str) {
            state.effort = (!value.is_empty()).then(|| value.to_string());
        }
    }
    if let Some(usage) = patch.get("usage") {
        state.context = context_of_usage(usage);
    }
    if let Some(control) = patch.get("control") {
        let running = phase_running(control);
        if running != state.running {
            state.running = running;
            events.push(ZcodeEvent::status(&session_id, running));
        }
    }
    if let Some(interactions) = patch.get("pendingInteractions").and_then(Value::as_array) {
        events.extend(sync_cards_with(state, Some(interactions)));
    }
    events
}

/// The context figure a snapshot carries: the used tokens and the window they are measured
/// against, when the model recorded one.
fn context_of(snapshot: &Value) -> Option<ContextUsage> {
    context_of_usage(snapshot.get("usage")?)
}

fn context_of_usage(usage: &Value) -> Option<ContextUsage> {
    let window = usage.get("contextWindow")?;
    if window.is_null() {
        return None;
    }
    let used = window.get("usedTokens").and_then(Value::as_u64)?;
    let max = window.get("maxTokens").and_then(Value::as_u64);
    Some(ContextUsage {
        used,
        window: max,
        model: None,
    })
}

/// Whether a snapshot's control section says a turn is in flight.
fn phase_is_running(snapshot: &Value) -> bool {
    snapshot
        .get("control")
        .map(phase_running)
        .unwrap_or(false)
}

fn phase_running(control: &Value) -> bool {
    matches!(
        control.get("phase").and_then(Value::as_str),
        Some("prewarming") | Some("running")
    ) || control
        .get("activeWorks")
        .and_then(Value::as_array)
        .is_some_and(|works| !works.is_empty())
}

/// Replace the pending cards with the list a snapshot or patch carries, raising and withdrawing
/// the cards that changed.
fn sync_cards_with(state: &mut Session, interactions: Option<&Vec<Value>>) -> Vec<ZcodeEvent> {
    let Some(interactions) = interactions else {
        return Vec::new();
    };
    let session_id = state.session_id.clone();
    let mut next: HashMap<String, PermissionRequest> = HashMap::new();
    for interaction in interactions {
        if let Some(card) = card_of_interaction(interaction) {
            next.insert(card.id.clone(), card);
        }
    }
    let mut events = Vec::new();
    for id in state.pending_cards.keys() {
        if !next.contains_key(id) {
            events.push(ZcodeEvent::withdrawn(&session_id, id.clone()));
        }
    }
    for (id, card) in &next {
        if !state.pending_cards.contains_key(id) {
            events.push(ZcodeEvent::card(&session_id, card.clone()));
        }
    }
    state.pending_cards = next;
    events
}

/// A pending interaction as the card the pane shows.
fn card_of_interaction(interaction: &Value) -> Option<PermissionRequest> {
    let id = interaction.get("interactionId")?.as_str()?.to_string();
    let kind = interaction.get("kind").and_then(Value::as_str)?;
    let payload = interaction.get("payload").unwrap_or(&Value::Null);
    match kind {
        "permission" => {
            let tool = payload
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool");
            Some(PermissionRequest {
                id,
                action: tool.to_string(),
                resources: Vec::new(),
                message: payload
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                input: payload.get("options").cloned(),
            })
        }
        "userInput" => Some(PermissionRequest {
            id,
            action: payload
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("question")
                .to_string(),
            resources: Vec::new(),
            message: payload
                .get("prompt")
                .and_then(Value::as_str)
                .map(str::to_string),
            input: payload.get("questions").cloned().or_else(|| payload.get("options").cloned()),
        }),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Rows -> blocks
// ---------------------------------------------------------------------------

/// The row id a block came from, when its id says so.
fn row_id_of(block: &Block) -> Option<u64> {
    block
        .id
        .strip_prefix("zcode:row:")?
        .parse::<u64>()
        .ok()
}

/// One V4 row as the block the pane draws. A row kind this build does not draw is skipped.
fn block_of_row(row: &Value) -> Option<Block> {
    let row_id = row.get("rowId").and_then(Value::as_u64)?;
    let kind = row.get("kind").and_then(Value::as_str)?;
    let at_ms = row.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
    let turn_id = row
        .get("turnId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let id = format!("zcode:row:{row_id}");
    match kind {
        "userInput" => Some(Block {
            id,
            turn_id,
            role: "user".into(),
            kind: "text".into(),
            at_ms,
            text: row.get("text").and_then(Value::as_str).map(|t| clamp(t, MAX_TEXT)),
            tool: None,
            raw: None,
        }),
        "assistantText" => Some(Block {
            id,
            turn_id,
            role: "assistant".into(),
            kind: "text".into(),
            at_ms,
            text: row.get("text").and_then(Value::as_str).map(|t| clamp(t, MAX_TEXT)),
            tool: None,
            raw: None,
        }),
        "reasoning" => Some(Block {
            id,
            turn_id,
            role: "assistant".into(),
            kind: "reasoning".into(),
            at_ms,
            text: row.get("text").and_then(Value::as_str).map(|t| clamp(t, MAX_TEXT)),
            tool: None,
            raw: None,
        }),
        "toolCall" => {
            let name = row
                .get("toolName")
                .and_then(Value::as_str)
                .unwrap_or("tool")
                .to_string();
            let status = row
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
                .to_string();
            let input = row
                .get("inputText")
                .and_then(Value::as_str)
                .map(|t| clamp(t, MAX_TOOL));
            let output = row
                .pointer("/output/text")
                .and_then(Value::as_str)
                .map(|t| clamp(t, MAX_TOOL));
            Some(Block {
                id,
                turn_id,
                role: "tool".into(),
                kind: "tool".into(),
                at_ms,
                text: None,
                tool: Some(super::conversation::ToolBlock {
                    name,
                    status,
                    input,
                    output,
                    child_session_id: None,
                }),
                raw: None,
            })
        }
        "subagent" => {
            let label = row
                .get("subagentType")
                .and_then(Value::as_str)
                .unwrap_or("subagent")
                .to_string();
            Some(Block {
                id,
                turn_id,
                role: "tool".into(),
                kind: "tool".into(),
                at_ms,
                text: None,
                tool: Some(super::conversation::ToolBlock {
                    name: label,
                    status: row
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("running")
                        .to_string(),
                    input: row
                        .get("summaryText")
                        .and_then(Value::as_str)
                        .map(|t| clamp(t, MAX_TOOL)),
                    output: None,
                    child_session_id: row
                        .get("childSessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                }),
                raw: None,
            })
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// A fresh command id. The protocol wants an id stable across retries; this adapter never retries
/// a rejected command, so a value unique within the process is enough.
fn command_id() -> String {
    static COUNTER: OnceLock<Mutex<u64>> = OnceLock::new();
    let counter = COUNTER.get_or_init(|| Mutex::new(0));
    let mut value = counter.lock().expect("zcode command counter");
    *value += 1;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    format!("verta-{now}-{}", *value)
}

/// Subscribe to this session's conversation topic. The snapshot arrives on the topic after the
/// ACK, not inside it.
fn subscribe_over(session: &Shared, session_id: &str, cwd: &str) -> Result<(), String> {
    let workspace = json!({
        "workspacePath": cwd,
        "workspaceKey": cwd,
    });
    let ack = request(
        session,
        "v4/conversation/subscribe",
        json!({
            "connectionId": CONNECTION_ID,
            "clientMode": CLIENT_MODE,
            "topic": format!("conversation/{session_id}"),
            "visibility": "foreground",
            "workspace": workspace,
        }),
        STARTUP_TIMEOUT,
    )?;
    let mut state = session.lock().expect("zcode session");
    state.subscription = ack
        .pointer("/ack/subscriptionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    state.log_epoch = ack
        .pointer("/ack/logEpoch")
        .and_then(Value::as_str)
        .map(str::to_string);
    state.workspace = Some(workspace);
    drop(state);
    // The ACK only names the subscription. The snapshot arrives on the topic as a separate
    // notification, and the pane cannot send until it has: a send command addressed to a session
    // the server has not snapshot yet is refused. Wait for it, bounded.
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    loop {
        if session.lock().expect("zcode session").ready {
            return Ok(());
        }
        if session.lock().expect("zcode session").closing {
            return Err("zcode 在订阅时退出了".to_string());
        }
        if Instant::now() >= deadline {
            return Err("zcode 没有在时限内送来会话快照".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The command envelope every `v4/command` carries.
fn command_envelope(
    state: &Session,
    kind: &str,
    payload: Value,
    base_revision: Option<u64>,
) -> Value {
    let mut envelope = json!({
        "commandId": command_id(),
        "clientId": CLIENT_ID,
        "sessionId": state.session_id,
        "type": kind,
        "payload": payload,
        "issuedAt": now_ms(),
    });
    if let Some(workspace) = &state.workspace {
        envelope["workspace"] = workspace.clone();
    }
    if let Some(revision) = base_revision {
        envelope["baseRevision"] = json!(revision);
    }
    envelope
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

/// Send one command and return the ACK as the server wrote it.
fn command(session: &Shared, kind: &str, payload: Value, base_revision: Option<u64>) -> Result<Value, String> {
    let envelope = {
        let state = session.lock().expect("zcode session");
        command_envelope(&state, kind, payload, base_revision)
    };
    request(session, "v4/command", envelope, COMMAND_TIMEOUT)
}

/// An ACK's reason, when the command was not accepted.
fn ack_error(ack: &Value) -> Option<String> {
    let status = ack.get("status").and_then(Value::as_str).unwrap_or("failed");
    if status == "accepted" {
        return None;
    }
    let reason = ack
        .get("reasonCode")
        .and_then(Value::as_str)
        .unwrap_or(status);
    let message = ack.get("message").and_then(Value::as_str);
    Some(match message {
        Some(message) => format!("{reason}: {message}"),
        None => reason.to_string(),
    })
}

// ---------------------------------------------------------------------------
// New sessions in a folder
// ---------------------------------------------------------------------------

/// The provider and model a new zcode session starts on: the first usable route zcode's own
/// provider configuration names.
///
/// zcode's registry is built from `~/.zcode/v2/provider_config.json` (the provider rules and the
/// per-provider model rules). Only ids are read - no key, no secret material; the child reads the
/// file itself again when a turn runs. `providerOrder` is zcode's own preference order, so the
/// first entry with an enabled model is the route the desktop would pick first too. No usable
/// entry is an error rather than a guess: a session created on a route the registry does not
/// know is refused by zcode with `modelUnavailable`.
fn provider_selection() -> Result<(String, String), String> {
    let path = dirs::home_dir()
        .map(|home| home.join(".zcode").join("v2").join("provider_config.json"))
        .ok_or("找不到用户主目录，无法定位 zcode 的 provider 配置")?;
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("读不到 zcode 的 provider 配置 {}：{error}", path.display()))?;
    let config: Value = serde_json::from_str(&text)
        .map_err(|error| format!("zcode 的 provider 配置不是 JSON：{error}"))?;
    let config = config.get("config").unwrap_or(&config);
    let order: Vec<String> = config
        .get("providerOrder")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let rules: Vec<&Value> = config
        .pointer("/modelConfigRules/providerModelRules")
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default();
    for provider in &order {
        let model = rules
            .iter()
            .find(|rule| {
                rule.get("providerId").and_then(Value::as_str) == Some(provider.as_str())
                    && rule
                        .pointer("/config/enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(true)
                    && rule.get("modelId").and_then(Value::as_str).is_some()
            })
            .and_then(|rule| rule.get("modelId").and_then(Value::as_str));
        if let Some(model) = model {
            return Ok((provider.clone(), model.to_string()));
        }
    }
    Err("zcode 的 provider 配置里没有可用的 provider/model：先在 zcode 里配好一个再新建".to_string())
}

/// What a new session came back as: the id zcode assigned it, and the pane's state.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ZcodeNew {
    pub session_id: String,
    pub state: ZcodeState,
}

/// Start a new zcode session in `workspace`, with `first_text` as its first user message when one
/// is given (the composer's "new session in this folder" sends nothing and leaves the session
/// empty).
///
/// zcode assigns the session id itself on `createSession`, so the process is started with a
/// placeholder id, the command is sent with `sessionId: null` and the workspace envelope, and the
/// state is renamed to the id zcode returned before the subscription is opened. A refusal from
/// zcode (an unknown workspace, a model the registry does not hold) becomes an error, and no
/// session is registered for a create that was not accepted.
fn new_session_over(workspace: &str, first_text: Option<&str>) -> Result<ZcodeNew, String> {
    let directory = usable_cwd(workspace);
    if !Path::new(&directory).is_dir() {
        return Err(format!("不是文件夹：{workspace}"));
    }
    let (provider, model) = provider_selection()?;
    let placeholder = "pending";
    let session = start_session(None, placeholder, &directory.to_string_lossy())?;
    let workspace_envelope = json!({
        "workspacePath": directory,
        "workspaceKey": directory,
    });
    {
        let mut state = session.lock().expect("zcode session");
        state.workspace = Some(workspace_envelope.clone());
        state.session_id = String::new();
    }
    let mut payload = json!({
        "workspaceId": directory,
        "config": {
            "modelSelection": {
                "providerId": provider,
                "modelId": model,
            }
        },
    });
    if let Some(text) = first_text.filter(|text| !text.trim().is_empty()) {
        payload["firstInput"] = json!({
            "text": text,
            "modelSelection": {
                "providerId": provider,
                "modelId": model,
            },
        });
    }
    let envelope = {
        let state = session.lock().expect("zcode session");
        let mut envelope = command_envelope(&state, "createSession", payload, None);
        envelope["sessionId"] = Value::Null;
        envelope["workspace"] = workspace_envelope;
        envelope
    };
    let ack = match request(&session, "v4/command", envelope, COMMAND_TIMEOUT) {
        Ok(ack) => ack,
        Err(error) => {
            let _ = stop_over(&session);
            return Err(error);
        }
    };
    if let Some(error) = ack_error(&ack) {
        let _ = stop_over(&session);
        return Err(format!("zcode 没有新建会话：{error}"));
    }
    let session_id = ack
        .pointer("/result/result/sessionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(session_id) = session_id else {
        let _ = stop_over(&session);
        return Err("zcode 没有返回新会话的 id".into());
    };
    session.lock().expect("zcode session").session_id = session_id.clone();
    if let Err(error) = subscribe_over(&session, &session_id, &directory.to_string_lossy()) {
        let _ = stop_over(&session);
        return Err(error);
    }
    let state = snapshot(&session)?;
    sessions()
        .lock()
        .expect("zcode sessions")
        .insert(session_id.clone(), session);
    Ok(ZcodeNew { session_id, state })
}

// ---------------------------------------------------------------------------
// Commands exposed to the pane
// ---------------------------------------------------------------------------

/// What this tab's runtime is doing, and what the store says when nothing is attached.
#[tauri::command]
pub async fn zcode_state(session_id: String) -> Result<ZcodeState, String> {
    crate::modules::fs::blocking(move || {
        if let Some(session) = sessions()
            .lock()
            .expect("zcode sessions")
            .get(&session_id)
            .cloned()
        {
            return snapshot(&session);
        }
        let db = super::zcode::default_db_path()
            .ok_or("找不到用户主目录，无法定位 zcode 数据库")?;
        let stored = stored_session(&db, &session_id)?;
        let refusal = match stored.as_ref() {
            Some(session) => refusal_for(&db, &session_id, session)?,
            None => None,
        };
        Ok(ZcodeState {
            installed: true,
            running: false,
            ready: false,
            provider: None,
            model: None,
            effort: None,
            context_usage: None,
            pending: Vec::new(),
            error: stored.is_none().then(|| "这条 zcode 会话不在存储里".to_string()),
            refusal,
        })
    })
    .await
}

/// Why this session cannot be attached, if it cannot: a subagent or a session another process
/// holds. `None` when it can. The checks are the same ones `zcode_open` performs, asked here so
/// the composer can grey the box and say why before a click ever arrives.
fn refusal_for(db: &Path, session_id: &str, stored: &StoredSession) -> Result<Option<String>, String> {
    if is_subagent(stored) {
        return Ok(Some(
            "这是 zcode 的子代理会话：它只在它的主会话里运行，不能单独接着聊".to_string(),
        ));
    }
    if runtime_owner_alive(db, session_id)? {
        return Ok(Some(
            "这条 zcode 会话已被另一个 zcode 进程占用，暂不能在这里接着聊".to_string(),
        ));
    }
    Ok(None)
}

/// Start a new zcode session in `workspace`, with an optional first message.
#[tauri::command]
pub async fn zcode_new(
    app: AppHandle,
    workspace: String,
    first_text: Option<String>,
) -> Result<ZcodeNew, String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("zcode startup");
        let mut created = new_session_over(&workspace, first_text.as_deref())?;
        // The pane's state is what the tab renders: attach the app handle now so live events reach
        // it. `start_session` already wired the reader, which holds its own `app` clone.
        if let Some(session) = sessions()
            .lock()
            .expect("zcode sessions")
            .get(&created.session_id)
            .cloned()
        {
            session.lock().expect("zcode session").app = Some(app);
            created.state = snapshot(&session)?;
        }
        Ok(created)
    })
    .await
}

/// Attach the runtime, or hand back the one this tab already has.
///
/// Refusals happen before a process exists: an unknown session, a subagent (its runtime is the
/// parent's), a session another process is driving, and a build whose zcode cannot be launched.
#[tauri::command]
pub async fn zcode_open(app: AppHandle, session_id: String) -> Result<ZcodeState, String> {
    crate::modules::fs::blocking(move || {
        let _start = start_lock().lock().expect("zcode startup");
        let existing = sessions()
            .lock()
            .expect("zcode sessions")
            .get(&session_id)
            .cloned();
        if let Some(session) = existing {
            let state = snapshot(&session)?;
            if state.ready || state.running {
                return Ok(state);
            }
            let _ = stop_over(&session);
            sessions().lock().expect("zcode sessions").remove(&session_id);
        }
        super::delete::validate_session_id(&session_id)?;
        let db = super::zcode::default_db_path()
            .ok_or("找不到用户主目录，无法定位 zcode 数据库")?;
        let stored = stored_session(&db, &session_id)?
            .ok_or_else(|| format!("这条 zcode 会话不在存储里：{session_id}"))?;
        if let Some(refusal) = refusal_for(&db, &session_id, &stored)? {
            return Err(refusal);
        }
        let session = start_session(Some(app), &session_id, &stored.directory)?;
        if let Err(error) = subscribe_over(&session, &session_id, &stored.directory) {
            let _ = stop_over(&session);
            return Err(error);
        }
        let state = snapshot(&session)?;
        sessions()
            .lock()
            .expect("zcode sessions")
            .insert(session_id, session);
        Ok(state)
    })
    .await
}

/// Send one message. The pane attaches first (`zcode_open`), so this refuses a session with no
/// runtime instead of starting one behind the reader's back.
#[tauri::command]
pub async fn zcode_send(session_id: String, text: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        let state = session.lock().expect("zcode session");
        if !state.ready {
            return Err("zcode 还没有连接：这条会话要先连接它的运行时".into());
        }
        drop(state);
        let ack = command(&session, "sendText", json!({ "text": text }), None)?;
        match ack_error(&ack) {
            Some(error) => Err(format!("zcode 没有接收这条消息：{error}")),
            None => Ok(()),
        }
    })
    .await
}

/// Stop the turn in flight. The process stays for the next message.
#[tauri::command]
pub async fn zcode_stop(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        let ack = command(&session, "stop", json!({}), None)?;
        match ack_error(&ack) {
            Some(error) => Err(format!("zcode 没有停止这一轮：{error}")),
            None => Ok(()),
        }
    })
    .await
}

/// Close the runtime without asking anything of the session. The session itself stays on disk.
#[tauri::command]
pub async fn zcode_close(session_id: String) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = sessions()
            .lock()
            .expect("zcode sessions")
            .remove(&session_id);
        let Some(session) = session else {
            return Ok(());
        };
        stop_over(&session)
    })
    .await
}

/// Answer one card: a permission decision or a question's choice.
///
/// `decision` is the pane's two/three-answer vocabulary: `once`/`allow` grants the next call,
/// `always` grants it every time, `deny`/`reject` refuses it. zcode's own option ids are looked up
/// on the pending card (the option `kind` says which is which), so the pane never has to know
/// zcode's id vocabulary.
#[tauri::command]
pub async fn zcode_resolve_interaction(
    session_id: String,
    interaction_id: String,
    decision: String,
) -> Result<(), String> {
    crate::modules::fs::blocking(move || {
        let session = live(&session_id)?;
        let option_id = {
            let state = session.lock().expect("zcode session");
            let card = state
                .pending_cards
                .get(&interaction_id)
                .ok_or_else(|| format!("zcode 已经不再等这个交互：{interaction_id}"))?;
            option_for_decision(card, &decision)?
        };
        let ack = command(
            &session,
            "resolveInteraction",
            json!({
                "interactionId": interaction_id,
                "answer": { "optionId": option_id },
            }),
            None,
        )?;
        match ack_error(&ack) {
            Some(error) => Err(format!("zcode 没有接受这次回答：{error}")),
            None => Ok(()),
        }
    })
    .await
}

/// The option id a pane decision maps to on one card.
///
/// A permission card carries options whose `kind` is `allowOnce`, `allowAlways` or `deny`; a
/// question card carries options by id. A card with no matching option is an error rather than a
/// guess sent to the runtime.
fn option_for_decision(card: &PermissionRequest, decision: &str) -> Result<String, String> {
    let want_kind = match decision {
        "once" | "allow" => "allowOnce",
        "always" => "allowAlways",
        "deny" | "reject" => "deny",
        _ => return Err(format!("zcode 不认这个回答：{decision}")),
    };
    let options = card
        .input
        .as_ref()
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for option in &options {
        if option.get("kind").and_then(Value::as_str) == Some(want_kind) {
            if let Some(id) = option.get("optionId").and_then(Value::as_str) {
                return Ok(id.to_string());
            }
        }
    }
    // A question card carries plain choices (`{optionId, label}`) rather than permission kinds:
    // granting picks the first choice, refusing the last one, when the card has one each.
    let plain: Vec<&str> = options
        .iter()
        .filter_map(|option| option.get("optionId").and_then(Value::as_str))
        .collect();
    match (want_kind, plain.as_slice()) {
        ("allowOnce", [first, ..]) => Ok((*first).to_string()),
        ("deny", [.., last]) => Ok((*last).to_string()),
        _ => Err(format!("这张卡片没有 {want_kind} 这个选项")),
    }
}

fn live(session_id: &str) -> Result<Shared, String> {
    sessions()
        .lock()
        .expect("zcode sessions")
        .get(session_id)
        .cloned()
        .ok_or_else(|| "zcode 还没有连接：这条会话要先连接它的运行时".to_string())
}

/// Stop every zcode child this app started. Called from the app-exit hook: a panel crash must not
/// leave a runtime or its shell children behind.
pub fn kill_all() {
    let _start = start_lock().lock().expect("zcode startup");
    let ids: Vec<String> = sessions()
        .lock()
        .expect("zcode sessions")
        .keys()
        .cloned()
        .collect();
    for id in ids {
        let session = sessions().lock().expect("zcode sessions").remove(&id);
        if let Some(session) = session {
            let _ = stop_over(&session);
        }
    }
}

/// The shutdown ladder: stdin closed, the process waited for, the tree terminated.
fn stop_over(session: &Shared) -> Result<(), String> {
    let child = {
        let mut state = session.lock().expect("zcode session");
        state.closing = true;
        state.running = false;
        state.ready = false;
        state.pending_cards.clear();
        state.blocks.clear();
        state.subscription = None;
        state.child.clone()
    };
    session.lock().expect("zcode session").writer.take();
    let Some(child) = child else {
        return Ok(());
    };
    let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
    loop {
        let exited = {
            let child = child.lock().expect("zcode child");
            child
                .launcher_exited()
                .map_err(|error| format!("无法查询 zcode 进程：{error}"))?
        };
        if exited {
            return Ok(());
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let child = child.lock().expect("zcode child");
    child
        .terminate()
        .map_err(|error| format!("无法结束 zcode 进程树：{error}"))
}

fn snapshot(session: &Shared) -> Result<ZcodeState, String> {
    let state = session.lock().expect("zcode session");
    Ok(ZcodeState {
        installed: true,
        running: state.running,
        ready: state.ready,
        provider: state.provider.clone(),
        model: state.model.clone(),
        effort: state.effort.clone(),
        context_usage: state.context.clone(),
        pending: state.pending_cards.values().cloned().collect(),
        error: state.error.clone(),
        refusal: None,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_frame_is_read_inline() {
        let mut codec = Codec::default();
        let params = json!({
            "wireVersion": 3,
            "kind": "complete",
            "logicalFrameId": "lf-1",
            "logicalFrameOrdinal": 1,
            "topic": "conversation/s1",
            "subscriptionId": "sub-1",
            "frame": {
                "topic": "conversation/s1",
                "subscriptionId": "sub-1",
                "fromSeq": 0,
                "toSeq": 0,
                "sentAt": 1,
                "payload": { "kind": "snapshot", "snapshot": { "sessionId": "s1" } }
            }
        });
        let frame = read_topic_frame(&mut codec, &params).expect("frame");
        match frame.payload {
            FramePayload::Snapshot(snapshot) => assert_eq!(snapshot["sessionId"], json!("s1")),
            FramePayload::Deltas(_) => panic!("expected a snapshot"),
        }
        assert!(codec.pending_fragments.is_empty());
    }

    #[test]
    fn a_fragmented_frame_is_reassembled_and_checksummed() {
        let mut codec = Codec::default();
        let logical = json!({
            "topic": "conversation/s1",
            "subscriptionId": "sub-1",
            "fromSeq": 0,
            "toSeq": 5,
            "sentAt": 1,
            "payload": { "kind": "deltas", "deltas": [ { "op": "state.updated", "patch": {} } ] }
        });
        let bytes = serde_json::to_vec(&logical).unwrap();
        let half = bytes.len() / 2;
        let checksum = format!("{:08x}", crc32(&bytes));
        let first = json!({
            "wireVersion": 3,
            "kind": "fragment",
            "logicalFrameId": "lf-2",
            "logicalFrameOrdinal": 2,
            "fragmentIndex": 0,
            "fragmentCount": 2,
            "checksum": { "algorithm": "crc32", "value": checksum },
            "dataBase64": base64(&bytes[..half]),
        });
        assert!(read_topic_frame(&mut codec, &first).is_none());
        let second = json!({
            "wireVersion": 3,
            "kind": "fragment",
            "logicalFrameId": "lf-2",
            "logicalFrameOrdinal": 2,
            "fragmentIndex": 1,
            "fragmentCount": 2,
            "checksum": { "algorithm": "crc32", "value": checksum },
            "dataBase64": base64(&bytes[half..]),
        });
        let frame = read_topic_frame(&mut codec, &second).expect("reassembled");
        match frame.payload {
            FramePayload::Deltas(deltas) => assert_eq!(deltas.len(), 1),
            FramePayload::Snapshot(_) => panic!("expected deltas"),
        }
    }

    #[test]
    fn a_fragment_with_a_wrong_checksum_is_dropped() {
        let mut codec = Codec::default();
        let bytes = b"{}";
        let fragment = json!({
            "kind": "fragment",
            "logicalFrameId": "lf-3",
            "logicalFrameOrdinal": 1,
            "fragmentIndex": 0,
            "fragmentCount": 1,
            "checksum": { "algorithm": "crc32", "value": "deadbeef" },
            "dataBase64": base64(bytes),
        });
        assert!(read_topic_frame(&mut codec, &fragment).is_none());
        assert!(codec.pending_fragments.is_empty());
    }

    #[test]
    fn crc32_matches_the_ieee_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_delta_flips_the_running_flag_and_appends_text() {
        let session: Shared = Arc::new(Mutex::new(Session {
            app: None,
            session_id: "s1".into(),
            child: None,
            writer: None,
            codec: Arc::new(Mutex::new(Codec::default())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            subscription: None,
            log_epoch: None,
            workspace: None,
            ready: true,
            running: false,
            provider: None,
            model: None,
            effort: None,
            context: None,
            pending_cards: HashMap::new(),
            blocks: HashMap::new(),
            closing: false,
            error: None,
            events: None,
        }));
        let mut state = session.lock().expect("zcode session");
        let events = apply_deltas(
            &mut state,
            &[
                json!({ "op": "row.appended", "row": {
                    "rowId": 1, "kind": "assistantText", "text": "he", "createdAt": 1, "state": "streaming"
                }}),
                json!({ "op": "row.delta", "rowId": 1, "path": "text", "append": "llo" }),
                json!({ "op": "state.updated", "patch": { "control": { "phase": "running" } } }),
            ],
        );
        assert_eq!(state.blocks["zcode:row:1"].text.as_deref(), Some("hello"));
        assert!(state.running);
        assert!(events.iter().any(|event| event.running == Some(true)));
    }

    #[test]
    fn a_snapshot_replaces_blocks_and_raises_a_card() {
        let session: Shared = Arc::new(Mutex::new(Session {
            app: None,
            session_id: "s1".into(),
            child: None,
            writer: None,
            codec: Arc::new(Mutex::new(Codec::default())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            subscription: None,
            log_epoch: None,
            workspace: None,
            ready: true,
            running: false,
            provider: None,
            model: None,
            effort: None,
            context: None,
            pending_cards: HashMap::new(),
            blocks: HashMap::new(),
            closing: false,
            error: None,
            events: None,
        }));
        let mut state = session.lock().expect("zcode session");
        let snapshot = json!({
            "sessionId": "s1",
            "config": { "provider": "p", "model": "m", "thought": "high" },
            "control": { "phase": "running", "activeWorks": [] },
            "usage": { "contextWindow": { "usedTokens": 10, "maxTokens": 100 } },
            "rows": { "window": [
                { "rowId": 1, "kind": "userInput", "text": "hi", "createdAt": 1 },
                { "rowId": 2, "kind": "toolCall", "toolName": "bash", "status": "running",
                  "inputText": "echo hi", "createdAt": 2, "status": "running" }
            ] },
            "pendingInteractions": [
                { "interactionId": "i1", "kind": "permission",
                  "payload": { "toolName": "bash", "summary": "run", "options": [ { "optionId": "allow" } ] } }
            ]
        });
        let events = apply_snapshot(&mut state, &snapshot);
        assert_eq!(state.provider.as_deref(), Some("p"));
        assert_eq!(state.context.as_ref().map(|c| c.used), Some(10));
        assert!(state.blocks.contains_key("zcode:row:1"));
        assert!(events.iter().any(|event| event.card.is_some()));
        assert!(state.pending_cards.contains_key("i1"));
    }


    #[test]
    fn a_subagent_session_is_recognised_by_its_row() {
        let child = StoredSession {
            directory: "C:/w".into(),
            task_type: "interactive".into(),
            parent_id: Some("sess_parent".into()),
        };
        assert!(is_subagent(&child));
        let typed = StoredSession {
            directory: "C:/w".into(),
            task_type: "subagent".into(),
            parent_id: None,
        };
        assert!(is_subagent(&typed));
        let plain = StoredSession {
            directory: "C:/w".into(),
            task_type: "interactive".into(),
            parent_id: None,
        };
        assert!(!is_subagent(&plain));
    }

    #[test]
    fn a_permission_decision_maps_to_the_option_kind() {
        let card = PermissionRequest {
            id: "i1".into(),
            action: "bash".into(),
            resources: Vec::new(),
            message: None,
            input: Some(json!([
                { "optionId": "o-once", "label": "Allow once", "kind": "allowOnce" },
                { "optionId": "o-always", "label": "Always", "kind": "allowAlways" },
                { "optionId": "o-deny", "label": "Deny", "kind": "deny" }
            ])),
        };
        assert_eq!(option_for_decision(&card, "once").unwrap(), "o-once");
        assert_eq!(option_for_decision(&card, "allow").unwrap(), "o-once");
        assert_eq!(option_for_decision(&card, "always").unwrap(), "o-always");
        assert_eq!(option_for_decision(&card, "reject").unwrap(), "o-deny");
        assert_eq!(option_for_decision(&card, "deny").unwrap(), "o-deny");
        assert!(option_for_decision(&card, "maybe").is_err());
    }

    #[test]
    fn a_live_owner_is_seen_in_the_presence_table() {
        let dir = tempfile::tempdir().expect("temp");
        let db = dir.path().join("db.sqlite");
        let conn = rusqlite::Connection::open(&db).expect("open");
        conn.execute_batch(
            "create table session_runtime_presence (session_id text not null, owner_id text not null, process_id integer not null, primary key(session_id, owner_id));",
        )
        .expect("schema");
        conn.execute(
            "insert into session_runtime_presence (session_id, owner_id, process_id) values (?1, ?2, ?3)",
            rusqlite::params!["s1", "owner", std::process::id() as i64],
        )
        .expect("insert");
        drop(conn);
        assert!(runtime_owner_alive(&db, "s1").expect("read"));
        assert!(!runtime_owner_alive(&db, "s2").expect("read"));
    }

    fn base64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            out.push(ALPHABET[(b[0] >> 2) as usize] as char);
            out.push(ALPHABET[((b[0] & 0b11) << 4 | b[1] >> 4) as usize] as char);
            out.push(if chunk.len() > 1 {
                ALPHABET[((b[1] & 0b1111) << 2 | b[2] >> 6) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                ALPHABET[(b[2] & 0b111111) as usize] as char
            } else {
                '='
            });
        }
        out
    }
}
