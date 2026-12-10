//! `fit.toml` 설정을 읽어 관제실 어댑터 목록을 조립한다.
//! - 설정 파일 찾는 순서: `--config` 경로 → 현재 폴더 `fit.toml` → 실행 파일 폴더부터 위로 올라가며 `fit.toml`
//!   (`target\release\fit.exe`를 바로 실행해도 저장소 루트 설정을 찾는다) → 바이너리에 내장된 기본값.
//! - 설정 안의 상대 경로(`root`, `log_dir`, `worktree_dir`)는 실행 위치가 아니라 **설정 파일이 있는 폴더** 기준이다.
//! - 모델 목록은 앞뒤 공백·빈 값·중복을 정리하고 원래 순서를 지킨다.
//! - `[terminal]` 절이 있으면 터미널 세션 어댑터(M3)를 함께 만든다. 없으면 기존 어댑터만 쓴다.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;

use super::adapter::{AgentAdapter, CliAgentAdapter, DemoHarnessAdapter, TerminalAgentAdapter};
use super::hooks::HookRegistry;
use super::projects::ProjectRegistry;
use super::terminal::TerminalRegistry;
use super::worktree::WorktreeManager;
use super::worktree_service::WorktreeService;
use crate::harness::cli::CliVendor;

/// 저장소 루트의 `fit.toml`을 그대로 내장한 기본 설정.
pub const DEFAULT_CONFIG: &str = include_str!("../../fit.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitConfig {
    pub server: ServerConfig,
    pub workspace: WorkspaceConfig,
    pub cli: CliConfigs,
    #[serde(default)]
    pub terminal: Option<TerminalConfig>,
    /// 상대 경로의 기준 폴더 (읽은 설정 파일의 폴더). None이면 현재 폴더.
    #[serde(skip)]
    pub base_dir: Option<PathBuf>,
}

/// 터미널 세션 설정 (M3).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalConfig {
    /// 세션별 worktree를 만들 폴더. 워크스페이스 저장소 밖이어야 한다 (상대 경로는 실행 위치 기준).
    /// 비우면 FIT 데이터 폴더(`%LOCALAPPDATA%\FIT\worktrees\<저장소 이름>`)를 쓴다.
    #[serde(default)]
    pub worktree_dir: String,
}

impl TerminalConfig {
    /// 실제로 쓸 worktree 폴더. 비어 있으면 FIT 데이터 폴더 아래 저장소 이름 폴더.
    pub fn resolve_worktree_dir(&self, workspace_root: &Path) -> Result<PathBuf, String> {
        let configured = self.worktree_dir.trim();
        if !configured.is_empty() {
            return Ok(absolute(Path::new(configured)));
        }
        let repo_name = workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "workspace".to_string());
        Ok(fit_data_dir()?.join("worktrees").join(repo_name))
    }
}

/// FIT가 자기 데이터를 두는 폴더: Windows는 `%LOCALAPPDATA%\FIT`, 그 밖에는 `~/.local/share/fit`.
pub fn fit_data_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(dir).join("FIT"));
    }
    std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join(".local").join("share").join("fit"))
        .ok_or_else(|| "FIT 데이터 폴더를 정하지 못했습니다 (LOCALAPPDATA·HOME 없음).".to_string())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub address: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceConfig {
    pub root: PathBuf,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliConfigs {
    pub claude: CliConfig,
    pub agy: CliConfig,
    pub codex: CliConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CliConfig {
    pub executable: String,
    pub models: Vec<String>,
    pub default_model: String,
    pub timeout_secs: u64,
}

impl FitConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| format!("설정 파일 형식이 올바르지 않습니다: {e}"))
    }

    pub fn embedded() -> Self {
        Self::parse(DEFAULT_CONFIG).expect("내장 기본 설정(fit.toml)은 항상 올바라야 합니다")
    }

    /// 경로를 주면 그 파일을, 안 주면 [`find_config`]로 찾은 `fit.toml`을 읽고, 그것도 없으면 내장 기본값을 쓴다.
    pub fn load(path: Option<&Path>) -> Result<(Self, String), String> {
        let found = match path {
            Some(path) => Some(path.to_path_buf()),
            None => find_config(
                Path::new("."),
                std::env::current_exe()
                    .ok()
                    .as_deref()
                    .and_then(Path::parent),
            ),
        };
        let Some(path) = found else {
            return Ok((Self::embedded(), "내장 기본 설정".to_string()));
        };
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("설정 파일을 읽지 못했습니다 ({}): {e}", path.display()))?;
        let mut config = Self::parse(&text)?;
        config.base_dir = Some(
            absolute(&path)
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default(),
        );
        Ok((config, path.display().to_string()))
    }

    /// 설정 안의 경로를 절대 경로로 (상대 경로는 설정 파일 폴더 기준).
    pub fn resolve(&self, path: &Path) -> PathBuf {
        match &self.base_dir {
            Some(base) if path.is_relative() => absolute(&base.join(path)),
            _ => absolute(path),
        }
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.resolve(&self.workspace.root)
    }

    pub fn log_dir(&self) -> PathBuf {
        self.resolve(&self.workspace.log_dir)
    }

    /// 관제실 어댑터 목록 (이 순서가 UI 어댑터 선택 순서).
    pub fn build_adapters(&self) -> Vec<Arc<dyn AgentAdapter>> {
        let workspace = self.workspace_root();
        let cli = |id: &str,
                   name: &str,
                   command: &str,
                   vendor: CliVendor,
                   config: &CliConfig|
         -> Arc<dyn AgentAdapter> {
            Arc::new(CliAgentAdapter {
                id: id.to_string(),
                display_name: format!("{name} (구독 CLI)"),
                description: format!("로컬에 로그인된 {command} CLI로 실행 (추가 API 과금 없음)"),
                vendor,
                executable: config.executable.clone(),
                models: normalize_models(&config.models),
                default_model: blank_to_none(&config.default_model),
                working_dir: workspace.clone(),
                timeout: Duration::from_secs(config.timeout_secs),
            })
        };
        vec![
            Arc::new(DemoHarnessAdapter::new(&workspace)),
            cli(
                "claude-cli",
                "Claude Code",
                "claude",
                CliVendor::Claude,
                &self.cli.claude,
            ),
            cli(
                "agy-cli",
                "Antigravity",
                "agy",
                CliVendor::Agy,
                &self.cli.agy,
            ),
            cli(
                "codex-cli",
                "Codex",
                "codex",
                CliVendor::Codex,
                &self.cli.codex,
            ),
        ]
    }
}

/// 터미널 세션에 필요한 것: 어댑터와 작업 폴더 정리 서비스 (같은 worktree 관리자를 쓴다).
pub struct TerminalSetup {
    pub adapters: Vec<Arc<dyn AgentAdapter>>,
    pub worktrees: Arc<WorktreeService>,
    /// CLI hook 수신처. 서버를 연 뒤 `set_base_url`로 주소를 알려 줘야 hook이 켜진다.
    pub hooks: Arc<HookRegistry>,
    /// 세션을 띄울 수 있는 프로젝트(저장소) 목록. 처음 켤 때는 워크스페이스 폴더 하나.
    pub projects: Arc<ProjectRegistry>,
}

impl FitConfig {
    /// 터미널 세션 어댑터 목록. `[terminal]`이 없으면 빈 목록, 워크스페이스가 git 저장소가 아니면 오류.
    pub fn build_terminal_adapters(
        &self,
        terminals: Arc<TerminalRegistry>,
    ) -> Result<Vec<Arc<dyn AgentAdapter>>, String> {
        Ok(self
            .build_terminal_setup(terminals)?
            .map(|setup| setup.adapters)
            .unwrap_or_default())
    }

    /// 터미널 세션 어댑터와 작업 폴더 정리 서비스. `[terminal]`이 없으면 None.
    pub fn build_terminal_setup(
        &self,
        terminals: Arc<TerminalRegistry>,
    ) -> Result<Option<TerminalSetup>, String> {
        let Some(terminal) = &self.terminal else {
            return Ok(None);
        };
        let workspace = self.workspace_root();
        let worktree_dir = match terminal.worktree_dir.trim() {
            "" => terminal.resolve_worktree_dir(&workspace)?,
            configured => self.resolve(Path::new(configured)),
        };
        let worktrees = Arc::new(WorktreeManager::new(&workspace, &worktree_dir)?);
        tracing::info!(
            "세션 worktree 폴더: {}",
            worktrees.worktrees_dir().display()
        );
        worktrees.prune()?;
        let data_dir = fit_data_dir()?;
        let projects = ProjectRegistry::new(
            worktrees.clone(),
            data_dir.join("worktrees"),
            Some(data_dir.join("projects.json")),
        );
        let claude = &self.cli.claude;
        let hooks = HookRegistry::new(fit_data_dir()?.join("hooks"));
        let codex = &self.cli.codex;
        let fit_exe = std::env::current_exe()
            .inspect_err(|e| tracing::warn!("fit 실행 파일 경로를 몰라 hook 없이 실행합니다: {e}"))
            .ok();
        let finish = |adapter: TerminalAgentAdapter| -> Arc<dyn AgentAdapter> {
            let adapter = adapter.with_projects(projects.clone());
            Arc::new(match &fit_exe {
                Some(exe) => adapter.with_hooks(hooks.clone(), exe.clone()),
                None => adapter,
            })
        };
        let adapters: Vec<Arc<dyn AgentAdapter>> = vec![
            finish(TerminalAgentAdapter::claude(
                &claude.executable,
                normalize_models(&claude.models),
                blank_to_none(&claude.default_model),
                worktrees.clone(),
                terminals.clone(),
            )),
            finish(TerminalAgentAdapter::codex(
                &codex.executable,
                normalize_models(&codex.models),
                // 개인 ~/.codex 설정의 모델이 지금 계정에서 안 될 수 있어(gpt-6.1-sol은 Pro 전용) 목록 첫 모델을 기본으로.
                blank_to_none(&codex.default_model)
                    .or_else(|| normalize_models(&codex.models).into_iter().next()),
                worktrees.clone(),
                terminals.clone(),
            )),
            // Antigravity도 claude·codex처럼 터미널 + hook(작업 폴더의 `.agents/hooks.json`).
            // 메시지 방식(`AcpAgentAdapter`)은 코드만 남겨 둔다.
            finish(TerminalAgentAdapter::antigravity(
                &self.cli.agy.executable,
                normalize_models(&self.cli.agy.models),
                blank_to_none(&self.cli.agy.default_model),
                worktrees.clone(),
                terminals.clone(),
            )),
        ];
        Ok(Some(TerminalSetup {
            adapters,
            worktrees: WorktreeService::new(projects.clone(), terminals),
            hooks,
            projects,
        }))
    }
}

/// `fit.toml` 찾기: `cwd`에 있으면 그것, 없으면 `exe_dir`부터 위 폴더로 올라가며 처음 나오는 것.
pub fn find_config(cwd: &Path, exe_dir: Option<&Path>) -> Option<PathBuf> {
    let here = cwd.join("fit.toml");
    if here.is_file() {
        return Some(if cwd == Path::new(".") {
            PathBuf::from("fit.toml")
        } else {
            here
        });
    }
    exe_dir?
        .ancestors()
        .map(|dir| dir.join("fit.toml"))
        .find(|candidate| candidate.is_file())
}

/// 앞뒤 공백을 지우고 빈 값·중복을 빼되 처음 나온 순서는 지킨다.
pub fn normalize_models(models: &[String]) -> Vec<String> {
    let mut result: Vec<String> = Vec::new();
    for model in models.iter().map(|m| m.trim()).filter(|m| !m.is_empty()) {
        if !result.iter().any(|m| m == model) {
            result.push(model.to_string());
        }
    }
    result
}

fn blank_to_none(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}
