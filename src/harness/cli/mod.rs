//! 로컬에 구독 로그인된 에이전트 CLI(claude · agy · codex)를 LLM처럼 쓰는 연동 계층.
//! 추가 API 과금 없이 텍스트 응답만 위임하며, CLI 내장 도구는 항상 끈다.

mod client;
mod parser;
mod runner;

use std::fmt;

pub use client::CliLlmClient;
pub use parser::parse;
pub use runner::{
    AGY_LOCKDOWN_SETTINGS, CODEX_DISABLED_FEATURES, CliProcessRunner, PromptExecutor,
};

use super::llm::StopReason;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliVendor {
    Claude,
    Agy,
    Codex,
}

impl fmt::Display for CliVendor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Claude => "CLAUDE",
            Self::Agy => "AGY",
            Self::Codex => "CODEX",
        })
    }
}

/// CLI 실행 결과를 벤더와 무관한 모양으로 정리한 값.
#[derive(Debug, Clone, PartialEq)]
pub struct CliExecutionResult {
    pub vendor: CliVendor,
    pub remote_session_id: Option<String>,
    pub success: bool,
    pub response_text: String,
    pub stop_reason: StopReason,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub exit_code: i32,
    pub error_message: Option<String>,
}
