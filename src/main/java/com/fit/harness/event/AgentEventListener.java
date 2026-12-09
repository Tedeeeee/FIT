package com.fit.harness.event;

@FunctionalInterface
public interface AgentEventListener {

    void onEvent(AgentEvent event);

    static AgentEventListener noop() {
        return event -> {};
    }
}
