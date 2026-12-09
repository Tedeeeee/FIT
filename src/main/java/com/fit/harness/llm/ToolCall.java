package com.fit.harness.llm;

import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;

/**
 * 모델이 하네스에게 보내는 도구 실행 요청서 (tool_use).
 * JSON 파싱 결과에 null 값({"path": null})이 포함될 수 있으므로 null 값을 허용하는 불변 맵으로 복사한다.
 */
public record ToolCall(
        String id,
        String name,
        Map<String, Object> arguments
) {
    public ToolCall {
        arguments = arguments == null
                ? Map.of()
                : Collections.unmodifiableMap(new LinkedHashMap<>(arguments));
    }
}
