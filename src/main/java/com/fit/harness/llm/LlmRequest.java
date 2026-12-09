package com.fit.harness.llm;

import com.fit.harness.tool.ToolDefinition;
import java.util.List;

public record LlmRequest(
        String sessionId,
        List<ConversationMessage> messages,
        List<ToolDefinition> tools,
        int maxTokens
) {
    public LlmRequest {
        messages = messages == null ? List.of() : List.copyOf(messages);
        tools = tools == null ? List.of() : List.copyOf(tools);
    }
}
