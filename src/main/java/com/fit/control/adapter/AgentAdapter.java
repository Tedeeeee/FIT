package com.fit.control.adapter;

import com.fit.control.model.AutonomyLevel;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.loop.AgentLoopResult;
import java.util.List;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * 관제실 코어가 다양한 에이전트(FIT 자체 하네스, Claude Code, Antigravity 등)를
 * 동일한 방식으로 실행하고 상태 이벤트를 받기 위한 공통 어댑터 인터페이스.
 * - models()가 비어 있으면 모델 선택을 지원하지 않는 어댑터다.
 * - defaultModel()이 null이면 실행 도구(CLI)의 자체 기본 모델을 쓴다.
 */
public interface AgentAdapter {

    String id();

    String displayName();

    String description();

    default List<String> models() {
        return List.of();
    }

    default String defaultModel() {
        return null;
    }

    /**
     * @param model SessionManager가 검증·확정한 모델 (null이면 어댑터 기본 동작)
     */
    AgentLoopResult execute(
            String sessionId,
            String prompt,
            String model,
            AutonomyLevel autonomyLevel,
            AgentEventListener listener,
            AtomicBoolean cancelSignal
    );
}
