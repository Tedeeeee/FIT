//! 세션 작업 폴더(worktree) 정리 서비스: 목록·변경 보기·남기기·버리기·자동 정리.
//! - 세션 기록은 FIT를 끄면 사라지지만 worktree는 남으므로, 목록은 git에 등록된 worktree를 기준으로 만든다.
//! - 터미널이 아직 돌고 있는 작업 폴더는 남기기·버리기를 거절한다 (CLI가 파일을 쥐고 있고, 일하는 중이다).
//! - 자동 정리(Hide의 "PR이 합쳐지면 정리"를 로컬 브랜치 기준으로): 터미널이 꺼져 있고, 브랜치 커밋이 기준 브랜치에
//!   모두 합쳐졌고, 커밋 안 한 변경이 없으면 폴더만 지우고 브랜치는 남긴다. 하나라도 아니면 손대지 않는다.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;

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
    pub branch: String,
    pub path: PathBuf,
    pub base_branch: Option<String>,
    pub exists: bool,
    pub running: bool,
    pub dirty: bool,
    pub commits_ahead: u32,
    pub merged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub status: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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

pub struct WorktreeService {
    manager: Arc<WorktreeManager>,
    terminals: Arc<TerminalRegistry>,
}

impl WorktreeService {
    pub fn new(manager: Arc<WorktreeManager>, terminals: Arc<TerminalRegistry>) -> Arc<Self> {
        Arc::new(Self { manager, terminals })
    }

    pub fn list(&self) -> Result<Vec<WorktreeSummary>, WorktreeError> {
        let mut list = self
            .manager
            .list()
            .map_err(WorktreeError::Failed)?
            .iter()
            .map(|wt| self.summarize(wt))
            .collect::<Result<Vec<_>, _>>()?;
        list.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        Ok(list)
    }

    pub fn get(&self, session_id: &str) -> Result<WorktreeSummary, WorktreeError> {
        let worktree = self.open(session_id)?;
        self.summarize(&worktree)
    }

    pub fn diff(&self, session_id: &str) -> Result<WorktreeDiff, WorktreeError> {
        let worktree = self.open(session_id)?;
        if !worktree.path.is_dir() {
            return Err(WorktreeError::NotFound(format!(
                "작업 폴더가 이미 정리되었습니다: {session_id}"
            )));
        }
        let files = self
            .manager
            .changed_files(&worktree)
            .map_err(WorktreeError::Failed)?
            .into_iter()
            .map(|ChangedFile { status, path }| FileChange { status, path })
            .collect();
        let mut diff = self
            .manager
            .diff(&worktree)
            .map_err(WorktreeError::Failed)?;
        let truncated = diff.len() > DIFF_LIMIT;
        if truncated {
            let mut cut = DIFF_LIMIT;
            while !diff.is_char_boundary(cut) {
                cut -= 1;
            }
            diff.truncate(cut);
        }
        Ok(WorktreeDiff {
            files,
            diff,
            truncated,
        })
    }

    /// 커밋 안 한 변경을 브랜치에 커밋하고 폴더만 지운다.
    pub fn keep(&self, session_id: &str) -> Result<KeepResult, WorktreeError> {
        let worktree = self.open_idle(session_id)?;
        if !worktree.path.is_dir() {
            return Err(WorktreeError::NotFound(format!(
                "작업 폴더가 이미 정리되었습니다. 브랜치 {}는 남아 있습니다.",
                worktree.branch
            )));
        }
        let KeepOutcome { branch, committed } = self
            .manager
            .keep(&worktree)
            .map_err(WorktreeError::Failed)?;
        Ok(KeepResult { branch, committed })
    }

    /// 폴더와 브랜치를 모두 지운다.
    pub fn discard(&self, session_id: &str) -> Result<(), WorktreeError> {
        let worktree = self.open_idle(session_id)?;
        self.manager
            .discard(&worktree)
            .map_err(WorktreeError::Failed)
    }

    /// 합쳐졌고 깨끗하고 터미널이 꺼진 작업 폴더를 정리한다. 정리한 세션 ID를 돌려준다.
    pub fn auto_cleanup(&self) -> Vec<String> {
        let Ok(worktrees) = self.manager.list() else {
            return Vec::new();
        };
        let mut retired = Vec::new();
        for worktree in worktrees {
            let id = &worktree.session_id;
            let Ok(status) = self.manager.status(&worktree) else {
                continue;
            };
            if !status.exists || !status.merged || status.dirty || self.is_running(id) {
                continue;
            }
            match self.manager.retire(&worktree) {
                Ok(()) => {
                    tracing::info!(
                        "합쳐진 작업 폴더를 정리했습니다 (브랜치 {}는 남김): {id}",
                        worktree.branch
                    );
                    retired.push(id.clone());
                }
                Err(e) => tracing::warn!("작업 폴더 자동 정리를 건너뜁니다: {e}"),
            }
        }
        retired
    }

    fn summarize(&self, worktree: &Worktree) -> Result<WorktreeSummary, WorktreeError> {
        let status = self
            .manager
            .status(worktree)
            .map_err(WorktreeError::Failed)?;
        Ok(WorktreeSummary {
            session_id: worktree.session_id.clone(),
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

    fn open(&self, session_id: &str) -> Result<Worktree, WorktreeError> {
        self.manager
            .open(session_id)
            .map_err(WorktreeError::NotFound)
    }

    fn open_idle(&self, session_id: &str) -> Result<Worktree, WorktreeError> {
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
