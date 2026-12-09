//! 로컬에 구독 로그인된 CLI(claude · agy · codex)를 관제실 공통 어댑터로 감싼다.
//! - 자율성 수준과 관계없이 CLI 내장 도구는 끈 채 텍스트 응답만 위임한다 (Worktree 격리 전까지 보안 훅 우회 방지).
//! - 세션 취소 신호를 CLI 실행기에 넘겨 취소 즉시 CLI 프로세스 트리를 정리한다.
//! - 세션마다 고른 모델을 CLI 모델 인자로 넘긴다. 목록 검증은 SessionManager가 맡는다.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{AdapterRun, AgentAdapter};
use crate::harness::agent_loop::{AgentLoop, AgentLoopConfig, AgentLoopResult};
use crate::harness::cli::{CliLlmClient, CliProcessRunner, CliVendor};
use crate::harness::hook::HookRunner;
use crate::harness::tool::ToolRegistry;

pub struct CliAgentAdapter {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub vendor: CliVendor,
    pub executable: String,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    pub working_dir: PathBuf,
    pub timeout: Duration,
}

impl AgentAdapter for CliAgentAdapter {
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

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let cancel = run.cancel.clone();
        let runner = CliProcessRunner::new(
            self.vendor,
            &self.executable,
            run.model.as_deref(),
            Some(&self.working_dir),
            self.timeout,
            Arc::new(move || cancel.load(Ordering::SeqCst)),
        );
        let agent_loop = AgentLoop::new(
            Arc::new(CliLlmClient::new(runner)),
            ToolRegistry::new(),
            HookRunner::empty(),
            AgentLoopConfig::defaults(),
            run.listener,
        );
        Ok(agent_loop.run(
            &run.session_id,
            "간결하고 명확하게 한국어로 답변하세요.",
            &run.prompt,
            &run.cancel,
        ))
    }
}
