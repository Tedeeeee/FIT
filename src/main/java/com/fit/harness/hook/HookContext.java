package com.fit.harness.hook;

import com.fit.harness.llm.ToolCall;
import com.fit.harness.tool.ToolResult;

public record HookContext(
        String sessionId,
        HookPoint point,
        ToolCall toolCall,
        ToolResult toolResult,
        String assistantText,
        int stopAttempt
) {
    public static HookContext sessionStart(String sessionId) {
        return new HookContext(sessionId, HookPoint.SESSION_START, null, null, null, 0);
    }

    public static HookContext preToolUse(String sessionId, ToolCall toolCall) {
        return new HookContext(sessionId, HookPoint.PRE_TOOL_USE, toolCall, null, null, 0);
    }

    public static HookContext postToolUse(String sessionId, ToolCall toolCall, ToolResult toolResult) {
        return new HookContext(sessionId, HookPoint.POST_TOOL_USE, toolCall, toolResult, null, 0);
    }

    public static HookContext stop(String sessionId, String assistantText, int stopAttempt) {
        return new HookContext(sessionId, HookPoint.STOP, null, null, assistantText, stopAttempt);
    }
}
