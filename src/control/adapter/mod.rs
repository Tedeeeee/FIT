//! 관제실이 여러 에이전트(FIT 자체 하네스, Claude Code, Antigravity, Codex)를 같은 방식으로 실행하는 공통 어댑터.

mod acp;
mod cli;
mod demo;
mod terminal;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use acp::{AcpAgentAdapter, AcpLauncher, AcpProcess, split_model};
pub use cli::CliAgentAdapter;
pub use demo::DemoHarnessAdapter;
pub use terminal::{
    CODEX_NPM_SCRIPT, HookStyle, TerminalAgentAdapter, agy_args, agy_resume_args,
    agy_settings_path, claude_args, claude_config_path, claude_project_key, claude_resume_args,
    codex_args, codex_resume_args, npm_shim_target, startup_question, trust_agy_workspace,
    trust_claude_folder, write_agy_hooks,
};

use super::model::{AutonomyLevel, WorkspaceKind};
use crate::harness::agent_loop::AgentLoopResult;
use crate::harness::event::AgentEventListener;

/// 어댑터 한 번 실행에 필요한 값들.
pub struct AdapterRun {
    pub session_id: String,
    /// 세션을 띄울 프로젝트 (터미널 어댑터가 쓴다). None이면 목록의 첫 프로젝트.
    pub project_id: Option<String>,
    /// 작업 폴더를 만들 시작점(브랜치·커밋). None이면 저장소의 현재 HEAD.
    pub base_ref: Option<String>,
    /// true면 새 작업 폴더를 만들지 않고, 세션의 작업 폴더에서 CLI의 "이전 대화 이어 가기"로 띄운다.
    pub resume: bool,
    pub prompt: String,
    /// SessionManager가 검증·확정한 모델 (None이면 어댑터 기본 동작)
    pub model: Option<String>,
    pub autonomy_level: AutonomyLevel,
    pub listener: Arc<dyn AgentEventListener>,
    pub cancel: Arc<AtomicBool>,
    /// 원본 폴더에서 바로 / 세션 전용 작업 폴더
    pub workspace: WorkspaceKind,
    /// 이어 가기일 때 전에 일하던 폴더 (원본 세션)
    pub workspace_path: Option<std::path::PathBuf>,
    /// 이어 갈 CLI 대화 ID (모르면 None → 그 폴더의 가장 최근 대화)
    pub conversation_id: Option<String>,
    /// 어댑터가 실제로 일할 곳을 정하면 알린다 (세션 정보에 남긴다).
    pub on_workspace: Arc<dyn Fn(WorkspaceInfo) + Send + Sync>,
    /// 사람을 기다리지 않는 세션: 안전장치가 사람 확인 명령·질문을 돌려보내게 hook을 건다 (터미널 어댑터만).
    pub no_wait: bool,
}

/// 세션이 실제로 일하는 곳.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub path: std::path::PathBuf,
    pub branch: Option<String>,
    pub base_commit: String,
}

/// - models()가 비어 있으면 모델 선택을 지원하지 않는 어댑터다.
/// - default_model()이 None이면 실행 도구(CLI)의 자체 기본 모델을 쓴다.
/// - 실행 자체를 할 수 없으면 `Err(사유)`를 돌려주고, 관제실은 세션을 실패로 표시한다.
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn description(&self) -> &str;

    fn models(&self) -> &[String] {
        &[]
    }

    fn default_model(&self) -> Option<&str> {
        None
    }

    /// 진짜 터미널로 실행하는 어댑터인지 (UI가 터미널 화면을 띄울지 정한다).
    fn is_terminal(&self) -> bool {
        false
    }

    /// 끝난 세션을 이어 가기 전에 확인·준비한다 (`AdapterRun::resume`). 안 되면 `Err(사유)`. 기본은 지원하지 않음.
    /// 세션 관리자는 이게 성공해야 상태를 "일하는 중"으로 바꾸고 실행을 시작한다.
    fn prepare_resume(
        &self,
        _session_id: &str,
        _project_id: Option<&str>,
        _workspace: WorkspaceKind,
    ) -> Result<(), String> {
        Err(format!(
            "{}는 세션 이어 가기를 지원하지 않습니다.",
            self.display_name()
        ))
    }

    /// 실행 중인 세션에 이어서 메시지를 보낼 수 있는지 (터미널 없이도 흐름에서 다시 시킬 수 있다).
    fn accepts_messages(&self) -> bool {
        false
    }

    /// 실행 중인 세션에 이어서 시킨다. 안 되면 `Err(사유)`.
    fn send_message(&self, _session_id: &str, _text: &str) -> Result<(), String> {
        Err(format!(
            "{}는 메시지를 따로 받지 않습니다. 터미널에서 입력해 주세요.",
            self.display_name()
        ))
    }

    /// 사람 확인을 기다리는 허락 요청에 답한다. 안 되면 `Err(사유)`.
    fn answer_permission(&self, _session_id: &str, _allow: bool) -> Result<(), String> {
        Err(format!(
            "{}는 FIT에서 허락 요청에 답하지 않습니다. 터미널에서 답해 주세요.",
            self.display_name()
        ))
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String>;
}
