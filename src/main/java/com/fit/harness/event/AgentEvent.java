package com.fit.harness.event;

import java.time.Instant;
import java.util.Map;

/**
 * 에이전트 루프 실행 중 발행되는 도메인 이벤트.
 * 위층 관제실(UI, 상태 머신, 로깅)은 이 이벤트 스트림만 구독해 상태를 갱신한다.
 */
public sealed interface AgentEvent {

    String sessionId();

    Instant timestamp();

    record TurnStarted(String sessionId, int turnIndex, Instant timestamp) implements AgentEvent {}

    record TurnRetried(
            String sessionId,
            int turnIndex,
            int nextMaxTokens,
            String reason,
            Instant timestamp
    ) implements AgentEvent {}

    record ToolRequested(
            String sessionId,
            String toolCallId,
            String toolName,
            Map<String, Object> arguments,
            Instant timestamp
    ) implements AgentEvent {}

    record ToolBlocked(
            String sessionId,
            String toolCallId,
            String toolName,
            String reason,
            Instant timestamp
    ) implements AgentEvent {}

    record ToolExecuted(
            String sessionId,
            String toolCallId,
            String toolName,
            String output,
            boolean isError,
            long durationMs,
            Instant timestamp
    ) implements AgentEvent {}

    record NeedsUserInput(
            String sessionId,
            String reason,
            int attemptCount,
            Instant timestamp
    ) implements AgentEvent {}

    record TurnCompleted(
            String sessionId,
            String finalMessage,
            int turnCount,
            Instant timestamp
    ) implements AgentEvent {}

    record TurnFailed(
            String sessionId,
            String reason,
            Instant timestamp
    ) implements AgentEvent {}
}
