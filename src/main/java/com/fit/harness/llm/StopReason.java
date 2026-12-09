package com.fit.harness.llm;

/**
 * 모델이 응답을 멈춘 이유.
 * 하네스 루프는 응답 본문이 아니라 stopReason에 따라 다음 행동을 결정한다.
 */
public enum StopReason {
    /** 도구를 호출하려는 요청서를 정상적으로 작성 완료 */
    TOOL_USE,
    /** 모델이 작업을 끝냈다고 판단해 요청서 없이 종료 */
    END_TURN,
    /** 출력 토큰 한도에 걸려 중간에 잘림 (잘린 tool_use는 절대 실행하면 안 됨) */
    MAX_TOKENS,
    /** 안전 정책 등으로 모델이 요청을 거절 */
    REFUSAL
}
