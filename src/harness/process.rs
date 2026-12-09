//! 자식 프로세스를 손자 프로세스까지 한 번에 정리할 수 있게 감싸는 모듈.
//! - Windows: Job Object에 넣고 `KILL_ON_JOB_CLOSE`를 걸어, 종료 요청이나 핸들 해제 시 묶인 프로세스를 모두 끝낸다.
//! - 그 밖의 OS: 새 프로세스 그룹으로 띄우고 그룹 전체에 SIGKILL을 보낸다.

use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(50);

pub enum WaitOutcome {
    Exited(ExitStatus),
    Cancelled,
    TimedOut,
}

pub struct KillableChild {
    child: Child,
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

impl KillableChild {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let child = command.spawn()?;
        #[cfg(windows)]
        let job = windows_job::Job::assign(&child);
        Ok(Self {
            child,
            #[cfg(windows)]
            job,
        })
    }

    pub fn child_mut(&mut self) -> &mut Child {
        &mut self.child
    }

    /// 프로세스가 끝나거나, 취소되거나, 제한 시간이 지날 때까지 기다린다. 취소·시간 초과면 트리 전체를 끝낸다.
    pub fn wait_until(
        &mut self,
        deadline: Instant,
        cancel_requested: &dyn Fn() -> bool,
    ) -> io::Result<WaitOutcome> {
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(WaitOutcome::Exited(status));
            }
            if cancel_requested() {
                self.kill_tree();
                return Ok(WaitOutcome::Cancelled);
            }
            if Instant::now() >= deadline {
                self.kill_tree();
                return Ok(WaitOutcome::TimedOut);
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    pub fn kill_tree(&mut self) {
        #[cfg(windows)]
        {
            match &self.job {
                Some(job) => job.terminate(),
                None => taskkill_tree(self.child.id()),
            }
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 다른 방식(PTY 등)으로 이미 띄운 프로세스를 PID로 묶어, 손자 프로세스까지 한 번에 끝낼 수 있게 한다.
/// Windows는 PID를 새 Job Object에 넣고(실패하면 taskkill로 대신), 그 밖의 OS는 프로세스 그룹 전체에 SIGKILL을 보낸다.
pub struct ProcessTree {
    pid: u32,
    #[cfg(windows)]
    job: Option<windows_job::Job>,
}

impl ProcessTree {
    pub fn attach(pid: u32) -> Self {
        Self {
            pid,
            #[cfg(windows)]
            job: windows_job::Job::assign_pid(pid),
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn kill(&self) {
        #[cfg(windows)]
        match &self.job {
            Some(job) => job.terminate(),
            None => taskkill_tree(self.pid),
        }
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.pid as i32), libc::SIGKILL);
        }
    }
}

#[cfg(windows)]
fn taskkill_tree(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output();
}

/// 파이프를 끝까지 읽되 앞쪽 `max_chars`자만 보관하고 전체 글자 수를 센다 (파이프 버퍼 교착 방지용 별도 스레드).
pub fn drain_capped(
    mut pipe: impl Read + Send + 'static,
    max_chars: usize,
) -> JoinHandle<(String, usize)> {
    thread::spawn(move || {
        let byte_budget = max_chars.saturating_mul(4);
        let mut kept = Vec::new();
        let mut total_chars = 0usize;
        let mut chunk = [0u8; 8192];
        while let Ok(read) = pipe.read(&mut chunk) {
            if read == 0 {
                break;
            }
            let bytes = &chunk[..read];
            total_chars += bytes.iter().filter(|b| (**b & 0xC0) != 0x80).count();
            let room = byte_budget.saturating_sub(kept.len());
            kept.extend_from_slice(&bytes[..read.min(room)]);
        }
        let text: String = String::from_utf8_lossy(&kept)
            .chars()
            .take(max_chars)
            .collect();
        (text, total_chars)
    })
}

#[cfg(windows)]
mod windows_job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    pub struct Job(HANDLE);

    // HANDLE은 커널 객체 번호라 스레드 사이에서 옮겨도 안전하다.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// 자식 프로세스를 새 Job에 넣는다. 실패하면 None (호출자가 taskkill로 대신 정리).
        pub fn assign(child: &Child) -> Option<Self> {
            Self::assign_handle(child.as_raw_handle() as HANDLE)
        }

        /// PID로 프로세스를 열어 새 Job에 넣는다. 열지 못하면 None.
        pub fn assign_pid(pid: u32) -> Option<Self> {
            unsafe {
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if process.is_null() {
                    return None;
                }
                let job = Self::assign_handle(process);
                CloseHandle(process);
                job
            }
        }

        fn assign_handle(process: HANDLE) -> Option<Self> {
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let job = Self(handle);
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let configured = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                let assigned = AssignProcessToJobObject(handle, process);
                (configured != 0 && assigned != 0).then_some(job)
            }
        }

        pub fn terminate(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
