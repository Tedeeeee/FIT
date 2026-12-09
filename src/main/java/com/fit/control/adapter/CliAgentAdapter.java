package com.fit.control.adapter;

import com.fit.control.model.AutonomyLevel;
import com.fit.harness.cli.CliLlmClient;
import com.fit.harness.cli.CliProcessRunner;
import com.fit.harness.cli.CliStreamParser;
import com.fit.harness.cli.CliVendor;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.hook.HookRunner;
import com.fit.harness.loop.AgentLoop;
import com.fit.harness.loop.AgentLoopConfig;
import com.fit.harness.loop.AgentLoopResult;
import com.fit.harness.tool.ToolRegistry;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;
import lombok.RequiredArgsConstructor;

/**
 * 로컬에 구독 로그인된 CLI(claude / agy / codex)를 관제실 공통 AgentAdapter로 감싸는 어댑터.
 * - 자율성 수준과 관계없이 CLI 내장 도구는 끈 채 텍스트 응답만 위임한다 (Worktree 격리 전까지 FIT 보안 훅 우회 방지).
 * - 세션 취소 신호를 CliProcessRunner에 넘겨 취소 즉시 CLI 프로세스 트리를 정리한다.
 * - 세션마다 고른 모델을 CLI --model(-m) 인자로 넘긴다. 목록 검증은 SessionManager가 맡는다.
 */
@RequiredArgsConstructor
public class CliAgentAdapter implements AgentAdapter {

    private final String id;
    private final String displayName;
    private final String description;
    private final CliVendor vendor;
    private final String executable;
    private final List<String> models;
    private final String defaultModel;
    private final Path workingDirectory;
    private final Duration timeout;

    @Override
    public String id() {
        return id;
    }

    @Override
    public String displayName() {
        return displayName;
    }

    @Override
    public String description() {
        return description;
    }

    @Override
    public List<String> models() {
        return models;
    }

    @Override
    public String defaultModel() {
        return defaultModel;
    }

    @Override
    public AgentLoopResult execute(
            String sessionId,
            String prompt,
            String model,
            AutonomyLevel autonomyLevel,
            AgentEventListener listener,
            AtomicBoolean cancelSignal
    ) {
        CliProcessRunner runner = new CliProcessRunner(
                vendor, executable, model, workingDirectory, timeout,
                () -> cancelSignal != null && cancelSignal.get(), CliStreamParser.create()
        );
        CliLlmClient llmClient = new CliLlmClient(runner);
        AgentLoop loop = new AgentLoop(
                llmClient, new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), listener
        );
        return loop.run(sessionId, "간결하고 명확하게 한국어로 답변하세요.", prompt, cancelSignal);
    }
}
