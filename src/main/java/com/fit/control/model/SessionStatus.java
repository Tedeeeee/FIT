package com.fit.control.model;

/**
 * FIT 위층 관제실의 세션 상태 모델.
 * 우선순위(priority)가 낮을수록 사이드바 상단에 노출된다 (Needs You 최우선).
 */
public enum SessionStatus {
    NEEDS_YOU(0),
    WORKING(1),
    FAILED(2),
    UNREAD(3),
    DONE(4),
    CANCELLED(5);

    private final int priority;

    SessionStatus(int priority) {
        this.priority = priority;
    }

    public int priority() {
        return priority;
    }

    public boolean isTerminal() {
        return this == DONE || this == UNREAD || this == FAILED || this == CANCELLED;
    }
}
