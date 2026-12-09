package com.fit.harness.hook;

/**
 * 에이전트 루프의 정해진 시점에 결정론적으로 실행되는 훅 인터페이스.
 */
public interface Hook {

    String name();

    HookPoint point();

    HookDecision evaluate(HookContext context);
}
