//! Windows Job Object with KILL_ON_JOB_CLOSE for child process trees.
//! Dropping the handle kills the whole tree, the only reliable orphan guard
//! on Windows.

use std::io;
use std::mem::{size_of, size_of_val, zeroed};

use windows_sys::Win32::Foundation::{CloseHandle, FALSE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

pub struct ProcessJob {
    handle: HANDLE,
}

unsafe impl Send for ProcessJob {}
unsafe impl Sync for ProcessJob {}

impl ProcessJob {
    fn create_empty() -> io::Result<Self> {
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() || job == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let e = io::Error::last_os_error();
                CloseHandle(job);
                return Err(e);
            }

            Ok(Self { handle: job })
        }
    }

    pub fn create_for(pid: u32) -> io::Result<Self> {
        let job = Self::create_empty()?;
        unsafe {
            let process = OpenProcess(PROCESS_TERMINATE | PROCESS_SET_QUOTA, FALSE, pid);
            if process.is_null() {
                return Err(io::Error::last_os_error());
            }

            let assign = AssignProcessToJobObject(job.handle, process);
            let error = if assign == 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };
            CloseHandle(process);
            if let Some(error) = error {
                return Err(error);
            }

            Ok(job)
        }
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        // SAFETY: the borrowed job owns this handle until Drop.
        if unsafe { TerminateJobObject(self.handle, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> io::Result<bool> {
        // SAFETY: the output matches the requested accounting class and the job remains borrowed.
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = zeroed();
            if QueryInformationJobObject(
                self.handle,
                JobObjectBasicAccountingInformation,
                &mut info as *mut _ as *mut _,
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(info.ActiveProcesses == 0)
        }
    }
}

/// A launcher assigned atomically at creation, including all non-breakaway descendants.
pub(crate) struct JobProcess {
    process: std::os::windows::io::OwnedHandle,
    job: ProcessJob,
}

impl JobProcess {
    pub(crate) fn launcher_exited(&self) -> io::Result<bool> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn job_empty(&self) -> io::Result<bool> {
        self.job.is_empty()
    }
    pub(crate) fn terminate(&self) -> io::Result<()> {
        self.job.terminate()
    }
}

/// One owned child, its pipes, and - when asked for - its stderr.
pub(crate) struct OwnedChild {
    pub process: JobProcess,
    pub writer: std::io::PipeWriter,
    pub reader: std::io::PipeReader,
    /// Present only when the caller asked for stderr. A reader that never drains this pipe blocks a
    /// chatty child, which is why the default sends stderr to NUL.
    // `dead_code` until the live runtime (plan 2) reads the captured pipe; the library build has no
    // caller of this field yet, and the test that does read it is not part of that build.
    #[allow(dead_code)]
    pub errors: Option<std::io::PipeReader>,
}

/// No process is created unless Windows accepts the job and explicit inheritance attributes.
pub(crate) fn spawn_owned(
    application: &std::ffi::OsStr,
    command_line: &std::ffi::OsStr,
    cwd: &std::path::Path,
) -> io::Result<(JobProcess, std::io::PipeWriter, std::io::PipeReader)> {
    let child = spawn_owned_with(application, command_line, cwd, &[], false)?;
    Ok((child.process, child.writer, child.reader))
}

/// The same, with environment variables layered over this process's own and, optionally, stderr
/// captured instead of discarded.
///
/// `env` is added to the inherited block rather than replacing it: a child that lost `PATH` could
/// not find the interpreter it was started with. The block is sorted the way
/// `CREATE_UNICODE_ENVIRONMENT` requires.
pub(crate) fn spawn_owned_with(
    application: &std::ffi::OsStr,
    command_line: &std::ffi::OsStr,
    cwd: &std::path::Path,
    env: &[(std::ffi::OsString, std::ffi::OsString)],
    capture_stderr: bool,
) -> io::Result<OwnedChild> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, TRUE};
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess,
        InitializeProcThreadAttributeList, UpdateProcThreadAttribute, CREATE_NO_WINDOW,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
        STARTF_USESTDHANDLES, STARTUPINFOEXW,
    };

    fn wide(value: &std::ffi::OsStr) -> io::Result<Vec<u16>> {
        let mut value: Vec<u16> = value.encode_wide().collect();
        if value.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NUL in process argument",
            ));
        }
        value.push(0);
        Ok(value)
    }

    fn inheritable(handle: HANDLE) -> io::Result<OwnedHandle> {
        let mut copy = std::ptr::null_mut();
        // SAFETY: duplicate only a borrowed live pipe/file handle into this process.
        unsafe {
            if DuplicateHandle(
                GetCurrentProcess(),
                handle,
                GetCurrentProcess(),
                &mut copy,
                0,
                TRUE,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(OwnedHandle::from_raw_handle(copy))
        }
    }

    /// The inherited environment with `overrides` layered on, as the NUL-separated UTF-16 block
    /// `CreateProcessW` takes.
    fn environment_block(
        overrides: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> io::Result<Vec<u16>> {
        let mut merged: Vec<(std::ffi::OsString, std::ffi::OsString)> = Vec::new();
        for (key, value) in std::env::vars_os() {
            let overridden = overrides.iter().any(|(name, _)| {
                name.to_string_lossy()
                    .eq_ignore_ascii_case(&key.to_string_lossy())
            });
            if !overridden {
                merged.push((key, value));
            }
        }
        merged.extend(overrides.iter().cloned());
        // Windows expects the block sorted case-insensitively by name.
        merged.sort_by(|left, right| {
            left.0
                .to_string_lossy()
                .to_lowercase()
                .cmp(&right.0.to_string_lossy().to_lowercase())
        });
        let mut block: Vec<u16> = Vec::new();
        for (key, value) in merged {
            let mut entry = key;
            entry.push("=");
            entry.push(value);
            block.extend(entry.encode_wide());
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    struct Attributes {
        storage: Vec<usize>,
    }
    impl Attributes {
        fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.storage.as_mut_ptr().cast()
        }
    }
    impl Drop for Attributes {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.ptr()) };
        }
    }

    let application = wide(application)?;
    let mut command_line = wide(command_line)?;
    let cwd = wide(cwd.as_os_str())?;
    let job = ProcessJob::create_empty()?;
    let (input, writer) = std::io::pipe()?;
    let (reader, output) = std::io::pipe()?;
    let (errors, error_output) = std::io::pipe()?;
    let discarded = if capture_stderr {
        None
    } else {
        Some(std::fs::OpenOptions::new().write(true).open("NUL")?)
    };
    let input = inheritable(input.as_raw_handle())?;
    let output = inheritable(output.as_raw_handle())?;
    let error_handle = if capture_stderr {
        inheritable(error_output.as_raw_handle())?
    } else {
        inheritable(discarded.as_ref().expect("NUL").as_raw_handle())?
    };
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        error_handle.as_raw_handle(),
    ];
    let jobs = [job.handle];
    let environment = if env.is_empty() {
        None
    } else {
        Some(environment_block(env)?)
    };

    // SAFETY: all buffers and attribute values stay alive through CreateProcessW and list deletion.
    // The job handle is non-inheritable and its limits do not permit any form of breakaway.
    unsafe {
        let mut bytes = 0;
        InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut storage = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        if InitializeProcThreadAttributeList(storage.as_mut_ptr().cast(), 2, 0, &mut bytes) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = Attributes { storage };
        for (attribute, value, size) in [
            (
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_ptr().cast(),
                size_of_val(&handles),
            ),
            (
                PROC_THREAD_ATTRIBUTE_JOB_LIST,
                jobs.as_ptr().cast(),
                size_of_val(&jobs),
            ),
        ] {
            if UpdateProcThreadAttribute(
                attributes.ptr(),
                0,
                attribute as usize,
                value,
                size,
                std::ptr::null_mut(),
                std::ptr::null(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = handles[0];
        startup.StartupInfo.hStdOutput = handles[1];
        startup.StartupInfo.hStdError = handles[2];
        startup.lpAttributeList = attributes.ptr();
        let mut process: PROCESS_INFORMATION = zeroed();
        let environment_pointer = environment
            .as_ref()
            .map_or(std::ptr::null(), |block| block.as_ptr().cast());
        if CreateProcessW(
            application.as_ptr(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            TRUE,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
            environment_pointer,
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let process_handle = OwnedHandle::from_raw_handle(process.hProcess);
        let _thread_handle = OwnedHandle::from_raw_handle(process.hThread);
        Ok(OwnedChild {
            process: JobProcess {
                process: process_handle,
                job,
            },
            writer,
            reader,
            errors: capture_stderr.then_some(errors),
        })
    }
}

impl Drop for ProcessJob {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn create_for_invalid_pid_errors() {
        match ProcessJob::create_for(0xFFFFFFFE) {
            Err(_) => {}
            Ok(_) => panic!("invalid pid must error"),
        }
    }

    #[test]
    fn drop_kills_assigned_process_tree() {
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping -n 30 127.0.0.1 > nul"])
            .spawn()
            .expect("spawn cmd.exe");

        let job = ProcessJob::create_for(child.id()).expect("create job");
        drop(job);

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait().expect("try_wait") {
                Some(_) => break,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    panic!("child survived 3s after ProcessJob drop");
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }

    /// The recorder the owned-spawn test starts: it prints one environment variable and one stderr
    /// line, then exits. Inert unless the test asks for it by name.
    #[test]
    #[ignore = "child process used only by the owned-spawn test"]
    fn owned_spawn_recorder() {
        println!(
            "VERTA_OWNED:{}",
            std::env::var("VERTA_OWNED_VALUE").unwrap_or_default()
        );
        eprintln!("VERTA_OWNED_ERR");
    }

    #[cfg(windows)]
    #[test]
    fn an_owned_child_sees_the_environment_it_was_given_and_its_stderr_is_readable() {
        let executable = std::env::current_exe().expect("test binary");
        let line = format!(
            "\"{}\" --exact modules::proc::job::tests::owned_spawn_recorder --ignored --nocapture",
            executable.display()
        );
        let child = spawn_owned_with(
            executable.as_os_str(),
            std::ffi::OsStr::new(&line),
            &std::env::temp_dir(),
            &[(
                std::ffi::OsString::from("VERTA_OWNED_VALUE"),
                std::ffi::OsString::from("set-by-the-parent"),
            )],
            true,
        )
        .expect("owned child");
        let mut output = String::new();
        std::io::Read::read_to_string(
            &mut std::io::BufReader::new(child.reader),
            &mut output,
        )
        .expect("stdout");
        assert!(output.contains("VERTA_OWNED:set-by-the-parent"), "{output}");
        let mut errors = String::new();
        std::io::Read::read_to_string(
            &mut std::io::BufReader::new(child.errors.expect("stderr pipe")),
            &mut errors,
        )
        .expect("stderr");
        assert!(errors.contains("VERTA_OWNED_ERR"), "{errors}");
        drop(child.process);
    }
}
