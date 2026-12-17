//! 에이전트 루프가 실행 중에 내보내는 도메인 이벤트.
//! 위층 관제실(UI, 상태 머신, 로그)은 이 이벤트 흐름만 보고 상태를 갱신한다.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub type Timestamp = DateTime<Utc>;
/// 도구 호출 인자. JSON 객체 그대로이며 입력 순서를 유지한다.
pub type ToolArgs = Map<String, Value>;

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    TurnStarted {
        session_id: String,
        turn_index: u32,
        timestamp: Timestamp,
    },
    TurnRetried {
        session_id: String,
        turn_index: u32,
        next_max_tokens: u32,
        reason: String,
        timestamp: Timestamp,
    },
    ToolRequested {
        session_id: String,
        tool_call_id: String,
        tool_name: String,
        arguments: ToolArgs,
        timestamp: Timestamp,
    },
    ToolBlocked {
        session_id: String,
        tool_call_id: String,
        tool_name: String,
        reason: String,
        timestamp: Timestamp,
    },
    ToolExecuted {
        session_id: String,
        tool_call_id: String,
        tool_name: String,
        /// 무엇을 했는지 한 줄. 잘 안 됐으면 `실패 · Exit code 1 · 명령`처럼 [`TOOL_STATUSES`] 중 하나로 시작한다.
        output: String,
        is_error: bool,
        duration_ms: u64,
        /// 어떤 호출이었는지 (도구 이름 + 입력으로 만든 키, CLI hook에서 온 것만).
        /// 허락을 기다리던 바로 그 호출이 끝났는지 가려낼 때 쓴다 (`NeedsUserInput::waiting_tool`과 비교).
        call_key: Option<String>,
        /// 이 호출이 테스트 명령이었으면 그 결과 (CLI hook에서 본 것만).
        test: Option<TestRun>,
        timestamp: Timestamp,
    },
    /// 사람 확인이 필요한 도구 호출(명령·질문·CLI의 허락 요청)을 실행하지 않고 에이전트에게 돌려보냈다.
    /// 사람을 기다리지 않는 세션(오케스트레이션 작업자·검토 담당)에서만 온다. 사람은 나중에 "미룬 명령"으로 본다.
    ToolDeferred {
        session_id: String,
        tool_name: String,
        /// 돌려보낸 명령·질문 (길면 줄임)
        detail: String,
        /// 사람 확인이 필요했던 이유
        reason: String,
        timestamp: Timestamp,
    },
    NeedsUserInput {
        session_id: String,
        reason: String,
        attempt_count: u32,
        /// 사람의 허락을 기다리는 도구 호출의 키 (알 때만, `ToolExecuted::call_key`와 같은 방식으로 만든다).
        /// 그동안 다른 호출이 끝났다는 소식으로 "확인 필요"가 "작업 중"으로 덮이지 않게 쓴다.
        waiting_tool: Option<String>,
        timestamp: Timestamp,
    },
    TurnCompleted {
        session_id: String,
        final_message: String,
        turn_count: u32,
        timestamp: Timestamp,
    },
    TurnFailed {
        session_id: String,
        reason: String,
        timestamp: Timestamp,
    },
    /// CLI 대화 기록 파일을 FIT가 읽어서 안 것 (hook이 아님). 세션 상태와 세션 기록(타임라인)은 바꾸지 않는다.
    TranscriptRead {
        session_id: String,
        /// 읽은 대화 기록 파일. 토큰은 파일마다 따로 두어, 같은 파일을 다시 세면(이어 가기 등) 바꿔 넣는다.
        transcript: String,
        /// 그 파일에서 지금까지 센 토큰 (토큰을 남기지 않은 기록이면 None)
        usage: Option<TokenUsage>,
        /// 턴이 열린 동안 기록이 늘었다 — 도구 없이 생각만 해도 "마지막 활동"으로 본다.
        grew: bool,
        timestamp: Timestamp,
    },
}

/// CLI 대화 기록에서 센 토큰 (API 호출마다 남긴 값을 더함).
/// `input`은 캐시에서 읽지 않은 입력만이다 (claude·agy 기록 그대로, codex는 누적 입력에서 캐시 읽은 것을 뺌).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    /// 캐시에서 읽은 입력
    pub cache_read: u64,
    /// 캐시에 새로 쓴 입력 (claude·codex만)
    pub cache_creation: u64,
}

impl std::ops::AddAssign for TokenUsage {
    fn add_assign(&mut self, other: Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_creation = self.cache_creation.saturating_add(other.cache_creation);
    }
}

/// 도구 한 줄([`AgentEvent::ToolExecuted`]의 `output`) 사이를 나누는 표시.
pub const TOOL_SEP: &str = " · ";

/// 도구가 잘 안 됐을 때 `output` 맨 앞에 오는 상태 (`실패 · …`). 세션 기록은 이걸 도구 이름 바로 뒤에 붙인다
/// (`Bash 실패 · Exit code 1 · 명령`).
pub const TOOL_STATUSES: &[&str] = &["실패", "중단됨", "막힘", "테스트 실패", "테스트 결과 모름"];

/// 에이전트가 돌린 테스트 명령 하나의 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRun {
    pub command: String,
    /// 통과면 true, 실패면 false. 모르면 None (출력을 잘라 봐서 종료 코드도 실패·통과 표시도 없을 때).
    pub passed: Option<bool>,
}

impl AgentEvent {
    pub fn session_id(&self) -> &str {
        match self {
            Self::TurnStarted { session_id, .. }
            | Self::TurnRetried { session_id, .. }
            | Self::ToolRequested { session_id, .. }
            | Self::ToolBlocked { session_id, .. }
            | Self::ToolExecuted { session_id, .. }
            | Self::ToolDeferred { session_id, .. }
            | Self::NeedsUserInput { session_id, .. }
            | Self::TurnCompleted { session_id, .. }
            | Self::TurnFailed { session_id, .. }
            | Self::TranscriptRead { session_id, .. } => session_id,
        }
    }

    pub fn timestamp(&self) -> Timestamp {
        match self {
            Self::TurnStarted { timestamp, .. }
            | Self::TurnRetried { timestamp, .. }
            | Self::ToolRequested { timestamp, .. }
            | Self::ToolBlocked { timestamp, .. }
            | Self::ToolExecuted { timestamp, .. }
            | Self::ToolDeferred { timestamp, .. }
            | Self::NeedsUserInput { timestamp, .. }
            | Self::TurnCompleted { timestamp, .. }
            | Self::TurnFailed { timestamp, .. }
            | Self::TranscriptRead { timestamp, .. } => *timestamp,
        }
    }

    /// 로그·타임라인에 쓰는 이벤트 이름 (Java 버전과 같은 이름을 유지한다).
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::TurnStarted { .. } => "TurnStarted",
            Self::TurnRetried { .. } => "TurnRetried",
            Self::ToolRequested { .. } => "ToolRequested",
            Self::ToolBlocked { .. } => "ToolBlocked",
            Self::ToolExecuted { .. } => "ToolExecuted",
            Self::ToolDeferred { .. } => "ToolDeferred",
            Self::NeedsUserInput { .. } => "NeedsUserInput",
            Self::TurnCompleted { .. } => "TurnCompleted",
            Self::TurnFailed { .. } => "TurnFailed",
            Self::TranscriptRead { .. } => "TranscriptRead",
        }
    }
}

/// 이벤트 구독자. 클로저(`|event| ...`)도 그대로 구독자로 쓸 수 있다.
pub trait AgentEventListener: Send + Sync {
    fn on_event(&self, event: &AgentEvent);
}

impl<F> AgentEventListener for F
where
    F: Fn(&AgentEvent) + Send + Sync,
{
    fn on_event(&self, event: &AgentEvent) {
        self(event)
    }
}

/// 아무것도 하지 않는 구독자.
pub fn noop_listener() -> std::sync::Arc<dyn AgentEventListener> {
    std::sync::Arc::new(|_: &AgentEvent| {})
}

/// 도구 인자를 사람이 읽는 `{key=value, ...}` 형태로 바꾼다 (문자열은 따옴표 없이).
pub fn format_args(args: &ToolArgs) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|(k, v)| format!("{k}={}", value_text(v)))
        .collect();
    format!("{{{}}}", parts.join(", "))
}

/// JSON 값을 따옴표 없는 문자열로 바꾼다. null은 None.
pub fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
