//! 세션 작업 폴더(worktree) 정리 서비스: 목록·변경 보기·남기기·버리기·자동 정리.
//! - 세션 기록은 FIT를 끄면 사라지지만 worktree는 남으므로, 목록은 git에 등록된 worktree를 기준으로 만든다.
//! - 모든 프로젝트의 작업 폴더를 함께 다룬다. 세션 ID는 프로젝트를 통틀어 하나뿐이라 ID로 프로젝트를 찾는다.
//! - 터미널이 아직 돌고 있는 작업 폴더는 남기기·버리기를 거절한다 (CLI가 파일을 쥐고 있고, 일하는 중이다).
//! - 자동 정리(Hide의 "PR이 합쳐지면 정리"를 로컬 브랜치 기준으로): 터미널이 꺼져 있고, 브랜치 커밋이 기준 브랜치에
//!   모두 합쳐졌고, 커밋 안 한 변경이 없으면 폴더만 지우고 브랜치는 남긴다. 하나라도 아니면 손대지 않는다.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::projects::{Project, ProjectRegistry};
use super::terminal::TerminalRegistry;
use super::worktree::{ChangedFile, KeepOutcome, Worktree, WorktreeManager};

/// 변경 내용이 너무 길면 이만큼만 보여 준다.
pub const DIFF_LIMIT: usize = 200 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeError {
    NotFound(String),
    /// 터미널이 아직 돌고 있다
    Busy(String),
    Failed(String),
}

/// 화면에 보여 줄 작업 폴더 한 줄.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSummary {
    pub session_id: String,
    pub project_id: String,
    pub project_name: String,
    pub branch: String,
    pub path: PathBuf,
    pub base_branch: Option<String>,
    pub exists: bool,
    pub running: bool,
    pub dirty: bool,
    pub commits_ahead: u32,
    pub merged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeDiff {
    pub files: Vec<FileChange>,
    pub diff: String,
    /// diff가 길어 잘렸으면 true
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepResult {
    pub branch: String,
    pub committed: bool,
}

/// 세션 ID로 "아직 쓰는 세션인지"를 답한다 (자동 정리에서 뺄 세션).
pub type InUse = Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub struct WorktreeService {
    projects: Arc<ProjectRegistry>,
    terminals: Arc<TerminalRegistry>,
    /// 터미널은 꺼졌어도 사람이 닫지 않은 세션 ([ADR-0013](../../docs/adr/0013-tray-and-open-sessions.md)).
    /// 이 세션의 작업 폴더는 자동 정리하지 않는다 (지우면 이어 갈 수 없다).
    in_use: std::sync::Mutex<Option<InUse>>,
}

/// 찾은 작업 폴더와 그 프로젝트·관리자.
struct Found {
    project: Project,
    manager: Arc<WorktreeManager>,
    worktree: Worktree,
}

impl WorktreeService {
    pub fn new(projects: Arc<ProjectRegistry>, terminals: Arc<TerminalRegistry>) -> Arc<Self> {
        Arc::new(Self {
            projects,
            terminals,
            in_use: std::sync::Mutex::new(None),
        })
    }

    /// 자동 정리에서 뺄 세션(사람이 닫지 않은 세션)을 알려 줄 함수를 단다.
    pub fn set_in_use(&self, in_use: InUse) {
        *self.in_use.lock().unwrap_or_else(|e| e.into_inner()) = Some(in_use);
    }

    fn is_in_use(&self, session_id: &str) -> bool {
        let in_use = self
            .in_use
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        in_use.is_some_and(|in_use| in_use(session_id))
    }

    /// 프로젝트 하나(저장소 하나)만 다루는 서비스.
    pub fn single(manager: Arc<WorktreeManager>, terminals: Arc<TerminalRegistry>) -> Arc<Self> {
        Self::new(ProjectRegistry::single(manager), terminals)
    }

    pub fn list(&self) -> Result<Vec<WorktreeSummary>, WorktreeError> {
        let mut list = Vec::new();
        for (project, manager) in self.projects.all() {
            let worktrees = match manager.list() {
                Ok(worktrees) => worktrees,
                Err(e) => {
                    tracing::warn!(
                        "워크트리 목록을 읽지 못한 프로젝트를 건너뜁니다 ({}): {e}",
                        project.id
                    );
                    continue;
                }
            };
            for worktree in worktrees {
                list.push(self.summarize(&Found {
                    project: project.clone(),
                    manager: manager.clone(),
                    worktree,
                })?);
            }
        }
        list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        Ok(list)
    }

    pub fn get(&self, session_id: &str) -> Result<WorktreeSummary, WorktreeError> {
        let found = self.open(session_id)?;
        self.summarize(&found)
    }

    pub fn diff(&self, session_id: &str) -> Result<WorktreeDiff, WorktreeError> {
        let Found {
            manager, worktree, ..
        } = self.open(session_id)?;
        if !worktree.path.is_dir() {
            return Err(WorktreeError::NotFound(format!(
                "워크트리가 이미 정리되었습니다: {session_id}"
            )));
        }
        let files = manager
            .changed_files(&worktree)
            .map_err(WorktreeError::Failed)?
            .into_iter()
            .map(|ChangedFile { status, path }| FileChange { status, path })
            .collect();
        let diff = manager.diff(&worktree).map_err(WorktreeError::Failed)?;
        Ok(limited(files, diff))
    }

    /// 원본 폴더 세션의 바뀐 것: 시작 커밋(`base_commit`) 이후 그 폴더의 변경 전부.
    pub fn original_diff(
        path: &std::path::Path,
        base_commit: &str,
    ) -> Result<WorktreeDiff, WorktreeError> {
        if !path.is_dir() {
            return Err(WorktreeError::NotFound(format!(
                "원본 폴더를 찾을 수 없습니다: {}",
                path.display()
            )));
        }
        let (files, diff) = crate::control::worktree::changes_since(path, base_commit)
            .map_err(WorktreeError::Failed)?;
        let files = files
            .into_iter()
            .map(|ChangedFile { status, path }| FileChange { status, path })
            .collect();
        Ok(limited(files, diff))
    }

    /// 커밋 안 한 변경을 브랜치에 커밋하고 폴더만 지운다.
    pub fn keep(&self, session_id: &str) -> Result<KeepResult, WorktreeError> {
        let Found {
            manager, worktree, ..
        } = self.open_idle(session_id)?;
        if !worktree.path.is_dir() {
            return Err(WorktreeError::NotFound(format!(
                "워크트리가 이미 정리되었습니다. 브랜치 {}는 남아 있습니다.",
                worktree.branch
            )));
        }
        let KeepOutcome { branch, committed } =
            manager.keep(&worktree).map_err(WorktreeError::Failed)?;
        Ok(KeepResult { branch, committed })
    }

    /// 폴더와 브랜치를 모두 지운다.
    pub fn discard(&self, session_id: &str) -> Result<(), WorktreeError> {
        let Found {
            manager, worktree, ..
        } = self.open_idle(session_id)?;
        manager.discard(&worktree).map_err(WorktreeError::Failed)
    }

    /// 합쳐졌고 깨끗하고 터미널이 꺼졌고 사람이 닫은(열린 세션이 아닌) 작업 폴더를 정리한다. 정리한 세션 ID를 돌려준다.
    pub fn auto_cleanup(&self) -> Vec<String> {
        let mut retired = Vec::new();
        for (_, manager) in self.projects.all() {
            let Ok(worktrees) = manager.list() else {
                continue;
            };
            for worktree in worktrees {
                let id = &worktree.session_id;
                let Ok(status) = manager.status(&worktree) else {
                    continue;
                };
                if !status.exists
                    || !status.merged
                    || status.dirty
                    || self.is_running(id)
                    || self.is_in_use(id)
                {
                    continue;
                }
                match manager.retire(&worktree) {
                    Ok(()) => {
                        tracing::info!(
                            "합쳐진 워크트리를 정리했습니다 (브랜치 {}는 남김): {id}",
                            worktree.branch
                        );
                        retired.push(id.clone());
                    }
                    Err(e) => tracing::warn!("워크트리 자동 정리를 건너뜁니다: {e}"),
                }
            }
        }
        retired
    }

    fn summarize(&self, found: &Found) -> Result<WorktreeSummary, WorktreeError> {
        let worktree = &found.worktree;
        let status = found
            .manager
            .status(worktree)
            .map_err(WorktreeError::Failed)?;
        Ok(WorktreeSummary {
            session_id: worktree.session_id.clone(),
            project_id: found.project.id.clone(),
            project_name: found.project.name.clone(),
            branch: worktree.branch.clone(),
            path: worktree.path.clone(),
            base_branch: worktree.base_branch.clone(),
            exists: status.exists,
            running: self.is_running(&worktree.session_id),
            dirty: status.dirty,
            commits_ahead: status.commits_ahead,
            merged: status.merged,
        })
    }

    /// 세션 ID로 작업 폴더를 찾는다 (모든 프로젝트에서).
    fn open(&self, session_id: &str) -> Result<Found, WorktreeError> {
        let mut last_error = format!("FIT 워크트리를 찾을 수 없습니다: {session_id}");
        for (project, manager) in self.projects.all() {
            match manager.open(session_id) {
                Ok(worktree) => {
                    return Ok(Found {
                        project,
                        manager,
                        worktree,
                    });
                }
                Err(e) => last_error = e,
            }
        }
        Err(WorktreeError::NotFound(last_error))
    }

    fn open_idle(&self, session_id: &str) -> Result<Found, WorktreeError> {
        if self.is_running(session_id) {
            return Err(WorktreeError::Busy(format!(
                "터미널이 아직 돌고 있어 정리할 수 없습니다. 터미널을 끝내거나 세션을 취소한 뒤 다시 하세요: {session_id}"
            )));
        }
        self.open(session_id)
    }

    fn is_running(&self, session_id: &str) -> bool {
        self.terminals
            .get(session_id)
            .is_some_and(|t| t.exit_code().is_none())
    }
}

/// diff가 너무 길면 [`DIFF_LIMIT`]에서 자른다 (글자 경계에서).
fn limited(files: Vec<FileChange>, mut diff: String) -> WorktreeDiff {
    let truncated = diff.len() > DIFF_LIMIT;
    if truncated {
        let mut cut = DIFF_LIMIT;
        while !diff.is_char_boundary(cut) {
            cut -= 1;
        }
        diff.truncate(cut);
    }
    WorktreeDiff {
        files,
        diff,
        truncated,
    }
}
