mod da_filter;
mod dump;
pub(crate) mod foreground;
mod gate;
mod hub;
mod output;
mod presentation;
mod protocol;
mod queue;
mod session;
pub(crate) mod shell_init;
#[cfg(unix)]
mod unix_reader;
mod wake;
mod wire;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;

use portable_pty::PtySize;
use tauri::Manager;

use crate::modules::control::ControlState;
use crate::modules::workspace::{user_spawn_cwd_or_default, WorkspaceEnv, WorkspaceRegistry};
use hub::{Command, Hub};
pub use presentation::PresentationClass;
pub use protocol::stream_protocol;
use session::Session;

/// Largest `pty_set_presentation` batch accepted; a window never has more
/// terminals than this, so anything larger is a malformed request.
const MAX_PRESENTATION_BATCH: usize = 4096;

pub struct PtyState {
    sessions: RwLock<HashMap<u32, Arc<Session>>>,
    // Starts at 1 so freshly-handed-out ids are never 0, which the frontend
    // sometimes treats as "unset". Increments monotonically; never reused.
    next_id: AtomicU32,
    hub: Hub,
    /// Resolved from the app's config on the first `verta-pty` request.
    origins: OnceLock<gate::AllowedOrigins>,
}

impl Default for PtyState {
    fn default() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            next_id: AtomicU32::new(1),
            hub: Hub::new(),
            origins: OnceLock::new(),
        }
    }
}

impl PtyState {
    /// Removes a session from the registry and from the hub's delivery set.
    pub(super) fn take(&self, id: u32) -> Option<Arc<Session>> {
        let session = self.sessions.write().unwrap().remove(&id);
        if session.is_some() {
            self.hub.submit(Command::Unregister { id });
        }
        session
    }

    /// The window's page navigated away (reload, HMR): its stream token dies
    /// and its terminals stop producing output until the new page's
    /// `pty_close_all` reaps them, exactly as when their channel went away.
    pub fn reset_webview(&self, label: &str) {
        self.hub.submit(Command::ResetWebview {
            label: Arc::from(label),
        });
        for session in self.sessions.read().unwrap().values() {
            if &*session.owner == label {
                session.close_output();
            }
        }
    }

    /// Closes every terminal `label` owns (its page reloaded or a fresh boot
    /// asked to clean up). Other webviews keep theirs: the settings and usage
    /// windows are alive at the same time as the main one.
    pub fn close_all(&self, label: &str) -> usize {
        let drained: Vec<(u32, Arc<Session>)> = {
            let mut sessions = self.sessions.write().unwrap();
            let ids: Vec<u32> = sessions
                .iter()
                .filter(|(_, session)| &*session.owner == label)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id).map(|session| (id, session)))
                .collect()
        };
        let count = drained.len();
        for (id, session) in drained {
            self.hub.submit(Command::Unregister { id });
            reap(id, session, "close_all");
        }
        count
    }

    /// The webview is gone: close every terminal it owned.
    pub fn destroy_webview(&self, label: &str) {
        self.hub.submit(Command::RemoveWebview {
            label: Arc::from(label),
        });
        let owned: Vec<(u32, Arc<Session>)> = {
            let mut sessions = self.sessions.write().unwrap();
            let ids: Vec<u32> = sessions
                .iter()
                .filter(|(_, session)| &*session.owner == label)
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| sessions.remove(&id).map(|session| (id, session)))
                .collect()
        };
        for (id, session) in owned {
            reap(id, session, "webview destroyed");
        }
    }

    /// Native window occlusion or system sleep: every terminal of the window
    /// drops to the occluded cadence without a frontend round trip.
    pub fn set_window_hidden(&self, label: &str, hidden: bool) {
        self.hub.submit(Command::WindowHidden {
            label: Arc::from(label),
            hidden,
        });
    }
}

fn check_presentation_batch(ids: &[u32]) -> Result<(), String> {
    if ids.len() > MAX_PRESENTATION_BATCH {
        return Err(format!(
            "pty_set_presentation: at most {MAX_PRESENTATION_BATCH} ids per call"
        ));
    }
    Ok(())
}

/// Closes output, kills the child and drops the session off the caller's
/// thread (`ClosePseudoConsole` can block until conhost drains).
fn reap(id: u32, session: Arc<Session>, reason: &str) {
    session.close_output();
    if let Err(e) = session.killer.lock().unwrap().kill() {
        // Non-fatal: the child may already have exited on its own (e.g. the
        // user ran `exit`). Log so this isn't invisible during debugging.
        log::debug!("pty {reason}: kill id={id} returned {e}");
    }
    thread::Builder::new()
        .name(format!("verta-pty-drop-{id}"))
        .spawn(move || {
            let t0 = std::time::Instant::now();
            session::drop_session(session);
            log::info!(
                "pty session id={id} dropped in {}ms",
                t0.elapsed().as_millis()
            );
        })
        .expect("spawn pty drop thread");
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn pty_open(
    app: tauri::AppHandle,
    webview: tauri::Webview,
    state: tauri::State<'_, PtyState>,
    control: tauri::State<'_, ControlState>,
    cols: u16,
    rows: u16,
    cwd: Option<String>,
    workspace: Option<WorkspaceEnv>,
    blocks: Option<bool>,
    shell: Option<String>,
    pane_id: Option<u32>,
    presentation: Option<PresentationClass>,
    // `light` or `dark`: what the window is painted with right now. Only one thing downstream needs
    // it - `COLORFGBG`, for the full-screen tools that read their own palette - and the frontend is
    // the only place that knows it, since a theme can be changed in any window. `None` means "not
    // told", and the shell keeps whatever it inherited.
    theme_mode: Option<String>,
) -> Result<u32, String> {
    let workspace = WorkspaceEnv::from_option(workspace);
    let blocks = blocks.unwrap_or(false);
    let theme_mode = theme_mode
        .as_deref()
        .filter(|mode| *mode == "light" || *mode == "dark")
        .map(str::to_string);
    // A Windows helper cannot execute inside WSL without explicit path and
    // network translation. Do not inject credentials for a broken command.
    let control_env = if workspace.is_wsl() {
        None
    } else {
        pane_id.and_then(|pane_id| control.shell_env(pane_id))
    };
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let owner: Arc<str> = Arc::from(webview.label());
    let hub = state.hub.clone();
    let class = presentation.unwrap_or_default();
    let session = tauri::async_runtime::spawn_blocking(move || {
        // Authorizing the directory canonicalizes it, which touches the disk
        // (a network volume, or wsl.exe for a WSL workspace): never on a worker.
        let cwd = user_spawn_cwd_or_default(
            &app.state::<WorkspaceRegistry>(),
            cwd.as_deref(),
            &workspace,
        );
        session::spawn(
            id,
            app,
            owner,
            hub,
            class,
            cols,
            rows,
            cwd,
            workspace,
            blocks,
            shell,
            control_env,
            theme_mode,
        )
    })
    .await
    .map_err(|e| {
        log::error!("pty_open join failed: {e}");
        e.to_string()
    })?
    .map_err(|e| {
        log::error!("pty_open failed: {e}");
        e
    })?;
    state.sessions.write().unwrap().insert(id, session);
    // The shell can exit before this insert (instant failure, `exit` in an rc
    // file); the waiter's reap then ran with the id absent. Re-check and reap
    // so the pseudoconsole isn't stranded.
    let finished = state
        .sessions
        .read()
        .unwrap()
        .get(&id)
        .map(|s| s.finished.load(Ordering::Acquire))
        .unwrap_or(false);
    if finished {
        if let Some(s) = state.take(id) {
            thread::Builder::new()
                .name(format!("verta-pty-drop-{id}"))
                .spawn(move || session::drop_session(s))
                .expect("spawn pty drop thread");
        }
    }
    log::info!("pty opened id={id} cols={cols} rows={rows}");
    Ok(id)
}

// Input is the latency-critical path: raw body + id header skips JSON
// serialization of every keystroke on both sides of the IPC boundary.
#[tauri::command]
pub async fn pty_write(
    state: tauri::State<'_, PtyState>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let id: u32 = request
        .headers()
        .get("x-pty-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "pty_write: missing x-pty-id header".to_string())?;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("pty_write: expected raw body".to_string());
    };
    let session = state
        .sessions
        .read()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| {
            log::warn!("pty_write: unknown id={id}");
            "no session".to_string()
        })?;
    // One ordered queue per session feeds a dedicated writer thread: no task
    // spawn or lock per keystroke, and the result is the real pipe write's.
    session.write(bytes.clone()).await.map_err(|e| {
        log::debug!("pty_write id={id} failed: {e}");
        e
    })
}

#[tauri::command]
pub fn pty_resize(
    state: tauri::State<PtyState>,
    id: u32,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let session = state
        .sessions
        .read()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| {
            log::warn!("pty_resize: unknown id={id}");
            "no session".to_string()
        })?;
    let result = session
        .resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| {
            log::warn!("pty_resize id={id} failed: {e}");
            e
        });
    result
}

#[cfg(any(windows, test))]
fn checked_handoff(
    owner: Option<&str>,
    caller: &str,
    has_job: bool,
    signal: impl FnOnce() -> Result<(), String>,
    mut empty: impl FnMut() -> Result<bool, String>,
    mut again: impl FnMut() -> bool,
) -> Result<(), String> {
    if owner != Some(caller) || !has_job {
        return Err("无法确认该终端的进程组归属，未切换到面板".into());
    }
    signal()?;
    while !empty()? {
        if !again() {
            return Err("等待终端进程组退出超时，请重试".into());
        }
    }
    Ok(())
}

#[cfg(any(windows, test))]
#[derive(Default)]
enum ExitOwner {
    #[default]
    Shell,
    Waiter,
    Handoff,
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct Handoff(std::sync::Mutex<ExitOwner>);

#[cfg(any(windows, test))]
impl Handoff {
    fn signal(&self, terminate: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        // Serialize only the signal with the waiter's decision, never the verification wait.
        let mut owner = self.0.lock().expect("PTY exit owner");
        match *owner {
            ExitOwner::Waiter => return Err("终端已退出，无法核实进程组".into()),
            ExitOwner::Handoff => return Ok(()),
            ExitOwner::Shell => {}
        }
        terminate()?;
        *owner = ExitOwner::Handoff;
        Ok(())
    }

    fn publish_exit(&self) -> bool {
        let mut owner = self.0.lock().expect("PTY exit owner");
        if matches!(*owner, ExitOwner::Handoff) {
            return false;
        }
        *owner = ExitOwner::Waiter;
        true
    }
}

#[tauri::command]
pub async fn pty_codex_handoff(
    webview: tauri::Webview,
    state: tauri::State<'_, PtyState>,
    id: u32,
) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (webview, state, id);
        Err("此平台无法核实终端进程组已退出".into())
    }
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};

        let caller = webview.label().to_owned();
        let session = state.sessions.read().unwrap().get(&id).cloned();
        tauri::async_runtime::spawn_blocking(move || {
            let owner = session.as_ref().map(|s| s.owner.as_ref());
            let job = session.as_ref().and_then(|s| s.job.as_ref());
            let deadline = Instant::now() + Duration::from_secs(3);
            checked_handoff(
                owner,
                &caller,
                job.is_some(),
                || {
                    session.as_ref().ok_or("终端不存在")?.handoff.signal(|| {
                        job.ok_or("终端没有进程组")?
                            .terminate()
                            .map_err(|e| format!("终止终端进程组失败：{e}"))
                    })
                },
                || {
                    job.ok_or("终端没有进程组")?
                        .is_empty()
                        .map_err(|e| format!("查询终端进程组失败：{e}"))
                },
                || {
                    thread::sleep(Duration::from_millis(20));
                    Instant::now() < deadline
                },
            )
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::{checked_handoff, Handoff};

    #[test]
    fn handoff_refuses_unknown_foreign_or_jobless_terminals_before_signalling() {
        for (owner, job) in [(None, true), (Some("other"), true), (Some("main"), false)] {
            assert!(checked_handoff(
                owner,
                "main",
                job,
                || panic!("not authorized"),
                || Ok(true),
                || false
            )
            .is_err());
        }
    }

    #[test]
    fn handoff_requires_observed_empty_job_not_a_shell_signal() {
        let mut queries = 0;
        checked_handoff(
            Some("main"),
            "main",
            true,
            || Ok(()),
            || {
                queries += 1;
                Ok(queries == 3)
            },
            || true,
        )
        .unwrap();
        assert_eq!(queries, 3);
        for result in [Ok(false), Err("unreadable".into())] {
            assert!(checked_handoff(
                Some("main"),
                "main",
                true,
                || Ok(()),
                || result.clone(),
                || false
            )
            .is_err());
        }
        assert!(checked_handoff(
            Some("main"),
            "main",
            true,
            || Err("signal".into()),
            || Ok(true),
            || false
        )
        .is_err());
    }

    #[test]
    fn handoff_keeps_the_job_registered_across_waiter_exit_and_verification_retry() {
        let handoff = Handoff::default();
        let attempt = |empty: Result<bool, String>| {
            checked_handoff(
                Some("main"),
                "main",
                true,
                || handoff.signal(|| Ok(())),
                || empty.clone(),
                || false,
            )
        };
        assert!(attempt(Ok(false)).is_err());
        assert!(
            !handoff.publish_exit(),
            "the waiter cannot remove our retry target"
        );
        assert!(attempt(Err("query failed".into())).is_err());
        assert!(attempt(Ok(true)).is_ok());
        assert!(
            !handoff.publish_exit(),
            "only disposal of the old leaf reaps this PTY"
        );
    }

    #[test]
    fn an_unsignalled_shell_keeps_ordinary_exit_and_an_already_published_exit_refuses_handoff() {
        let handoff = Handoff::default();
        assert!(handoff.signal(|| Err("signal failed".into())).is_err());
        assert!(handoff.publish_exit());
        assert!(handoff
            .signal(|| panic!("the waiter already owns this exit"))
            .is_err());
    }
}

#[tauri::command]
pub fn pty_close(state: tauri::State<PtyState>, id: u32) -> Result<(), String> {
    // Detached drop: on Windows `ClosePseudoConsole` can block until conhost
    // drains, which would freeze this Tauri worker thread and stall IPC.
    match state.take(id) {
        Some(session) => {
            log::info!("pty closed id={id}");
            reap(id, session, "close");
        }
        None => log::debug!("pty_close: unknown id={id}"),
    }
    Ok(())
}

#[tauri::command]
pub fn pty_has_foreground_process(state: tauri::State<PtyState>, id: u32) -> Result<bool, String> {
    let sessions = state.sessions.read().unwrap();
    let session = sessions.get(&id).ok_or_else(|| {
        log::warn!("pty_has_foreground_process: unknown session id={id}");
        "no session".to_string()
    })?;
    let shell_pid = session.shell_pid;
    if shell_pid == 0 {
        return Ok(false);
    }
    Ok(foreground::shell_has_children(shell_pid))
}

// Foreground-only check for the renderer hibernation path: true while a job
// owns the tty (tcgetpgrp != shell pgid). Stricter and cheaper than
// pty_has_foreground_process, which counts background children too.
#[tauri::command]
pub fn pty_has_foreground_job(state: tauri::State<PtyState>, id: u32) -> Result<bool, String> {
    let sessions = state.sessions.read().unwrap();
    let session = sessions.get(&id).ok_or_else(|| {
        log::warn!("pty_has_foreground_job: unknown session id={id}");
        "no session".to_string()
    })?;
    let shell_pid = session.shell_pid;
    if shell_pid == 0 {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let leader = session
            .master
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|master| master.process_group_leader());
        Ok(matches!(leader, Some(pid) if pid > 0 && pid as u32 != shell_pid))
    }
    #[cfg(windows)]
    {
        Ok(foreground::shell_has_children(shell_pid))
    }
}

// A fresh webview load orphans the previous frontend's sessions in this still
// running process; reap them on boot before any new tab spawns.
#[tauri::command]
pub fn pty_close_all(
    webview: tauri::Webview,
    state: tauri::State<PtyState>,
) -> Result<usize, String> {
    let count = state.close_all(webview.label());
    if count > 0 {
        log::info!("pty_close_all: reaped {count} orphaned session(s)");
    }
    Ok(count)
}

/// Opens (or reopens) this webview's output stream and returns the secret
/// that authorizes its `verta-pty` requests. Only the page's own frame can
/// invoke commands, so other frames and origins cannot read terminal output
/// even though the custom protocol is reachable from any frame. Reopening
/// supersedes the previous stream and detaches its terminals.
#[tauri::command]
pub async fn pty_stream_open(
    webview: tauri::Webview,
    state: tauri::State<'_, PtyState>,
) -> Result<String, String> {
    let (reply, token) = tokio::sync::oneshot::channel();
    state.hub.submit(Command::OpenStream {
        label: Arc::from(webview.label()),
        reply: Box::new(move |token| {
            let _ = reply.send(token);
        }),
    });
    let token = token
        .await
        .map_err(|_| "PTY stream is unavailable".to_string())?
        .map_err(|reason| {
            log::error!("pty_stream_open refused: {reason}");
            reason.to_string()
        })?;
    Ok(format!("{token:016x}"))
}

/// Reports which presentation class terminals are in. Called only when a
/// class changes; unknown ids are ignored (the terminal may have just closed).
///
/// This stays `async`, off the main thread, but async commands run on a
/// multi-threaded runtime and two reports can be applied in either order.
/// `seq` is the page's counter of reports (it only grows): a terminal ignores
/// any report not newer than the last one that named it, so the final class
/// is always the latest one sent. Making the command synchronous would order
/// arrivals only if the webview delivered separate requests in order, and
/// would put every report on the main thread for nothing.
#[tauri::command]
pub async fn pty_set_presentation(
    webview: tauri::Webview,
    state: tauri::State<'_, PtyState>,
    ids: Vec<u32>,
    class: PresentationClass,
    seq: u64,
) -> Result<(), String> {
    check_presentation_batch(&ids)?;
    state.hub.submit(Command::SetPresentation {
        label: Arc::from(webview.label()),
        ids,
        class,
        seq,
    });
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyDiagnostics {
    host_pid: u32,
    host_rss_bytes: Option<u64>,
    hub: hub::HubDiagnostics,
    sessions: Vec<PtySessionDiagnostics>,
}

#[derive(serde::Serialize)]
struct PtySessionDiagnostics {
    id: u32,
    #[serde(flatten)]
    output: session::OutputDiagnostics,
}

#[tauri::command]
pub fn pty_diagnostics(state: tauri::State<PtyState>) -> PtyDiagnostics {
    let host_pid = std::process::id();
    let sessions = state
        .sessions
        .read()
        .unwrap()
        .iter()
        .map(|(id, session)| PtySessionDiagnostics {
            id: *id,
            output: session.diagnostics(),
        })
        .collect();
    PtyDiagnostics {
        host_pid,
        host_rss_bytes: crate::modules::proc::rss::rss_bytes(host_pid),
        hub: state.hub.diagnostics(),
        sessions,
    }
}

#[tauri::command]
pub fn pty_shell_name() -> String {
    shell_init::detect_shell_name()
}

#[tauri::command]
pub fn pty_list_shells() -> Vec<shell_init::ShellInfo> {
    shell_init::list_shells()
}

#[cfg(all(test, unix))]
mod tests {
    use super::session::{spawn_with, Host};
    use super::*;
    use portable_pty::CommandBuilder;
    use std::time::{Duration, Instant};

    fn open(state: &Arc<PtyState>, id: u32, owner: &str) -> Arc<Session> {
        let reaper = state.clone();
        let session = spawn_with(
            Host {
                id,
                owner: Arc::from(owner),
                hub: state.hub.clone(),
                class: PresentationClass::Hidden,
                signal: Arc::new(|_| {}),
                reap: Box::new(move || {
                    if let Some(session) = reaper.take(id) {
                        session::drop_session(session);
                    }
                }),
            },
            PtySize::default(),
            || {
                let mut command = CommandBuilder::new("/bin/sh");
                command.arg("-c");
                command.arg("sleep 30");
                Ok(command)
            },
        )
        .unwrap();
        state.sessions.write().unwrap().insert(id, session.clone());
        session
    }

    fn wait_for(what: &str, condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn presentation_batches_are_bounded_at_the_boundary() {
        assert!(check_presentation_batch(&[]).is_ok());
        assert!(check_presentation_batch(&vec![1; MAX_PRESENTATION_BATCH]).is_ok());
        assert!(check_presentation_batch(&vec![1; MAX_PRESENTATION_BATCH + 1]).is_err());
    }

    #[test]
    fn reloading_a_page_stops_its_terminals_streaming_but_leaves_them_for_pty_close_all() {
        let state = Arc::new(PtyState::default());
        let main = open(&state, 1, "main");
        let other = open(&state, 2, "settings");
        state.reset_webview("main");
        wait_for("main's output to close", || main.queue_closed());
        assert!(!other.queue_closed());
        // Both sessions are still registered: only pty_close_all reaps them.
        assert_eq!(state.sessions.read().unwrap().len(), 2);
        for id in [1, 2] {
            if let Some(session) = state.take(id) {
                reap(id, session, "test cleanup");
            }
        }
    }

    #[test]
    fn closing_all_ptys_spares_other_webviews() {
        let state = Arc::new(PtyState::default());
        open(&state, 1, "main");
        open(&state, 2, "settings");

        assert_eq!(state.close_all("main"), 1);
        {
            let sessions = state.sessions.read().unwrap();
            assert!(!sessions.contains_key(&1));
            assert!(sessions.contains_key(&2));
        }

        if let Some(session) = state.take(2) {
            reap(2, session, "test cleanup");
        }
    }

    #[test]
    fn destroying_a_webview_closes_exactly_its_terminals() {
        let state = Arc::new(PtyState::default());
        let doomed = open(&state, 1, "main");
        let survivor = open(&state, 2, "settings");
        let pid = doomed.shell_pid as i32;
        drop(doomed);
        state.destroy_webview("main");
        assert!(state.sessions.read().unwrap().get(&1).is_none());
        assert!(state.sessions.read().unwrap().get(&2).is_some());
        wait_for("the shell to be killed", || unsafe {
            let mut status = 0;
            libc::waitpid(pid, &mut status, libc::WNOHANG) == pid || libc::kill(pid, 0) != 0
        });
        assert!(!survivor.queue_closed());
        if let Some(session) = state.take(2) {
            reap(2, session, "test cleanup");
        }
    }
}
