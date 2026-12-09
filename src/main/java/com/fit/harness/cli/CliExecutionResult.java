package com.fit.harness.cli;

import com.fit.harness.llm.StopReason;

/**
 * 로컬 구독 CLI(claude / agy)의 stream-json 실행 결과를 정규화한 값 객체.
 */
public record CliExecutionResult(
        CliVendor vendor,
        String remoteSessionId,
        boolean success,
        String responseText,
        StopReason stopReason,
        long inputTokens,
        long outputTokens,
        double costUsd,
        int exitCode,
        String errorMessage
) {}
