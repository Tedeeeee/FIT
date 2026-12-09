package com.fit.harness.hook;

/**
 * 훅 판정 결과.
 * Allow는 통과(필요 시 추가 컨텍스트 첨부), Block은 실행/종료 차단 및 사유 전달을 의미한다.
 */
public sealed interface HookDecision {

    record Allow(String additionalContext) implements HookDecision {}

    record Block(String reason) implements HookDecision {}

    static HookDecision allow() {
        return new Allow(null);
    }

    static HookDecision allowWithContext(String additionalContext) {
        return new Allow(additionalContext);
    }

    static HookDecision block(String reason) {
        return new Block(reason == null || reason.isBlank() ? "훅 정책에 의해 차단되었습니다." : reason);
    }
}
