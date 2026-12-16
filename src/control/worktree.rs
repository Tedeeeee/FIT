//! 세션마다 독립된 Git Worktree를 만들고 정리한다 (마일스톤 3, [ADR-0003](../../docs/adr/0003-terminal-sessions.md)).
//! - 세션 하나 = `fit/<세션ID>` 브랜치 + 저장소 밖 별도 폴더. 만들 때의 HEAD 커밋을 기준점(base)으로 기억한다.
//! - 원본 작업 폴더와 원래 브랜치는 건드리지 않는다. 에이전트는 worktree 안에서만 일한다.
//! - 끝난 뒤에는 둘 중 하나를 고른다.
//!   - 남기기: 커밋 안 된 변경을 커밋해 브랜치에 남기고 폴더만 정리한다 (병합은 사람이 직접).
//!   - 버리기: 폴더와 브랜치를 모두 지운다 (즉시 롤백).
//!   - 은퇴(자동 정리): 브랜치가 기준 브랜치에 합쳐졌고 폴더가 깨끗하면 폴더만 지우고 브랜치는 남긴다.
//! - 기준 커밋과 기준 브랜치는 브랜치 설정(`branch.fit/<ID>.fitbase`, `.fitbasebranch`)에 적어 두어,
//!   FIT를 다시 켜도 worktree를 다시 열 수 있다 (브랜치를 지우면 설정도 함께 지워진다).
//! - git은 실행 파일(`git`)을 직접 불러 쓴다. 실패하면 git의 오류 문구를 붙인 한국어 메시지를 돌려준다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// FIT가 만드는 세션 브랜치 이름 앞부분.
pub const BRANCH_PREFIX: &str = "fit/";

/// 세션 하나에 딸린 worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub session_id: String,
    /// worktree 폴더 (CLI가 일하는 곳)
    pub path: PathBuf,
    /// `fit/<세션ID>`
    pub branch: String,
    /// 만들 때의 HEAD 커밋. 변경 내용은 이 커밋과 비교한다.
    pub base_commit: String,
    /// 만들 때 HEAD가 가리키던 브랜치 (보통 main). 합쳐졌는지 볼 때 쓴다. HEAD가 브랜치가 아니었으면 None.
    pub base_branch: Option<String>,
}

/// 이름을 붙인 워크트리 (여러 세션이 같이 쓴다).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedWorktree {
    /// 브랜치 이름 (사용자가 붙인 이름 그대로)
    pub branch: String,
    pub path: PathBuf,
    /// FIT 워크트리 폴더 안에 있어 FIT가 정리할 수 있는지 (밖에서 따로 만든 것은 false)
    pub managed: bool,
}

/// worktree 한 개의 지금 상태.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeStatus {
    /// 폴더가 아직 있다
    pub exists: bool,
    /// 커밋 안 한 변경(새 파일 포함)이 있다
    pub dirty: bool,
    /// 기준 커밋 이후 이 브랜치에 쌓인 커밋 수
    pub commits_ahead: u32,
    /// 이 브랜치의 커밋이 모두 기준 브랜치에 합쳐졌다 (커밋이 하나 이상일 때만 true)
    pub merged: bool,
}

/// worktree에서 바뀐 파일 하나. status는 git의 한 글자 표시(`A` 추가, `M` 수정, `D` 삭제, `R` 이름 변경 등).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    pub status: String,
    pub path: String,
}

/// 남기기 결과. committed가 false면 남길 변경이 없어 커밋을 만들지 않은 것이다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepOutcome {
    pub branch: String,
    pub committed: bool,
}

/// 작업 폴더 만들기를 한 번에 하나씩 하도록 (저장소가 여러 개여도 드문 일이라 하나로 묶는다).
static CREATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub struct WorktreeManager {
    repo_root: PathBuf,
    worktrees_dir: PathBuf,
    /// git 저장소인지. 아니면 원본 폴더에서 바로 일하는 세션만 된다 (워크트리·오케스트레이션·변경 사항 없음).
    git: bool,
}

/// git이 없는 폴더에서 워크트리를 만들려 할 때의 안내.
pub const NOT_GIT: &str = "git 저장소가 아닌 폴더라 워크트리를 만들 수 없어요. 이 폴더에서 바로 일하는 세션만 쓸 수 있어요.";

impl WorktreeManager {
    /// `repo`가 속한 git 저장소의 최상위 폴더를 찾고, worktree는 `worktrees_dir/<세션ID>`에 만든다.
    /// git 저장소가 아닌 폴더면 그 폴더 그대로 쓰고 git 기능은 끈다.
    pub fn new(repo: &Path, worktrees_dir: &Path) -> Result<Self, String> {
        let (root, git_repo) = match git(repo, &["rev-parse", "--show-toplevel"]) {
            Ok(toplevel) => (PathBuf::from(toplevel.trim()), true),
            Err(_) if repo.is_dir() => (repo.to_path_buf(), false),
            Err(e) => return Err(format!("폴더를 열 수 없습니다 ({}): {e}", repo.display())),
        };
        let repo_root = dunce::canonicalize(&root)
            .map_err(|e| format!("폴더 경로를 확인하지 못했습니다: {e}"))?;
        let worktrees_dir = std::path::absolute(worktrees_dir)
            .map_err(|e| format!("worktree 폴더 경로가 올바르지 않습니다: {e}"))?;
        if worktrees_dir.starts_with(&repo_root) {
            return Err(format!(
                "worktree 폴더는 저장소 밖에 있어야 합니다: {}",
                worktrees_dir.display()
            ));
        }
        Ok(Self {
            repo_root,
            worktrees_dir,
            git: git_repo,
        })
    }

    /// git 저장소인지 (아니면 워크트리·변경 사항 기능이 없다).
    pub fn is_git(&self) -> bool {
        self.git
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn worktrees_dir(&self) -> &Path {
        &self.worktrees_dir
    }

    /// 현재 HEAD에서 `fit/<세션ID>` 브랜치를 만들고 그 브랜치로 worktree를 연다.
    /// 저장소의 지금 커밋과 체크아웃한 브랜치 (브랜치가 아니면 None).
    /// git 저장소가 아니면 커밋은 빈 글, 브랜치는 None.
    pub fn head(&self) -> Result<(String, Option<String>), String> {
        if !self.git {
            return Ok((String::new(), None));
        }
        let commit = git(&self.repo_root, &["rev-parse", "HEAD"])
            .map_err(|e| format!("저장소의 현재 커밋을 찾지 못했습니다: {e}"))?
            .trim()
            .to_string();
        let branch = git(&self.repo_root, &["symbolic-ref", "--short", "-q", "HEAD"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        Ok((commit, branch))
    }

    pub fn create(&self, session_id: &str) -> Result<Worktree, String> {
        self.create_from(session_id, None)
    }

    /// `start`(브랜치·커밋)에서 새 worktree를 만든다. None이면 저장소의 현재 HEAD.
    /// - 기준 브랜치(나중에 합칠 곳)는 `start`와 상관없이 저장소에서 지금 체크아웃한 브랜치다.
    pub fn create_from(&self, session_id: &str, start: Option<&str>) -> Result<Worktree, String> {
        if !self.git {
            return Err(NOT_GIT.to_string());
        }
        validate_session_id(session_id)?;
        // 여러 세션을 동시에 띄우면(흐름의 작업자들) `git worktree add`·`git config`가 같은 `.git/config`를
        // 잠그려다 실패한다 ("could not lock config file"). 이 프로세스 안에서는 한 번에 하나씩 만든다.
        let _creating = CREATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let branch = format!("{BRANCH_PREFIX}{session_id}");
        let path = self.worktrees_dir.join(session_id);
        if path.exists() {
            return Err(format!("이미 있는 worktree 폴더입니다: {}", path.display()));
        }
        if self.branch_exists(&branch)? {
            return Err(format!("이미 있는 브랜치입니다: {branch}"));
        }
        let start = start.unwrap_or("HEAD");
        let base_commit = git(
            &self.repo_root,
            &["rev-parse", "--verify", &format!("{start}^{{commit}}")],
        )
        .map_err(|e| format!("기준 커밋({start})을 찾지 못했습니다: {e}"))?
        .trim()
        .to_string();
        let base_branch = git(&self.repo_root, &["symbolic-ref", "--short", "-q", "HEAD"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        fs::create_dir_all(&self.worktrees_dir)
            .map_err(|e| format!("worktree 폴더를 만들지 못했습니다: {e}"))?;
        let path_text = path.to_string_lossy().into_owned();
        git(
            &self.repo_root,
            &["worktree", "add", "-b", &branch, &path_text, &base_commit],
        )
        .map_err(|e| format!("worktree를 만들지 못했습니다: {e}"))?;
        self.set_branch_config(&branch, "fitbase", &base_commit)?;
        if let Some(base_branch) = &base_branch {
            self.set_branch_config(&branch, "fitbasebranch", base_branch)?;
        }
        Ok(Worktree {
            session_id: session_id.to_string(),
            path,
            branch,
            base_commit,
            base_branch,
        })
    }

    /// 폴더의 지금 커밋과 브랜치 (`head`와 같지만 저장소 폴더가 아닌 워크트리에서).
    pub fn head_of(&self, dir: &Path) -> Result<(String, Option<String>), String> {
        if !self.git {
            return Ok((String::new(), None));
        }
        let commit = git(dir, &["rev-parse", "HEAD"])
            .map_err(|e| format!("폴더의 현재 커밋을 찾지 못했습니다: {e}"))?
            .trim()
            .to_string();
        let branch = git(dir, &["symbolic-ref", "--short", "-q", "HEAD"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty());
        Ok((commit, branch))
    }

    /// 사람이 이름을 붙여 만든(또는 따로 만든) 워크트리 목록. 저장소 폴더 자신과 FIT 세션·오케스트레이션용
    /// (`fit/…` 브랜치)은 뺀다. 여러 세션이 같이 쓰는 곳이다.
    pub fn named_worktrees(&self) -> Result<Vec<NamedWorktree>, String> {
        if !self.git {
            return Ok(Vec::new());
        }
        let output = git(&self.repo_root, &["worktree", "list", "--porcelain"])
            .map_err(|e| format!("워크트리 목록을 읽지 못했습니다: {e}"))?;
        let mut found = Vec::new();
        for block in output.split("\n\n") {
            let mut path = None;
            let mut branch = None;
            let mut prunable = false;
            for line in block.lines() {
                if let Some(p) = line.strip_prefix("worktree ") {
                    path = Some(PathBuf::from(p.trim()));
                } else if let Some(b) = line.strip_prefix("branch ") {
                    branch = Some(b.trim().trim_start_matches("refs/heads/").to_string());
                } else if line.starts_with("prunable") {
                    prunable = true;
                }
            }
            let (Some(path), Some(branch)) = (path, branch) else {
                continue;
            };
            let path = dunce::canonicalize(&path).unwrap_or(path);
            if prunable || path == self.repo_root || branch.starts_with(BRANCH_PREFIX) {
                continue;
            }
            found.push(NamedWorktree {
                managed: path.starts_with(&self.worktrees_dir),
                branch,
                path,
            });
        }
        Ok(found)
    }

    /// 이름을 붙인 워크트리를 만든다. 브랜치 이름은 `name` 그대로(사용자 결정: `fit/`을 붙이지 않는다).
    /// - 그 브랜치가 이미 있으면 그 브랜치를 연다. 없으면 `start`(비우면 지금 HEAD)에서 새로 만든다.
    /// - `fit/`으로 시작하는 이름은 FIT 세션용이라 받지 않는다.
    pub fn create_named(&self, name: &str, start: Option<&str>) -> Result<NamedWorktree, String> {
        if !self.git {
            return Err(NOT_GIT.to_string());
        }
        let name = name.trim();
        if name.is_empty() {
            return Err("워크트리 이름을 적어 주세요.".to_string());
        }
        if name.starts_with(BRANCH_PREFIX) {
            return Err(format!(
                "'{BRANCH_PREFIX}'으로 시작하는 이름은 FIT 세션용이라 쓸 수 없어요."
            ));
        }
        git(&self.repo_root, &["check-ref-format", "--branch", name])
            .map_err(|_| format!("브랜치 이름으로 쓸 수 없어요: {name}"))?;
        if self.named_worktrees()?.iter().any(|w| w.branch == name)
            || git(&self.repo_root, &["symbolic-ref", "--short", "-q", "HEAD"])
                .is_ok_and(|b| b.trim() == name)
        {
            return Err(format!("이미 열려 있는 브랜치예요: {name}"));
        }
        let _creating = CREATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let folder: String = name
            .chars()
            .map(|c| if c == '/' || c == '\\' { '-' } else { c })
            .collect();
        let mut path = self.worktrees_dir.join(&folder);
        let mut n = 2;
        while path.exists() {
            path = self.worktrees_dir.join(format!("{folder}-{n}"));
            n += 1;
        }
        fs::create_dir_all(&self.worktrees_dir)
            .map_err(|e| format!("워크트리 폴더를 만들지 못했습니다: {e}"))?;
        let path_text = path.to_string_lossy().into_owned();
        if self.branch_exists(name)? {
            git(&self.repo_root, &["worktree", "add", &path_text, name])
        } else {
            let start = start
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("HEAD");
            git(
                &self.repo_root,
                &["worktree", "add", "-b", name, &path_text, start],
            )
        }
        .map_err(|e| format!("워크트리를 만들지 못했습니다: {e}"))?;
        Ok(NamedWorktree {
            branch: name.to_string(),
            path: dunce::canonicalize(&path).unwrap_or(path),
            managed: true,
        })
    }

    /// 이름을 붙인 워크트리 폴더를 지운다. 커밋 안 한 변경이 있으면 거절한다.
    /// `delete_branch`면 브랜치도 지우는데, 합치지 않은 커밋이 있으면 브랜치는 남기고 그렇다고 알린다.
    pub fn remove_named(&self, branch: &str, delete_branch: bool) -> Result<String, String> {
        let worktree = self
            .named_worktrees()?
            .into_iter()
            .find(|w| w.branch == branch)
            .ok_or_else(|| format!("워크트리를 찾을 수 없어요: {branch}"))?;
        if !worktree.managed {
            return Err(format!(
                "FIT가 만들지 않은 워크트리라 지우지 않아요: {}",
                worktree.path.display()
            ));
        }
        let dirty = git(
            &worktree.path,
            &with_fit_files_hidden(&["status", "--porcelain"]),
        )?;
        if !dirty.trim().is_empty() {
            return Err(format!(
                "커밋 안 한 변경이 있어 워크트리를 정리하지 않았어요: {branch}"
            ));
        }
        let path_text = worktree.path.to_string_lossy().into_owned();
        git(
            &self.repo_root,
            &["worktree", "remove", "--force", &path_text],
        )
        .map_err(|e| format!("워크트리 폴더를 지우지 못했어요: {e}"))?;
        self.prune()?;
        if !delete_branch {
            return Ok(format!(
                "워크트리를 정리했어요. 브랜치 {branch}는 남겼어요."
            ));
        }
        Ok(match git(&self.repo_root, &["branch", "-d", branch]) {
            Ok(_) => format!("워크트리와 브랜치 {branch}를 정리했어요."),
            Err(_) => format!(
                "워크트리는 정리했지만 브랜치 {branch}에 합치지 않은 커밋이 있어 브랜치는 남겼어요."
            ),
        })
    }

    /// 이미 만든 세션 worktree를 다시 연다 (FIT를 다시 켰을 때 등). 브랜치가 없으면 오류.
    pub fn open(&self, session_id: &str) -> Result<Worktree, String> {
        if !self.git {
            return Err(NOT_GIT.to_string());
        }
        validate_session_id(session_id)?;
        let branch = format!("{BRANCH_PREFIX}{session_id}");
        if !self.branch_exists(&branch)? {
            return Err(format!("FIT 워크트리를 찾을 수 없습니다: {session_id}"));
        }
        let base_commit = match self.branch_config(&branch, "fitbase") {
            Some(commit) => commit,
            None => git(&self.repo_root, &["merge-base", &branch, "HEAD"])
                .map_err(|e| format!("기준 커밋을 찾지 못했습니다: {e}"))?
                .trim()
                .to_string(),
        };
        Ok(Worktree {
            session_id: session_id.to_string(),
            path: self.worktrees_dir.join(session_id),
            base_branch: self.branch_config(&branch, "fitbasebranch"),
            branch,
            base_commit,
        })
    }

    /// FIT 세션 전부: `fit/*` 브랜치 기준이라 폴더를 정리하고 브랜치만 남은 세션도 들어 있다.
    pub fn list(&self) -> Result<Vec<Worktree>, String> {
        if !self.git {
            return Ok(Vec::new());
        }
        let pattern = format!("refs/heads/{BRANCH_PREFIX}");
        let output = git(
            &self.repo_root,
            &["for-each-ref", "--format=%(refname:short)", &pattern],
        )
        .map_err(|e| format!("FIT 브랜치 목록을 읽지 못했습니다: {e}"))?;
        Ok(output
            .lines()
            .filter_map(|line| line.trim().strip_prefix(BRANCH_PREFIX))
            .filter(|id| validate_session_id(id).is_ok())
            .filter_map(|id| self.open(id).ok())
            .collect())
    }

    /// 폴더가 있는지, 커밋 안 한 변경이 있는지, 커밋이 몇 개인지, 기준 브랜치에 합쳐졌는지.
    pub fn status(&self, worktree: &Worktree) -> Result<WorktreeStatus, String> {
        let exists = worktree.path.is_dir();
        let dirty = exists
            && !git(
                &worktree.path,
                &with_fit_files_hidden(&["status", "--porcelain"]),
            )
            .map_err(|e| format!("작업 상태를 읽지 못했습니다: {e}"))?
            .trim()
            .is_empty();
        let range = format!("{}..{}", worktree.base_commit, worktree.branch);
        let commits_ahead = git(&self.repo_root, &["rev-list", "--count", &range])
            .map_err(|e| format!("커밋 수를 세지 못했습니다: {e}"))?
            .trim()
            .parse()
            .unwrap_or(0);
        let merged = commits_ahead > 0
            && worktree
                .base_branch
                .as_deref()
                .is_some_and(|base| self.is_ancestor(&worktree.branch, base));
        Ok(WorktreeStatus {
            exists,
            dirty,
            commits_ahead,
            merged,
        })
    }

    /// 폴더만 지우고 브랜치는 남긴다. 커밋 안 한 변경이 있으면 지우지 않고 거절한다 (자동 정리용).
    pub fn retire(&self, worktree: &Worktree) -> Result<(), String> {
        if self.status(worktree)?.dirty {
            return Err(format!(
                "커밋 안 한 변경이 있어 워크트리를 정리하지 않았습니다: {}",
                worktree.session_id
            ));
        }
        self.remove_folder(worktree)
    }
    /// 기준 커밋 이후 바뀐 파일 (커밋한 것 + 커밋 안 한 것 + 새 파일).
    pub fn changed_files(&self, worktree: &Worktree) -> Result<Vec<ChangedFile>, String> {
        mark_untracked(worktree)?;
        let output = git(
            &worktree.path,
            &with_fit_files_hidden(&[
                "diff",
                "--name-status",
                "--no-renames",
                &worktree.base_commit,
            ]),
        )
        .map_err(|e| format!("변경 파일 목록을 읽지 못했습니다: {e}"))?;
        Ok(output
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(status, path)| ChangedFile {
                status: status.trim().to_string(),
                path: path.trim().to_string(),
            })
            .collect())
    }

    /// 기준 커밋 이후의 전체 변경 내용 (unified diff).
    pub fn diff(&self, worktree: &Worktree) -> Result<String, String> {
        mark_untracked(worktree)?;
        git(
            &worktree.path,
            &with_fit_files_hidden(&["diff", &worktree.base_commit]),
        )
        .map_err(|e| format!("변경 내용을 읽지 못했습니다: {e}"))
    }

    /// 커밋 안 된 변경을 커밋해 브랜치에 남기고 worktree 폴더만 정리한다.
    pub fn keep(&self, worktree: &Worktree) -> Result<KeepOutcome, String> {
        let message = format!("chore: FIT 세션 {} 작업 내용", worktree.session_id);
        let dirty = self.commit_all(worktree, &message)?;
        self.remove_folder(worktree)?;
        Ok(KeepOutcome {
            branch: worktree.branch.clone(),
            committed: dirty,
        })
    }

    /// 커밋 안 한 변경(새 파일 포함)을 모두 커밋한다. 커밋했으면 true, 바뀐 게 없으면 false.
    pub fn commit_all(&self, worktree: &Worktree, message: &str) -> Result<bool, String> {
        add_all(&worktree.path, &[])
            .map_err(|e| format!("변경을 커밋 대상으로 올리지 못했습니다: {e}"))?;
        let dirty = !git(
            &worktree.path,
            &with_fit_files_hidden(&["status", "--porcelain"]),
        )
        .map_err(|e| format!("작업 상태를 읽지 못했습니다: {e}"))?
        .trim()
        .is_empty();
        if dirty {
            git(&worktree.path, &["commit", "--no-verify", "-m", message])
                .map_err(|e| format!("변경을 커밋하지 못했습니다: {e}"))?;
        }
        Ok(dirty)
    }

    /// `branch`를 `target` worktree에 합친다 (merge 커밋). 충돌이면 합치기를 되돌리고 충돌 파일을 돌려준다.
    pub fn merge_into(
        &self,
        target: &Worktree,
        branch: &str,
        message: &str,
    ) -> Result<MergeOutcome, String> {
        match git(
            &target.path,
            &["merge", "--no-ff", "--no-edit", "-m", message, branch],
        ) {
            Ok(_) => Ok(MergeOutcome::Merged),
            Err(error) => {
                let conflicts: Vec<String> =
                    git(&target.path, &["diff", "--name-only", "--diff-filter=U"])
                        .unwrap_or_default()
                        .lines()
                        .map(str::to_string)
                        .collect();
                let _ = git(&target.path, &["merge", "--abort"]);
                if conflicts.is_empty() {
                    Err(format!("{branch}를 합치지 못했습니다: {error}"))
                } else {
                    Ok(MergeOutcome::Conflict(conflicts))
                }
            }
        }
    }

    /// `from`에서 `to`까지 바뀐 파일 이름.
    /// 두 커밋 사이의 바뀐 파일(상태·경로)과 전체 diff. 저장소 폴더에서 읽는다 (작업 폴더가 없어도 된다).
    pub fn changes_between(
        &self,
        from: &str,
        to: &str,
    ) -> Result<(Vec<ChangedFile>, String), String> {
        let names = git(
            &self.repo_root,
            &["diff", "--name-status", "--no-renames", from, to],
        )
        .map_err(|e| format!("변경 파일 목록을 읽지 못했습니다: {e}"))?;
        let files = names
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(status, path)| ChangedFile {
                status: status.trim().to_string(),
                path: path.trim().to_string(),
            })
            .collect();
        let diff = git(&self.repo_root, &["diff", from, to])
            .map_err(|e| format!("변경 내용을 읽지 못했습니다: {e}"))?;
        Ok((files, diff))
    }

    pub fn changed_between(&self, from: &str, to: &str) -> Result<Vec<String>, String> {
        Ok(git(
            &self.repo_root,
            &["diff", "--name-only", &format!("{from}...{to}")],
        )?
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect())
    }

    /// 사람이 고른 브랜치를 저장소의 기준 브랜치에 합친다 (저장소 폴더에서 merge).
    /// - 저장소가 `base_branch`를 체크아웃하고 있고 커밋 안 한 변경이 없을 때만 한다.
    pub fn merge_into_base(
        &self,
        base_branch: &str,
        branch: &str,
        message: &str,
    ) -> Result<MergeOutcome, String> {
        let current = git(&self.repo_root, &["symbolic-ref", "--short", "-q", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_string();
        if current != base_branch {
            return Err(format!(
                "저장소가 지금 {}를 체크아웃하고 있어 {base_branch}에 합칠 수 없습니다. {base_branch}로 바꾼 뒤 다시 하세요.",
                if current.is_empty() {
                    "(브랜치 아님)"
                } else {
                    &current
                }
            ));
        }
        let dirty = !git(
            &self.repo_root,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
        .trim()
        .is_empty();
        if dirty {
            return Err(
                "저장소에 커밋 안 한 변경이 있어 합칠 수 없습니다. 정리한 뒤 다시 하세요."
                    .to_string(),
            );
        }
        let root = Worktree {
            session_id: String::new(),
            path: self.repo_root.clone(),
            branch: base_branch.to_string(),
            base_commit: String::new(),
            base_branch: None,
        };
        self.merge_into(&root, branch, message)
    }

    /// worktree 폴더와 브랜치를 모두 지운다. 이미 지워진 쪽은 건너뛴다.
    pub fn discard(&self, worktree: &Worktree) -> Result<(), String> {
        self.remove_folder(worktree)?;
        if self.branch_exists(&worktree.branch)? {
            git(&self.repo_root, &["branch", "-D", &worktree.branch])
                .map_err(|e| format!("브랜치를 지우지 못했습니다: {e}"))?;
        }
        Ok(())
    }

    /// 사라진 worktree 폴더의 git 기록을 정리한다 (서버 시작 시 등).
    pub fn prune(&self) -> Result<(), String> {
        if !self.git {
            return Ok(());
        }
        git(&self.repo_root, &["worktree", "prune"])
            .map(|_| ())
            .map_err(|e| format!("worktree 기록을 정리하지 못했습니다: {e}"))
    }

    fn remove_folder(&self, worktree: &Worktree) -> Result<(), String> {
        if worktree.path.exists() {
            let path_text = worktree.path.to_string_lossy().into_owned();
            git(
                &self.repo_root,
                &["worktree", "remove", "--force", &path_text],
            )
            .map_err(|e| format!("worktree 폴더를 지우지 못했습니다: {e}"))?;
        }
        self.prune()
    }

    fn is_ancestor(&self, commit: &str, of: &str) -> bool {
        Command::new("git")
            .args(["merge-base", "--is-ancestor", commit, of])
            .current_dir(&self.repo_root)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    fn set_branch_config(&self, branch: &str, key: &str, value: &str) -> Result<(), String> {
        let name = format!("branch.{branch}.{key}");
        // 다른 프로그램(사람의 git, 에이전트)이 잠깐 설정 파일을 잠글 수 있어 몇 번 다시 해 본다.
        let mut tries = 0;
        loop {
            match git(&self.repo_root, &["config", &name, value]) {
                Ok(_) => return Ok(()),
                Err(e) if e.contains("could not lock") && tries < 5 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => {
                    return Err(format!("브랜치 설정을 저장하지 못했습니다 ({name}): {e}"));
                }
            }
        }
    }

    fn branch_config(&self, branch: &str, key: &str) -> Option<String> {
        let name = format!("branch.{branch}.{key}");
        git(&self.repo_root, &["config", "--get", &name])
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    fn branch_exists(&self, branch: &str) -> Result<bool, String> {
        let reference = format!("refs/heads/{branch}");
        let output = Command::new("git")
            .args(["show-ref", "--verify", "--quiet", &reference])
            .current_dir(&self.repo_root)
            .output()
            .map_err(|e| format!("git을 실행하지 못했습니다: {e}"))?;
        Ok(output.status.success())
    }
}

/// 세션 ID는 영문·숫자·`-`·`_`만, 1~64자. 경로나 브랜치 이름을 벗어나는 값을 막는다.
pub fn validate_session_id(session_id: &str) -> Result<(), String> {
    let valid = !session_id.is_empty()
        && session_id.len() <= 64
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "세션 ID에는 영문·숫자·'-'·'_'만 쓸 수 있습니다 (1~64자): {session_id}"
        ))
    }
}

/// 새 파일도 diff에 보이도록 "추가 예정"으로 표시한다 (내용은 아직 올리지 않는다).
/// 브랜치 합치기 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    /// 충돌한 파일들 (합치기는 되돌려 둔다).
    Conflict(Vec<String>),
}

/// FIT가 세션마다 작업 폴더에 써 넣는 파일 (agy hook 설정). 변경 보기·커밋에서 뺀다.
/// 저장소가 원래 이 파일을 갖고 있으면 에이전트가 고친 내용도 함께 빠진다 (드문 경우라 받아들임).
pub const FIT_SESSION_FILES: &[&str] = &[crate::control::hooks::AGY_HOOKS_FILE];

/// `pattern`을 이 저장소의 로컬 무시 목록(`.git/info/exclude`, 커밋되지 않음)에 더한다 (이미 있으면 그대로).
/// worktree들은 이 파일을 원본 저장소와 같이 쓴다.
pub fn exclude_locally(dir: &Path, pattern: &str) -> Result<(), String> {
    let path = git(dir, &["rev-parse", "--git-path", "info/exclude"])
        .map_err(|e| format!("git 폴더를 찾지 못했습니다: {e}"))?;
    let path = PathBuf::from(path.trim());
    let path = if path.is_absolute() {
        path
    } else {
        dir.join(path)
    };
    let text = fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(|line| line.trim() == pattern) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("무시 목록 폴더를 만들지 못했습니다: {e}"))?;
    }
    let mut text = text;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(pattern);
    text.push('\n');
    fs::write(&path, text).map_err(|e| format!("무시 목록을 쓰지 못했습니다: {e}"))
}

/// git 명령 뒤에 "FIT 파일 빼고 전부" 경로 조건을 붙인다.
fn with_fit_files_hidden(args: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    out.push("--".to_string());
    out.push(".".to_string());
    out.extend(FIT_SESSION_FILES.iter().map(|f| format!(":(exclude){f}")));
    out
}

fn mark_untracked(worktree: &Worktree) -> Result<(), String> {
    add_all(&worktree.path, &["--intent-to-add"])
        .map(|_| ())
        .map_err(|e| format!("새 파일을 확인하지 못했습니다: {e}"))
}

/// FIT 파일을 빼고 모두 더한다 (`git add -A [옵션] -- . :(exclude)<FIT 파일>`).
/// FIT 파일이 무시 목록(`.git/info/exclude`)에 있으면 git이 그 pathspec을 "무시된 파일을 지정했다"며 거절한다
/// (agy 작업 폴더의 hook 파일). 무시된 파일은 어차피 안 더해지므로 그때는 조건 없이 다시 더한다.
fn add_all(dir: &Path, options: &[&str]) -> Result<String, String> {
    let mut args = vec!["add", "-A"];
    args.extend_from_slice(options);
    match git(dir, &with_fit_files_hidden(&args)) {
        // 오류 글은 git 언어 설정에 따라 달라서, FIT 파일이 무시되는지를 직접 묻는다.
        Err(_)
            if FIT_SESSION_FILES
                .iter()
                .any(|file| git(dir, &["check-ignore", "-q", file]).is_ok()) =>
        {
            args.extend_from_slice(&["--", "."]);
            git(dir, &args)
        }
        other => other,
    }
}

/// `dir`에서 git을 실행해 표준 출력을 돌려준다. 실패하면 git의 오류 문구를 돌려준다.
/// 원본 폴더 세션의 "시작 커밋 이후 바뀐 것" (바뀐 파일 목록, 전체 diff). 새 파일도 넣는다.
/// - 사람이 쓰는 원본 저장소의 스테이징(index)을 건드리지 않도록 index를 임시로 복사해 그 위에서 새 파일을 표시한다.
/// - 사람이 직접 고친 것도 섞여 보인다 (폴더를 같이 쓰므로 구분할 수 없다).
pub fn changes_since(dir: &Path, base_commit: &str) -> Result<(Vec<ChangedFile>, String), String> {
    let temp = temp_index_copy(dir)?;
    let env = [("GIT_INDEX_FILE", temp.as_os_str())];
    let result = (|| {
        // FIT 파일을 여기서 pathspec으로 빼면, 그 파일이 무시 목록(.git/info/exclude)에 있을 때 git이
        // "무시된 파일을 지정했다"며 실패한다. 무시된 파일은 어차피 안 더해지고, 아래 diff에서 뺀다.
        git_env(dir, &["add", "-A", "--intent-to-add", "--", "."], &env)
            .map_err(|e| format!("새 파일을 확인하지 못했습니다: {e}"))?;
        let names = git_env(
            dir,
            &with_fit_files_hidden(&["diff", "--name-status", "--no-renames", base_commit]),
            &env,
        )
        .map_err(|e| format!("변경 파일 목록을 읽지 못했습니다: {e}"))?;
        let diff = git_env(dir, &with_fit_files_hidden(&["diff", base_commit]), &env)
            .map_err(|e| format!("변경 내용을 읽지 못했습니다: {e}"))?;
        let files = names
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(status, path)| ChangedFile {
                status: status.trim().to_string(),
                path: path.trim().to_string(),
            })
            .collect();
        Ok((files, diff))
    })();
    let _ = fs::remove_file(&temp);
    result
}

/// 임시 index 파일 경로 (아직 없는 파일). 쓰고 나면 지운다.
pub(crate) fn temp_index_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "fit-index-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ))
}

/// `dir` 저장소의 index를 임시 파일로 복사한다 (사람의 스테이징을 건드리지 않고 그 위에서 `add` 하려고).
/// index가 아직 없으면(빈 저장소) 빈 임시 경로만 돌려준다. 쓰고 나면 지운다.
pub(crate) fn temp_index_copy(dir: &Path) -> Result<PathBuf, String> {
    let index = git(dir, &["rev-parse", "--git-path", "index"])
        .map_err(|e| format!("git 폴더를 찾지 못했습니다: {e}"))?;
    let index = PathBuf::from(index.trim());
    let index = if index.is_absolute() {
        index
    } else {
        dir.join(index)
    };
    let temp = temp_index_path();
    if index.is_file() {
        fs::copy(&index, &temp).map_err(|e| format!("임시 index를 만들지 못했습니다: {e}"))?;
    }
    Ok(temp)
}

pub(crate) fn git<S: AsRef<std::ffi::OsStr>>(dir: &Path, args: &[S]) -> Result<String, String> {
    git_env(dir, args, &[])
}

pub(crate) fn git_env<S: AsRef<std::ffi::OsStr>>(
    dir: &Path,
    args: &[S],
    env: &[(&str, &std::ffi::OsStr)],
) -> Result<String, String> {
    let output = Command::new("git")
        .args(["-c", "core.quotepath=false"])
        .args(args)
        .envs(env.iter().copied())
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git을 실행하지 못했습니다: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(stderr.trim().to_string())
    }
}
