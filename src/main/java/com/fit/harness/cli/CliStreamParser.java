package com.fit.harness.cli;

import com.fit.harness.llm.StopReason;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Set;
import lombok.RequiredArgsConstructor;
import tools.jackson.databind.JsonNode;
import tools.jackson.databind.ObjectMapper;

/**
 * Claude Code·Antigravity(agy)의 --output-format stream-json, Codex의 exec --json(JSONL) 출력을 파싱한다.
 */
@RequiredArgsConstructor
public class CliStreamParser {

    private final ObjectMapper objectMapper;

    public static CliStreamParser create() {
        return new CliStreamParser(new ObjectMapper());
    }

    public CliExecutionResult parse(CliVendor vendor, List<String> lines, int exitCode) {
        return switch (vendor) {
            case CLAUDE -> parseClaude(lines, exitCode);
            case AGY -> parseAgy(lines, exitCode);
            case CODEX -> parseCodex(lines, exitCode);
        };
    }

    private CliExecutionResult parseClaude(List<String> lines, int exitCode) {
        String sessionId = null;
        JsonNode resultNode = null;

        for (String line : lines) {
            JsonNode node = parseJsonOrNull(line);
            if (node == null) {
                continue;
            }
            String type = node.path("type").asString("");
            if ("system".equals(type) && sessionId == null) {
                sessionId = textOrNull(node.get("session_id"));
            } else if ("result".equals(type)) {
                resultNode = node;
            }
        }

        if (resultNode == null) {
            return missingResult(CliVendor.CLAUDE, sessionId, "", exitCode);
        }
        return toClaudeResult(resultNode, sessionId, exitCode);
    }

    private CliExecutionResult toClaudeResult(JsonNode node, String fallbackSessionId, int exitCode) {
        String sessionId = firstNonNull(textOrNull(node.get("session_id")), fallbackSessionId);
        String resultText = node.path("result").asString("");
        StopReason stopReason = mapStopReason(node.path("stop_reason").asString("end_turn"));
        boolean isError = node.path("is_error").asBoolean(false) || exitCode != 0;
        double costUsd = node.path("total_cost_usd").asDouble(0.0);

        JsonNode usage = node.path("usage");
        long inputTokens = usage.path("input_tokens").asLong(0L)
                + usage.path("cache_read_input_tokens").asLong(0L)
                + usage.path("cache_creation_input_tokens").asLong(0L);
        long outputTokens = usage.path("output_tokens").asLong(0L);
        String errorMessage = isError
                ? (resultText.isBlank() ? "Claude CLI 실행 오류 (exitCode=" + exitCode + ")" : resultText)
                : null;

        return new CliExecutionResult(
                CliVendor.CLAUDE, sessionId, !isError, resultText, stopReason,
                inputTokens, outputTokens, costUsd, exitCode, errorMessage
        );
    }

    private CliExecutionResult parseAgy(List<String> lines, int exitCode) {
        String conversationId = null;
        StringBuilder deltaFallback = new StringBuilder();
        Set<String> executedTools = new LinkedHashSet<>();
        JsonNode resultNode = null;

        for (String line : lines) {
            JsonNode node = parseJsonOrNull(line);
            if (node == null) {
                continue;
            }
            String event = node.path("event").asString("");
            if ("init".equals(event)) {
                conversationId = firstNonNull(textOrNull(node.get("conversation_id")), conversationId);
            } else if ("step_update".equals(event)) {
                collectAgyStep(node.path("step_update"), deltaFallback, executedTools);
            } else if ("result".equals(event)) {
                resultNode = node.path("result");
            }
        }

        if (resultNode == null) {
            return missingResult(CliVendor.AGY, conversationId, deltaFallback.toString(), exitCode);
        }
        CliExecutionResult result = toAgyResult(resultNode, conversationId, deltaFallback.toString(), exitCode);
        return executedTools.isEmpty() ? result : rejectNativeToolUse(result, executedTools);
    }

    private void collectAgyStep(JsonNode step, StringBuilder deltaFallback, Set<String> executedTools) {
        String stepType = step.path("step_type").asString("");
        if ("agent_response".equals(stepType)) {
            deltaFallback.append(step.path("text_delta").asString(""));
        } else if ("tool".equals(stepType) && "DONE".equals(step.path("state").asString(""))) {
            executedTools.add(step.path("tool_name").asString("unknown"));
        }
    }

    /**
     * 잠금 설정이 우회되거나 CLI 업데이트로 무시돼 내장 도구가 실제로 실행된 경우(agy·codex),
     * 응답을 그대로 신뢰하지 않고 실패로 바꿔 FIT 보안 훅 우회를 드러낸다 (fail-closed).
     */
    private CliExecutionResult rejectNativeToolUse(CliExecutionResult result, Set<String> executedTools) {
        String message = result.vendor() + " 내장 도구가 FIT 보안 훅을 거치지 않고 실행되었습니다: "
                + String.join(", ", executedTools);
        return new CliExecutionResult(
                result.vendor(), result.remoteSessionId(), false, result.responseText(), result.stopReason(),
                result.inputTokens(), result.outputTokens(), result.costUsd(), result.exitCode(), message
        );
    }

    private CliExecutionResult toAgyResult(
            JsonNode result, String fallbackConversationId, String deltaFallback, int exitCode
    ) {
        String conversationId = firstNonNull(textOrNull(result.get("conversation_id")), fallbackConversationId);
        String status = result.path("status").asString("");
        boolean success = "SUCCESS".equalsIgnoreCase(status) && exitCode == 0;
        String responseText = result.path("response").asString("");
        String finalText = !responseText.isEmpty() ? responseText : deltaFallback;

        JsonNode usage = result.path("usage");
        long inputTokens = usage.path("input_tokens").asLong(0L);
        long outputTokens = usage.path("output_tokens").asLong(0L);
        String errorMessage = success
                ? null
                : firstNonNull(textOrNull(result.get("error")),
                        "Agy CLI 실행 실패 (status=" + status + ", exitCode=" + exitCode + ")");

        return new CliExecutionResult(
                CliVendor.AGY, conversationId, success, finalText, StopReason.END_TURN,
                inputTokens, outputTokens, 0.0, exitCode, errorMessage
        );
    }

    private CliExecutionResult parseCodex(List<String> lines, int exitCode) {
        CodexState state = new CodexState();
        for (String line : lines) {
            JsonNode node = parseJsonOrNull(line);
            if (node != null) {
                state.accept(node);
            }
        }

        if (!state.turnCompleted && !state.turnFailed) {
            return missingResult(CliVendor.CODEX, state.threadId, state.lastAgentMessage, exitCode);
        }
        CliExecutionResult result = toCodexResult(state, exitCode);
        return state.executedTools.isEmpty() ? result : rejectNativeToolUse(result, state.executedTools);
    }

    private CliExecutionResult toCodexResult(CodexState state, int exitCode) {
        boolean success = state.turnCompleted && !state.turnFailed && exitCode == 0;
        String errorMessage = success
                ? null
                : firstNonNull(state.errorMessage, "Codex CLI 실행 실패 (exitCode=" + exitCode + ")");
        return new CliExecutionResult(
                CliVendor.CODEX, state.threadId, success, state.lastAgentMessage, StopReason.END_TURN,
                state.inputTokens, state.outputTokens, 0.0, exitCode, errorMessage
        );
    }

    /**
     * codex exec --json 이벤트 누적 상태.
     * - 응답은 마지막 agent_message만 쓴다 (앞선 메시지는 "확인하겠습니다" 같은 진행 안내).
     * - item 타입 error는 경고(모델 메타데이터 누락 등)라 실패로 보지 않고, turn.failed만 실패로 본다.
     * - 도구 실행 항목(command_execution 등)이 완료되면 내장 도구가 실행된 것으로 기록한다.
     */
    private static final class CodexState {
        private static final Set<String> TOOL_ITEM_TYPES = Set.of(
                "command_execution", "file_change", "mcp_tool_call", "web_search"
        );

        String threadId;
        String lastAgentMessage = "";
        String errorMessage;
        boolean turnCompleted;
        boolean turnFailed;
        long inputTokens;
        long outputTokens;
        final Set<String> executedTools = new LinkedHashSet<>();

        void accept(JsonNode node) {
            switch (node.path("type").asString("")) {
                case "thread.started" -> threadId = textOrNull(node.get("thread_id"));
                case "item.completed" -> acceptItem(node.path("item"));
                case "turn.completed" -> acceptUsage(node.path("usage"));
                case "turn.failed" -> {
                    turnFailed = true;
                    errorMessage = firstNonNull(textOrNull(node.path("error").get("message")), errorMessage);
                }
                case "error" -> errorMessage = firstNonNull(textOrNull(node.get("message")), errorMessage);
                default -> {}
            }
        }

        private void acceptItem(JsonNode item) {
            String type = item.path("type").asString("");
            if ("agent_message".equals(type)) {
                lastAgentMessage = item.path("text").asString("");
            } else if (TOOL_ITEM_TYPES.contains(type)) {
                executedTools.add(type);
            }
        }

        private void acceptUsage(JsonNode usage) {
            turnCompleted = true;
            inputTokens = usage.path("input_tokens").asLong(0L);
            outputTokens = usage.path("output_tokens").asLong(0L);
        }
    }

    private CliExecutionResult missingResult(CliVendor vendor, String id, String fallbackText, int exitCode) {
        return new CliExecutionResult(
                vendor, id, false, fallbackText, StopReason.END_TURN,
                0L, 0L, 0.0, exitCode,
                vendor + " stream-json에서 result 이벤트를 찾지 못했습니다 (exitCode=" + exitCode + ")"
        );
    }

    private JsonNode parseJsonOrNull(String line) {
        if (line == null) {
            return null;
        }
        String trimmed = line.trim();
        if (!trimmed.startsWith("{")) {
            return null;
        }
        try {
            return objectMapper.readTree(trimmed);
        } catch (Exception e) {
            return null;
        }
    }

    private StopReason mapStopReason(String raw) {
        return switch (raw == null ? "" : raw.toLowerCase()) {
            case "tool_use" -> StopReason.TOOL_USE;
            case "max_tokens" -> StopReason.MAX_TOKENS;
            case "refusal" -> StopReason.REFUSAL;
            default -> StopReason.END_TURN;
        };
    }

    private static String textOrNull(JsonNode node) {
        return node == null || node.isNull() ? null : node.asString();
    }

    private static String firstNonNull(String primary, String fallback) {
        return primary != null && !primary.isBlank() ? primary : fallback;
    }
}
