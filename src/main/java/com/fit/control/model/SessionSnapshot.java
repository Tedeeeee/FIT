package com.fit.control.model;

import java.time.Instant;
import java.util.List;

/**
 * UI와 API로 전달되는 불변 세션 상태 스냅샷.
 * 코어(SessionManager)가 모든 상태를 소유하며 외부에는 항상 불변 스냅샷만 공개한다.
 * model이 null이면 실행 도구(CLI)의 자체 기본 모델로 실행된 세션이다.
 */
public record SessionSnapshot(
        String id,
        String title,
        String adapterId,
        String model,
        String prompt,
        SessionStatus status,
        AutonomyLevel autonomyLevel,
        NotificationLevel notificationLevel,
        String attentionReason,
        String finalMessage,
        boolean shouldNotify,
        Instant createdAt,
        Instant updatedAt,
        List<SessionLogEntry> logs
) {
    public SessionSnapshot {
        logs = logs == null ? List.of() : List.copyOf(logs);
    }
}
