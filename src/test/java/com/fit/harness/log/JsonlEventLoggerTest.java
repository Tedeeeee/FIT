package com.fit.harness.log;

import static org.assertj.core.api.Assertions.assertThat;

import com.fit.harness.hook.HookRunner;
import com.fit.harness.hook.builtin.WorkspaceSecurityHook;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.loop.AgentLoop;
import com.fit.harness.loop.AgentLoopConfig;
import com.fit.harness.loop.AgentLoopResult;
import com.fit.harness.tool.ToolRegistry;
import com.fit.harness.tool.local.ReadFileTool;
import com.fit.harness.tool.local.WorkspacePathGuard;
import com.fit.harness.tool.local.WriteFileTool;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayDeque;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import tools.jackson.databind.JsonNode;
import tools.jackson.databind.ObjectMapper;

/**
 * JsonlEventLogger가 AgentLoop 실행 중 발생하는 모든 이벤트를 세션별 JSONL 파일에 빠짐없이 기록하는지 검증한다.
 * 실제 파일 쓰기, 보안 훅 차단(.env), 완료 이벤트가 한 통합 흐름에서 모두 기록되는지 확인한다.
 */
@DisplayName("JSONL 전수 로깅 및 로컬 도구·보안 훅 통합 테스트")
class JsonlEventLoggerTest {

    @TempDir
    Path tempDir;

    @Test
    @DisplayName("AgentLoop + 로컬 도구 + WorkspaceSecurityHook + JsonlEventLogger 통합 실행 시 전수 JSONL이 기록된다")
    void recordsFullLifecycleIncludingBlockedSensitiveAccessToJsonl() throws Exception {
        Path workspace = tempDir.resolve("workspace");
        Path logsDir = tempDir.resolve("logs");
        Files.createDirectories(workspace);

        WorkspacePathGuard guard = new WorkspacePathGuard(workspace);
        ToolRegistry registry = new ToolRegistry()
                .register(new WriteFileTool(guard))
                .register(ReadFileTool.of(guard));
        HookRunner hookRunner = HookRunner.of(List.of(new WorkspaceSecurityHook(guard)));
        JsonlEventLogger logger = JsonlEventLogger.of(logsDir);

        Queue<LlmResponse> scripted = new ArrayDeque<>(List.of(
                LlmResponse.toolUse("메모 파일 저장과 .env 확인 시도", List.of(
                        new ToolCall("c1", "write_file", Map.of("path", "notes/demo.txt", "content", "hello fit")),
                        new ToolCall("c2", "read_file", Map.of("path", ".env"))
                )),
                LlmResponse.endTurn("안전한 파일만 저장하고 종료했습니다.")
        ));

        AgentLoop loop = new AgentLoop(
                (LlmRequest req) -> scripted.poll(),
                registry, hookRunner, AgentLoopConfig.defaults(), logger
        );

        AgentLoopResult result = loop.run("session/001", "sys", "데모 작업");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(Files.readString(workspace.resolve("notes/demo.txt"), StandardCharsets.UTF_8))
                .isEqualTo("hello fit");

        Path logFile = logger.logFileFor("session/001");
        assertThat(Files.exists(logFile)).isTrue();
        List<String> lines = Files.readAllLines(logFile, StandardCharsets.UTF_8);

        ObjectMapper mapper = new ObjectMapper();
        List<String> eventTypes = lines.stream()
                .map(line -> mapper.readTree(line).path("eventType").asString())
                .toList();

        assertThat(eventTypes).containsExactly(
                "TurnStarted",
                "ToolRequested",
                "ToolExecuted",
                "ToolRequested",
                "ToolBlocked",
                "TurnStarted",
                "TurnCompleted"
        );

        JsonNode blockedNode = mapper.readTree(lines.get(4));
        assertThat(blockedNode.path("toolName").asString()).isEqualTo("read_file");
        assertThat(blockedNode.path("reason").asString()).contains(".env");
    }
}
