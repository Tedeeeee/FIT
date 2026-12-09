package com.fit.harness.tool;

import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Objects;

/**
 * 도구 등록소 및 복원력 실행 파이프라인.
 * 존재 확인 → 필수 파라미터 스키마 검증 → 실행 및 예외 포착 순서로 안전하게 실행한다.
 */
public class ToolRegistry {

    private final Map<String, Tool> tools = new LinkedHashMap<>();

    public synchronized ToolRegistry register(Tool tool) {
        Objects.requireNonNull(tool, "tool must not be null");
        String name = tool.definition().name();
        if (name == null || name.isBlank()) {
            throw new IllegalArgumentException("Tool name must not be blank");
        }
        if (tools.containsKey(name)) {
            throw new IllegalArgumentException("이미 등록된 도구 이름입니다: " + name);
        }
        tools.put(name, tool);
        return this;
    }

    public synchronized List<ToolDefinition> definitions() {
        return tools.values().stream()
                .map(Tool::definition)
                .toList();
    }

    public ToolResult execute(String toolName, Map<String, Object> arguments) {
        Tool tool;
        List<String> availableNames;
        synchronized (this) {
            tool = tools.get(toolName);
            availableNames = List.copyOf(tools.keySet());
        }

        if (tool == null) {
            return ToolResult.error(
                    "등록되지 않은 도구입니다: '" + toolName + "'. 사용 가능한 도구: " + String.join(", ", availableNames)
            );
        }

        return invokeSafely(toolName, tool, arguments == null ? Map.of() : arguments);
    }

    private ToolResult invokeSafely(String toolName, Tool tool, Map<String, Object> arguments) {
        try {
            List<String> missing = findMissingParameters(tool.definition(), arguments);
            if (!missing.isEmpty()) {
                return ToolResult.error(
                        "도구 '" + toolName + "'의 필수 파라미터가 누락되었습니다: " + String.join(", ", missing)
                                + ". 필수 파라미터를 채워 다시 호출하세요."
                );
            }
            ToolResult result = tool.execute(arguments);
            return result == null ? ToolResult.ok("") : result;
        } catch (Exception e) {
            String detail = e.getMessage() == null || e.getMessage().isBlank()
                    ? e.getClass().getSimpleName()
                    : e.getClass().getSimpleName() + ": " + e.getMessage();
            return ToolResult.error("도구 '" + toolName + "' 실행 중 오류가 발생했습니다: " + detail);
        }
    }

    private List<String> findMissingParameters(ToolDefinition definition, Map<String, Object> arguments) {
        List<String> missing = new ArrayList<>();
        for (String required : definition.requiredParameters()) {
            Object value = arguments.get(required);
            if (value == null || (value instanceof String s && s.isBlank())) {
                missing.add(required);
            }
        }
        return missing;
    }
}
