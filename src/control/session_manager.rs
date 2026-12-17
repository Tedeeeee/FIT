//! 관제실의 단일 진실 공급원(SSOT) 세션 코어.
//! - 모든 세션 상태를 소유하고 스레드 안전하게 바꾸며, 밖으로는 스냅샷 복사본만 내보낸다.
//! - 세션마다 별도 스레드에서 어댑터를 실행하고, 이벤트가 올 때마다 상태를 갱신해 브로드캐스트한다.
//! - 로그 기록·브로드캐스트 오류는 격리해서 세션 실행을 멈추지 않는다.
//! - FIT를 다시 켜면 저장해 둔 세션을 `restore`로 목록에 다시 넣는다 (저장은 `control::session_store`).
//!   끝난 터미널 세션은 `resume_session`으로 같은 작업 폴더에서 이어 가고, `remove_session`으로 목록에서 뺀다.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::adapter::{AdapterRun, AgentAdapter, WorkspaceInfo};
use super::guard::PermissionMode;
use super::journal::{self, JournalKind, ProjectJournal};
use super::model::{
    AutonomyLevel, DeferredCall, NotificationLevel, SessionLogEntry, SessionSnapshot,
    SessionStatus, TestRecord, TestReport, TranscriptUsage, WorkspaceKind, total_usage,
};
use super::state_machine;
use crate::harness::agent_loop::{AgentLoopResult, LoopStatus};
use crate::harness::event::{
    AgentEvent, AgentEventListener, TOOL_SEP, TOOL_STATUSES, Timestamp, TokenUsage, format_args,
};
use crate::util::{abbreviate, catch_panic};

const MAX_TITLE_CHARS: usize = 36;
/// 세션 권한 모드를 바꾼 기록의 사건 이름 (글: `편집 허용 → 전체 액세스`).
pub const PERMISSION_MODE_CHANGED: &str = "PermissionModeChanged";

/// 세션 상태가 바뀔 때 최신 스냅샷을 받는 구독자 (WebSocket 등). 클로저도 그대로 쓸 수 있다.
pub trait SessionBroadcaster: Send + Sync {
    fn broadcast(&self, snapshot: &SessionSnapshot);
}

impl<F> SessionBroadcaster for F
where
    F: Fn(&SessionSnapshot) + Send + Sync,
{
    fn broadcast(&self, snapshot: &SessionSnapshot) {
        self(snapshot)
    }
}

pub fn noop_broadcaster() -> Arc<dyn SessionBroadcaster> {
    Arc::new(|_: &SessionSnapshot| {})
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// 잘못된 요청 (HTTP 400)
    BadRequest(String),
    /// 없는 세션 (HTTP 404)
    NotFound(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(message) | Self::NotFound(message) => f.write_str(message),
        }
    }
}

/// 새 세션 요청. REST 요청 본문과 같은 모양이며 비어 있는 값은 기본값으로 채운다.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSession {
    pub adapter_id: Option<String>,
    /// 세션을 띄울 프로젝트. 비우면 목록의 첫 프로젝트 (터미널 세션만 쓴다).
    pub project_id: Option<String>,
    /// 작업 폴더를 만들 시작점(브랜치·커밋). 비우면 저장소의 현재 HEAD (터미널 세션만 쓴다).
    pub base_ref: Option<String>,
    pub model: Option<String>,
    pub title: Option<String>,
    pub prompt: Option<String>,
    pub autonomy_level: Option<AutonomyLevel>,
    pub notification_level: Option<NotificationLevel>,
    /// 세션 권한 모드 (ADR-0012). 비우면 기본(편집 허용).
    pub permission_mode: Option<PermissionMode>,
    /// 원본 폴더에서 바로(`ORIGINAL`) / 세션 전용 작업 폴더(`WORKTREE`).
    /// 비우면 시작점(`baseRef`)을 준 요청(오케스트레이션)은 작업 폴더, 그 밖은 원본.
    pub workspace: Option<WorkspaceKind>,
    /// 이름을 붙인 워크트리(브랜치 이름)에서 돌린다. 그 워크트리를 여러 세션이 같이 쓴다.
    /// 서버(web)가 프로젝트의 워크트리 목록에서 찾아 `folder`를 채운다.
    pub worktree: Option<String>,
    /// 세션이 일할 기존 폴더 (서버가 채운다, 요청으로는 받지 않는다). 있으면 `ORIGINAL`처럼 그 폴더에서 바로.
    #[serde(skip)]
    pub folder: Option<std::path::PathBuf>,
    /// 사람을 기다리지 않는 세션 (오케스트레이션 작업자·검토 담당, 흐름만 정한다): 사람 확인 명령·질문을
    /// 실행하지 않고 돌려보내고 "미룬 명령"으로 남긴다 ([ADR-0009](../../docs/adr/0009-orchestration-dag.md) 결정 4).
    #[serde(skip)]
    pub no_wait: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterSummary {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub models: Vec<String>,
    pub default_model: Option<String>,
    /// 진짜 터미널 세션 어댑터면 true
    pub terminal: bool,
    /// 실행 중인 세션에 메시지를 이어 보낼 수 있으면 true (터미널 없는 ACP 세션)
    pub messages: bool,
}

pub struct SessionManager {
    adapters: Vec<Arc<dyn AgentAdapter>>,
    sessions: Mutex<HashMap<String, Arc<ManagedSession>>>,
    persistence: Arc<dyn AgentEventListener>,
    broadcaster: Arc<dyn SessionBroadcaster>,
    /// 프로젝트별 기록 (FIT 데이터 폴더가 있을 때만, [`Self::set_journal`])
    journal: OnceLock<Arc<ProjectJournal>>,
}

impl SessionManager {
    pub fn new(
        adapters: Vec<Arc<dyn AgentAdapter>>,
        persistence: Arc<dyn AgentEventListener>,
        broadcaster: Arc<dyn SessionBroadcaster>,
    ) -> Self {
        Self {
            adapters,
            sessions: Mutex::new(HashMap::new()),
            persistence,
            broadcaster,
            journal: OnceLock::new(),
        }
    }

    /// 프로젝트별 기록을 연결한다 (한 번만). 그 뒤 시작하는 세션의 막힘·멈춤·실패·되돌리기가 남는다.
    pub fn set_journal(&self, journal: Arc<ProjectJournal>) {
        let _ = self.journal.set(journal);
    }

    /// 등록 순서 그대로 (= UI 어댑터 목록 순서).
    pub fn list_adapters(&self) -> Vec<AdapterSummary> {
        self.adapters
            .iter()
            .map(|a| AdapterSummary {
                id: a.id().to_string(),
                display_name: a.display_name().to_string(),
                description: a.description().to_string(),
                models: a.models().to_vec(),
                default_model: a.default_model().map(str::to_string),
                terminal: a.is_terminal(),
                messages: a.accepts_messages(),
            })
            .collect()
    }

    pub fn start_session(&self, request: NewSession) -> Result<SessionSnapshot, SessionError> {
        let prompt = request.prompt.unwrap_or_default();
        if prompt.trim().is_empty() {
            return Err(SessionError::BadRequest(
                "프롬프트는 비어 있을 수 없습니다.".to_string(),
            ));
        }
        let adapter_id = request.adapter_id.unwrap_or_default();
        let adapter = self
            .adapters
            .iter()
            .find(|a| a.id() == adapter_id)
            .cloned()
            .ok_or_else(|| {
                SessionError::BadRequest(format!("알 수 없는 어댑터입니다: {adapter_id}"))
            })?;
        let model = resolve_model(adapter.as_ref(), request.model.as_deref())?;
        let id = format!("sess-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let mut session = ManagedSession::new(
            id.clone(),
            resolve_title(request.title.as_deref(), &prompt),
            adapter.id().to_string(),
            request
                .project_id
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty()),
            model,
            prompt,
            request.autonomy_level.unwrap_or(AutonomyLevel::Assisted),
            request
                .notification_level
                .unwrap_or(NotificationLevel::ErrorsAndApprovals),
        );
        session.base_ref = request
            .base_ref
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        session.no_wait = request.no_wait;
        session
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .permission_mode = request.permission_mode.unwrap_or_default();
        session.workspace = request.workspace.unwrap_or(if session.base_ref.is_some() {
            WorkspaceKind::Worktree
        } else {
            WorkspaceKind::Original
        });
        if let Some(folder) = &request.folder {
            // 이름 붙인 워크트리: 새로 만들지 않고 그 폴더에서 바로 (원본과 같은 방식).
            session.workspace = WorkspaceKind::Original;
            let text = folder.to_string_lossy().into_owned();
            session.lock().workspace_path = Some(text.clone());
            session.folder = Some(text);
        }
        if session.workspace == WorkspaceKind::Original && adapter.is_terminal() {
            let busy: Vec<String> = self
                .lock_sessions()
                .values()
                .filter(|other| {
                    other.workspace == WorkspaceKind::Original
                        && other.project_id == session.project_id
                        && other.running.load(Ordering::SeqCst)
                        && other.folder == session.folder
                })
                .map(|other| other.title())
                .collect();
            if !busy.is_empty() {
                session.note(
                    "SharedOriginal",
                    &format!(
                        "같은 폴더에서 이미 돌고 있는 세션이 있어요 ({}). 같은 파일을 고치면 서로 덮어쓸 수 있어요.",
                        busy.join(", ")
                    ),
                );
            }
        }
        let managed = Arc::new(session);
        self.lock_sessions().insert(id, managed.clone());
        managed.running.store(true, Ordering::SeqCst);
        let initial = managed.snapshot();
        safe_broadcast(&self.broadcaster, &initial);
        self.spawn_run(managed, adapter, false);
        Ok(initial)
    }

    /// FIT를 다시 켰을 때 저장해 둔 세션을 목록에 다시 넣는다. 다시 넣은 세션(바뀐 상태)을 돌려준다.
    /// - 그때 돌던 터미널은 FIT와 함께 꺼졌으므로 일하는 중·확인 필요였던 세션은 취소로 바꾸고 이유를 남긴다.
    /// - 기록(logs)은 그대로 살린다. 이미 목록에 있는 ID는 건너뛴다.
    pub fn restore(&self, saved: Vec<SessionSnapshot>) -> Vec<SessionSnapshot> {
        let mut restored = Vec::new();
        let mut sessions = self.lock_sessions();
        for snapshot in saved {
            if sessions.contains_key(&snapshot.id) {
                continue;
            }
            let managed = Arc::new(ManagedSession::from_saved(snapshot));
            restored.push(managed.snapshot());
            sessions.insert(managed.id.clone(), managed);
        }
        drop(sessions);
        for snapshot in &restored {
            safe_broadcast(&self.broadcaster, snapshot);
        }
        restored
    }

    /// 끝난 터미널 세션을 같은 작업 폴더에서 이어 간다 (CLI의 "이전 대화 이어 가기"로 터미널을 다시 띄운다).
    /// - 터미널이 아직 돌고 있거나, 어댑터가 이어 가기를 못 하거나, 작업 폴더가 정리됐으면 거절한다.
    pub fn resume_session(&self, id: &str) -> Result<SessionSnapshot, SessionError> {
        let managed = self.require(id)?;
        let adapter = self
            .adapters
            .iter()
            .find(|a| a.id() == managed.adapter_id)
            .cloned()
            .ok_or_else(|| {
                SessionError::BadRequest(format!(
                    "이 세션을 띄운 실행 방식({})이 지금 설정에 없어 이어 갈 수 없습니다.",
                    managed.adapter_id
                ))
            })?;
        if managed
            .running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(SessionError::BadRequest(
                "터미널이 아직 돌고 있습니다. 끝난 뒤에 이어 갈 수 있습니다.".to_string(),
            ));
        }
        if let Err(reason) = adapter.prepare_resume(
            &managed.id,
            managed.project_id.as_deref(),
            managed.workspace,
        ) {
            managed.running.store(false, Ordering::SeqCst);
            return Err(SessionError::BadRequest(reason));
        }
        let resumed = managed.begin_resume();
        safe_broadcast(&self.broadcaster, &resumed);
        self.spawn_run(managed, adapter, true);
        Ok(resumed)
    }

    /// hook으로 알게 된 CLI 대화 ID를 세션에 남긴다 (이어 가기가 같은 대화를 연다). 바뀌었을 때만 알린다.
    pub fn link_conversation(&self, id: &str, conversation_id: &str) {
        let conversation_id = conversation_id.trim();
        if conversation_id.is_empty() {
            return;
        }
        let Ok(managed) = self.require(id) else {
            return;
        };
        let snapshot = {
            let mut state = managed.lock();
            if state.conversation_id.as_deref() == Some(conversation_id) {
                return;
            }
            state.conversation_id = Some(conversation_id.to_string());
            managed.snapshot_of(&state)
        };
        safe_broadcast(&self.broadcaster, &snapshot);
    }

    /// 사람이 되돌리기를 한 것을 세션 기록에 남긴다. 파일이 바뀌었으니 마지막 테스트 결과는 "그 뒤에 또 고침"이 된다.
    pub fn record_rollback(&self, id: &str, summary: &str, files_changed: bool) {
        let Ok(managed) = self.require(id) else {
            return;
        };
        let snapshot = {
            let mut state = managed.lock();
            state.updated_at = Utc::now();
            let at = state.updated_at;
            state.logs.push(SessionLogEntry {
                event_type: "RolledBack".into(),
                summary: summary.into(),
                is_error: false,
                timestamp: at,
            });
            if files_changed {
                state.tests.edited_after = true;
            }
            managed.snapshot_of(&state)
        };
        if let (Some(journal), Some(project)) = (self.journal.get(), &managed.project_id) {
            journal.record(
                project,
                JournalKind::RolledBack,
                summary,
                &managed.id,
                &managed.title(),
            );
        }
        safe_broadcast(&self.broadcaster, &snapshot);
    }

    /// 에이전트가 기억 카드를 제안한 것을 세션 기록에 남긴다 (`MemoryProposed`). 상태는 그대로다.
    /// 화면은 이 줄이 붙은 세션 소식으로 제안이 생긴 것을 안다 (WebSocket 모양은 그대로).
    pub fn record_memory_proposal(&self, id: &str, summary: &str) {
        let Ok(managed) = self.require(id) else {
            return;
        };
        let snapshot = {
            let mut state = managed.lock();
            state.updated_at = Utc::now();
            let at = state.updated_at;
            state.logs.push(SessionLogEntry {
                event_type: "MemoryProposed".into(),
                summary: summary.into(),
                is_error: false,
                timestamp: at,
            });
            managed.snapshot_of(&state)
        };
        safe_broadcast(&self.broadcaster, &snapshot);
    }

    /// 끝난 세션을 목록에서 뺀다. 작업 폴더와 브랜치는 그대로 남는다 (작업 폴더 화면에서 정리).
    pub fn remove_session(&self, id: &str) -> Result<(), SessionError> {
        let mut sessions = self.lock_sessions();
        let managed = sessions
            .get(id)
            .ok_or_else(|| SessionError::NotFound(format!("세션을 찾을 수 없습니다: {id}")))?;
        if managed.running.load(Ordering::SeqCst) {
            return Err(SessionError::BadRequest(
                "터미널이 아직 돌고 있습니다. 먼저 끈 뒤에 목록에서 뺄 수 있습니다.".to_string(),
            ));
        }
        sessions.remove(id);
        Ok(())
    }

    pub fn list_sessions(&self, needs_review_only: bool) -> Vec<SessionSnapshot> {
        let mut list: Vec<SessionSnapshot> = self
            .lock_sessions()
            .values()
            .map(|s| s.snapshot())
            .filter(|s| !needs_review_only || s.status == SessionStatus::NeedsReview)
            .collect();
        list.sort_by(state_machine::sidebar_order);
        list
    }

    /// 사람이 닫지 않은 세션인지 (없는 세션은 false).
    pub fn is_open(&self, id: &str) -> bool {
        self.require(id).is_ok_and(|managed| managed.lock().open)
    }

    pub fn get_session(&self, id: &str) -> Result<SessionSnapshot, SessionError> {
        Ok(self.require(id)?.snapshot())
    }

    /// 세션이 쓴 토큰만 (기록 전체를 복사하지 않는다). 센 적이 없으면 `Ok(None)`.
    pub fn usage_of(&self, id: &str) -> Result<Option<TokenUsage>, SessionError> {
        Ok(total_usage(&self.require(id)?.lock().usage_parts))
    }

    pub fn mark_read(&self, id: &str) -> Result<SessionSnapshot, SessionError> {
        let updated = self.require(id)?.mark_read();
        safe_broadcast(&self.broadcaster, &updated);
        Ok(updated)
    }

    pub fn cancel_session(&self, id: &str) -> Result<SessionSnapshot, SessionError> {
        let updated = self.require(id)?.cancel();
        safe_broadcast(&self.broadcaster, &updated);
        Ok(updated)
    }

    /// 실행 중인 세션에 이어서 시킨다 (터미널 없이 메시지를 받는 어댑터만).
    pub fn send_message(&self, id: &str, text: &str) -> Result<(), SessionError> {
        self.adapter_of(id)?
            .send_message(id, text)
            .map_err(SessionError::BadRequest)
    }

    /// 사람 확인을 기다리는 허락 요청에 답한다.
    pub fn answer_permission(&self, id: &str, allow: bool) -> Result<(), SessionError> {
        self.adapter_of(id)?
            .answer_permission(id, allow)
            .map_err(SessionError::BadRequest)
    }

    fn adapter_of(&self, id: &str) -> Result<Arc<dyn AgentAdapter>, SessionError> {
        let managed = self.require(id)?;
        self.adapters
            .iter()
            .find(|a| a.id() == managed.adapter_id)
            .cloned()
            .ok_or_else(|| {
                SessionError::BadRequest(format!(
                    "이 세션의 어댑터가 없습니다: {}",
                    managed.adapter_id
                ))
            })
    }

    /// 세션 설정(자율성·알림·권한 모드)을 바꾼다. 비운 것은 그대로. 권한 모드는 저장된 기록에 바로 남아
    /// 돌고 있는 세션의 안전장치도 다음 도구 호출부터 따른다 (ADR-0012).
    pub fn update_preferences(
        &self,
        id: &str,
        autonomy_level: Option<AutonomyLevel>,
        notification_level: Option<NotificationLevel>,
        permission_mode: Option<PermissionMode>,
    ) -> Result<SessionSnapshot, SessionError> {
        let updated = self.require(id)?.update_preferences(
            autonomy_level,
            notification_level,
            permission_mode,
        );
        safe_broadcast(&self.broadcaster, &updated);
        Ok(updated)
    }

    /// 세션 이름을 바꾼다. 앞뒤 공백은 떼고, 비었거나 새 세션 제목 상한([`MAX_TITLE_CHARS`])보다 길면 거절한다.
    /// 일지에 이미 남은 옛 이름과 오케스트레이션 흐름(세션 ID로 잇는다)은 그대로다.
    pub fn rename_session(&self, id: &str, title: &str) -> Result<SessionSnapshot, SessionError> {
        let managed = self.require(id)?;
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            return Err(SessionError::BadRequest(
                "세션 이름이 비었어요.".to_string(),
            ));
        }
        if title.chars().count() > MAX_TITLE_CHARS {
            return Err(SessionError::BadRequest(format!(
                "세션 이름은 {MAX_TITLE_CHARS}자까지예요."
            )));
        }
        *managed.title.lock().unwrap_or_else(|e| e.into_inner()) = title;
        let snapshot = {
            let mut state = managed.lock();
            state.updated_at = Utc::now();
            managed.snapshot_of(&state)
        };
        safe_broadcast(&self.broadcaster, &snapshot);
        Ok(snapshot)
    }

    /// `resume`이면 새 작업 폴더를 만들지 않고 세션의 작업 폴더에서 이어 간다. 부르기 전에 `running`을 켜 둔다.
    fn spawn_run(
        &self,
        managed: Arc<ManagedSession>,
        adapter: Arc<dyn AgentAdapter>,
        resume: bool,
    ) {
        let persistence = self.persistence.clone();
        let broadcaster = self.broadcaster.clone();
        let journal = self.journal.get().cloned();
        let thread_session = managed.clone();
        let spawned = thread::Builder::new()
            .name(format!("fit-{}", managed.id))
            .spawn(move || {
                run_adapter(
                    thread_session,
                    adapter,
                    persistence,
                    broadcaster,
                    journal,
                    resume,
                )
            });
        if let Err(e) = spawned {
            managed.running.store(false, Ordering::SeqCst);
            let failed = managed
                .mark_unexpected_failure(&format!("세션 실행 스레드를 만들지 못했습니다: {e}"));
            safe_broadcast(&self.broadcaster, &failed);
        }
    }

    fn require(&self, id: &str) -> Result<Arc<ManagedSession>, SessionError> {
        self.lock_sessions()
            .get(id)
            .cloned()
            .ok_or_else(|| SessionError::NotFound(format!("세션을 찾을 수 없습니다: {id}")))
    }

    fn lock_sessions(&self) -> MutexGuard<'_, HashMap<String, Arc<ManagedSession>>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 세션 스레드 본문: 어댑터를 실행하며 이벤트마다 기록·상태 갱신·브로드캐스트하고, 끝나면 결과를 반영한다.
fn run_adapter(
    managed: Arc<ManagedSession>,
    adapter: Arc<dyn AgentAdapter>,
    persistence: Arc<dyn AgentEventListener>,
    broadcaster: Arc<dyn SessionBroadcaster>,
    journal: Option<Arc<ProjectJournal>>,
    resume: bool,
) {
    // 프로젝트 없는 세션(체험 어댑터 등)은 프로젝트 기록이 없다.
    let journal = journal.filter(|_| managed.project_id.is_some());
    let listener_session = managed.clone();
    let listener_broadcaster = broadcaster.clone();
    let listener_journal = journal.clone();
    let listener = move |event: &AgentEvent| {
        if let Err(detail) = catch_panic(|| persistence.on_event(event)) {
            tracing::warn!(
                session_id = event.session_id(),
                "이벤트 영구 기록 오류를 격리했습니다: {detail}"
            );
        }
        let note = listener_journal
            .as_ref()
            .and_then(|_| journal::notable(event))
            .map(|(kind, summary)| {
                // 허락 창에서 멈췄으면 무엇을 기다리다 멈췄는지 붙인다.
                match listener_session.waiting_reason() {
                    Some(waiting) if kind == JournalKind::Stopped => {
                        (kind, format!("{summary} — {waiting}"))
                    }
                    _ => (kind, summary),
                }
            });
        let snapshot = listener_session.on_event(event);
        if let (Some(journal), Some(project), Some((kind, summary))) =
            (&listener_journal, &listener_session.project_id, note)
        {
            journal.record(
                project,
                kind,
                &summary,
                &listener_session.id,
                &listener_session.title(),
            );
        }
        safe_broadcast(&listener_broadcaster, &snapshot);
    };
    let workspace_session = managed.clone();
    let workspace_broadcaster = broadcaster.clone();
    let on_workspace = move |info: WorkspaceInfo| {
        let snapshot = {
            let mut state = workspace_session.lock();
            state.workspace_path = Some(info.path.to_string_lossy().into_owned());
            state.branch = info.branch;
            // 이어 가기면 처음 시작할 때의 커밋을 그대로 둔다 (그 뒤 바뀐 것 전부가 이 세션의 변경).
            if state.base_commit.is_none() {
                state.base_commit = Some(info.base_commit);
            }
            workspace_session.snapshot_of(&state)
        };
        safe_broadcast(&workspace_broadcaster, &snapshot);
    };
    let (workspace_path, conversation_id) = {
        let state = managed.lock();
        (
            state.workspace_path.as_ref().map(std::path::PathBuf::from),
            state.conversation_id.clone(),
        )
    };
    let run = AdapterRun {
        session_id: managed.id.clone(),
        project_id: managed.project_id.clone(),
        base_ref: managed.base_ref.clone(),
        resume,
        prompt: managed.prompt.clone(),
        model: managed.model.clone(),
        autonomy_level: managed.lock().autonomy_level,
        listener: Arc::new(listener),
        cancel: managed.cancel.clone(),
        workspace: managed.workspace,
        workspace_path,
        conversation_id,
        on_workspace: Arc::new(on_workspace),
        // 사람이 이어 가는 세션은 보통 세션처럼 묻는다.
        no_wait: managed.no_wait && !resume,
    };
    let finished = match catch_panic(|| adapter.execute(run)) {
        Ok(Ok(result)) => managed.reconcile(&result),
        Ok(Err(reason)) | Err(reason) => managed.mark_unexpected_failure(&reason),
    };
    if finished.status == SessionStatus::Failed
        && let (Some(journal), Some(project)) = (&journal, &managed.project_id)
    {
        journal.record(
            project,
            JournalKind::Failed,
            finished.attention_reason.as_deref().unwrap_or("실패"),
            &managed.id,
            &managed.title(),
        );
    }
    // 터미널이 꺼진 뒤의 모습(running: false)으로 알린다.
    managed.running.store(false, Ordering::SeqCst);
    safe_broadcast(&broadcaster, &managed.snapshot());
}

fn safe_broadcast(broadcaster: &Arc<dyn SessionBroadcaster>, snapshot: &SessionSnapshot) {
    if let Err(detail) = catch_panic(|| broadcaster.broadcast(snapshot)) {
        tracing::warn!(
            session_id = snapshot.id,
            "스냅샷 브로드캐스트 오류를 격리했습니다: {detail}"
        );
    }
}

/// 모델을 비우면 어댑터 기본 모델을 쓰고, 지정하면 어댑터가 공개한 목록 안의 값만 허용한다.
fn resolve_model(
    adapter: &dyn AgentAdapter,
    requested: Option<&str>,
) -> Result<Option<String>, SessionError> {
    let Some(model) = requested.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(adapter.default_model().map(str::to_string));
    };
    if !adapter.models().iter().any(|m| m == model) {
        return Err(SessionError::BadRequest(format!(
            "{}에서 지원하지 않는 모델입니다: {model}",
            adapter.display_name()
        )));
    }
    Ok(Some(model.to_string()))
}

fn resolve_title(title: Option<&str>, prompt: &str) -> String {
    match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(title) => title.to_string(),
        None => abbreviate(prompt, MAX_TITLE_CHARS),
    }
}

struct ManagedSession {
    id: String,
    /// 사람이 이름을 바꿀 수 있다 ([`SessionManager::rename_session`]).
    title: Mutex<String>,
    adapter_id: String,
    project_id: Option<String>,
    base_ref: Option<String>,
    workspace: WorkspaceKind,
    /// 이름 붙인 워크트리에서 도는 세션이면 그 폴더. None이면 저장소 폴더(원본) 또는 세션 전용 워크트리.
    folder: Option<String>,
    /// 사람을 기다리지 않는 세션 ([`NewSession::no_wait`]). 저장하지 않는다 (사람이 이어 가면 보통 세션).
    no_wait: bool,
    model: Option<String>,
    prompt: String,
    created_at: Timestamp,
    cancel: Arc<AtomicBool>,
    /// 어댑터 실행(터미널)이 아직 돌고 있는지. 이어 가기·목록에서 빼기는 꺼져 있을 때만 된다.
    running: AtomicBool,
    state: Mutex<SessionState>,
}

struct SessionState {
    autonomy_level: AutonomyLevel,
    notification_level: NotificationLevel,
    permission_mode: PermissionMode,
    status: SessionStatus,
    attention_reason: Option<String>,
    final_message: Option<String>,
    /// 확인 필요인 동안 사람의 허락을 기다리는 도구 호출의 키 (알 때만, 저장하지 않는다)
    waiting_tool: Option<String>,
    updated_at: Timestamp,
    logs: Vec<SessionLogEntry>,
    workspace_path: Option<String>,
    branch: Option<String>,
    base_commit: Option<String>,
    conversation_id: Option<String>,
    tests: TestReport,
    deferred: Vec<DeferredCall>,
    last_activity_at: Option<Timestamp>,
    usage_parts: Vec<TranscriptUsage>,
    /// 사람이 닫지 않은 세션 (`SessionSnapshot::open`).
    open: bool,
}

/// 세션 하나에 남기는 미룬 명령 수 상한 (같은 명령을 되풀이해도 기록이 끝없이 늘지 않게).
const MAX_DEFERRED: usize = 50;

/// 파일을 고치는 도구 (테스트 뒤에 또 고쳤는지 볼 때). agy 파일 도구는 hook에서 `Write`로 바뀌어 온다.
const FILE_WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit", "apply_patch"];

impl ManagedSession {
    #[allow(clippy::too_many_arguments)] // 세션 하나를 만드는 데 필요한 값을 그대로 받는 내부 생성자
    fn new(
        id: String,
        title: String,
        adapter_id: String,
        project_id: Option<String>,
        model: Option<String>,
        prompt: String,
        autonomy_level: AutonomyLevel,
        notification_level: NotificationLevel,
    ) -> Self {
        let now = Utc::now();
        Self {
            id,
            title: Mutex::new(title),
            adapter_id,
            project_id,
            base_ref: None,
            workspace: WorkspaceKind::Worktree,
            folder: None,
            no_wait: false,
            model,
            prompt,
            created_at: now,
            cancel: Arc::new(AtomicBool::new(false)),
            running: AtomicBool::new(false),
            state: Mutex::new(SessionState {
                autonomy_level,
                notification_level,
                permission_mode: PermissionMode::default(),
                status: SessionStatus::Working,
                attention_reason: None,
                final_message: None,
                waiting_tool: None,
                updated_at: now,
                logs: Vec::new(),
                workspace_path: None,
                branch: None,
                base_commit: None,
                conversation_id: None,
                tests: TestReport::default(),
                deferred: Vec::new(),
                last_activity_at: None,
                usage_parts: Vec::new(),
                open: true,
            }),
        }
    }

    /// 저장해 둔 스냅샷에서 다시 만든다. 터미널은 없으므로 일하는 중·확인 필요였으면 취소로 바꾼다.
    fn from_saved(saved: SessionSnapshot) -> Self {
        let mut status = saved.status;
        let mut attention_reason = saved.attention_reason;
        let mut updated_at = saved.updated_at;
        let mut logs = saved.logs;
        // 터미널이 살아 있던 세션(일하는 중·확인 필요, 답을 끝내고 다음 지시를 기다리던 열린 세션)은 FIT와 함께 닫혔다.
        if !status.is_terminal() || (saved.running && saved.open) {
            let reason =
                "FIT가 꺼지면서 터미널도 닫혔어요. 이어 가기로 같은 폴더에서 다시 열 수 있어요.";
            updated_at = Utc::now();
            if !status.is_terminal() {
                status = SessionStatus::Cancelled;
                attention_reason = Some(reason.to_string());
            }
            logs.push(SessionLogEntry {
                event_type: "TerminalClosedWithFit".into(),
                summary: reason.into(),
                is_error: false,
                timestamp: updated_at,
            });
        }
        Self {
            id: saved.id,
            title: Mutex::new(saved.title),
            adapter_id: saved.adapter_id,
            project_id: saved.project_id,
            base_ref: None,
            workspace: saved.workspace,
            folder: None,
            no_wait: false,
            model: saved.model,
            prompt: saved.prompt,
            created_at: saved.created_at,
            cancel: Arc::new(AtomicBool::new(false)),
            running: AtomicBool::new(false),
            state: Mutex::new(SessionState {
                autonomy_level: saved.autonomy_level,
                notification_level: saved.notification_level,
                permission_mode: saved.permission_mode,
                status,
                attention_reason,
                final_message: saved.final_message,
                waiting_tool: None,
                updated_at,
                logs,
                workspace_path: saved.workspace_path,
                branch: saved.branch,
                base_commit: saved.base_commit,
                conversation_id: saved.conversation_id,
                tests: saved.tests,
                deferred: saved.deferred,
                last_activity_at: saved.last_activity_at,
                usage_parts: saved.usage_parts,
                open: saved.open,
            }),
        }
    }

    /// 이어 가기 시작: 일하는 중으로 바꾸고 지난 결과·이유를 비운다 (지난 기록은 logs에 그대로 남는다).
    fn begin_resume(&self) -> SessionSnapshot {
        let mut state = self.lock();
        self.cancel.store(false, Ordering::SeqCst);
        state.status = SessionStatus::Working;
        state.waiting_tool = None;
        state.attention_reason = None;
        state.final_message = None;
        state.updated_at = Utc::now();
        // 닫았던 세션도 이어 가면 다시 열린다 (사이드바로 돌아온다).
        state.open = true;
        let at = state.updated_at;
        state.logs.push(SessionLogEntry {
            event_type: "Resumed".into(),
            summary: "같은 폴더에서 이어 가기".into(),
            is_error: false,
            timestamp: at,
        });
        self.snapshot_of(&state)
    }

    /// 시작 전 세션 기록에 알림 한 줄을 남긴다 (오류 아님).
    fn note(&mut self, event_type: &str, summary: &str) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.logs.push(SessionLogEntry {
            event_type: event_type.into(),
            summary: summary.into(),
            is_error: false,
            timestamp: Utc::now(),
        });
    }

    fn lock(&self) -> MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 확인 필요면 무엇을 기다리는지 (허락 요청·질문 글).
    fn waiting_reason(&self) -> Option<String> {
        let state = self.lock();
        (state.status == SessionStatus::NeedsReview)
            .then(|| state.attention_reason.clone())
            .flatten()
    }

    fn snapshot(&self) -> SessionSnapshot {
        self.snapshot_of(&self.lock())
    }

    fn snapshot_of(&self, state: &SessionState) -> SessionSnapshot {
        SessionSnapshot {
            id: self.id.clone(),
            title: self.title(),
            adapter_id: self.adapter_id.clone(),
            project_id: self.project_id.clone(),
            model: self.model.clone(),
            prompt: self.prompt.clone(),
            status: state.status,
            autonomy_level: state.autonomy_level,
            notification_level: state.notification_level,
            permission_mode: state.permission_mode,
            attention_reason: state.attention_reason.clone(),
            final_message: state.final_message.clone(),
            should_notify: state_machine::should_notify(
                state.status,
                Some(state.notification_level),
            ),
            created_at: self.created_at,
            updated_at: state.updated_at,
            logs: state.logs.clone(),
            workspace: self.workspace,
            workspace_path: state.workspace_path.clone(),
            branch: state.branch.clone(),
            base_commit: state.base_commit.clone(),
            conversation_id: state.conversation_id.clone(),
            running: self.running.load(Ordering::SeqCst),
            tests: state.tests.clone(),
            deferred: state.deferred.clone(),
            last_activity_at: state.last_activity_at,
            usage: total_usage(&state.usage_parts),
            usage_parts: state.usage_parts.clone(),
            open: state.open,
        }
    }

    fn on_event(&self, event: &AgentEvent) -> SessionSnapshot {
        let mut state = self.lock();
        // 대화 기록을 읽은 소식: 토큰과 마지막 활동만 바꾼다 (상태·기록·`updated_at`은 그대로).
        if let AgentEvent::TranscriptRead {
            transcript,
            usage,
            grew,
            timestamp,
            ..
        } = event
        {
            if let Some(usage) = usage {
                match state
                    .usage_parts
                    .iter_mut()
                    .find(|p| &p.transcript == transcript)
                {
                    Some(part) => part.usage = *usage,
                    None => state.usage_parts.push(TranscriptUsage {
                        transcript: transcript.clone(),
                        usage: *usage,
                    }),
                }
            }
            if *grew {
                state.last_activity_at = Some(*timestamp);
            }
            return self.snapshot_of(&state);
        }
        let before = state.status;
        state.status = state_machine::transition_while_waiting(
            state.status,
            state.waiting_tool.as_deref(),
            event,
        );
        // 기다리는 호출: 새 확인 요청이 호출을 알려 주면 그것, 모르는 요청(뒤따르는 알림 등)이면 하던 것을 그대로.
        state.waiting_tool = match (state.status, event) {
            (SessionStatus::NeedsReview, AgentEvent::NeedsUserInput { waiting_tool, .. }) => {
                waiting_tool.clone().or_else(|| {
                    (before == SessionStatus::NeedsReview)
                        .then(|| state.waiting_tool.clone())
                        .flatten()
                })
            }
            (SessionStatus::NeedsReview, _) => state.waiting_tool.clone(),
            _ => None,
        };
        state.updated_at = event.timestamp();
        state.last_activity_at = Some(event.timestamp());
        state.logs.push(log_entry(event));
        match event {
            AgentEvent::NeedsUserInput { reason, .. } | AgentEvent::TurnFailed { reason, .. } => {
                state.attention_reason = Some(reason.clone());
            }
            AgentEvent::TurnCompleted { final_message, .. } => {
                state.final_message = Some(final_message.clone())
            }
            AgentEvent::ToolExecuted {
                test: Some(run),
                timestamp,
                ..
            } => {
                state.tests = TestReport {
                    last: Some(TestRecord {
                        command: run.command.clone(),
                        passed: run.passed,
                        at: *timestamp,
                    }),
                    runs: state.tests.runs + 1,
                    edited_after: false,
                };
            }
            AgentEvent::ToolExecuted {
                tool_name,
                is_error: false,
                ..
            } if FILE_WRITE_TOOLS.contains(&tool_name.as_str()) => state.tests.edited_after = true,
            AgentEvent::ToolDeferred {
                tool_name,
                detail,
                reason,
                timestamp,
                ..
            } if state.deferred.len() < MAX_DEFERRED => state.deferred.push(DeferredCall {
                tool: tool_name.clone(),
                detail: detail.clone(),
                reason: reason.clone(),
                at: *timestamp,
            }),
            _ => {}
        }
        self.snapshot_of(&state)
    }

    /// 어댑터가 끝난 뒤 결과를 반영한다. 사용자가 이미 취소한 세션은 늦게 온 결과로 덮어쓰지 않는다.
    fn reconcile(&self, result: &AgentLoopResult) -> SessionSnapshot {
        let mut state = self.lock();
        if state.status == SessionStatus::Cancelled {
            return self.snapshot_of(&state);
        }
        state.updated_at = Utc::now();
        match result.status {
            LoopStatus::Completed => {
                if state.status != SessionStatus::Done {
                    state.status = SessionStatus::Unread;
                }
                state.final_message = Some(result.message.clone());
                // 스스로 정상 종료했다 (터미널 CLI는 사람이 `/exit` 등으로 끝냄) → 닫힌 세션.
                state.open = false;
            }
            other => {
                state.status = match other {
                    LoopStatus::Cancelled => SessionStatus::Cancelled,
                    LoopStatus::NeedsUserInput => SessionStatus::NeedsReview,
                    _ => SessionStatus::Failed,
                };
                state.attention_reason = Some(result.message.clone());
            }
        }
        self.snapshot_of(&state)
    }

    fn mark_unexpected_failure(&self, reason: &str) -> SessionSnapshot {
        let reason = if reason.trim().is_empty() {
            "알 수 없는 어댑터 오류"
        } else {
            reason
        };
        let mut state = self.lock();
        state.updated_at = Utc::now();
        let at = state.updated_at;
        state.logs.push(SessionLogEntry {
            event_type: "AdapterError".into(),
            summary: reason.into(),
            is_error: true,
            timestamp: at,
        });
        if state.status != SessionStatus::Cancelled {
            state.status = SessionStatus::Failed;
            state.attention_reason = Some(reason.to_string());
        }
        self.snapshot_of(&state)
    }

    fn mark_read(&self) -> SessionSnapshot {
        let mut state = self.lock();
        state.status = state_machine::mark_read(state.status);
        state.updated_at = Utc::now();
        self.snapshot_of(&state)
    }

    /// 사람이 종료(닫기)한다: 돌고 있으면 터미널을 끄고, 어느 쪽이든 닫힌 세션이 된다 (지난 세션으로).
    fn cancel(&self) -> SessionSnapshot {
        let mut state = self.lock();
        state.open = false;
        if !self.running.load(Ordering::SeqCst) && state.status.is_terminal() {
            // 터미널이 이미 꺼진 세션(FIT를 다시 켠 뒤 등)은 닫기만 한다. 상태와 이유는 그대로 둔다.
            state.updated_at = Utc::now();
            let at = state.updated_at;
            state.logs.push(SessionLogEntry {
                event_type: "Closed".into(),
                summary: "닫았어요. 바꾼 파일은 그대로 남아요.".into(),
                is_error: false,
                timestamp: at,
            });
            return self.snapshot_of(&state);
        }
        self.cancel.store(true, Ordering::SeqCst);
        state.status = state_machine::mark_cancelled(state.status);
        state.updated_at = Utc::now();
        let reason = "사용자가 종료했어요. 바꾼 파일은 그대로 남아요.";
        state.attention_reason = Some(reason.to_string());
        let at = state.updated_at;
        state.logs.push(SessionLogEntry {
            event_type: "CancelRequested".into(),
            summary: reason.into(),
            is_error: false,
            timestamp: at,
        });
        self.snapshot_of(&state)
    }

    fn title(&self) -> String {
        self.title.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update_preferences(
        &self,
        autonomy: Option<AutonomyLevel>,
        notification: Option<NotificationLevel>,
        permission: Option<PermissionMode>,
    ) -> SessionSnapshot {
        let mut state = self.lock();
        if let Some(autonomy) = autonomy {
            state.autonomy_level = autonomy;
        }
        if let Some(notification) = notification {
            state.notification_level = notification;
        }
        state.updated_at = Utc::now();
        // 권한을 바꾼 것은 세션 기록에 남긴다 (언제부터 묻지 않았는지 되짚게).
        if let Some(mode) = permission.filter(|m| *m != state.permission_mode) {
            let summary = format!("{} → {}", state.permission_mode.label(), mode.label());
            state.permission_mode = mode;
            let at = state.updated_at;
            state.logs.push(SessionLogEntry {
                event_type: PERMISSION_MODE_CHANGED.into(),
                summary,
                is_error: false,
                timestamp: at,
            });
        }
        self.snapshot_of(&state)
    }
}

/// 타임라인 한 줄 요약. 화면은 왼쪽에 사건 이름(`도구 실행`, `확인 필요` …)을 따로 붙이니 여기서는 되풀이하지 않는다.
/// 사이드바·작업 카드는 이 글만 보여 주므로 도구 이름은 남긴다 (`Bash · git status`).
fn log_entry(event: &AgentEvent) -> SessionLogEntry {
    let (summary, is_error) = match event {
        AgentEvent::TurnStarted { turn_index, .. } => (format!("턴 #{turn_index} 시작"), false),
        AgentEvent::TurnRetried {
            next_max_tokens,
            reason,
            ..
        } => (
            format!("토큰 한도 상향 재시도 (maxTokens={next_max_tokens}): {reason}"),
            false,
        ),
        AgentEvent::ToolRequested {
            tool_name,
            arguments,
            ..
        } => (tool_line(tool_name, &format_args(arguments), 0), false),
        AgentEvent::ToolBlocked {
            tool_name, reason, ..
        } => (format!("{tool_name} 막힘{TOOL_SEP}{reason}"), true),
        AgentEvent::ToolExecuted {
            tool_name,
            duration_ms,
            output,
            is_error,
            ..
        } => (tool_line(tool_name, output, *duration_ms), *is_error),
        AgentEvent::ToolDeferred {
            tool_name,
            detail,
            reason,
            ..
        } => (
            format!(
                "{tool_name}{TOOL_SEP}{} — {}",
                abbreviate(detail, 140),
                abbreviate(deferred_reason(reason), 140)
            ),
            false,
        ),
        AgentEvent::NeedsUserInput {
            attempt_count,
            reason,
            ..
        } => match attempt_count {
            0 | 1 => (reason.clone(), true),
            n => (format!("{reason} ({n}번째)"), true),
        },
        AgentEvent::TurnCompleted {
            turn_count,
            final_message,
            ..
        } => (
            format!("{turn_count}턴{TOOL_SEP}{}", abbreviate(final_message, 140)),
            false,
        ),
        AgentEvent::TurnFailed { reason, .. } => (reason.clone(), true),
        // `on_event`가 기록 없이 따로 다룬다 (여기 오지 않는다).
        AgentEvent::TranscriptRead { transcript, .. } => {
            (format!("대화 기록 읽음: {transcript}"), false)
        }
    };
    SessionLogEntry {
        event_type: event.type_name().to_string(),
        summary,
        is_error,
        timestamp: event.timestamp(),
    }
}

/// 도구 한 줄: `도구 · 내용`, 잘 안 됐으면 `도구 실패 · 사유 · 내용`. 실행 시간은 잰 것(0보다 큼)만 뒤에 붙인다
/// (CLI hook은 시간을 몰라 늘 0).
fn tool_line(tool: &str, output: &str, duration_ms: u64) -> String {
    let output = abbreviate(output, 140);
    let status = TOOL_STATUSES
        .iter()
        .filter(|s| output == **s || output.starts_with(&format!("{s}{TOOL_SEP}")))
        .max_by_key(|s| s.len());
    let mut line = match status {
        Some(_) => format!("{tool} {output}"),
        None if output.is_empty() => tool.to_string(),
        None => format!("{tool}{TOOL_SEP}{output}"),
    };
    if duration_ms > 0 {
        line.push_str(&format!("{TOOL_SEP}{duration_ms}ms"));
    }
    line
}

/// 미룬 이유에서 기록 줄에 필요 없는 앞머리를 뗀다 (`FIT 안전장치: 사람 확인이 필요한 명령입니다 — `).
fn deferred_reason(reason: &str) -> &str {
    let reason = reason.strip_prefix("FIT 안전장치: ").unwrap_or(reason);
    reason
        .strip_prefix("사람 확인이 필요한 명령입니다 — ")
        .unwrap_or(reason)
}
