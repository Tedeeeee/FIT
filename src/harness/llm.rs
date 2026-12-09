//! 모델 호출 추상화. 테스트용 Mock, 구독 CLI(claude/agy/codex), 향후 직접 API 구현을 같은 계약으로 바꿔 끼운다.

use std::fmt;

use super::event::ToolArgs;
use super::tool::ToolDefinition;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    ToolResult,
}

impl fmt::Display for MessageRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::System => "SYSTEM",
            Self::User => "USER",
            Self::Assistant => "ASSISTANT",
            Self::ToolResult => "TOOL_RESULT",
        })
    }
}

/// 모델이 하네스에 보내는 도구 실행 요청서 (tool_use).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: ToolArgs,
}

impl ToolCall {
    pub fn new(id: &str, name: &str, arguments: ToolArgs) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            arguments,
        }
    }
}

/// append-only 대화 이력을 이루는 메시지.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationMessage {
    pub role: MessageRole,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
    pub is_error: bool,
}

impl ConversationMessage {
    pub fn system(content: &str) -> Self {
        Self::plain(MessageRole::System, content)
    }

    pub fn user(content: &str) -> Self {
        Self::plain(MessageRole::User, content)
    }

    pub fn assistant(content: &str, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            tool_calls,
            ..Self::plain(MessageRole::Assistant, content)
        }
    }

    pub fn tool_result(tool_call_id: &str, content: &str, is_error: bool) -> Self {
        Self {
            tool_call_id: Some(tool_call_id.to_string()),
            is_error,
            ..Self::plain(MessageRole::ToolResult, content)
        }
    }

    fn plain(role: MessageRole, content: &str) -> Self {
        Self {
            role,
            content: content.to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            is_error: false,
        }
    }
}

/// 모델이 응답을 멈춘 이유. 루프는 응답 본문이 아니라 이 값으로 다음 행동을 정한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// 도구 호출 요청서를 끝까지 작성함
    ToolUse,
    /// 작업을 끝냈다고 판단해 종료
    EndTurn,
    /// 출력 토큰 한도에 걸려 잘림 (잘린 tool_use는 절대 실행하면 안 됨)
    MaxTokens,
    /// 안전 정책 등으로 요청을 거절
    Refusal,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmRequest {
    pub session_id: String,
    pub messages: Vec<ConversationMessage>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LlmResponse {
    pub stop_reason: StopReason,
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
}

impl LlmResponse {
    pub fn tool_use(text: &str, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            stop_reason: StopReason::ToolUse,
            text: text.to_string(),
            tool_calls,
        }
    }

    pub fn end_turn(text: &str) -> Self {
        Self {
            stop_reason: StopReason::EndTurn,
            text: text.to_string(),
            tool_calls: Vec::new(),
        }
    }

    pub fn max_tokens(partial_text: &str, truncated_tool_calls: Vec<ToolCall>) -> Self {
        Self {
            stop_reason: StopReason::MaxTokens,
            text: partial_text.to_string(),
            tool_calls: truncated_tool_calls,
        }
    }

    pub fn refusal(reason: &str) -> Self {
        Self {
            stop_reason: StopReason::Refusal,
            text: reason.to_string(),
            tool_calls: Vec::new(),
        }
    }
}

/// 모델 호출 계약. 실패는 `Err(사유)`로 돌려주며 루프가 TurnFailed(또는 취소)로 처리한다.
/// `|request| -> Result<LlmResponse, String>` 클로저도 그대로 쓸 수 있다.
pub trait LlmClient: Send + Sync {
    fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, String>;
}

impl<F> LlmClient for F
where
    F: Fn(&LlmRequest) -> Result<LlmResponse, String> + Send + Sync,
{
    fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, String> {
        self(request)
    }
}
