//! 멀티 에이전트 흐름 (작은 버전): 계획 → 계획 검토 → Gate 1(사람) → 작업자 여럿 → 합치기 → 결과 검토 → Gate 2(사람).
//! - 역할마다 어떤 AI(어댑터)·모델을 쓸지는 사람이 고른다. 이 모듈은 특정 CLI를 가정하지 않는다.
//!   작업자도 작업마다 따로 고르고, 계획 검토·결과 검토는 "없음"(None)도 된다.
//! - 모든 단계는 보통 터미널 세션이다 (작업 폴더 격리·안전장치·상태 읽기가 그대로 적용, 사람이 중간에 끼어들 수 있음).
//! - 계획은 리더(계획 담당)가 자기 작업 폴더의 `.fit/plan.json`에 쓴다. 작업마다 짧은 담당 이름(`role`)도 붙인다.
//!   검토 의견은 검토 세션의 마지막 답변을 쓴다.
//! - 흐름을 시작할 때 오케스트레이션 워크트리(`fit/<흐름 ID>`)를 만들어 끝날 때까지 둔다. 작업자는 각자 워크트리에서
//!   동시에 일하고, 합치기 단계에서 그 결과를 오케스트레이션 워크트리에 합친다. 사람이 이 폴더에서 고친 것도 같이 들어간다.
//! - 세션의 "턴이 끝났다"는 상태가 안 읽음/완료인 것으로 본다. 다시 시킨 뒤에는 끝난 턴 수가 늘어야 끝난 것으로 본다.
//! - 기준 브랜치(`main` 등)에 합치는 것은 Gate 2에서 사람이 고를 때만 한다.
//! - 흐름 기록은 바뀔 때마다 `<데이터 폴더>/flows/<흐름 ID>.json`에 남기고, FIT를 다시 켜면 읽어 들인다 ([`FlowManager::restore`]).
//!   사람 차례(Gate 1·2)는 그대로 이어서 정할 수 있다. AI가 돌던 단계는 FIT가 꺼질 때 세션도 꺼졌으므로
//!   검토 중이었으면 검토 없이 사람 차례로 넘기고, 계획·작업·합치기 중이었으면 흐름을 종료한다.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{SessionSnapshot, SessionStatus, WorkspaceKind};
use super::projects::ProjectRegistry;
use super::session_manager::{NewSession, SessionManager};
use super::terminal::TerminalRegistry;
use super::worktree::{ChangedFile, MergeOutcome, Worktree, WorktreeManager, validate_session_id};
use super::worktree_service::{DIFF_LIMIT, FileChange, WorktreeDiff};
use crate::harness::event::Timestamp;

/// 리더가 계획을 쓰는 파일 (리더 작업 폴더 기준).
pub const PLAN_FILE: &str = ".fit/plan.json";
/// 계획을 세우는 세션의 역할 이름. 나중에 진행 관리(Supervisor)까지 맡을 자리라 "리더"라고 부른다.
const LEADER: &str = "리더";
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
    Working,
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
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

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
            created_at: now,
            updated_at: now,
        };
        let planner = match self.spawn_session(
            &snapshot,
            &request.planner,
            LEADER,
            planner_prompt(&snapshot.goal),
            None,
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
            // 충돌로 멈춘 합치기는 사람이 종료하길 기다리던 중이라 그대로 둔다.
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
                let plan_titles: Vec<String> = tasks.iter().map(|t| t.task.title.clone()).collect();
                let mut started = Vec::new();
                for (i, approved) in tasks.iter().enumerate() {
                    let prompt =
                        worker_prompt(&state.snapshot.goal, &plan_titles, i, &approved.task);
                    match self.spawn_session(
                        &state.snapshot,
                        &approved.agent,
                        &approved.task.role,
                        prompt,
                        None,
                    ) {
                        Ok(session) => {
                            state.snapshot.sessions.push(session.clone());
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
                state.snapshot.tasks = tasks
                    .into_iter()
                    .zip(started)
                    .map(|(approved, session)| FlowTask {
                        task: approved.task,
                        agent: approved.agent,
                        session_id: Some(session),
                        status: Some(SessionStatus::Working),
                        summary: None,
                        branch: None,
                        changed_files: Vec::new(),
                    })
                    .collect();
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
                let message = format!(
                    "feat: {} (FIT {})",
                    one_line(&state.snapshot.goal, 60),
                    state.snapshot.id
                );
                match manager.merge_into_base(&base, &branch, &message) {
                    Ok(MergeOutcome::Merged) => {
                        state.snapshot.stage = FlowStage::Merged;
                        // 합친 결과는 기준 브랜치에 들어갔으니 폴더는 치운다 (브랜치는 남긴다).
                        if let Some(integration) = &integration {
                            let _ = manager.retire(integration);
                        }
                    }
                    Ok(MergeOutcome::Conflict(files)) => {
                        return Err(FlowError::Conflict(format!(
                            "{base}에 합치다 충돌이 났습니다 (되돌려 둠): {}",
                            files.join(", ")
                        )));
                    }
                    Err(e) => return Err(FlowError::Conflict(e)),
                }
            }
            Gate2Decision::Discard => state.snapshot.stage = FlowStage::Discarded,
        }
        state.snapshot.attention = None;
        state.snapshot.updated_at = Utc::now();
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
        state.snapshot.stage = FlowStage::Cancelled;
        state.snapshot.attention = None;
        state.snapshot.updated_at = Utc::now();
        self.close_sessions(&state.snapshot);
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
            let before = (state.snapshot.stage, state.snapshot.attention.clone());
            self.step(&mut state);
            if (state.snapshot.stage, state.snapshot.attention.clone()) != before {
                state.snapshot.updated_at = Utc::now();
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
                        state.snapshot.plan_review = Some(final_text(&snapshot));
                        state.snapshot.stage = FlowStage::Gate1;
                    }
                    Turn::Broken(reason) => {
                        state.snapshot.plan_review =
                            Some(format!("(계획 검토를 받지 못했습니다: {reason})"));
                        state.snapshot.stage = FlowStage::Gate1;
                    }
                }
            }
            FlowStage::Working => self.step_working(state),
            FlowStage::Merging => self.step_merging(state),
            FlowStage::ResultReview => {
                let session = state
                    .snapshot
                    .result_review_session
                    .clone()
                    .unwrap_or_default();
                match self.turn_result(state, &session) {
                    Turn::Running(_) => {}
                    Turn::Done(snapshot) => {
                        state.snapshot.result_review = Some(final_text(&snapshot));
                        state.snapshot.stage = FlowStage::Gate2;
                    }
                    Turn::Broken(reason) => {
                        state.snapshot.result_review =
                            Some(format!("(결과 검토를 받지 못했습니다: {reason})"));
                        state.snapshot.stage = FlowStage::Gate2;
                    }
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
                    state.snapshot.plan = Some(plan);
                    state.snapshot.attention = None;
                    match state.snapshot.plan_reviewer.clone() {
                        Some(reviewer) => {
                            let prompt = plan_review_prompt(&state.snapshot);
                            match self.spawn_session(
                                &state.snapshot,
                                &reviewer,
                                "계획 검토",
                                prompt,
                                None,
                            ) {
                                Ok(review) => {
                                    state.snapshot.sessions.push(review.clone());
                                    state.snapshot.plan_review_session = Some(review);
                                    state.snapshot.stage = FlowStage::PlanReview;
                                }
                                Err(e) => {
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

    fn step_working(&self, state: &mut FlowState) {
        let mut problems = Vec::new();
        let mut all_done = true;
        for i in 0..state.snapshot.tasks.len() {
            let session = state.snapshot.tasks[i]
                .session_id
                .clone()
                .unwrap_or_default();
            let label = format!("작업 {} ({})", i + 1, state.snapshot.tasks[i].task.title);
            match self.turn_result(state, &session) {
                Turn::Running(snapshot) => {
                    all_done = false;
                    if snapshot.status == SessionStatus::NeedsReview {
                        problems.push(format!(
                            "{label}: 확인 필요 — {}",
                            snapshot.attention_reason.clone().unwrap_or_default()
                        ));
                    }
                    state.snapshot.tasks[i].status = Some(snapshot.status);
                }
                Turn::Done(snapshot) => {
                    state.snapshot.tasks[i].status = Some(snapshot.status);
                    state.snapshot.tasks[i].summary = Some(final_text(&snapshot));
                }
                Turn::Broken(reason) => {
                    all_done = false;
                    problems.push(format!("{label}: {reason}"));
                }
            }
        }
        state.snapshot.attention = (!problems.is_empty()).then(|| problems.join(" / "));
        if all_done {
            state.snapshot.stage = FlowStage::Merging;
        }
    }

    fn step_merging(&self, state: &mut FlowState) {
        if state.snapshot.attention.is_some() {
            return; // 충돌 등으로 멈춤. 사람이 취소할 때까지 기다린다.
        }
        match self.merge_workers(state) {
            Ok(()) => {
                let branch = state.snapshot.integration_branch.clone();
                match state.snapshot.result_reviewer.clone() {
                    Some(reviewer) => {
                        let prompt = result_review_prompt(&state.snapshot);
                        match self.spawn_session(
                            &state.snapshot,
                            &reviewer,
                            "결과 검토",
                            prompt,
                            branch.as_deref(),
                        ) {
                            Ok(review) => {
                                state.snapshot.sessions.push(review.clone());
                                state.snapshot.result_review_session = Some(review);
                                state.snapshot.stage = FlowStage::ResultReview;
                            }
                            Err(e) => {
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
            Err(problem) => state.snapshot.attention = Some(problem),
        }
    }

    /// 작업자마다 남은 변경을 커밋하고, 오케스트레이션 워크트리(`fit/<흐름 ID>`)에 차례로 합친다.
    /// 사람이 그 워크트리에서 직접 고친 것은 먼저 커밋해 둔다 (합치기가 그 변경 때문에 멈추지 않게).
    fn merge_workers(&self, state: &mut FlowState) -> Result<(), String> {
        let manager = self
            .manager(&state.snapshot)
            .map_err(|e| e.message().to_string())?;
        let integration = integration_worktree(&manager, &state.snapshot)?;
        commit_by_hand(&manager, &integration)?;
        let mut conflict = None;
        for i in 0..state.snapshot.tasks.len() {
            let session = state.snapshot.tasks[i]
                .session_id
                .clone()
                .unwrap_or_default();
            let worktree = manager
                .open(&session)
                .map_err(|e| format!("작업 {}의 워크트리를 찾지 못했어요: {e}", i + 1))?;
            let title = one_line(&state.snapshot.tasks[i].task.title, 60);
            if worktree.path.is_dir() {
                manager
                    .commit_all(&worktree, &format!("feat: {title} (FIT {session})"))
                    .map_err(|e| format!("작업 {}의 변경을 커밋하지 못했어요: {e}", i + 1))?;
            }
            state.snapshot.tasks[i].branch = Some(worktree.branch.clone());
            state.snapshot.tasks[i].changed_files = manager
                .changed_between(&state.snapshot.base_commit, &worktree.branch)
                .unwrap_or_default();
            match manager.merge_into(
                &integration,
                &worktree.branch,
                &format!("merge: 작업 {} {title}", i + 1),
            ) {
                Ok(MergeOutcome::Merged) => {}
                Ok(MergeOutcome::Conflict(files)) => {
                    conflict = Some(format!(
                        "작업 {} ({title})을 합치다 충돌이 났어요: {}. 앞 작업들과 같은 곳을 고쳤어요.",
                        i + 1,
                        files.join(", ")
                    ));
                    break;
                }
                Err(e) => {
                    conflict = Some(e);
                    break;
                }
            }
        }
        state.snapshot.integration_branch = Some(integration.branch.clone());
        state.snapshot.integration_files = manager
            .changed_between(&state.snapshot.base_commit, &integration.branch)
            .unwrap_or_default();
        match conflict {
            Some(problem) => Err(problem),
            None => Ok(()),
        }
    }

    // ---- 세션 ----

    fn spawn_session(
        &self,
        flow: &FlowSnapshot,
        agent: &AgentChoice,
        role: &str,
        prompt: String,
        base_ref: Option<&str>,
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
            SessionStatus::Cancelled => Turn::Broken("취소됨".to_string()),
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
    Ok(plan)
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
         1. 저장소를 살펴보고 목표를 1~4개 작업으로 나누세요. 작업들은 서로 다른 작업자가 동시에 하므로, 작업끼리 같은 파일을 고치지 않게 나누세요.\n\
         2. 계획을 이 작업 폴더의 {PLAN_FILE} 파일에 아래 JSON 모양으로 저장하세요 (폴더가 없으면 만드세요).\n\
         {{\"summary\": \"전체 계획 한두 문장\", \"tasks\": [{{\"title\": \"작업 제목\", \"role\": \"짧은 담당 이름 (예: 검색 담당)\", \"detail\": \"무엇을 어떻게 할지\", \"files\": [\"고칠 파일 경로\"], \"doneWhen\": \"다 됐다고 볼 기준\"}}]}}\n\
         3. role은 사람이 화면에서 작업자를 알아보는 이름입니다. 하는 일을 '○○ 담당'처럼 10자 안쪽으로 붙이세요.\n\
         4. 저장했으면 계획을 한두 문장으로 요약해 답하세요."
    )
}

fn plan_text(flow: &FlowSnapshot) -> String {
    flow.plan
        .as_ref()
        .and_then(|p| serde_json::to_string_pretty(p).ok())
        .unwrap_or_default()
}

pub fn plan_review_prompt(flow: &FlowSnapshot) -> String {
    format!(
        "당신은 FIT 멀티 에이전트 작업의 '계획 검토 담당'입니다. 코드는 고치지 마세요.\n\
         목표: {}\n\
         리더가 세운 계획(JSON):\n{}\n\
         저장소를 살펴보고 이 계획의 빠진 점, 작업끼리 같은 파일을 고쳐 부딪힐 곳, 위험한 점을 짧게 지적하세요. 문제가 없으면 '문제 없음'이라고 답하세요.",
        flow.goal,
        plan_text(flow)
    )
}

pub fn worker_prompt(goal: &str, titles: &[String], index: usize, task: &PlanTask) -> String {
    let others: Vec<String> = titles
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .map(|(i, t)| format!("{}. {t}", i + 1))
        .collect();
    format!(
        "당신은 FIT 멀티 에이전트 작업의 작업자('{}')입니다. 전체 목표: {goal}\n\
         당신의 작업 ({}번): {}\n\
         할 일: {}\n\
         고칠 파일: {}\n\
         다 됐다고 볼 기준: {}\n\
         다른 작업자가 동시에 하는 작업: {}. 그 작업들이 맡은 파일은 고치지 마세요.\n\
         다 끝나면 변경을 지금 브랜치에 커밋하고(main에 push하지 마세요), 한 일을 짧게 요약해 답하세요.",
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
        if others.is_empty() {
            "없음".to_string()
        } else {
            others.join(" / ")
        },
    )
}

pub fn result_review_prompt(flow: &FlowSnapshot) -> String {
    let tasks: Vec<String> = flow
        .tasks
        .iter()
        .enumerate()
        .map(|(i, t)| format!("{}. {}", i + 1, t.task.title))
        .collect();
    format!(
        "당신은 FIT 멀티 에이전트 작업의 '결과 검토 담당'입니다. 코드는 고치지 마세요.\n\
         목표: {}\n\
         작업자들이 한 작업: {}\n\
         지금 폴더는 작업자들의 결과를 합친 브랜치입니다. `git diff {}...HEAD`로 바뀐 내용을 보고, 버그·빠진 점·목표와 다른 점·위험한 점을 지적하세요. 문제가 없으면 '문제 없음'이라고 답하세요.",
        flow.goal,
        tasks.join(" / "),
        flow.base_commit
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
