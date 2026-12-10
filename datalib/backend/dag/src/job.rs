//! Windows: a step and everything it starts, held in one Job Object.
//!
//! The job is made with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so closing
//! its last handle ends every process in it. The runner holds the only
//! handle, so a runner that dies in any way, `TerminateProcess` included,
//! takes its steps with it: what the parent pipe does for a step on Unix.
//! A step's children join its job as they start.

use std::os::windows::io::{AsRawHandle, BorrowedHandle};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME};

/// Start a command with this, then hand its process to [`Job::hold`]:
/// nothing of the step runs before it is in the job.
pub const CREATE_SUSPENDED: u32 = windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

#[derive(Debug)]
pub struct Job(HANDLE);

// Safety: a job handle may be used and closed from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    /// Puts the suspended process `pid` (whose handle is `process`) in a
    /// new job, then lets it run.
    pub fn hold(process: BorrowedHandle<'_>, pid: u32) -> std::io::Result<Job> {
        // Safety: every call takes values or pointers to locals, and
        // each handle made here is owned by `job` or closed below.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Job(handle);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if AssignProcessToJobObject(job.0, process.as_raw_handle() as HANDLE) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            resume(pid)?;
            Ok(job)
        }
    }

    /// Ends every process in the job.
    pub fn end(&self) {
        // Safety: the handle is open until `drop`.
        unsafe {
            TerminateJobObject(self.0, 1);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Safety: ours, and closed once. Ends whatever is left in the job.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Resumes every thread of `pid`: a process started suspended has one.
fn resume(pid: u32) -> std::io::Result<()> {
    // Safety: the snapshot and each thread handle are closed before
    // returning; the entry is a local the calls fill.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let mut resumed = 0;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    if ResumeThread(thread) != u32::MAX {
                        resumed += 1;
                    }
                    CloseHandle(thread);
                }
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        if resumed == 0 {
            return Err(std::io::Error::other(format!(
                "found no thread of process {pid} to resume"
            )));
        }
        Ok(())
    }
}
