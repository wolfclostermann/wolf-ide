//! A Windows job object: the processes put in it, and those they start.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, GetLastError};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, QueryInformationJobObject,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
};

/// Closing the handle, also by `wi` ending, leaves the processes running.
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Job> {
        // SAFETY: no attributes and no name are allowed; the handle is checked, then owned.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Job(OwnedHandle::from_raw_handle(job)))
        }
    }

    /// Let a program start another outside the job, if it asks for that. Without this, asking
    /// makes the start fail. A job that this one is within keeps the other, unless it allows this
    /// as well.
    pub fn allow_breakaway(&self) -> io::Result<()> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: the job handle is open, and `limits` is what this class takes.
        let done = unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Put the process with this open handle in it. What it starts from now on is in it too.
    pub fn assign(&self, process: RawHandle) -> io::Result<()> {
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// End every process in it, and in the jobs within it.
    pub fn terminate(&self) {
        // SAFETY: the job handle is open.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }

    /// End the process `pid`, if it is (still) in the job: the number may belong to another by now.
    pub fn terminate_one(&self, pid: u32) {
        // SAFETY: the handle is checked, then owned; both are open for the calls.
        unsafe {
            let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
            let process = OpenProcess(access, 0, pid);
            if process.is_null() {
                return;
            }
            let process = OwnedHandle::from_raw_handle(process);
            let mut ours = 0;
            let job = self.0.as_raw_handle();
            if IsProcessInJob(process.as_raw_handle(), job, &mut ours) != 0 && ours != 0 {
                TerminateProcess(process.as_raw_handle(), 1);
            }
        }
    }

    /// The processes in it now, and in the jobs within it.
    pub fn pids(&self) -> io::Result<Vec<u32>> {
        let header = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        // Of `usize`, for the alignment of the list.
        let mut buffer = vec![0usize; 128];
        loop {
            // SAFETY: the job handle is open, and the size given is the buffer's.
            let done = unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    size_of_val(&buffer[..]) as u32,
                    std::ptr::null_mut(),
                )
            };
            if done != 0 {
                break;
            }
            // SAFETY: only reads the thread's last error.
            if unsafe { GetLastError() } != ERROR_MORE_DATA || buffer.len() > 1 << 20 {
                return Err(io::Error::last_os_error());
            }
            buffer = vec![0; buffer.len() * 4];
        }
        // SAFETY: the buffer is aligned for the struct and larger, and was filled in.
        let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
        let count = list.NumberOfProcessIdsInList as usize;
        let ids = buffer.iter().skip(header / size_of::<usize>()).take(count);
        Ok(ids.map(|&pid| pid as u32).collect())
    }
}
