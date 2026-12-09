package com.fit.harness.llm;

/**
 * 모델 호출 추상화 인터페이스.
 * 테스트용 Mock, 구독 CLI 어댑터(claude/agy/codex), 향후 직접 API 구현을 교체할 수 있다.
 */
public interface LlmClient {

    LlmResponse complete(LlmRequest request);
}
