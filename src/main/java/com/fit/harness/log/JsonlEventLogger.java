package com.fit.harness.log;

import com.fit.harness.event.AgentEvent;
import com.fit.harness.event.AgentEventListener;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardOpenOption;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.Objects;
import lombok.RequiredArgsConstructor;
import tools.jackson.databind.ObjectMapper;

/**
 * 모든 AgentEvent를 세션별 JSONL 파일(1줄 1JSON)로 전수 기록하는 리스너.
 * 보안 감사, 실패 원인 분석(RCA), 향후 모니터링·평가의 원재료로 사용한다.
 */
@RequiredArgsConstructor
public class JsonlEventLogger implements AgentEventListener {

    private final Path logDirectory;
    private final ObjectMapper objectMapper;

    public static JsonlEventLogger of(Path logDirectory) {
        return new JsonlEventLogger(Objects.requireNonNull(logDirectory), new ObjectMapper());
    }

    @Override
    public synchronized void onEvent(AgentEvent event) {
        if (event == null) {
            return;
        }
        try {
            Files.createDirectories(logDirectory);
            Path logFile = logFileFor(event.sessionId());
            String jsonLine = serializeEvent(event) + "\n";
            Files.writeString(
                    logFile,
                    jsonLine,
                    StandardCharsets.UTF_8,
                    StandardOpenOption.CREATE,
                    StandardOpenOption.APPEND
            );
        } catch (IOException e) {
            throw new IllegalStateException("JSONL 이벤트 기록 실패: " + e.getMessage(), e);
        }
    }

    public Path logFileFor(String sessionId) {
        String safeName = (sessionId == null || sessionId.isBlank() ? "unknown" : sessionId)
                .replaceAll("[^a-zA-Z0-9._-]", "_");
        return logDirectory.resolve(safeName + ".jsonl");
    }

    private String serializeEvent(AgentEvent event) {
        Map<String, Object> payload = new LinkedHashMap<>();
        payload.put("eventType", event.getClass().getSimpleName());
        payload.put("sessionId", event.sessionId());
        payload.put("timestamp", event.timestamp().toString());
        appendDetailFields(payload, event);
        return objectMapper.writeValueAsString(payload);
    }

    private void appendDetailFields(Map<String, Object> payload, AgentEvent event) {
        switch (event) {
            case AgentEvent.TurnStarted e -> payload.put("turnIndex", e.turnIndex());
            case AgentEvent.TurnRetried e -> {
                payload.put("turnIndex", e.turnIndex());
                payload.put("nextMaxTokens", e.nextMaxTokens());
                payload.put("reason", e.reason());
            }
            case AgentEvent.ToolRequested e -> {
                payload.put("toolCallId", e.toolCallId());
                payload.put("toolName", e.toolName());
                payload.put("arguments", e.arguments());
            }
            case AgentEvent.ToolBlocked e -> {
                payload.put("toolCallId", e.toolCallId());
                payload.put("toolName", e.toolName());
                payload.put("reason", e.reason());
            }
            case AgentEvent.ToolExecuted e -> {
                payload.put("toolCallId", e.toolCallId());
                payload.put("toolName", e.toolName());
                payload.put("isError", e.isError());
                payload.put("durationMs", e.durationMs());
                payload.put("output", e.output());
            }
            case AgentEvent.NeedsUserInput e -> {
                payload.put("reason", e.reason());
                payload.put("attemptCount", e.attemptCount());
            }
            case AgentEvent.TurnCompleted e -> {
                payload.put("turnCount", e.turnCount());
                payload.put("finalMessage", e.finalMessage());
            }
            case AgentEvent.TurnFailed e -> payload.put("reason", e.reason());
        }
    }
}
