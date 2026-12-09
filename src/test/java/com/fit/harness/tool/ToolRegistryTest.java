package com.fit.harness.tool;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import java.util.HashMap;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;

/**
 * ToolRegistry의 복원력 실행 파이프라인을 검증한다.
 * - 미등록 도구·중복 등록 방어
 * - 필수 파라미터 누락(미포함, null, 공백 문자열) 시 모델이 고칠 수 있는 오류 메시지 반환 여부
 * - 도구 실행 중 예외 발생(메시지 없는 예외 포함) 시 루프가 중단되지 않고 오류 결과로 감싸 반환하는지 여부
 * - ToolResult의 null 출력 정규화 여부
 */
@DisplayName("도구 실행 파이프라인(ToolRegistry) 테스트")
class ToolRegistryTest {

    @Test
    @DisplayName("필수 파라미터가 누락되거나 null·공백이면 수정 방법을 담은 오류 ToolResult를 반환한다")
    void returnsHelpfulErrorWhenRequiredParameterIsMissingNullOrBlank() {
        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "파일을 읽는다", List.of("path"), args -> ToolResult.ok("ok")
        ));

        ToolResult missing = registry.execute("read_file", Map.of());
        assertThat(missing.isError()).isTrue();
        assertThat(missing.output()).contains("필수 파라미터가 누락되었습니다: path");

        Map<String, Object> nullValueArgs = new HashMap<>();
        nullValueArgs.put("path", null);
        ToolResult withNull = registry.execute("read_file", nullValueArgs);
        assertThat(withNull.isError()).isTrue();
        assertThat(withNull.output()).contains("필수 파라미터가 누락되었습니다: path");

        ToolResult withBlank = registry.execute("read_file", Map.of("path", "   "));
        assertThat(withBlank.isError()).isTrue();
        assertThat(withBlank.output()).contains("필수 파라미터가 누락되었습니다: path");
    }

    @Test
    @DisplayName("등록되지 않은 도구를 호출하면 사용 가능한 도구 목록과 함께 오류를 반환한다")
    void returnsAvailableToolsWhenToolIsUnknown() {
        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "파일을 읽는다", List.of("path"), args -> ToolResult.ok("ok")
        ));

        ToolResult result = registry.execute("delete_all", null);

        assertThat(result.isError()).isTrue();
        assertThat(result.output()).contains("등록되지 않은 도구입니다: 'delete_all'").contains("read_file");
    }

    @Test
    @DisplayName("같은 이름의 도구를 중복 등록하면 조용히 덮어쓰지 않고 예외를 발생시킨다")
    void throwsOnDuplicateToolRegistration() {
        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "파일을 읽는다", List.of("path"), args -> ToolResult.ok("ok")
        ));

        assertThatThrownBy(() -> registry.register(new SimpleTool(
                "read_file", "중복 도구", List.of(), args -> ToolResult.ok("dup")
        )))
                .isInstanceOf(IllegalArgumentException.class)
                .hasMessageContaining("이미 등록된 도구 이름입니다");
    }

    @Test
    @DisplayName("도구 실행 중 예외가 발생해도 메시지가 없더라도 예외 클래스명과 함께 오류 ToolResult로 반환한다")
    void catchesToolExceptionIncludingNullMessage() {
        ToolRegistry registry = new ToolRegistry()
                .register(new SimpleTool("boom", "실패 테스트 도구", List.of(), args -> {
                    throw new IllegalStateException("디스크 접근 불가");
                }))
                .register(new SimpleTool("npe", "메시지 없는 예외 도구", List.of(), args -> {
                    throw new NullPointerException();
                }));

        ToolResult boomResult = registry.execute("boom", Map.of());
        assertThat(boomResult.isError()).isTrue();
        assertThat(boomResult.output()).contains("IllegalStateException").contains("디스크 접근 불가");

        ToolResult npeResult = registry.execute("npe", Map.of());
        assertThat(npeResult.isError()).isTrue();
        assertThat(npeResult.output()).contains("NullPointerException").doesNotContain("null");
    }

    @Test
    @DisplayName("ToolResult 생성자에 null이 들어와도 빈 문자열로 정규화된다")
    void normalizesNullToolResultOutput() {
        ToolResult result = new ToolResult(null, false);
        assertThat(result.output()).isEmpty();
        assertThat(result.isError()).isFalse();
    }

    private record SimpleTool(
            String name,
            String description,
            List<String> requiredParameters,
            java.util.function.Function<Map<String, Object>, ToolResult> handler
    ) implements Tool {
        @Override
        public ToolDefinition definition() {
            return new ToolDefinition(name, description, requiredParameters);
        }

        @Override
        public ToolResult execute(Map<String, Object> arguments) {
            return handler.apply(arguments);
        }
    }
}
