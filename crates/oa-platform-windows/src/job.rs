//! Child process trees that end with their owner (S7): a Job Object with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. An MCP server started through `cmd.exe /C npx …` is a tree
//! of three or four processes; killing the direct child (tokio's `kill_on_drop`) left the rest
//! running. Every process assigned to the job — and what it starts afterwards — ends when the job
//! handle closes.

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};

/// A job whose processes end when it is dropped.
pub struct KillOnCloseJob(HANDLE);

// SAFETY: a job handle is a kernel object handle, usable from any thread.
unsafe impl Send for KillOnCloseJob {}
// SAFETY: as above; the handle is only read after creation.
unsafe impl Sync for KillOnCloseJob {}

impl KillOnCloseJob {
    pub fn new() -> Result<KillOnCloseJob, String> {
        // SAFETY: an unnamed job with default security; the handle is owned by the result.
        let job = unsafe { CreateJobObjectW(None, windows_core::PCWSTR::null()) }
            .map_err(|e| format!("CreateJobObject: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is the structure this information class takes, alive for the call.
        let set = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&info).cast(),
                u32::try_from(std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(0),
            )
        };
        if let Err(e) = set {
            // SAFETY: closing the handle created above.
            unsafe {
                let _ = CloseHandle(job);
            }
            return Err(format!("SetInformationJobObject: {e}"));
        }
        Ok(KillOnCloseJob(job))
    }

    /// Put process `pid` (and everything it starts from now on) into the job.
    pub fn assign(&self, pid: u32) -> Result<(), String> {
        // SAFETY: a process handle with the rights AssignProcessToJobObject needs, closed below.
        let process = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) }
            .map_err(|e| format!("OpenProcess {pid}: {e}"))?;
        // SAFETY: both handles are valid for the call.
        let assigned = unsafe { AssignProcessToJobObject(self.0, process) };
        // SAFETY: the handle opened above.
        unsafe {
            let _ = CloseHandle(process);
        }
        assigned.map_err(|e| format!("AssignProcessToJobObject {pid}: {e}"))
    }

    /// A job for `pid`, or `None` (logged) when the system refuses one: the process then only
    /// gets the plain kill of its owner.
    pub fn for_pid(pid: u32) -> Option<KillOnCloseJob> {
        match KillOnCloseJob::new().and_then(|job| job.assign(pid).map(|()| job)) {
            Ok(job) => Some(job),
            Err(e) => {
                tracing::warn!(pid, error = %e, "child process not put into a job; its children may outlive it");
                None
            }
        }
    }
}

impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        // SAFETY: the handle created in `new`; closing it ends the job's processes.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of cmd.exe → ping ends when the job goes, grandchild included.
    #[test]
    fn a_process_tree_ends_with_its_job() {
        use std::os::windows::process::CommandExt;
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "ping -n 60 127.0.0.1 > NUL"])
            .creation_flags(0x0800_0000)
            .spawn()
            .expect("spawn");
        let job = KillOnCloseJob::new().expect("job");
        job.assign(child.id()).expect("assign");
        std::thread::sleep(std::time::Duration::from_millis(500));
        let pings = || {
            std::process::Command::new("tasklist")
                .args(["/FI", "IMAGENAME eq PING.EXE", "/NH"])
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .to_ascii_uppercase()
                        .matches("PING.EXE")
                        .count()
                })
                .unwrap_or(0)
        };
        let before = pings();
        assert!(before >= 1, "the grandchild runs");
        drop(job);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while pings() >= before && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(pings() < before, "the grandchild ended with the job");
        let _ = child.wait();
    }
}
