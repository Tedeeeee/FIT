package com.fit.harness.tool;

import java.util.Map;

/**
 * 모델이 호출할 수 있는 공통 도구 인터페이스.
 * 로컬 도구, 외부 API, MCP 도구를 동일한 계약으로 실행한다.
 */
public interface Tool {

    ToolDefinition definition();

    ToolResult execute(Map<String, Object> arguments);
}
