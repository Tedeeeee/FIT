package com.fit.harness.hook;

/**
 * FIT 아래층 하네스의 최소 핵심 훅 시점 4가지.
 */
public enum HookPoint {
    SESSION_START,
    PRE_TOOL_USE,
    POST_TOOL_USE,
    STOP
}
