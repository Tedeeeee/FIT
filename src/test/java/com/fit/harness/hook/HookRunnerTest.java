package com.fit.harness.hook;

import static org.assertj.core.api.Assertions.assertThat;

import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import org.junit.jupiter.api.DisplayName;
import org.junit.jupiter.api.Test;

/**
 * HookRunner의 시점 필터링, Block 단락(short-circuit), 컨텍스트 결합, fail-closed 보안 정책을 검증한다.
 */
@DisplayName("훅 실행기(HookRunner) 단위 테스트")
class HookRunnerTest {

    @Test
    @DisplayName("다른 시점의 훅은 무시하고 일치하는 시점의 Allow 컨텍스트만 순서대로 결합한다")
    void filtersByHookPointAndJoinsAllowContextsInOrder() {
        HookRunner runner = HookRunner.of(List.of(
                new TestHook("other-point", HookPoint.STOP, ctx -> HookDecision.block("무시되어야 함")),
                new TestHook("first", HookPoint.PRE_TOOL_USE, ctx -> HookDecision.allowWithContext("안내 1")),
                new TestHook("empty", HookPoint.PRE_TOOL_USE, ctx -> HookDecision.allow()),
                new TestHook("second", HookPoint.PRE_TOOL_USE, ctx -> HookDecision.allowWithContext("안내 2"))
        ));

        HookDecision decision = runner.run(HookContext.preToolUse("sess-1", null));

        assertThat(decision).isEqualTo(new HookDecision.Allow("안내 1\n안내 2"));
    }

    @Test
    @DisplayName("앞선 훅이 Block을 반환하면 즉시 중단(short-circuit)해 뒤 훅을 호출하지 않는다")
    void shortCircuitsOnFirstBlock() {
        AtomicInteger secondHookCalls = new AtomicInteger(0);
        HookRunner runner = HookRunner.of(List.of(
                new TestHook("blocker", HookPoint.PRE_TOOL_USE, ctx -> HookDecision.block("차단 사유")),
                new TestHook("after-blocker", HookPoint.PRE_TOOL_USE, ctx -> {
                    secondHookCalls.incrementAndGet();
                    return HookDecision.allow();
                })
        ));

        HookDecision decision = runner.run(HookContext.preToolUse("sess-1", null));

        assertThat(decision).isEqualTo(new HookDecision.Block("차단 사유"));
        assertThat(secondHookCalls.get()).isZero();
    }

    @Test
    @DisplayName("훅이 null을 반환하면 보안 fail-closed 원칙에 따라 Block으로 처리한다")
    void failsClosedWhenHookReturnsNull() {
        HookRunner runner = HookRunner.of(List.of(
                new TestHook("buggy-null-hook", HookPoint.PRE_TOOL_USE, ctx -> null)
        ));

        HookDecision decision = runner.run(HookContext.preToolUse("sess-1", null));

        assertThat(decision).isInstanceOf(HookDecision.Block.class);
        assertThat(((HookDecision.Block) decision).reason()).contains("buggy-null-hook").contains("null");
    }

    @Test
    @DisplayName("훅 실행 중 예외가 발생하면 보안 fail-closed 원칙에 따라 Block으로 처리한다")
    void failsClosedWhenHookThrowsException() {
        HookRunner runner = HookRunner.of(List.of(
                new TestHook("exploding-hook", HookPoint.PRE_TOOL_USE, ctx -> {
                    throw new IllegalStateException("규칙 파일 파싱 실패");
                })
        ));

        HookDecision decision = runner.run(HookContext.preToolUse("sess-1", null));

        assertThat(decision).isInstanceOf(HookDecision.Block.class);
        assertThat(((HookDecision.Block) decision).reason())
                .contains("exploding-hook")
                .contains("IllegalStateException")
                .contains("규칙 파일 파싱 실패");
    }

    private record TestHook(
            String name,
            HookPoint point,
            java.util.function.Function<HookContext, HookDecision> handler
    ) implements Hook {
        @Override
        public HookDecision evaluate(HookContext context) {
            return handler.apply(context);
        }
    }
}
