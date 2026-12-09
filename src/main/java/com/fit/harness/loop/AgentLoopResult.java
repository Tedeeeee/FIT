package com.fit.harness.loop;

import com.fit.harness.llm.ConversationMessage;
import java.util.List;

public record AgentLoopResult(
        Status status,
        String message,
        List<ConversationMessage> transcript,
        int turnsUsed
) {
    public enum Status {
        COMPLETED,
        NEEDS_USER_INPUT,
        FAILED,
        CANCELLED
    }

    public AgentLoopResult {
        transcript = transcript == null ? List.of() : List.copyOf(transcript);
    }
}
