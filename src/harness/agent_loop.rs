//! 아래층 하네스 코어 루프.
//! - 대화 이력은 append-only로만 쌓아 프롬프트 캐시를 보존한다.
//! - 모델의 stopReason(TOOL_USE · END_TURN · MAX_TOKENS · REFUSAL)으로 다음 행동을 명시적으로 나눈다.
//! - 훅 4개(SessionStart · PreToolUse · PostToolUse · Stop)를 fail-closed로 실행한다.
//! - 완료 게이트(Stop)가 상한 이상 막히면 무한 루프 대신 NeedsUserInput(확인 필요)으로 올린다.
//! - LLM·리스너 오류와 패닉을 격리해 관제실에 반드시 종료 이벤트가 전달되게 한다.
//! - 취소 신호 이후 생긴 오류(예: 취소로 강제 종료된 CLI)는 FAILED가 아니라 CANCELLED로 끝낸다.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use chrono::Utc;

use super::event::{AgentEvent, AgentEventListener};
use super::hook::{HookContext, HookDecision, HookRunner};
use super::llm::{ConversationMessage, LlmClient, LlmRequest, LlmResponse, StopReason, ToolCall};
use super::tool::{ToolRegistry, ToolResult};
use crate::util::{catch_panic, has_text};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentLoopConfig {
    pub max_turns: u32,
    pub max_consecutive_stop_blocks: u32,
    pub max_total_stop_blocks: u32,
    pub initial_max_tokens: u32,
    pub max_tokens_ceiling: u32,
    pub max_token_retry_limit: u32,
}

impl AgentLoopConfig {
    pub fn new(
        max_turns: u32,
        max_consecutive_stop_blocks: u32,
        max_total_stop_blocks: u32,
        initial_max_tokens: u32,
        max_tokens_ceiling: u32,
        max_token_retry_limit: u32,
    ) -> Result<Self, String> {
        if max_turns == 0 || max_consecutive_stop_blocks == 0 || initial_max_tokens == 0 {
            return Err(
                "maxTurns, maxConsecutiveStopBlocks, initialMaxTokens는 1 이상이어야 합니다."
                    .to_string(),
            );
        }
        if max_total_stop_blocks < max_consecutive_stop_blocks {
            return Err(
                "maxTotalStopBlocks는 maxConsecutiveStopBlocks 이상이어야 합니다.".to_string(),
            );
        }
        if max_tokens_ceiling < initial_max_tokens {
            return Err("maxTokensCeiling은 initialMaxTokens 이상이어야 합니다.".to_string());
        }
        Ok(Self {
            max_turns,
            max_consecutive_stop_blocks,
            max_total_stop_blocks,
            initial_max_tokens,
            max_tokens_ceiling,
            max_token_retry_limit,
        })
    }

    /// 최대 20턴, 완료 게이트 연속 3회·누적 6회 차단 시 확인 필요, 토큰 4096 → 최대 32768, 재시도 2회.
    pub fn defaults() -> Self {
        Self::new(20, 3, 6, 4096, 32_768, 2).expect("기본 설정은 항상 유효하다")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopStatus {
    Completed,
    NeedsUserInput,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentLoopResult {
    pub status: LoopStatus,
    pub message: String,
    pub transcript: Vec<ConversationMessage>,
    pub turns_used: u32,
}

pub struct AgentLoop {
    llm: Arc<dyn LlmClient>,
    tools: ToolRegistry,
    hooks: HookRunner,
    config: AgentLoopConfig,
    listener: Arc<dyn AgentEventListener>,
}

struct RunState<'a> {
    session_id: String,
    messages: Vec<ConversationMessage>,
    cancel: &'a AtomicBool,
    max_tokens: u32,
    consecutive_stop_blocks: u32,
    total_stop_blocks: u32,
    max_token_retries: u32,
    turns_used: u32,
}

impl RunState<'_> {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// 루프 한 단계의 결과: 계속하거나(None) 결과를 들고 끝낸다(Some).
type Step = Option<AgentLoopResult>;

impl AgentLoop {
    pub fn new(
        llm: Arc<dyn LlmClient>,
        tools: ToolRegistry,
        hooks: HookRunner,
        config: AgentLoopConfig,
        listener: Arc<dyn AgentEventListener>,
    ) -> Self {
        Self {
            llm,
            tools,
            hooks,
            config,
            listener,
        }
    }

    pub fn run(
        &self,
        session_id: &str,
        system_prompt: &str,
        user_prompt: &str,
        cancel: &AtomicBool,
    ) -> AgentLoopResult {
        let mut state = RunState {
            session_id: session_id.to_string(),
            messages: Vec::new(),
            cancel,
            max_tokens: self.config.initial_max_tokens,
            consecutive_stop_blocks: 0,
            total_stop_blocks: 0,
            max_token_retries: 0,
            turns_used: 0,
        };
        match catch_panic(|| self.execute_loop(&mut state, system_prompt, user_prompt)) {
            Ok(Ok(result)) => result,
            Ok(Err(detail)) | Err(detail) => self.fail_on_error(&mut state, &detail),
        }
    }

    fn fail_on_error(&self, state: &mut RunState, detail: &str) -> AgentLoopResult {
        if state.is_cancelled() {
            return self.fail(
                state,
                LoopStatus::Cancelled,
                "실행 중 사용자에 의해 취소되었습니다.",
            );
        }
        self.fail(
            state,
            LoopStatus::Failed,
            &format!("루프 실행 중 예기치 않은 오류가 발생했습니다: {detail}"),
        )
    }

    fn execute_loop(
        &self,
        state: &mut RunState,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<AgentLoopResult, String> {
        if state.is_cancelled() {
            return Ok(self.fail(
                state,
                LoopStatus::Cancelled,
                "실행 시작 전 사용자에 의해 취소되었습니다.",
            ));
        }
        if user_prompt.trim().is_empty() {
            return Ok(self.fail(
                state,
                LoopStatus::Failed,
                "사용자 프롬프트가 비어 있습니다.",
            ));
        }
        if let Some(failure) = self.initialize_session(state, system_prompt, user_prompt) {
            return Ok(failure);
        }
        while state.turns_used < self.config.max_turns {
            if state.is_cancelled() {
                return Ok(self.fail(
                    state,
                    LoopStatus::Cancelled,
                    "사용자에 의해 취소되었습니다.",
                ));
            }
            let response = self.request_next_turn(state)?;
            if state.is_cancelled() {
                return Ok(self.fail(
                    state,
                    LoopStatus::Cancelled,
                    "모델 응답 수신 직후 사용자에 의해 취소되었습니다.",
                ));
            }
            if let Some(finished) = self.dispatch(state, response) {
                return Ok(finished);
            }
        }
        let reason = format!(
            "최대 턴 수({})를 초과해 사람 확인이 필요합니다.",
            self.config.max_turns
        );
        let attempts = state.turns_used;
        Ok(self.escalate(state, &reason, attempts))
    }

    fn initialize_session(
        &self,
        state: &mut RunState,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Step {
        if has_text(Some(system_prompt)) {
            state
                .messages
                .push(ConversationMessage::system(system_prompt));
        }
        match self
            .hooks
            .run(&HookContext::session_start(&state.session_id))
        {
            HookDecision::Block(reason) => {
                return Some(self.fail(
                    state,
                    LoopStatus::Failed,
                    &format!("SessionStart 차단: {reason}"),
                ));
            }
            HookDecision::Allow(extra) => {
                if let Some(extra) = extra.filter(|e| has_text(Some(e))) {
                    state.messages.push(ConversationMessage::user(&extra));
                }
            }
        }
        state.messages.push(ConversationMessage::user(user_prompt));
        None
    }

    fn request_next_turn(&self, state: &mut RunState) -> Result<LlmResponse, String> {
        state.turns_used += 1;
        self.emit(AgentEvent::TurnStarted {
            session_id: state.session_id.clone(),
            turn_index: state.turns_used,
            timestamp: Utc::now(),
        });
        let request = LlmRequest {
            session_id: state.session_id.clone(),
            messages: state.messages.clone(),
            tools: self.tools.definitions(),
            max_tokens: state.max_tokens,
        };
        self.llm.complete(&request)
    }

    fn dispatch(&self, state: &mut RunState, response: LlmResponse) -> Step {
        match response.stop_reason {
            StopReason::ToolUse => self.handle_tool_use(state, response),
            StopReason::EndTurn => self.handle_end_turn(state, response),
            StopReason::MaxTokens => self.handle_max_tokens(state),
            StopReason::Refusal => Some(self.fail(
                state,
                LoopStatus::Failed,
                &format!("모델이 요청을 거절했습니다: {}", response.text),
            )),
        }
    }

    fn handle_tool_use(&self, state: &mut RunState, response: LlmResponse) -> Step {
        if response.tool_calls.is_empty() {
            return Some(self.fail(
                state,
                LoopStatus::Failed,
                "모델이 TOOL_USE를 반환했으나 호출할 도구가 비어 있습니다.",
            ));
        }
        state.consecutive_stop_blocks = 0;
        self.reset_token_retry(state);
        state.messages.push(ConversationMessage::assistant(
            &response.text,
            response.tool_calls.clone(),
        ));
        let mut cancelled_midway = false;
        for call in &response.tool_calls {
            if cancelled_midway || state.is_cancelled() {
                cancelled_midway = true;
                state.messages.push(ConversationMessage::tool_result(
                    &call.id,
                    "사용자 취소로 인해 도구 실행이 건너뛰어졌습니다.",
                    true,
                ));
                continue;
            }
            self.execute_single_tool(state, call);
        }
        cancelled_midway.then(|| {
            self.fail(
                state,
                LoopStatus::Cancelled,
                "도구 실행 중 사용자에 의해 취소되었습니다.",
            )
        })
    }

    fn execute_single_tool(&self, state: &mut RunState, call: &ToolCall) {
        self.emit(AgentEvent::ToolRequested {
            session_id: state.session_id.clone(),
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            arguments: call.arguments.clone(),
            timestamp: Utc::now(),
        });
        if let HookDecision::Block(reason) = self
            .hooks
            .run(&HookContext::pre_tool_use(&state.session_id, Some(call)))
        {
            self.emit(AgentEvent::ToolBlocked {
                session_id: state.session_id.clone(),
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                reason: reason.clone(),
                timestamp: Utc::now(),
            });
            state.messages.push(ConversationMessage::tool_result(
                &call.id,
                &format!("훅에 의해 실행이 차단되었습니다: {reason}"),
                true,
            ));
            return;
        }
        let started = Instant::now();
        let result = self.tools.execute(&call.name, &call.arguments);
        self.emit(AgentEvent::ToolExecuted {
            session_id: state.session_id.clone(),
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            output: result.output.clone(),
            is_error: result.is_error,
            duration_ms: started.elapsed().as_millis() as u64,
            call_key: None,
            test: None,
            timestamp: Utc::now(),
        });
        let processed = self.apply_post_tool_hook(&state.session_id, call, result);
        state.messages.push(ConversationMessage::tool_result(
            &call.id,
            &processed.output,
            processed.is_error,
        ));
    }

    fn apply_post_tool_hook(
        &self,
        session_id: &str,
        call: &ToolCall,
        result: ToolResult,
    ) -> ToolResult {
        match self
            .hooks
            .run(&HookContext::post_tool_use(session_id, call, &result))
        {
            HookDecision::Allow(Some(extra)) if has_text(Some(&extra)) => ToolResult {
                output: format!("{}\n[Hook 안내] {extra}", result.output),
                is_error: result.is_error,
            },
            HookDecision::Allow(_) => result,
            HookDecision::Block(reason) => ToolResult {
                output: format!("{}\n[PostToolUse 차단] {reason}", result.output),
                is_error: true,
            },
        }
    }

    fn handle_end_turn(&self, state: &mut RunState, response: LlmResponse) -> Step {
        self.reset_token_retry(state);
        state
            .messages
            .push(ConversationMessage::assistant(&response.text, Vec::new()));
        let attempt = state.consecutive_stop_blocks + 1;
        match self.hooks.run(&HookContext::stop(
            &state.session_id,
            &response.text,
            attempt,
        )) {
            HookDecision::Block(reason) => self.handle_stop_block(state, &reason, attempt),
            HookDecision::Allow(_) => {
                self.emit(AgentEvent::TurnCompleted {
                    session_id: state.session_id.clone(),
                    final_message: response.text.clone(),
                    turn_count: state.turns_used,
                    timestamp: Utc::now(),
                });
                Some(AgentLoopResult {
                    status: LoopStatus::Completed,
                    message: response.text,
                    transcript: state.messages.clone(),
                    turns_used: state.turns_used,
                })
            }
        }
    }

    fn handle_stop_block(&self, state: &mut RunState, reason: &str, attempt: u32) -> Step {
        state.consecutive_stop_blocks = attempt;
        state.total_stop_blocks += 1;
        if state.consecutive_stop_blocks >= self.config.max_consecutive_stop_blocks {
            let count = state.consecutive_stop_blocks;
            let message =
                format!("완료 게이트가 연속 {count}회 차단되어 사람 확인이 필요합니다: {reason}");
            return Some(self.escalate(state, &message, count));
        }
        if state.total_stop_blocks >= self.config.max_total_stop_blocks {
            let count = state.total_stop_blocks;
            let message =
                format!("완료 게이트가 누적 {count}회 차단되어 사람 확인이 필요합니다: {reason}");
            return Some(self.escalate(state, &message, count));
        }
        state.messages.push(ConversationMessage::user(&format!(
            "[완료 게이트 실패 {}/{}] 아직 끝낼 수 없습니다: {reason}",
            state.consecutive_stop_blocks, self.config.max_consecutive_stop_blocks
        )));
        None
    }

    /// 잘린 응답의 tool_use는 절대 실행하지 않고 이력에도 남기지 않은 채, 토큰 한도를 올려 다시 묻는다.
    fn handle_max_tokens(&self, state: &mut RunState) -> Step {
        state.max_token_retries += 1;
        if state.max_token_retries > self.config.max_token_retry_limit {
            let message = format!(
                "응답이 MAX_TOKENS로 반복 잘려 실행을 중단했습니다 (재시도 {}회 초과).",
                self.config.max_token_retry_limit
            );
            return Some(self.fail(state, LoopStatus::Failed, &message));
        }
        state.max_tokens = state
            .max_tokens
            .saturating_mul(2)
            .min(self.config.max_tokens_ceiling);
        self.emit(AgentEvent::TurnRetried {
            session_id: state.session_id.clone(),
            turn_index: state.turns_used,
            next_max_tokens: state.max_tokens,
            reason: "MAX_TOKENS 응답 잘림으로 토큰 한도 상향 재시도".to_string(),
            timestamp: Utc::now(),
        });
        None
    }

    fn reset_token_retry(&self, state: &mut RunState) {
        state.max_token_retries = 0;
        state.max_tokens = self.config.initial_max_tokens;
    }

    fn escalate(&self, state: &mut RunState, reason: &str, attempt_count: u32) -> AgentLoopResult {
        self.emit(AgentEvent::NeedsUserInput {
            session_id: state.session_id.clone(),
            reason: reason.to_string(),
            attempt_count,
            waiting_tool: None,
            timestamp: Utc::now(),
        });
        self.result(state, LoopStatus::NeedsUserInput, reason)
    }

    fn fail(&self, state: &mut RunState, status: LoopStatus, reason: &str) -> AgentLoopResult {
        self.emit(AgentEvent::TurnFailed {
            session_id: state.session_id.clone(),
            reason: reason.to_string(),
            timestamp: Utc::now(),
        });
        self.result(state, status, reason)
    }

    fn result(&self, state: &RunState, status: LoopStatus, message: &str) -> AgentLoopResult {
        AgentLoopResult {
            status,
            message: message.to_string(),
            transcript: state.messages.clone(),
            turns_used: state.turns_used,
        }
    }

    fn emit(&self, event: AgentEvent) {
        if let Err(detail) = catch_panic(|| self.listener.on_event(&event)) {
            tracing::warn!(
                session_id = event.session_id(),
                event = event.type_name(),
                "이벤트 리스너 오류를 격리했습니다: {detail}"
            );
        }
    }
}
