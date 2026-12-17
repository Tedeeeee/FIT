//! 세션 기록 저장: FIT에서 띄운 세션이 FIT를 껐다 켜도 목록에 남게 한다.
//! - FIT 안에서 띄운 세션만 다룬다. Orca·Claude 앱 같은 다른 프로그램의 세션은 읽지 않는다 (그쪽 기록은 그쪽 것).
//! - 세션마다 `<FIT 데이터>\sessions\<세션ID>.json` 파일 하나에 세션 스냅샷을 통째로 쓴다.
//! - 상태가 바뀌면 "바뀌었다"는 표시(`mark_dirty`)만 받고, 쓰는 스레드가 그때의 최신 상태를 세션 관리자에게 다시 물어 쓴다.
//!   그래서 여러 스레드가 거의 동시에 상태를 바꿔도 옛 상태가 새 상태를 덮지 않는다.
//!   물었을 때 세션이 없으면(목록에서 뺐으면) 파일을 지운다.
//! - 임시 파일에 다 쓴 뒤 이름을 바꿔서, 쓰다가 꺼져도 반쯤 쓴 파일이 남지 않는다.
//! - 읽지 못하는 파일은 건너뛰고 경고만 남긴다.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::thread;
use std::time::{Duration, Instant};

use super::guard::PermissionMode;
use super::model::SessionSnapshot;
use super::session_manager::{SessionError, SessionManager};
use super::worktree::validate_session_id;

/// 세션 기록 폴더 이름 (`<FIT 데이터>\sessions`).
pub const SESSIONS_DIR: &str = "sessions";

/// 저장해 둔 세션 기록에서 세션 권한 모드만 읽는다 (ADR-0012). 안전장치 hook은 FIT 서버 없이 명령마다 이걸 읽어서,
/// 사람이 모드를 바꾸면 돌고 있는 세션에도 다음 도구 호출부터 적용된다. 기록이 없거나 못 읽으면 기본 모드.
pub fn saved_permission_mode(dir: &Path, session_id: &str) -> PermissionMode {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ModeOnly {
        #[serde(default)]
        permission_mode: PermissionMode,
    }
    if validate_session_id(session_id).is_err() {
        return PermissionMode::default();
    }
    fs::read_to_string(dir.join(format!("{session_id}.json")))
        .ok()
        .and_then(|text| serde_json::from_str::<ModeOnly>(&text).ok())
        .map(|saved| saved.permission_mode)
        .unwrap_or_default()
}

/// 할 일이 없을 때 세션 관리자가 사라졌는지(테스트 등) 확인하는 간격. 사라졌으면 쓰는 스레드를 끝낸다.
const IDLE_CHECK: Duration = Duration::from_secs(5);

pub struct SessionStore {
    dir: PathBuf,
    shared: Arc<Shared>,
}

struct Shared {
    pending: Mutex<Pending>,
    changed: Condvar,
}

#[derive(Default)]
struct Pending {
    /// 다시 써야 하는 세션 ID
    dirty: BTreeSet<String>,
    /// 쓰는 스레드가 지금 쓰는 중인지
    writing: bool,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.into(),
            shared: Arc::new(Shared {
                pending: Mutex::new(Pending::default()),
                changed: Condvar::new(),
            }),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 저장해 둔 세션 전부 (만든 순서). 폴더가 없으면 빈 목록.
    pub fn load(&self) -> Vec<SessionSnapshot> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut list = Vec::new();
        for path in entries.flatten().map(|entry| entry.path()) {
            let Some(id) = session_id_of(&path) else {
                continue;
            };
            let parsed = fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    serde_json::from_str::<SessionSnapshot>(&text).map_err(|e| e.to_string())
                });
            match parsed {
                Ok(snapshot) if snapshot.id == id => list.push(snapshot),
                Ok(snapshot) => tracing::warn!(
                    "세션 기록 파일 이름과 안의 세션 ID가 달라 건너뜁니다: {} ({})",
                    path.display(),
                    snapshot.id
                ),
                Err(e) => tracing::warn!(
                    "세션 기록 파일을 읽지 못해 건너뜁니다: {} ({e})",
                    path.display()
                ),
            }
        }
        list.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        list
    }

    /// 이 세션을 다시 써야 한다고 표시한다 (실제로 쓰는 것은 쓰는 스레드).
    pub fn mark_dirty(&self, session_id: &str) {
        let mut pending = lock(&self.shared.pending);
        pending.dirty.insert(session_id.to_string());
        self.shared.changed.notify_all();
    }

    /// 쓰는 스레드를 띄운다. 세션 관리자가 사라지면 스레드도 끝난다.
    pub fn start(&self, manager: Weak<SessionManager>) {
        let shared = self.shared.clone();
        let dir = self.dir.clone();
        let spawned = thread::Builder::new()
            .name("fit-session-store".into())
            .spawn(move || write_loop(&shared, &dir, &manager));
        if let Err(e) = spawned {
            tracing::warn!("세션 기록을 저장하는 스레드를 띄우지 못했습니다: {e}");
        }
    }

    /// 표시해 둔 변경을 다 쓸 때까지 기다린다. 시간 안에 다 쓰면 true.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut pending = lock(&self.shared.pending);
        while !pending.dirty.is_empty() || pending.writing {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            pending = self
                .shared
                .changed
                .wait_timeout(pending, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

fn write_loop(shared: &Shared, dir: &Path, manager: &Weak<SessionManager>) {
    loop {
        let batch: Vec<String> = {
            let mut pending = lock(&shared.pending);
            while pending.dirty.is_empty() {
                if manager.strong_count() == 0 {
                    return;
                }
                pending = shared
                    .changed
                    .wait_timeout(pending, IDLE_CHECK)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            pending.writing = true;
            std::mem::take(&mut pending.dirty).into_iter().collect()
        };
        let Some(manager) = manager.upgrade() else {
            finish_batch(shared);
            return;
        };
        for id in batch {
            match manager.get_session(&id) {
                Ok(snapshot) => write_snapshot(dir, &snapshot),
                Err(SessionError::NotFound(_)) => remove_snapshot(dir, &id),
                Err(e) => tracing::warn!("세션 기록을 저장하지 못했습니다 ({id}): {e}"),
            }
        }
        drop(manager);
        finish_batch(shared);
    }
}

fn finish_batch(shared: &Shared) {
    lock(&shared.pending).writing = false;
    shared.changed.notify_all();
}

fn write_snapshot(dir: &Path, snapshot: &SessionSnapshot) {
    if validate_session_id(&snapshot.id).is_err() {
        return;
    }
    let result = fs::create_dir_all(dir)
        .and_then(|_| serde_json::to_string_pretty(snapshot).map_err(std::io::Error::other))
        .and_then(|text| {
            let temp = dir.join(format!("{}.json.tmp", snapshot.id));
            fs::write(&temp, text)?;
            fs::rename(&temp, dir.join(format!("{}.json", snapshot.id)))
        });
    if let Err(e) = result {
        tracing::warn!("세션 기록을 저장하지 못했습니다 ({}): {e}", snapshot.id);
    }
}

fn remove_snapshot(dir: &Path, session_id: &str) {
    if validate_session_id(session_id).is_err() {
        return;
    }
    match fs::remove_file(dir.join(format!("{session_id}.json"))) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!("세션 기록 파일을 지우지 못했습니다 ({session_id}): {e}"),
    }
}

/// `<세션ID>.json` 이름이면 세션 ID.
fn session_id_of(path: &Path) -> Option<String> {
    if path.extension()? != "json" {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    validate_session_id(id).ok()?;
    Some(id.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
