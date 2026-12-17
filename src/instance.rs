//! FIT는 데이터 폴더마다 하나만 뜬다 ([ADR-0013](../docs/adr/0013-tray-and-open-sessions.md)).
//! - 창을 닫아도 트레이에서 계속 도니, 사람이 fit.exe를 다시 켜는 일이 잦다. 두 번째 FIT가 뜨면
//!   같은 세션 기록 파일을 둘이 같이 쓰게 되므로, 두 번째는 먼저 뜬 FIT에 "창을 보여 달라"고만 하고 끝난다.
//! - Windows 이름 붙은 이벤트(`Local\FIT-instance-<데이터 폴더 해시>`) 하나로 한다.
//!   만들 때 이미 있으면 다른 FIT가 떠 있는 것이고, 그 이벤트를 켜면 먼저 뜬 FIT가 창을 보여 준다.
//! - 데이터 폴더(`LOCALAPPDATA`)가 다르면 따로 뜬다 (테스트 서버가 사용자 FIT와 부딪히지 않게).
//! - Windows가 아니면 막지 않는다 (늘 첫 실행).

use std::path::Path;
use std::time::Duration;

/// 이 데이터 폴더로 FIT를 띄워도 되는지.
pub enum Instance {
    /// 처음 뜬 FIT다. 끝날 때까지 들고 있는다 (놓으면 다음 실행이 첫 실행이 된다).
    First(InstanceGuard),
    /// 같은 데이터 폴더로 다른 FIT가 이미 떠 있다.
    Running(RunningInstance),
}

/// 이 데이터 폴더의 FIT 자리를 잡는다.
pub fn acquire(data_dir: &Path) -> Instance {
    imp::acquire(&instance_name(data_dir))
}

/// 데이터 폴더마다 다른 이벤트 이름. 같은 폴더면 구분자·대소문자·끝의 구분자가 달라도 같다.
fn instance_name(data_dir: &Path) -> String {
    let normalized = data_dir
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase();
    // 실행 파일 판이 달라도 같은 값이 나오게 표준 해시(SipHash 판에 따라 바뀔 수 있음) 대신 FNV-1a를 쓴다.
    let hash = normalized
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("Local\\FIT-instance-{hash:016x}")
}

/// 먼저 뜬 FIT가 들고 있는 자리. 복제하면 같은 자리를 함께 든다 (창 보이기 신호를 기다리는 스레드용).
#[derive(Clone)]
pub struct InstanceGuard(Option<std::sync::Arc<imp::Event>>);

impl InstanceGuard {
    /// 다른 실행이 창을 보여 달라고 할 때까지 기다린다 (`timeout`이 None이면 끝없이).
    /// 신호를 받았으면 true, 시간이 지났거나 기다릴 수 없으면 false.
    pub fn wait_show(&self, timeout: Option<Duration>) -> bool {
        match &self.0 {
            Some(event) => event.wait(timeout),
            None => false,
        }
    }
}

/// 이미 떠 있는 FIT.
pub struct RunningInstance(imp::Event);

impl RunningInstance {
    /// 떠 있는 FIT에 창을 보여 달라고 한다. 사람이 방금 켠 이 실행이 앞 창을 가져올 권한을 넘겨준다.
    pub fn ask_to_show(&self) {
        self.0.signal();
    }
}

#[cfg(windows)]
mod imp {
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    use super::{Instance, InstanceGuard, RunningInstance};

    /// 이름 붙은 자동 리셋 이벤트.
    pub struct Event(HANDLE);

    // HANDLE은 커널 객체 번호라 스레드 사이에서 옮겨도 안전하다.
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}

    pub fn acquire(name: &str) -> Instance {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // 자동 리셋(한 번 깨우면 다시 꺼짐), 처음엔 꺼진 채.
        let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr()) };
        if handle.is_null() {
            // 만들지 못하면 막지 않는다 (예전처럼 뜬다).
            tracing::warn!("FIT 중복 실행 확인을 하지 못했어요 ({name})");
            return Instance::First(InstanceGuard(None));
        }
        let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let event = Event(handle);
        if already {
            Instance::Running(RunningInstance(event))
        } else {
            Instance::First(InstanceGuard(Some(std::sync::Arc::new(event))))
        }
    }

    impl Event {
        pub fn wait(&self, timeout: Option<Duration>) -> bool {
            let millis = timeout.map_or(INFINITE, |t| {
                u32::try_from(t.as_millis()).unwrap_or(INFINITE - 1)
            });
            unsafe { WaitForSingleObject(self.0, millis) == WAIT_OBJECT_0 }
        }

        pub fn signal(&self) {
            unsafe {
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(self.0);
            }
        }
    }

    impl Drop for Event {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::time::Duration;

    use super::{Instance, InstanceGuard};

    pub struct Event;

    pub fn acquire(_name: &str) -> Instance {
        Instance::First(InstanceGuard(None))
    }

    impl Event {
        pub fn wait(&self, _timeout: Option<Duration>) -> bool {
            false
        }

        pub fn signal(&self) {}
    }
}

#[cfg(test)]
mod tests {
    use super::instance_name;
    use std::path::Path;

    #[test]
    fn 같은_데이터_폴더는_구분자와_대소문자가_달라도_같은_이름이고_다른_폴더는_다르다() {
        let a = instance_name(Path::new(r"C:\Users\me\AppData\Local\FIT"));
        assert_eq!(
            a,
            instance_name(Path::new("c:/users/ME/appdata/local/fit/"))
        );
        assert_ne!(a, instance_name(Path::new(r"C:\Temp\x\FIT")));
        assert!(a.starts_with("Local\\FIT-instance-"), "{a}");
    }
}
