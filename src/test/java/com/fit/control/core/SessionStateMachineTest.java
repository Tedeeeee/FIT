package com.fit.control.core;

import static org.assertj.core.api.Assertions.assertThat;

import com.fit.control.model.AutonomyLevel;
import com.fit.control.model.NotificationLevel;
import com.fit.control.model.SessionSnapshot;
import com.fit.control.model.SessionStatus;
import com.fit.harness.event.AgentEvent;
import java.time.Instant;
import java.util.List;
import java.util.Map;
import java.util.stream.Stream;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;

/**
 * 결정론적 세션 상태 머신(SessionStateMachine)의 단위 테스트.
 * 이벤트별 상태 전이, 취소 고정(sticky), 읽음/취소 처리, 사이드바 우선순위 정렬, 알림 수준별 판정을 검증한다.
 */
@DisplayName("세션 상태 머신(SessionStateMachine) 단위 테스트")
class SessionStateMachineTest {

    private final SessionStateMachine stateMachine = new SessionStateMachine();

    @Test
    @DisplayName("하네스 이벤트 종류에 따라 결정론적으로 세션 상태가 전이된다")
    void transitionsDeterministicallyOnEveryAgentEvent() {
        Instant now = Instant.now();

        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.TurnStarted("s1", 1, now)))
                .isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.TurnRetried("s1", 1, 2048, "max_tokens", now)))
                .isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.ToolRequested("s1", "tc1", "read_file", Map.of("path", "a.txt"), now)))
                .isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.ToolBlocked("s1", "tc1", "read_file", "차단", now)))
                .isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.ToolExecuted("s1", "tc1", "read_file", "ok", false, 5L, now)))
                .isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.NeedsUserInput("s1", "승인 필요", 3, now)))
                .isEqualTo(SessionStatus.NEEDS_REVIEW);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.TurnCompleted("s1", "완료", 2, now)))
                .isEqualTo(SessionStatus.UNREAD);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.WORKING, new AgentEvent.TurnFailed("s1", "오류", now)))
                .isEqualTo(SessionStatus.FAILED);
    }

    @Test
    @DisplayName("이미 취소(CANCELLED)된 세션은 뒤늦은 완료·실패 이벤트가 와도 취소 상태를 유지한다")
    void cancelledStatusIsStickyAgainstLateEvents() {
        Instant now = Instant.now();

        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.CANCELLED, new AgentEvent.TurnCompleted("s1", "완료", 1, now)))
                .isEqualTo(SessionStatus.CANCELLED);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.CANCELLED, new AgentEvent.NeedsUserInput("s1", "승인", 1, now)))
                .isEqualTo(SessionStatus.CANCELLED);
        assertThat(stateMachine.transitionOnEvent(
                SessionStatus.CANCELLED, new AgentEvent.TurnFailed("s1", "실패", now)))
                .isEqualTo(SessionStatus.CANCELLED);
    }

    @Test
    @DisplayName("읽음 처리(markRead)는 UNREAD 상태만 DONE으로 전이하고 나머지는 그대로 유지한다")
    void markReadOnlyTransitionsUnreadToDone() {
        assertThat(stateMachine.markRead(SessionStatus.UNREAD)).isEqualTo(SessionStatus.DONE);
        assertThat(stateMachine.markRead(SessionStatus.WORKING)).isEqualTo(SessionStatus.WORKING);
        assertThat(stateMachine.markRead(SessionStatus.NEEDS_REVIEW)).isEqualTo(SessionStatus.NEEDS_REVIEW);
        assertThat(stateMachine.markRead(SessionStatus.FAILED)).isEqualTo(SessionStatus.FAILED);
        assertThat(stateMachine.markRead(SessionStatus.DONE)).isEqualTo(SessionStatus.DONE);
        assertThat(stateMachine.markRead(SessionStatus.CANCELLED)).isEqualTo(SessionStatus.CANCELLED);
    }

    @Test
    @DisplayName("취소 처리(markCancelled)는 진행 중·확인 필요 세션만 CANCELLED로 바꾸고 종료 상태는 보존한다")
    void markCancelledOnlyCancelsNonTerminalSessions() {
        assertThat(stateMachine.markCancelled(SessionStatus.WORKING)).isEqualTo(SessionStatus.CANCELLED);
        assertThat(stateMachine.markCancelled(SessionStatus.NEEDS_REVIEW)).isEqualTo(SessionStatus.CANCELLED);

        assertThat(stateMachine.markCancelled(SessionStatus.UNREAD)).isEqualTo(SessionStatus.UNREAD);
        assertThat(stateMachine.markCancelled(SessionStatus.DONE)).isEqualTo(SessionStatus.DONE);
        assertThat(stateMachine.markCancelled(SessionStatus.FAILED)).isEqualTo(SessionStatus.FAILED);
        assertThat(stateMachine.markCancelled(SessionStatus.CANCELLED)).isEqualTo(SessionStatus.CANCELLED);
    }

    @Test
    @DisplayName("사이드바 정렬은 NEEDS_REVIEW(확인 필요)를 최상단에 두고 같은 상태 안에서는 최근 갱신순으로 정렬한다")
    void sidebarOrderPrioritizesNeedsReviewThenUpdatedAtDescending() {
        Instant t1 = Instant.parse("2026-01-01T00:00:01Z");
        Instant t2 = Instant.parse("2026-01-01T00:00:02Z");
        Instant t3 = Instant.parse("2026-01-01T00:00:03Z");

        SessionSnapshot done = snapshot("done", SessionStatus.DONE, t3);
        SessionSnapshot unread = snapshot("unread", SessionStatus.UNREAD, t3);
        SessionSnapshot failed = snapshot("failed", SessionStatus.FAILED, t1);
        SessionSnapshot working = snapshot("working", SessionStatus.WORKING, t2);
        SessionSnapshot needsOlder = snapshot("needs-old", SessionStatus.NEEDS_REVIEW, t1);
        SessionSnapshot needsNewer = snapshot("needs-new", SessionStatus.NEEDS_REVIEW, t2);
        SessionSnapshot cancelled = snapshot("cancelled", SessionStatus.CANCELLED, t3);

        List<String> orderedIds = Stream.of(done, cancelled, unread, working, needsOlder, failed, needsNewer)
                .sorted(SessionStateMachine.SIDEBAR_ORDER)
                .map(SessionSnapshot::id)
                .toList();

        assertThat(orderedIds).containsExactly(
                "needs-new", "needs-old", "working", "failed", "unread", "done", "cancelled"
        );
    }

    @Test
    @DisplayName("알림 수준(ALL / ERRORS_AND_APPROVALS / NEEDS_REVIEW_ONLY)별로 정확하게 알림 대상을 판정한다")
    void shouldNotifyRespectsNotificationLevel() {
        // ALL: NEEDS_REVIEW, FAILED, UNREAD 모두 알림
        assertThat(stateMachine.shouldNotify(SessionStatus.NEEDS_REVIEW, NotificationLevel.ALL)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.FAILED, NotificationLevel.ALL)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.UNREAD, NotificationLevel.ALL)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.WORKING, NotificationLevel.ALL)).isFalse();
        assertThat(stateMachine.shouldNotify(SessionStatus.DONE, NotificationLevel.ALL)).isFalse();

        // ERRORS_AND_APPROVALS (및 null 기본값): NEEDS_REVIEW, FAILED만 알림
        assertThat(stateMachine.shouldNotify(SessionStatus.NEEDS_REVIEW, NotificationLevel.ERRORS_AND_APPROVALS)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.FAILED, NotificationLevel.ERRORS_AND_APPROVALS)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.UNREAD, NotificationLevel.ERRORS_AND_APPROVALS)).isFalse();
        assertThat(stateMachine.shouldNotify(SessionStatus.NEEDS_REVIEW, null)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.UNREAD, null)).isFalse();

        // NEEDS_REVIEW_ONLY: NEEDS_REVIEW만 알림
        assertThat(stateMachine.shouldNotify(SessionStatus.NEEDS_REVIEW, NotificationLevel.NEEDS_REVIEW_ONLY)).isTrue();
        assertThat(stateMachine.shouldNotify(SessionStatus.FAILED, NotificationLevel.NEEDS_REVIEW_ONLY)).isFalse();
        assertThat(stateMachine.shouldNotify(SessionStatus.UNREAD, NotificationLevel.NEEDS_REVIEW_ONLY)).isFalse();
    }

    private SessionSnapshot snapshot(String id, SessionStatus status, Instant updatedAt) {
        return new SessionSnapshot(
                id, id, "fit-demo", null, "prompt", status,
                AutonomyLevel.ASSISTED, NotificationLevel.ERRORS_AND_APPROVALS,
                null, null, false, updatedAt, updatedAt, List.of()
        );
    }
}
