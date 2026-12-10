//! 원본 폴더 세션의 "바뀐 것"을 일을 마친 순간의 모습으로 고정해 둔다.
//! - 원본 폴더 세션은 따로 작업 폴더가 없어서 "시작 커밋 이후 그 폴더의 변경"을 그때그때 계산한다. 그러면 세션이 끝난 뒤
//!   다른 세션이나 사람이 한 커밋까지 그 세션이 바꾼 것으로 보인다.
//! - 그래서 세션이 일을 마칠 때(작업 중·확인 필요 → 끝난 상태) 그 순간의 변경을 `<FIT 데이터>\diffs\<세션ID>.json`에 써 두고,
//!   끝난 세션의 "바뀐 것"은 이 파일로 보여 준다. 이어 가기로 다시 일하는 동안은 전처럼 그때그때 계산한다.
//! - 같은 폴더에서 **동시에** 돈 다른 세션·사람의 변경은 여전히 섞인다 (폴더를 같이 쓰므로 구분할 수 없다).
//! - 사용자 git 저장소에는 아무것도 만들지 않는다 (diff 계산은 임시 index로, 결과는 FIT 데이터 폴더에).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use super::model::{SessionSnapshot, SessionStatus, WorkspaceKind};
use super::worktree::validate_session_id;
use super::worktree_service::{WorktreeDiff, WorktreeError, WorktreeService};

pub struct DiffStore {
    dir: PathBuf,
    /// 세션별 마지막으로 본 상태 (일을 마친 "순간"을 알아보려고)
    last: Mutex<HashMap<String, SessionStatus>>,
}

impl DiffStore {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.into(),
            last: Mutex::new(HashMap::new()),
        })
    }

    /// 세션 상태가 바뀔 때마다 부른다. 원본 폴더(git) 세션이 방금 일을 마쳤으면 그 순간의 변경을 따로 저장한다.
    /// git을 부르는 일이라 다른 스레드에서 한다.
    pub fn observe(self: &Arc<Self>, snapshot: &SessionSnapshot) {
        let previous = lock(&self.last).insert(snapshot.id.clone(), snapshot.status);
        let just_finished =
            snapshot.status.is_terminal() && previous.is_some_and(|p| !p.is_terminal());
        if !just_finished || snapshot.workspace != WorkspaceKind::Original {
            return;
        }
        let (Some(path), Some(base)) = (&snapshot.workspace_path, &snapshot.base_commit) else {
            return;
        };
        // git이 아닌 폴더는 시작 커밋이 빈 값이다.
        if base.is_empty() {
            return;
        }
        let store = self.clone();
        let (id, path, base) = (snapshot.id.clone(), PathBuf::from(path), base.clone());
        std::thread::spawn(move || {
            if let Err(e) = store.capture(&id, &path, &base) {
                tracing::warn!("세션 {id}의 바뀐 것을 저장하지 못했습니다: {e}");
            }
        });
    }

    /// 지금 `path`의 "`base` 이후 바뀐 것"을 계산해 세션 `id`의 것으로 저장한다.
    pub fn capture(&self, id: &str, path: &Path, base: &str) -> Result<(), String> {
        let file = self.file(id)?;
        let diff = WorktreeService::original_diff(path, base).map_err(|e| match e {
            WorktreeError::NotFound(m) | WorktreeError::Busy(m) | WorktreeError::Failed(m) => m,
        })?;
        let text = serde_json::to_string(&diff).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.dir).map_err(|e| format!("폴더를 만들지 못했습니다: {e}"))?;
        // 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다가 꺼져도 반쯤 쓴 파일이 남지 않게 한다.
        let temp = file.with_extension("json.tmp");
        fs::write(&temp, text).map_err(|e| format!("파일을 쓰지 못했습니다: {e}"))?;
        fs::rename(&temp, &file).map_err(|e| format!("파일을 바꾸지 못했습니다: {e}"))
    }

    /// 저장해 둔 "바뀐 것". 없거나 읽지 못하면 None.
    pub fn load(&self, id: &str) -> Option<WorktreeDiff> {
        let text = fs::read_to_string(self.file(id).ok()?).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// 세션을 목록에서 뺄 때 저장해 둔 것도 지운다.
    pub fn remove(&self, id: &str) {
        lock(&self.last).remove(id);
        if let Ok(file) = self.file(id) {
            let _ = fs::remove_file(file);
        }
    }

    /// `keep`에 없는 세션의 저장 파일을 지운다 (목록에서 빠진 세션의 파일이 쌓이지 않게, FIT를 켤 때 한 번).
    pub fn prune(&self, keep: &HashSet<String>) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let stale = path.extension().is_some_and(|e| e == "json")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|id| !keep.contains(id));
            if stale {
                let _ = fs::remove_file(path);
            }
        }
    }

    fn file(&self, id: &str) -> Result<PathBuf, String> {
        validate_session_id(id)?;
        Ok(self.dir.join(format!("{id}.json")))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
