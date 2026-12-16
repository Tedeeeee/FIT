//! 지시 되돌리기 ([ADR-0005](../../docs/adr/0005-turn-rollback.md)).
//! - 사람이 지시를 보낼 때마다(프롬프트 hook) FIT가 응답하기 **전에** 세션 폴더의 모습을 git tree로 찍어 둔다
//!   ("되돌리기 지점"). 에이전트는 hook이 끝나야 일을 시작하므로, 일하기 전 모습이 확실히 남는다.
//! - 찍는 법: 사람의 index를 임시로 복사한 뒤 `git add -A` → `git write-tree`. 사람의 스테이징·브랜치·ref는 건드리지 않고,
//!   tree hash만 `<FIT 데이터>\rollback\<세션ID>.json`에 남긴다. 무시된 파일(`.gitignore`)은 찍지도 되돌리지도 않는다.
//! - 파일 내용(blob)은 저장소의 `.git/objects`에 들어가지만 어떤 ref도 가리키지 않아, git 정리(`gc`)가 약 2주 뒤 지울 수 있다
//!   (사용자 결정 — 저장소에 ref를 만들지 않는 쪽). 지워졌으면 되돌리기는 이유를 말하고 실패한다.
//! - 되돌리기: 지점 뒤에 바뀐 파일만 그때 모습으로 되살리고(임시 index로 `checkout-index`), 그 뒤 생긴 파일은 지운다.
//!   커밋은 그대로 두고 알려 준다. 되돌리기 직전 모습도 지점으로 남겨 되돌린 것을 다시 되돌릴 수 있다.
//! - git이 아닌 폴더는 지점을 만들지 않는다.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::worktree::{
    FIT_SESSION_FILES, git, git_env, temp_index_copy, temp_index_path, validate_session_id,
};
use super::worktree_service::{FileChange, WorktreeError};
use crate::harness::event::Timestamp;
use crate::util::abbreviate;

/// 세션마다 남기는 지점 수 (오래된 것부터 버린다).
const MAX_POINTS: usize = 50;
/// 한 번에 `checkout-index`에 넘기는 파일 수 (명령 줄 길이 제한).
const CHECKOUT_CHUNK: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PointKind {
    /// 사람이 지시를 보내기 직전
    Turn,
    /// 되돌리기 직전 (되돌린 것을 취소할 때 쓴다)
    BeforeRollback,
}

/// 되돌리기 지점 하나.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePoint {
    pub id: u32,
    pub kind: PointKind,
    /// 몇 번째 지시 전인지 (`Turn`만, 이 세션 안에서 1부터)
    pub turn: u32,
    /// 그 지시 (claude만 알려 준다, 첫 줄·줄임)
    pub prompt: Option<String>,
    pub at: Timestamp,
    /// 그때 폴더 모습 (git tree)
    pub tree: String,
    /// 그때 HEAD 커밋 (빈 저장소면 빈 값)
    pub head: String,
}

/// 되돌리기 미리 보기: 무엇이 바뀌는지.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackPreview {
    pub point: RestorePoint,
    /// 지점 뒤에 바뀐 파일 (git 상태 글자: `A` 지점 뒤에 생김 → 지움, `M` 고침 → 되살림, `D` 지움 → 되살림)
    pub files: Vec<FileChange>,
    /// 지점 뒤에 생긴 커밋 (한 줄씩, 최근 것부터 최대 20개). 되돌려도 커밋은 남는다.
    pub commits_since: Vec<String>,
    /// 원본 폴더를 다른 세션·사람과 같이 쓰는 세션이면 true — 그들의 변경도 위 목록에 섞일 수 있다.
    pub shared_folder: bool,
}

/// 되돌린 결과.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackResult {
    pub point: RestorePoint,
    pub restored: Vec<FileChange>,
    /// 되돌리기 직전 모습 (이 지점으로 되돌리면 되돌리기를 취소한다)
    pub undo_point: RestorePoint,
    pub commits_since: Vec<String>,
}

pub struct RollbackStore {
    dir: PathBuf,
    /// 지점 파일 읽고 쓰기를 한 번에 하나씩
    lock: Mutex<()>,
}

impl RollbackStore {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        })
    }

    /// 지시를 보내기 직전 지점을 남긴다. git이 아닌 폴더면 Ok(None).
    pub fn take_turn_point(
        &self,
        session: &str,
        folder: &Path,
        prompt: Option<&str>,
    ) -> Result<Option<RestorePoint>, String> {
        if !is_git_folder(folder) {
            return Ok(None);
        }
        let (tree, head) = snapshot(folder)?;
        let prompt = prompt
            .map(|p| p.trim().lines().next().unwrap_or_default().to_string())
            .filter(|p| !p.is_empty())
            .map(|p| abbreviate(&p, 80));
        self.append(session, PointKind::Turn, prompt, tree, head)
            .map(Some)
    }

    /// 세션의 지점들 (최근 것부터).
    pub fn points(&self, session: &str) -> Vec<RestorePoint> {
        let _guard = lock(&self.lock);
        let mut points = self.read(session);
        points.reverse();
        points
    }

    /// 지점 `point`로 되돌리면 무엇이 바뀌는지.
    pub fn preview(
        &self,
        session: &str,
        point: u32,
        folder: &Path,
        shared_folder: bool,
    ) -> Result<RollbackPreview, WorktreeError> {
        let point = self.find(session, point)?;
        let (now, _) = snapshot(folder).map_err(WorktreeError::Failed)?;
        let top = toplevel(folder).map_err(WorktreeError::Failed)?;
        let files = changed_between(&top, &point.tree, &now)?;
        Ok(RollbackPreview {
            commits_since: commits_since(&top, &point.head),
            point,
            files,
            shared_folder,
        })
    }

    /// 지점 `point`로 되돌린다. `paths`를 주면 그 파일만 (미리 보기 목록 안에서).
    /// 먼저 지금 모습을 "되돌리기 직전" 지점으로 남긴다.
    pub fn restore(
        &self,
        session: &str,
        point: u32,
        folder: &Path,
        paths: Option<&[String]>,
    ) -> Result<RollbackResult, WorktreeError> {
        let point = self.find(session, point)?;
        let top = toplevel(folder).map_err(WorktreeError::Failed)?;
        let (now, head) = snapshot(folder).map_err(WorktreeError::Failed)?;
        let mut files = changed_between(&top, &point.tree, &now)?;
        if let Some(paths) = paths {
            let wanted: HashSet<&str> = paths.iter().map(String::as_str).collect();
            files.retain(|f| wanted.contains(f.path.as_str()));
        }
        let undo_point = self
            .append(session, PointKind::BeforeRollback, None, now, head)
            .map_err(WorktreeError::Failed)?;
        restore_files(&top, &point.tree, &files)?;
        Ok(RollbackResult {
            commits_since: commits_since(&top, &point.head),
            point,
            restored: files,
            undo_point,
        })
    }

    /// 세션을 목록에서 뺄 때 지점도 지운다.
    pub fn remove(&self, session: &str) {
        let _guard = lock(&self.lock);
        if let Ok(file) = self.file(session) {
            let _ = fs::remove_file(file);
        }
    }

    /// `keep`에 없는 세션의 지점 파일을 지운다 (FIT를 켤 때 한 번).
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

    fn find(&self, session: &str, point: u32) -> Result<RestorePoint, WorktreeError> {
        let _guard = lock(&self.lock);
        self.read(session)
            .into_iter()
            .find(|p| p.id == point)
            .ok_or_else(|| WorktreeError::NotFound(format!("되돌리기 지점 #{point}이 없습니다.")))
    }

    fn append(
        &self,
        session: &str,
        kind: PointKind,
        prompt: Option<String>,
        tree: String,
        head: String,
    ) -> Result<RestorePoint, String> {
        let _guard = lock(&self.lock);
        let file = self.file(session)?;
        let mut points = self.read(session);
        let point = RestorePoint {
            id: points.iter().map(|p| p.id).max().unwrap_or(0) + 1,
            kind,
            turn: match kind {
                PointKind::Turn => {
                    points
                        .iter()
                        .filter(|p| p.kind == PointKind::Turn)
                        .map(|p| p.turn)
                        .max()
                        .unwrap_or(0)
                        + 1
                }
                PointKind::BeforeRollback => 0,
            },
            prompt,
            at: Utc::now(),
            tree,
            head,
        };
        points.push(point.clone());
        if points.len() > MAX_POINTS {
            points.drain(..points.len() - MAX_POINTS);
        }
        let text = serde_json::to_string_pretty(&points).map_err(|e| e.to_string())?;
        fs::create_dir_all(&self.dir).map_err(|e| format!("폴더를 만들지 못했습니다: {e}"))?;
        // 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다가 꺼져도 반쯤 쓴 파일이 남지 않게 한다.
        let temp = file.with_extension("json.tmp");
        fs::write(&temp, text).map_err(|e| format!("파일을 쓰지 못했습니다: {e}"))?;
        fs::rename(&temp, &file).map_err(|e| format!("파일을 바꾸지 못했습니다: {e}"))?;
        Ok(point)
    }

    fn read(&self, session: &str) -> Vec<RestorePoint> {
        self.file(session)
            .ok()
            .and_then(|file| fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn file(&self, session: &str) -> Result<PathBuf, String> {
        validate_session_id(session)?;
        Ok(self.dir.join(format!("{session}.json")))
    }
}

fn is_git_folder(folder: &Path) -> bool {
    folder.is_dir()
        && git(folder, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|o| o.trim() == "true")
}

fn toplevel(folder: &Path) -> Result<PathBuf, String> {
    git(folder, &["rev-parse", "--show-toplevel"])
        .map(|o| PathBuf::from(o.trim()))
        .map_err(|e| format!("git 저장소를 찾지 못했습니다: {e}"))
}

/// 지금 폴더 모습을 git tree로 찍는다 → (tree, HEAD). 사람의 index는 복사본으로만 쓴다.
pub fn snapshot(folder: &Path) -> Result<(String, String), String> {
    let top = toplevel(folder)?;
    let head = git(&top, &["rev-parse", "--verify", "-q", "HEAD"])
        .map(|o| o.trim().to_string())
        .unwrap_or_default();
    let temp = temp_index_copy(&top)?;
    let env = [("GIT_INDEX_FILE", temp.as_os_str())];
    let tree = git_env(&top, &["add", "-A", "--", "."], &env)
        .map_err(|e| format!("폴더 모습을 찍지 못했습니다: {e}"))
        .and_then(|_| {
            git_env(&top, &["write-tree"], &env)
                .map(|o| o.trim().to_string())
                .map_err(|e| format!("폴더 모습을 찍지 못했습니다: {e}"))
        });
    let _ = fs::remove_file(&temp);
    Ok((tree?, head))
}

/// 두 tree 사이에 바뀐 파일 (FIT가 넣는 파일은 뺀다).
fn changed_between(top: &Path, from: &str, to: &str) -> Result<Vec<FileChange>, WorktreeError> {
    let out = git(
        top,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            from,
            to,
        ],
    )
    .map_err(|e| missing_or_failed(&e))?;
    let mut tokens = out.split('\0').filter(|t| !t.is_empty());
    let mut files = Vec::new();
    while let (Some(status), Some(path)) = (tokens.next(), tokens.next()) {
        if FIT_SESSION_FILES.contains(&path) {
            continue;
        }
        files.push(FileChange {
            status: status.to_string(),
            path: path.to_string(),
        });
    }
    Ok(files)
}

/// `files`를 `tree`의 모습으로: 지점 뒤에 생긴 파일(`A`)은 지우고, 나머지는 그때 내용으로 되살린다.
fn restore_files(top: &Path, tree: &str, files: &[FileChange]) -> Result<(), WorktreeError> {
    for file in files.iter().filter(|f| f.status == "A") {
        let path = top.join(&file.path);
        match fs::remove_file(&path) {
            Ok(()) => remove_empty_parents(top, &path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(WorktreeError::Failed(format!(
                    "{}을 지우지 못했습니다: {e}",
                    file.path
                )));
            }
        }
    }
    let restore: Vec<&str> = files
        .iter()
        .filter(|f| f.status != "A")
        .map(|f| f.path.as_str())
        .collect();
    if restore.is_empty() {
        return Ok(());
    }
    let temp = temp_index_path();
    let env = [("GIT_INDEX_FILE", temp.as_os_str())];
    let result = (|| {
        git_env(top, &["read-tree", tree], &env).map_err(|e| missing_or_failed(&e))?;
        for chunk in restore.chunks(CHECKOUT_CHUNK) {
            let mut args = vec!["checkout-index", "-f", "--"];
            args.extend(chunk);
            git_env(top, &args, &env)
                .map_err(|e| WorktreeError::Failed(format!("파일을 되살리지 못했습니다: {e}")))?;
        }
        Ok(())
    })();
    let _ = fs::remove_file(&temp);
    result
}

/// 지운 파일의 빈 상위 폴더를 저장소 폴더 바로 아래까지 지운다 (그 자리에 파일을 되살릴 수 있게).
fn remove_empty_parents(top: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(current) = dir {
        if current == top || !current.starts_with(top) || fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
}

/// `head` 뒤에 생긴 커밋 한 줄씩 (최근 것부터 최대 20개).
fn commits_since(top: &Path, head: &str) -> Vec<String> {
    let range = if head.is_empty() {
        "HEAD".to_string()
    } else {
        format!("{head}..HEAD")
    };
    git(top, &["log", "--oneline", "-n", "20", &range])
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// git이 지점의 내용을 못 찾으면(정리로 지워짐) 그 이유로, 아니면 그대로.
fn missing_or_failed(error: &str) -> WorktreeError {
    let missing = [
        "bad object",
        "not a tree object",
        "unable to read",
        "invalid object",
        "failed to unpack",
    ];
    if missing.iter().any(|m| error.contains(m)) {
        WorktreeError::NotFound(
            "이 지점의 내용이 git 정리(gc)로 지워져 되돌릴 수 없습니다.".to_string(),
        )
    } else {
        WorktreeError::Failed(format!("되돌리기 중 git 오류: {error}"))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
