//! The processes running under one of the agent processes this app started.
//!
//! pi has no background mode, so a shell it leaves running is an ordinary `bash` call that returned
//! while the process it started kept going - the only record of it is the pid the command printed.
//! A pid on its own proves nothing (it may have exited, or been reused), so it is checked against
//! the processes actually running under the pi child this app spawned. That same tree is what a
//! row's × terminates, which is why the check is a condition of both showing and stopping.

use std::collections::{HashMap, HashSet};

/// One running process, as the OS lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
}

/// The live processes under `root`, the root itself excluded.
pub fn descendants(root: u32) -> Vec<Process> {
    tree(&snapshot(), root)
}

/// Whether a process with this pid is running.
///
/// A pid on its own proves nothing - it may have exited, or been reused - but the agent stores
/// keep one for work that has no other handle, and "is that number still there" is what separates
/// a row from a memory of one.
pub fn running(pid: u32) -> bool {
    snapshot().iter().any(|row| row.0 == pid)
}

/// End `pid` and everything running under it.
///
/// `root` is the process the tree is allowed to come from: a pid that is not under it is refused,
/// so a stale or reused number can never take down something the agent did not start.
pub fn kill_tree(pid: u32, root: u32) -> Result<(), String> {
    let rows = snapshot();
    let owned: HashSet<u32> = tree(&rows, root).into_iter().map(|row| row.pid).collect();
    if !owned.contains(&pid) {
        return Err(format!("process {pid} is not running under the agent"));
    }
    // Deepest first: a parent that dies first leaves its children to be reparented, and the pids
    // this collected would then no longer name what the reader asked to stop.
    let mut targets: Vec<(usize, u32)> = rows
        .iter()
        .filter(|row| row.0 == pid || under(&rows, row.0, pid))
        .map(|row| (depth(&rows, row.0), row.0))
        .collect();
    targets.sort_unstable();
    targets.dedup();
    let mut failures = Vec::new();
    for (_, target) in targets.into_iter().rev() {
        if let Err(error) = terminate(target) {
            failures.push(error);
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

/// The processes under `root`, from a parent-pid table.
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
fn under(rows: &[(u32, u32, String)], pid: u32, ancestor: u32) -> bool {
    let parents: HashMap<u32, u32> = rows.iter().map(|(pid, parent, _)| (*pid, *parent)).collect();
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

/// How far `pid` sits below the root of its own chain.
fn depth(rows: &[(u32, u32, String)], pid: u32) -> usize {
    let parents: HashMap<u32, u32> = rows.iter().map(|(pid, parent, _)| (*pid, *parent)).collect();
    let mut current = pid;
    let mut steps = 0;
    for _ in 0..64 {
        match parents.get(&current) {
            Some(parent) if *parent != 0 => {
                current = *parent;
                steps += 1;
            }
            _ => break,
        }
    }
    steps
}

#[cfg(windows)]
fn snapshot() -> Vec<(u32, u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut rows = Vec::new();
    // SAFETY: the snapshot handle is closed before returning, every `PROCESSENTRY32W` is a zeroed
    // value of the type the call expects with `dwSize` set, and `szExeFile` is read only up to its
    // first NUL.
    unsafe {
        let handle = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if handle == INVALID_HANDLE_VALUE {
            return rows;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(handle, &mut entry) != 0;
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
        CloseHandle(handle);
    }
    rows
}

#[cfg(windows)]
fn terminate(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

    // SAFETY: the handle is closed before returning and `TerminateProcess` is given a live handle
    // this function opened for exactly that right.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return Err(format!("cannot open process {pid}"));
        }
        let ok = TerminateProcess(handle, 1);
        CloseHandle(handle);
        if ok == 0 {
            return Err(format!("cannot stop process {pid}"));
        }
    }
    Ok(())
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
fn terminate(_pid: u32) -> Result<(), String> {
    Err("stopping a process is only implemented on Windows".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let rows = vec![row(10, 0, "pi.exe"), row(11, 10, "bash.exe"), row(21, 20, "notepad.exe")];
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
}
