package com.fit.control.adapter;

import com.fit.control.model.AutonomyLevel;
import com.fit.harness.event.AgentEventListener;
import com.fit.harness.loop.AgentLoopResult;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * 관제실 코어가 다양한 에이전트(FIT 자체 하네스, Claude Code, Antigravity 등)를
 * 동일한 방식으로 실행하고 상태 이벤트를 받기 위한 공통 어댑터 인터페이스.
 */
public interface AgentAdapter {

    String id();

    String displayName();

    String description();

    AgentLoopResult execute(
            String sessionId,
            String prompt,
            AutonomyLevel autonomyLevel,
            AgentEventListener listener,
            AtomicBoolean cancelSignal
    );
}
