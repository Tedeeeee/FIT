package com.fit.control.core;

import com.fit.control.model.NotificationLevel;
import com.fit.control.model.SessionSnapshot;
import com.fit.control.model.SessionStatus;
import com.fit.harness.event.AgentEvent;
import java.util.Comparator;
import org.springframework.stereotype.Component;

/**
 * 결정론적 세션 상태 전이·정렬·알림 판정 엔진.
 * LLM이 아니라 순수 규칙 코드로 상태 전이와 확인 필요(NEEDS_REVIEW) 우선순위를 보장한다.
 */
@Component
public class SessionStateMachine {

    public static final Comparator<SessionSnapshot> SIDEBAR_ORDER = Comparator
            .comparingInt((SessionSnapshot s) -> s.status().priority())
            .thenComparing(SessionSnapshot::updatedAt, Comparator.reverseOrder());

    public SessionStatus transitionOnEvent(SessionStatus current, AgentEvent event) {
        if (current == SessionStatus.CANCELLED) {
            return SessionStatus.CANCELLED;
        }
        return switch (event) {
            case AgentEvent.TurnStarted ignored -> SessionStatus.WORKING;
            case AgentEvent.TurnRetried ignored -> SessionStatus.WORKING;
            case AgentEvent.ToolRequested ignored -> SessionStatus.WORKING;
            case AgentEvent.ToolBlocked ignored -> SessionStatus.WORKING;
            case AgentEvent.ToolExecuted ignored -> SessionStatus.WORKING;
            case AgentEvent.NeedsUserInput ignored -> SessionStatus.NEEDS_REVIEW;
            case AgentEvent.TurnCompleted ignored -> SessionStatus.UNREAD;
            case AgentEvent.TurnFailed ignored -> SessionStatus.FAILED;
        };
    }

    public SessionStatus markRead(SessionStatus current) {
        return current == SessionStatus.UNREAD ? SessionStatus.DONE : current;
    }

    public SessionStatus markCancelled(SessionStatus current) {
        return current.isTerminal() ? current : SessionStatus.CANCELLED;
    }

    public boolean shouldNotify(SessionStatus status, NotificationLevel level) {
        NotificationLevel safeLevel = level == null ? NotificationLevel.ERRORS_AND_APPROVALS : level;
        return switch (safeLevel) {
            case ALL -> status == SessionStatus.NEEDS_REVIEW
                    || status == SessionStatus.FAILED
                    || status == SessionStatus.UNREAD;
            case ERRORS_AND_APPROVALS -> status == SessionStatus.NEEDS_REVIEW
                    || status == SessionStatus.FAILED;
            case NEEDS_REVIEW_ONLY -> status == SessionStatus.NEEDS_REVIEW;
        };
    }
}
