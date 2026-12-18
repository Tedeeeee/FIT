//! 멀티 에이전트 흐름: 계획 → 계획 검토 → Gate 1(사람) → 작업자 여럿(끝나는 대로 합치기) → 결과 검토 → Gate 2(사람).
//! 설계: [ADR-0009](../../docs/adr/0009-orchestration-dag.md).
//! - 역할마다 어떤 AI(어댑터)·모델을 쓸지는 사람이 고른다. 이 모듈은 특정 CLI를 가정하지 않는다.
//!   작업자도 작업마다 따로 고르고, 계획 검토·결과 검토는 "없음"(None)도 된다.
//! - 모든 단계는 보통 터미널 세션이다 (작업 폴더 격리·안전장치·상태 읽기가 그대로 적용, 사람이 중간에 끼어들 수 있음).
//! - 계획은 리더(계획 담당)가 자기 작업 폴더의 `.fit/plan.json`에 쓴다. 작업마다 짧은 담당 이름(`role`)도 붙인다.
//!   검토 의견은 검토 세션의 마지막 답변을 쓴다.
//! - 흐름을 시작할 때 오케스트레이션 워크트리(`fit/<흐름 ID>`)를 만들어 끝날 때까지 둔다. 작업자는 각자 워크트리에서
//!   동시에 일하고, **턴이 끝난 작업부터 바로** 그 결과를 오케스트레이션 워크트리에 합친다. 사람이 이 폴더에서 고친 것도 같이 들어간다.
//! - 작업마다 상태([`TaskState`])가 있다. 실패·충돌한 작업은 그 작업만 멈추고 나머지는 계속한다. 사람이 그 작업만
//!   다시 하거나([`FlowManager::retry_task`], 지금 오케스트레이션 워크트리 위에서 새 세션) 뺄 수 있다([`FlowManager::skip_task`]).
//!   모든 작업이 합쳐지거나 빠지면 결과 검토 → Gate 2로 간다.
//! - 작업이 멈추면(실패·충돌) 리더에게 상황을 보내 조언을 받는다 (5-4). 리더는 `.fit/advice.json`에 다시 하기·빼기·기다리기 중
//!   하나와 사람에게 할 말을 쓰고, FIT는 그것을 작업에 붙여 보여 주기만 한다 (정하는 것은 사람, [`TaskAdvice`]).
//! - 세션의 "턴이 끝났다"는 상태가 안 읽음/완료인 것으로 본다. 다시 시킨 뒤에는 끝난 턴 수가 늘어야 끝난 것으로 본다.
//! - 기준 브랜치(`main` 등)에 합치는 것은 Gate 2에서 사람이 고를 때만 한다.
//! - 흐름 기록은 바뀔 때마다 `<데이터 폴더>/flows/<흐름 ID>.json`에 남기고, FIT를 다시 켜면 읽어 들인다 ([`FlowManager::restore`]).
//!   사람 차례(Gate 1·2)는 그대로 이어서 정할 수 있다. AI가 돌던 단계는 FIT가 꺼질 때 세션도 꺼졌으므로
//!   검토 중이었으면 검토 없이 사람 차례로 넘기고, 계획 중이었으면 흐름을 종료한다. 작업 중이던 흐름은 살려 두고
//!   합친 작업은 그대로, 꺼진 작업자의 작업만 멈춘 작업으로 둔다 (사람이 다시 하거나 뺀다).
//! - 단계·작업 상태를 바꿀 때마다 흐름 사건([`FlowEvent`])을 기록에 남기고, 참여 세션의 핵심 기록과 합쳐
//!   시간순 통합 타임라인으로 내준다 ([`FlowManager::timeline`]).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{DeferredCall, SessionSnapshot, SessionStatus, WorkspaceKind};
use super::projects::ProjectRegistry;
use super::session_manager::{NewSession, SessionManager};
use super::terminal::TerminalRegistry;
use super::worktree::{ChangedFile, MergeOutcome, Worktree, WorktreeManager, validate_session_id};
use super::worktree_service::{DIFF_LIMIT, FileChange, WorktreeDiff};
use crate::harness::event::{Timestamp, TokenUsage};

/// 리더가 계획을 쓰는 파일 (리더 작업 폴더 기준).
pub const PLAN_FILE: &str = ".fit/plan.json";
/// 리더가 멈춘 작업에 대한 조언을 쓰는 파일 (리더 작업 폴더 기준, 5-4).
pub const ADVICE_FILE: &str = ".fit/advice.json";
/// 작업자가 끝낼 때 복기(판단·의도·확인할 곳)를 남기는 파일 (작업자 작업 폴더 기준, ADR-0010). 커밋에서는 뺀다.
pub const REPORT_FILE: &str = ".fit/report.json";
/// 복기의 판단·확인할 곳 개수 상한
const REPORT_ITEMS_MAX: usize = 5;
/// 복기의 파일별 의도 개수 상한
const REPORT_INTENTS_MAX: usize = 30;
/// 복기 글 하나의 길이 상한 (글자)
const REPORT_TEXT_MAX: usize = 300;
/// 리더 조언 글 길이 상한.
const ADVICE_NOTE_MAX: usize = 600;
/// 계획을 세우는 세션의 역할 이름. 나중에 진행 관리(Supervisor)까지 맡을 자리라 "리더"라고 부른다.
const LEADER: &str = "리더";
/// 계획 검토 담당의 역할 이름
const PLAN_REVIEW: &str = "계획 검토";
/// 결과 검토 담당의 역할 이름
const RESULT_REVIEW: &str = "결과 검토";
/// 흐름 사건에서 사람이 한 일(시작·Gate 결정·다시 하기·빼기·종료)의 주체
const HUMAN: &str = "사람";
/// 흐름 사건에서 FIT가 스스로 한 일의 주체
const FIT: &str = "FIT";
/// 계획 파일을 못 읽었을 때 리더에게 다시 쓰라고 하는 횟수.
const PLAN_RETRIES: u32 = 2;
/// 다시 시킨 뒤 새 턴이 시작되길 기다리는 시간.
const ASK_TIMEOUT: Duration = Duration::from_secs(30);
/// 담당 이름 길이 상한 (사이드바 한 줄에 들어가게).
const ROLE_MAX: usize = 16;
/// 한 흐름의 작업 수 상한.
pub const MAX_TASKS: usize = 6;

/// 역할을 맡을 AI: 어댑터 ID와 모델 (None이면 어댑터 기본 모델).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentChoice {
    pub adapter_id: String,
    #[serde(default)]
    pub model: Option<String>,
}

/// 흐름 시작 요청.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewFlow {
    pub goal: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub planner: AgentChoice,
    /// None이면 계획 검토 없이 Gate 1로.
    #[serde(default)]
    pub plan_reviewer: Option<AgentChoice>,
    /// None이면 결과 검토 없이 Gate 2로.
    #[serde(default)]
    pub result_reviewer: Option<AgentChoice>,
}

/// 계획의 작업 하나.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanTask {
    /// 작업 ID (`t1`…). 화면·API가 작업을 가리킬 때 쓴다. 비었거나 겹치면 FIT가 붙인다 ([`assign_ids`]).
    #[serde(default)]
    pub id: String,
    pub title: String,
    /// 화면에 보일 짧은 담당 이름 (예: "검색 담당"). 리더가 붙이고, 비어 있으면 승인할 때 채운다.
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub done_when: String,
    /// 먼저 끝나야 하는 작업 ID. 그 작업들이 모두 합쳐진 뒤에, 합친 결과 위에서 시작한다 (5-2).
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// 리더가 쓴 계획.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    #[serde(default)]
    pub summary: String,
    pub tasks: Vec<PlanTask>,
}

/// Gate 1 승인 시 사람이 확정한 작업 (작업마다 맡을 AI 포함).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovedTask {
    #[serde(flatten)]
    pub task: PlanTask,
    pub agent: AgentChoice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FlowStage {
    Planning,
    PlanReview,
    /// 사람이 계획을 승인할 차례
    Gate1,
    /// 작업자들이 일하는 중. 끝난 작업은 그때그때 오케스트레이션 워크트리에 합친다.
    Working,
    /// 옛 기록용: 예전에는 작업이 모두 끝난 뒤 이 단계에서 한꺼번에 합쳤다. 지금은 들어가지 않는다.
    Merging,
    ResultReview,
    /// 사람이 합칠지 정할 차례
    Gate2,
    Merged,
    Discarded,
    Cancelled,
}

impl FlowStage {
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Merged | Self::Discarded | Self::Cancelled)
    }

    /// 흐름 사건 글에 쓰는 단계 이름 (화면의 단계 이름과 같다).
    fn label(self) -> &'static str {
        match self {
            Self::Planning => "계획 세우는 중",
            Self::PlanReview => "계획 검토 중",
            Self::Gate1 => "계획 승인 차례",
            Self::Working | Self::Merging => "작업 중",
            Self::ResultReview => "결과 검토 중",
            Self::Gate2 => "합칠지 결정 차례",
            Self::Merged => "합쳐짐",
            Self::Discarded => "버림",
            Self::Cancelled => "종료됨",
        }
    }
}

/// 작업 하나가 어디까지 왔는지.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    /// 먼저 끝나야 할 작업(`dependsOn`)이 아직 합쳐지지 않아 기다리는 중. 세션은 아직 없다.
    Waiting,
    /// 작업자가 일하는 중 (확인 필요 포함). 이 값이 없는 옛 기록도 여기로 읽는다.
    #[default]
    Running,
    /// 턴이 끝나 오케스트레이션 워크트리에 합쳤다.
    Merged,
    /// 세션이 실패·취소됐거나(FIT가 꺼진 것 포함) 합치지 못했다. 이유는 `problem`.
    Failed,
    /// 먼저 들어간 다른 작업이나 사람이 고친 것과 같은 곳을 고쳐 합치다 충돌했다. 파일은 `problem`.
    Conflict,
    /// 사람이 뺐다.
    Skipped,
}

impl TaskState {
    /// 더 기다릴 것이 없는 작업 (합쳤거나 뺐음).
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Merged | Self::Skipped)
    }
}

/// 다시 하기 전의 시도 하나.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskAttempt {
    pub session_id: Option<String>,
    pub agent: AgentChoice,
    /// 그 시도가 멈춘 이유
    pub problem: String,
    pub at: Timestamp,
}

/// 리더 조언을 어디까지 받았는지 (5-4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AdviceState {
    /// 리더에게 상황을 보내고 답을 기다리는 중
    Asking,
    /// 조언을 받았다 (`action`·`note`)
    Ready,
    /// 받지 못했다 (이유는 `note`)
    Unavailable,
}

/// 리더가 권하는 다음 일. 정하는 것은 사람이다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AdviceAction {
    /// 다시 하기 (지금 오케스트레이션 브랜치 위에서 새 작업자로)
    Retry,
    /// 빼고 계속
    Skip,
    /// 사람이 직접 보거나 고칠 때까지 두기
    Wait,
}

/// 멈춘 작업에 붙인 리더 조언.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskAdvice {
    pub state: AdviceState,
    /// 받았을 때만
    pub action: Option<AdviceAction>,
    /// 리더가 사람에게 하는 말. 받지 못했으면 그 이유, 묻는 중이면 빈칸.
    pub note: String,
    pub at: Timestamp,
}

impl TaskAdvice {
    fn unavailable(reason: &str) -> Self {
        Self {
            state: AdviceState::Unavailable,
            action: None,
            note: reason.to_string(),
            at: Utc::now(),
        }
    }
}

/// `.fit/advice.json`에서 읽은 조언 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaderAdvice {
    pub task_id: String,
    pub action: AdviceAction,
    pub note: String,
}

/// 작업자가 남긴 복기에서 판단 하나: 무엇을 골랐고 무엇을 버렸고 왜 (ADR-0010).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportDecision {
    /// 고른 것
    pub choice: String,
    /// 버린 것 (없으면 빈칸)
    #[serde(default)]
    pub rejected: String,
    /// 이유
    #[serde(default)]
    pub why: String,
}

/// 작업자가 남긴 복기에서 바꾼 파일 하나의 의도.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportIntent {
    pub file: String,
    pub why: String,
}

/// 작업 뒤 복기 (ADR-0010): 작업자가 끝낼 때 [`REPORT_FILE`]에 남긴 판단·의도·확인할 곳.
/// 사람이 Gate 2에서 "무엇을 왜 그렇게 했는지"를 놓치지 않게 한다.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskReport {
    /// 여러 방법 중 고른 것과 사람 대신 정한 것
    #[serde(default)]
    pub decisions: Vec<ReportDecision>,
    /// 바꾼 파일마다 왜 바꿨는지
    #[serde(default)]
    pub intents: Vec<ReportIntent>,
    /// 사람이 꼭 확인할 곳, 깔고 간 가정
    #[serde(default)]
    pub checks: Vec<String>,
    /// 바꿨는데 의도를 안 적은 파일 (FIT가 실제 변경과 맞춰 본다)
    #[serde(default)]
    pub unexplained: Vec<String>,
    /// 복기를 받지 못한 이유. 받았으면 None.
    #[serde(default)]
    pub missing: Option<String>,
    pub at: Timestamp,
}

impl TaskReport {
    fn missing(reason: String) -> Self {
        Self {
            decisions: Vec::new(),
            intents: Vec::new(),
            checks: Vec::new(),
            unexplained: Vec::new(),
            missing: Some(reason),
            at: Utc::now(),
        }
    }
}

/// 작업자 한 명의 진행.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowTask {
    pub task: PlanTask,
    pub agent: AgentChoice,
    pub session_id: Option<String>,
    pub status: Option<SessionStatus>,
    /// 작업자의 마지막 답변
    pub summary: Option<String>,
    pub branch: Option<String>,
    /// 기준 커밋 이후 이 작업자가 바꾼 파일 (합칠 때 채움)
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub state: TaskState,
    /// 멈춘 이유 (`FAILED`·`CONFLICT`일 때). 뺀 작업은 빼기 전 이유가 남는다.
    #[serde(default)]
    pub problem: Option<String>,
    /// 다시 하기 전의 시도들 (오래된 것부터)
    #[serde(default)]
    pub attempts: Vec<TaskAttempt>,
    /// 멈춘 뒤 리더에게 받은 조언 (5-4). 다시 하거나 빼면 지운다.
    #[serde(default)]
    pub advice: Option<TaskAdvice>,
    /// 이 작업의 세션들(지난 시도 포함)이 쓴 토큰. 센 적이 없으면 None.
    #[serde(default)]
    pub usage: Option<TokenUsage>,
    /// 작업자가 끝낼 때 남긴 복기 (합칠 때 읽음, ADR-0010). 다시 하면 지운다.
    #[serde(default)]
    pub report: Option<TaskReport>,
}

/// 작업 다시 하기 요청. 비운 것은 지난번 그대로 쓴다.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryTask {
    #[serde(default)]
    pub agent: Option<AgentChoice>,
    /// 할 일 (`detail`)을 고쳐서 다시 시킬 때
    #[serde(default)]
    pub detail: Option<String>,
    /// 리더 조언(다시 하기)을 그대로 따른다: 조언 글을 새 작업자 프롬프트에 넣는다. 그런 조언이 없으면 409.
    #[serde(default)]
    pub follow_advice: bool,
}

/// 흐름 상태 (API로 내보내고, 그대로 파일에 남긴다).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowSnapshot {
    pub id: String,
    pub goal: String,
    pub project_id: String,
    pub stage: FlowStage,
    /// 사람이 봐야 할 문제 (실패·충돌 등). 없으면 None.
    pub attention: Option<String>,
    pub planner: AgentChoice,
    pub plan_reviewer: Option<AgentChoice>,
    pub result_reviewer: Option<AgentChoice>,
    pub base_commit: String,
    pub base_branch: Option<String>,
    pub planner_session: Option<String>,
    pub plan: Option<Plan>,
    pub plan_review_session: Option<String>,
    pub plan_review: Option<String>,
    pub tasks: Vec<FlowTask>,
    /// 작업자 결과를 합친 브랜치 (`fit/flow-…`)
    pub integration_branch: Option<String>,
    pub integration_files: Vec<String>,
    pub result_review_session: Option<String>,
    pub result_review: Option<String>,
    /// 이 흐름이 띄운 모든 세션 (다시 짠 계획의 이전 검토 세션 포함)
    pub sessions: Vec<String>,
    /// 작업자·검토 담당이 사람 확인 대신 돌려받은 명령·질문 (5-3). 사람이 합치기 전에(Gate 2) 본다.
    #[serde(default)]
    pub deferred: Vec<FlowDeferred>,
    /// 이 흐름의 모든 세션(리더·계획 검토·작업자·지난 시도·결과 검토)이 쓴 토큰. 센 적이 없으면 None.
    #[serde(default)]
    pub usage: Option<TokenUsage>,
    /// FIT가 남긴 흐름 사건 (오래된 것부터). 이 기록을 남기기 전에 시작한 흐름은 비어 있다.
    /// 화면은 세션 기록과 합친 [`FlowManager::timeline`]을 쓰면 된다.
    #[serde(default)]
    pub events: Vec<FlowEvent>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl FlowSnapshot {
    /// 흐름 사건을 남긴다. 바로 앞 사건과 같으면 (같은 일을 한 번 더 본 것) 남기지 않는다.
    fn record(&mut self, event: FlowEvent) {
        let same = |last: &FlowEvent| {
            (
                last.kind,
                &last.role,
                &last.task_id,
                &last.session_id,
                &last.summary,
                last.is_error,
            ) == (
                event.kind,
                &event.role,
                &event.task_id,
                &event.session_id,
                &event.summary,
                event.is_error,
            )
        };
        if !self.events.last().is_some_and(same) {
            self.events.push(event);
        }
    }

    /// 세션이 이 흐름에서 맡은 역할: (작업 ID, 담당 이름). 지난 시도의 세션은 그 작업으로,
    /// 다시 짠 계획의 이전 검토 세션처럼 이제 가리키는 곳이 없는 세션은 계획 검토로 본다.
    fn role_of(&self, session: &str) -> (Option<String>, String) {
        let mine = |id: Option<&String>| id.map(String::as_str) == Some(session);
        if mine(self.planner_session.as_ref()) {
            return (None, LEADER.to_string());
        }
        let task = self.tasks.iter().find(|t| {
            mine(t.session_id.as_ref()) || t.attempts.iter().any(|a| mine(a.session_id.as_ref()))
        });
        match task {
            Some(task) => (Some(task.task.id.clone()), task.task.role.clone()),
            None if mine(self.result_review_session.as_ref()) => (None, RESULT_REVIEW.to_string()),
            None => (None, PLAN_REVIEW.to_string()),
        }
    }
}

/// 흐름에서 미룬 명령 하나: 누가(작업·담당) 무엇을 왜 하려 했는지.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowDeferred {
    /// 작업자면 그 작업 ID, 검토 담당이면 None
    pub task_id: Option<String>,
    /// 담당 이름 (작업의 `role`, "계획 검토", "결과 검토")
    pub role: String,
    pub session_id: String,
    #[serde(flatten)]
    pub call: DeferredCall,
}

/// 흐름 사건의 종류 (통합 타임라인, 6-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FlowEventKind {
    /// 사람이 흐름을 시작했다
    FlowStarted,
    /// 리더가 계획을 다 짰다
    PlanReady,
    /// 리더의 계획 파일을 읽지 못했다
    PlanInvalid,
    /// 계획 검토가 끝났다 (받지 못했으면 오류)
    PlanReviewed,
    /// 사람이 계획을 승인했다 (Gate 1)
    Gate1Approved,
    /// 사람이 계획을 다시 짜게 했다 (Gate 1)
    Gate1Revised,
    /// 작업자가 일을 시작했다
    TaskStarted,
    /// 복기를 안 남긴 작업자에게 한 번 더 물었다
    ReportAsked,
    /// 작업자의 복기를 읽었다 (없으면 그 이유)
    TaskReported,
    /// 작업 결과를 오케스트레이션 워크트리에 합쳤다
    TaskMerged,
    /// 합치다 충돌이 났다
    TaskConflict,
    /// 작업이 실패했다
    TaskFailed,
    /// 멈춘 작업을 두고 리더에게 조언을 물었다
    AdviceAsked,
    /// 리더 조언을 받았다
    AdviceReady,
    /// 리더 조언을 받지 못했다
    AdviceUnavailable,
    /// 사람이 작업을 다시 시켰다
    TaskRetried,
    /// 사람이 작업을 뺐다
    TaskSkipped,
    /// 모든 작업이 합쳐지거나 빠졌다
    WorkFinished,
    /// 결과 검토가 끝났다 (받지 못했으면 오류)
    ResultReviewed,
    /// 사람이 기준 브랜치에 합쳤다 (Gate 2)
    Gate2Merged,
    /// 기준 브랜치에 합치다 충돌이 나서 되돌렸다 (Gate 2)
    Gate2Conflict,
    /// 사람이 결과를 버렸다 (Gate 2)
    Gate2Discarded,
    /// 사람이 흐름을 종료했다
    FlowCancelled,
    /// FIT를 다시 켜서 흐름을 이어 받았다
    FitRestarted,
}

/// 흐름에서 일어난 일 하나. FIT가 단계·작업 상태를 바꿀 때 남긴다 (통합 타임라인, [`FlowManager::timeline`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlowEvent {
    pub at: Timestamp,
    pub kind: FlowEventKind,
    /// 누가: "사람", "FIT", "리더", "계획 검토", 작업의 `role`, "결과 검토"
    pub role: String,
    /// 작업에 관한 일이면 그 작업 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// 그 일을 한(또는 그 일로 띄운) 세션
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub summary: String,
    #[serde(default)]
    pub is_error: bool,
}

impl FlowEvent {
    fn new(kind: FlowEventKind, role: &str, summary: impl Into<String>) -> Self {
        Self {
            at: Utc::now(),
            kind,
            role: role.to_string(),
            task_id: None,
            session_id: None,
            summary: summary.into(),
            is_error: false,
        }
    }

    fn error(mut self) -> Self {
        self.is_error = true;
        self
    }

    /// 주체를 바꾼다 (작업에 관한 일이지만 사람이나 FIT가 한 일).
    fn by(mut self, role: &str) -> Self {
        self.role = role.to_string();
        self
    }

    fn session(mut self, session: Option<&String>) -> Self {
        self.session_id = session.cloned();
        self
    }

    /// 작업에 관한 일: 작업 ID와 그 작업의 지금 세션을 붙인다.
    fn task(mut self, task: &FlowTask) -> Self {
        self.task_id = Some(task.task.id.clone());
        self.session_id = task.session_id.clone();
        self
    }
}

/// 통합 타임라인 한 줄이 어디서 왔는지.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimelineSource {
    /// FIT가 남긴 흐름 사건 ([`FlowEvent`])
    Flow,
    /// 흐름에 참여한 세션의 기록 (세션 `logs`에서 핵심만)
    Session,
}

/// 오케스트레이션 통합 타임라인 한 줄 (`GET /api/flows/{id}/timeline`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    pub at: Timestamp,
    pub source: TimelineSource,
    /// 흐름 사건이면 [`FlowEventKind`] 이름(`TASK_MERGED` 등), 세션 기록이면 그 `eventType`(`ToolDeferred` 등)
    pub kind: String,
    /// 누가: "사람", "FIT", "리더", "계획 검토", 작업의 `role`, "결과 검토"
    pub role: String,
    pub task_id: Option<String>,
    pub session_id: Option<String>,
    pub summary: String,
    pub is_error: bool,
}

/// 통합 타임라인에 넣는 세션 기록 (나머지는 세션 기록 칸에서 본다). `ToolExecuted`는 잘 안 된 것(`isError`)만 넣는다.
pub const TIMELINE_SESSION_EVENTS: &[&str] = &[
    "ToolBlocked",
    "ToolDeferred",
    "NeedsUserInput",
    "TurnCompleted",
    "TurnFailed",
    "AdapterError",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowError {
    NotFound(String),
    BadRequest(String),
    /// 지금 단계에서는 할 수 없는 요청
    Conflict(String),
}

impl FlowError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m) | Self::BadRequest(m) | Self::Conflict(m) => m,
        }
    }
}

/// Gate 1 결정.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "decision", rename_all = "camelCase")]
pub enum Gate1Decision {
    /// 확정한 작업들로 작업자를 띄운다.
    Approve { tasks: Vec<ApprovedTask> },
    /// 의견을 리더에게 보내 계획을 다시 쓰게 한다.
    Revise { feedback: String },
}

/// Gate 2 결정.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Gate2Decision {
    /// 합친 브랜치를 기준 브랜치에 합친다.
    Merge,
    /// 합치지 않고 끝낸다 (브랜치는 남는다).
    Discard,
}

/// 역할별로 마지막에 고른 AI (다음 흐름에서 미리 채우는 용도).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleDefaults {
    pub planner: Option<AgentChoice>,
    pub plan_reviewer: Option<AgentChoice>,
    pub result_reviewer: Option<AgentChoice>,
    pub worker: Option<AgentChoice>,
}

struct Flow {
    state: Mutex<FlowState>,
}

struct FlowState {
    snapshot: FlowSnapshot,
    /// 세션 ID → 다시 시킬 때의 끝난 턴 수 (그보다 늘어야 끝난 것으로 본다)
    waiting_turns: HashMap<String, usize>,
    /// 세션 ID → (다시 시킨 때, 그때까지 시작한 턴 수). 새 턴이 시작되면 지운다.
    asked: HashMap<String, (Instant, usize)>,
    plan_retries: u32,
    /// 지금 리더에게 조언을 묻고 있는 작업 ID들 (한 번에 한 번만 묻는다)
    advising: Option<Vec<String>>,
    /// 작업자 세션 ID → 복기를 한 번 더 물었다 (다시 묻지 못했으면 그 이유). 세션마다 한 번만 묻는다.
    report_asked: HashMap<String, Option<String>>,
    /// 마지막으로 파일에 남긴 상태 (달라졌을 때만 다시 쓴다)
    saved: Option<FlowSnapshot>,
}

impl FlowState {
    fn new(snapshot: FlowSnapshot) -> Self {
        Self {
            snapshot,
            waiting_turns: HashMap::new(),
            asked: HashMap::new(),
            plan_retries: 0,
            advising: None,
            report_asked: HashMap::new(),
            saved: None,
        }
    }
}

pub struct FlowManager {
    flows: Mutex<HashMap<String, Arc<Flow>>>,
    /// 흐름 기록을 남길 폴더 ([`FlowManager::restore`]로 정한다). 없으면 메모리에만 둔다.
    store: OnceLock<PathBuf>,
    sessions: Arc<SessionManager>,
    projects: Arc<ProjectRegistry>,
    terminals: Arc<TerminalRegistry>,
    tick: Duration,
    /// 다시 시킨 뒤 이 시간 안에 새 턴이 시작되지 않으면 사람에게 알린다.
    ask_timeout: Duration,
    defaults_store: Option<PathBuf>,
    defaults: Mutex<RoleDefaults>,
}

impl FlowManager {
    pub fn new(
        sessions: Arc<SessionManager>,
        projects: Arc<ProjectRegistry>,
        terminals: Arc<TerminalRegistry>,
        defaults_store: Option<PathBuf>,
    ) -> Arc<Self> {
        let defaults = defaults_store
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Arc::new(Self {
            flows: Mutex::new(HashMap::new()),
            store: OnceLock::new(),
            sessions,
            projects,
            terminals,
            tick: Duration::from_millis(300),
            ask_timeout: ASK_TIMEOUT,
            defaults_store,
            defaults: Mutex::new(defaults),
        })
    }

    /// 진행을 확인하는 간격을 바꾼다 (테스트용).
    pub fn with_tick(self: Arc<Self>, tick: Duration) -> Arc<Self> {
        let mut this =
            Arc::try_unwrap(self).unwrap_or_else(|_| panic!("공유 전에만 바꿀 수 있습니다"));
        this.tick = tick;
        Arc::new(this)
    }

    /// 다시 시킨 뒤 기다리는 시간을 바꾼다 (테스트용).
    pub fn with_ask_timeout(self: Arc<Self>, timeout: Duration) -> Arc<Self> {
        let mut this =
            Arc::try_unwrap(self).unwrap_or_else(|_| panic!("공유 전에만 바꿀 수 있습니다"));
        this.ask_timeout = timeout;
        Arc::new(this)
    }

    pub fn defaults(&self) -> RoleDefaults {
        lock(&self.defaults).clone()
    }

    pub fn list(&self) -> Vec<FlowSnapshot> {
        let mut list: Vec<FlowSnapshot> = lock(&self.flows)
            .values()
            .map(|f| lock(&f.state).snapshot.clone())
            .collect();
        list.sort_by_key(|f| std::cmp::Reverse(f.created_at));
        list
    }

    pub fn get(&self, id: &str) -> Result<FlowSnapshot, FlowError> {
        Ok(lock(&self.flow(id)?.state).snapshot.clone())
    }

    /// 오케스트레이션 통합 타임라인: FIT가 남긴 흐름 사건과, 흐름에 참여한 세션(리더·계획 검토·작업자·지난 시도·결과 검토)
    /// 기록 중 핵심([`TIMELINE_SESSION_EVENTS`], 잘 안 된 도구 실행)을 시간순으로 합친다. 세션 기록에는 그 세션의 역할을 붙인다.
    /// 흐름 사건을 남기기 전에 시작한 옛 흐름은 시작 시각으로 "흐름 시작"만 만들어 넣는다. 목록에서 지운 세션은 빠진다.
    pub fn timeline(&self, id: &str) -> Result<Vec<TimelineEntry>, FlowError> {
        let flow = self.get(id)?;
        let events = if flow.events.is_empty() {
            vec![started_event(&flow)]
        } else {
            flow.events.clone()
        };
        let mut entries: Vec<TimelineEntry> = events
            .into_iter()
            .map(|event| TimelineEntry {
                at: event.at,
                source: TimelineSource::Flow,
                kind: serde_json::to_value(event.kind)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                role: event.role,
                task_id: event.task_id,
                session_id: event.session_id,
                summary: event.summary,
                is_error: event.is_error,
            })
            .collect();
        for session in &flow.sessions {
            let Ok(snapshot) = self.sessions.get_session(session) else {
                continue;
            };
            let (task_id, role) = flow.role_of(session);
            entries.extend(
                snapshot
                    .logs
                    .into_iter()
                    .filter(|log| {
                        TIMELINE_SESSION_EVENTS.contains(&log.event_type.as_str())
                            || (log.event_type == "ToolExecuted" && log.is_error)
                    })
                    .map(|log| TimelineEntry {
                        at: log.timestamp,
                        source: TimelineSource::Session,
                        kind: log.event_type,
                        role: role.clone(),
                        task_id: task_id.clone(),
                        session_id: Some(session.clone()),
                        summary: log.summary,
                        is_error: log.is_error,
                    }),
            );
        }
        // 같은 시각이면 들어간 순서(흐름 사건 먼저, 세션은 띄운 순서)를 지킨다.
        entries.sort_by_key(|entry| entry.at);
        Ok(entries)
    }

    /// 합친 결과 전체 변경: 흐름 기준 커밋 → 오케스트레이션 워크트리(`fit/flow-…`). Gate 2에서 사람이 볼 것.
    /// 워크트리 폴더가 있으면 커밋 안 한 것(사람이 직접 고친 것)까지, 없으면 브랜치에 커밋된 것만 본다.
    pub fn diff(&self, id: &str) -> Result<WorktreeDiff, FlowError> {
        let flow = self.get(id)?;
        let branch = flow.integration_branch.clone().ok_or_else(|| {
            FlowError::Conflict("아직 작업을 합친 브랜치가 없습니다.".to_string())
        })?;
        let manager = self.manager(&flow)?;
        let (files, mut diff) = match manager.open(&flow.id) {
            Ok(worktree) if worktree.path.is_dir() => manager
                .changed_files(&worktree)
                .and_then(|files| manager.diff(&worktree).map(|diff| (files, diff))),
            _ => manager.changes_between(&flow.base_commit, &branch),
        }
        .map_err(FlowError::Conflict)?;
        let truncated = diff.len() > DIFF_LIMIT;
        if truncated {
            let mut cut = DIFF_LIMIT;
            while !diff.is_char_boundary(cut) {
                cut -= 1;
            }
            diff.truncate(cut);
        }
        Ok(WorktreeDiff {
            files: files
                .into_iter()
                .map(|ChangedFile { status, path }| FileChange { status, path })
                .collect(),
            diff,
            truncated,
        })
    }

    /// 흐름을 시작한다: 오케스트레이션 워크트리를 만들고 리더 세션을 띄운 뒤 진행을 지켜보는 스레드를 돌린다.
    pub fn start(self: &Arc<Self>, request: NewFlow) -> Result<FlowSnapshot, FlowError> {
        let goal = request.goal.trim().to_string();
        if goal.is_empty() {
            return Err(FlowError::BadRequest("목표를 적어 주세요.".to_string()));
        }
        self.check_agent(LEADER, &request.planner)?;
        if let Some(choice) = &request.plan_reviewer {
            self.check_agent("계획 검토 담당", choice)?;
        }
        if let Some(choice) = &request.result_reviewer {
            self.check_agent("결과 검토 담당", choice)?;
        }
        let (project, manager) = self
            .projects
            .get(request.project_id.as_deref())
            .map_err(|e| FlowError::BadRequest(e.message().to_string()))?;
        if !manager.is_git() {
            return Err(FlowError::BadRequest(
                "git 저장소가 아닌 폴더라 오케스트레이션을 할 수 없어요 (작업자마다 워크트리가 필요해요)."
                    .to_string(),
            ));
        }
        let (base_commit, base_branch) = manager
            .head()
            .map_err(|e| FlowError::BadRequest(e.to_string()))?;

        let id = format!("flow-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        // 오케스트레이션 워크트리(`fit/<흐름 ID>`): 처음부터 끝까지 두고 작업자 결과를 여기에 합친다.
        // 사람도 이 폴더에서 직접 돌려 보거나 고칠 수 있고, 고친 것은 합칠 때 같이 들어간다.
        let integration = manager.create_from(&id, Some(&base_commit)).map_err(|e| {
            FlowError::BadRequest(format!("오케스트레이션 워크트리를 만들지 못했어요: {e}"))
        })?;
        let now = Utc::now();
        let mut snapshot = FlowSnapshot {
            id: id.clone(),
            goal,
            project_id: project.id.clone(),
            stage: FlowStage::Planning,
            attention: None,
            planner: request.planner.clone(),
            plan_reviewer: request.plan_reviewer.clone(),
            result_reviewer: request.result_reviewer.clone(),
            base_commit,
            base_branch,
            planner_session: None,
            plan: None,
            plan_review_session: None,
            plan_review: None,
            tasks: Vec::new(),
            integration_branch: Some(integration.branch.clone()),
            integration_files: Vec::new(),
            result_review_session: None,
            result_review: None,
            sessions: Vec::new(),
            deferred: Vec::new(),
            usage: None,
            events: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        snapshot.record(started_event(&snapshot));
        let planner = match self.spawn_session(
            &snapshot,
            &request.planner,
            LEADER,
            planner_prompt(&snapshot.goal),
            None,
            false,
        ) {
            Ok(planner) => planner,
            Err(e) => {
                let _ = manager.discard(&integration);
                return Err(e);
            }
        };
        snapshot.sessions.push(planner.clone());
        snapshot.planner_session = Some(planner);
        self.remember(|d| {
            d.planner = Some(request.planner.clone());
            d.plan_reviewer = request.plan_reviewer.clone();
            d.result_reviewer = request.result_reviewer.clone();
        });

        let mut state = FlowState::new(snapshot.clone());
        self.persist(&mut state);
        let flow = Arc::new(Flow {
            state: Mutex::new(state),
        });
        lock(&self.flows).insert(id, flow.clone());
        self.launch(flow)
            .map_err(|e| FlowError::BadRequest(format!("흐름을 시작하지 못했습니다: {e}")))?;
        Ok(snapshot)
    }

    /// 흐름 기록을 `dir`에 남기기 시작하고, 거기 남아 있던 흐름을 다시 읽어 목록에 넣는다. 읽은 흐름 수를 돌려준다.
    /// 한 번만 부를 수 있다.
    ///
    /// FIT가 꺼질 때 돌던 AI 세션은 모두 꺼졌으므로 단계마다 이렇게 바꾼다:
    /// - Gate 1·Gate 2(사람 차례), 끝난 흐름, 충돌로 멈춘 합치기: 그대로
    /// - 계획 검토 중 → Gate 1, 결과 검토 중 → Gate 2 (검토는 "받지 못함"으로 남긴다. 검토는 고를 수 있는 단계라 흐름은 살린다)
    /// - 계획·작업·합치기 중 → 종료 (사람이 다시 시작한다. 워크트리와 브랜치는 남는다)
    pub fn restore(self: &Arc<Self>, dir: PathBuf) -> usize {
        if self.store.set(dir.clone()).is_err() {
            tracing::warn!("흐름 기록 폴더는 한 번만 정할 수 있습니다");
            return 0;
        }
        let mut restored = 0;
        for snapshot in load_flows(&dir) {
            if lock(&self.flows).contains_key(&snapshot.id) {
                continue;
            }
            let mut state = FlowState::new(snapshot.clone());
            state.saved = Some(snapshot);
            Self::resume_after_restart(&mut state);
            self.persist(&mut state);
            let finished = state.snapshot.stage.is_finished();
            let id = state.snapshot.id.clone();
            let flow = Arc::new(Flow {
                state: Mutex::new(state),
            });
            lock(&self.flows).insert(id.clone(), flow.clone());
            if !finished && let Err(e) = self.launch(flow) {
                tracing::warn!("흐름 {id}를 다시 지켜보지 못했습니다: {e}");
            }
            restored += 1;
        }
        restored
    }

    fn resume_after_restart(state: &mut FlowState) {
        let snapshot = &mut state.snapshot;
        let before = snapshot.stage;
        // 작업 ID가 없던 옛 기록에도 ID를 붙인다 (화면·API가 작업을 ID로 가리킨다).
        let mut tasks: Vec<PlanTask> = snapshot.tasks.iter().map(|t| t.task.clone()).collect();
        assign_ids(&mut tasks);
        for (flow_task, task) in snapshot.tasks.iter_mut().zip(tasks) {
            flow_task.task.id = task.id;
        }
        match snapshot.stage {
            FlowStage::PlanReview => {
                snapshot.plan_review =
                    Some("(FIT가 꺼져서 계획 검토를 받지 못했습니다)".to_string());
                snapshot.stage = FlowStage::Gate1;
            }
            FlowStage::ResultReview => {
                snapshot.result_review =
                    Some("(FIT가 꺼져서 결과 검토를 받지 못했습니다)".to_string());
                snapshot.stage = FlowStage::Gate2;
            }
            // 작업 중이던 흐름은 살린다: 진행을 다시 지켜보면 턴이 끝나 있던 작업은 합치고,
            // FIT와 함께 꺼진 작업자의 작업은 멈춘 작업(`FAILED`)이 된다. 사람이 그 작업만 다시 하거나 뺀다.
            FlowStage::Working if !snapshot.tasks.is_empty() => {}
            // 옛 기록: 충돌로 멈춘 합치기는 사람이 종료하길 기다리던 중이라 그대로 둔다.
            FlowStage::Merging if snapshot.attention.is_some() => {}
            // 세션은 닫지 않는다: 터미널은 FIT와 함께 이미 꺼졌고, 끝난 세션에 "종료함" 기록만 잘못 남는다.
            FlowStage::Planning | FlowStage::Working | FlowStage::Merging => {
                snapshot.stage = FlowStage::Cancelled;
                snapshot.attention = None;
            }
            FlowStage::Gate1
            | FlowStage::Gate2
            | FlowStage::Merged
            | FlowStage::Discarded
            | FlowStage::Cancelled => {}
        }
        if snapshot.stage != before {
            let event = FlowEvent::new(
                FlowEventKind::FitRestarted,
                FIT,
                format!(
                    "FIT를 다시 켬 · {} → {}",
                    before.label(),
                    snapshot.stage.label()
                ),
            );
            snapshot.record(if snapshot.stage == FlowStage::Cancelled {
                event.error()
            } else {
                event
            });
        } else if snapshot.stage == FlowStage::Working {
            snapshot.record(FlowEvent::new(
                FlowEventKind::FitRestarted,
                FIT,
                "FIT를 다시 켬 · 작업 중이던 흐름을 이어 감 (FIT와 함께 꺼진 작업자는 멈춘 작업이 돼요)",
            ));
        }
        // 리더에게 묻던 조언은 리더 터미널이 FIT와 함께 꺼져 받을 수 없다.
        let reason = "FIT가 꺼져서 리더 조언을 받지 못했어요";
        for i in 0..snapshot.tasks.len() {
            if snapshot.tasks[i]
                .advice
                .as_ref()
                .is_some_and(|a| a.state == AdviceState::Asking)
            {
                snapshot.tasks[i].advice = Some(TaskAdvice::unavailable(reason));
                let event = task_event(
                    snapshot,
                    i,
                    FlowEventKind::AdviceUnavailable,
                    &format!("리더 조언 못 받음 · {reason}"),
                );
                let leader = snapshot.planner_session.clone();
                snapshot.record(event.by(FIT).session(leader.as_ref()));
            }
        }
        // 작업 단계를 지난 옛 기록은 작업마다 상태가 없다 (예전엔 모두 합쳐야 다음 단계로 갔다).
        if matches!(
            snapshot.stage,
            FlowStage::Gate2 | FlowStage::Merged | FlowStage::Discarded
        ) {
            for task in &mut snapshot.tasks {
                if task.state == TaskState::Running {
                    task.state = TaskState::Merged;
                }
            }
        }
        if snapshot.stage != before {
            snapshot.updated_at = Utc::now();
            tracing::info!(
                "흐름 {}: FIT가 꺼져 있던 동안 {:?} → {:?}",
                snapshot.id,
                before,
                snapshot.stage
            );
        }
    }

    /// 흐름이 끝날 때까지 진행을 지켜보는 스레드를 돌린다.
    fn launch(self: &Arc<Self>, flow: Arc<Flow>) -> std::io::Result<()> {
        let name = format!("fit-{}", lock(&flow.state).snapshot.id);
        let this = self.clone();
        thread::Builder::new()
            .name(name)
            .spawn(move || this.drive(&flow))
            .map(|_| ())
    }

    /// 지난번에 남긴 뒤 달라졌으면 흐름 기록을 파일에 남긴다. 기록 폴더가 없으면 아무것도 안 한다.
    fn persist(&self, state: &mut FlowState) {
        if state.saved.as_ref() == Some(&state.snapshot) {
            return;
        }
        state.saved = Some(state.snapshot.clone());
        let Some(dir) = self.store.get() else {
            return;
        };
        if let Err(e) = save_flow(dir, &state.snapshot) {
            tracing::warn!("흐름 {} 기록을 남기지 못했습니다: {e}", state.snapshot.id);
        }
    }

    pub fn decide_gate1(
        &self,
        id: &str,
        decision: Gate1Decision,
    ) -> Result<FlowSnapshot, FlowError> {
        let flow = self.flow(id)?;
        let mut state = lock(&flow.state);
        if state.snapshot.stage != FlowStage::Gate1 {
            return Err(FlowError::Conflict(format!(
                "지금은 계획을 승인할 단계가 아닙니다 ({:?}).",
                state.snapshot.stage
            )));
        }
        match decision {
            Gate1Decision::Approve { mut tasks } => {
                if tasks.is_empty() {
                    return Err(FlowError::BadRequest("작업이 하나도 없습니다.".to_string()));
                }
                if tasks.len() > MAX_TASKS {
                    return Err(FlowError::BadRequest(format!(
                        "작업은 {MAX_TASKS}개까지 한 번에 돌릴 수 있습니다."
                    )));
                }
                for (i, task) in tasks.iter().enumerate() {
                    if task.task.title.trim().is_empty() {
                        return Err(FlowError::BadRequest(format!(
                            "{}번 작업에 제목이 없습니다.",
                            i + 1
                        )));
                    }
                    self.check_agent(&format!("{}번 작업자", i + 1), &task.agent)?;
                }
                let planned = state
                    .snapshot
                    .plan
                    .as_ref()
                    .map(|p| p.tasks.clone())
                    .unwrap_or_default();
                for (i, approved) in tasks.iter_mut().enumerate() {
                    approved.task.role = task_role(&approved.task, &planned, i);
                }
                let mut plan: Vec<PlanTask> = tasks.iter().map(|t| t.task.clone()).collect();
                assign_ids(&mut plan);
                check_dependencies(&mut plan).map_err(FlowError::BadRequest)?;
                // 먼저 끝나야 할 작업이 있는 작업은 기다리고(세션 없음), 나머지는 바로 시작한다.
                let mut flow_tasks: Vec<FlowTask> = tasks
                    .into_iter()
                    .zip(plan)
                    .map(|(approved, task)| FlowTask {
                        state: if task.depends_on.is_empty() {
                            TaskState::Running
                        } else {
                            TaskState::Waiting
                        },
                        task,
                        agent: approved.agent,
                        session_id: None,
                        status: None,
                        summary: None,
                        branch: None,
                        changed_files: Vec::new(),
                        problem: None,
                        attempts: Vec::new(),
                        advice: None,
                        usage: None,
                        report: None,
                    })
                    .collect();
                let mut started = Vec::new();
                for i in 0..flow_tasks.len() {
                    if flow_tasks[i].state != TaskState::Running {
                        continue;
                    }
                    let prompt = task_prompt(&state.snapshot.goal, &flow_tasks, i);
                    match self.spawn_session(
                        &state.snapshot,
                        &flow_tasks[i].agent,
                        &flow_tasks[i].task.role,
                        prompt,
                        None,
                        true,
                    ) {
                        Ok(session) => {
                            state.snapshot.sessions.push(session.clone());
                            flow_tasks[i].session_id = Some(session.clone());
                            flow_tasks[i].status = Some(SessionStatus::Working);
                            started.push(session);
                        }
                        Err(e) => {
                            for session in &started {
                                let _ = self.sessions.cancel_session(session);
                            }
                            return Err(e);
                        }
                    }
                }
                state.snapshot.tasks = flow_tasks;
                let waiting = state
                    .snapshot
                    .tasks
                    .iter()
                    .filter(|t| t.state == TaskState::Waiting)
                    .count();
                let mut approved = format!("계획 승인 · 작업 {}개", state.snapshot.tasks.len());
                if waiting > 0 {
                    approved.push_str(&format!(
                        " (먼저 끝나야 할 작업을 기다리는 작업 {waiting}개)"
                    ));
                }
                state.snapshot.record(FlowEvent::new(
                    FlowEventKind::Gate1Approved,
                    HUMAN,
                    approved,
                ));
                for i in 0..state.snapshot.tasks.len() {
                    if state.snapshot.tasks[i].state == TaskState::Running {
                        let what =
                            format!("시작 · {}", agent_label(&state.snapshot.tasks[i].agent));
                        let event =
                            task_event(&state.snapshot, i, FlowEventKind::TaskStarted, &what);
                        state.snapshot.record(event);
                    }
                }
                if let Some(last) = state.snapshot.tasks.last() {
                    let worker = last.agent.clone();
                    self.remember(|d| d.worker = Some(worker));
                }
                state.snapshot.stage = FlowStage::Working;
                state.snapshot.attention = None;
            }
            Gate1Decision::Revise { feedback } => {
                let feedback = feedback.split_whitespace().collect::<Vec<_>>().join(" ");
                if feedback.is_empty() {
                    return Err(FlowError::BadRequest(
                        "리더에게 보낼 의견을 적어 주세요.".to_string(),
                    ));
                }
                let planner = state.snapshot.planner_session.clone().unwrap_or_default();
                let message = format!(
                    "사람의 의견: {feedback} — 이 의견대로 계획을 고쳐 {PLAN_FILE} 파일을 다시 저장하고, 고친 점을 한두 문장으로 답하세요."
                );
                self.ask_again(&mut state, &planner, &message)?;
                // 이전 계획에 대한 검토는 끝났으니 그 세션은 닫는다 (다시 짠 계획은 새로 검토).
                if let Some(old_review) = state.snapshot.plan_review_session.take() {
                    let _ = self.sessions.cancel_session(&old_review);
                }
                state.snapshot.plan_review = None;
                state.plan_retries = 0;
                state.snapshot.record(
                    FlowEvent::new(
                        FlowEventKind::Gate1Revised,
                        HUMAN,
                        format!("계획 다시 짜게 함 · {}", one_line(&feedback, 140)),
                    )
                    .session(Some(&planner)),
                );
                state.snapshot.stage = FlowStage::Planning;
                state.snapshot.attention = None;
            }
        }
        state.snapshot.updated_at = Utc::now();
        self.persist(&mut state);
        Ok(state.snapshot.clone())
    }

    pub fn decide_gate2(
        &self,
        id: &str,
        decision: Gate2Decision,
    ) -> Result<FlowSnapshot, FlowError> {
        let flow = self.flow(id)?;
        let mut state = lock(&flow.state);
        if state.snapshot.stage != FlowStage::Gate2 {
            return Err(FlowError::Conflict(format!(
                "지금은 합칠지 정할 단계가 아닙니다 ({:?}).",
                state.snapshot.stage
            )));
        }
        match decision {
            Gate2Decision::Merge => {
                let manager = self.manager(&state.snapshot)?;
                let base = state.snapshot.base_branch.clone().ok_or_else(|| {
                    FlowError::Conflict(
                        "기준 브랜치를 몰라 합칠 수 없습니다 (브랜치가 아닌 커밋에서 시작함)."
                            .to_string(),
                    )
                })?;
                let branch = state
                    .snapshot
                    .integration_branch
                    .clone()
                    .unwrap_or_default();
                // Gate 2를 기다리는 동안 사람이 오케스트레이션 워크트리에서 고친 것도 같이 합친다.
                let integration = manager
                    .open(&state.snapshot.id)
                    .ok()
                    .filter(|w| w.path.is_dir());
                if let Some(integration) = &integration {
                    commit_by_hand(&manager, integration).map_err(FlowError::Conflict)?;
                    state.snapshot.integration_files = manager
                        .changed_between(&state.snapshot.base_commit, &branch)
                        .unwrap_or_default();
                }
                let message = merge_message(&state.snapshot);
                match manager.merge_into_base(&base, &branch, &message) {
                    Ok(MergeOutcome::Merged) => {
                        let merged = format!(
                            "{base}에 합침 · 파일 {}개",
                            state.snapshot.integration_files.len()
                        );
                        state.snapshot.record(FlowEvent::new(
                            FlowEventKind::Gate2Merged,
                            HUMAN,
                            merged,
                        ));
                        state.snapshot.stage = FlowStage::Merged;
                        // 합친 결과는 기준 브랜치에 들어갔으니 폴더는 치운다 (브랜치는 남긴다).
                        if let Some(integration) = &integration {
                            let _ = manager.retire(integration);
                        }
                    }
                    Ok(MergeOutcome::Conflict(files)) => {
                        // 흐름은 Gate 2에 그대로 둔다. 사람이 고친 뒤 다시 합치거나 버린다.
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::Gate2Conflict,
                                HUMAN,
                                format!("{base}에 합치다 충돌 (되돌려 둠) · {}", files.join(", ")),
                            )
                            .error(),
                        );
                        state.snapshot.updated_at = Utc::now();
                        self.persist(&mut state);
                        return Err(FlowError::Conflict(format!(
                            "{base}에 합치다 충돌이 났습니다 (되돌려 둠): {}",
                            files.join(", ")
                        )));
                    }
                    Err(e) => return Err(FlowError::Conflict(e)),
                }
            }
            Gate2Decision::Discard => {
                state.snapshot.record(FlowEvent::new(
                    FlowEventKind::Gate2Discarded,
                    HUMAN,
                    "결과를 버림",
                ));
                state.snapshot.stage = FlowStage::Discarded;
            }
        }
        state.snapshot.attention = None;
        state.snapshot.updated_at = Utc::now();
        self.collect_usage(&mut state.snapshot);
        self.close_sessions(&state.snapshot);
        self.persist(&mut state);
        Ok(state.snapshot.clone())
    }

    pub fn cancel(&self, id: &str) -> Result<FlowSnapshot, FlowError> {
        let flow = self.flow(id)?;
        let mut state = lock(&flow.state);
        if state.snapshot.stage.is_finished() {
            return Ok(state.snapshot.clone());
        }
        let summary = format!("흐름 종료 · {}에서", state.snapshot.stage.label());
        state
            .snapshot
            .record(FlowEvent::new(FlowEventKind::FlowCancelled, HUMAN, summary));
        state.snapshot.stage = FlowStage::Cancelled;
        state.snapshot.attention = None;
        state.snapshot.updated_at = Utc::now();
        self.collect_usage(&mut state.snapshot);
        self.close_sessions(&state.snapshot);
        self.persist(&mut state);
        Ok(state.snapshot.clone())
    }

    /// 작업 하나만 다시 한다: 새 작업자 세션을 **지금 오케스트레이션 워크트리** 위에서 띄운다 (이미 합친 작업은 그대로).
    /// 멈춘 작업(실패·충돌)뿐 아니라 아직 돌고 있는 작업도 된다 (그 세션은 멈춘다). 지난 시도의 이유를 프롬프트에 붙인다.
    pub fn retry_task(
        &self,
        id: &str,
        task_id: &str,
        change: RetryTask,
    ) -> Result<FlowSnapshot, FlowError> {
        let flow = self.flow(id)?;
        let mut state = lock(&flow.state);
        let i = open_task(&state.snapshot, task_id, "다시 할", false)?;
        let advice = match &state.snapshot.tasks[i].advice {
            Some(TaskAdvice {
                state: AdviceState::Ready,
                action: Some(AdviceAction::Retry),
                note,
                ..
            }) if change.follow_advice => Some(note.clone()),
            _ if change.follow_advice => {
                return Err(FlowError::Conflict(format!(
                    "{}에는 따를 리더 조언(다시 하기)이 없어요.",
                    task_label(&state.snapshot, i)
                )));
            }
            _ => None,
        };
        if let Some(agent) = &change.agent {
            self.check_agent(&format!("{}번 작업자", i + 1), agent)?;
        }
        let manager = self.manager(&state.snapshot)?;
        let integration =
            integration_worktree(&manager, &state.snapshot).map_err(FlowError::Conflict)?;
        // 사람이 오케스트레이션 워크트리에서 고친 것도 새 작업자가 보게 먼저 커밋한다.
        commit_by_hand(&manager, &integration).map_err(FlowError::Conflict)?;

        let old = state.snapshot.tasks[i].clone();
        let problem = old
            .problem
            .clone()
            .unwrap_or_else(|| "사람이 멈추고 다시 시켰어요".to_string());
        if let Some(session) = &old.session_id
            && old.state == TaskState::Running
        {
            let _ = self.sessions.cancel_session(session);
        }
        // 지난 시도가 남긴 것(커밋 안 한 것 포함)을 그 브랜치에 커밋해 두고, 바뀐 게 있으면 새 작업자에게 알려 준다.
        let earlier = match old.session_id.as_deref().map(|s| manager.open(s)) {
            Some(Ok(worktree)) => {
                if worktree.path.is_dir() {
                    let _ = manager.commit_all(
                        &worktree,
                        &format!("wip: 멈춘 시도 (FIT {})", worktree.session_id),
                    );
                }
                // 지난 시도가 시작한 곳부터 본다 (오케스트레이션 브랜치 위에서 시작했을 수 있다).
                manager
                    .changed_between(&integration.branch, &worktree.branch)
                    .is_ok_and(|files| !files.is_empty())
                    .then_some(worktree.branch)
            }
            _ => None,
        };

        let mut task = old.task.clone();
        let mut how = String::new();
        if advice.is_some() {
            how.push_str(" · 리더 조언대로");
        }
        if change.detail.is_some() {
            how.push_str(" · 할 일 고침");
        }
        if let Some(detail) = change.detail {
            task.detail = detail.trim().to_string();
        }
        let agent = change.agent.unwrap_or_else(|| old.agent.clone());
        let mut view = state.snapshot.tasks.clone();
        view[i].task = task.clone();
        let mut prompt = format!(
            "{}\n{}",
            task_prompt(&state.snapshot.goal, &view, i),
            retry_note(&problem, earlier.as_deref())
        );
        if let Some(note) = advice.filter(|n| !n.trim().is_empty()) {
            prompt.push_str(&format!("\n리더 조언: {}", note.trim()));
        }
        let session = self.spawn_session(
            &state.snapshot,
            &agent,
            &task.role,
            prompt,
            Some(&integration.branch),
            true,
        )?;
        state.snapshot.sessions.push(session.clone());
        let target = &mut state.snapshot.tasks[i];
        target.attempts.push(TaskAttempt {
            session_id: old.session_id,
            agent: old.agent,
            problem,
            at: Utc::now(),
        });
        target.task = task;
        target.agent = agent;
        target.session_id = Some(session);
        target.status = Some(SessionStatus::Working);
        target.summary = None;
        target.branch = None;
        target.changed_files = Vec::new();
        target.state = TaskState::Running;
        target.problem = None;
        target.advice = None;
        target.report = None;
        let what = format!(
            "다시 시킴 · {}{how}",
            agent_label(&state.snapshot.tasks[i].agent)
        );
        let event = task_event(&state.snapshot, i, FlowEventKind::TaskRetried, &what).by(HUMAN);
        state.snapshot.record(event);
        self.collect_deferred(&mut state.snapshot);
        state.snapshot.attention = stopped_problems(&state.snapshot);
        state.snapshot.updated_at = Utc::now();
        self.persist(&mut state);
        Ok(state.snapshot.clone())
    }

    /// 작업 하나를 빼고 나머지로 계속한다. 이 작업을 (거쳐서라도) 기다리던 작업도 같이 뺀다.
    /// 돌고 있던 작업이면 그 세션을 멈춘다.
    pub fn skip_task(&self, id: &str, task_id: &str) -> Result<FlowSnapshot, FlowError> {
        let flow = self.flow(id)?;
        let mut state = lock(&flow.state);
        let i = open_task(&state.snapshot, task_id, "뺄", true)?;
        let plan: Vec<PlanTask> = state
            .snapshot
            .tasks
            .iter()
            .map(|t| t.task.clone())
            .collect();
        let skipped_id = plan[i].id.clone();
        let mut along = Vec::new();
        for j in std::iter::once(i).chain(descendants(&plan, i)) {
            let task = &mut state.snapshot.tasks[j];
            if task.state.is_settled() {
                continue;
            }
            if j != i {
                along.push(format!("작업 {}", j + 1));
            }
            if let Some(session) = &task.session_id
                && task.state == TaskState::Running
            {
                let _ = self.sessions.cancel_session(session);
            }
            task.state = TaskState::Skipped;
            task.advice = None;
            if j != i {
                task.problem = Some(format!(
                    "먼저 끝나야 할 작업({skipped_id})을 빼서 같이 뺐어요"
                ));
            }
        }
        let mut what = "뺌".to_string();
        if !along.is_empty() {
            what.push_str(&format!(" · 같이 뺀 작업: {}", along.join(", ")));
        }
        let event = task_event(&state.snapshot, i, FlowEventKind::TaskSkipped, &what).by(HUMAN);
        state.snapshot.record(event);
        self.collect_deferred(&mut state.snapshot);
        state.snapshot.attention = stopped_problems(&state.snapshot);
        state.snapshot.updated_at = Utc::now();
        self.persist(&mut state);
        Ok(state.snapshot.clone())
    }

    // ---- 진행 ----

    fn drive(&self, flow: &Arc<Flow>) {
        loop {
            thread::sleep(self.tick);
            let mut state = lock(&flow.state);
            if state.snapshot.stage.is_finished() {
                return;
            }
            let before = state.snapshot.clone();
            self.step(&mut state);
            self.collect_usage(&mut state.snapshot);
            // 작업 상태·리더 조언·미룬 명령처럼 단계가 그대로인 변화도 "마지막으로 바뀐 때"로 친다 (화면이 이걸 보고 다시 그린다).
            if state.snapshot != before {
                state.snapshot.updated_at = Utc::now();
            }
            if (state.snapshot.stage, &state.snapshot.attention)
                != (before.stage, &before.attention)
            {
                tracing::info!(
                    "흐름 {}: {:?}{}",
                    state.snapshot.id,
                    state.snapshot.stage,
                    state
                        .snapshot
                        .attention
                        .as_deref()
                        .map(|a| format!(" — {a}"))
                        .unwrap_or_default()
                );
            }
            // 단계가 그대로여도 작업자 상태·마지막 답 같은 것이 바뀌면 남긴다.
            self.persist(&mut state);
        }
    }

    fn step(&self, state: &mut FlowState) {
        match state.snapshot.stage {
            FlowStage::Planning => self.step_planning(state),
            FlowStage::PlanReview => {
                let session = state
                    .snapshot
                    .plan_review_session
                    .clone()
                    .unwrap_or_default();
                match self.turn_result(state, &session) {
                    Turn::Running(_) => {}
                    Turn::Done(snapshot) => {
                        let review = final_text(&snapshot);
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::PlanReviewed,
                                PLAN_REVIEW,
                                format!("계획 검토 끝 · {}", one_line(&review, 140)),
                            )
                            .session(Some(&session)),
                        );
                        state.snapshot.plan_review = Some(review);
                        state.snapshot.stage = FlowStage::Gate1;
                    }
                    Turn::Broken(reason) => {
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::PlanReviewed,
                                PLAN_REVIEW,
                                format!("계획 검토를 받지 못함 · {reason}"),
                            )
                            .session(Some(&session))
                            .error(),
                        );
                        state.snapshot.plan_review =
                            Some(format!("(계획 검토를 받지 못했습니다: {reason})"));
                        state.snapshot.stage = FlowStage::Gate1;
                    }
                }
                if state.snapshot.stage == FlowStage::Gate1 {
                    self.collect_deferred(&mut state.snapshot);
                }
            }
            FlowStage::Working => self.step_working(state),
            // 옛 기록의 충돌로 멈춘 합치기: 사람이 종료할 때까지 기다린다.
            FlowStage::Merging => {}
            FlowStage::ResultReview => {
                let session = state
                    .snapshot
                    .result_review_session
                    .clone()
                    .unwrap_or_default();
                match self.turn_result(state, &session) {
                    Turn::Running(_) => {}
                    Turn::Done(snapshot) => {
                        let review = final_text(&snapshot);
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::ResultReviewed,
                                RESULT_REVIEW,
                                format!("결과 검토 끝 · {}", one_line(&review, 140)),
                            )
                            .session(Some(&session)),
                        );
                        state.snapshot.result_review = Some(review);
                        state.snapshot.stage = FlowStage::Gate2;
                    }
                    Turn::Broken(reason) => {
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::ResultReviewed,
                                RESULT_REVIEW,
                                format!("결과 검토를 받지 못함 · {reason}"),
                            )
                            .session(Some(&session))
                            .error(),
                        );
                        state.snapshot.result_review =
                            Some(format!("(결과 검토를 받지 못했습니다: {reason})"));
                        state.snapshot.stage = FlowStage::Gate2;
                    }
                }
                if state.snapshot.stage == FlowStage::Gate2 {
                    self.collect_deferred(&mut state.snapshot);
                }
            }
            FlowStage::Gate1 | FlowStage::Gate2 => {}
            FlowStage::Merged | FlowStage::Discarded | FlowStage::Cancelled => {}
        }
    }

    fn step_planning(&self, state: &mut FlowState) {
        let session = state.snapshot.planner_session.clone().unwrap_or_default();
        match self.turn_result(state, &session) {
            Turn::Running(snapshot) => {
                let unheard = self.unheard(state, &snapshot);
                state.snapshot.attention = if snapshot.status == SessionStatus::NeedsReview {
                    Some(format!(
                        "리더가 확인을 기다려요: {}",
                        snapshot.attention_reason.unwrap_or_default()
                    ))
                } else {
                    unheard.then(|| {
                        "리더가 FIT가 보낸 의견을 받지 못한 것 같아요 (터미널에 다른 창이 떠 있을 수 있어요). 리더 터미널을 열어 창을 닫고 의견을 직접 입력해 주세요.".to_string()
                    })
                };
            }
            Turn::Broken(reason) => {
                state.snapshot.attention = Some(format!("리더 세션이 멈췄어요: {reason}"));
            }
            Turn::Done(_) => match self.read_plan(&state.snapshot, &session) {
                Ok(plan) => {
                    state.snapshot.record(
                        FlowEvent::new(
                            FlowEventKind::PlanReady,
                            LEADER,
                            format!("계획 완료 · 작업 {}개", plan.tasks.len()),
                        )
                        .session(Some(&session)),
                    );
                    state.snapshot.plan = Some(plan);
                    state.snapshot.attention = None;
                    match state.snapshot.plan_reviewer.clone() {
                        Some(reviewer) => {
                            let prompt = plan_review_prompt(&state.snapshot);
                            match self.spawn_session(
                                &state.snapshot,
                                &reviewer,
                                PLAN_REVIEW,
                                prompt,
                                None,
                                true,
                            ) {
                                Ok(review) => {
                                    state.snapshot.sessions.push(review.clone());
                                    state.snapshot.plan_review_session = Some(review);
                                    state.snapshot.stage = FlowStage::PlanReview;
                                }
                                Err(e) => {
                                    state.snapshot.record(
                                        FlowEvent::new(
                                            FlowEventKind::PlanReviewed,
                                            PLAN_REVIEW,
                                            format!(
                                                "계획 검토 세션을 띄우지 못함 · {}",
                                                e.message()
                                            ),
                                        )
                                        .error(),
                                    );
                                    state.snapshot.plan_review = Some(format!(
                                        "(계획 검토 세션을 띄우지 못했습니다: {})",
                                        e.message()
                                    ));
                                    state.snapshot.stage = FlowStage::Gate1;
                                }
                            }
                        }
                        None => state.snapshot.stage = FlowStage::Gate1,
                    }
                }
                Err(problem) if state.plan_retries < PLAN_RETRIES => {
                    state.plan_retries += 1;
                    state.snapshot.record(
                        FlowEvent::new(
                            FlowEventKind::PlanInvalid,
                            LEADER,
                            format!(
                                "계획 파일을 읽지 못해 다시 쓰게 함 ({}/{PLAN_RETRIES}) · {problem}",
                                state.plan_retries
                            ),
                        )
                        .session(Some(&session))
                        .error(),
                    );
                    let message = format!(
                        "{PLAN_FILE} 파일을 읽지 못했습니다 ({problem}). 안내한 JSON 모양 그대로 이 폴더의 {PLAN_FILE}에 다시 저장하세요."
                    );
                    if let Err(e) = self.ask_again(state, &session, &message) {
                        state.snapshot.attention = Some(format!(
                            "계획 파일 문제: {problem} / 다시 요청 실패: {}",
                            e.message()
                        ));
                    }
                }
                Err(problem) => {
                    state.snapshot.record(
                        FlowEvent::new(
                            FlowEventKind::PlanInvalid,
                            LEADER,
                            format!("계획 파일을 읽지 못함 · {problem} (사람 차례)"),
                        )
                        .session(Some(&session))
                        .error(),
                    );
                    state.snapshot.attention = Some(format!(
                        "계획 파일을 읽지 못했어요: {problem}. 리더 터미널에서 {PLAN_FILE}을 저장하게 해 주세요."
                    ));
                    // 사람이 터미널에서 다시 시키면 다음 턴 끝에서 다시 읽는다.
                    let turns = self.completed_turns(&session);
                    state.waiting_turns.insert(session, turns);
                }
            },
        }
    }

    /// 돌고 있는 작업마다 턴이 끝났는지 보고, 끝난 작업은 바로 합친다. 실패·충돌한 작업은 그 작업만 멈춘다.
    /// 모든 작업이 합쳐지거나 빠지면 결과 검토(또는 Gate 2)로 넘어간다.
    fn step_working(&self, state: &mut FlowState) {
        let mut asking = Vec::new();
        let mut turned = false;
        for i in 0..state.snapshot.tasks.len() {
            if state.snapshot.tasks[i].state != TaskState::Running {
                continue;
            }
            let session = state.snapshot.tasks[i]
                .session_id
                .clone()
                .unwrap_or_default();
            let turn = match self.turn_result(state, &session) {
                // 복기를 다시 물었는데 새 턴이 시작되지 않았다 → 더 기다리지 않고 복기 없이 합친다.
                Turn::Running(snapshot)
                    if state.report_asked.contains_key(&session)
                        && self.unheard(state, &snapshot) =>
                {
                    state.waiting_turns.remove(&session);
                    state.asked.remove(&session);
                    state.report_asked.insert(
                        session.clone(),
                        Some("다시 물었지만 작업자가 답하지 않았어요".to_string()),
                    );
                    Turn::Done(snapshot)
                }
                turn => turn,
            };
            match turn {
                Turn::Running(snapshot) => {
                    if snapshot.status == SessionStatus::NeedsReview {
                        asking.push(format!(
                            "{}: 확인 필요 — {}",
                            task_label(&state.snapshot, i),
                            snapshot.attention_reason.clone().unwrap_or_default()
                        ));
                    }
                    state.snapshot.tasks[i].status = Some(snapshot.status);
                }
                Turn::Done(snapshot) => {
                    state.snapshot.tasks[i].status = Some(snapshot.status);
                    // 요약은 일을 끝낸 턴의 답이다 (복기를 다시 물은 턴의 답이 아니라).
                    if !state.report_asked.contains_key(&session) {
                        state.snapshot.tasks[i].summary = Some(final_text(&snapshot));
                    }
                    if self.ask_for_report(state, &session) {
                        continue;
                    }
                    turned = true;
                    let (next, problem) = match self.merge_task(state, i) {
                        Ok(()) => (TaskState::Merged, None),
                        Err((stopped, problem)) => (stopped, Some(problem)),
                    };
                    let event = match (&problem, next) {
                        (None, _) => {
                            let what = format!(
                                "합침 · 파일 {}개",
                                state.snapshot.tasks[i].changed_files.len()
                            );
                            task_event(&state.snapshot, i, FlowEventKind::TaskMerged, &what)
                        }
                        (Some(problem), TaskState::Conflict) => task_event(
                            &state.snapshot,
                            i,
                            FlowEventKind::TaskConflict,
                            &format!("충돌 · {problem}"),
                        )
                        .error(),
                        (Some(problem), _) => task_event(
                            &state.snapshot,
                            i,
                            FlowEventKind::TaskFailed,
                            &format!("합치지 못함 · {problem}"),
                        )
                        .error(),
                    };
                    state.snapshot.record(event);
                    state.snapshot.tasks[i].state = next;
                    state.snapshot.tasks[i].problem = problem;
                }
                Turn::Broken(reason) => {
                    turned = true;
                    if let Ok(snapshot) = self.sessions.get_session(&session) {
                        state.snapshot.tasks[i].status = Some(snapshot.status);
                    }
                    let event = task_event(
                        &state.snapshot,
                        i,
                        FlowEventKind::TaskFailed,
                        &format!("멈춤 · {reason}"),
                    )
                    .error();
                    state.snapshot.record(event);
                    state.snapshot.tasks[i].state = TaskState::Failed;
                    state.snapshot.tasks[i].problem = Some(reason);
                }
            }
        }
        if turned {
            self.collect_deferred(&mut state.snapshot);
        }
        self.start_ready_tasks(state);
        let leader = self.step_advice(state);
        let mut problems = asking;
        problems.extend(stopped_problems(&state.snapshot));
        problems.extend(leader);
        state.snapshot.attention = (!problems.is_empty()).then(|| problems.join(" / "));
        if state.snapshot.tasks.iter().all(|t| t.state.is_settled()) {
            self.finish_work(state);
        }
    }

    /// 멈춘 작업(실패·충돌)이 생기면 리더에게 상황을 보내 조언을 받는다 (5-4, ADR-0009 결정 5).
    /// - 한 번에 한 번만 묻는다. 묻는 동안 새로 멈춘 작업은 다음 차례에 묻는다. 잘 끝난 작업으로는 부르지 않는다.
    /// - 리더는 자기 작업 폴더의 `.fit/advice.json`에 쓰고, FIT는 리더 턴이 끝나면 읽어 작업에 붙인다. 정하는 것은 사람이다.
    /// - 사람이 리더 터미널을 쓰는 중(작업 중·확인 필요)이면 끝날 때까지 기다렸다가 묻는다.
    /// - 묻는 동안 리더가 사람 확인을 기다리면 그 한 줄을 돌려준다 (흐름 `attention`에 붙인다).
    fn step_advice(&self, state: &mut FlowState) -> Option<String> {
        let leader = state.snapshot.planner_session.clone()?;
        if let Some(asked) = state.advising.clone() {
            let outcome = match self.turn_result(state, &leader) {
                Turn::Running(snapshot) => {
                    if !self.unheard(state, &snapshot) {
                        return (snapshot.status == SessionStatus::NeedsReview).then(|| {
                            format!(
                                "리더(멈춘 작업 조언 중)가 확인을 기다려요: {}",
                                snapshot.attention_reason.unwrap_or_default()
                            )
                        });
                    }
                    Err("리더가 FIT가 보낸 상황을 받지 못한 것 같아요 (리더 터미널에 다른 창이 떠 있을 수 있어요)".to_string())
                }
                Turn::Done(_) => self.read_advice(&state.snapshot, &leader),
                Turn::Broken(reason) => Err(format!("리더 세션이 멈췄어요: {reason}")),
            };
            state.advising = None;
            state.asked.remove(&leader);
            state.waiting_turns.remove(&leader);
            apply_advice(&mut state.snapshot, &asked, outcome);
            return None;
        }
        let stopped: Vec<usize> = (0..state.snapshot.tasks.len())
            .filter(|&i| {
                let task = &state.snapshot.tasks[i];
                matches!(task.state, TaskState::Failed | TaskState::Conflict)
                    && task.advice.is_none()
            })
            .collect();
        if stopped.is_empty() {
            return None;
        }
        let unavailable = |state: &mut FlowState, reason: &str| {
            for &i in &stopped {
                state.snapshot.tasks[i].advice = Some(TaskAdvice::unavailable(reason));
                let what = format!("리더 조언 못 받음 · {reason}");
                let event = task_event(&state.snapshot, i, FlowEventKind::AdviceUnavailable, &what)
                    .by(FIT)
                    .session(Some(&leader));
                state.snapshot.record(event);
            }
        };
        match self.sessions.get_session(&leader).map(|s| s.status) {
            Ok(SessionStatus::Unread | SessionStatus::Done) => {}
            Ok(SessionStatus::Working | SessionStatus::NeedsReview) => return None,
            Ok(SessionStatus::Failed | SessionStatus::Cancelled) | Err(_) => {
                unavailable(
                    state,
                    "리더 세션이 닫혀 있어 조언을 받지 못했어요 (FIT를 다시 켜면 닫혀요)",
                );
                return None;
            }
        }
        // 지난 조언 파일은 지운다 (이번 답과 섞이지 않게).
        if let Ok(path) = self.advice_path(&state.snapshot, &leader) {
            let _ = fs::remove_file(path);
        }
        let integration = self
            .manager(&state.snapshot)
            .ok()
            .and_then(|manager| integration_worktree(&manager, &state.snapshot).ok());
        let prompt = advice_prompt(&state.snapshot, &stopped, integration.as_ref());
        match self.ask_again(state, &leader, &prompt) {
            Ok(()) => {
                let now = Utc::now();
                for &i in &stopped {
                    state.snapshot.tasks[i].advice = Some(TaskAdvice {
                        state: AdviceState::Asking,
                        action: None,
                        note: String::new(),
                        at: now,
                    });
                }
                state.advising = Some(
                    stopped
                        .iter()
                        .map(|&i| state.snapshot.tasks[i].task.id.clone())
                        .collect(),
                );
                let names: Vec<String> =
                    stopped.iter().map(|i| format!("작업 {}", i + 1)).collect();
                state.snapshot.record(
                    FlowEvent::new(
                        FlowEventKind::AdviceAsked,
                        FIT,
                        format!("멈춘 작업을 리더에게 물음 · {}", names.join(", ")),
                    )
                    .session(Some(&leader)),
                );
            }
            Err(e) => unavailable(state, &format!("리더에게 묻지 못했어요: {}", e.message())),
        }
        None
    }

    fn advice_path(&self, flow: &FlowSnapshot, leader: &str) -> Result<PathBuf, String> {
        let manager = self.manager(flow).map_err(|e| e.message().to_string())?;
        Ok(manager.open(leader)?.path.join(ADVICE_FILE))
    }

    fn read_advice(&self, flow: &FlowSnapshot, leader: &str) -> Result<Vec<LeaderAdvice>, String> {
        let path = self.advice_path(flow, leader)?;
        let text = fs::read_to_string(&path)
            .map_err(|_| format!("리더가 {ADVICE_FILE}을 남기지 않았어요"))?;
        parse_advice(&text).map_err(|e| format!("리더의 {ADVICE_FILE}을 읽지 못했어요: {e}"))
    }

    /// 기다리던 작업 중 먼저 끝나야 할 작업이 모두 합쳐진 것을 시작한다.
    /// 지금 오케스트레이션 브랜치(앞 작업 결과가 합쳐진 곳) 위에서 시작하고, 프롬프트에 앞 작업 요약을 넣는다.
    fn start_ready_tasks(&self, state: &mut FlowState) {
        let merged = |flow: &FlowSnapshot, id: &str| {
            flow.tasks
                .iter()
                .any(|t| t.task.id == id && t.state == TaskState::Merged)
        };
        for i in 0..state.snapshot.tasks.len() {
            let task = &state.snapshot.tasks[i];
            if task.state != TaskState::Waiting
                || !task
                    .task
                    .depends_on
                    .iter()
                    .all(|dep| merged(&state.snapshot, dep))
            {
                continue;
            }
            let started = self
                .manager(&state.snapshot)
                .map_err(|e| e.message().to_string())
                .and_then(|manager| {
                    let integration = integration_worktree(&manager, &state.snapshot)?;
                    // 사람이 오케스트레이션 워크트리에서 고친 것도 보이게 먼저 커밋한다.
                    commit_by_hand(&manager, &integration)?;
                    Ok(integration.branch)
                })
                .and_then(|branch| {
                    let task = &state.snapshot.tasks[i];
                    let prompt = task_prompt(&state.snapshot.goal, &state.snapshot.tasks, i);
                    self.spawn_session(
                        &state.snapshot,
                        &task.agent,
                        &task.task.role,
                        prompt,
                        Some(&branch),
                        true,
                    )
                    .map_err(|e| e.message().to_string())
                });
            let task = &mut state.snapshot.tasks[i];
            let event = match started {
                Ok(session) => {
                    task.session_id = Some(session.clone());
                    task.status = Some(SessionStatus::Working);
                    task.state = TaskState::Running;
                    state.snapshot.sessions.push(session);
                    let what = format!(
                        "시작 · {} (먼저 끝나야 할 작업이 합쳐짐)",
                        agent_label(&state.snapshot.tasks[i].agent)
                    );
                    task_event(&state.snapshot, i, FlowEventKind::TaskStarted, &what)
                }
                Err(problem) => {
                    task.state = TaskState::Failed;
                    task.problem = Some(format!("작업을 시작하지 못했어요: {problem}"));
                    let what = format!("시작하지 못함 · {problem}");
                    task_event(&state.snapshot, i, FlowEventKind::TaskFailed, &what).error()
                }
            };
            state.snapshot.record(event);
        }
    }

    /// 모든 작업이 합쳐지거나 빠졌다: 합친 작업이 있고 결과 검토 담당이 있으면 검토, 아니면 Gate 2.
    fn finish_work(&self, state: &mut FlowState) {
        state.snapshot.attention = None;
        let branch = state.snapshot.integration_branch.clone();
        if let (Ok(manager), Some(branch)) = (self.manager(&state.snapshot), &branch) {
            state.snapshot.integration_files = manager
                .changed_between(&state.snapshot.base_commit, branch)
                .unwrap_or_default();
        }
        let count = |s: TaskState| state.snapshot.tasks.iter().filter(|t| t.state == s).count();
        let (merged, skipped) = (count(TaskState::Merged), count(TaskState::Skipped));
        let mut finished = format!("작업 끝 · 합침 {merged}개");
        if skipped > 0 {
            finished.push_str(&format!(" · 뺌 {skipped}개"));
        }
        state
            .snapshot
            .record(FlowEvent::new(FlowEventKind::WorkFinished, FIT, finished));
        let merged = merged > 0;
        match state.snapshot.result_reviewer.clone().filter(|_| merged) {
            Some(reviewer) => {
                let prompt = result_review_prompt(&state.snapshot);
                match self.spawn_session(
                    &state.snapshot,
                    &reviewer,
                    RESULT_REVIEW,
                    prompt,
                    branch.as_deref(),
                    true,
                ) {
                    Ok(review) => {
                        state.snapshot.sessions.push(review.clone());
                        state.snapshot.result_review_session = Some(review);
                        state.snapshot.stage = FlowStage::ResultReview;
                    }
                    Err(e) => {
                        state.snapshot.record(
                            FlowEvent::new(
                                FlowEventKind::ResultReviewed,
                                RESULT_REVIEW,
                                format!("결과 검토 세션을 띄우지 못함 · {}", e.message()),
                            )
                            .error(),
                        );
                        state.snapshot.result_review = Some(format!(
                            "(결과 검토 세션을 띄우지 못했습니다: {})",
                            e.message()
                        ));
                        state.snapshot.stage = FlowStage::Gate2;
                    }
                }
            }
            None => state.snapshot.stage = FlowStage::Gate2,
        }
    }

    /// 턴이 끝난 작업자가 복기 파일([`REPORT_FILE`])을 안 남겼으면 한 번만 더 시킨다 (ADR-0010).
    /// 시켰으면 true (그 턴이 끝날 때까지 합치지 않고 기다린다). 시키지 못한 이유는 복기에 남는다.
    fn ask_for_report(&self, state: &mut FlowState, session: &str) -> bool {
        if state.report_asked.contains_key(session) {
            return false;
        }
        let has_report = self
            .manager(&state.snapshot)
            .ok()
            .and_then(|manager| manager.open(session).ok())
            .is_none_or(|worktree| worktree.path.join(REPORT_FILE).is_file());
        if has_report {
            return false;
        }
        match self.ask_again(state, session, &report_reminder()) {
            Ok(()) => {
                state.report_asked.insert(session.to_string(), None);
                let mine = |t: &FlowTask| t.session_id.as_deref() == Some(session);
                if let Some(i) = state.snapshot.tasks.iter().position(mine) {
                    let event = task_event(
                        &state.snapshot,
                        i,
                        FlowEventKind::ReportAsked,
                        "복기를 한 번 더 물음",
                    )
                    .by(FIT);
                    state.snapshot.record(event);
                }
                true
            }
            Err(e) => {
                state.report_asked.insert(
                    session.to_string(),
                    Some(format!("다시 묻지 못했어요: {}", e.message())),
                );
                false
            }
        }
    }

    /// 작업자 작업 폴더의 복기 파일을 읽고 지운다 (커밋에 들어가지 않게). `.fit` 폴더가 비면 그 폴더도 지운다.
    fn take_report(&self, state: &FlowState, session: &str, folder: &Path) -> TaskReport {
        let path = folder.join(REPORT_FILE);
        let text = fs::read_to_string(&path);
        let _ = fs::remove_file(&path);
        if let Some(dir) = path.parent() {
            // 비어 있을 때만 지워진다.
            let _ = fs::remove_dir(dir);
        }
        match text {
            Ok(text) => parse_report(&text)
                .unwrap_or_else(|e| TaskReport::missing(format!("복기 파일을 읽지 못했어요: {e}"))),
            Err(_) => {
                let why = match state.report_asked.get(session) {
                    Some(Some(reason)) => format!(" ({reason})"),
                    Some(None) => " (한 번 더 물었어요)".to_string(),
                    None => String::new(),
                };
                TaskReport::missing(format!("작업자가 복기를 남기지 않았어요{why}"))
            }
        }
    }

    /// 턴이 끝난 작업자 `i`의 변경을 커밋하고 오케스트레이션 워크트리(`fit/<흐름 ID>`)에 합친다.
    /// 사람이 그 워크트리에서 직접 고친 것은 먼저 커밋해 둔다 (합치기가 그 변경 때문에 멈추지 않게).
    /// 합치지 못하면 그 작업이 멈출 상태(충돌·실패)와 이유를 돌려준다.
    fn merge_task(&self, state: &mut FlowState, i: usize) -> Result<(), (TaskState, String)> {
        let failed = |e: String| (TaskState::Failed, e);
        let manager = self
            .manager(&state.snapshot)
            .map_err(|e| failed(e.message().to_string()))?;
        let integration = integration_worktree(&manager, &state.snapshot).map_err(failed)?;
        commit_by_hand(&manager, &integration).map_err(failed)?;
        let session = state.snapshot.tasks[i]
            .session_id
            .clone()
            .unwrap_or_default();
        let worktree = manager
            .open(&session)
            .map_err(|e| failed(format!("작업자의 워크트리를 찾지 못했어요: {e}")))?;
        let title = one_line(&state.snapshot.tasks[i].task.title, 60);
        let mut report = if worktree.path.is_dir() {
            // 복기 파일은 커밋하기 전에 읽고 지운다 (합친 결과에 들어가지 않게).
            let report = self.take_report(state, &session, &worktree.path);
            manager
                .commit_all(&worktree, &format!("feat: {title} (FIT {session})"))
                .map_err(|e| failed(format!("작업자의 변경을 커밋하지 못했어요: {e}")))?;
            report
        } else {
            TaskReport::missing("작업 폴더가 없어 복기를 읽지 못했어요".to_string())
        };
        state.snapshot.tasks[i].branch = Some(worktree.branch.clone());
        // 작업이 시작한 곳(오케스트레이션 브랜치에서 갈라진 곳)부터 본다. 앞 작업 위에서 시작한 작업에
        // 앞 작업의 파일이 섞이지 않게 (흐름의 기준 커밋과 비교하면 섞인다).
        state.snapshot.tasks[i].changed_files = manager
            .changed_between(&integration.branch, &worktree.branch)
            .unwrap_or_default();
        if report.missing.is_none() {
            report.unexplained =
                unexplained_files(&report.intents, &state.snapshot.tasks[i].changed_files);
        }
        let event = task_event(
            &state.snapshot,
            i,
            FlowEventKind::TaskReported,
            &report_line(&report),
        );
        state.snapshot.record(event);
        state.snapshot.tasks[i].report = Some(report);
        let outcome = manager.merge_into(
            &integration,
            &worktree.branch,
            &format!("merge: 작업 {} {title}", i + 1),
        );
        state.snapshot.integration_branch = Some(integration.branch.clone());
        state.snapshot.integration_files = manager
            .changed_between(&state.snapshot.base_commit, &integration.branch)
            .unwrap_or_default();
        match outcome {
            Ok(MergeOutcome::Merged) => Ok(()),
            Ok(MergeOutcome::Conflict(files)) => Err((
                TaskState::Conflict,
                format!(
                    "합치다 충돌이 났어요: {}. 먼저 들어간 다른 작업이나 사람이 고친 것과 같은 곳을 고쳤어요.",
                    files.join(", ")
                ),
            )),
            Err(e) => Err(failed(e)),
        }
    }

    // ---- 세션 ----

    /// 흐름 세션들이 쓴 토큰을 작업마다(지난 시도 포함)·흐름 전체로 더한다.
    /// 목록에서 빠진 세션이 있으면 그 합은 지난 값을 그대로 둔다 (빠진 만큼 줄어들지 않게).
    fn collect_usage(&self, flow: &mut FlowSnapshot) {
        let sum = |ids: &mut dyn Iterator<Item = &String>| -> Option<Option<TokenUsage>> {
            let mut total: Option<TokenUsage> = None;
            for id in ids {
                if let Some(usage) = self.sessions.usage_of(id).ok()? {
                    *total.get_or_insert_default() += usage;
                }
            }
            Some(total)
        };
        for task in &mut flow.tasks {
            let mut ids = task
                .session_id
                .iter()
                .chain(task.attempts.iter().filter_map(|a| a.session_id.as_ref()));
            if let Some(total) = sum(&mut ids) {
                task.usage = total;
            }
        }
        if let Some(total) = sum(&mut flow.sessions.iter()) {
            flow.usage = total;
        }
    }

    /// 흐름 세션들이 사람 확인 대신 돌려받은 명령·질문(미룬 명령)을 모은다. 이미 모은 것은 다시 넣지 않는다.
    /// 리더는 사람과 계획을 짜는 자리라 묻는 대로 둔다(모을 것이 없다).
    fn collect_deferred(&self, flow: &mut FlowSnapshot) {
        for session in flow.sessions.clone() {
            if flow.planner_session.as_deref() == Some(session.as_str()) {
                continue;
            }
            let Ok(snapshot) = self.sessions.get_session(&session) else {
                continue;
            };
            if snapshot.deferred.is_empty() {
                continue;
            }
            let (task_id, role) = flow.role_of(&session);
            for call in snapshot.deferred {
                if !flow
                    .deferred
                    .iter()
                    .any(|d| d.session_id == session && d.call == call)
                {
                    flow.deferred.push(FlowDeferred {
                        task_id: task_id.clone(),
                        role: role.clone(),
                        session_id: session.clone(),
                        call,
                    });
                }
            }
        }
    }

    /// 흐름 세션 하나를 띄운다. 리더가 아니면(작업자·검토 담당) 사람을 기다리지 않는 세션이다 (`no_wait`, 5-3):
    /// 사람 확인 명령·질문은 실행하지 않고 돌려보내고, FIT는 그것을 미룬 명령으로 모은다([`Self::collect_deferred`]).
    fn spawn_session(
        &self,
        flow: &FlowSnapshot,
        agent: &AgentChoice,
        role: &str,
        prompt: String,
        base_ref: Option<&str>,
        no_wait: bool,
    ) -> Result<String, FlowError> {
        self.sessions
            .start_session(NewSession {
                adapter_id: Some(agent.adapter_id.clone()),
                project_id: Some(flow.project_id.clone()),
                base_ref: Some(base_ref.unwrap_or(&flow.base_commit).to_string()),
                model: agent.model.clone(),
                title: Some(format!("[{role}] {}", one_line(&flow.goal, 40))),
                prompt: Some(prompt),
                // 작업자들이 동시에 일하므로 오케스트레이션은 늘 세션 전용 작업 폴더.
                workspace: Some(WorkspaceKind::Worktree),
                no_wait,
                ..Default::default()
            })
            .map(|s| s.id)
            .map_err(|e| FlowError::BadRequest(format!("{role} 세션을 띄우지 못했습니다: {e}")))
    }

    /// 이미 돌고 있는 세션의 터미널에 다시 시킨다.
    fn ask_again(
        &self,
        state: &mut FlowState,
        session: &str,
        message: &str,
    ) -> Result<(), FlowError> {
        // 메시지로 받는 세션은 보내자마자 새 턴이 시작될 수 있어, 보내기 전에 센다.
        let turns = self.completed_turns(session);
        let started = self
            .sessions
            .get_session(session)
            .map(|s| count_events(&s, "TurnStarted"))
            .unwrap_or(0);
        let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
        match self.terminals.get(session) {
            Some(terminal) => {
                if terminal.exit_code().is_some() {
                    return Err(FlowError::Conflict(format!(
                        "세션 {session}의 터미널이 꺼져 있어 다시 시킬 수 없습니다."
                    )));
                }
                terminal
                    .write_input(line.as_bytes())
                    .and_then(|()| {
                        // 입력을 다 받은 뒤 보내도록 잠깐 기다렸다가 Enter.
                        thread::sleep(Duration::from_millis(150));
                        terminal.write_input(b"\r")
                    })
                    .map_err(FlowError::Conflict)?;
            }
            // 터미널 세션인데 터미널이 없으면 FIT를 다시 켜며 닫힌 것이다.
            None if self.is_terminal_session(session) => {
                return Err(FlowError::Conflict(format!(
                    "세션 {session}의 터미널이 닫혀 있어 다시 시킬 수 없어요 (FIT를 다시 켜면 닫혀요). 그 세션을 이어 가기로 연 뒤 다시 해 주세요."
                )));
            }
            // 터미널이 없는 세션(ACP)은 메시지로 보낸다.
            None => self.sessions.send_message(session, &line).map_err(|e| {
                FlowError::Conflict(format!("세션 {session}에 다시 시키지 못했습니다: {e}"))
            })?,
        }
        state.waiting_turns.insert(session.to_string(), turns);
        state
            .asked
            .insert(session.to_string(), (Instant::now(), started));
        Ok(())
    }

    /// 다시 시켰는데 정해진 시간 안에 새 턴이 시작되지 않았는지. 새 턴이 시작됐으면 기록을 지운다.
    fn unheard(&self, state: &mut FlowState, snapshot: &SessionSnapshot) -> bool {
        let Some(&(when, started)) = state.asked.get(&snapshot.id) else {
            return false;
        };
        if count_events(snapshot, "TurnStarted") > started {
            state.asked.remove(&snapshot.id);
            return false;
        }
        when.elapsed() >= self.ask_timeout
    }

    fn turn_result(&self, state: &mut FlowState, session: &str) -> Turn {
        let snapshot = match self.sessions.get_session(session) {
            Ok(snapshot) => snapshot,
            Err(e) => return Turn::Broken(e.to_string()),
        };
        match snapshot.status {
            SessionStatus::Failed => Turn::Broken(format!(
                "실패 — {}",
                snapshot.attention_reason.clone().unwrap_or_default()
            )),
            SessionStatus::Cancelled => Turn::Broken(match snapshot.attention_reason.as_deref() {
                Some(reason) if !reason.trim().is_empty() => format!("취소됨 — {reason}"),
                _ => "취소됨".to_string(),
            }),
            SessionStatus::Unread | SessionStatus::Done => {
                let waited = state.waiting_turns.get(session).copied();
                match waited {
                    Some(before) if count_completed(&snapshot) <= before => Turn::Running(snapshot),
                    _ => {
                        state.waiting_turns.remove(session);
                        Turn::Done(snapshot)
                    }
                }
            }
            SessionStatus::Working | SessionStatus::NeedsReview => Turn::Running(snapshot),
        }
    }

    fn is_terminal_session(&self, session: &str) -> bool {
        let Ok(snapshot) = self.sessions.get_session(session) else {
            return false;
        };
        self.sessions
            .list_adapters()
            .iter()
            .any(|a| a.id == snapshot.adapter_id && a.terminal)
    }

    fn completed_turns(&self, session: &str) -> usize {
        self.sessions
            .get_session(session)
            .map(|s| count_completed(&s))
            .unwrap_or(0)
    }

    fn read_plan(&self, flow: &FlowSnapshot, session: &str) -> Result<Plan, String> {
        let manager = self.manager(flow).map_err(|e| e.message().to_string())?;
        let worktree = manager.open(session)?;
        let path = worktree.path.join(PLAN_FILE);
        let text = fs::read_to_string(&path).map_err(|_| format!("{PLAN_FILE} 파일이 없습니다"))?;
        parse_plan(&text)
    }

    fn close_sessions(&self, flow: &FlowSnapshot) {
        for session in &flow.sessions {
            let _ = self.sessions.cancel_session(session);
        }
    }

    fn manager(&self, flow: &FlowSnapshot) -> Result<Arc<WorktreeManager>, FlowError> {
        self.projects
            .get(Some(&flow.project_id))
            .map(|(_, manager)| manager)
            .map_err(|e| FlowError::NotFound(e.message().to_string()))
    }

    fn check_agent(&self, role: &str, choice: &AgentChoice) -> Result<(), FlowError> {
        let adapters = self.sessions.list_adapters();
        let adapter = adapters
            .iter()
            .find(|a| a.id == choice.adapter_id)
            .ok_or_else(|| {
                FlowError::BadRequest(format!("{role}: 없는 AI입니다 ({})", choice.adapter_id))
            })?;
        if !adapter.terminal && !adapter.messages {
            return Err(FlowError::BadRequest(format!(
                "{role}: {}는 이어서 시킬 수 없는 AI라 흐름에 쓸 수 없습니다.",
                adapter.display_name
            )));
        }
        if let Some(model) = choice.model.as_deref().filter(|m| !m.trim().is_empty())
            && !adapter.models.is_empty()
            && !adapter.models.iter().any(|m| m == model)
        {
            return Err(FlowError::BadRequest(format!(
                "{role}: {}에 없는 모델입니다 ({model})",
                adapter.display_name
            )));
        }
        Ok(())
    }

    fn flow(&self, id: &str) -> Result<Arc<Flow>, FlowError> {
        lock(&self.flows)
            .get(id)
            .cloned()
            .ok_or_else(|| FlowError::NotFound(format!("흐름을 찾을 수 없습니다: {id}")))
    }

    fn remember(&self, update: impl FnOnce(&mut RoleDefaults)) {
        let mut defaults = lock(&self.defaults);
        update(&mut defaults);
        if let Some(path) = &self.defaults_store {
            if let Some(dir) = path.parent() {
                let _ = fs::create_dir_all(dir);
            }
            if let Ok(text) = serde_json::to_string_pretty(&*defaults)
                && let Err(e) = fs::write(path, text)
            {
                tracing::warn!("역할 기본값을 저장하지 못했습니다: {e}");
            }
        }
    }
}

enum Turn {
    Running(SessionSnapshot),
    Done(SessionSnapshot),
    Broken(String),
}

fn count_completed(snapshot: &SessionSnapshot) -> usize {
    count_events(snapshot, "TurnCompleted")
}

fn count_events(snapshot: &SessionSnapshot, event_type: &str) -> usize {
    snapshot
        .logs
        .iter()
        .filter(|l| l.event_type == event_type)
        .count()
}

fn final_text(snapshot: &SessionSnapshot) -> String {
    snapshot
        .final_message
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| "(마지막 답변이 없습니다)".to_string())
}

/// 흐름 기록 하나를 `<dir>/<흐름 ID>.json`에 쓴다. 임시 파일에 다 쓴 뒤 이름을 바꿔 반쯤 쓴 파일이 남지 않게 한다.
fn save_flow(dir: &Path, snapshot: &FlowSnapshot) -> Result<(), String> {
    validate_session_id(&snapshot.id)?;
    let text = serde_json::to_string_pretty(snapshot).map_err(|e| e.to_string())?;
    fs::create_dir_all(dir).map_err(|e| format!("폴더를 만들지 못했습니다: {e}"))?;
    let file = dir.join(format!("{}.json", snapshot.id));
    let temp = file.with_extension("json.tmp");
    fs::write(&temp, text).map_err(|e| format!("파일을 쓰지 못했습니다: {e}"))?;
    fs::rename(&temp, &file).map_err(|e| format!("파일을 바꾸지 못했습니다: {e}"))
}

/// `dir`에 남아 있는 흐름 기록을 모두 읽는다. 읽지 못한 파일은 경고만 남기고 건너뛴다.
fn load_flows(dir: &Path) -> Vec<FlowSnapshot> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut flows = Vec::new();
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let parsed = fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_str::<FlowSnapshot>(&text).map_err(|e| e.to_string()))
            .and_then(|flow| validate_session_id(&flow.id).map(|()| flow));
        match parsed {
            Ok(flow) => flows.push(flow),
            Err(e) => tracing::warn!("흐름 기록을 읽지 못해 건너뜁니다 ({}): {e}", path.display()),
        }
    }
    flows
}

/// 계획 JSON을 읽는다. 앞뒤 설명이나 코드 블록 표시가 섞여 있어도 첫 `{`부터 마지막 `}`까지를 읽는다.
pub fn parse_plan(text: &str) -> Result<Plan, String> {
    let start = text.find('{').ok_or("JSON이 없습니다")?;
    let end = text.rfind('}').ok_or("JSON이 끝나지 않았습니다")?;
    let value: Value =
        serde_json::from_str(&text[start..=end]).map_err(|e| format!("JSON 오류: {e}"))?;
    let mut plan: Plan =
        serde_json::from_value(value).map_err(|e| format!("모양이 다릅니다: {e}"))?;
    plan.tasks.retain(|t| !t.title.trim().is_empty());
    if plan.tasks.is_empty() {
        return Err("작업(tasks)이 비어 있습니다".to_string());
    }
    if plan.tasks.len() > MAX_TASKS {
        return Err(format!(
            "작업이 {}개라 너무 많습니다 ({MAX_TASKS}개까지)",
            plan.tasks.len()
        ));
    }
    let mut seen: Vec<&str> = Vec::new();
    for task in &plan.tasks {
        let id = task.id.trim();
        if !id.is_empty() {
            if seen.contains(&id) {
                return Err(format!("작업 id가 겹칩니다 ({id})"));
            }
            seen.push(id);
        }
    }
    assign_ids(&mut plan.tasks);
    check_dependencies(&mut plan.tasks)?;
    Ok(plan)
}

/// 작업 의존성(`dependsOn`)을 다듬고 확인한다: 빈칸·겹친 ID는 정리하고, 없는 작업·자기 자신·순환이면 거절한다.
/// ID는 먼저 붙어 있어야 한다 ([`assign_ids`]).
pub fn check_dependencies(tasks: &mut [PlanTask]) -> Result<(), String> {
    let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
    for task in tasks.iter_mut() {
        let mut deps: Vec<String> = Vec::new();
        for dep in &task.depends_on {
            let dep = dep.trim();
            if dep.is_empty() || deps.iter().any(|d| d == dep) {
                continue;
            }
            if dep == task.id {
                return Err(format!("작업 {}: 자기 자신을 기다려요", task.id));
            }
            if !ids.iter().any(|id| id == dep) {
                return Err(format!(
                    "작업 {}: 기다리는 작업({dep})이 계획에 없어요",
                    task.id
                ));
            }
            deps.push(dep.to_string());
        }
        task.depends_on = deps;
    }
    // 기다릴 게 없는 작업부터 지워 나가서 남는 작업이 있으면 서로 기다리는 것(순환)이다.
    let mut ready: Vec<&str> = Vec::new();
    loop {
        let before = ready.len();
        for task in tasks.iter() {
            if !ready.contains(&task.id.as_str())
                && task.depends_on.iter().all(|d| ready.contains(&d.as_str()))
            {
                ready.push(&task.id);
            }
        }
        if ready.len() == before {
            break;
        }
    }
    if ready.len() < tasks.len() {
        let stuck: Vec<&str> = tasks
            .iter()
            .map(|t| t.id.as_str())
            .filter(|id| !ready.contains(id))
            .collect();
        return Err(format!(
            "작업끼리 서로 기다려서 시작할 수 없어요 (순환): {}",
            stuck.join(", ")
        ));
    }
    Ok(())
}

/// 작업 `i`를 (거쳐서라도) 기다리는 작업들.
fn descendants(tasks: &[PlanTask], i: usize) -> Vec<usize> {
    let mut found: Vec<usize> = Vec::new();
    let mut frontier = vec![tasks[i].id.clone()];
    while let Some(id) = frontier.pop() {
        for (j, task) in tasks.iter().enumerate() {
            if j != i && !found.contains(&j) && task.depends_on.contains(&id) {
                found.push(j);
                frontier.push(task.id.clone());
            }
        }
    }
    found.sort_unstable();
    found
}

/// 작업 ID 길이 상한.
const ID_MAX: usize = 16;

/// 작업마다 ID를 붙인다: 쓸 수 있는 ID(영문·숫자·`-`·`_`, 16자까지, 앞 작업과 안 겹침)는 그대로 두고,
/// 비었거나 못 쓰는 ID는 아직 안 쓴 `t<번호>`로 바꾼다 (번호는 작업 순서부터 찾는다).
pub fn assign_ids(tasks: &mut [PlanTask]) {
    let usable = |id: &str| {
        !id.is_empty()
            && id.len() <= ID_MAX
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    let mut taken: Vec<String> = Vec::new();
    for task in tasks.iter_mut() {
        let id = task.id.trim().to_string();
        if usable(&id) && !taken.contains(&id) {
            task.id = id;
        } else {
            task.id = String::new();
        }
        taken.push(task.id.clone());
    }
    for (i, task) in tasks.iter_mut().enumerate() {
        if task.id.is_empty() {
            let id = (i + 1..)
                .map(|n| format!("t{n}"))
                .find(|id| !taken.contains(id))
                .unwrap_or_default();
            taken[i] = id.clone();
            task.id = id;
        }
    }
}

/// 사람이 다시 하거나 뺄 수 있는 작업의 자리: 작업 단계이고, 아직 합치거나 빼지 않은 작업이어야 한다.
/// 앞 작업을 기다리는 작업은 `waiting_ok`일 때만 (빼기는 되고, 다시 하기는 아직 시작 전이라 안 된다).
fn open_task(
    flow: &FlowSnapshot,
    task_id: &str,
    verb: &str,
    waiting_ok: bool,
) -> Result<usize, FlowError> {
    if flow.stage != FlowStage::Working {
        return Err(FlowError::Conflict(format!(
            "지금은 작업을 {verb} 단계가 아니에요 ({:?}).",
            flow.stage
        )));
    }
    let i = flow
        .tasks
        .iter()
        .position(|t| t.task.id == task_id)
        .ok_or_else(|| FlowError::NotFound(format!("작업을 찾을 수 없어요: {task_id}")))?;
    match flow.tasks[i].state {
        TaskState::Merged => Err(FlowError::Conflict(format!(
            "{}은 이미 합친 작업이에요.",
            task_label(flow, i)
        ))),
        TaskState::Skipped => Err(FlowError::Conflict(format!(
            "{}은 이미 뺀 작업이에요.",
            task_label(flow, i)
        ))),
        TaskState::Waiting if !waiting_ok => Err(FlowError::Conflict(format!(
            "{}은 앞 작업을 기다리는 중이라 아직 시작하지 않았어요.",
            task_label(flow, i)
        ))),
        TaskState::Waiting | TaskState::Running | TaskState::Failed | TaskState::Conflict => Ok(i),
    }
}

/// 리더에게 물었던 작업들에 답을 붙인다. 그사이 사람이 다시 하거나 뺀 작업(더는 묻는 중이 아님)은 건드리지 않는다.
fn apply_advice(
    flow: &mut FlowSnapshot,
    asked: &[String],
    outcome: Result<Vec<LeaderAdvice>, String>,
) {
    let leader = flow.planner_session.clone();
    for i in 0..flow.tasks.len() {
        let task = &mut flow.tasks[i];
        let asking = task
            .advice
            .as_ref()
            .is_some_and(|a| a.state == AdviceState::Asking);
        if !asking || !asked.contains(&task.task.id) {
            continue;
        }
        let advice = match &outcome {
            Ok(list) => match list.iter().find(|a| a.task_id == task.task.id) {
                Some(advice) => TaskAdvice {
                    state: AdviceState::Ready,
                    action: Some(advice.action),
                    note: advice.note.clone(),
                    at: Utc::now(),
                },
                None => TaskAdvice::unavailable("리더가 이 작업에 대한 조언을 남기지 않았어요"),
            },
            Err(reason) => TaskAdvice::unavailable(reason),
        };
        let event = match advice.action {
            Some(action) => {
                let mut what = format!("리더 조언 · {}", advice_action_label(action));
                if !advice.note.trim().is_empty() {
                    what.push_str(&format!(" — {}", one_line(&advice.note, 140)));
                }
                task_event(flow, i, FlowEventKind::AdviceReady, &what).by(LEADER)
            }
            None => {
                let what = format!("리더 조언 못 받음 · {}", advice.note);
                task_event(flow, i, FlowEventKind::AdviceUnavailable, &what).by(FIT)
            }
        };
        flow.tasks[i].advice = Some(advice);
        flow.record(FlowEvent {
            session_id: leader.clone(),
            ..event
        });
    }
}

/// 리더의 `.fit/advice.json`을 읽는다. 목록(`[{taskId, action, note}]`), 하나(`{taskId, …}`),
/// `{"advice": [...]}` 모두 받는다. 앞뒤 설명은 건너뛰고, `action`(retry·skip·wait, 대소문자 무관)이 다른 항목은 뺀다.
pub fn parse_advice(text: &str) -> Result<Vec<LeaderAdvice>, String> {
    let start = text.find(['[', '{']).ok_or("JSON이 없습니다")?;
    let end = text.rfind([']', '}']).ok_or("JSON이 끝나지 않았습니다")?;
    if end < start {
        return Err("JSON이 끝나지 않았습니다".to_string());
    }
    let value: Value =
        serde_json::from_str(&text[start..=end]).map_err(|e| format!("JSON 오류: {e}"))?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(ref map) => match map.get("advice") {
            Some(Value::Array(items)) => items.clone(),
            _ => vec![value],
        },
        _ => Vec::new(),
    };
    let advice: Vec<LeaderAdvice> = items
        .iter()
        .filter_map(|item| {
            let task_id = item["taskId"].as_str()?.trim().to_string();
            let action = match item["action"]
                .as_str()?
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "retry" => AdviceAction::Retry,
                "skip" => AdviceAction::Skip,
                "wait" => AdviceAction::Wait,
                _ => return None,
            };
            let note = item["note"].as_str().unwrap_or_default().trim();
            let note = if note.chars().count() > ADVICE_NOTE_MAX {
                format!(
                    "{}…",
                    note.chars().take(ADVICE_NOTE_MAX).collect::<String>()
                )
            } else {
                note.to_string()
            };
            (!task_id.is_empty()).then_some(LeaderAdvice {
                task_id,
                action,
                note,
            })
        })
        .collect();
    if advice.is_empty() {
        return Err("taskId와 action(retry·skip·wait)이 있는 조언이 없습니다".to_string());
    }
    Ok(advice)
}

/// 작업자의 `.fit/report.json`을 읽는다 (ADR-0010). `{decisions, intents, checks}`와 `{"report": {...}}`를 받고,
/// 앞뒤 설명은 건너뛴다. 판단은 글 하나만 있어도 되고, 의도는 `{파일: 이유}` 모양도 받는다.
/// 판단·확인할 곳은 [`REPORT_ITEMS_MAX`]개, 의도는 [`REPORT_INTENTS_MAX`]개, 글은 [`REPORT_TEXT_MAX`]자까지 줄인다.
pub fn parse_report(text: &str) -> Result<TaskReport, String> {
    let start = text.find('{').ok_or("JSON이 없습니다")?;
    let end = text.rfind('}').ok_or("JSON이 끝나지 않았습니다")?;
    if end < start {
        return Err("JSON이 끝나지 않았습니다".to_string());
    }
    let value: Value =
        serde_json::from_str(&text[start..=end]).map_err(|e| format!("JSON 오류: {e}"))?;
    let value = match value.get("report") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => value,
    };
    let clip = |text: &str| one_line(text, REPORT_TEXT_MAX);
    // 글이거나 글 목록이면 이어 붙인다 (버린 방법을 목록으로 적는 경우).
    let words = |value: &Value| -> String {
        match value {
            Value::String(s) => clip(s),
            Value::Array(items) => clip(
                &items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            _ => String::new(),
        }
    };
    let first = |item: &Value, keys: &[&str]| -> String {
        keys.iter()
            .map(|k| words(&item[*k]))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let list = |key: &str| -> Vec<Value> {
        match &value[key] {
            Value::Array(items) => items.clone(),
            _ => Vec::new(),
        }
    };
    let decisions = list("decisions")
        .iter()
        .filter_map(|item| {
            let decision = match item {
                Value::String(s) => ReportDecision {
                    choice: clip(s),
                    ..Default::default()
                },
                _ => ReportDecision {
                    choice: first(item, &["choice", "decision", "chose"]),
                    rejected: first(item, &["rejected", "instead", "alternatives"]),
                    why: first(item, &["why", "reason"]),
                },
            };
            (!decision.choice.is_empty()).then_some(decision)
        })
        .take(REPORT_ITEMS_MAX)
        .collect();
    let intents = match &value["intents"] {
        Value::Object(map) => map
            .iter()
            .map(|(file, why)| ReportIntent {
                file: clip(file),
                why: words(why),
            })
            .collect::<Vec<_>>(),
        _ => list("intents")
            .iter()
            .map(|item| ReportIntent {
                file: first(item, &["file", "path"]),
                why: first(item, &["why", "reason", "intent"]),
            })
            .collect(),
    }
    .into_iter()
    // 복기 파일 자신은 바꾼 파일이 아니다 (다시 물으면 작업자가 이것도 적었다, 실제 확인).
    .filter(|intent| {
        let path = report_path(&intent.file);
        !path.is_empty() && path != REPORT_FILE && !path.ends_with(&format!("/{REPORT_FILE}"))
    })
    .take(REPORT_INTENTS_MAX)
    .collect();
    let checks = list("checks")
        .iter()
        .map(|item| match item {
            Value::String(s) => clip(s),
            _ => first(item, &["text", "check", "what", "where"]),
        })
        .filter(|s| !s.is_empty())
        .take(REPORT_ITEMS_MAX)
        .collect();
    Ok(TaskReport {
        decisions,
        intents,
        checks,
        unexplained: Vec::new(),
        missing: None,
        at: Utc::now(),
    })
}

/// 복기 파일 경로를 저장소 기준 `/` 경로로 맞춘다 (`./a`, `a\b`, 작업 폴더 절대 경로 등).
fn report_path(file: &str) -> String {
    file.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

/// 바꾼 파일 중 의도를 안 적은 것. 의도의 경로가 그 파일이거나 그 파일로 끝나면(절대 경로) 적은 것으로,
/// `/`로 끝나는 폴더 경로면 그 아래 파일 모두를 적은 것으로 본다.
fn unexplained_files(intents: &[ReportIntent], changed: &[String]) -> Vec<String> {
    let paths: Vec<String> = intents.iter().map(|i| report_path(&i.file)).collect();
    changed
        .iter()
        .filter(|file| {
            !paths.iter().any(|p| {
                p == *file
                    || p.ends_with(&format!("/{file}"))
                    || (p.ends_with('/') && file.starts_with(p.as_str()))
            })
        })
        .cloned()
        .collect()
}

/// Gate 2에서 기준 브랜치에 합치는 커밋 메시지. 합친 작업의 복기(판단·확인할 곳)를 본문에 남겨,
/// 나중에 `git log`만 봐도 왜 그렇게 했는지 되짚을 수 있게 한다 (ADR-0010).
pub fn merge_message(flow: &FlowSnapshot) -> String {
    let mut message = format!("feat: {} (FIT {})", one_line(&flow.goal, 60), flow.id);
    let mut decisions = Vec::new();
    let mut checks = Vec::new();
    for task in flow.tasks.iter().filter(|t| t.state == TaskState::Merged) {
        let Some(report) = &task.report else {
            continue;
        };
        let who = format!("[{} {}]", task.task.id, task.task.role);
        for d in &report.decisions {
            decisions.push(format!("- {who} {}", decision_text(d)));
        }
        for check in &report.checks {
            checks.push(format!("- {who} {check}"));
        }
    }
    if !decisions.is_empty() {
        message.push_str(&format!(
            "\n\n작업자가 정한 것 (FIT 복기)\n{}",
            decisions.join("\n")
        ));
    }
    if !checks.is_empty() {
        message.push_str(&format!("\n\n확인할 곳\n{}", checks.join("\n")));
    }
    message
}

/// 판단 하나를 한 줄로: `고른 것 (버림: 버린 것) — 이유`.
fn decision_text(d: &ReportDecision) -> String {
    let mut text = d.choice.clone();
    if !d.rejected.is_empty() {
        text.push_str(&format!(" (버림: {})", d.rejected));
    }
    if !d.why.is_empty() {
        text.push_str(&format!(" — {}", d.why));
    }
    text
}

/// 화면·알림에서 작업을 부르는 이름: `작업 N (제목)`.
fn task_label(flow: &FlowSnapshot, i: usize) -> String {
    format!("작업 {} ({})", i + 1, flow.tasks[i].task.title)
}

/// 흐름 사건 글에 쓰는 AI 이름: `어댑터` 또는 `어댑터 모델`.
fn agent_label(agent: &AgentChoice) -> String {
    match &agent.model {
        Some(model) => format!("{} {model}", agent.adapter_id),
        None => agent.adapter_id.clone(),
    }
}

/// 작업 `i`에 관한 흐름 사건 (담당은 그 작업의 `role`, 글은 `작업 N …`).
fn task_event(flow: &FlowSnapshot, i: usize, kind: FlowEventKind, what: &str) -> FlowEvent {
    let task = &flow.tasks[i];
    FlowEvent::new(kind, &task.task.role, format!("작업 {} {what}", i + 1)).task(task)
}

/// 복기 한 줄: 받았으면 개수, 못 받았으면 그 이유.
fn report_line(report: &TaskReport) -> String {
    if let Some(missing) = &report.missing {
        return format!("복기 없음 · {missing}");
    }
    let mut line = format!(
        "복기 · 판단 {} · 의도 {} · 확인할 곳 {}",
        report.decisions.len(),
        report.intents.len(),
        report.checks.len()
    );
    if !report.unexplained.is_empty() {
        line.push_str(&format!(
            " · 의도 안 적은 파일 {}",
            report.unexplained.len()
        ));
    }
    line
}

/// 흐름 시작 사건. 이 기록이 없던 옛 흐름은 타임라인에서 시작 시각으로 만들어 넣는다.
fn started_event(flow: &FlowSnapshot) -> FlowEvent {
    let mut event = FlowEvent::new(
        FlowEventKind::FlowStarted,
        HUMAN,
        format!("흐름 시작 · {}", one_line(&flow.goal, 100)),
    );
    event.at = flow.created_at;
    event
}

fn advice_action_label(action: AdviceAction) -> &'static str {
    match action {
        AdviceAction::Retry => "다시 하기",
        AdviceAction::Skip => "빼기",
        AdviceAction::Wait => "기다리기",
    }
}

/// 멈춘 작업(실패·충돌)마다 한 줄. 없으면 None.
fn stopped_problems(flow: &FlowSnapshot) -> Option<String> {
    let lines: Vec<String> = flow
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| matches!(t.state, TaskState::Failed | TaskState::Conflict))
        .map(|(i, t)| {
            format!(
                "{}: {}",
                task_label(flow, i),
                t.problem.as_deref().unwrap_or("멈췄어요")
            )
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join(" / "))
}

/// 흐름의 오케스트레이션 워크트리. 이 워크트리를 처음부터 만들기 전에 시작한 흐름이면 여기서 만든다.
fn integration_worktree(
    manager: &WorktreeManager,
    flow: &FlowSnapshot,
) -> Result<Worktree, String> {
    match manager.open(&flow.id) {
        Ok(worktree) if worktree.path.is_dir() => Ok(worktree),
        Ok(worktree) => Err(format!(
            "오케스트레이션 워크트리 폴더가 없어요: {}. 흐름을 종료하고 다시 시작해 주세요.",
            worktree.path.display()
        )),
        Err(_) => manager
            .create_from(&flow.id, Some(&flow.base_commit))
            .map_err(|e| format!("오케스트레이션 워크트리를 만들지 못했어요: {e}")),
    }
}

/// 사람이 오케스트레이션 워크트리에서 직접 고치고 커밋하지 않은 것을 커밋한다.
fn commit_by_hand(manager: &WorktreeManager, integration: &Worktree) -> Result<(), String> {
    manager
        .commit_all(
            integration,
            &format!(
                "chore: 사람이 직접 고친 것 (FIT {})",
                integration.session_id
            ),
        )
        .map(|_| ())
        .map_err(|e| format!("오케스트레이션 워크트리에서 고친 것을 커밋하지 못했어요: {e}"))
}

/// 작업의 담당 이름: 승인할 때 온 이름 → 같은 제목의 계획 작업에 리더가 붙인 이름 → "작업 N". 길면 자른다.
fn task_role(task: &PlanTask, planned: &[PlanTask], index: usize) -> String {
    std::iter::once(task.role.as_str())
        .chain(
            planned
                .iter()
                .filter(|p| p.title.trim() == task.title.trim())
                .map(|p| p.role.as_str()),
        )
        .map(|role| one_line(role, ROLE_MAX))
        .find(|role| !role.is_empty())
        .unwrap_or_else(|| format!("작업 {}", index + 1))
}

fn one_line(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        line
    } else {
        format!("{}…", line.chars().take(max).collect::<String>())
    }
}

// ---- 프롬프트 ----

pub fn planner_prompt(goal: &str) -> String {
    format!(
        "당신은 FIT 멀티 에이전트 작업의 '리더'입니다. 코드는 고치지 말고 계획만 세우세요.\n\
         목표: {goal}\n\
         1. 저장소를 살펴보고 목표를 1~4개 작업으로 나누세요. 작업마다 다른 작업자가 맡고, 기다릴 작업이 없는 작업들은 동시에 시작하므로 그런 작업끼리는 같은 파일을 고치지 않게 나누세요.\n\
         2. 앞 작업의 결과(새 파일·함수 등)가 있어야 할 수 있는 작업은 dependsOn에 그 작업의 id를 적으세요. 그 작업은 앞 작업이 끝나 합쳐진 뒤 그 결과 위에서 시작합니다. 필요 없으면 빈 목록으로 두세요.\n\
         3. 계획을 이 작업 폴더의 {PLAN_FILE} 파일에 아래 JSON 모양으로 저장하세요 (폴더가 없으면 만드세요). id는 t1, t2…처럼 붙이세요.\n\
         {{\"summary\": \"전체 계획 한두 문장\", \"tasks\": [{{\"id\": \"t1\", \"title\": \"작업 제목\", \"role\": \"짧은 담당 이름 (예: 검색 담당)\", \"detail\": \"무엇을 어떻게 할지\", \"files\": [\"고칠 파일 경로\"], \"doneWhen\": \"다 됐다고 볼 기준\", \"dependsOn\": []}}]}}\n\
         4. role은 사람이 화면에서 작업자를 알아보는 이름입니다. 하는 일을 '○○ 담당'처럼 10자 안쪽으로 붙이세요.\n\
         5. 저장했으면 계획을 한두 문장으로 요약해 답하세요."
    )
}

fn plan_text(flow: &FlowSnapshot) -> String {
    flow.plan
        .as_ref()
        .and_then(|p| serde_json::to_string_pretty(p).ok())
        .unwrap_or_default()
}

/// 작업자에게: 사람을 기다리지 않는다 (5-3, 안전장치가 사람 확인 명령·질문을 돌려보낸다).
const NO_WAIT_NOTE: &str = "사람에게 묻거나 허락을 기다리지 마세요: 사람 확인이 필요한 명령(설치·삭제·파일로 내보내기 등)과 질문은 FIT가 실행하지 않고 돌려보내요. 그런 명령 없이 할 수 있는 방법으로 하고, 꼭 필요한 명령은 마지막 답에 이유와 함께 적으세요.";
/// 복기 파일 모양 (작업자 프롬프트·다시 물을 때 같이 쓴다).
const REPORT_SHAPE: &str = "{\"decisions\": [{\"choice\": \"고른 방법\", \"rejected\": \"버린 방법\", \"why\": \"이유\"}], \"intents\": [{\"file\": \"바꾼 파일 경로\", \"why\": \"왜 바꿨는지 한 줄\"}], \"checks\": [\"사람이 꼭 확인할 곳이나 깔고 간 가정\"]}";

/// 작업자에게: 끝내기 직전에 복기를 남긴다 (ADR-0010).
fn report_note() -> String {
    format!(
        "끝내기 직전에, 사람이 나중에 되짚을 복기를 이 폴더의 {REPORT_FILE} 파일에 파일 쓰기 도구로 남기세요 (셸 명령으로 쓰면 허락을 물을 수 있고, 물으면 FIT가 돌려보내요. FIT가 읽고 커밋에서는 빼요). 모양: {REPORT_SHAPE}. decisions에는 여러 방법 중 고른 것과 사람 대신 정한 것(돌려받은 질문 포함)만 {REPORT_ITEMS_MAX}개까지, intents에는 바꾼 파일마다 하나씩, checks에는 {REPORT_ITEMS_MAX}개까지 적고, 없으면 빈 목록으로 두세요."
    )
}

/// 복기를 안 남긴 작업자에게 한 번 더 시키는 말 (터미널에 한 줄로 들어간다).
fn report_reminder() -> String {
    format!(
        "FIT: 복기 파일 {REPORT_FILE}이 없어요. 코드는 더 고치지 말고, 방금 한 작업의 복기를 이 모양으로 파일 쓰기 도구로 남긴 뒤 짧게 답하세요: {REPORT_SHAPE}"
    )
}

/// 검토 담당에게: 읽기만 하면 되니 사람을 기다릴 일이 없다.
const REVIEW_NO_WAIT_NOTE: &str =
    "사람에게 묻거나 허락을 기다리지 마세요 (사람에게 허락을 묻는 명령과 질문은 FIT가 돌려보내요).";

pub fn plan_review_prompt(flow: &FlowSnapshot) -> String {
    format!(
        "당신은 FIT 멀티 에이전트 작업의 '계획 검토 담당'입니다. 코드는 고치지 마세요. {REVIEW_NO_WAIT_NOTE}\n\
         목표: {}\n\
         리더가 세운 계획(JSON, dependsOn은 먼저 끝나야 할 작업):\n{}\n\
         저장소를 살펴보고 이 계획의 빠진 점, 동시에 도는 작업끼리 같은 파일을 고쳐 부딪힐 곳, 순서(dependsOn)가 빠지거나 틀린 곳, 위험한 점을 짧게 지적하세요. 문제가 없으면 '문제 없음'이라고 답하세요.",
        flow.goal,
        plan_text(flow)
    )
}

/// 작업자 `i`의 프롬프트. 동시에 도는 작업(서로 기다리는 사이가 아니고 아직 안 끝난 작업)과,
/// 이미 합쳐져 시작 폴더에 들어 있는 작업의 요약을 넣는다.
fn task_prompt(goal: &str, tasks: &[FlowTask], i: usize) -> String {
    let plan: Vec<PlanTask> = tasks.iter().map(|t| t.task.clone()).collect();
    let after = descendants(&plan, i);
    let concurrent: Vec<String> = (0..tasks.len())
        .filter(|&j| {
            j != i
                && !after.contains(&j)
                && !plan[i].depends_on.contains(&plan[j].id)
                && !tasks[j].state.is_settled()
        })
        .map(|j| format!("{}. {}", j + 1, tasks[j].task.title))
        .collect();
    let earlier: Vec<String> = (0..tasks.len())
        .filter(|&j| j != i && tasks[j].state == TaskState::Merged)
        .map(|j| {
            format!(
                "{}. {} — {}",
                j + 1,
                tasks[j].task.title,
                tasks[j]
                    .summary
                    .as_deref()
                    .map(|s| one_line(s, 300))
                    .unwrap_or_else(|| "(요약 없음)".to_string())
            )
        })
        .collect();
    worker_prompt(goal, i, &tasks[i].task, &concurrent, &earlier)
}

pub fn worker_prompt(
    goal: &str,
    index: usize,
    task: &PlanTask,
    concurrent: &[String],
    earlier: &[String],
) -> String {
    let earlier = if earlier.is_empty() {
        String::new()
    } else {
        format!(
            "먼저 끝나 이 폴더에 이미 합쳐진 작업: {}. 그 결과를 이어서 쓰세요.\n",
            earlier.join(" / ")
        )
    };
    format!(
        "당신은 FIT 멀티 에이전트 작업의 작업자('{}')입니다. 전체 목표: {goal}\n\
         당신의 작업 ({}번): {}\n\
         할 일: {}\n\
         고칠 파일: {}\n\
         다 됐다고 볼 기준: {}\n\
         {earlier}\
         다른 작업자가 동시에 하는 작업: {}. 그 작업들이 맡은 파일은 고치지 마세요.\n\
         {NO_WAIT_NOTE}\n\
         커밋·push는 하지 마세요 (턴이 끝나면 FIT가 이 폴더의 변경을 커밋해서 합쳐요).\n\
         {}\n\
         다 끝나면 한 일을 짧게 요약해 답하세요.",
        task.role,
        index + 1,
        task.title,
        if task.detail.trim().is_empty() {
            "(제목 참고)"
        } else {
            &task.detail
        },
        if task.files.is_empty() {
            "(정해지지 않음)".to_string()
        } else {
            task.files.join(", ")
        },
        if task.done_when.trim().is_empty() {
            "(정해지지 않음)"
        } else {
            &task.done_when
        },
        if concurrent.is_empty() {
            "없음".to_string()
        } else {
            concurrent.join(" / ")
        },
        report_note(),
    )
}

/// 다시 하는 작업자에게 덧붙이는 말: 지난번에 왜 멈췄는지, 지금 폴더가 어디서 시작했는지, 지난 시도가 남은 브랜치.
pub fn retry_note(problem: &str, earlier_branch: Option<&str>) -> String {
    let earlier = earlier_branch
        .map(|branch| {
            format!(" 지난 시도가 남긴 변경은 브랜치 `{branch}`에 있어요. 쓸 만한 것은 참고하세요.")
        })
        .unwrap_or_default();
    let problem = problem.trim().trim_end_matches('.');
    format!(
        "이 작업은 한 번 멈췄어요: {problem}. 지금 폴더는 그사이 끝난 다른 작업들이 합쳐진 오케스트레이션 브랜치에서 새로 시작했어요.{earlier} 같은 문제를 피해서 다시 하세요."
    )
}

pub fn result_review_prompt(flow: &FlowSnapshot) -> String {
    let titles = |state: TaskState| -> Vec<String> {
        flow.tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.state == state)
            .map(|(i, t)| format!("{}. {}", i + 1, t.task.title))
            .collect()
    };
    let skipped = titles(TaskState::Skipped);
    let skipped = if skipped.is_empty() {
        String::new()
    } else {
        format!("사람이 뺀 작업(결과에 없음): {}\n", skipped.join(" / "))
    };
    // 작업자가 미룬 것만 (계획 검토가 미룬 것은 결과와 상관없다).
    let by_workers: Vec<&FlowDeferred> = flow
        .deferred
        .iter()
        .filter(|d| d.task_id.is_some())
        .collect();
    let deferred: Vec<String> = by_workers
        .iter()
        .take(REVIEW_DEFERRED_MAX)
        .map(|d| format!("{}: {}", d.role, one_line(&d.call.detail, 160)))
        .collect();
    let deferred = if deferred.is_empty() {
        String::new()
    } else {
        format!(
            "작업자들이 사람 확인이 필요해 실행하지 못한 명령·질문{}: {}. 결과에 꼭 필요했던 것이 있으면 짚어 주세요.\n",
            if by_workers.len() > REVIEW_DEFERRED_MAX {
                format!(" ({}개 중 {REVIEW_DEFERRED_MAX}개)", by_workers.len())
            } else {
                String::new()
            },
            deferred.join(" / ")
        )
    };
    let reports = review_reports(flow);
    format!(
        "당신은 FIT 멀티 에이전트 작업의 '결과 검토 담당'입니다. 코드는 고치지 마세요. {REVIEW_NO_WAIT_NOTE}\n\
         목표: {}\n\
         작업자들이 한 작업: {}\n\
         {skipped}\
         {deferred}\
         {reports}\
         지금 폴더는 작업자들의 결과를 합친 브랜치입니다. `git diff {}...HEAD`로 바뀐 내용을 보고, 버그·빠진 점·목표와 다른 점·위험한 점을 지적하세요. 문제가 없으면 '문제 없음'이라고 답하세요.",
        flow.goal,
        titles(TaskState::Merged).join(" / "),
        flow.base_commit
    )
}

/// 결과 검토 프롬프트에 넣는 미룬 명령 수 상한.
const REVIEW_DEFERRED_MAX: usize = 10;

/// 결과 검토 담당에게 보여 줄 작업자 복기 (합친 작업만, ADR-0010 결정 2). 복기가 실제 변경과 맞는지 짚게 한다.
fn review_reports(flow: &FlowSnapshot) -> String {
    let lines: Vec<String> = flow
        .tasks
        .iter()
        .filter(|t| t.state == TaskState::Merged)
        .filter_map(|t| {
            let report = t.report.as_ref()?;
            let who = format!("[{} {}]", t.task.id, t.task.role);
            if let Some(missing) = &report.missing {
                return Some(format!("{who} 복기 없음 ({missing})"));
            }
            let mut parts = Vec::new();
            if !report.decisions.is_empty() {
                let decisions: Vec<String> = report.decisions.iter().map(decision_text).collect();
                parts.push(format!("판단: {}", decisions.join(" / ")));
            }
            if !report.intents.is_empty() {
                let intents: Vec<String> = report
                    .intents
                    .iter()
                    .take(REPORT_ITEMS_MAX * 2)
                    .map(|i| format!("{} — {}", i.file, i.why))
                    .collect();
                parts.push(format!("의도: {}", intents.join(" / ")));
            }
            if !report.checks.is_empty() {
                parts.push(format!("확인할 곳: {}", report.checks.join(" / ")));
            }
            if !report.unexplained.is_empty() {
                parts.push(format!(
                    "의도를 안 적은 파일: {}",
                    report.unexplained.join(", ")
                ));
            }
            Some(if parts.is_empty() {
                format!("{who} 적은 것 없음")
            } else {
                format!("{who} {}", parts.join("; "))
            })
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "작업자들이 남긴 복기(판단·의도·확인할 곳):\n{}\n복기가 실제 변경과 맞는지도 짚어 주세요: 적힌 의도와 다른 변경, 복기에 빠진 중요한 판단, 확인할 곳에 없는 위험.\n",
        lines.join("\n")
    )
}

/// 작업이 멈췄을 때 리더에게 보내는 상황 (5-4). 리더 터미널에는 한 줄로 들어간다 ([`FlowManager::ask_again`]).
pub fn advice_prompt(
    flow: &FlowSnapshot,
    stopped: &[usize],
    integration: Option<&Worktree>,
) -> String {
    // 뒤에 ". "로 이어 붙이므로 끝의 마침표는 뗀다 ("고쳤어요.." 방지).
    let sentence = |text: &str| one_line(text, 300).trim_end_matches('.').to_string();
    let stopped_lines: Vec<String> = stopped
        .iter()
        .map(|&i| {
            let task = &flow.tasks[i];
            let kind = if task.state == TaskState::Conflict {
                "충돌"
            } else {
                "실패"
            };
            let model = task
                .agent
                .model
                .as_deref()
                .map(|m| format!(" {m}"))
                .unwrap_or_default();
            let mut line = format!(
                "[{}] {} (담당 {}, AI {}{model}) — {kind}: {}",
                task.task.id,
                task.task.title,
                task.task.role,
                task.agent.adapter_id,
                sentence(task.problem.as_deref().unwrap_or("멈췄어요"))
            );
            if let Some(summary) = task.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                line.push_str(&format!(". 작업자의 마지막 답: {}", sentence(summary)));
            }
            if !task.attempts.is_empty() {
                line.push_str(&format!(". 이미 {}번 다시 했어요", task.attempts.len()));
            }
            if let Some(session) = &task.session_id {
                line.push_str(&format!(". 작업 브랜치: fit/{session}"));
            }
            line
        })
        .collect();
    let others: Vec<String> = flow
        .tasks
        .iter()
        .enumerate()
        .filter(|(i, _)| !stopped.contains(i))
        .map(|(_, t)| {
            let state = match t.state {
                TaskState::Waiting => "기다리는 중",
                TaskState::Running => "일하는 중",
                TaskState::Merged => "합침",
                TaskState::Failed | TaskState::Conflict => "멈춤",
                TaskState::Skipped => "뺌",
            };
            format!("[{}] {} {state}", t.task.id, t.task.title)
        })
        .collect();
    let integration = integration
        .map(|w| {
            format!(
                "지금까지 합친 결과는 오케스트레이션 워크트리 {} (브랜치 {})에 있어요. 보려면 cd 대신 `git -C \"<폴더>\" log --oneline`처럼 git -C를 쓰세요.\n",
                w.path.display(),
                w.branch
            )
        })
        .unwrap_or_default();
    format!(
        "FIT: 오케스트레이션 작업이 멈췄어요. 리더로서 사람에게 조언만 해 주세요 — 코드는 고치지 말고, 정하는 것은 사람이에요.\n\
         목표: {}\n\
         멈춘 작업: {}\n\
         나머지 작업: {}\n\
         {integration}\
         멈춘 작업마다 retry(다시 하기: 지금까지 합친 결과 위에서 새 작업자가 처음부터), skip(빼고 계속: 이 작업을 기다리던 작업도 같이 빠져요), wait(사람이 직접 보거나 고칠 때까지 두기) 중 하나를 골라, 이 작업 폴더의 {ADVICE_FILE}에 이 JSON 모양으로 저장하세요: \
         [{{\"taskId\": \"t1\", \"action\": \"retry\", \"note\": \"사람에게 할 말 한두 문장 (다시 하면 작업자에게 무엇을 다르게 시킬지)\"}}]\n\
         저장했으면 한두 문장으로 답하세요.",
        flow.goal,
        stopped_lines.join(" / "),
        if others.is_empty() {
            "없음".to_string()
        } else {
            others.join(", ")
        }
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
