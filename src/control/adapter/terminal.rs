//! 터미널 세션 어댑터 (M3): 세션마다 Git Worktree를 만들고, 그 안에서 CLI를 진짜 터미널로 띄운다.
//! - CLI는 자기 내장 도구로 일한다. 위험한 작업의 승인은 CLI가 터미널에서 직접 묻고, 사람이 웹 터미널에서 답한다.
//! - 세션은 터미널이 끝날 때 끝난다: 종료 코드 0이면 안 읽음, 0이 아니면 실패, 취소면 취소.
//! - hook을 켜면(`with_hooks`) 터미널이 도는 동안에도 CLI hook으로 상태가 바뀐다 (질문·승인 대기 → 확인 필요,
//!   응답 끝 → 안 읽음). `claude`에는 `--settings <파일>`로 FIT hook을 넣는다 ([`crate::control::hooks`]).
//! - worktree는 세션이 끝나도 남겨 둔다. 변경 보기·남기기·버리기는 사람이 고른다.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;

use super::{AdapterRun, AgentAdapter};
use crate::control::hooks::HookRegistry;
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
    hooks: Option<ClaudeHooks>,
    /// 있으면 세션의 프로젝트에서 worktree를 만든다 (없으면 `worktrees` 하나만 쓴다).
    projects: Option<Arc<ProjectRegistry>>,
}

/// claude에 FIT hook을 넣기 위한 것: hook 수신처와 hook이 실행할 `fit.exe` 경로.
struct ClaudeHooks {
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
            hooks: None,
            projects: None,
        }
    }

    /// 세션마다 고른 프로젝트(저장소)에서 worktree를 만든다.
    pub fn with_projects(mut self, projects: Arc<ProjectRegistry>) -> Self {
        self.projects = Some(projects);
        self
    }

    /// claude에 FIT hook(`--settings <파일>`)을 넣어 터미널이 도는 동안에도 상태를 읽는다.
    pub fn with_hooks(mut self, registry: Arc<HookRegistry>, fit_exe: PathBuf) -> Self {
        self.hooks = Some(ClaudeHooks { registry, fit_exe });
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
        Self::new(
            "claude-terminal",
            "Claude Code (터미널)",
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
    }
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

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let manager = match &self.projects {
            Some(projects) => {
                projects
                    .get(run.project_id.as_deref())
                    .map_err(|e| e.message().to_string())?
                    .1
            }
            None => self.worktrees.clone(),
        };
        let worktree = manager.create(&run.session_id)?;
        let mut spec = (self.build_command)(&run, &worktree);
        let hooked = self.prepare_hooks(&run, &worktree.path);
        if let Some(settings) = &hooked {
            // 옵션은 프롬프트 구분자(`--`) 앞에 둔다. 구분자가 없으면 맨 뒤.
            let at = spec
                .args
                .iter()
                .position(|a| a == "--")
                .unwrap_or(spec.args.len());
            spec.args.splice(
                at..at,
                [
                    "--settings".to_string(),
                    settings.to_string_lossy().into_owned(),
                ],
            );
        }
        let terminal = match Terminal::spawn(&spec) {
            Ok(terminal) => terminal,
            Err(e) => {
                self.release_hooks(&run.session_id);
                return Err(e);
            }
        };
        self.terminals.insert(&run.session_id, terminal.clone());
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
        let location = format!(
            "작업 폴더: {} (브랜치 {})",
            worktree.path.display(),
            worktree.branch
        );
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
    /// hook 수신처에 세션을 등록하고 claude 설정 파일 경로를 돌려준다. hook을 못 넣으면 경고만 남기고 None.
    fn prepare_hooks(&self, run: &AdapterRun, worktree: &Path) -> Option<PathBuf> {
        let hooks = self.hooks.as_ref()?;
        let token = hooks
            .registry
            .register(&run.session_id, run.listener.clone());
        match hooks.registry.write_claude_settings(
            &run.session_id,
            &token,
            &hooks.fit_exe,
            worktree,
        ) {
            Ok(Some(path)) => Some(path),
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
