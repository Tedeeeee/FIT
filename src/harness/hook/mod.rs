//! 루프의 정해진 시점 4곳(SessionStart·PreToolUse·PostToolUse·Stop)에서 규칙 코드로 실행되는 훅.

pub mod security;

use std::sync::Arc;

use super::llm::ToolCall;
use super::tool::ToolResult;
use crate::util::catch_panic;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPoint {
    SessionStart,
    PreToolUse,
    PostToolUse,
    Stop,
}

/// 훅 판정. Allow는 통과(필요하면 안내 문구 첨부), Block은 차단과 사유 전달.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow(Option<String>),
    Block(String),
}

impl HookDecision {
    pub fn allow() -> Self {
        Self::Allow(None)
    }

    pub fn allow_with_context(context: &str) -> Self {
        Self::Allow(Some(context.to_string()))
    }

    pub fn block(reason: &str) -> Self {
        if reason.trim().is_empty() {
            Self::Block("훅 정책에 의해 차단되었습니다.".to_string())
        } else {
            Self::Block(reason.to_string())
        }
    }
}

#[derive(Debug, Clone)]
pub struct HookContext {
    pub session_id: String,
    pub point: HookPoint,
    pub tool_call: Option<ToolCall>,
    pub tool_result: Option<ToolResult>,
    pub assistant_text: Option<String>,
    pub stop_attempt: u32,
}

impl HookContext {
    pub fn session_start(session_id: &str) -> Self {
        Self::at(session_id, HookPoint::SessionStart)
    }

    pub fn pre_tool_use(session_id: &str, tool_call: Option<&ToolCall>) -> Self {
        Self {
            tool_call: tool_call.cloned(),
            ..Self::at(session_id, HookPoint::PreToolUse)
        }
    }

    pub fn post_tool_use(session_id: &str, tool_call: &ToolCall, tool_result: &ToolResult) -> Self {
        Self {
            tool_call: Some(tool_call.clone()),
            tool_result: Some(tool_result.clone()),
            ..Self::at(session_id, HookPoint::PostToolUse)
        }
    }

    pub fn stop(session_id: &str, assistant_text: &str, stop_attempt: u32) -> Self {
        Self {
            assistant_text: Some(assistant_text.to_string()),
            stop_attempt,
            ..Self::at(session_id, HookPoint::Stop)
        }
    }

    fn at(session_id: &str, point: HookPoint) -> Self {
        Self {
            session_id: session_id.to_string(),
            point,
            tool_call: None,
            tool_result: None,
            assistant_text: None,
            stop_attempt: 0,
        }
    }
}

/// 훅 계약. 판정을 내릴 수 없으면 `Err(사유)`를 돌려주고, 실행기는 이를 차단으로 처리한다(fail-closed).
pub trait Hook: Send + Sync {
    fn name(&self) -> &str;
    fn point(&self) -> HookPoint;
    fn evaluate(&self, context: &HookContext) -> Result<HookDecision, String>;
}

/// 등록된 훅을 시점별로 차례대로 실행한다.
/// - Block이 하나라도 나오면 그 자리에서 멈추고 사유를 돌려준다.
/// - 훅이 오류를 내거나 패닉하면 안전을 위해 Block으로 처리한다.
#[derive(Clone, Default)]
pub struct HookRunner {
    hooks: Vec<Arc<dyn Hook>>,
}

impl HookRunner {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn of(hooks: Vec<Arc<dyn Hook>>) -> Self {
        Self { hooks }
    }

    pub fn run(&self, context: &HookContext) -> HookDecision {
        let mut contexts = Vec::new();
        for hook in self.hooks.iter().filter(|h| h.point() == context.point) {
            match evaluate_safely(hook.as_ref(), context) {
                HookDecision::Block(reason) => return HookDecision::Block(reason),
                HookDecision::Allow(Some(extra)) if !extra.trim().is_empty() => {
                    contexts.push(extra)
                }
                HookDecision::Allow(_) => {}
            }
        }
        if contexts.is_empty() {
            HookDecision::allow()
        } else {
            HookDecision::Allow(Some(contexts.join("\n")))
        }
    }
}

fn evaluate_safely(hook: &dyn Hook, context: &HookContext) -> HookDecision {
    match catch_panic(|| hook.evaluate(context)) {
        Ok(Ok(decision)) => decision,
        Ok(Err(detail)) | Err(detail) => HookDecision::block(&format!(
            "훅 '{}' 실행 중 오류가 발생하여 안전을 위해 차단되었습니다: {detail}",
            hook.name()
        )),
    }
}
