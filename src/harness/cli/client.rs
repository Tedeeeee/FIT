//! 구독 CLI를 하네스의 LlmClient로 연결하는 텍스트 응답 어댑터.
//! 도구 호출·결과 이력을 프롬프트에 그대로 남겨 맥락이 빠지지 않게 한다 (구조화된 tool_use 대신 텍스트 응답).

use super::PromptExecutor;
use crate::harness::event::format_args;
use crate::harness::llm::{ConversationMessage, LlmClient, LlmRequest, LlmResponse};

pub struct CliLlmClient<E: PromptExecutor> {
    executor: E,
}

impl<E: PromptExecutor> CliLlmClient<E> {
    pub fn new(executor: E) -> Self {
        Self { executor }
    }
}

impl<E: PromptExecutor> LlmClient for CliLlmClient<E> {
    fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, String> {
        let result = self
            .executor
            .execute_prompt(&format_messages(&request.messages))?;
        if !result.success {
            return Err(result.error_message.unwrap_or_else(|| {
                format!(
                    "{} CLI 호출 실패 (exitCode={})",
                    result.vendor, result.exit_code
                )
            }));
        }
        Ok(LlmResponse {
            stop_reason: result.stop_reason,
            text: result.response_text.trim().to_string(),
            tool_calls: Vec::new(),
        })
    }
}

/// 대화 이력을 `[ROLE callId=.. ERROR]` 머리말이 붙은 텍스트로 펼친다.
pub(crate) fn format_messages(messages: &[ConversationMessage]) -> String {
    let mut out = String::new();
    for message in messages {
        out.push_str(&format!("[{}", message.role));
        if let Some(id) = &message.tool_call_id {
            out.push_str(&format!(" callId={id}"));
        }
        if message.is_error {
            out.push_str(" ERROR");
        }
        out.push_str("]\n");
        if !message.content.trim().is_empty() {
            out.push_str(&message.content);
            out.push('\n');
        }
        for call in &message.tool_calls {
            out.push_str(&format!(
                "[TOOL_CALL id={} name={} args={}]\n",
                call.id,
                call.name,
                format_args(&call.arguments)
            ));
        }
        out.push('\n');
    }
    out.trim().to_string()
}
