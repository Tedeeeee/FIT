package com.fit.harness.hook;

import java.util.ArrayList;
import java.util.List;
import java.util.Objects;
import lombok.RequiredArgsConstructor;

/**
 * 등록된 훅을 시점별로 순차 실행한다.
 * - 하나라도 Block을 반환하면 즉시 중단(short-circuit)하고 차단 사유를 돌려준다.
 * - 훅이 null을 반환하거나 예외를 던지면 보안상 fail-closed 원칙에 따라 Block으로 처리한다.
 */
@RequiredArgsConstructor
public class HookRunner {

    private final List<Hook> hooks;

    public static HookRunner empty() {
        return new HookRunner(List.of());
    }

    public static HookRunner of(List<Hook> hooks) {
        return new HookRunner(hooks == null ? List.of() : List.copyOf(hooks));
    }

    public HookDecision run(HookContext context) {
        Objects.requireNonNull(context, "context must not be null");
        if (hooks == null || hooks.isEmpty()) {
            return HookDecision.allow();
        }

        List<String> contexts = new ArrayList<>();
        for (Hook hook : List.copyOf(hooks)) {
            if (hook == null || hook.point() != context.point()) {
                continue;
            }
            HookDecision decision = evaluateSafely(hook, context);
            switch (decision) {
                case HookDecision.Block block -> {
                    return block;
                }
                case HookDecision.Allow allow -> {
                    if (allow.additionalContext() != null && !allow.additionalContext().isBlank()) {
                        contexts.add(allow.additionalContext());
                    }
                }
            }
        }

        return contexts.isEmpty()
                ? HookDecision.allow()
                : HookDecision.allowWithContext(String.join("\n", contexts));
    }

    private HookDecision evaluateSafely(Hook hook, HookContext context) {
        try {
            HookDecision decision = hook.evaluate(context);
            if (decision == null) {
                return HookDecision.block("훅 '" + hook.name() + "'이(가) null 결정을 반환하여 안전을 위해 차단되었습니다.");
            }
            return decision;
        } catch (RuntimeException e) {
            String detail = e.getMessage() == null || e.getMessage().isBlank()
                    ? e.getClass().getSimpleName()
                    : e.getClass().getSimpleName() + ": " + e.getMessage();
            return HookDecision.block("훅 '" + hook.name() + "' 실행 중 오류가 발생하여 안전을 위해 차단되었습니다: " + detail);
        }
    }
}
