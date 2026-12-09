package com.fit.harness.loop;

public record AgentLoopConfig(
        int maxTurns,
        int maxConsecutiveStopBlocks,
        int maxTotalStopBlocks,
        int initialMaxTokens,
        int maxTokensCeiling,
        int maxTokenRetryLimit
) {
    public AgentLoopConfig {
        if (maxTurns <= 0) {
            throw new IllegalArgumentException("maxTurns must be positive");
        }
        if (maxConsecutiveStopBlocks <= 0) {
            throw new IllegalArgumentException("maxConsecutiveStopBlocks must be positive");
        }
        if (maxTotalStopBlocks < maxConsecutiveStopBlocks) {
            throw new IllegalArgumentException("maxTotalStopBlocks must be >= maxConsecutiveStopBlocks");
        }
        if (initialMaxTokens <= 0) {
            throw new IllegalArgumentException("initialMaxTokens must be positive");
        }
        if (maxTokensCeiling < initialMaxTokens) {
            throw new IllegalArgumentException("maxTokensCeiling must be >= initialMaxTokens");
        }
        if (maxTokenRetryLimit < 0) {
            throw new IllegalArgumentException("maxTokenRetryLimit must be >= 0");
        }
    }

    public static AgentLoopConfig defaults() {
        return new AgentLoopConfig(20, 3, 6, 4096, 32768, 2);
    }
}
