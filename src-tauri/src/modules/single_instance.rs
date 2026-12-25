//! One Verta per machine.
//!
//! Closing the window sends the app to the tray rather than ending the process, so a second launch
//! (the shortcut, "Open in Verta" on a folder, or the user clicking the icon again) used to start a
//! whole second app beside the first: two trays, two sets of terminals, two windows claiming the
//! same profile. The first launch to arrive holds a named mutex for as long as it runs; a later one
//! wakes that window instead, hands over whatever it was asked to open, and exits.
//!
//! The mutex is `Local\...`, which is per logon session, and the system releases it when the process
//! ends - a crash leaves nothing behind, unlike a lock file. Its name carries the app's identifier:
//! the installed build and a dev run share `app.verta` and so exclude each other (one machine, one
//! Verta), while a bench build runs under an identifier of its own and stays out of the way.
//!
//! Waking the window and handing over a launch target are the same thing, which is why there is no
//! window lookup here: the second launch drops a small file into the app's cache directory, and the
//! running instance picks it up within a poll, raises its window and opens the folder or files
//! exactly as a cold launch would. A handoff with nothing in it still means "the user launched
//! Verta again", so the window comes back even when there is no argument to carry.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Base mutex name. `Local\` scopes it to the current logon session, so two signed-in users each
/// get their own instance.
const MUTEX_BASE: &str = r"Local\Verta.SingleInstance";

/// How often the running instance looks for a handoff on a platform without a directory watcher
/// (`notify` is not a dependency there; see Cargo.toml).
#[cfg(target_os = "macos")]
const HANDOFF_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Quiet period after a handoff file appears, so the rename and the directory's own bookkeeping
/// collapse into one read.
#[cfg(not(target_os = "macos"))]
const HANDOFF_SETTLE: Duration = Duration::from_millis(50);

/// What a later launch hands over: the folder it was pointed at, and any files.
///
/// The shape matches the cold-start launch target (`resolve_launch_target`), so the running
/// instance opens it the same way. An empty handoff is the plain "launch Verta again" case.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Handoff {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// The mutex name for one app identifier.
///
/// Kept a pure function so two builds can be checked against each other without touching the OS.
pub(crate) fn mutex_name(identifier: &str) -> String {
    format!("{MUTEX_BASE}.{identifier}")
}

/// Whether this launch may run, or whether another one already is.
///
/// A mutex that cannot be created at all lets the launch through: refusing to start because of a
/// permission problem would be worse than two windows, and this is a convenience guard rather than
/// a security boundary.
pub(crate) fn acquire(identifier: &str) -> bool {
    imp::acquire(&mutex_name(identifier))
}

/// Where handoffs are dropped: `<cache>/verta/pending`, beside the control descriptor.
fn pending_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("verta").join("pending"))
}

/// Emitted to the page when a handoff is waiting; the page answers by draining the queue.
pub(crate) const HANDOFF_EVENT: &str = "verta:launch-handoff";

/// Handoffs picked up by the running instance and not yet opened by the page.
///
/// A handoff can land before the page is up (a second launch during startup), and an event sent to a
/// page that is not listening yet is gone. The queue is what the page drains at boot, so nothing is
/// lost either way.
static PENDING: std::sync::Mutex<Vec<Handoff>> = std::sync::Mutex::new(Vec::new());

/// Leaves the launch target for the running instance to pick up.
///
/// Written through a temporary file in the same directory and renamed into place, so the reader
/// never sees half a file. The name carries the writing process and a timestamp, so two launches a
/// moment apart do not overwrite each other's request.
pub(crate) fn hand_off(handoff: &Handoff) {
    let Some(dir) = pending_dir() else {
        log::warn!("could not locate the cache directory; the running window was not woken");
        return;
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        log::warn!("could not create {}: {error}", dir.display());
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = format!("{}-{nanos}.json", std::process::id());
    let written = tempfile::NamedTempFile::new_in(&dir).and_then(|mut file| {
        serde_json::to_writer(&mut file, handoff).map_err(std::io::Error::other)?;
        file.as_file().sync_all()?;
        file.persist(dir.join(&name)).map_err(|error| error.error)
    });
    if let Err(error) = written {
        log::warn!("could not hand the launch target over: {error}");
    }
}

/// Reads and removes every handoff waiting in `dir`, oldest name first.
///
/// A file that cannot be parsed is removed rather than retried forever: whatever wrote it is gone
/// (the writer exited after dropping it), and a broken file would otherwise be read on every poll.
fn take_handoffs(dir: &Path) -> Vec<Handoff> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut handoffs = Vec::new();
    for path in paths {
        let parsed = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Handoff>(&bytes).ok());
        let _ = std::fs::remove_file(&path);
        match parsed {
            Some(handoff) => handoffs.push(handoff),
            None => log::warn!("ignored an unreadable launch handoff at {}", path.display()),
        }
    }
    handoffs
}

/// Drops handoffs written before this launch began.
///
/// Called once, by the launch that holds the mutex. A handoff still in the directory at that moment
/// was written for a process that exited before reading it, so opening it now would reopen a folder
/// nobody just asked for. The cut-off is the launch time rather than "everything present": a second
/// launch that lands while this one is still starting is a live request and must be kept.
pub(crate) fn clear_stale_handoffs(before: std::time::SystemTime) {
    let Some(dir) = pending_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let written = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok();
        if written.is_some_and(|written| written < before) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The handoffs picked up by the running instance that the page has not opened yet.
///
/// Called by the page on `HANDOFF_EVENT` and once at boot (a handoff that arrived before the page
/// was listening is only in this queue).
#[tauri::command]
pub fn take_launch_handoff() -> Handoff {
    let mut pending = PENDING.lock().unwrap_or_else(|error| error.into_inner());
    let mut combined = Handoff::default();
    for handoff in pending.drain(..) {
        if combined.dir.is_none() {
            combined.dir = handoff.dir;
        }
        combined.files.extend(handoff.files);
    }
    combined
}

/// Keeps the directory watch alive for the life of the app; dropping it stops watching.
pub(crate) struct HandoffWatcher {
    #[cfg(not(target_os = "macos"))]
    _watcher: notify::RecommendedWatcher,
}

/// Starts looking for handoffs. Failure is not fatal: a second launch then only raises the window
/// once, through the handoff the running instance still consumes.
///
/// The directory is watched rather than polled: the app sits in the tray for hours at a time, and a
/// timer that wakes the machine every few hundred milliseconds to find nothing is a cost the idle
/// app should not pay. `notify` is the same watcher the file explorer and the session list already
/// use; macOS has no `notify` dependency here, so that build polls instead (and ships to no one).
pub(crate) fn start_handoff_watcher(app: tauri::AppHandle) -> Result<HandoffWatcher, String> {
    let Some(dir) = pending_dir() else {
        return Err("could not locate the cache directory".to_string());
    };
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    #[cfg(not(target_os = "macos"))]
    {
        use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
        let sink = app.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<notify::Event>| {
                let Ok(event) = result else { return };
                // Reads change nothing, and this directory is read by the drain itself.
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                std::thread::sleep(HANDOFF_SETTLE);
                drain_handoffs(&sink);
            },
            Config::default(),
        )
        .map_err(|error| error.to_string())?;
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map_err(|error| error.to_string())?;
        // A handoff that landed while this launch was still starting is already in the directory,
        // and a watch reports only changes: drain once so it is not stranded there.
        drain_handoffs(&app);
        Ok(HandoffWatcher { _watcher: watcher })
    }
    #[cfg(target_os = "macos")]
    {
        drain_handoffs(&app);
        std::thread::Builder::new()
            .name("verta-launch-handoff".into())
            .stack_size(256 * 1024)
            .spawn(move || loop {
                std::thread::sleep(HANDOFF_POLL_INTERVAL);
                drain_handoffs(&app);
            })
            .map_err(|error| error.to_string())?;
        Ok(HandoffWatcher {})
    }
}

/// Takes whatever is waiting in the handoff directory and acts on it: the page is told, and the
/// window comes back even when the handoff carries no argument, which is the whole point of a
/// second launch.
fn drain_handoffs(app: &tauri::AppHandle) {
    let Some(dir) = pending_dir() else {
        return;
    };
    let handoffs = take_handoffs(&dir);
    if handoffs.is_empty() {
        return;
    }
    {
        let mut pending = PENDING.lock().unwrap_or_else(|error| error.into_inner());
        pending.extend(handoffs);
    }
    crate::modules::tray::focus_main(app);
    use tauri::Emitter;
    if let Err(error) = app.emit(HANDOFF_EVENT, ()) {
        log::warn!("could not tell the page about a launch handoff: {error}");
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    /// Handles this process holds. They have to stay open for as long as the process runs: closing
    /// the last handle destroys the mutex and a later launch would no longer see it.
    static HELD: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Whether this process may run, or whether the named mutex already exists.
    pub(super) fn acquire(name: &str) -> bool {
        let name = wide(name);
        let handle: HANDLE = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            // Could not be created (a permission problem, say): let the launch through.
            return true;
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // Someone else holds it; our own handle is not needed.
            unsafe { CloseHandle(handle) };
            return false;
        }
        HELD.lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(handle as usize);
        true
    }

    /// Closes the held handles, so the same name can be acquired again. Tests only: a running app
    /// holds its handle until the process ends.
    #[cfg(test)]
    pub(super) fn release_all() {
        let mut held = HELD.lock().unwrap_or_else(|error| error.into_inner());
        for handle in held.drain(..) {
            unsafe { CloseHandle(handle as HANDLE) };
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    /// No guard outside Windows: the shipped target is Windows, and a platform without one behaves
    /// as it always has rather than refusing to start on a mutex it cannot create.
    pub(super) fn acquire(_name: &str) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mutex_name_carries_the_identifier() {
        // Dev and the installed build share `app.verta`, so they exclude each other; a bench build
        // runs under its own identifier and keeps its own mutex.
        assert_eq!(
            mutex_name("app.verta"),
            r"Local\Verta.SingleInstance.app.verta"
        );
        assert_ne!(mutex_name("app.verta"), mutex_name("app.verta.app-lab"));
    }

    #[test]
    fn a_handoff_round_trips_through_its_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let handoff = Handoff {
            dir: Some("D:/VsPro/Verta".to_string()),
            files: vec!["D:/VsPro/Verta/README.md".to_string()],
        };
        let path = dir.path().join("1-1.json");
        std::fs::write(&path, serde_json::to_vec(&handoff).expect("encode")).expect("write");
        assert_eq!(take_handoffs(dir.path()), vec![handoff]);
        // Taken once: the file is gone, so a later poll does not open it again.
        assert!(take_handoffs(dir.path()).is_empty());
        assert!(!path.exists());
    }

    /// A second launch with no argument still has to wake the window, so an empty handoff is a
    /// handoff: it is read and consumed like any other.
    #[test]
    fn an_empty_handoff_still_wakes_the_window() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("1-1.json"), b"{}").expect("write");
        assert_eq!(take_handoffs(dir.path()), vec![Handoff::default()]);
        assert!(!dir.path().join("1-1.json").exists());
    }

    #[test]
    fn a_broken_handoff_is_dropped_rather_than_reread_forever() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(dir.path().join("1-1.json"), b"not json").expect("write");
        assert!(take_handoffs(dir.path()).is_empty());
        assert!(!dir.path().join("1-1.json").exists());
    }

    #[test]
    fn several_handoffs_are_all_taken_in_name_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        for (name, file) in [("1-1.json", "a"), ("2-2.json", "b")] {
            let handoff = Handoff {
                dir: None,
                files: vec![file.to_string()],
            };
            std::fs::write(
                dir.path().join(name),
                serde_json::to_vec(&handoff).expect("encode"),
            )
            .expect("write");
        }
        // A neighbour that is not a handoff must not stop the read or be removed.
        std::fs::write(dir.path().join("notes.txt"), b"x").expect("write");
        let taken = take_handoffs(dir.path());
        assert_eq!(taken.len(), 2);
        assert_eq!(taken[0].files, vec!["a".to_string()]);
        assert_eq!(taken[1].files, vec!["b".to_string()]);
        assert!(dir.path().join("notes.txt").exists());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_second_launch_sees_the_mutex_the_first_holds() {
        let name = r"Local\Verta.SingleInstance.test.second-launch";
        assert!(imp::acquire(name), "the first launch must run");
        assert!(!imp::acquire(name), "a second launch must see the first");
        imp::release_all();
        assert!(
            imp::acquire(name),
            "once the first is gone the next launch runs again"
        );
        imp::release_all();
    }
}
