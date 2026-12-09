package com.fit.harness.cli;

import com.fit.harness.llm.ConversationMessage;
import com.fit.harness.llm.LlmClient;
import com.fit.harness.llm.LlmRequest;
import com.fit.harness.llm.LlmResponse;
import com.fit.harness.llm.ToolCall;
import java.util.List;
import lombok.RequiredArgsConstructor;

/**
 * 로컬 구독 CLI(claude / agy)를 FIT의 LlmClient 인터페이스로 연결하는 텍스트 응답 어댑터.
 * 추가 API 과금 없이 구독 CLI로 요약·분류·단일 응답 턴을 위임할 때 사용하며,
 * toolCalls/toolResult 이력을 프롬프트에 보존해 맥락 유실을 방지한다.
 * (현재는 구조화된 tool_use 응답 대신 텍스트 응답을 반환한다.)
 */
@RequiredArgsConstructor
public class CliLlmClient implements LlmClient {

    private final CliProcessRunner processRunner;

    @Override
    public LlmResponse complete(LlmRequest request) {
        String formattedPrompt = formatMessages(request);
        CliExecutionResult result = processRunner.executePrompt(formattedPrompt);
        if (!result.success()) {
            throw new IllegalStateException(
                    result.errorMessage() != null
                            ? result.errorMessage()
                            : result.vendor() + " CLI 호출 실패 (exitCode=" + result.exitCode() + ")"
            );
        }
        return new LlmResponse(result.stopReason(), result.responseText().trim(), List.of());
    }

    String formatMessages(LlmRequest request) {
        StringBuilder sb = new StringBuilder();
        for (ConversationMessage message : request.messages()) {
            appendMessageHeader(sb, message);
            if (message.content() != null && !message.content().isBlank()) {
                sb.append(message.content()).append("\n");
            }
            for (ToolCall call : message.toolCalls()) {
                sb.append("[TOOL_CALL id=").append(call.id())
                        .append(" name=").append(call.name())
                        .append(" args=").append(call.arguments()).append("]\n");
            }
            sb.append("\n");
        }
        return sb.toString().trim();
    }

    private void appendMessageHeader(StringBuilder sb, ConversationMessage message) {
        sb.append("[").append(message.role());
        if (message.toolCallId() != null) {
            sb.append(" callId=").append(message.toolCallId());
        }
        if (message.isError()) {
            sb.append(" ERROR");
        }
        sb.append("]\n");
    }
}
