package com.fit.harness.tool;

import java.util.List;

/**
 * 모델에게 전달하는 도구 메타데이터(ACI 계약).
 */
public record ToolDefinition(
        String name,
        String description,
        List<String> requiredParameters
) {
    public ToolDefinition {
        requiredParameters = requiredParameters == null ? List.of() : List.copyOf(requiredParameters);
    }
}
