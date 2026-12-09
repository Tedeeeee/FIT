package com.fit.control.model;

import java.time.Instant;

/**
 * 관제실 타임라인에 표시할 단일 이벤트 로그 항목.
 */
public record SessionLogEntry(
        String eventType,
        String summary,
        boolean isError,
        Instant timestamp
) {}
