package com.fit.harness.loop;

import static org.assertj.core.api.Assertions.assertThat;

import com.fit.harness.event.AgentEvent;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.hook.Hook;
import com.fit.harness.hook.HookContext;
import com.fit.harness.hook.HookDecision;
import com.fit.harness.hook.HookPoint;
import com.fit.harness.hook.HookRunner;
import com.fit.harness.llm.ConversationMessage;
import com.fit.harness.llm.LlmClient;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.MessageRole;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.tool.Tool;
import com.fit.harness.tool.ToolDefinition;
import com.fit.harness.tool.ToolRegistry;
import com.fit.harness.tool.ToolResult;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Queue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;

/**
 * FIT 아래층 하네스 코어 루프(AgentLoop)의 제어 흐름, 안전장치, 예외 격리, 취소 타이밍을 검증한다.
 * - 정상 TOOL_USE → 도구 실행 → PostToolUse 안내/차단 → END_TURN 흐름과 append-only·toolCallId 짝 검증
 * - MAX_TOKENS 잘린 응답에서 tool_use 미실행, 이력 미오염, ceiling 상한 및 재시도 초과 시 FAILED
 * - PreToolUse 다중 도구 부분 차단 및 훅 null/예외 시 fail-closed 차단
 * - Stop 완료 게이트 재시도(stopAttempt 증가), 연속/누적 차단 상한 초과 시 NeedsUserInput 에스컬레이션
 * - LlmClient·Listener 예외 격리 및 경계 stopReason(빈 TOOL_USE, REFUSAL, maxTurns)
 * - 취소(시작 전, LLM 응답 직후, 다중 도구 실행 도중) 및 실제 Virtual Thread 실행 검증
 */
@DisplayName("에이전트 코어 루프(AgentLoop) 테스트")
class AgentLoopTest {

    @Test
    @DisplayName("정상 루프: append-only 접두사 유지, tool_use/tool_result 짝 일치, PostToolUse 안내 및 이벤트 순서를 보장한다")
    void normalToolUseThenEndTurn_preservesAppendOnlyAndToolCallPairing() {
        List<LlmRequest> capturedRequests = new ArrayList<>();
        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.toolUse("파일을 읽어볼게요.", List.of(
                        new ToolCall("call-1", "read_file", Map.of("path", "README.md"))
                )),
                LlmResponse.endTurn("요약을 완료했습니다.")
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "파일을 읽는다", List.of("path"),
                args -> ToolResult.ok("content of " + args.get("path"))
        ));

        Hook postHook = new SimpleHook("post-note", HookPoint.POST_TOOL_USE,
                ctx -> HookDecision.allowWithContext("중요 규칙을 잊지 마세요."));

        List<AgentEvent> events = new ArrayList<>();
        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.of(List.of(postHook)),
                AgentLoopConfig.defaults(), events::add
        );

        AgentLoopResult result = loop.run("sess-1", "system prompt", "README 요약해 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(result.message()).isEqualTo("요약을 완료했습니다.");
        assertThat(result.turnsUsed()).isEqualTo(2);
        assertThat(events).extracting(e -> e.getClass().getSimpleName())
                .containsExactly("TurnStarted", "ToolRequested", "ToolExecuted", "TurnStarted", "TurnCompleted");

        // append-only 검증: 요청 1의 전체 메시지가 요청 2 메시지의 정확한 접두사여야 한다
        List<ConversationMessage> req1Msgs = capturedRequests.get(0).messages();
        List<ConversationMessage> req2Msgs = capturedRequests.get(1).messages();
        assertThat(req2Msgs.subList(0, req1Msgs.size())).isEqualTo(req1Msgs);

        // assistant(tool_use) 직후 tool_result가 동일한 toolCallId로 짝을 이뤄야 한다
        ConversationMessage assistantMsg = req2Msgs.get(req1Msgs.size());
        ConversationMessage toolResultMsg = req2Msgs.get(req1Msgs.size() + 1);
        assertThat(assistantMsg.role()).isEqualTo(MessageRole.ASSISTANT);
        assertThat(assistantMsg.toolCalls()).extracting(ToolCall::id).containsExactly("call-1");
        assertThat(toolResultMsg.role()).isEqualTo(MessageRole.TOOL_RESULT);
        assertThat(toolResultMsg.toolCallId()).isEqualTo("call-1");
        assertThat(toolResultMsg.isError()).isFalse();
        assertThat(toolResultMsg.content()).contains("content of README.md").contains("[Hook 안내] 중요 규칙을 잊지 마세요.");
    }

    @Test
    @DisplayName("MAX_TOKENS 잘린 응답의 tool_use는 실행하지 않고 이력에서도 제외하며, ceiling 상한 내에서 재시도한다")
    void maxTokensTruncatedResponse_excludesTruncatedToolCallFromHistoryAndCapsCeiling() {
        AtomicInteger executionCount = new AtomicInteger(0);
        List<LlmRequest> capturedRequests = new ArrayList<>();
        List<AgentEvent> events = new ArrayList<>();

        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.maxTokens("잘린 응답", List.of(
                        new ToolCall("call-trunc", "bash", Map.of("command", "git checkout -- src/"))
                )),
                LlmResponse.endTurn("안전하게 다시 답했습니다.")
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "bash", "명령 실행", List.of("command"),
                args -> {
                    executionCount.incrementAndGet();
                    return ToolResult.ok("executed");
                }
        ));

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.empty(),
                new AgentLoopConfig(10, 3, 6, 1024, 1500, 2), events::add
        );

        AgentLoopResult result = loop.run("sess-2", "sys", "작업해 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(executionCount.get()).isZero();
        assertThat(events).noneMatch(e -> e instanceof AgentEvent.ToolRequested);
        assertThat(events).anySatisfy(e -> {
            assertThat(e).isInstanceOf(AgentEvent.TurnRetried.class);
            assertThat(((AgentEvent.TurnRetried) e).nextMaxTokens()).isEqualTo(1500);
        });
        assertThat(capturedRequests).hasSize(2);
        assertThat(capturedRequests.get(0).maxTokens()).isEqualTo(1024);
        assertThat(capturedRequests.get(1).maxTokens()).isEqualTo(1500);
        // 잘린 메시지와 call-trunc ID가 다음 요청 이력에 오염되지 않았는지 검증
        assertThat(capturedRequests.get(1).messages()).isEqualTo(capturedRequests.get(0).messages());
        assertThat(capturedRequests.get(1).messages())
                .noneMatch(m -> m.toolCalls().stream().anyMatch(tc -> "call-trunc".equals(tc.id())));
    }

    @Test
    @DisplayName("MAX_TOKENS 재시도 상한을 초과하면 도구를 실행하지 않고 FAILED와 TurnFailed를 반환한다")
    void maxTokensExceedingRetryLimit_failsWithoutExecutingTools() {
        AtomicInteger executionCount = new AtomicInteger(0);
        List<AgentEvent> events = new ArrayList<>();
        MockLlmClient mockLlm = MockLlmClient.of(new ArrayList<>(), List.of(
                LlmResponse.maxTokens("잘림 1", List.of(new ToolCall("c1", "bash", Map.of("command", "echo 1")))),
                LlmResponse.maxTokens("잘림 2", List.of(new ToolCall("c2", "bash", Map.of("command", "echo 2"))))
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "bash", "명령 실행", List.of("command"),
                args -> {
                    executionCount.incrementAndGet();
                    return ToolResult.ok("executed");
                }
        ));

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.empty(),
                new AgentLoopConfig(10, 3, 6, 1024, 4096, 1), events::add
        );

        AgentLoopResult result = loop.run("sess-max-fail", "sys", "길게 써 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.FAILED);
        assertThat(result.message()).contains("MAX_TOKENS");
        assertThat(executionCount.get()).isZero();
        assertThat(events).anyMatch(e -> e instanceof AgentEvent.TurnFailed);
    }

    @Test
    @DisplayName("한 응답의 다중 도구 중 중간 1개만 PreToolUse로 차단되면 나머지만 실행하고 3개의 tool_result 짝을 유지한다")
    void multiToolResponse_blocksOnlyDeniedToolAndExecutesOthers() {
        List<String> executedOrder = new ArrayList<>();
        List<LlmRequest> capturedRequests = new ArrayList<>();
        List<AgentEvent> events = new ArrayList<>();

        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.toolUse("3개 실행할게요.", List.of(
                        new ToolCall("c1", "bash", Map.of("command", "echo first")),
                        new ToolCall("c2", "bash", Map.of("command", "rm -rf /")),
                        new ToolCall("c3", "bash", Map.of("command", "echo third"))
                )),
                LlmResponse.endTurn("안전한 명령만 실행했습니다.")
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "bash", "명령 실행", List.of("command"),
                args -> {
                    String cmd = args.get("command").toString();
                    executedOrder.add(cmd);
                    return ToolResult.ok("ran: " + cmd);
                }
        ));

        Hook preBlockHook = new SimpleHook("block-rm", HookPoint.PRE_TOOL_USE, ctx -> {
            Object cmd = ctx.toolCall().arguments().get("command");
            if (cmd != null && cmd.toString().contains("rm -rf")) {
                return HookDecision.block("위험한 삭제 명령(rm -rf)은 금지됩니다.");
            }
            return HookDecision.allow();
        });

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.of(List.of(preBlockHook)),
                AgentLoopConfig.defaults(), events::add
        );

        AgentLoopResult result = loop.run("sess-multi", "sys", "정리해 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(executedOrder).containsExactly("echo first", "echo third");
        assertThat(events.stream().filter(e -> e instanceof AgentEvent.ToolExecuted).count()).isEqualTo(2);
        assertThat(events.stream().filter(e -> e instanceof AgentEvent.ToolBlocked).count()).isEqualTo(1);

        List<ConversationMessage> toolResults = capturedRequests.get(1).messages().stream()
                .filter(m -> m.role() == MessageRole.TOOL_RESULT)
                .toList();
        assertThat(toolResults).extracting(ConversationMessage::toolCallId).containsExactly("c1", "c2", "c3");
        assertThat(toolResults).extracting(ConversationMessage::isError).containsExactly(false, true, false);
    }

    @Test
    @DisplayName("PostToolUse 훅이 Block을 반환하면 해당 tool_result를 오류(isError=true)로 표시하고 사유를 덧붙인다")
    void postToolUseBlock_marksToolResultAsError() {
        List<LlmRequest> capturedRequests = new ArrayList<>();
        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.toolUse("실행", List.of(new ToolCall("c1", "read_file", Map.of("path", ".env")))),
                LlmResponse.endTurn("중단했습니다.")
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "읽기", List.of("path"), args -> ToolResult.ok("SECRET=123")
        ));

        Hook postBlock = new SimpleHook("secret-leak-check", HookPoint.POST_TOOL_USE,
                ctx -> HookDecision.block("민감한 비밀값이 출력에 포함되었습니다."));

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.of(List.of(postBlock)),
                AgentLoopConfig.defaults(), AgentEventListener.noop()
        );

        loop.run("sess-post-block", "sys", "확인해 줘");

        ConversationMessage toolResultMsg = capturedRequests.get(1).messages().stream()
                .filter(m -> m.role() == MessageRole.TOOL_RESULT)
                .findFirst()
                .orElseThrow();
        assertThat(toolResultMsg.isError()).isTrue();
        assertThat(toolResultMsg.content()).contains("[PostToolUse 차단] 민감한 비밀값이 출력에 포함되었습니다.");
    }

    @Test
    @DisplayName("Stop 완료 게이트는 stopAttempt를 1→2로 증가시키며 1회 차단 후 다음 턴에서 통과한다")
    void stopGate_incrementsAttemptAndAllowsAfterFix() {
        List<Integer> observedAttempts = new ArrayList<>();
        List<LlmRequest> capturedRequests = new ArrayList<>();

        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.endTurn("첫 번째 완료 시도"),
                LlmResponse.endTurn("테스트 고치고 다시 완료했습니다.")
        ));

        Hook stopGate = new SimpleHook("test-gate", HookPoint.STOP, ctx -> {
            observedAttempts.add(ctx.stopAttempt());
            if (ctx.stopAttempt() == 1) {
                return HookDecision.block("테스트 1건 실패: OrderServiceTest:42");
            }
            return HookDecision.allow();
        });

        AgentLoop loop = new AgentLoop(
                mockLlm, new ToolRegistry(), HookRunner.of(List.of(stopGate)),
                AgentLoopConfig.defaults(), AgentEventListener.noop()
        );

        AgentLoopResult result = loop.run("sess-4", "sys", "버그 고쳐 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(observedAttempts).containsExactly(1, 2);
        assertThat(capturedRequests.get(1).messages())
                .anySatisfy(m -> assertThat(m.content()).contains("OrderServiceTest:42"));
    }

    @Test
    @DisplayName("Stop 완료 게이트가 연속 3회 실패하면 TurnCompleted 없이 NeedsUserInput으로 에스컬레이션한다")
    void stopGate_escalatesToNeedsUserInputAfterConsecutiveBlockLimit() {
        List<AgentEvent> events = new ArrayList<>();
        MockLlmClient mockLlm = MockLlmClient.of(new ArrayList<>(), List.of(
                LlmResponse.endTurn("시도 1"),
                LlmResponse.endTurn("시도 2"),
                LlmResponse.endTurn("시도 3")
        ));

        Hook alwaysFailGate = new SimpleHook("failing-db-gate", HookPoint.STOP,
                ctx -> HookDecision.block("로컬 DB 연결 실패"));

        AgentLoop loop = new AgentLoop(
                mockLlm, new ToolRegistry(), HookRunner.of(List.of(alwaysFailGate)),
                AgentLoopConfig.defaults(), events::add
        );

        AgentLoopResult result = loop.run("sess-5", "sys", "마이그레이션 실행해 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.NEEDS_USER_INPUT);
        assertThat(result.turnsUsed()).isEqualTo(3);
        assertThat(events).noneMatch(e -> e instanceof AgentEvent.TurnCompleted);
        assertThat(events).anySatisfy(e -> {
            assertThat(e).isInstanceOf(AgentEvent.NeedsUserInput.class);
            AgentEvent.NeedsUserInput needs = (AgentEvent.NeedsUserInput) e;
            assertThat(needs.attemptCount()).isEqualTo(3);
            assertThat(needs.reason()).contains("로컬 DB 연결 실패");
        });
    }

    @Test
    @DisplayName("END_TURN 차단과 사소한 TOOL_USE를 번갈아 호출해 연속 카운터를 우회해도 누적 차단 상한에서 에스컬레이션한다")
    void stopGate_escalatesOnTotalBlockLimitEvenWhenInterleavedWithToolUse() {
        MockLlmClient mockLlm = MockLlmClient.of(new ArrayList<>(), List.of(
                LlmResponse.endTurn("시도 1"),
                LlmResponse.toolUse("시간 끌기 1", List.of(new ToolCall("t1", "noop", Map.of()))),
                LlmResponse.endTurn("시도 2"),
                LlmResponse.toolUse("시간 끌기 2", List.of(new ToolCall("t2", "noop", Map.of()))),
                LlmResponse.endTurn("시도 3")
        ));

        ToolRegistry registry = new ToolRegistry().register(
                new SimpleTool("noop", "아무 일 안 함", List.of(), args -> ToolResult.ok("ok"))
        );
        Hook alwaysFailGate = new SimpleHook("always-fail", HookPoint.STOP, ctx -> HookDecision.block("테스트 실패"));

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.of(List.of(alwaysFailGate)),
                new AgentLoopConfig(20, 2, 3, 4096, 8192, 1), AgentEventListener.noop()
        );

        AgentLoopResult result = loop.run("sess-total-stop", "sys", "고쳐 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.NEEDS_USER_INPUT);
        assertThat(result.message()).contains("누적 3회 차단");
    }

    @Test
    @DisplayName("예외 내성: LlmClient 예외 시 TurnFailed로 종료하고, Listener 예외는 격리하며, 훅 null/예외 시 도구를 차단한다")
    void resilience_handlesLlmAndListenerExceptionsAndFailClosedHooks() {
        // 1) LlmClient 예외 → TurnFailed + FAILED
        List<AgentEvent> llmFailEvents = new ArrayList<>();
        AgentLoop failingLlmLoop = new AgentLoop(
                req -> {
                    throw new IllegalStateException("CLI 프로세스 연결 끊김");
                },
                new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), llmFailEvents::add
        );
        AgentLoopResult llmFailResult = failingLlmLoop.run("sess-llm-err", "sys", "실행");
        assertThat(llmFailResult.status()).isEqualTo(AgentLoopResult.Status.FAILED);
        assertThat(llmFailResult.message()).contains("CLI 프로세스 연결 끊김");
        assertThat(llmFailEvents).anyMatch(e -> e instanceof AgentEvent.TurnFailed);

        // 2) Listener 예외는 격리되어 루프가 정상 완료
        AgentLoop badListenerLoop = new AgentLoop(
                MockLlmClient.of(new ArrayList<>(), List.of(LlmResponse.endTurn("정상 완료"))),
                new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(),
                event -> {
                    throw new RuntimeException("UI 렌더링 버그");
                }
        );
        AgentLoopResult listenerResult = badListenerLoop.run("sess-listener-err", "sys", "안녕");
        assertThat(listenerResult.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);

        // 3) PreToolUse 훅이 null을 반환하면 fail-closed로 도구 실행 차단
        AtomicInteger toolCount = new AtomicInteger(0);
        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "bash", "실행", List.of("command"),
                args -> {
                    toolCount.incrementAndGet();
                    return ToolResult.ok("ran");
                }
        ));
        AgentLoop nullHookLoop = new AgentLoop(
                MockLlmClient.of(new ArrayList<>(), List.of(
                        LlmResponse.toolUse("실행", List.of(new ToolCall("c1", "bash", Map.of("command", "ls")))),
                        LlmResponse.endTurn("차단 확인")
                )),
                registry,
                HookRunner.of(List.of(new SimpleHook("null-hook", HookPoint.PRE_TOOL_USE, ctx -> null))),
                AgentLoopConfig.defaults(),
                AgentEventListener.noop()
        );
        AgentLoopResult nullHookResult = nullHookLoop.run("sess-null-hook", "sys", "실행");
        assertThat(nullHookResult.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(toolCount.get()).isZero();
    }

    @Test
    @DisplayName("경계 stopReason: 빈 TOOL_USE와 REFUSAL은 즉시 FAILED, maxTurns 초과는 NEEDS_USER_INPUT을 반환한다")
    void boundaryStopReasons_handledSafely() {
        // 빈 TOOL_USE → 즉시 FAILED (공회전 방지)
        AgentLoop emptyToolUseLoop = new AgentLoop(
                MockLlmClient.of(new ArrayList<>(), List.of(LlmResponse.toolUse("호출", List.of()))),
                new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), AgentEventListener.noop()
        );
        AgentLoopResult emptyResult = emptyToolUseLoop.run("sess-empty-tool", "sys", "해 줘");
        assertThat(emptyResult.status()).isEqualTo(AgentLoopResult.Status.FAILED);
        assertThat(emptyResult.turnsUsed()).isEqualTo(1);
        assertThat(emptyResult.message()).contains("호출할 도구가 비어 있습니다");

        // REFUSAL → 즉시 FAILED
        AgentLoop refusalLoop = new AgentLoop(
                MockLlmClient.of(new ArrayList<>(), List.of(LlmResponse.refusal("정책 위반 요청"))),
                new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), AgentEventListener.noop()
        );
        AgentLoopResult refusalResult = refusalLoop.run("sess-refusal", "sys", "위험한 일");
        assertThat(refusalResult.status()).isEqualTo(AgentLoopResult.Status.FAILED);
        assertThat(refusalResult.message()).contains("정책 위반 요청");

        // maxTurns 초과 → NEEDS_USER_INPUT
        ToolRegistry registry = new ToolRegistry().register(
                new SimpleTool("ping", "핑", List.of(), args -> ToolResult.ok("pong"))
        );
        AgentLoop maxTurnsLoop = new AgentLoop(
                req -> LlmResponse.toolUse("반복", List.of(new ToolCall("c", "ping", Map.of()))),
                registry, HookRunner.empty(),
                new AgentLoopConfig(2, 3, 6, 4096, 8192, 1), AgentEventListener.noop()
        );
        AgentLoopResult maxTurnsResult = maxTurnsLoop.run("sess-max-turns", "sys", "계속");
        assertThat(maxTurnsResult.status()).isEqualTo(AgentLoopResult.Status.NEEDS_USER_INPUT);
        assertThat(maxTurnsResult.turnsUsed()).isEqualTo(2);
    }

    @Test
    @DisplayName("취소 타이밍: 시작 전·LLM 응답 직후·다중 도구 실행 도중 어느 시점에 취소해도 남은 작업을 중단한다")
    void cancelTiming_stopsBeforeStartAfterLlmAndMidMultiTool() {
        // (a) 시작 전 취소 → SessionStart 훅·LLM 모두 미호출
        AtomicInteger startHookCalls = new AtomicInteger(0);
        AtomicInteger llmCalls = new AtomicInteger(0);
        AgentLoop preCancelLoop = new AgentLoop(
                req -> {
                    llmCalls.incrementAndGet();
                    return LlmResponse.endTurn("안 불려야 함");
                },
                new ToolRegistry(),
                HookRunner.of(List.of(new SimpleHook("start", HookPoint.SESSION_START, ctx -> {
                    startHookCalls.incrementAndGet();
                    return HookDecision.allow();
                }))),
                AgentLoopConfig.defaults(),
                AgentEventListener.noop()
        );
        AgentLoopResult preResult = preCancelLoop.run("sess-c1", "sys", "작업", new AtomicBoolean(true));
        assertThat(preResult.status()).isEqualTo(AgentLoopResult.Status.CANCELLED);
        assertThat(startHookCalls.get()).isZero();
        assertThat(llmCalls.get()).isZero();

        // (b) LLM 대기 중 취소 → 반환된 tool_use 실행 안 함
        AtomicBoolean midLlmCancel = new AtomicBoolean(false);
        AtomicInteger toolExecAfterLlm = new AtomicInteger(0);
        ToolRegistry reg1 = new ToolRegistry().register(new SimpleTool(
                "bash", "실행", List.of(), args -> {
                    toolExecAfterLlm.incrementAndGet();
                    return ToolResult.ok("ran");
                }
        ));
        AgentLoop midLlmLoop = new AgentLoop(
                req -> {
                    midLlmCancel.set(true);
                    return LlmResponse.toolUse("실행", List.of(new ToolCall("t1", "bash", Map.of())));
                },
                reg1, HookRunner.empty(), AgentLoopConfig.defaults(), AgentEventListener.noop()
        );
        AgentLoopResult midLlmResult = midLlmLoop.run("sess-c2", "sys", "작업", midLlmCancel);
        assertThat(midLlmResult.status()).isEqualTo(AgentLoopResult.Status.CANCELLED);
        assertThat(toolExecAfterLlm.get()).isZero();

        // (c) 다중 도구 실행 중 1번 도구에서 취소 → 2번 도구 미실행 + tool_result 2개 짝 유지
        AtomicBoolean midToolCancel = new AtomicBoolean(false);
        List<String> ranTools = new ArrayList<>();
        ToolRegistry reg2 = new ToolRegistry().register(new SimpleTool(
                "step", "단계", List.of("n"), args -> {
                    String n = args.get("n").toString();
                    ranTools.add(n);
                    midToolCancel.set(true);
                    return ToolResult.ok("done-" + n);
                }
        ));
        AgentLoop midToolLoop = new AgentLoop(
                MockLlmClient.of(new ArrayList<>(), List.of(
                        LlmResponse.toolUse("2단계", List.of(
                                new ToolCall("s1", "step", Map.of("n", "1")),
                                new ToolCall("s2", "step", Map.of("n", "2"))
                        ))
                )),
                reg2, HookRunner.empty(), AgentLoopConfig.defaults(), AgentEventListener.noop()
        );
        AgentLoopResult midToolResult = midToolLoop.run("sess-c3", "sys", "작업", midToolCancel);
        assertThat(midToolResult.status()).isEqualTo(AgentLoopResult.Status.CANCELLED);
        assertThat(ranTools).containsExactly("1");
        assertThat(midToolResult.transcript().stream().filter(m -> m.role() == MessageRole.TOOL_RESULT).toList())
                .extracting(ConversationMessage::toolCallId)
                .containsExactly("s1", "s2");
    }

    @Test
    @DisplayName("LLM 호출 도중 취소되어 LlmClient가 예외를 던지면 FAILED가 아니라 CANCELLED로 종료한다")
    void cancelDuringLlmCall_exceptionEndsAsCancelled() {
        AtomicBoolean cancel = new AtomicBoolean(false);
        List<AgentEvent> events = new ArrayList<>();
        AgentLoop loop = new AgentLoop(
                req -> {
                    cancel.set(true);
                    throw new IllegalStateException("CLAUDE CLI 실행이 사용자 요청으로 취소되었습니다.");
                },
                new ToolRegistry(), HookRunner.empty(), AgentLoopConfig.defaults(), events::add
        );

        AgentLoopResult result = loop.run("sess-cancel-err", "sys", "작업", cancel);

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.CANCELLED);
        assertThat(events).filteredOn(AgentEvent.TurnFailed.class::isInstance).hasSize(1);
    }

    @Test
    @DisplayName("ToolCall 인자에 JSON null 값({path: null})이 들어와도 NPE 없이 누락 파라미터 피드백을 모델에 돌려준다")
    void nullValueInToolCallArguments_returnsHelpfulFeedbackWithoutNpe() {
        Map<String, Object> nullArgs = new HashMap<>();
        nullArgs.put("path", null);
        List<LlmRequest> capturedRequests = new ArrayList<>();

        MockLlmClient mockLlm = MockLlmClient.of(capturedRequests, List.of(
                LlmResponse.toolUse("읽기", List.of(new ToolCall("c-null", "read_file", nullArgs))),
                LlmResponse.endTurn("경로를 확인하겠습니다.")
        ));

        ToolRegistry registry = new ToolRegistry().register(new SimpleTool(
                "read_file", "읽기", List.of("path"), args -> ToolResult.ok("ok")
        ));

        AgentLoop loop = new AgentLoop(
                mockLlm, registry, HookRunner.empty(), AgentLoopConfig.defaults(), AgentEventListener.noop()
        );

        AgentLoopResult result = loop.run("sess-null-arg", "sys", "파일 읽어 줘");

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        ConversationMessage toolResultMsg = capturedRequests.get(1).messages().stream()
                .filter(m -> m.role() == MessageRole.TOOL_RESULT)
                .findFirst()
                .orElseThrow();
        assertThat(toolResultMsg.isError()).isTrue();
        assertThat(toolResultMsg.content()).contains("필수 파라미터가 누락되었습니다: path");
    }

    @Test
    @DisplayName("runAsync는 실제로 Java 25 Virtual Thread 위에서 비동기 실행되어 타임아웃 내에 완료된다")
    void runAsync_executesOnActualVirtualThread() throws Exception {
        AtomicBoolean ranOnVirtualThread = new AtomicBoolean(false);
        LlmClient virtualCheckingClient = req -> {
            ranOnVirtualThread.set(Thread.currentThread().isVirtual());
            return LlmResponse.endTurn("비동기 완료");
        };

        AgentLoop loop = new AgentLoop(
                virtualCheckingClient, new ToolRegistry(), HookRunner.empty(),
                AgentLoopConfig.defaults(), AgentEventListener.noop()
        );

        AgentLoopResult result = loop.runAsync("sess-async", "sys", "안녕", new AtomicBoolean(false))
                .get(5, TimeUnit.SECONDS);

        assertThat(result.status()).isEqualTo(AgentLoopResult.Status.COMPLETED);
        assertThat(result.message()).isEqualTo("비동기 완료");
        assertThat(ranOnVirtualThread.get()).isTrue();
    }

    private record MockLlmClient(List<LlmRequest> capturedRequests, Queue<LlmResponse> responses) implements LlmClient {
        static MockLlmClient of(List<LlmRequest> capturedRequests, List<LlmResponse> responses) {
            return new MockLlmClient(capturedRequests, new ArrayDeque<>(responses));
        }

        @Override
        public LlmResponse complete(LlmRequest request) {
            capturedRequests.add(request);
            LlmResponse next = responses.poll();
            if (next == null) {
                throw new IllegalStateException("MockLlmClient에 준비된 응답이 모두 소진되었습니다.");
            }
            return next;
        }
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

    private record SimpleHook(
            String name,
            HookPoint point,
            java.util.function.Function<HookContext, HookDecision> evaluator
    ) implements Hook {
        @Override
        public HookDecision evaluate(HookContext context) {
            return evaluator.apply(context);
        }
    }
}
