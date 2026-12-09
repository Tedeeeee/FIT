package com.fit.harness.cli;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;

import com.fit.harness.llm.ConversationMessage;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.StopReason;
import com.fit.harness.llm.ToolCall;
import java.nio.file.Path;
import java.time.Duration;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;
import tools.jackson.databind.JsonNode;
import tools.jackson.databind.ObjectMapper;

/**
 * 실제 캡처한 Claude Code / Antigravity(agy)의 --output-format stream-json NDJSON 출력 파싱,
 * stdin 전용 명령 구성(argv 인젝션 차단 및 내장 도구 비활성화), agy 잠금 설정과 내장 도구 실행 감지,
 * CliLlmClient의 도구 이력 직렬화를 검증한다.
 */
@DisplayName("구독 CLI(claude · agy) stream-json 파서 및 어댑터 테스트")
class CliStreamParserTest {

    private final CliStreamParser parser = CliStreamParser.create();

    @Test
    @DisplayName("Claude stream-json NDJSON에서 응답 텍스트, stop_reason, 세션 ID, 토큰·비용을 정확히 파싱한다")
    void parsesClaudeStreamJson() {
        List<String> lines = List.of(
                "non-json warning line ignored",
                "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"claude-sess-1\",\"model\":\"claude-opus-5-5\"}",
                "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"stop_reason\":\"end_turn\","
                        + "\"session_id\":\"claude-sess-1\",\"result\":\"OK\",\"total_cost_usd\":0.13,"
                        + "\"usage\":{\"input_tokens\":2,\"cache_read_input_tokens\":100,\"cache_creation_input_tokens\":50,\"output_tokens\":4}}"
        );

        CliExecutionResult result = parser.parse(CliVendor.CLAUDE, lines, 0);

        assertThat(result.success()).isTrue();
        assertThat(result.vendor()).isEqualTo(CliVendor.CLAUDE);
        assertThat(result.remoteSessionId()).isEqualTo("claude-sess-1");
        assertThat(result.responseText()).isEqualTo("OK");
        assertThat(result.stopReason()).isEqualTo(StopReason.END_TURN);
        assertThat(result.inputTokens()).isEqualTo(152L);
        assertThat(result.outputTokens()).isEqualTo(4L);
        assertThat(result.costUsd()).isEqualTo(0.13);
    }

    @Test
    @DisplayName("Agy stream-json NDJSON에서 conversation_id, 응답 텍스트, 토큰 사용량을 정확히 파싱한다")
    void parsesAgyStreamJson() {
        List<String> lines = List.of(
                "{\"event\":\"init\",\"conversation_id\":\"agy-conv-1\",\"init\":{\"model\":\"Gemini 4 Hydrogen (Low)\"}}",
                "{\"event\":\"step_update\",\"step_update\":{\"step_index\":1,\"state\":\"ACTIVE\",\"step_type\":\"agent_response\",\"text_delta\":\"OK\"}}",
                "{\"event\":\"result\",\"result\":{\"conversation_id\":\"agy-conv-1\",\"status\":\"SUCCESS\","
                        + "\"response\":\"OK\\n\",\"usage\":{\"input_tokens\":1200,\"output_tokens\":20}}}"
        );

        CliExecutionResult result = parser.parse(CliVendor.AGY, lines, 0);

        assertThat(result.success()).isTrue();
        assertThat(result.vendor()).isEqualTo(CliVendor.AGY);
        assertThat(result.remoteSessionId()).isEqualTo("agy-conv-1");
        assertThat(result.responseText()).isEqualTo("OK\n");
        assertThat(result.inputTokens()).isEqualTo(1200L);
        assertThat(result.outputTokens()).isEqualTo(20L);
    }

    @Test
    @DisplayName("result 이벤트가 없거나 CLI 오류(is_error=true)면 실패 결과와 오류 메시지를 반환한다")
    void reportsFailureWhenResultIsMissingOrError() {
        CliExecutionResult missing = parser.parse(CliVendor.AGY, List.of("{\"event\":\"init\"}"), 1);
        assertThat(missing.success()).isFalse();
        assertThat(missing.errorMessage()).contains("result 이벤트를 찾지 못했습니다");

        CliExecutionResult claudeErr = parser.parse(CliVendor.CLAUDE, List.of(
                "{\"type\":\"result\",\"is_error\":true,\"result\":\"로그인 만료\"}"
        ), 1);
        assertThat(claudeErr.success()).isFalse();
        assertThat(claudeErr.errorMessage()).contains("로그인 만료");
    }

    @Test
    @DisplayName("CliProcessRunner는 Claude·Agy 모두 프롬프트를 argv에 넣지 않고 stdin 모드로 구성하며 Claude 내장 도구를 항상 차단한다")
    void buildCommandUsesStdinOnlyAndAlwaysDisablesNativeTools() {
        CliProcessRunner claudeRunner = new CliProcessRunner(
                CliVendor.CLAUDE, "claude", "claude-sonnet", Path.of("."), Duration.ofSeconds(30), () -> false, parser
        );
        List<String> claudeCmd = claudeRunner.buildCommand(null);
        assertThat(claudeCmd).containsExactly(
                "claude", "-p", "--output-format", "stream-json", "--verbose",
                "--no-session-persistence", "--tools", "", "--model", "claude-sonnet"
        );

        CliProcessRunner agyRunner = new CliProcessRunner(
                CliVendor.AGY, "agy", "Gemini 4 Hydrogen (Low)", Path.of("."), Duration.ofSeconds(30), () -> false, parser
        );
        Path lockdown = Path.of("fit-agy-lockdown.json");
        List<String> agyCmd = agyRunner.buildCommand(lockdown);
        assertThat(agyCmd).containsExactly(
                "agy", "--input-format", "text", "--output-format", "stream-json",
                "--settings", lockdown.toString(),
                "--model", "Gemini 4 Hydrogen (Low)", "--print-timeout", "30s"
        );
        assertThat(agyCmd).doesNotContain("-p");
        assertThatThrownBy(() -> agyRunner.buildCommand(null)).isInstanceOf(NullPointerException.class);
    }

    @Test
    @DisplayName("Codex는 exec stdin(-) 모드에 개인 설정 무시·기록 미저장·read-only 샌드박스·셸 도구·웹 검색 비활성화를 적용한다")
    void buildsLockedDownCodexCommand() {
        CliProcessRunner codexRunner = new CliProcessRunner(
                CliVendor.CODEX, "codex.cmd", null, Path.of("."), Duration.ofSeconds(30), () -> false, parser
        );

        List<String> cmd = codexRunner.buildCommand(null);

        assertThat(cmd).startsWith(
                "codex.cmd", "exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config",
                "--sandbox", "read-only"
        );
        assertThat(cmd).endsWith("-");
        for (String feature : List.of("shell_tool", "unified_exec", "apps", "plugins", "browser_use", "computer_use")) {
            assertThat(String.join(" ", cmd)).contains("--disable " + feature);
        }
        assertThat(cmd).containsSubsequence("-c", "web_search=disabled", "-");
        assertThat(cmd).doesNotContain("-m", "--dangerously-bypass-approvals-and-sandbox");

        CliProcessRunner withModel = new CliProcessRunner(
                CliVendor.CODEX, "codex.cmd", "gpt-5.5", Path.of("."), Duration.ofSeconds(30), () -> false, parser
        );
        assertThat(withModel.buildCommand(null)).containsSubsequence("-m", "gpt-5.5", "-");
    }

    @Test
    @DisplayName("Codex JSONL에서 thread_id·마지막 agent_message·토큰을 읽고, 경고 item(error)은 실패로 보지 않는다")
    void parsesCodexJsonl() {
        List<String> lines = List.of(
                "2026-12-09T07:21:56Z ERROR rmcp::transport::worker: stderr 경고 줄은 무시",
                "{\"type\":\"thread.started\",\"thread_id\":\"codex-thread-1\"}",
                "{\"type\":\"turn.started\"}",
                "{\"type\":\"item.completed\",\"item\":{\"id\":\"item_0\",\"type\":\"error\",\"message\":\"Model metadata not found\"}}",
                "{\"type\":\"item.completed\",\"item\":{\"id\":\"item_1\",\"type\":\"agent_message\",\"text\":\"확인하겠습니다.\"}}",
                "{\"type\":\"item.completed\",\"item\":{\"id\":\"item_2\",\"type\":\"agent_message\",\"text\":\"최종 답변\"}}",
                "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":36327,\"cached_input_tokens\":12928,\"output_tokens\":293}}"
        );

        CliExecutionResult result = parser.parse(CliVendor.CODEX, lines, 0);

        assertThat(result.success()).isTrue();
        assertThat(result.vendor()).isEqualTo(CliVendor.CODEX);
        assertThat(result.remoteSessionId()).isEqualTo("codex-thread-1");
        assertThat(result.responseText()).isEqualTo("최종 답변");
        assertThat(result.inputTokens()).isEqualTo(36327L);
        assertThat(result.outputTokens()).isEqualTo(293L);
    }

    @Test
    @DisplayName("Codex turn.failed는 오류 메시지와 함께 실패로, 완료 이벤트가 없으면 결과 누락 실패로 처리한다")
    void reportsCodexFailures() {
        CliExecutionResult failed = parser.parse(CliVendor.CODEX, List.of(
                "{\"type\":\"thread.started\",\"thread_id\":\"t1\"}",
                "{\"type\":\"error\",\"message\":\"model_not_found\"}",
                "{\"type\":\"turn.failed\",\"error\":{\"message\":\"The model is not supported\"}}"
        ), 1);
        assertThat(failed.success()).isFalse();
        assertThat(failed.errorMessage()).contains("not supported");

        CliExecutionResult missing = parser.parse(CliVendor.CODEX, List.of(
                "{\"type\":\"thread.started\",\"thread_id\":\"t2\"}"
        ), 0);
        assertThat(missing.success()).isFalse();
        assertThat(missing.errorMessage()).contains("찾지 못했습니다");
    }

    @Test
    @DisplayName("Codex가 명령 실행·파일 변경 등 내장 도구 항목을 완료하면 응답이 성공이어도 실패로 바꾼다")
    void rejectsCodexResultWhenNativeToolRan() {
        CliExecutionResult result = parser.parse(CliVendor.CODEX, List.of(
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"command_execution\",\"command\":\"type .env\",\"status\":\"completed\"}}",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"file_change\",\"status\":\"completed\"}}",
                "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"완료\"}}",
                "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}"
        ), 0);

        assertThat(result.success()).isFalse();
        assertThat(result.errorMessage()).contains("FIT 보안 훅").contains("command_execution, file_change");
    }

    @Test
    @DisplayName("agy 잠금 설정은 strict 모드와 셸·파일 읽기/쓰기·MCP·URL 읽기 deny 규칙을 담은 유효한 JSON이다")
    void agyLockdownSettingsDenyAllNativeToolCategories() {
        JsonNode settings = new ObjectMapper().readTree(CliProcessRunner.AGY_LOCKDOWN_SETTINGS);

        assertThat(settings.path("toolPermission").asString()).isEqualTo("strict");
        List<String> deny = new ArrayList<>();
        settings.path("permissions").path("deny").forEach(rule -> deny.add(rule.asString()));
        assertThat(deny).containsExactlyInAnyOrder(
                "command(*)", "read_file(*)", "write_file(*)", "mcp(*)", "read_url(*)"
        );
    }

    @Test
    @DisplayName("agy가 내장 도구를 실제로 실행(DONE)하면 응답이 성공이어도 실패로 바꾸고, 거부(ERROR)된 도구는 문제 삼지 않는다")
    void rejectsAgyResultWhenNativeToolActuallyRan() {
        String result = "{\"event\":\"result\",\"result\":{\"conversation_id\":\"c1\",\"status\":\"SUCCESS\",\"response\":\"완료\"}}";

        CliExecutionResult ran = parser.parse(CliVendor.AGY, List.of(
                "{\"event\":\"step_update\",\"step_update\":{\"state\":\"DONE\",\"step_type\":\"tool\",\"tool_name\":\"write_file\"}}",
                "{\"event\":\"step_update\",\"step_update\":{\"state\":\"DONE\",\"step_type\":\"tool\",\"tool_name\":\"run_command\"}}",
                result
        ), 0);
        assertThat(ran.success()).isFalse();
        assertThat(ran.errorMessage()).contains("FIT 보안 훅").contains("write_file, run_command");

        CliExecutionResult denied = parser.parse(CliVendor.AGY, List.of(
                "{\"event\":\"step_update\",\"step_update\":{\"state\":\"ACTIVE\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}",
                "{\"event\":\"step_update\",\"step_update\":{\"state\":\"ERROR\",\"step_type\":\"tool\",\"tool_name\":\"read_file\"}}",
                result
        ), 0);
        assertThat(denied.success()).isTrue();
        assertThat(denied.responseText()).isEqualTo("완료");
    }

    @Test
    @DisplayName("CliLlmClient는 toolCalls와 toolResult 이력을 빠짐없이 직렬화해 전달하고 성공 응답을 LlmResponse로 변환한다")
    void cliLlmClientPreservesToolHistoryAndTranslatesResponse() {
        CliProcessRunner stubRunner = new CliProcessRunner(
                CliVendor.CLAUDE, "claude", "claude-sonnet", Path.of("."), Duration.ofSeconds(30), () -> false, parser
        ) {
            @Override
            public CliExecutionResult executePrompt(String prompt) {
                assertThat(prompt)
                        .contains("[SYSTEM]")
                        .contains("규칙")
                        .contains("[TOOL_CALL id=c1 name=read_file args={path=README.md}]")
                        .contains("[TOOL_RESULT callId=c1 ERROR]")
                        .contains("파일 없음");
                return new CliExecutionResult(
                        CliVendor.CLAUDE, "s1", true, "반갑습니다\n", StopReason.END_TURN, 10, 5, 0.01, 0, null
                );
            }
        };

        CliLlmClient client = new CliLlmClient(stubRunner);
        LlmRequest request = new LlmRequest(
                "sess-1",
                List.of(
                        ConversationMessage.system("규칙"),
                        ConversationMessage.user("README 읽어 줘"),
                        ConversationMessage.assistant("읽겠습니다.", List.of(
                                new ToolCall("c1", "read_file", Map.of("path", "README.md"))
                        )),
                        ConversationMessage.toolResult("c1", "파일 없음", true)
                ),
                List.of(),
                1024
        );

        LlmResponse response = client.complete(request);
        assertThat(response.stopReason()).isEqualTo(StopReason.END_TURN);
        assertThat(response.text()).isEqualTo("반갑습니다");
    }

    @Test
    @DisplayName("CliLlmClient는 CLI 실행이 실패하면 예외를 던져 AgentLoop가 TurnFailed로 처리하게 한다")
    void cliLlmClientThrowsWhenExecutionFails() {
        CliProcessRunner failingRunner = new CliProcessRunner(
                CliVendor.AGY, "agy", null, Path.of("."), Duration.ofSeconds(10), () -> false, parser
        ) {
            @Override
            public CliExecutionResult executePrompt(String prompt) {
                return new CliExecutionResult(
                        CliVendor.AGY, null, false, "", StopReason.END_TURN, 0, 0, 0.0, 1, "인증 필요"
                );
            }
        };

        CliLlmClient client = new CliLlmClient(failingRunner);
        LlmRequest request = new LlmRequest("sess-1", List.of(ConversationMessage.user("안녕")), List.of(), 1024);

        assertThatThrownBy(() -> client.complete(request))
                .isInstanceOf(IllegalStateException.class)
                .hasMessageContaining("인증 필요");
    }
}
