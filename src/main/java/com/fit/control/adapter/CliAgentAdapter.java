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
import java.util.concurrent.atomic.AtomicBoolean;
import lombok.RequiredArgsConstructor;

/**
 * 로컬에 구독 로그인된 CLI(claude / agy)를 관제실 공통 AgentAdapter로 감싸는 어댑터.
 */
@RequiredArgsConstructor
public class CliAgentAdapter implements AgentAdapter {

    private final String id;
    private final String displayName;
    private final String description;
    private final CliVendor vendor;
    private final String executable;
    private final String model;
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
    public AgentLoopResult execute(
            String sessionId,
            String prompt,
            AutonomyLevel autonomyLevel,
            AgentEventListener listener,
            AtomicBoolean cancelSignal
    ) {
        boolean allowNativeTools = autonomyLevel == AutonomyLevel.AUTO;
        CliProcessRunner runner = new CliProcessRunner(
                vendor, executable, model, workingDirectory, timeout, allowNativeTools, CliStreamParser.create()
        );
        CliLlmClient llmClient = new CliLlmClient(runner);
        AgentLoop loop = new AgentLoop(
                llmClient, new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), listener
        );
        return loop.run(sessionId, "간결하고 명확하게 한국어로 답변하세요.", prompt, cancelSignal);
    }
}
