//! 관제실이 UI·API로 주고받는 값들. JSON 필드 이름과 값은 Java 버전과 같게 유지한다.

use serde::{Deserialize, Serialize};

use super::guard::PermissionMode;
use crate::harness::event::{Timestamp, TokenUsage};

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

/// 세션이 일하는 곳.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkspaceKind {
    /// 프로젝트 원본 폴더에서 바로 (지금 체크아웃된 브랜치). 단일 세션 기본.
    Original,
    /// 세션 전용 작업 폴더 (git worktree, 브랜치 `fit/<세션ID>`). 오케스트레이션은 늘 이것.
    /// 이 필드가 없던 옛 저장 기록은 모두 작업 폴더 세션이었다.
    #[default]
    Worktree,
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
    /// 세션 권한 모드 (ADR-0012). 안전장치 hook이 저장된 기록에서 명령마다 읽는다. 없던 옛 기록은 기본(편집 허용).
    #[serde(default)]
    pub permission_mode: PermissionMode,
    pub attention_reason: Option<String>,
    pub final_message: Option<String>,
    pub should_notify: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub logs: Vec<SessionLogEntry>,
    /// 원본 폴더에서 바로인지, 세션 전용 작업 폴더인지
    #[serde(default)]
    pub workspace: WorkspaceKind,
    /// CLI가 일하는 폴더 (터미널 세션이 시작한 뒤 채워진다)
    #[serde(default)]
    pub workspace_path: Option<String>,
    /// 일하는 브랜치 (원본이면 그때 체크아웃된 브랜치, 작업 폴더면 `fit/<세션ID>`)
    #[serde(default)]
    pub branch: Option<String>,
    /// 시작할 때의 커밋. 원본 세션의 "바뀐 것"은 이 커밋과 비교한다.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// CLI 쪽 대화 ID (hook으로 알게 된다). 이어 가기는 이 대화를 연다.
    #[serde(default)]
    pub conversation_id: Option<String>,
    /// 터미널(어댑터 실행)이 아직 살아 있는지. 답을 끝내고 다음 지시를 기다리는 터미널도 true.
    /// 저장 기록에서 다시 불러온 세션은 늘 false (FIT와 함께 꺼졌다).
    #[serde(default)]
    pub running: bool,
    /// 사람이 닫지 않은 세션 ([ADR-0013](../../docs/adr/0013-tray-and-open-sessions.md)). 사이드바는 열린 세션을 남긴다.
    /// - 만들 때·이어 갈 때 true, 사람이 종료(닫기)하거나 CLI가 스스로 정상 종료하면 false.
    /// - FIT와 함께 꺼지거나 CLI가 비정상으로 꺼져도 그대로라, 다시 켜도 남아 이어 갈 수 있다.
    /// - 이 값이 없는 옛 기록은 false.
    #[serde(default)]
    pub open: bool,
    /// 에이전트가 이 세션에서 돌린 테스트 (세션 카드의 테스트 결과).
    #[serde(default)]
    pub tests: TestReport,
    /// 사람 확인이 필요해서 실행하지 않고 돌려보낸 명령·질문 (사람을 기다리지 않는 세션만, 5-3).
    #[serde(default)]
    pub deferred: Vec<DeferredCall>,
    /// 마지막 활동 시각: 에이전트 이벤트(hook)가 온 때, 또는 턴이 열린 동안 대화 기록이 늘어난 때.
    /// 사람의 동작(읽음·종료·이어 가기)은 활동이 아니다. 아직 활동이 없으면 None.
    #[serde(default)]
    pub last_activity_at: Option<Timestamp>,
    /// CLI 대화 기록에서 센 토큰 합계 (`usage_parts`를 더한 것). 센 적이 없으면 None.
    #[serde(default)]
    pub usage: Option<TokenUsage>,
    /// 대화 기록 파일마다 센 토큰. 같은 파일을 다시 세면 바꿔 넣어 두 번 더하지 않는다
    /// (FIT를 다시 켜고 이어 가면 같은 파일을 처음부터 다시 센다). 화면은 `usage`만 보면 된다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usage_parts: Vec<TranscriptUsage>,
}

/// 대화 기록 파일 하나에서 센 토큰.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptUsage {
    pub transcript: String,
    pub usage: TokenUsage,
}

/// 대화 기록 파일마다 센 토큰을 더한다. 하나도 없으면 None.
pub fn total_usage(parts: &[TranscriptUsage]) -> Option<TokenUsage> {
    parts.iter().map(|p| p.usage).reduce(|mut total, u| {
        total += u;
        total
    })
}

/// 실행하지 않고 돌려보낸 도구 호출 하나 ("미룬 명령").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeferredCall {
    /// 도구 이름 (`Bash`, `AskUserQuestion` …)
    pub tool: String,
    /// 명령·질문 (길면 줄임)
    pub detail: String,
    /// 사람 확인이 필요했던 이유
    pub reason: String,
    pub at: Timestamp,
}

/// 에이전트가 세션에서 돌린 테스트 요약. FIT가 테스트를 따로 돌리지 않고, 에이전트가 돌린 명령을 기록만 한다.
/// - `last`가 없으면 테스트를 안 돌렸다. `edited_after`면 마지막 테스트 뒤에(안 돌렸으면 처음부터) 파일을 고쳤다.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestReport {
    pub last: Option<TestRecord>,
    /// 이 세션에서 테스트 명령을 돌린 횟수
    pub runs: u32,
    pub edited_after: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TestRecord {
    /// 돌린 명령 (첫 줄, 길면 줄임)
    pub command: String,
    /// 통과 true, 실패 false, 모름 None (`cargo test | tail -5`처럼 출력을 잘라 봐서 종료 코드도 실패·통과 표시도 없을 때)
    pub passed: Option<bool>,
    pub at: Timestamp,
}
