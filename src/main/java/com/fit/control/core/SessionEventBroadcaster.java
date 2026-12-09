package com.fit.control.core;

import com.fit.control.model.SessionSnapshot;

/**
 * 세션 상태가 갱신될 때 외부 구독자(WebSocket 등)에게 최신 스냅샷을 알리는 인터페이스.
 */
@FunctionalInterface
public interface SessionEventBroadcaster {

    void broadcast(SessionSnapshot snapshot);

    static SessionEventBroadcaster noop() {
        return snapshot -> {};
    }
}
