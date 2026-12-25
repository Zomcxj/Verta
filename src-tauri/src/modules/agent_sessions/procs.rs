//! The processes running under one of the agent processes this app started.
//!
//! pi has no background mode, so a shell it leaves running is an ordinary `bash` call that returned
//! while the process it started kept going - the only record of it is the pid the command printed,
//! together with the timestamps of the call and the result. A pid on its own proves nothing (it may
//! have exited, or been reused), so a row and a stop are allowed only when the process's creation
//! time falls between those two recorded times. A stop also requires membership in a private
//! tracking job assigned to this session's owned launcher. This keeps a close from
//! taking the agent's own work with it: the process this app spawned is ended, the shells and
//! subagents below it are not.

use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;

/// One running process, as the OS lists it.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
}

/// Whether a process with this pid is running.
///
/// A pid on its own proves nothing - it may have exited, or been reused - but the agent stores
/// keep one for work that has no other handle, and "is that number still there" is what separates
/// a row from a memory of one.
pub fn running(pid: u32) -> bool {
    snapshot().iter().any(|row| row.0 == pid)
}

/// Every pid in the process table, taken once for a whole panel read.
///
/// A panel checks several pids and several subagent statuses at the same time; asking the OS for
/// a full table per candidate is a walk of every process on the machine, four times a second.
pub fn live_pids() -> HashMap<u32, u32> {
    snapshot().into_iter().map(|row| (row.0, row.1)).collect()
}

/// Not a PTY job. No limits or kill-on-close: losing evidence must not end background work.
#[derive(Clone)]
pub struct TrackingJob {
    #[cfg(windows)]
    owner: u32,
    #[cfg(windows)]
    shim: bool,
    #[cfg(windows)]
    job: std::sync::Arc<std::os::windows::io::OwnedHandle>,
}

impl TrackingJob {
    #[cfg(windows)]
    pub fn assign(child: &std::process::Child, shim: bool) -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW};
        // SAFETY: unnamed, non-inherited job, owned immediately; the Child remains borrowed.
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(raw);
            if AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self {
                owner: child.id(),
                shim,
                job: std::sync::Arc::new(job),
            })
        }
    }

    #[cfg(windows)]
    fn contains(&self, handle: &OwnedProcess) -> bool {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        let mut member = 0;
        // SAFETY: both handles remain borrowed; an unsuccessful query is not evidence.
        unsafe {
            IsProcessInJob(handle.0, self.job.as_raw_handle(), &mut member) != 0 && member != 0
        }
    }
}

#[cfg(any(windows, test))]
fn excludes_owner(pid: u32, parent: Option<u32>, owner: u32, shim: bool) -> bool {
    pid != owner && (!shim || parent.is_some_and(|p| p != owner))
}

/// A verified process whose identity remains pinned even if close must retry later.
#[derive(Debug)]
pub(crate) struct VerifiedChild {
    #[cfg(windows)]
    pid: u32,
    #[cfg(windows)]
    handle: OwnedProcess,
}

impl VerifiedChild {
    pub(crate) fn stop(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            stop_handle(self.pid, &self.handle)
        }
        #[cfg(not(windows))]
        {
            Err("stopping a process is only implemented on Windows".into())
        }
    }

    pub(crate) fn running(&self) -> Result<bool, String> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
            use windows_sys::Win32::System::Threading::WaitForSingleObject;
            // SAFETY: this handle is owned and has synchronize access.
            match unsafe { WaitForSingleObject(self.handle.0, 0) } {
                WAIT_OBJECT_0 => Ok(false),
                WAIT_TIMEOUT => Ok(true),
                _ => Err(format!("cannot verify process {} exited", self.pid)),
            }
        }
        #[cfg(not(windows))]
        {
            Err("checking a process handle is only implemented on Windows".into())
        }
    }
}

pub(crate) fn verified_children(
    owner: &std::process::Child,
    direct_only: bool,
) -> Result<Vec<VerifiedChild>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: retries need a live, borrowed owner, not just its old parent number.
        if unsafe { WaitForSingleObject(owner.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err("cannot capture children of an exited or unverified Pi launcher".into());
        }
        let born = creation_ticks(owner.as_raw_handle())?;
        Ok(verified_descendants(owner.id(), born, direct_only, None)?
            .into_iter()
            .map(|(pid, handle)| VerifiedChild { pid, handle })
            .collect())
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, direct_only);
        Err("checking child processes is only implemented on Windows".into())
    }
}

#[cfg(all(test, windows))]
pub(crate) fn test_child_handle(child: &std::process::Child) -> VerifiedChild {
    let pid = child.id();
    VerifiedChild {
        pid,
        handle: open_for_stop(pid).expect("open owned test child"),
    }
}

/// The time span a recorded tool call and its result give a process it started.
///
/// Both ends are required: the call is written before the command runs, and the result after it
/// returns. A process created inside that span is only a candidate; anything older
/// already existed when the call began, and anything newer is a number the OS reused afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreatedWindow {
    from_ms: i64,
    to_ms: i64,
}

impl CreatedWindow {
    /// A window with two recorded, ordered timestamps; anything else is not a record at all.
    pub fn new(from_ms: i64, to_ms: i64) -> Option<Self> {
        (from_ms > 0 && to_ms > 0 && from_ms <= to_ms).then_some(Self { from_ms, to_ms })
    }

    /// Whether the OS says `created_ms` falls inside this window.
    pub fn contains(&self, created_ms: u64) -> bool {
        created_ms >= self.from_ms as u64 && created_ms <= self.to_ms as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellAccess {
    Hidden,
    ReadOnly,
    Stop,
}

pub fn same_process(
    pid: u32,
    windows: &[CreatedWindow],
    job: Option<&TrackingJob>,
    parent: Option<u32>,
) -> ShellAccess {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION;
        let stop = open_for_stop(pid).ok();
        let can_stop = stop.is_some();
        let Some(handle) = stop.or_else(|| open_process(PROCESS_QUERY_LIMITED_INFORMATION, pid))
        else {
            return ShellAccess::Hidden;
        };
        shell_access(
            pid,
            windows,
            &handle,
            |h| creation_ms(h.0),
            |h| {
                can_stop
                    && job.is_some_and(|j| {
                        excludes_owner(pid, parent, j.owner, j.shim) && j.contains(h)
                    })
            },
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (pid, windows, job, parent);
        ShellAccess::Hidden
    }
}

#[cfg(any(windows, test))]
pub fn shell_access<H>(
    pid: u32,
    windows: &[CreatedWindow],
    handle: &H,
    started: impl FnOnce(&H) -> Option<u64>,
    belongs: impl FnOnce(&H) -> bool,
) -> ShellAccess {
    if pid == 0
        || pid == std::process::id()
        || windows.is_empty()
        || !started(handle).is_some_and(|time| windows.iter().any(|window| window.contains(time)))
    {
        return ShellAccess::Hidden;
    }
    if belongs(handle) {
        ShellAccess::Stop
    } else {
        ShellAccess::ReadOnly
    }
}

/// End `pid` and everything it started, when it is still the process a recorded launch named.
///
/// This is the shell the agent left running, whose pid was printed by the command rather than
/// given to this app: nothing above it belongs to the session, so nothing above it is touched.
/// The handle the identity was checked on is the handle the root is ended through, so a number
/// reused between the check and the stop cannot redirect the kill.
pub fn kill_own_tree(
    pid: u32,
    windows: &[CreatedWindow],
    job: Option<&TrackingJob>,
) -> Result<(), String> {
    if pid == 0 || pid == std::process::id() {
        return Err("that pid is not a shell the agent started".to_string());
    }
    if windows.is_empty() {
        return Err(format!(
            "the launch time of process {pid} was not recorded, so it cannot be stopped"
        ));
    }
    #[cfg(windows)]
    {
        kill_own_tree_owned(
            pid,
            windows,
            job.ok_or("cannot verify this Pi session's process ownership")?,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = job;
        Err("stopping a process is only implemented on Windows".to_string())
    }
}

/// End a printed pid and its own subtree, checked and terminated through one held handle.
#[cfg(windows)]
fn kill_own_tree_owned(
    pid: u32,
    windows: &[CreatedWindow],
    job: &TrackingJob,
) -> Result<(), String> {
    let handle = open_for_stop(pid)?;
    if shell_access(
        pid,
        windows,
        &handle,
        |h| creation_ms(h.0),
        |h| job.contains(h),
    ) != ShellAccess::Stop
    {
        return Err(format!(
            "cannot verify process {pid} belongs to this Pi launch"
        ));
    }
    let targets = verified_descendants(pid, creation_ticks(handle.0)?, false, Some(job))?;
    let mut failures = Vec::new();
    for (target, handle) in targets
        .into_iter()
        .rev()
        .chain(std::iter::once((pid, handle)))
    {
        if let Err(error) = stop_handle(target, &handle) {
            failures.push(error);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// Capture the cutoff before reading parent links so a later replacement cannot inherit one.
#[cfg(windows)]
fn verified_descendants(
    pid: u32,
    born: u64,
    direct_only: bool,
    shell_job: Option<&TrackingJob>,
) -> Result<Vec<(u32, OwnedProcess)>, String> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    let mut now = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: the system writes one FILETIME to this live local.
    unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
    let cutoff = filetime_ticks(now);
    let rows = snapshot_checked()?;
    if let Some(job) = shell_job {
        let parent = rows.iter().find(|row| row.0 == pid).map(|row| row.1);
        if !excludes_owner(pid, parent, job.owner, job.shim) {
            return Err("cannot exclude the Pi owner from this stop".into());
        }
    }
    descendant_handles(&rows, pid, born, cutoff, direct_only, |target| {
        let handle = open_for_stop(target)?;
        if shell_job.is_some_and(|job| target == job.owner || !job.contains(&handle)) {
            return Err(format!("cannot verify Pi ownership of descendant {target}"));
        }
        Ok((creation_ticks(handle.0)?, handle))
    })
}

#[cfg(any(windows, test))]
fn descendant_handles<H>(
    rows: &[(u32, u32, String)],
    root: u32,
    born: u64,
    cutoff: u64,
    direct_only: bool,
    mut acquire: impl FnMut(u32) -> Result<(u64, H), String>,
) -> Result<Vec<(u32, H)>, String> {
    let mut parents = HashMap::from([(root, born)]);
    let mut pending = vec![root];
    let mut targets = Vec::new();
    while let Some(parent) = pending.pop() {
        for (pid, _, _) in rows.iter().filter(|row| row.1 == parent) {
            if *pid == 0 || *pid == std::process::id() || parents.contains_key(pid) {
                return Err(format!("invalid process tree at PID {pid}"));
            }
            let (created, handle) = acquire(*pid)?;
            if created >= cutoff {
                return Err(format!(
                    "process {pid} changed after the process table cutoff"
                ));
            }
            // Windows keeps the original parent number, even when it now names a newer process.
            if created <= parents[&parent] {
                continue;
            }
            parents.insert(*pid, created);
            if !direct_only {
                pending.push(*pid);
            }
            targets.push((*pid, handle));
        }
    }
    Ok(targets)
}

#[cfg(windows)]
fn open_for_stop(pid: u32) -> Result<OwnedProcess, String> {
    use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
    use windows_sys::Win32::System::Threading::{
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };
    open_process(
        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE,
        pid,
    )
    .ok_or_else(|| format!("cannot open process {pid}"))
}

#[cfg(windows)]
fn stop_handle(pid: u32, handle: &OwnedProcess) -> Result<(), String> {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
    // SAFETY: the owned handle has terminate and synchronize access; it is never reopened by PID.
    unsafe {
        if WaitForSingleObject(handle.0, 0) == WAIT_OBJECT_0 {
            return Ok(());
        }
        // An already-exiting process can refuse termination before its handle is signaled.
        let failure = (TerminateProcess(handle.0, 1) == 0).then(std::io::Error::last_os_error);
        if WaitForSingleObject(handle.0, 2_000) != WAIT_OBJECT_0 {
            if let Some(error) = failure {
                return Err(format!("cannot stop process {pid}: {error}"));
            }
            return Err(format!("process {pid} did not exit after being stopped"));
        }
    }
    Ok(())
}

/// The processes under `root`, from a parent-pid table.
#[cfg(test)]
fn tree(rows: &[(u32, u32, String)], root: u32) -> Vec<Process> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let names: HashMap<u32, String> = rows
        .iter()
        .map(|(pid, _, name)| (*pid, name.clone()))
        .collect();
    for (pid, parent, _) in rows {
        children.entry(*parent).or_default().push(*pid);
    }
    let mut out = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        for child in children.get(&current).into_iter().flatten() {
            if !seen.insert(*child) {
                continue;
            }
            out.push(Process {
                pid: *child,
                name: names.get(child).cloned().unwrap_or_default(),
            });
            stack.push(*child);
        }
    }
    out
}

/// Whether `pid` runs under `ancestor`.
#[cfg(test)]
fn under(rows: &[(u32, u32, String)], pid: u32, ancestor: u32) -> bool {
    let parents: HashMap<u32, u32> = rows
        .iter()
        .map(|(pid, parent, _)| (*pid, *parent))
        .collect();
    let mut current = pid;
    // A process tree is shallow, and a cycle would be a broken table rather than a real tree.
    for _ in 0..64 {
        match parents.get(&current) {
            Some(parent) if *parent != 0 => {
                if *parent == ancestor {
                    return true;
                }
                current = *parent;
            }
            _ => return false,
        }
    }
    false
}

#[cfg(windows)]
fn snapshot() -> Vec<(u32, u32, String)> {
    // The panel has no way to report a table failure, and hiding rows is the safe direction for
    // display. The close paths use `snapshot_checked` so an empty table is never taken as proof.
    snapshot_checked().unwrap_or_default()
}

#[cfg(windows)]
fn snapshot_checked() -> Result<Vec<(u32, u32, String)>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    // Process32NextW answers this when the walk reaches its end; it is not a table failure.
    const ERROR_NO_MORE_FILES: i32 = 18;

    let mut rows = Vec::new();
    // SAFETY: the snapshot handle is closed before returning, every `PROCESSENTRY32W` is a zeroed
    // value of the type the call expects with `dwSize` set, and `szExeFile` is read only up to its
    // first NUL.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "cannot read the process table: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(handle, &mut entry) != 0;
        if !more {
            let error = std::io::Error::last_os_error();
            CloseHandle(handle);
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                return Ok(rows);
            }
            return Err(format!("cannot read the process table: {error}"));
        }
        while more {
            let end = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            rows.push((
                entry.th32ProcessID,
                entry.th32ParentProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..end]),
            ));
            more = Process32NextW(handle, &mut entry) != 0;
        }
        let error = std::io::Error::last_os_error();
        CloseHandle(handle);
        if error.raw_os_error() != Some(ERROR_NO_MORE_FILES) {
            return Err(format!("cannot read the process table: {error}"));
        }
    }
    Ok(rows)
}

/// A process handle that is closed when it goes out of scope.
#[cfg(windows)]
#[derive(Debug)]
struct OwnedProcess(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a Windows process handle can be moved across threads; ownership stays unique.
#[cfg(windows)]
unsafe impl Send for OwnedProcess {}

#[cfg(windows)]
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed exactly once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(windows)]
fn open_process(access: u32, pid: u32) -> Option<OwnedProcess> {
    use windows_sys::Win32::System::Threading::OpenProcess;

    // SAFETY: the returned handle is either null or owned by the caller from here on.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    (!handle.is_null()).then_some(OwnedProcess(handle))
}

/// When an open process started, in milliseconds since the Unix epoch.
#[cfg(windows)]
fn creation_ms(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<u64> {
    const EPOCH_MS: u64 = 11_644_473_600_000;
    (creation_ticks(handle).ok()? / 10_000).checked_sub(EPOCH_MS)
}

#[cfg(windows)]
fn filetime_ticks(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

#[cfg(windows)]
fn creation_ticks(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<u64, String> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exited = creation;
    let mut kernel = creation;
    let mut user = creation;
    // SAFETY: the handle is open, the four `FILETIME` values are live locals, and the call only
    // writes them.
    let ok = unsafe { GetProcessTimes(handle, &mut creation, &mut exited, &mut kernel, &mut user) };
    if ok == 0 {
        return Err(format!(
            "cannot read process creation time: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(filetime_ticks(creation))
}

/// The process table, which this build only reads on Windows.
///
/// The listing is `CreateToolhelp32Snapshot` and the ending is `TerminateProcess`; on any other
/// platform both are absent, and an empty table is the honest answer: nothing can be shown as
/// running under pi, and a stop is refused rather than pretended. That is a real limitation of
/// the pi shell rows off Windows, not an accident of this file - see `docs/architecture.md`, which
/// says so where the panel's data sources are described.
#[cfg(not(windows))]
fn snapshot() -> Vec<(u32, u32, String)> {
    Vec::new()
}

#[cfg(not(windows))]
fn snapshot_checked() -> Result<Vec<(u32, u32, String)>, String> {
    Err("the process table is only implemented on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_pid_cannot_keep_its_snapshot_parent_link() {
        let rows = vec![row(10, 0, "root"), row(11, 10, "old child")];
        let handles = descendant_handles(&rows, 10, 100, 200, false, |pid| {
            assert_eq!(pid, 11);
            Ok((201, "replacement handle"))
        });
        assert!(
            handles.is_err(),
            "a replacement born after the snapshot is not a target"
        );
    }

    #[test]
    fn a_parent_link_to_a_newer_pid_does_not_authorize_the_old_subtree() {
        let rows = vec![
            row(11, 10, "older child"),
            row(12, 11, "older grandchild"),
            row(13, 10, "current child"),
            row(14, 13, "current grandchild"),
        ];
        let handles = descendant_handles(&rows, 10, 100, 200, false, |pid| {
            Ok((
                match pid {
                    11 => 70,
                    12 => 80,
                    13 => 120,
                    14 => 140,
                    _ => unreachable!(),
                },
                pid,
            ))
        })
        .expect("the stale branch is ignored");
        assert_eq!(handles, vec![(13, 13), (14, 14)]);
    }

    #[test]
    fn wave_a_direct_shim_capture_never_opens_background_grandchildren() {
        let rows = vec![row(11, 10, "pi"), row(12, 11, "background shell")];
        let captured = descendant_handles(&rows, 10, 100, 200, true, |pid| {
            assert_eq!(pid, 11);
            Ok((110, "owned pi handle"))
        })
        .unwrap();
        assert_eq!(captured, vec![(11, "owned pi handle")]);
    }

    fn row(pid: u32, parent: u32, name: &str) -> (u32, u32, String) {
        (pid, parent, name.to_string())
    }

    #[test]
    fn the_tree_is_everything_under_the_root_and_nothing_beside_it() {
        // Measured on this machine: a pi session's timer shells were children of the bash tool's
        // shell, which is a child of the pi process - two levels down, and mixed in with every
        // other process on the machine.
        let rows = vec![
            row(10, 0, "pi.exe"),
            row(11, 10, "bash.exe"),
            row(12, 11, "sleep.exe"),
            row(13, 11, "tail.exe"),
            row(20, 0, "explorer.exe"),
            row(21, 20, "notepad.exe"),
        ];
        let found: Vec<u32> = tree(&rows, 10).into_iter().map(|item| item.pid).collect();
        assert_eq!(found.len(), 3);
        assert!(found.contains(&11) && found.contains(&12) && found.contains(&13));
        assert!(!found.contains(&21));
        assert_eq!(tree(&rows, 10)[1].name, "sleep.exe");
    }

    #[test]
    fn a_pid_from_another_tree_is_not_ours() {
        let rows = vec![
            row(10, 0, "pi.exe"),
            row(11, 10, "bash.exe"),
            row(21, 20, "notepad.exe"),
        ];
        assert!(under(&rows, 11, 10));
        assert!(!under(&rows, 21, 10));
        assert!(!under(&rows, 10, 10));
    }

    #[test]
    fn a_cycle_in_the_table_does_not_hang_the_walk() {
        // A pid table is not a promise; a broken one must end rather than spin.
        let rows = vec![row(1, 2, "a"), row(2, 1, "b")];
        assert!(!under(&rows, 1, 99));
    }

    #[test]
    fn a_process_is_ours_only_inside_the_recorded_call_and_result_window() {
        // The call time is the lower bound and the result time is the upper one. A process that
        // already existed when the call began can never be the one the command started, and one
        // created after the result was written is a reused number.
        let window = CreatedWindow::new(1_000, 2_000).expect("window");
        assert!(window.contains(1_000));
        assert!(window.contains(1_500));
        assert!(window.contains(2_000));
        assert!(!window.contains(999));
        assert!(!window.contains(2_001));
    }

    #[test]
    fn a_window_without_two_ordered_recorded_timestamps_is_refused() {
        // Missing, zero and invalid timestamps are not a licence to trust a number: they are the
        // absence of the record that makes a stop safe.
        assert!(CreatedWindow::new(0, 1_000).is_none());
        assert!(CreatedWindow::new(1_000, 0).is_none());
        assert!(CreatedWindow::new(-1, 1_000).is_none());
        assert!(CreatedWindow::new(2_000, 1_000).is_none());
        assert!(CreatedWindow::new(1_000, 2_000).is_some());
    }

    #[test]
    fn no_recorded_window_is_not_a_trusted_process() {
        let window = CreatedWindow::new(1, i64::MAX).expect("window");
        let access = |pid, windows: &[CreatedWindow]| {
            shell_access(pid, windows, &(), |_| Some(1000), |_| true)
        };
        assert_eq!(access(0, &[window]), ShellAccess::Hidden);
        assert_eq!(access(std::process::id(), &[window]), ShellAccess::Hidden);
        assert_eq!(access(42, &[]), ShellAccess::Hidden);
    }

    #[test]
    fn wave_a_reused_pid_in_window_must_be_in_our_job_on_the_checked_handle() {
        let window = CreatedWindow::new(1000, 2000).unwrap();
        let access = |handle: &(u64, Option<u32>)| {
            shell_access(
                77,
                &[window],
                handle,
                |h| Some(h.0),
                |h| std::ptr::eq(h, handle) && h.1 == Some(3),
            )
        };
        assert_eq!(access(&(1500, Some(3))), ShellAccess::Stop);
        assert_eq!(access(&(1500, Some(4))), ShellAccess::ReadOnly);
        assert_eq!(access(&(1500, None)), ShellAccess::ReadOnly);
        assert_eq!(access(&(999, Some(3))), ShellAccess::Hidden);
        assert_eq!(access(&(2001, Some(3))), ShellAccess::Hidden);
    }

    #[test]
    fn the_app_itself_can_never_be_the_target() {
        let window = CreatedWindow::new(1, i64::MAX).expect("window");
        assert!(kill_own_tree(0, &[window], None).is_err());
        assert!(kill_own_tree(std::process::id(), &[window], None).is_err());
        assert!(kill_own_tree(42, &[], None).is_err());
        assert!(!excludes_owner(7, None, 7, false));
        assert!(!excludes_owner(8, Some(7), 7, true));
        assert!(!excludes_owner(8, None, 7, true));
        assert!(excludes_owner(9, Some(8), 7, true));
    }
}
