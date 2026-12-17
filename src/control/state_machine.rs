//! 세션 상태 전이·정렬·알림 판정 규칙. LLM이 아니라 순수 규칙 코드로 정한다.

use std::cmp::Ordering;

use super::model::{NotificationLevel, SessionSnapshot, SessionStatus};
use crate::harness::event::AgentEvent;

/// 하네스 이벤트에 따른 다음 상태. 이미 취소된 세션은 늦게 도착한 이벤트로 바뀌지 않는다.
pub fn transition_on_event(current: SessionStatus, event: &AgentEvent) -> SessionStatus {
    if current == SessionStatus::Cancelled {
        return SessionStatus::Cancelled;
    }
    match event {
        AgentEvent::TurnStarted { .. }
        | AgentEvent::TurnRetried { .. }
        | AgentEvent::ToolRequested { .. }
        | AgentEvent::ToolBlocked { .. }
        | AgentEvent::ToolExecuted { .. }
        | AgentEvent::ToolDeferred { .. } => SessionStatus::Working,
        AgentEvent::NeedsUserInput { .. } => SessionStatus::NeedsReview,
        AgentEvent::TurnCompleted { .. } => SessionStatus::Unread,
        AgentEvent::TurnFailed { .. } => SessionStatus::Failed,
        // 대화 기록을 읽은 소식(토큰·활동)은 상태를 바꾸지 않는다.
        AgentEvent::TranscriptRead { .. } => current,
    }
}

/// 허락을 기다리는 도구 호출(`waiting_tool`, [`crate::control::hooks::tool_call_key`])을 아는 경우의 다음 상태.
/// 확인 필요인 동안 **다른** 호출이 끝났다는 소식(같이 돌던 도구, 이름만 같은 다른 명령)은 확인 필요를 덮지 않는다.
/// 기다리던 그 호출이 끝났으면(사람이 허락함, 성공이든 실패든) 평소대로 작업 중. 기다리는 호출을 모르면 평소 규칙.
pub fn transition_while_waiting(
    current: SessionStatus,
    waiting_tool: Option<&str>,
    event: &AgentEvent,
) -> SessionStatus {
    if current == SessionStatus::NeedsReview
        && let (Some(waiting), AgentEvent::ToolExecuted { call_key, .. }) = (waiting_tool, event)
        && call_key.as_deref() != Some(waiting)
    {
        return current;
    }
    transition_on_event(current, event)
}

/// 읽음 처리: 안 읽음(UNREAD)만 완료(DONE)로 바뀐다.
pub fn mark_read(current: SessionStatus) -> SessionStatus {
    if current == SessionStatus::Unread {
        SessionStatus::Done
    } else {
        current
    }
}

/// 취소: 아직 끝나지 않은 세션(작업 중·확인 필요)만 취소된다.
pub fn mark_cancelled(current: SessionStatus) -> SessionStatus {
    if current.is_terminal() {
        current
    } else {
        SessionStatus::Cancelled
    }
}

/// 알림 여부. 수준을 지정하지 않으면 "실패·확인 필요만"을 쓴다.
pub fn should_notify(status: SessionStatus, level: Option<NotificationLevel>) -> bool {
    match level.unwrap_or(NotificationLevel::ErrorsAndApprovals) {
        NotificationLevel::All => {
            matches!(
                status,
                SessionStatus::NeedsReview | SessionStatus::Failed | SessionStatus::Unread
            )
        }
        NotificationLevel::ErrorsAndApprovals => {
            matches!(status, SessionStatus::NeedsReview | SessionStatus::Failed)
        }
        NotificationLevel::NeedsReviewOnly => status == SessionStatus::NeedsReview,
    }
}

/// 사이드바 정렬: 상태 우선순위(확인 필요 먼저) → 같은 상태면 최근 갱신순.
pub fn sidebar_order(a: &SessionSnapshot, b: &SessionSnapshot) -> Ordering {
    a.status
        .priority()
        .cmp(&b.status.priority())
        .then_with(|| b.updated_at.cmp(&a.updated_at))
}
