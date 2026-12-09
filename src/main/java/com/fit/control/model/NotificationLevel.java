package com.fit.control.model;

/**
 * 알림 피로 방지를 위한 세션별 알림 수준.
 */
public enum NotificationLevel {
    /** 완료, 에러, 확인 필요 모두 알림 */
    ALL,
    /** 실패(FAILED)와 확인 필요(NEEDS_REVIEW)만 알림 */
    ERRORS_AND_APPROVALS,
    /** 사람 결정이 반드시 필요한 NEEDS_REVIEW(확인 필요)만 알림 */
    NEEDS_REVIEW_ONLY
}
