//! 터미널 세션 어댑터 (M3): 세션마다 Git Worktree를 만들고, 그 안에서 CLI를 진짜 터미널로 띄운다.
//! - CLI는 자기 내장 도구로 일한다. 위험한 작업의 승인은 CLI가 터미널에서 직접 묻고, 사람이 웹 터미널에서 답한다.
//! - 세션은 터미널이 끝날 때 끝난다: 종료 코드 0이면 안 읽음, 0이 아니면 실패, 취소면 취소.
//! - hook을 켜면(`with_hooks`) 터미널이 도는 동안에도 CLI hook으로 상태가 바뀐다 (질문·승인 대기 → 확인 필요,
//!   응답 끝 → 안 읽음). `claude`에는 `--settings <파일>`로, `codex`에는 `-c hooks.…` 실행 옵션으로 FIT hook을 넣는다
//!   ([`crate::control::hooks`]). 같은 hook에 안전장치(`fit guard`)도 들어간다.
//! - worktree는 세션이 끝나도 남겨 둔다. 변경 보기·남기기·버리기는 사람이 고른다.
//! - 이어 가기(`AdapterRun::resume`): 새 worktree를 만들지 않고 세션의 worktree에서 CLI의 "이전 대화 이어 가기"를 띄운다.
//!   worktree가 세션마다 따로라서 그 폴더의 가장 최근 대화가 곧 이 세션의 대화다
//!   (`claude --continue`, `codex resume --last` — 둘 다 지금 폴더의 대화만 고른다).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;

use super::{AdapterRun, AgentAdapter, WorkspaceInfo};
use crate::control::hooks::{
    AGY_ENV_NO_WAIT, AGY_ENV_PROJECT, AGY_ENV_TOKEN, AGY_ENV_URL, AGY_ENV_WORKSPACE,
    AGY_HOOKS_FILE, AGY_HOOKS_NAME, HookRegistry, agy_hook_spec, codex_hook_args,
};
use crate::control::model::WorkspaceKind;
use crate::control::projects::ProjectRegistry;
use crate::control::terminal::{Terminal, TerminalOutcome, TerminalRegistry, TerminalSpec};
use crate::control::worktree::{Worktree, WorktreeManager};
use crate::harness::agent_loop::{AgentLoopResult, LoopStatus};
use crate::harness::event::AgentEvent;

/// 세션 실행 정보와 worktree로 터미널에 띄울 명령을 만든다.
pub type CommandBuilderFn = dyn Fn(&AdapterRun, &Worktree) -> TerminalSpec + Send + Sync;

pub struct TerminalAgentAdapter {
    id: String,
    display_name: String,
    description: String,
    models: Vec<String>,
    default_model: Option<String>,
    worktrees: Arc<WorktreeManager>,
    terminals: Arc<TerminalRegistry>,
    build_command: Box<CommandBuilderFn>,
    /// 이어 가기 명령. None이면 이어 가기를 지원하지 않는다.
    resume_command: Option<Box<CommandBuilderFn>>,
    hooks: Option<CliHooks>,
    /// hook을 어떤 CLI 방식으로 넣을지.
    hook_style: HookStyle,
    /// 있으면 세션의 프로젝트에서 worktree를 만든다 (없으면 `worktrees` 하나만 쓴다).
    projects: Option<Arc<ProjectRegistry>>,
    /// 작업 폴더 신뢰를 써 넣을 CLI 사용자 설정 파일 (claude `~/.claude.json`, agy `settings.json`).
    /// None이면 신뢰를 넣지 않는다 — 기본값이라 테스트·시험용 어댑터는 실제 사용자 설정을 건드리지 않는다.
    trust_config: Option<PathBuf>,
}

/// CLI마다 hook을 넣는 방식.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookStyle {
    /// `--settings <설정 파일>`
    Claude,
    /// `--dangerously-bypass-hook-trust -c hooks.<이벤트>=[...]`
    Codex,
    /// 작업 폴더의 `.agents/hooks.json` (agy는 실행 옵션으로 hook을 받지 않는다)
    Antigravity,
}

/// CLI에 FIT hook을 넣기 위한 것: hook 수신처와 hook이 실행할 `fit.exe` 경로.
struct CliHooks {
    registry: Arc<HookRegistry>,
    fit_exe: PathBuf,
}

impl TerminalAgentAdapter {
    pub fn new(
        id: &str,
        display_name: &str,
        description: &str,
        worktrees: Arc<WorktreeManager>,
        terminals: Arc<TerminalRegistry>,
        build_command: impl Fn(&AdapterRun, &Worktree) -> TerminalSpec + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: id.to_string(),
            display_name: display_name.to_string(),
            description: description.to_string(),
            models: Vec::new(),
            default_model: None,
            worktrees,
            terminals,
            build_command: Box::new(build_command),
            resume_command: None,
            hooks: None,
            hook_style: HookStyle::Claude,
            projects: None,
            trust_config: None,
        }
    }

    /// 새 작업 폴더를 CLI가 신뢰하도록 써 넣을 사용자 설정 파일 (`claude()`·`antigravity()`가 실제 경로로 정한다).
    pub fn with_trust_config(mut self, path: Option<PathBuf>) -> Self {
        self.trust_config = path;
        self
    }

    /// 끝난 세션을 같은 worktree에서 이어 갈 때 띄울 명령 (CLI의 "이전 대화 이어 가기").
    pub fn with_resume(
        mut self,
        resume_command: impl Fn(&AdapterRun, &Worktree) -> TerminalSpec + Send + Sync + 'static,
    ) -> Self {
        self.resume_command = Some(Box::new(resume_command));
        self
    }

    /// hook을 넣는 방식을 바꾼다 (기본은 claude 방식).
    pub fn with_hook_style(mut self, style: HookStyle) -> Self {
        self.hook_style = style;
        self
    }

    /// 세션마다 고른 프로젝트(저장소)에서 worktree를 만든다.
    pub fn with_projects(mut self, projects: Arc<ProjectRegistry>) -> Self {
        self.projects = Some(projects);
        self
    }

    /// claude에 FIT hook(`--settings <파일>`)을 넣어 터미널이 도는 동안에도 상태를 읽는다.
    pub fn with_hooks(mut self, registry: Arc<HookRegistry>, fit_exe: PathBuf) -> Self {
        self.hooks = Some(CliHooks { registry, fit_exe });
        self
    }

    pub fn with_models(mut self, models: Vec<String>, default_model: Option<String>) -> Self {
        self.models = models;
        self.default_model = default_model;
        self
    }

    /// Claude Code를 대화형으로 띄우는 터미널 어댑터. 프롬프트는 첫 요청으로 바로 들어간다.
    pub fn claude(
        executable: &str,
        models: Vec<String>,
        default_model: Option<String>,
        worktrees: Arc<WorktreeManager>,
        terminals: Arc<TerminalRegistry>,
    ) -> Self {
        let executable = executable.to_string();
        let resume_executable = executable.clone();
        Self::new(
            "claude-terminal",
            "Claude Code",
            "세션마다 worktree를 만들고 claude를 진짜 터미널로 실행 (CLI가 자기 도구로 작업, 추가 API 과금 없음)",
            worktrees,
            terminals,
            move |run, worktree| {
                TerminalSpec::new(
                    &executable,
                    claude_args(run.model.as_deref(), &run.prompt),
                    worktree.path.clone(),
                )
            },
        )
        .with_models(models, default_model)
        .with_trust_config(claude_config_path())
        .with_resume(move |run, worktree| {
            TerminalSpec::new(
                &resume_executable,
                claude_resume_args(run.model.as_deref(), run.conversation_id.as_deref()),
                worktree.path.clone(),
            )
        })
    }

    /// `codex`를 터미널로 띄우는 어댑터 (검토자 등). 모델은 `-m`.
    pub fn codex(
        executable: &str,
        models: Vec<String>,
        default_model: Option<String>,
        worktrees: Arc<WorktreeManager>,
        terminals: Arc<TerminalRegistry>,
    ) -> Self {
        let executable = executable.to_string();
        let resume_executable = executable.clone();
        Self::new(
            "codex-terminal",
            "Codex",
            "세션마다 worktree를 만들고 codex를 진짜 터미널로 실행 (구독 로그인 사용, 추가 API 과금 없음)",
            worktrees,
            terminals,
            move |run, worktree| {
                let (program, mut args) = npm_shim_target(&executable, CODEX_NPM_SCRIPT)
                    .unwrap_or_else(|| (executable.clone(), Vec::new()));
                args.extend(codex_args(run.model.as_deref(), &run.prompt));
                TerminalSpec::new(&program, args, worktree.path.clone())
            },
        )
        .with_models(models, default_model)
        .with_hook_style(HookStyle::Codex)
        .with_resume(move |run, worktree| {
            let (program, mut args) = npm_shim_target(&resume_executable, CODEX_NPM_SCRIPT)
                .unwrap_or_else(|| (resume_executable.clone(), Vec::new()));
            args.extend(codex_resume_args(
                run.model.as_deref(),
                run.conversation_id.as_deref(),
            ));
            TerminalSpec::new(&program, args, worktree.path.clone())
        })
    }

    /// Antigravity(`agy`)를 터미널로 띄우는 어댑터. 모델은 `--model`(`gemini-4-hydrogen-low`처럼 생각 수준까지 한 이름),
    /// 첫 프롬프트는 `-i`(대화를 이어 갈 수 있는 화면으로 시작). hook은 작업 폴더의 `.agents/hooks.json`으로 넣는다.
    pub fn antigravity(
        executable: &str,
        models: Vec<String>,
        default_model: Option<String>,
        worktrees: Arc<WorktreeManager>,
        terminals: Arc<TerminalRegistry>,
    ) -> Self {
        let executable = executable.to_string();
        let resume_executable = executable.clone();
        Self::new(
            "agy-terminal",
            "Antigravity",
            "세션마다 worktree를 만들고 agy를 진짜 터미널로 실행 (구독 로그인 사용, 추가 API 과금 없음)",
            worktrees,
            terminals,
            move |run, worktree| {
                TerminalSpec::new(
                    &executable,
                    agy_args(run.model.as_deref(), &run.prompt),
                    worktree.path.clone(),
                )
            },
        )
        .with_models(models, default_model)
        .with_hook_style(HookStyle::Antigravity)
        .with_trust_config(agy_settings_path())
        .with_resume(move |run, worktree| {
            TerminalSpec::new(
                &resume_executable,
                agy_resume_args(run.model.as_deref(), run.conversation_id.as_deref()),
                worktree.path.clone(),
            )
        })
    }
}

/// `agy [--model <모델>] -i <프롬프트>`.
pub fn agy_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    args.push("-i".to_string());
    args.push(prompt.to_string());
    args
}

/// `agy --conversation <대화ID> [--model <모델>]`. 대화 ID를 모르면 `--continue`(지금 폴더의 가장 최근 대화).
pub fn agy_resume_args(model: Option<&str>, conversation: Option<&str>) -> Vec<String> {
    let mut args = match conversation.filter(|c| !c.trim().is_empty()) {
        Some(id) => vec!["--conversation".to_string(), id.to_string()],
        None => vec!["--continue".to_string()],
    };
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    args
}

/// agy 사용자 설정 파일 (`~/.gemini/antigravity-cli/settings.json`).
pub fn agy_settings_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(
        PathBuf::from(home)
            .join(".gemini")
            .join("antigravity-cli")
            .join("settings.json"),
    )
}

/// agy 설정 파일을 동시에 고치지 않게 잠근다.
static AGY_SETTINGS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 작업 폴더를 agy 신뢰 폴더(`trustedWorkspaces`)에 넣는다 — 사람이 신뢰 질문에 "Yes"를 누를 때 agy가 하는 일과 같다.
/// - agy 신뢰는 하위 폴더에 이어지지 않아(홈을 신뢰해도 새 작업 폴더마다 묻는다) 세션마다 넣는다.
/// - FIT 작업 폴더 보관 폴더(`managed`) 바로 아래 항목 중 이미 지워진 것은 이때 목록에서 뺀다 (다른 항목은 그대로).
/// - 다른 설정은 순서까지 그대로 두고, 임시 파일에 쓴 뒤 바꿔 끼운다. 파일이 JSON이 아니면 건드리지 않는다.
pub fn trust_agy_workspace(
    settings: &Path,
    worktree: &Path,
    managed: Option<&Path>,
) -> Result<(), String> {
    let _guard = AGY_SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut root = match std::fs::read_to_string(settings) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or("agy 설정 파일을 읽을 수 없는 모양이라 건드리지 않습니다")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(format!("agy 설정 파일을 읽지 못했습니다: {e}")),
    };
    let target = worktree.to_string_lossy().into_owned();
    let list: Vec<serde_json::Value> = root["trustedWorkspaces"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut kept: Vec<serde_json::Value> = list
        .into_iter()
        .filter(|entry| {
            let Some(path) = entry.as_str() else {
                return true;
            };
            let stale = managed.is_some_and(|dir| Path::new(path).parent() == Some(dir))
                && !Path::new(path).exists();
            !stale && !path.eq_ignore_ascii_case(&target)
        })
        .collect();
    kept.push(serde_json::Value::String(target));
    root["trustedWorkspaces"] = serde_json::Value::Array(kept);
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    if let Some(dir) = settings.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("agy 설정 폴더를 만들지 못했습니다: {e}"))?;
    }
    let temp = settings.with_extension("json.fit-tmp");
    std::fs::write(&temp, text).map_err(|e| format!("agy 설정을 쓰지 못했습니다: {e}"))?;
    std::fs::rename(&temp, settings).map_err(|e| format!("agy 설정을 바꾸지 못했습니다: {e}"))
}

/// claude 사용자 설정 파일 (`~/.claude.json`, `CLAUDE_CONFIG_DIR`이 있으면 그 안).
pub fn claude_config_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir).join(".claude.json"));
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".claude.json"))
}

/// claude 설정 파일을 동시에 고치지 않게 잠근다.
static CLAUDE_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// claude 설정의 프로젝트 키: 경로 구분자를 `/`로 (claude가 쓰는 모양, 예: `C:/fit`).
pub fn claude_project_key(folder: &Path) -> String {
    folder.to_string_lossy().replace('\\', "/")
}

/// 워크트리를 claude 신뢰 폴더로 표시한다 (`projects["<폴더>"].hasTrustDialogAccepted = true`) — 사람이 신뢰 질문에
/// "Yes"를 누를 때 claude가 하는 일과 같다.
/// - claude 신뢰는 아래 폴더에 이어지지 않아(실제 확인: 보관 폴더를 신뢰해도 새 워크트리에서 다시 묻는다) 워크트리마다 넣는다.
/// - FIT 워크트리 보관 폴더(`managed`) 바로 아래 항목 중 폴더가 이미 지워진 것은 이때 뺀다 (다른 항목은 그대로).
/// - 바꿀 것이 없으면 파일을 건드리지 않는다(false). 바꿨으면 true.
/// - 설정 파일이 없거나 JSON 객체가 아니면 건드리지 않는다 (claude를 아직 안 쓴 PC 등).
/// - 다른 설정은 순서까지 그대로 두고, 임시 파일에 쓴 뒤 바꿔 끼운다.
pub fn trust_claude_folder(
    config: &Path,
    worktree: &Path,
    managed: Option<&Path>,
) -> Result<bool, String> {
    let _guard = CLAUDE_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = std::fs::read_to_string(config)
        .map_err(|e| format!("claude 설정 파일을 읽지 못했습니다: {e}"))?;
    let mut root = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .filter(serde_json::Value::is_object)
        .ok_or("claude 설정 파일을 읽을 수 없는 모양이라 건드리지 않습니다")?;
    let key = claude_project_key(worktree);
    let managed_key = managed.map(claude_project_key);
    if !root["projects"].is_object() {
        root["projects"] = serde_json::json!({});
    }
    let Some(projects) = root["projects"].as_object_mut() else {
        return Ok(false);
    };
    let before = projects.len();
    projects.retain(|path, _| {
        let stale = managed_key.as_deref().is_some_and(|dir| {
            Path::new(path).parent().map(claude_project_key).as_deref() == Some(dir)
        }) && path != &key
            && !Path::new(path).exists();
        !stale
    });
    let removed = projects.len() != before;
    let trusted = projects
        .get(&key)
        .and_then(|entry| entry["hasTrustDialogAccepted"].as_bool())
        == Some(true);
    if trusted && !removed {
        return Ok(false);
    }
    let entry = projects.entry(key).or_insert_with(|| serde_json::json!({}));
    if !entry.is_object() {
        *entry = serde_json::json!({});
    }
    entry["hasTrustDialogAccepted"] = serde_json::Value::Bool(true);
    let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    let temp = config.with_extension("json.fit-tmp");
    std::fs::write(&temp, text).map_err(|e| format!("claude 설정을 쓰지 못했습니다: {e}"))?;
    std::fs::rename(&temp, config).map_err(|e| format!("claude 설정을 바꾸지 못했습니다: {e}"))?;
    Ok(true)
}

/// 작업 폴더의 `.agents/hooks.json`에 FIT hook 묶음을 넣는다. 저장소에 이미 그 파일이 있으면 FIT 묶음만 더한다.
pub fn write_agy_hooks(worktree: &Path, spec: serde_json::Value) -> Result<(), String> {
    let path = worktree.join(AGY_HOOKS_FILE);
    let mut hooks = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}));
    hooks[AGY_HOOKS_NAME] = spec;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("hook 폴더를 만들지 못했습니다: {e}"))?;
    }
    let text = serde_json::to_string_pretty(&hooks).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| format!("hook 파일을 쓰지 못했습니다: {e}"))
}

/// CLI에 붙일 hook 실행 옵션과 환경값.
type HookLaunch = (Vec<String>, Vec<(String, String)>);

/// 시작 질문을 지켜보는 시간.
const STARTUP_WATCH: std::time::Duration = std::time::Duration::from_secs(120);
/// 화면 감시에 쓰는 최근 출력 크기.
const SCREEN_TAIL: usize = 16 * 1024;

/// 첫 프롬프트 전에 CLI가 묻는 질문을 화면에서 알아본다 (폴더 신뢰 확인 등).
/// - 터미널 출력은 제어 문자로 글자 사이 공백이 빠지거나 늘기 때문에, 제어 문자·공백을 지우고 소문자로 비교한다.
pub fn startup_question(screen: &str) -> Option<&'static str> {
    const PATTERNS: &[(&str, &str)] = &[
        ("trustthisfolder", "폴더 신뢰 확인"),
        ("isthisaprojectyoutrust", "폴더 신뢰 확인"),
        ("doyoutrustthefilesinthisfolder", "폴더 신뢰 확인"),
        ("trustthefilesinthisfolder", "폴더 신뢰 확인"),
    ];
    let flat = squash(screen);
    PATTERNS
        .iter()
        .find(|(pattern, _)| flat.contains(pattern))
        .map(|(_, label)| *label)
}

/// ANSI 제어 문자열과 공백을 지우고 소문자로.
fn squash(screen: &str) -> String {
    let mut out = String::with_capacity(screen.len());
    let mut chars = screen.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.next() {
                // CSI: ESC [ ... 마지막 글자(@~)
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL 또는 ESC \
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if !c.is_whitespace() && !c.is_control() {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// npm 전역 설치 폴더 안의 codex 진입 스크립트.
pub const CODEX_NPM_SCRIPT: &str = "node_modules/@openai/codex/bin/codex.js";

/// npm이 만든 `.cmd`/`.bat` 실행 파일이면 cmd.exe를 거치지 않도록 `node <스크립트>`로 바꾼다.
/// - cmd.exe는 인자 안의 `&`, `|`, `"` 등을 명령 기호로 해석해 프롬프트나 hook 옵션을 깨뜨린다.
/// - `executable`은 경로이거나 PATH에서 찾을 이름. 스크립트를 못 찾으면 None (원래대로 실행).
pub fn npm_shim_target(executable: &str, script: &str) -> Option<(String, Vec<String>)> {
    let found = which(executable)?;
    let ext = found.extension()?.to_string_lossy().to_ascii_lowercase();
    if ext != "cmd" && ext != "bat" {
        return None;
    }
    let dir = found.parent()?;
    let script = dir.join(script);
    if !script.is_file() {
        return None;
    }
    let bundled_node = dir.join("node.exe");
    let node = if bundled_node.is_file() {
        bundled_node.to_string_lossy().into_owned()
    } else {
        "node".to_string()
    };
    Some((node, vec![script.to_string_lossy().into_owned()]))
}

/// 경로면 그대로, 이름이면 PATH에서 찾는다.
fn which(executable: &str) -> Option<PathBuf> {
    let path = Path::new(executable);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(executable))
        .find(|candidate| candidate.is_file())
}

/// `codex [-m <모델>] -- <프롬프트>`.
pub fn codex_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("-m".to_string());
        args.push(model.to_string());
    }
    args.push("--".to_string());
    args.push(prompt.to_string());
    args
}

/// `codex resume <대화ID> [-m <모델>]`. 대화 ID를 모르면 `resume --last`(지금 폴더의 가장 최근 대화).
/// 프롬프트 구분자(`--`)가 없어서 hook 옵션은 맨 뒤에 붙는다.
pub fn codex_resume_args(model: Option<&str>, conversation: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "resume".to_string(),
        conversation
            .filter(|c| !c.trim().is_empty())
            .unwrap_or("--last")
            .to_string(),
    ];
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("-m".to_string());
        args.push(model.to_string());
    }
    args
}

/// `claude --resume <대화ID> [--model <모델>]`. 대화 ID를 모르면 `--continue`(지금 폴더의 가장 최근 대화).
/// 원본 폴더는 여러 세션이 같이 쓰므로 "가장 최근 대화"가 다른 세션 것일 수 있어 ID가 중요하다.
pub fn claude_resume_args(model: Option<&str>, conversation: Option<&str>) -> Vec<String> {
    let mut args = match conversation.filter(|c| !c.trim().is_empty()) {
        Some(id) => vec!["--resume".to_string(), id.to_string()],
        None => vec!["--continue".to_string()],
    };
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    args
}

/// `claude [--model <모델>] -- <프롬프트>`. `--` 뒤에 두어 `-`로 시작하는 프롬프트가 옵션으로 읽히지 않게 한다.
pub fn claude_args(model: Option<&str>, prompt: &str) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(model) = model.filter(|m| !m.trim().is_empty()) {
        args.push("--model".to_string());
        args.push(model.to_string());
    }
    args.push("--".to_string());
    args.push(prompt.to_string());
    args
}

impl AgentAdapter for TerminalAgentAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn models(&self) -> &[String] {
        &self.models
    }

    fn default_model(&self) -> Option<&str> {
        self.default_model.as_deref()
    }

    fn is_terminal(&self) -> bool {
        true
    }

    /// 작업 폴더가 남아 있는지 확인하고, 끝난 옛 터미널을 보관소에서 내린다.
    /// 그래야 이어 가기를 누른 직후 화면이 옛 터미널(기록 + 종료)에 붙지 않고 새 터미널을 기다린다.
    fn prepare_resume(
        &self,
        session_id: &str,
        project_id: Option<&str>,
        workspace: WorkspaceKind,
    ) -> Result<(), String> {
        match workspace {
            WorkspaceKind::Original => {
                self.resume_command.as_deref().ok_or_else(|| {
                    format!(
                        "{}는 세션 이어 가기를 지원하지 않습니다.",
                        self.display_name
                    )
                })?;
                self.worktree_manager(project_id)?;
            }
            WorkspaceKind::Worktree => {
                self.resume_worktree(session_id, project_id)?;
            }
        }
        self.terminals.remove_exited(session_id);
        Ok(())
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let manager = self.worktree_manager(run.project_id.as_deref())?;
        let (worktree, mut spec) = match (run.workspace, run.resume) {
            (WorkspaceKind::Original, resume) => {
                // 원본 폴더에서 바로: 작업 폴더를 만들지 않고 저장소 폴더·지금 브랜치 그대로.
                // 저장소 폴더, 또는 이름 붙인 워크트리(세션 정보의 폴더). git이 아닌 폴더면 커밋·브랜치가 없다 (branch는 빈 글).
                let path = run
                    .workspace_path
                    .clone()
                    .unwrap_or_else(|| manager.repo_root().to_path_buf());
                if !path.is_dir() {
                    return Err(format!(
                        "워크트리가 정리돼서 이 폴더에서 이어 갈 수 없습니다: {}",
                        path.display()
                    ));
                }
                let (commit, branch) = manager.head_of(&path)?;
                let worktree = Worktree {
                    session_id: run.session_id.clone(),
                    path,
                    branch: match (&branch, manager.is_git()) {
                        (Some(b), _) => b.clone(),
                        (None, true) => "HEAD".to_string(),
                        (None, false) => String::new(),
                    },
                    base_commit: commit,
                    base_branch: branch,
                };
                let spec = if resume {
                    let resume_command = self.resume_command.as_deref().ok_or_else(|| {
                        format!(
                            "{}는 세션 이어 가기를 지원하지 않습니다.",
                            self.display_name
                        )
                    })?;
                    resume_command(&run, &worktree)
                } else {
                    (self.build_command)(&run, &worktree)
                };
                (worktree, spec)
            }
            (WorkspaceKind::Worktree, true) => {
                let (worktree, resume_command) =
                    self.resume_worktree(&run.session_id, run.project_id.as_deref())?;
                let spec = resume_command(&run, &worktree);
                (worktree, spec)
            }
            (WorkspaceKind::Worktree, false) => {
                let worktree = manager.create_from(&run.session_id, run.base_ref.as_deref())?;
                let spec = (self.build_command)(&run, &worktree);
                (worktree, spec)
            }
        };
        (run.on_workspace)(WorkspaceInfo {
            path: worktree.path.clone(),
            branch: Some(worktree.branch.clone()).filter(|b| !b.is_empty()),
            base_commit: worktree.base_commit.clone(),
        });
        // 세션의 프로젝트 (안 골랐으면 목록의 첫 프로젝트). 세션 시작 hook이 이 프로젝트의 기억 카드 요약을 넣는다.
        let project = match &self.projects {
            Some(projects) => projects
                .get(run.project_id.as_deref())
                .ok()
                .map(|(project, _)| project.id),
            None => run.project_id.clone(),
        };
        let hooked = self.prepare_hooks(
            &run,
            &worktree.path,
            manager.worktrees_dir(),
            project.as_deref(),
        );
        if let Some((hook_args, hook_env)) = &hooked {
            spec.env.extend(hook_env.iter().cloned());
            // 옵션은 프롬프트 구분자(`--`) 앞에 둔다. 구분자가 없으면 맨 뒤.
            let at = spec
                .args
                .iter()
                .position(|a| a == "--")
                .unwrap_or(spec.args.len());
            spec.args.splice(at..at, hook_args.iter().cloned());
        }
        let terminal = match Terminal::spawn(&spec) {
            Ok(terminal) => terminal,
            Err(e) => {
                self.release_hooks(&run.session_id);
                return Err(e);
            }
        };
        self.terminals.insert(&run.session_id, terminal.clone());
        self.watch_startup_question(&run, &terminal);
        if hooked.is_none() {
            // hook이 있으면 첫 프롬프트 hook이 턴 시작을 알린다.
            run.listener.on_event(&AgentEvent::TurnStarted {
                session_id: run.session_id.clone(),
                turn_index: 1,
                timestamp: Utc::now(),
            });
        }

        let outcome = terminal.wait(&run.cancel);
        self.release_hooks(&run.session_id);
        let location = match run.workspace {
            WorkspaceKind::Original if worktree.branch.is_empty() => {
                format!("폴더: {}", worktree.path.display())
            }
            WorkspaceKind::Original if worktree.path != manager.repo_root() => format!(
                "워크트리: {} (브랜치 {})",
                worktree.path.display(),
                worktree.branch
            ),
            WorkspaceKind::Original => format!(
                "원본 폴더: {} (브랜치 {})",
                worktree.path.display(),
                worktree.branch
            ),
            WorkspaceKind::Worktree => format!(
                "워크트리: {} (브랜치 {})",
                worktree.path.display(),
                worktree.branch
            ),
        };
        Ok(match outcome {
            TerminalOutcome::Exited(Some(0)) => result(
                LoopStatus::Completed,
                format!("터미널이 정상 종료되었습니다. {location}"),
            ),
            TerminalOutcome::Exited(code) => result(
                LoopStatus::Failed,
                format!(
                    "터미널이 종료 코드 {}로 끝났습니다. {location}",
                    code.map_or("알 수 없음".to_string(), |c| c.to_string())
                ),
            ),
            TerminalOutcome::Cancelled => result(
                LoopStatus::Cancelled,
                format!("사용자가 세션을 취소해 터미널을 종료했습니다. {location}"),
            ),
        })
    }
}

impl TerminalAgentAdapter {
    /// 세션 프로젝트의 worktree 관리자 (프로젝트 목록이 없으면 어댑터에 준 하나).
    fn worktree_manager(&self, project_id: Option<&str>) -> Result<Arc<WorktreeManager>, String> {
        match &self.projects {
            Some(projects) => Ok(projects
                .get(project_id)
                .map_err(|e| e.message().to_string())?
                .1),
            None => Ok(self.worktrees.clone()),
        }
    }

    /// 이어 갈 세션의 worktree와 이어 가기 명령. 이어 가기를 지원하지 않거나 폴더가 정리됐으면 Err(사유).
    fn resume_worktree(
        &self,
        session_id: &str,
        project_id: Option<&str>,
    ) -> Result<(Worktree, &CommandBuilderFn), String> {
        let resume_command = self.resume_command.as_deref().ok_or_else(|| {
            format!(
                "{}는 세션 이어 가기를 지원하지 않습니다.",
                self.display_name
            )
        })?;
        let worktree = self.worktree_manager(project_id)?.open(session_id)?;
        if !worktree.path.is_dir() {
            return Err(format!(
                "워크트리가 정리돼서 이어 갈 수 없습니다. 바뀐 내용은 브랜치 {}에 남아 있습니다.",
                worktree.branch
            ));
        }
        Ok((worktree, resume_command))
    }

    /// hook 수신처에 세션을 등록하고 CLI에 붙일 hook 옵션을 돌려준다. hook을 못 넣으면 경고만 남기고 None.
    fn prepare_hooks(
        &self,
        run: &AdapterRun,
        worktree: &Path,
        managed: &Path,
        project: Option<&str>,
    ) -> Option<HookLaunch> {
        let hooks = self.hooks.as_ref()?;
        let token = hooks
            .registry
            .register(&run.session_id, run.listener.clone());
        // 워크트리(FIT 보관 폴더 안)면 claude가 새 폴더마다 신뢰를 묻지 않게 그 워크트리를 신뢰해 둔다.
        // 원본 폴더는 사람이 고른 폴더라 건드리지 않는다.
        if self.hook_style == HookStyle::Claude
            && worktree.starts_with(managed)
            && let Some(config) = self.trust_config.as_deref().filter(|c| c.is_file())
            && let Err(e) = trust_claude_folder(config, worktree, Some(managed))
        {
            tracing::warn!(
                "claude 신뢰 폴더에 넣지 못했습니다 ({}): {e}",
                run.session_id
            );
        }
        // 에이전트가 돌린 `fit memory propose`가 이 세션으로 제안을 보내게 주소·토큰을 환경값으로 넣는다 (agy는 hook도 이걸 쓴다).
        let session_env = |url: String| {
            vec![
                (AGY_ENV_URL.to_string(), url),
                (AGY_ENV_TOKEN.to_string(), token.clone()),
            ]
        };
        let prepared = match self.hook_style {
            HookStyle::Claude => hooks
                .registry
                .write_claude_settings(
                    &run.session_id,
                    &token,
                    &hooks.fit_exe,
                    worktree,
                    project,
                    run.no_wait,
                )
                .map(|path| {
                    let base = hooks.registry.base_url()?;
                    path.map(|p| {
                        (
                            vec!["--settings".to_string(), p.to_string_lossy().into_owned()],
                            session_env(format!("{base}/api/hooks/{}", run.session_id)),
                        )
                    })
                }),
            HookStyle::Codex => Ok(hooks.registry.base_url().map(|base| {
                let url = format!("{base}/api/hooks/{}", run.session_id);
                (
                    codex_hook_args(&hooks.fit_exe, &url, &token, worktree, project, run.no_wait),
                    session_env(url),
                )
            })),
            HookStyle::Antigravity => match hooks.registry.base_url() {
                None => Ok(None),
                Some(base) => {
                    let url = format!("{base}/api/hooks/{}", run.session_id);
                    // hook 파일은 폴더마다 하나(원본 폴더는 여러 세션이 같이 쓴다)라 세션 정보는 환경값으로 넘긴다.
                    write_agy_hooks(worktree, agy_hook_spec(&hooks.fit_exe)).map(|()| {
                        // git이 아닌 폴더는 숨길 git이 없다.
                        if worktree.join(".git").exists()
                            && let Err(e) =
                                crate::control::worktree::exclude_locally(worktree, AGY_HOOKS_FILE)
                        {
                            tracing::warn!("agy hook 파일을 git에서 숨기지 못했습니다: {e}");
                        }
                        // agy는 신뢰 안 한 폴더에서는 시작 때 작업 폴더 hook을 읽지 않아 첫 턴이 안전장치 없이 돈다.
                        if let Some(settings) = self.trust_config.as_deref()
                            && let Err(e) = trust_agy_workspace(settings, worktree, Some(managed))
                        {
                            tracing::warn!(
                                "agy 신뢰 폴더에 넣지 못했습니다 ({}): {e}",
                                run.session_id
                            );
                        }
                        let mut env = session_env(url);
                        env.push((
                            AGY_ENV_WORKSPACE.to_string(),
                            worktree.to_string_lossy().into_owned(),
                        ));
                        if let Some(project) = project {
                            env.push((AGY_ENV_PROJECT.to_string(), project.to_string()));
                        }
                        if run.no_wait {
                            env.push((AGY_ENV_NO_WAIT.to_string(), "1".to_string()));
                        }
                        Some((Vec::new(), env))
                    })
                }
            },
        };
        match prepared {
            Ok(Some(args)) => Some(args),
            Ok(None) => {
                tracing::warn!(
                    "서버 주소를 아직 몰라 hook 없이 실행합니다: {}",
                    run.session_id
                );
                None
            }
            Err(e) => {
                tracing::warn!("hook 없이 실행합니다 ({}): {e}", run.session_id);
                None
            }
        }
    }

    /// 첫 프롬프트 전에 CLI가 터미널에서 묻는 질문(폴더 신뢰 등)은 hook이 오지 않는다.
    /// 화면을 잠깐 지켜보다가 그런 질문이 보이면 확인 필요로 올린다 (답은 사람이 터미널에서 한다).
    fn watch_startup_question(&self, run: &AdapterRun, terminal: &Arc<Terminal>) {
        let terminal = terminal.clone();
        let listener = run.listener.clone();
        let session_id = run.session_id.clone();
        let cancel = run.cancel.clone();
        let registry = self.hooks.as_ref().map(|h| h.registry.clone());
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + STARTUP_WATCH;
            while std::time::Instant::now() < deadline {
                let prompted = registry
                    .as_ref()
                    .and_then(|r| r.turns(&session_id))
                    .is_some_and(|turns| turns > 0);
                if prompted
                    || terminal.exit_code().is_some()
                    || cancel.load(std::sync::atomic::Ordering::SeqCst)
                {
                    return;
                }
                if let Some(question) = startup_question(&terminal.history_tail(SCREEN_TAIL)) {
                    listener.on_event(&AgentEvent::NeedsUserInput {
                        session_id,
                        reason: format!("{question} — 터미널에서 답해 주세요"),
                        attempt_count: 1,
                        waiting_tool: None,
                        timestamp: Utc::now(),
                    });
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        });
    }

    fn release_hooks(&self, session_id: &str) {
        if let Some(hooks) = &self.hooks {
            hooks.registry.unregister(session_id);
        }
    }
}

fn result(status: LoopStatus, message: String) -> AgentLoopResult {
    AgentLoopResult {
        status,
        message,
        transcript: Vec::new(),
        turns_used: 1,
    }
}
