//! 프로젝트(= FIT가 세션을 띄울 수 있는 git 저장소) 목록 (마일스톤 3 프로젝트 선택).
//! - 기본 프로젝트는 `fit.toml`의 워크스페이스 저장소다. 화면에서 다른 저장소 폴더를 추가할 수 있다.
//! - 목록은 FIT 데이터 폴더의 `projects.json`에 저장한다 (기본 프로젝트는 저장하지 않고 매번 설정에서 만든다).
//! - 프로젝트마다 자기 worktree 관리자를 갖는다. 작업 폴더는 `<FIT 데이터>\worktrees\<프로젝트 ID>\<세션ID>`.
//! - 프로젝트 ID는 저장소 폴더 이름(영문·숫자·`-`·`_` 외 문자는 `-`)이고, 겹치면 `-2`, `-3`을 붙인다.
//! - 목록에서 빼도 저장소와 이미 만든 작업 폴더·브랜치는 그대로 둔다.
//! - 새 폴더 만들기: 폴더를 만들고 `git init` + 빈 첫 커밋까지 한 뒤 추가한다 (작업 폴더를 만들려면 커밋이 하나는 있어야 한다).
//! - 저장소 찾기: 흔한 위치(드라이브 바로 아래, 사용자·문서·바탕화면·source\repos 등)의 한 단계 아래 폴더 중
//!   아직 목록에 없는 git 저장소를 보여 준다. 깊이 뒤지지 않는다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use super::worktree::{NamedWorktree, WorktreeManager};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    /// 화면에 보여 줄 이름 (저장소 폴더 이름)
    pub name: String,
    /// 저장소 최상위 폴더 (git이 아니면 고른 폴더)
    pub path: PathBuf,
    /// git 저장소인지. 아니면 원본 폴더 세션만 된다.
    #[serde(default)]
    pub git: bool,
    /// 지금 체크아웃된 브랜치 (목록을 줄 때마다 새로 읽는다). git이 아니거나 브랜치가 아니면 None.
    #[serde(default)]
    pub branch: Option<String>,
    /// 이름을 붙인 워크트리들 (목록을 줄 때마다 새로 읽는다). 세션 여러 개가 같이 쓴다.
    #[serde(default)]
    pub worktrees: Vec<NamedWorktree>,
}

/// 찾은 저장소 (아직 프로젝트 목록에 없음)
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoundRepo {
    pub name: String,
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
        let mut default = project_for(default_manager.repo_root(), &[]);
        default.git = default_manager.is_git();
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

    /// 프로젝트 목록을 저장하는 폴더 (FIT 데이터 폴더). 저장하지 않으면 None.
    pub fn data_dir(&self) -> Option<PathBuf> {
        self.store
            .as_ref()
            .and_then(|path| path.parent().map(PathBuf::from))
    }

    pub fn default_id(&self) -> &str {
        &self.default_id
    }

    pub fn list(&self) -> Vec<Project> {
        self.lock()
            .iter()
            .map(|e| {
                let mut project = e.project.clone();
                project.git = e.manager.is_git();
                project.branch = e.manager.head().ok().and_then(|(_, branch)| branch);
                project.worktrees = e.manager.named_worktrees().unwrap_or_else(|err| {
                    tracing::warn!("워크트리 목록을 읽지 못했습니다 ({}): {err}", project.id);
                    Vec::new()
                });
                project
            })
            .collect()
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

    /// `parent` 아래에 `name` 폴더를 새로 만들어 git 저장소로 시작하고 프로젝트로 추가한다.
    /// 이미 있는 폴더면 거절한다 (기존 폴더는 "기존 폴더 열기"로 추가). 중간에 실패하면 만든 폴더를 지운다.
    pub fn create(&self, parent: &Path, name: &str) -> Result<Project, ProjectError> {
        let name = name.trim();
        validate_folder_name(name).map_err(ProjectError::BadRequest)?;
        if !parent.is_dir() {
            return Err(ProjectError::BadRequest(format!(
                "만들 위치가 없습니다: {}",
                parent.display()
            )));
        }
        let target = parent.join(name);
        if target.exists() {
            return Err(ProjectError::BadRequest(format!(
                "이미 있는 폴더입니다: {} (기존 폴더 열기로 추가하세요)",
                target.display()
            )));
        }
        fs::create_dir(&target).map_err(|e| {
            ProjectError::Failed(format!(
                "폴더를 만들지 못했습니다 ({}): {e}",
                target.display()
            ))
        })?;
        let result = init_repository(&target).and_then(|()| self.add(&target));
        if result.is_err() {
            // 방금 만든 빈 저장소라 지워도 잃을 것이 없다.
            let _ = fs::remove_dir_all(&target);
        }
        result
    }

    /// 흔한 위치에서 아직 목록에 없는 git 저장소를 찾는다.
    pub fn discover(&self) -> Vec<FoundRepo> {
        let known: Vec<PathBuf> = self.lock().iter().map(|e| e.project.path.clone()).collect();
        discover_in(&default_search_roots(), &known)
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
        let mut project = project_for(&repo_root, &taken);
        let manager = WorktreeManager::new(&repo_root, &self.worktrees_root.join(&project.id))
            .map_err(ProjectError::BadRequest)?;
        project.git = manager.is_git();
        project.branch = manager.head().ok().and_then(|(_, branch)| branch);
        if let Err(e) = manager.prune() {
            tracing::warn!(
                "사라진 워크트리 기록을 정리하지 못했습니다 ({}): {e}",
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

/// 새로 만들 폴더 이름 검사 (Windows에서 못 쓰는 글자·이름, 경로 구분자, 앞뒤 공백·점).
pub fn validate_folder_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("폴더 이름을 적어 주세요.".to_string());
    }
    if name.chars().count() > 100 {
        return Err("폴더 이름이 너무 깁니다 (100자까지).".to_string());
    }
    if name == "." || name == ".." {
        return Err("쓸 수 없는 폴더 이름입니다.".to_string());
    }
    if let Some(bad) = name.chars().find(|c| {
        matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()
    }) {
        return Err(format!("폴더 이름에 쓸 수 없는 글자가 있습니다: {bad:?}"));
    }
    if name.ends_with('.') || name.ends_with(' ') || name.starts_with(' ') {
        return Err("폴더 이름은 공백으로 시작하거나 점·공백으로 끝날 수 없습니다.".to_string());
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"];
    let numbered = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit();
    if reserved.contains(&stem.as_str()) || numbered {
        return Err(format!("Windows에서 쓸 수 없는 폴더 이름입니다: {name}"));
    }
    Ok(())
}

/// 빈 폴더를 git 저장소로 시작한다: `git init -b main` + 빈 첫 커밋.
/// 사용자 git 이름·메일이 없으면 커밋이 실패하므로 그때만 FIT 이름으로 커밋한다.
fn init_repository(dir: &Path) -> Result<(), ProjectError> {
    run_git(dir, &["init", "-q", "-b", "main"])?;
    let message = "첫 커밋 (FIT에서 만든 프로젝트)";
    if run_git(dir, &["commit", "-q", "--allow-empty", "-m", message]).is_err() {
        run_git(
            dir,
            &[
                "-c",
                "user.name=FIT",
                "-c",
                "user.email=fit@localhost.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                message,
            ],
        )?;
    }
    Ok(())
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(), ProjectError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| ProjectError::Failed(format!("git을 실행하지 못했습니다: {e}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(ProjectError::Failed(format!(
            "git {} 실패: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// 저장소를 찾아볼 흔한 위치. 있는 폴더만 쓴다.
fn default_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(drive) = std::env::var_os("SystemDrive") {
        let mut root = PathBuf::from(drive);
        root.push("\\");
        roots.push(root);
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let home = PathBuf::from(home);
        for sub in [
            "",
            "Desktop",
            "Documents",
            "source/repos",
            "Documents/GitHub",
            "Projects",
            "projects",
            "dev",
            "code",
            "repos",
            "workspace",
        ] {
            roots.push(if sub.is_empty() {
                home.clone()
            } else {
                home.join(sub)
            });
        }
    }
    roots.retain(|r| r.is_dir());
    roots
}

/// `roots` 바로 아래 폴더 중 `.git`이 있는 것 (이미 `known`에 있는 저장소 제외, 이름순, 최대 60개).
/// 숨김(`.`으로 시작)·`$`로 시작·Windows 시스템 폴더는 건너뛴다.
pub fn discover_in(roots: &[PathBuf], known: &[PathBuf]) -> Vec<FoundRepo> {
    const SKIP: [&str; 8] = [
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "appdata",
        "recovery",
        "perflogs",
        "system volume information",
    ];
    let normalize = |p: &Path| {
        dunce::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .to_lowercase()
    };
    let known: Vec<String> = known.iter().map(|p| normalize(p)).collect();
    let mut found: Vec<FoundRepo> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for root in roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.')
                || name.starts_with('$')
                || SKIP.contains(&name.to_lowercase().as_str())
            {
                continue;
            }
            if !path.is_dir() || !path.join(".git").exists() {
                continue;
            }
            let key = normalize(&path);
            if known.contains(&key) || seen.contains(&key) {
                continue;
            }
            seen.push(key);
            found.push(FoundRepo {
                name,
                path: dunce::canonicalize(&path).unwrap_or(path),
            });
        }
    }
    found.sort_by_key(|p| p.name.to_lowercase());
    found.truncate(60);
    found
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
        git: false,
        branch: None,
        worktrees: Vec::new(),
    }
}
