//! 관제실이 UI·API로 주고받는 값들. JSON 필드 이름과 값은 Java 버전과 같게 유지한다.

use serde::{Deserialize, Serialize};

use crate::harness::event::Timestamp;

/// 세션 상태. priority가 낮을수록 사이드바 위쪽에 놓인다 (확인 필요가 맨 위).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionStatus {
    NeedsReview,
    Working,
    Failed,
    Unread,
    Done,
    Cancelled,
}

impl SessionStatus {
    pub fn priority(self) -> u8 {
        match self {
            Self::NeedsReview => 0,
            Self::Working => 1,
            Self::Failed => 2,
            Self::Unread => 3,
            Self::Done => 4,
            Self::Cancelled => 5,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Unread | Self::Failed | Self::Cancelled
        )
    }
}

/// 자율성 수준: 작업 위험도에 따라 에이전트 실행 수위를 조절한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutonomyLevel {
    /// 계획·제안 위주, 민감 작업마다 사람 확인
    Manual,
    /// 안전한 읽기·테스트는 자동, 위험/외부 작업은 승인
    Assisted,
    /// 목표 완료까지 자율 실행 (완료 게이트 차단 초과 시에만 확인 필요)
    Auto,
}

/// 알림 피로를 줄이기 위한 세션별 알림 수준.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NotificationLevel {
    /// 완료·실패·확인 필요 모두 알림
    All,
    /// 실패와 확인 필요만 알림
    ErrorsAndApprovals,
    /// 확인 필요만 알림
    NeedsReviewOnly,
}

/// 관제실 타임라인에 보이는 이벤트 한 줄.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLogEntry {
    pub event_type: String,
    pub summary: String,
    pub is_error: bool,
    pub timestamp: Timestamp,
}

/// UI·API로 내보내는 세션 상태 스냅샷. model이 None이면 CLI 자체 기본 모델로 실행된 세션이다.
/// 세션 기록 파일(`control::session_store`)에도 이 모양 그대로 저장한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub id: String,
    pub title: String,
    pub adapter_id: String,
    /// 세션을 띄운 프로젝트 (터미널 세션). 프로젝트와 상관없는 어댑터면 None.
    pub project_id: Option<String>,
    pub model: Option<String>,
    pub prompt: String,
    pub status: SessionStatus,
    pub autonomy_level: AutonomyLevel,
    pub notification_level: NotificationLevel,
    pub attention_reason: Option<String>,
    pub final_message: Option<String>,
    pub should_notify: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub logs: Vec<SessionLogEntry>,
}
