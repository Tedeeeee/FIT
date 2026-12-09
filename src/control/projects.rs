//! 프로젝트(= FIT가 세션을 띄울 수 있는 git 저장소) 목록 (마일스톤 3 프로젝트 선택).
//! - 기본 프로젝트는 `fit.toml`의 워크스페이스 저장소다. 화면에서 다른 저장소 폴더를 추가할 수 있다.
//! - 목록은 FIT 데이터 폴더의 `projects.json`에 저장한다 (기본 프로젝트는 저장하지 않고 매번 설정에서 만든다).
//! - 프로젝트마다 자기 worktree 관리자를 갖는다. 작업 폴더는 `<FIT 데이터>\worktrees\<프로젝트 ID>\<세션ID>`.
//! - 프로젝트 ID는 저장소 폴더 이름(영문·숫자·`-`·`_` 외 문자는 `-`)이고, 겹치면 `-2`, `-3`을 붙인다.
//! - 목록에서 빼도 저장소와 이미 만든 작업 폴더·브랜치는 그대로 둔다.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::worktree::WorktreeManager;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    /// 화면에 보여 줄 이름 (저장소 폴더 이름)
    pub name: String,
    /// 저장소 최상위 폴더
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectError {
    NotFound(String),
    BadRequest(String),
    Failed(String),
}

impl ProjectError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m) | Self::BadRequest(m) | Self::Failed(m) => m,
        }
    }
}

struct Entry {
    project: Project,
    manager: Arc<WorktreeManager>,
}

pub struct ProjectRegistry {
    entries: Mutex<Vec<Entry>>,
    default_id: String,
    /// 추가한 프로젝트의 작업 폴더를 만들 상위 폴더 (`<여기>\<프로젝트 ID>`)
    worktrees_root: PathBuf,
    /// 추가한 프로젝트 목록 저장 파일. None이면 저장하지 않는다 (테스트용).
    store: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct StoredProject {
    path: PathBuf,
}

impl ProjectRegistry {
    /// 기본 프로젝트(이미 만든 worktree 관리자)와 저장 파일로 목록을 만든다. 저장된 프로젝트 중 열 수 없는 것은 건너뛴다.
    pub fn new(
        default_manager: Arc<WorktreeManager>,
        worktrees_root: PathBuf,
        store: Option<PathBuf>,
    ) -> Arc<Self> {
        let default = project_for(default_manager.repo_root(), &[]);
        let registry = Self {
            default_id: default.id.clone(),
            entries: Mutex::new(vec![Entry {
                project: default,
                manager: default_manager,
            }]),
            worktrees_root,
            store,
        };
        for stored in registry.load() {
            if let Err(e) = registry.insert(&stored.path) {
                tracing::warn!("저장된 프로젝트를 열지 못해 건너뜁니다: {e:?}");
            }
        }
        Arc::new(registry)
    }

    /// 프로젝트 하나뿐인 목록 (테스트·저장 없는 실행용).
    pub fn single(manager: Arc<WorktreeManager>) -> Arc<Self> {
        let root = manager
            .worktrees_dir()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        Self::new(manager, root, None)
    }

    pub fn default_id(&self) -> &str {
        &self.default_id
    }

    pub fn list(&self) -> Vec<Project> {
        self.lock().iter().map(|e| e.project.clone()).collect()
    }

    /// git 저장소 폴더를 프로젝트로 추가한다. 이미 있는 저장소면 그 프로젝트를 돌려준다.
    pub fn add(&self, path: &Path) -> Result<Project, ProjectError> {
        let project = self.insert(path)?;
        self.save()?;
        Ok(project)
    }

    /// 목록에서 뺀다 (저장소·작업 폴더는 그대로). 기본 프로젝트는 뺄 수 없다.
    pub fn remove(&self, id: &str) -> Result<(), ProjectError> {
        if id == self.default_id {
            return Err(ProjectError::BadRequest(
                "기본 프로젝트(fit.toml의 워크스페이스)는 목록에서 뺄 수 없습니다.".to_string(),
            ));
        }
        {
            let mut entries = self.lock();
            let before = entries.len();
            entries.retain(|e| e.project.id != id);
            if entries.len() == before {
                return Err(ProjectError::NotFound(format!(
                    "프로젝트를 찾을 수 없습니다: {id}"
                )));
            }
        }
        self.save()
    }

    /// 프로젝트와 그 worktree 관리자. None이면 기본 프로젝트.
    pub fn get(&self, id: Option<&str>) -> Result<(Project, Arc<WorktreeManager>), ProjectError> {
        let id = id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.default_id);
        self.lock()
            .iter()
            .find(|e| e.project.id == id)
            .map(|e| (e.project.clone(), e.manager.clone()))
            .ok_or_else(|| ProjectError::NotFound(format!("프로젝트를 찾을 수 없습니다: {id}")))
    }

    pub fn all(&self) -> Vec<(Project, Arc<WorktreeManager>)> {
        self.lock()
            .iter()
            .map(|e| (e.project.clone(), e.manager.clone()))
            .collect()
    }

    fn insert(&self, path: &Path) -> Result<Project, ProjectError> {
        if !path.is_dir() {
            return Err(ProjectError::BadRequest(format!(
                "폴더가 없습니다: {}",
                path.display()
            )));
        }
        // 저장소 최상위를 찾기 위해 임시 관리자를 먼저 만든다 (worktree 폴더는 아직 안 만든다).
        let probe = WorktreeManager::new(path, &self.worktrees_root.join(".probe"))
            .map_err(ProjectError::BadRequest)?;
        let repo_root = probe.repo_root().to_path_buf();
        let mut entries = self.lock();
        if let Some(existing) = entries.iter().find(|e| e.project.path == repo_root) {
            return Ok(existing.project.clone());
        }
        let taken: Vec<String> = entries.iter().map(|e| e.project.id.clone()).collect();
        let project = project_for(&repo_root, &taken);
        let manager = WorktreeManager::new(&repo_root, &self.worktrees_root.join(&project.id))
            .map_err(ProjectError::BadRequest)?;
        if let Err(e) = manager.prune() {
            tracing::warn!(
                "사라진 작업 폴더 기록을 정리하지 못했습니다 ({}): {e}",
                project.id
            );
        }
        entries.push(Entry {
            project: project.clone(),
            manager: Arc::new(manager),
        });
        Ok(project)
    }

    fn load(&self) -> Vec<StoredProject> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        fs::read_to_string(store)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), ProjectError> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let stored: Vec<StoredProject> = self
            .lock()
            .iter()
            .filter(|e| e.project.id != self.default_id)
            .map(|e| StoredProject {
                path: e.project.path.clone(),
            })
            .collect();
        if let Some(dir) = store.parent() {
            fs::create_dir_all(dir).map_err(|e| {
                ProjectError::Failed(format!("프로젝트 목록 폴더를 만들지 못했습니다: {e}"))
            })?;
        }
        let text = serde_json::to_string_pretty(&stored)
            .map_err(|e| ProjectError::Failed(format!("프로젝트 목록을 만들지 못했습니다: {e}")))?;
        fs::write(store, text)
            .map_err(|e| ProjectError::Failed(format!("프로젝트 목록을 저장하지 못했습니다: {e}")))
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 저장소 폴더 이름으로 프로젝트를 만든다. ID가 이미 쓰이고 있으면 `-2`, `-3`을 붙인다.
fn project_for(repo_root: &Path, taken: &[String]) -> Project {
    let name = repo_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workspace".to_string());
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if base.trim_matches('-').is_empty() {
        base = "project".to_string();
    }
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    Project {
        id,
        name,
        path: repo_root.to_path_buf(),
    }
}
