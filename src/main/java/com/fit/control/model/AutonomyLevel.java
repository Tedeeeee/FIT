package com.fit.control.model;

/**
 * 자율성 슬라이더: 작업 위험도에 따라 에이전트 실행 수위를 조절한다.
 */
public enum AutonomyLevel {
    /** 계획·제안 위주, 민감 작업마다 사람 확인 */
    MANUAL,
    /** 안전한 읽기·테스트는 자동, 위험/외부 작업은 승인 */
    ASSISTED,
    /** 목표 완료까지 자율 실행 (완료 게이트 차단 초과 시에만 에스컬레이션) */
    AUTO
}
