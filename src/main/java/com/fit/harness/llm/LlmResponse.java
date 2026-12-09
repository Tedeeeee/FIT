package com.fit.harness.llm;

import java.util.List;

public record LlmResponse(
        StopReason stopReason,
        String text,
        List<ToolCall> toolCalls
) {
    public LlmResponse {
        toolCalls = toolCalls == null ? List.of() : List.copyOf(toolCalls);
    }

    public static LlmResponse toolUse(String text, List<ToolCall> toolCalls) {
        return new LlmResponse(StopReason.TOOL_USE, text, toolCalls);
    }

    public static LlmResponse endTurn(String text) {
        return new LlmResponse(StopReason.END_TURN, text, List.of());
    }

    public static LlmResponse maxTokens(String partialText, List<ToolCall> truncatedToolCalls) {
        return new LlmResponse(StopReason.MAX_TOKENS, partialText, truncatedToolCalls);
    }

    public static LlmResponse refusal(String reason) {
        return new LlmResponse(StopReason.REFUSAL, reason, List.of());
    }
}
