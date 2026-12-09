package com.fit.harness.llm;

import java.util.List;

/**
 * append-only 대화 이력을 구성하는 불변 메시지.
 */
public record ConversationMessage(
        MessageRole role,
        String content,
        List<ToolCall> toolCalls,
        String toolCallId,
        boolean isError
) {
    public ConversationMessage {
        toolCalls = toolCalls == null ? List.of() : List.copyOf(toolCalls);
    }

    public static ConversationMessage system(String content) {
        return new ConversationMessage(MessageRole.SYSTEM, content, List.of(), null, false);
    }

    public static ConversationMessage user(String content) {
        return new ConversationMessage(MessageRole.USER, content, List.of(), null, false);
    }

    public static ConversationMessage assistant(String content, List<ToolCall> toolCalls) {
        return new ConversationMessage(MessageRole.ASSISTANT, content, toolCalls, null, false);
    }

    public static ConversationMessage toolResult(String toolCallId, String content, boolean isError) {
        return new ConversationMessage(MessageRole.TOOL_RESULT, content, List.of(), toolCallId, isError);
    }
}
