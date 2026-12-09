package com.fit.harness.tool;

public record ToolResult(String output, boolean isError) {

    public ToolResult {
        output = output == null ? "" : output;
    }

    public static ToolResult ok(String output) {
        return new ToolResult(output, false);
    }

    public static ToolResult error(String message) {
        return new ToolResult(message == null || message.isBlank() ? "Unknown tool error" : message, true);
    }
}
