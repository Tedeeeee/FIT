package com.fit.control.core;

import com.fit.control.adapter.AgentAdapter;
import com.fit.control.adapter.CliAgentAdapter;
import com.fit.control.adapter.DemoHarnessAdapter;
import com.fit.control.web.SessionWebSocketHandler;
import com.fit.harness.cli.CliVendor;
import com.fit.harness.log.JsonlEventLogger;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import org.springframework.beans.factory.annotation.Value;
import org.springframework.context.annotation.Bean;
import org.springframework.context.annotation.Configuration;
import tools.jackson.databind.ObjectMapper;

/**
 * FIT 위층 관제실의 기본 어댑터(로컬 체험 하네스 + 구독 Claude/Agy/Codex CLI)와 SessionManager를 조립한다.
 * codex는 npm 설치본이라 Windows ProcessBuilder가 찾을 수 있는 codex.cmd를 기본 실행 파일로 쓴다.
 */
@Configuration
public class ControlRoomConfig {

    @Bean
    public SessionManager sessionManager(
            SessionStateMachine stateMachine,
            SessionWebSocketHandler webSocketHandler,
            ObjectMapper objectMapper,
            @Value("${fit.workspace-root:.}") String workspaceRoot,
            @Value("${fit.log-dir:logs}") String logDir,
            @Value("${fit.cli.claude-executable:claude}") String claudeExecutable,
            @Value("${fit.cli.agy-executable:agy}") String agyExecutable,
            @Value("${fit.cli.codex-executable:codex.cmd}") String codexExecutable,
            @Value("${fit.cli.codex-model:}") String codexModel
    ) {
        Path workspace = Path.of(workspaceRoot).toAbsolutePath().normalize();
        Path logs = Path.of(logDir).toAbsolutePath().normalize();

        List<AgentAdapter> adapters = List.of(
                new DemoHarnessAdapter(workspace),
                new CliAgentAdapter(
                        "claude-cli",
                        "Claude Code (구독 CLI)",
                        "로컬에 로그인된 claude CLI로 실행 (추가 API 과금 없음)",
                        CliVendor.CLAUDE,
                        claudeExecutable,
                        null,
                        workspace,
                        Duration.ofSeconds(90)
                ),
                new CliAgentAdapter(
                        "agy-cli",
                        "Antigravity (구독 CLI)",
                        "로컬에 로그인된 agy CLI로 실행 (추가 API 과금 없음)",
                        CliVendor.AGY,
                        agyExecutable,
                        "Gemini 4 Hydrogen (Low)",
                        workspace,
                        Duration.ofSeconds(90)
                ),
                new CliAgentAdapter(
                        "codex-cli",
                        "Codex (구독 CLI)",
                        "로컬에 로그인된 codex CLI로 실행 (추가 API 과금 없음)",
                        CliVendor.CODEX,
                        codexExecutable,
                        codexModel.isBlank() ? null : codexModel,
                        workspace,
                        Duration.ofSeconds(90)
                )
        );

        JsonlEventLogger logger = new JsonlEventLogger(logs, objectMapper);
        return new SessionManager(adapters, stateMachine, logger, webSocketHandler);
    }
}
