package com.fit.harness.loop;

import com.fit.harness.event.AgentEvent;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.hook.HookContext;
import com.fit.harness.hook.HookDecision;
import com.fit.harness.hook.HookRunner;
import com.fit.harness.llm.ConversationMessage;
import com.fit.harness.llm.LlmClient;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.ToolCall;
import com.fit.harness.tool.ToolRegistry;
import com.fit.harness.tool.ToolResult;
import java.time.Instant;
import java.util.ArrayList;
import java.util.List;
import java.util.Optional;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import lombok.RequiredArgsConstructor;
import lombok.extern.slf4j.Slf4j;

/**
 * FIT 아래층 하네스 코어 루프.
 * - append-only 대화 목록을 유지해 프롬프트 캐시를 보존한다.
 * - stopReason(TOOL_USE, END_TURN, MAX_TOKENS, REFUSAL)을 명시적으로 분기한다.
 * - 4개 핵심 훅(SessionStart, PreToolUse, PostToolUse, Stop)을 fail-closed로 실행한다.
 * - 완료 게이트(Stop) 차단 상한 초과 시 무한 루프 대신 NeedsUserInput으로 에스컬레이션한다.
 * - LlmClient·Listener 예외를 격리해 관제실에 반드시 종료 이벤트가 전달되도록 보장한다.
 * - 취소 신호 이후 발생한 예외(예: 취소로 강제 종료된 CLI)는 FAILED가 아니라 CANCELLED로 종료한다.
 */
@Slf4j
@RequiredArgsConstructor
public class AgentLoop {

    private static final Executor VIRTUAL_EXECUTOR = Executors.newVirtualThreadPerTaskExecutor();

    private final LlmClient llmClient;
    private final ToolRegistry toolRegistry;
    private final HookRunner hookRunner;
    private final AgentLoopConfig config;
    private final AgentEventListener eventListener;

    public CompletableFuture<AgentLoopResult> runAsync(
            String sessionId,
            String systemPrompt,
            String userPrompt,
            AtomicBoolean cancelSignal
    ) {
        return CompletableFuture.supplyAsync(
                () -> run(sessionId, systemPrompt, userPrompt, cancelSignal),
                VIRTUAL_EXECUTOR
        );
    }

    public AgentLoopResult run(String sessionId, String systemPrompt, String userPrompt) {
        return run(sessionId, systemPrompt, userPrompt, new AtomicBoolean(false));
    }

    public AgentLoopResult run(
            String sessionId,
            String systemPrompt,
            String userPrompt,
            AtomicBoolean cancelSignal
    ) {
        RunState state = new RunState(sessionId, config.initialMaxTokens(), cancelSignal);
        try {
            return executeLoop(state, systemPrompt, userPrompt);
        } catch (RuntimeException e) {
            return failOnException(state, e);
        }
    }

    private AgentLoopResult failOnException(RunState state, RuntimeException e) {
        if (state.isCancelled()) {
            return fail(state, AgentLoopResult.Status.CANCELLED, "실행 중 사용자에 의해 취소되었습니다.");
        }
        String detail = e.getMessage() == null || e.getMessage().isBlank()
                ? e.getClass().getSimpleName()
                : e.getClass().getSimpleName() + ": " + e.getMessage();
        return fail(state, AgentLoopResult.Status.FAILED, "루프 실행 중 예기치 않은 오류가 발생했습니다: " + detail);
    }

    private AgentLoopResult executeLoop(RunState state, String systemPrompt, String userPrompt) {
        if (state.isCancelled()) {
            return fail(state, AgentLoopResult.Status.CANCELLED, "실행 시작 전 사용자에 의해 취소되었습니다.");
        }
        if (!hasText(userPrompt)) {
            return fail(state, AgentLoopResult.Status.FAILED, "사용자 프롬프트가 비어 있습니다.");
        }

        Optional<AgentLoopResult> startFailure = initializeSession(state, systemPrompt, userPrompt);
        if (startFailure.isPresent()) {
            return startFailure.get();
        }

        while (state.turnsUsed < config.maxTurns()) {
            if (state.isCancelled()) {
                return fail(state, AgentLoopResult.Status.CANCELLED, "사용자에 의해 취소되었습니다.");
            }

            LlmResponse response = requestNextTurn(state);
            if (state.isCancelled()) {
                return fail(state, AgentLoopResult.Status.CANCELLED, "모델 응답 수신 직후 사용자에 의해 취소되었습니다.");
            }

            Optional<AgentLoopResult> finished = dispatchResponse(state, response);
            if (finished.isPresent()) {
                return finished.get();
            }
        }

        return escalateToUser(state, "최대 턴 수(" + config.maxTurns() + ")를 초과해 사람 확인이 필요합니다.", state.turnsUsed);
    }

    private Optional<AgentLoopResult> initializeSession(RunState state, String systemPrompt, String userPrompt) {
        if (hasText(systemPrompt)) {
            state.messages.add(ConversationMessage.system(systemPrompt));
        }

        HookDecision startDecision = safeHookRunner().run(HookContext.sessionStart(state.sessionId));
        switch (startDecision) {
            case HookDecision.Block block -> {
                return Optional.of(fail(state, AgentLoopResult.Status.FAILED, "SessionStart 차단: " + block.reason()));
            }
            case HookDecision.Allow allow -> {
                if (hasText(allow.additionalContext())) {
                    state.messages.add(ConversationMessage.user(allow.additionalContext()));
                }
            }
        }

        state.messages.add(ConversationMessage.user(userPrompt));
        return Optional.empty();
    }

    private LlmResponse requestNextTurn(RunState state) {
        state.turnsUsed++;
        emit(new AgentEvent.TurnStarted(state.sessionId, state.turnsUsed, Instant.now()));
        LlmRequest request = new LlmRequest(state.sessionId, state.messages, toolRegistry.definitions(), state.maxTokens);
        LlmResponse response = llmClient.complete(request);
        if (response == null || response.stopReason() == null) {
            throw new IllegalStateException("LlmClient가 유효하지 않은 null 응답을 반환했습니다.");
        }
        return response;
    }

    private Optional<AgentLoopResult> dispatchResponse(RunState state, LlmResponse response) {
        return switch (response.stopReason()) {
            case TOOL_USE -> handleToolUse(state, response);
            case END_TURN -> handleEndTurn(state, response);
            case MAX_TOKENS -> handleMaxTokens(state);
            case REFUSAL -> Optional.of(
                    fail(state, AgentLoopResult.Status.FAILED, "모델이 요청을 거절했습니다: " + response.text())
            );
        };
    }

    private Optional<AgentLoopResult> handleToolUse(RunState state, LlmResponse response) {
        if (response.toolCalls().isEmpty()) {
            return Optional.of(fail(
                    state,
                    AgentLoopResult.Status.FAILED,
                    "모델이 TOOL_USE를 반환했으나 호출할 도구가 비어 있습니다."
            ));
        }

        state.consecutiveStopBlocks = 0;
        state.resetTokenRetry(config.initialMaxTokens());
        state.messages.add(ConversationMessage.assistant(response.text(), response.toolCalls()));

        boolean cancelledMidway = false;
        for (ToolCall toolCall : response.toolCalls()) {
            if (cancelledMidway || state.isCancelled()) {
                cancelledMidway = true;
                state.messages.add(ConversationMessage.toolResult(
                        toolCall.id(), "사용자 취소로 인해 도구 실행이 건너뛰어졌습니다.", true
                ));
                continue;
            }
            executeSingleTool(state, toolCall);
        }

        if (cancelledMidway) {
            return Optional.of(fail(state, AgentLoopResult.Status.CANCELLED, "도구 실행 중 사용자에 의해 취소되었습니다."));
        }
        return Optional.empty();
    }

    private void executeSingleTool(RunState state, ToolCall toolCall) {
        emit(new AgentEvent.ToolRequested(
                state.sessionId, toolCall.id(), toolCall.name(), toolCall.arguments(), Instant.now()
        ));

        HookDecision preDecision = safeHookRunner().run(HookContext.preToolUse(state.sessionId, toolCall));
        if (preDecision instanceof HookDecision.Block block) {
            emit(new AgentEvent.ToolBlocked(
                    state.sessionId, toolCall.id(), toolCall.name(), block.reason(), Instant.now()
            ));
            state.messages.add(ConversationMessage.toolResult(
                    toolCall.id(), "훅에 의해 실행이 차단되었습니다: " + block.reason(), true
            ));
            return;
        }

        long startNanos = System.nanoTime();
        ToolResult result = toolRegistry.execute(toolCall.name(), toolCall.arguments());
        long durationMs = (System.nanoTime() - startNanos) / 1_000_000L;

        emit(new AgentEvent.ToolExecuted(
                state.sessionId, toolCall.id(), toolCall.name(),
                result.output(), result.isError(), durationMs, Instant.now()
        ));

        ToolResult postProcessed = applyPostToolHook(state.sessionId, toolCall, result);
        state.messages.add(ConversationMessage.toolResult(
                toolCall.id(), postProcessed.output(), postProcessed.isError()
        ));
    }

    private ToolResult applyPostToolHook(String sessionId, ToolCall toolCall, ToolResult result) {
        HookDecision postDecision = safeHookRunner().run(HookContext.postToolUse(sessionId, toolCall, result));
        return switch (postDecision) {
            case HookDecision.Allow allow -> hasText(allow.additionalContext())
                    ? new ToolResult(result.output() + "\n[Hook 안내] " + allow.additionalContext(), result.isError())
                    : result;
            case HookDecision.Block block -> new ToolResult(
                    result.output() + "\n[PostToolUse 차단] " + block.reason(), true
            );
        };
    }

    private Optional<AgentLoopResult> handleEndTurn(RunState state, LlmResponse response) {
        state.resetTokenRetry(config.initialMaxTokens());
        state.messages.add(ConversationMessage.assistant(response.text(), List.of()));

        int attempt = state.consecutiveStopBlocks + 1;
        HookDecision stopDecision = safeHookRunner().run(HookContext.stop(state.sessionId, response.text(), attempt));

        return switch (stopDecision) {
            case HookDecision.Block block -> handleStopBlock(state, block, attempt);
            case HookDecision.Allow ignored -> {
                emit(new AgentEvent.TurnCompleted(state.sessionId, response.text(), state.turnsUsed, Instant.now()));
                yield Optional.of(new AgentLoopResult(
                        AgentLoopResult.Status.COMPLETED, response.text(), state.messages, state.turnsUsed
                ));
            }
        };
    }

    private Optional<AgentLoopResult> handleStopBlock(RunState state, HookDecision.Block block, int attempt) {
        state.consecutiveStopBlocks = attempt;
        state.totalStopBlocks++;

        if (state.consecutiveStopBlocks >= config.maxConsecutiveStopBlocks()) {
            String reason = "완료 게이트가 연속 " + state.consecutiveStopBlocks
                    + "회 차단되어 사람 확인이 필요합니다: " + block.reason();
            return Optional.of(escalateToUser(state, reason, state.consecutiveStopBlocks));
        }
        if (state.totalStopBlocks >= config.maxTotalStopBlocks()) {
            String reason = "완료 게이트가 누적 " + state.totalStopBlocks
                    + "회 차단되어 사람 확인이 필요합니다: " + block.reason();
            return Optional.of(escalateToUser(state, reason, state.totalStopBlocks));
        }

        state.messages.add(ConversationMessage.user(
                "[완료 게이트 실패 " + state.consecutiveStopBlocks + "/" + config.maxConsecutiveStopBlocks()
                        + "] 아직 끝낼 수 없습니다: " + block.reason()
        ));
        return Optional.empty();
    }

    private Optional<AgentLoopResult> handleMaxTokens(RunState state) {
        // 잘린 응답의 tool_use는 절대 실행하지 않고 이력에도 남기지 않는다.
        state.maxTokenRetries++;
        if (state.maxTokenRetries > config.maxTokenRetryLimit()) {
            String reason = "응답이 MAX_TOKENS로 반복 잘려 실행을 중단했습니다 (재시도 "
                    + config.maxTokenRetryLimit() + "회 초과).";
            return Optional.of(fail(state, AgentLoopResult.Status.FAILED, reason));
        }

        long doubled = (long) state.maxTokens * 2L;
        state.maxTokens = (int) Math.min(doubled, config.maxTokensCeiling());
        emit(new AgentEvent.TurnRetried(
                state.sessionId, state.turnsUsed, state.maxTokens, "MAX_TOKENS 응답 잘림으로 토큰 한도 상향 재시도", Instant.now()
        ));
        return Optional.empty();
    }

    private HookRunner safeHookRunner() {
        return hookRunner == null ? HookRunner.empty() : hookRunner;
    }

    private AgentLoopResult escalateToUser(RunState state, String reason, int attemptCount) {
        emit(new AgentEvent.NeedsUserInput(state.sessionId, reason, attemptCount, Instant.now()));
        return new AgentLoopResult(AgentLoopResult.Status.NEEDS_USER_INPUT, reason, state.messages, state.turnsUsed);
    }

    private AgentLoopResult fail(RunState state, AgentLoopResult.Status status, String reason) {
        emit(new AgentEvent.TurnFailed(state.sessionId, reason, Instant.now()));
        return new AgentLoopResult(status, reason, state.messages, state.turnsUsed);
    }

    private void emit(AgentEvent event) {
        if (eventListener == null) {
            return;
        }
        try {
            eventListener.onEvent(event);
        } catch (RuntimeException e) {
            log.warn("AgentEventListener 처리 중 예외를 격리했습니다 (sessionId={}, event={}): {}",
                    event.sessionId(), event.getClass().getSimpleName(), e.getMessage());
        }
    }

    private static boolean hasText(String text) {
        return text != null && !text.isBlank();
    }

    private static final class RunState {
        final String sessionId;
        final List<ConversationMessage> messages = new ArrayList<>();
        final AtomicBoolean cancelSignal;
        int maxTokens;
        int consecutiveStopBlocks;
        int totalStopBlocks;
        int maxTokenRetries;
        int turnsUsed;

        RunState(String sessionId, int initialMaxTokens, AtomicBoolean cancelSignal) {
            this.sessionId = sessionId;
            this.maxTokens = initialMaxTokens;
            this.cancelSignal = cancelSignal == null ? new AtomicBoolean(false) : cancelSignal;
        }

        boolean isCancelled() {
            return cancelSignal.get();
        }

        void resetTokenRetry(int initialMaxTokens) {
            this.maxTokenRetries = 0;
            this.maxTokens = initialMaxTokens;
        }
    }
}
