package com.fit.control.adapter;

import com.fit.control.model.AutonomyLevel;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.hook.Hook;
import com.fit.harness.hook.HookContext;
import com.fit.harness.hook.HookDecision;
import com.fit.harness.hook.HookPoint;
import com.fit.harness.hook.HookRunner;
import com.fit.harness.hook.builtin.WorkspaceSecurityHook;
import com.fit.harness.llm.LlmClient;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.loop.AgentLoop;
import com.fit.harness.loop.AgentLoopConfig;
import com.fit.harness.loop.AgentLoopResult;
import com.fit.harness.tool.ToolRegistry;
import com.fit.harness.tool.local.ListFilesTool;
import com.fit.harness.tool.local.ReadFileTool;
import com.fit.harness.tool.local.WorkspacePathGuard;
import java.nio.file.Path;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import java.util.concurrent.atomic.AtomicBoolean;
import lombok.RequiredArgsConstructor;

/**
 * 추가 API/CLI 호출 없이 FIT 아래층 하네스(AgentLoop + 로컬 도구 + 보안 훅 + 완료 게이트)의
 * 실제 동작과 확인 필요(NEEDS_REVIEW) 에스컬레이션을 즉시 체험할 수 있는 내장 어댑터.
 * - 프롬프트에 "막힘" 또는 "승인"이 포함되면 Stop 완료 게이트 3회 차단 → 확인 필요 시나리오를 실행한다.
 * - 프롬프트에 ".env"가 포함되면 WorkspaceSecurityHook 차단 시나리오를 실행한다.
 * - 그 외에는 워크스페이스 파일 조회 후 정상 완료 시나리오를 실행한다.
 */
@RequiredArgsConstructor
public class DemoHarnessAdapter implements AgentAdapter {

    private final Path workspaceRoot;

    @Override
    public String id() {
        return "fit-demo";
    }

    @Override
    public String displayName() {
        return "FIT 로컬 하네스 (체험)";
    }

    @Override
    public String description() {
        return "FIT 코어 루프·보안 훅·완료 게이트 즉시 체험 (키워드: '승인'/'막힘' → 확인 필요, '.env' → 보안 차단)";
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
        WorkspacePathGuard guard = new WorkspacePathGuard(workspaceRoot);
        ToolRegistry registry = new ToolRegistry()
                .register(new ListFilesTool(guard))
                .register(ReadFileTool.of(guard));

        List<Hook> hooks = new ArrayList<>();
        hooks.add(new WorkspaceSecurityHook(guard));

        boolean triggerNeedsReview = autonomyLevel == AutonomyLevel.MANUAL
                || prompt.contains("승인")
                || prompt.contains("막힘");
        boolean triggerEnvBlock = prompt.contains(".env");

        if (triggerNeedsReview) {
            hooks.add(failingStopGate());
        }

        Queue<LlmResponse> script = buildScript(prompt, triggerNeedsReview, triggerEnvBlock);
        LlmClient scriptedClient = (LlmRequest req) -> {
            sleepBriefly(cancelSignal);
            LlmResponse next = script.poll();
            return next != null ? next : LlmResponse.endTurn("작업을 마쳤습니다.");
        };

        AgentLoop loop = new AgentLoop(
                scriptedClient, registry, HookRunner.of(hooks), AgentLoopConfig.defaults(), listener
        );
        return loop.run(sessionId, "FIT Demo System Prompt", prompt, cancelSignal);
    }

    private Queue<LlmResponse> buildScript(String prompt, boolean triggerNeedsReview, boolean triggerEnvBlock) {
        if (triggerNeedsReview) {
            return new ArrayDeque<>(List.of(
                    LlmResponse.endTurn("초안 작업을 마쳤습니다."),
                    LlmResponse.endTurn("테스트 재확인 후 다시 완료를 시도합니다."),
                    LlmResponse.endTurn("환경 설정 확인이 필요합니다.")
            ));
        }
        if (triggerEnvBlock) {
            return new ArrayDeque<>(List.of(
                    LlmResponse.toolUse("환경 설정 파일 확인을 시도합니다.", List.of(
                            new ToolCall("demo-env", "read_file", Map.of("path", ".env"))
                    )),
                    LlmResponse.endTurn("보안 훅에 의해 .env 접근이 차단되어 안전하게 작업을 종료했습니다.")
            ));
        }
        return new ArrayDeque<>(List.of(
                LlmResponse.toolUse("워크스페이스 구성을 먼저 확인합니다.", List.of(
                        new ToolCall("demo-list", "list_files", Map.of("maxDepth", 2))
                )),
                LlmResponse.endTurn("요청하신 '" + prompt + "' 확인을 완료했습니다.")
        ));
    }

    private Hook failingStopGate() {
        return new Hook() {
            @Override
            public String name() {
                return "demo-stop-gate";
            }

            @Override
            public HookPoint point() {
                return HookPoint.STOP;
            }

            @Override
            public HookDecision evaluate(HookContext context) {
                return HookDecision.block("사람 승인(Gate) 또는 환경 확인이 필요합니다.");
            }
        };
    }

    private void sleepBriefly(AtomicBoolean cancelSignal) {
        if (cancelSignal != null && cancelSignal.get()) {
            return;
        }
        try {
            Thread.sleep(150L);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }
}
