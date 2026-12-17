//! 관제실 웹 계층: REST API + `/ws/sessions` WebSocket + 내장 UI 페이지.
//! - UI는 이 API와 WebSocket만 통해 SessionManager와 통신한다.
//! - 잘못된 요청은 400, 없는 세션은 404로 `{"error": "..."}` 본문을 돌려준다.
//! - WebSocket은 localhost·127.0.0.1 출처(또는 Origin 없는 로컬 도구)만 받는다.
//! - `/ws/terminals/{id}`: 터미널 세션의 화면 출력(바이너리 프레임)과 키 입력·크기 변경(JSON 텍스트 프레임)을 주고받는다.
//! - 프로젝트 목록을 저장하는 FIT 데이터 폴더가 있으면 세션 기록도 `<FIT 데이터>\sessions`에 저장하고, 다시 켤 때 불러온다.
//!   `/ws/sessions`는 세션 스냅샷 말고도, 목록에서 뺀 세션을 `{"removedId": "<세션ID>"}`로 알린다.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::broadcast;

use super::adapter::AgentAdapter;
use super::diff_store::DiffStore;
use super::flow::{
    FlowError, FlowManager, FlowSnapshot, Gate1Decision, Gate2Decision, NewFlow, RetryTask,
    RoleDefaults, TimelineEntry,
};
use super::guard::PermissionMode;
use super::hooks::{HookError, HookRegistry, TOKEN_HEADER};
use super::journal::{JournalView, ProjectJournal};
use super::memory::{CardInput, CardSummary, MemoryCard, MemoryError, MemoryProposal, MemoryStore};
use super::model::{
    AutonomyLevel, NotificationLevel, SessionSnapshot, SessionStatus, WorkspaceKind,
};
use super::projects::{FoundRepo, Project, ProjectError, ProjectRegistry};
use super::rollback::{RestorePoint, RollbackPreview, RollbackResult, RollbackStore};
use super::search::{
    DEFAULT_LIMIT, DocKind, SearchHit, SearchIndex, SearchQuery, card_docs, journal_docs,
    session_docs, terms,
};
use super::session_manager::{NewSession, SessionBroadcaster, SessionError, SessionManager};
use super::session_store::SessionStore;
use super::terminal::{Terminal, TerminalEvent, TerminalRegistry};
use super::worktree_service::{WorktreeError, WorktreeService};
use crate::harness::event::AgentEventListener;

const INDEX_HTML: &str = include_str!("../../ui/index.html");
const XTERM_JS: &str = include_str!("../../ui/vendor/xterm.js");
const XTERM_CSS: &str = include_str!("../../ui/vendor/xterm.css");
const XTERM_FIT_JS: &str = include_str!("../../ui/vendor/addon-fit.js");
const XTERM_WEBGL_JS: &str = include_str!("../../ui/vendor/addon-webgl.js");
/// 화면 글꼴 Pretendard (가변 굵기, SIL OFL 1.1 — `ui/vendor/LICENSE-pretendard.txt`). 인터넷 없이도 같은 글꼴로 보이게 내장한다.
const PRETENDARD_WOFF2: &[u8] = include_bytes!("../../ui/vendor/pretendard-variable.woff2");
const BROADCAST_BUFFER: usize = 256;

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<SessionManager>,
    events: broadcast::Sender<String>,
    terminals: Arc<TerminalRegistry>,
    worktrees: Option<Arc<WorktreeService>>,
    hooks: Option<Arc<HookRegistry>>,
    projects: Option<Arc<ProjectRegistry>>,
    flows: Option<Arc<FlowManager>>,
    /// 세션 기록 저장소. FIT 데이터 폴더가 없으면(테스트 등) None — 그때는 메모리에만 둔다.
    session_store: Option<Arc<SessionStore>>,
    /// 원본 폴더 세션이 일을 마친 순간의 "바뀐 것". FIT 데이터 폴더가 없으면 None — 그때는 늘 그때그때 계산한다.
    diffs: Option<Arc<DiffStore>>,
    /// 지시마다 남기는 되돌리기 지점. FIT 데이터 폴더가 없으면 None — 그때는 되돌리기를 못 한다.
    rollback: Option<Arc<RollbackStore>>,
    /// 프로젝트별 기록. FIT 데이터 폴더가 없으면 None — 그때는 빈 기록.
    journal: Option<Arc<ProjectJournal>>,
    /// 프로젝트 기억 카드. FIT 데이터 폴더가 없으면 None — 그때는 카드 API가 404.
    memory: Option<Arc<MemoryStore>>,
    /// 통합 검색 색인 (메모리, 검색할 때마다 원본과 맞춘다). SQLite를 못 열면 None — 그때는 검색 API가 500.
    search: Option<Arc<SearchIndex>>,
}

/// 어댑터와 이벤트 영구 기록기로 SessionManager와 WebSocket 브로드캐스트를 묶어 라우터를 만든다.
pub fn build_app(
    adapters: Vec<Arc<dyn AgentAdapter>>,
    persistence: Arc<dyn AgentEventListener>,
) -> Router {
    build_app_with_terminals(adapters, persistence, TerminalRegistry::new())
}

/// 터미널 세션 어댑터와 같은 터미널 보관소를 써서 `/ws/terminals/{id}`가 그 터미널을 찾게 한다.
pub fn build_app_with_terminals(
    adapters: Vec<Arc<dyn AgentAdapter>>,
    persistence: Arc<dyn AgentEventListener>,
    terminals: Arc<TerminalRegistry>,
) -> Router {
    build_app_with_worktrees(adapters, persistence, terminals, None)
}

/// 작업 폴더 정리 서비스까지 연결한다 (`/api/worktrees`). None이면 그 API는 404를 돌려준다.
pub fn build_app_with_worktrees(
    adapters: Vec<Arc<dyn AgentAdapter>>,
    persistence: Arc<dyn AgentEventListener>,
    terminals: Arc<TerminalRegistry>,
    worktrees: Option<Arc<WorktreeService>>,
) -> Router {
    build_app_full(adapters, persistence, terminals, worktrees, None, None)
}

/// CLI hook 수신처까지 연결한다 (`POST /api/hooks/{id}`). None이면 그 API는 404를 돌려준다.
pub fn build_app_full(
    adapters: Vec<Arc<dyn AgentAdapter>>,
    persistence: Arc<dyn AgentEventListener>,
    terminals: Arc<TerminalRegistry>,
    worktrees: Option<Arc<WorktreeService>>,
    hooks: Option<Arc<HookRegistry>>,
    projects: Option<Arc<ProjectRegistry>>,
) -> Router {
    let (events, _) = broadcast::channel::<String>(BROADCAST_BUFFER);
    let sender = events.clone();
    let session_store = projects
        .as_ref()
        .and_then(|p| p.data_dir())
        .map(|dir| SessionStore::new(dir.join(super::session_store::SESSIONS_DIR)));
    let diffs = projects
        .as_ref()
        .and_then(|p| p.data_dir())
        .map(|dir| DiffStore::new(dir.join("diffs")));
    let rollback = projects
        .as_ref()
        .and_then(|p| p.data_dir())
        .map(|dir| RollbackStore::new(dir.join("rollback")));
    let dirty = session_store.clone();
    let finished = diffs.clone();
    let broadcaster: Arc<dyn SessionBroadcaster> = Arc::new(move |snapshot: &SessionSnapshot| {
        if let Some(store) = &dirty {
            store.mark_dirty(&snapshot.id);
        }
        if let Some(diffs) = &finished {
            diffs.observe(snapshot);
        }
        if sender.receiver_count() == 0 {
            return;
        }
        match serde_json::to_string(snapshot) {
            Ok(text) => {
                let _ = sender.send(text);
            }
            Err(e) => tracing::warn!("세션 스냅샷을 JSON으로 바꾸지 못했습니다: {e}"),
        }
    });
    let manager = Arc::new(SessionManager::new(adapters, persistence, broadcaster));
    // 사람이 닫지 않은 세션의 작업 폴더는 자동 정리하지 않는다 (다시 켜도 이어 갈 수 있게, ADR-0013).
    if let Some(worktrees) = &worktrees {
        let sessions = Arc::downgrade(&manager);
        worktrees.set_in_use(Arc::new(move |id: &str| {
            sessions
                .upgrade()
                .is_some_and(|manager| manager.is_open(id))
        }));
    }
    let journal = projects
        .as_ref()
        .and_then(|p| p.data_dir())
        .map(|dir| ProjectJournal::new(dir.join("journal")));
    if let Some(journal) = &journal {
        manager.set_journal(journal.clone());
    }
    let memory = projects
        .as_ref()
        .and_then(|p| p.data_dir())
        .map(|dir| MemoryStore::new(dir.join("memory")));
    let search = SearchIndex::new()
        .inspect_err(|e| tracing::warn!("검색을 끄고 시작합니다: {e}"))
        .ok()
        .map(Arc::new);
    if let Some(store) = &session_store {
        let restored = manager.restore(store.load());
        if !restored.is_empty() {
            tracing::info!("저장해 둔 세션 {}개를 불러왔습니다", restored.len());
        }
        store.start(Arc::downgrade(&manager));
        // 세션마다 남기는 파일(터미널 출력, 일을 마친 순간의 바뀐 것) 중 목록에 없는 세션 것은 지운다.
        let keep: std::collections::HashSet<String> = manager
            .list_sessions(false)
            .into_iter()
            .map(|s| s.id)
            .collect();
        terminals.set_record_dir(store.dir().with_file_name("terminals"));
        terminals.prune_records(&keep);
        if let Some(diffs) = &diffs {
            diffs.prune(&keep);
        }
        if let Some(rollback) = &rollback {
            rollback.prune(&keep);
        }
    }
    let flows = projects.as_ref().map(|projects| {
        let flows = FlowManager::new(
            manager.clone(),
            projects.clone(),
            terminals.clone(),
            projects
                .data_dir()
                .map(|dir| dir.join("flow-defaults.json")),
        );
        if let Some(dir) = projects.data_dir() {
            let restored = flows.restore(dir.join("flows"));
            if restored > 0 {
                tracing::info!("저장해 둔 흐름 {restored}개를 불러왔습니다");
            }
        }
        flows
    });
    router(AppState {
        manager,
        events,
        terminals,
        worktrees,
        hooks,
        projects,
        flows,
        session_store,
        diffs,
        rollback,
        journal,
        memory,
        search,
    })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/index.html", get(index))
        .route("/api/adapters", get(list_adapters))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/sessions/{id}",
            get(get_session)
                .patch(rename_session)
                .delete(remove_session),
        )
        .route("/api/sessions/{id}/resume", post(resume_session))
        .route(
            "/api/sessions/{id}/restore-points",
            get(list_restore_points),
        )
        .route(
            "/api/sessions/{id}/rollback",
            get(preview_rollback).post(rollback_session),
        )
        .route("/api/flows", get(list_flows).post(start_flow))
        .route("/api/flows/defaults", get(flow_defaults))
        .route("/api/flows/{id}", get(get_flow))
        .route("/api/flows/{id}/diff", get(flow_diff))
        .route("/api/flows/{id}/timeline", get(flow_timeline))
        .route("/api/flows/{id}/gate1", post(flow_gate1))
        .route("/api/flows/{id}/gate2", post(flow_gate2))
        .route("/api/flows/{id}/cancel", post(cancel_flow))
        .route("/api/flows/{id}/tasks/{task}/{action}", post(flow_task))
        .route("/api/sessions/{id}/read", post(mark_read))
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route("/api/sessions/{id}/message", post(send_session_message))
        .route("/api/sessions/{id}/permission", post(answer_permission))
        .route("/api/sessions/{id}/preferences", patch(update_preferences))
        .route("/ws/sessions", get(session_socket))
        .route("/ws/terminals/{id}", get(terminal_socket))
        .route("/api/hooks/{id}", post(receive_hook))
        .route("/api/hooks/{id}/memory", post(propose_card))
        .route("/api/projects", get(list_projects).post(add_project))
        .route("/api/projects/discover", get(discover_projects))
        .route("/api/projects/create", post(create_project))
        .route("/api/projects/{id}", axum::routing::delete(remove_project))
        .route("/api/projects/{id}/journal", get(project_journal))
        .route(
            "/api/projects/{id}/permissions",
            get(get_permissions).put(put_permissions),
        )
        .route(
            "/api/projects/{id}/memory",
            get(list_cards).post(create_card),
        )
        .route(
            "/api/projects/{id}/memory/{card}",
            get(get_card).put(update_card).delete(delete_card),
        )
        .route("/api/projects/{id}/memory/proposals", get(list_proposals))
        .route(
            "/api/projects/{id}/memory/proposals/{proposal}/{action}",
            post(decide_proposal),
        )
        .route("/api/search", get(search))
        .route("/api/projects/{id}/worktrees", post(create_named_worktree))
        .route(
            "/api/projects/{id}/worktrees/remove",
            post(remove_named_worktree),
        )
        .route("/api/worktrees", get(list_worktrees))
        .route("/api/worktrees/{id}", get(get_worktree))
        .route("/api/worktrees/{id}/diff", get(worktree_diff))
        .route("/api/worktrees/{id}/keep", post(keep_worktree))
        .route("/api/worktrees/{id}/discard", post(discard_worktree))
        .route("/vendor/xterm.js", get(xterm_js))
        .route("/vendor/xterm.css", get(xterm_css))
        .route("/vendor/addon-fit.js", get(xterm_fit_js))
        .route("/vendor/addon-webgl.js", get(xterm_webgl_js))
        .route("/vendor/pretendard-variable.woff2", get(pretendard_font))
        .with_state(state)
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<SessionError> for ApiError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::BadRequest(message) => Self(StatusCode::BAD_REQUEST, message),
            SessionError::NotFound(message) => Self(StatusCode::NOT_FOUND, message),
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self(
            StatusCode::BAD_REQUEST,
            format!("요청 본문을 읽지 못했습니다: {}", rejection.body_text()),
        )
    }
}

impl From<QueryRejection> for ApiError {
    fn from(rejection: QueryRejection) -> Self {
        Self(
            StatusCode::BAD_REQUEST,
            format!(
                "쿼리 파라미터가 올바르지 않습니다: {}",
                rejection.body_text()
            ),
        )
    }
}

impl From<WorktreeError> for ApiError {
    fn from(error: WorktreeError) -> Self {
        match error {
            WorktreeError::NotFound(message) => Self(StatusCode::NOT_FOUND, message),
            WorktreeError::Busy(message) => Self(StatusCode::CONFLICT, message),
            WorktreeError::Failed(message) => Self(StatusCode::INTERNAL_SERVER_ERROR, message),
        }
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

// ---- 멀티 에이전트 흐름 ----

impl From<FlowError> for ApiError {
    fn from(error: FlowError) -> Self {
        let status = match error {
            FlowError::NotFound(_) => StatusCode::NOT_FOUND,
            FlowError::BadRequest(_) => StatusCode::BAD_REQUEST,
            FlowError::Conflict(_) => StatusCode::CONFLICT,
        };
        Self(status, error.message().to_string())
    }
}

fn flows_of(state: &AppState) -> Result<Arc<FlowManager>, ApiError> {
    state.flows.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "터미널 세션이 꺼져 있어 멀티 에이전트 흐름을 쓸 수 없습니다. fit.toml의 [terminal]을 확인하세요."
                .to_string(),
        )
    })
}

/// 흐름을 바꾸는 요청: 출처를 확인하고 블로킹 스레드에서 처리한다 (git·세션 시작).
async fn flow_action<T: Send + 'static>(
    state: AppState,
    headers: HeaderMap,
    action: impl FnOnce(Arc<FlowManager>) -> Result<T, FlowError> + Send + 'static,
) -> Result<T, Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let flows = flows_of(&state).map_err(IntoResponse::into_response)?;
    tokio::task::spawn_blocking(move || action(flows))
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("흐름 처리 중 오류: {e}"),
            )
            .into_response()
        })?
        .map_err(|e| ApiError::from(e).into_response())
}

async fn list_flows(State(state): State<AppState>) -> ApiResult<Vec<FlowSnapshot>> {
    Ok(Json(flows_of(&state)?.list()))
}

async fn flow_defaults(State(state): State<AppState>) -> ApiResult<RoleDefaults> {
    Ok(Json(flows_of(&state)?.defaults()))
}

async fn get_flow(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<FlowSnapshot> {
    Ok(Json(flows_of(&state)?.get(&id)?))
}

/// 오케스트레이션 통합 타임라인: 흐름 사건과 참여 세션의 핵심 기록을 시간순으로.
async fn flow_timeline(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Vec<TimelineEntry>> {
    Ok(Json(flows_of(&state)?.timeline(&id)?))
}

/// 합친 결과 전체 변경 (git을 부르므로 블로킹 스레드에서).
async fn flow_diff(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let flows = match flows_of(&state) {
        Ok(flows) => flows,
        Err(e) => return e.into_response(),
    };
    match tokio::task::spawn_blocking(move || flows.diff(&id)).await {
        Ok(Ok(diff)) => Json(diff).into_response(),
        Ok(Err(e)) => ApiError::from(e).into_response(),
        Err(e) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("변경 내용을 읽지 못했습니다: {e}"),
        )
        .into_response(),
    }
}

async fn start_flow(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<NewFlow>, JsonRejection>,
) -> Result<(StatusCode, Json<FlowSnapshot>), Response> {
    let Json(request) = body.map_err(|e| ApiError::from(e).into_response())?;
    let flow = flow_action(state, headers, move |flows| flows.start(request)).await?;
    Ok((StatusCode::CREATED, Json(flow)))
}

async fn flow_gate1(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Gate1Decision>, JsonRejection>,
) -> Result<Json<FlowSnapshot>, Response> {
    let Json(decision) = body.map_err(|e| ApiError::from(e).into_response())?;
    flow_action(state, headers, move |flows| {
        flows.decide_gate1(&id, decision)
    })
    .await
    .map(Json)
}

#[derive(serde::Deserialize)]
struct Gate2Body {
    decision: Gate2Decision,
}

async fn flow_gate2(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Gate2Body>, JsonRejection>,
) -> Result<Json<FlowSnapshot>, Response> {
    let Json(Gate2Body { decision }) = body.map_err(|e| ApiError::from(e).into_response())?;
    flow_action(state, headers, move |flows| {
        flows.decide_gate2(&id, decision)
    })
    .await
    .map(Json)
}

async fn cancel_flow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<FlowSnapshot>, Response> {
    flow_action(state, headers, move |flows| flows.cancel(&id))
        .await
        .map(Json)
}

/// 작업 하나만 다시 하기(`retry`, 몸은 비우거나 `{agent?, detail?}`) / 빼고 계속(`skip`).
async fn flow_task(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, task, action)): Path<(String, String, String)>,
    body: axum::body::Bytes,
) -> Result<Json<FlowSnapshot>, Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    match action.as_str() {
        "retry" => {
            let change: RetryTask = if body.iter().all(u8::is_ascii_whitespace) {
                RetryTask::default()
            } else {
                serde_json::from_slice(&body).map_err(|e| {
                    ApiError(
                        StatusCode::BAD_REQUEST,
                        format!("다시 하기 요청을 읽지 못했어요: {e}"),
                    )
                    .into_response()
                })?
            };
            flow_action(state, headers, move |flows| {
                flows.retry_task(&id, &task, change)
            })
            .await
        }
        "skip" => flow_action(state, headers, move |flows| flows.skip_task(&id, &task)).await,
        other => Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("알 수 없는 동작이에요: {other} (retry, skip 중에서)"),
        )
        .into_response()),
    }
    .map(Json)
}

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn xterm_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        XTERM_JS,
    )
}

async fn xterm_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        XTERM_CSS,
    )
}

async fn xterm_fit_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        XTERM_FIT_JS,
    )
}

async fn xterm_webgl_js() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        XTERM_WEBGL_JS,
    )
}

/// 글꼴은 2MB라 화면을 열 때마다 다시 받지 않게 오래 캐시한다 (파일이 바뀌면 바이너리와 함께 바뀐다).
async fn pretendard_font() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "font/woff2"),
            (header::CACHE_CONTROL, "public, max-age=604800"),
        ],
        PRETENDARD_WOFF2,
    )
}

async fn list_adapters(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.manager.list_adapters())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    needs_review_only: Option<bool>,
}

async fn list_sessions(
    State(state): State<AppState>,
    query: Result<Query<ListQuery>, QueryRejection>,
) -> ApiResult<Vec<SessionSnapshot>> {
    let Query(query) = query?;
    Ok(Json(
        state
            .manager
            .list_sessions(query.needs_review_only.unwrap_or(false)),
    ))
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<SessionSnapshot> {
    Ok(Json(state.manager.get_session(&id)?))
}

async fn create_session(
    State(state): State<AppState>,
    body: Result<Json<NewSession>, JsonRejection>,
) -> Result<(StatusCode, Json<SessionSnapshot>), ApiError> {
    let Json(mut request) = body?;
    if let Some(projects) = &state.projects {
        match request.project_id.as_deref().map(str::trim) {
            Some(id) if !id.is_empty() => {
                let (_, manager) = projects
                    .get(Some(id))
                    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.message().to_string()))?;
                request.folder = None;
                if let Some(name) = request
                    .worktree
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                {
                    let found = manager
                        .named_worktrees()
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?
                        .into_iter()
                        .find(|w| w.branch == name)
                        .ok_or_else(|| {
                            ApiError(
                                StatusCode::BAD_REQUEST,
                                format!("워크트리를 찾을 수 없어요: {name}"),
                            )
                        })?;
                    request.folder = Some(found.path);
                }
                let wants_worktree = match request.workspace {
                    Some(kind) => kind == WorkspaceKind::Worktree,
                    None => request
                        .base_ref
                        .as_deref()
                        .is_some_and(|r| !r.trim().is_empty()),
                };
                if wants_worktree && !manager.is_git() {
                    return Err(ApiError(
                        StatusCode::BAD_REQUEST,
                        crate::control::worktree::NOT_GIT.to_string(),
                    ));
                }
            }
            _ => {
                let terminal =
                    state.manager.list_adapters().iter().any(|a| {
                        a.terminal && Some(a.id.as_str()) == request.adapter_id.as_deref()
                    });
                if terminal {
                    request.project_id = Some(projects.get(None)?.0.id);
                }
            }
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(state.manager.start_session(request)?),
    ))
}

impl From<ProjectError> for ApiError {
    fn from(error: ProjectError) -> Self {
        let status = match error {
            ProjectError::NotFound(_) => StatusCode::NOT_FOUND,
            ProjectError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ProjectError::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, error.message().to_string())
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectList {
    projects: Vec<Project>,
}

#[derive(serde::Deserialize)]
struct AddProject {
    path: String,
}

fn projects_of(state: &AppState) -> Result<Arc<ProjectRegistry>, ApiError> {
    state.projects.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "터미널 세션(프로젝트)이 꺼져 있습니다. fit.toml의 [terminal]을 확인하세요."
                .to_string(),
        )
    })
}

async fn list_projects(State(state): State<AppState>) -> ApiResult<ProjectList> {
    let projects = projects_of(&state)?;
    Ok(Json(ProjectList {
        projects: projects.list(),
    }))
}

/// 저장소 폴더를 프로젝트로 추가한다 (git으로 확인하므로 블로킹 스레드에서).
async fn add_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<AddProject>, JsonRejection>,
) -> Result<(StatusCode, Json<Project>), Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let projects = projects_of(&state).map_err(IntoResponse::into_response)?;
    let Json(request) = body.map_err(|e| ApiError::from(e).into_response())?;
    let path = std::path::PathBuf::from(request.path.trim().trim_matches('"'));
    let project = tokio::task::spawn_blocking(move || projects.add(&path))
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("프로젝트 추가 중 오류: {e}"),
            )
            .into_response()
        })?
        .map_err(|e| ApiError::from(e).into_response())?;
    Ok((StatusCode::CREATED, Json(project)))
}

/// 흔한 위치에서 아직 목록에 없는 git 저장소 (폴더를 훑으므로 블로킹 스레드에서).
async fn discover_projects(State(state): State<AppState>) -> ApiResult<Vec<FoundRepo>> {
    let projects = projects_of(&state)?;
    let found = tokio::task::spawn_blocking(move || projects.discover())
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("저장소를 찾는 중 오류: {e}"),
            )
        })?;
    Ok(Json(found))
}

#[derive(serde::Deserialize)]
struct CreateProject {
    /// 새 폴더를 만들 위치 (예: `C:\`)
    parent: String,
    /// 새 폴더 이름
    name: String,
}

/// 새 폴더를 만들어 git 저장소로 시작하고 프로젝트로 추가한다.
async fn create_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<CreateProject>, JsonRejection>,
) -> Result<(StatusCode, Json<Project>), Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let projects = projects_of(&state).map_err(IntoResponse::into_response)?;
    let Json(request) = body.map_err(|e| ApiError::from(e).into_response())?;
    let parent = std::path::PathBuf::from(request.parent.trim().trim_matches('"'));
    let project = tokio::task::spawn_blocking(move || projects.create(&parent, &request.name))
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("프로젝트 만들기 중 오류: {e}"),
            )
            .into_response()
        })?
        .map_err(|e| ApiError::from(e).into_response())?;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn remove_project(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    match projects_of(&state).and_then(|p| p.remove(&id).map_err(ApiError::from)) {
        Ok(()) => {
            if let Some(journal) = &state.journal {
                journal.remove(&id);
            }
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// 프로젝트 권한: 사람이 허락한 명령 (안전장치가 자동 허락, ADR-0011).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Permissions {
    allow_commands: Vec<String>,
}

async fn get_permissions(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Permissions> {
    let (project, _) = projects_of(&state)?.get(Some(&id))?;
    Ok(Json(Permissions {
        allow_commands: project.allow_commands,
    }))
}

/// 허락 명령 목록을 통째로 바꾼다. 돌고 있는 세션에도 다음 명령부터 바로 적용된다 (안전장치가 명령마다 읽는다).
async fn put_permissions(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<Permissions>, JsonRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let result = body.map_err(ApiError::from).and_then(|Json(request)| {
        let projects = projects_of(&state)?;
        Ok(projects.set_allow_commands(&id, &request.allow_commands)?)
    });
    match result {
        Ok(allow_commands) => Json(Permissions { allow_commands }).into_response(),
        Err(e) => e.into_response(),
    }
}

/// 프로젝트 기록: 안전장치가 막은 일·사람이 멈춘 턴·실패한 세션·되돌린 지시 (최근 것부터) + 자주 있었던 일.
async fn project_journal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<JournalView> {
    let projects = projects_of(&state)?;
    if !projects.list().iter().any(|p| p.id == id) {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("프로젝트를 찾을 수 없습니다: {id}"),
        ));
    }
    let view = state
        .journal
        .as_ref()
        .map(|journal| journal.view(&id))
        .unwrap_or_default();
    Ok(Json(view))
}

// ---- 프로젝트 기억 카드 · 통합 검색 (ADR-0007) ----

impl From<MemoryError> for ApiError {
    fn from(error: MemoryError) -> Self {
        let status = match error {
            MemoryError::NotFound(_) => StatusCode::NOT_FOUND,
            MemoryError::BadRequest(_) => StatusCode::BAD_REQUEST,
            MemoryError::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, error.message().to_string())
    }
}

/// 카드 API를 쓸 수 있는지(FIT 데이터 폴더)와 프로젝트가 목록에 있는지 확인한다 (git을 부르지 않는 확인).
fn memory_of(state: &AppState, project: &str) -> Result<Arc<MemoryStore>, ApiError> {
    let projects = projects_of(state)?;
    projects.get(Some(project)).map_err(ApiError::from)?;
    state.memory.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "FIT 데이터 폴더가 없어 기억 카드를 쓸 수 없어요.".to_string(),
        )
    })
}

#[derive(serde::Serialize)]
struct CardList {
    cards: Vec<CardSummary>,
}

/// 프로젝트 기억 카드 목록 (본문 뺌, 최근에 고친 것부터).
async fn list_cards(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<CardList> {
    let memory = memory_of(&state, &id)?;
    Ok(Json(CardList {
        cards: memory.list(&id).iter().map(CardSummary::from).collect(),
    }))
}

async fn get_card(
    State(state): State<AppState>,
    Path((id, card)): Path<(String, String)>,
) -> ApiResult<MemoryCard> {
    let memory = memory_of(&state, &id)?;
    Ok(Json(memory.get(&id, &card)?))
}

/// 새 카드 (사람만 쓴다). 길이를 넘거나 비밀값이 있으면 400.
async fn create_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<CardInput>, JsonRejection>,
) -> Result<(StatusCode, Json<MemoryCard>), Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let memory = memory_of(&state, &id).map_err(IntoResponse::into_response)?;
    let Json(input) = body.map_err(|e| ApiError::from(e).into_response())?;
    let card = memory
        .create(&id, input)
        .map_err(|e| ApiError::from(e).into_response())?;
    Ok((StatusCode::CREATED, Json(card)))
}

/// 카드를 통째로 바꾼다.
async fn update_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, card)): Path<(String, String)>,
    body: Result<Json<CardInput>, JsonRejection>,
) -> Result<Json<MemoryCard>, Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let memory = memory_of(&state, &id).map_err(IntoResponse::into_response)?;
    let Json(input) = body.map_err(|e| ApiError::from(e).into_response())?;
    memory
        .update(&id, &card, input)
        .map(Json)
        .map_err(|e| ApiError::from(e).into_response())
}

async fn delete_card(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, card)): Path<(String, String)>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    match memory_of(&state, &id).and_then(|m| m.delete(&id, &card).map_err(ApiError::from)) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(serde::Serialize)]
struct ProposalList {
    proposals: Vec<MemoryProposal>,
}

/// 에이전트가 제안한 카드 목록 (보류 포함, 최근 것부터). 사람이 남기기 전에는 카드가 아니다 (ADR-0008).
async fn list_proposals(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<ProposalList> {
    let memory = memory_of(&state, &id)?;
    Ok(Json(ProposalList {
        proposals: memory.proposals(&id),
    }))
}

/// 사람이 제안을 정한다: `keep`(카드로, 본문에 고친 내용을 줄 수 있다 → 201 카드) ·
/// `refuse`(지움 → 204) · `defer`(보류 → 200 제안).
async fn decide_proposal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, proposal, action)): Path<(String, String, String)>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let memory = match memory_of(&state, &id) {
        Ok(memory) => memory,
        Err(e) => return e.into_response(),
    };
    let result = match action.as_str() {
        "keep" => {
            // 고친 내용이 없으면 제안 그대로 남긴다.
            let edited = if body.iter().all(u8::is_ascii_whitespace) {
                None
            } else {
                match serde_json::from_slice::<CardInput>(&body) {
                    Ok(input) => Some(input),
                    Err(e) => {
                        return ApiError(
                            StatusCode::BAD_REQUEST,
                            format!("카드 내용을 읽지 못했어요: {e}"),
                        )
                        .into_response();
                    }
                }
            };
            memory
                .keep_proposal(&id, &proposal, edited)
                .map(|card| (StatusCode::CREATED, Json(card)).into_response())
        }
        "refuse" => memory
            .refuse_proposal(&id, &proposal)
            .map(|()| StatusCode::NO_CONTENT.into_response()),
        "defer" => memory
            .defer_proposal(&id, &proposal)
            .map(|p| Json(p).into_response()),
        other => {
            return ApiError(
                StatusCode::NOT_FOUND,
                format!("알 수 없는 동작이에요: {other} (keep, refuse, defer 중에서)"),
            )
            .into_response();
        }
    };
    result.unwrap_or_else(|e| ApiError::from(e).into_response())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProposalReply {
    id: String,
    project_id: String,
    /// 제안한 에이전트가 읽는 글 (`fit memory propose`가 그대로 보여 준다)
    message: String,
}

/// 에이전트의 기억 카드 제안 (`fit memory propose` → 세션 hook 주소 + `/memory`).
/// - hook처럼 세션 토큰을 보고, 브라우저에서 온 요청은 받지 않는다.
/// - 프로젝트는 에이전트가 고르지 않고 FIT가 그 세션의 프로젝트로 정한다.
/// - 받으면 세션 기록에 한 줄 남긴다 (화면이 그 소식으로 제안을 다시 읽는다).
async fn propose_card(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<CardInput>, JsonRejection>,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return ApiError(
            StatusCode::FORBIDDEN,
            "브라우저에서 보낸 제안은 받지 않아요.".to_string(),
        )
        .into_response();
    }
    let Some(hooks) = state.hooks.clone() else {
        return ApiError(
            StatusCode::NOT_FOUND,
            "hook 수신이 꺼져 있어요.".to_string(),
        )
        .into_response();
    };
    let token = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    match hooks.check_token(&id, token) {
        Ok(()) => {}
        Err(HookError::NotFound) => {
            return ApiError(
                StatusCode::NOT_FOUND,
                "제안을 받을 세션이 없어요. FIT가 띄운 세션이 끝났을 수 있어요.".to_string(),
            )
            .into_response();
        }
        Err(HookError::Forbidden) => {
            return ApiError(
                StatusCode::FORBIDDEN,
                "hook 토큰이 맞지 않아요.".to_string(),
            )
            .into_response();
        }
    }
    let Json(input) = match body {
        Ok(input) => input,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let session = match state.manager.get_session(&id) {
        Ok(session) => session,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let project = match projects_of(&state)
        .and_then(|p| p.get(session.project_id.as_deref()).map_err(ApiError::from))
    {
        Ok((project, _)) => project.id,
        Err(e) => return e.into_response(),
    };
    let memory = match memory_of(&state, &project) {
        Ok(memory) => memory,
        Err(e) => return e.into_response(),
    };
    let proposal = match memory.propose(&project, input, &id, &session.adapter_id) {
        Ok(proposal) => proposal,
        Err(e) => return ApiError::from(e).into_response(),
    };
    state.manager.record_memory_proposal(
        &id,
        &format!("기억 카드 제안: {} ({})", proposal.title, proposal.id),
    );
    let message = format!(
        "제안했어요 ({}, 프로젝트 {project}). 사람이 남기기를 누르면 기억 카드가 돼요.",
        proposal.id
    );
    (
        StatusCode::CREATED,
        Json(ProposalReply {
            id: proposal.id,
            project_id: project,
            message,
        }),
    )
        .into_response()
}

#[derive(Deserialize)]
struct SearchParams {
    q: Option<String>,
    project: Option<String>,
    /// `CARD,SESSION,JOURNAL` 중 쉼표로. 비우면 모두.
    kind: Option<String>,
    limit: Option<usize>,
}

#[derive(serde::Serialize)]
struct SearchResults {
    results: Vec<SearchHit>,
    /// 찾은 검색어 (화면이 글 조각에서 표시할 때 쓴다)
    terms: Vec<String>,
}

/// 통합 검색: 기억 카드·FIT 세션 기록·프로젝트 기록을 관련도 순으로.
/// 찾기 전에 고른 종류의 원본을 색인과 맞춘다 (파일을 읽으므로 블로킹 스레드에서).
async fn search(
    State(state): State<AppState>,
    params: Result<Query<SearchParams>, QueryRejection>,
) -> ApiResult<SearchResults> {
    let Query(params) = params?;
    let text = params.q.unwrap_or_default();
    let terms = terms(&text);
    if terms.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "검색어를 적어 주세요.".to_string(),
        ));
    }
    let mut kinds: Vec<DocKind> = Vec::new();
    for part in params.kind.as_deref().unwrap_or_default().split(',') {
        if part.trim().is_empty() {
            continue;
        }
        let kind = DocKind::parse(part).ok_or_else(|| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!("알 수 없는 종류예요: {part} (CARD, SESSION, JOURNAL 중에서)"),
            )
        })?;
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    if kinds.is_empty() {
        kinds = DocKind::ALL.to_vec();
    }
    let index = state.search.clone().ok_or_else(|| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "검색 색인을 만들지 못해 검색을 쓸 수 없어요.".to_string(),
        )
    })?;
    let project = params
        .project
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT);
    let results = tokio::task::spawn_blocking(move || {
        let projects: Vec<String> = state
            .projects
            .as_ref()
            .map(|p| p.all().into_iter().map(|(project, _)| project.id).collect())
            .unwrap_or_default();
        for kind in &kinds {
            let docs = match kind {
                DocKind::Card => match &state.memory {
                    Some(memory) => projects
                        .iter()
                        .flat_map(|p| card_docs(p, &memory.list(p)))
                        .collect(),
                    None => Vec::new(),
                },
                DocKind::Session => session_docs(&state.manager.list_sessions(false)),
                DocKind::Journal => match &state.journal {
                    Some(journal) => projects
                        .iter()
                        .flat_map(|p| journal_docs(p, &journal.view(p).entries))
                        .collect(),
                    None => Vec::new(),
                },
            };
            index.sync(*kind, docs);
        }
        index.search(&SearchQuery {
            text: &text,
            project: project.as_deref(),
            kinds: &kinds,
            limit,
        })
    })
    .await
    .map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("검색 중 오류: {e}"),
        )
    })?;
    Ok(Json(SearchResults { results, terms }))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewNamedWorktree {
    name: String,
    /// 새 브랜치의 시작점 (브랜치·커밋). 비우면 저장소의 지금 HEAD. 이미 있는 브랜치면 쓰지 않는다.
    base: Option<String>,
}

/// 이름을 붙인 워크트리 만들기. 브랜치 이름은 적은 그대로(이미 있는 브랜치면 그 브랜치를 연다).
async fn create_named_worktree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<NewNamedWorktree>, JsonRejection>,
) -> Result<(StatusCode, Json<crate::control::worktree::NamedWorktree>), Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let Json(request) = body.map_err(|e| ApiError::from(e).into_response())?;
    let projects = projects_of(&state).map_err(IntoResponse::into_response)?;
    let (_, manager) = projects
        .get(Some(&id))
        .map_err(|e| ApiError::from(e).into_response())?;
    let created = tokio::task::spawn_blocking(move || {
        manager.create_named(&request.name, request.base.as_deref())
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())?
    .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e).into_response())?;
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveNamedWorktree {
    branch: String,
    #[serde(default)]
    delete_branch: bool,
}

/// 이름을 붙인 워크트리 정리. 그 폴더에서 돌고 있는 세션이 있거나 커밋 안 한 변경이 있으면 거절한다.
async fn remove_named_worktree(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<RemoveNamedWorktree>, JsonRejection>,
) -> Result<Json<serde_json::Value>, Response> {
    if let Some(forbidden) = reject_origin(&headers) {
        return Err(forbidden);
    }
    let Json(request) = body.map_err(|e| ApiError::from(e).into_response())?;
    let projects = projects_of(&state).map_err(IntoResponse::into_response)?;
    let (_, manager) = projects
        .get(Some(&id))
        .map_err(|e| ApiError::from(e).into_response())?;
    let target = manager
        .named_worktrees()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e).into_response())?
        .into_iter()
        .find(|w| w.branch == request.branch)
        .ok_or_else(|| {
            ApiError(
                StatusCode::NOT_FOUND,
                format!("워크트리를 찾을 수 없어요: {}", request.branch),
            )
            .into_response()
        })?;
    let path = target.path.to_string_lossy().into_owned();
    let busy: Vec<String> = state
        .manager
        .list_sessions(false)
        .into_iter()
        .filter(|s| s.running && s.workspace_path.as_deref() == Some(path.as_str()))
        .map(|s| s.title)
        .collect();
    if !busy.is_empty() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "이 워크트리에서 돌고 있는 세션이 있어 정리하지 않았어요 ({}).",
                busy.join(", ")
            ),
        )
        .into_response());
    }
    let message = tokio::task::spawn_blocking(move || {
        manager.remove_named(&request.branch, request.delete_branch)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response())?
    .map_err(|e| ApiError(StatusCode::CONFLICT, e).into_response())?;
    Ok(Json(serde_json::json!({ "message": message })))
}

async fn mark_read(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<SessionSnapshot> {
    Ok(Json(state.manager.mark_read(&id)?))
}

async fn cancel_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<SessionSnapshot> {
    Ok(Json(state.manager.cancel_session(&id)?))
}

#[derive(Deserialize)]
struct MessageBody {
    text: String,
}

/// 터미널 없는 세션(ACP)에 이어서 시킨다.
async fn send_session_message(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<MessageBody>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    match state.manager.send_message(&id, &body.text) {
        Ok(()) => session_response(&state, &id),
        Err(e) => ApiError::from(e).into_response(),
    }
}

#[derive(Deserialize)]
struct PermissionBody {
    allow: bool,
}

/// 터미널 없는 세션(ACP)의 허락 요청에 사람이 답한다.
async fn answer_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PermissionBody>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    match state.manager.answer_permission(&id, body.allow) {
        Ok(()) => session_response(&state, &id),
        Err(e) => ApiError::from(e).into_response(),
    }
}

fn session_response(state: &AppState, id: &str) -> Response {
    match state.manager.get_session(id) {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => ApiError::from(e).into_response(),
    }
}

/// 끝난 터미널 세션을 같은 작업 폴더에서 이어 간다. 작업 폴더를 확인하느라 git을 부르므로 블로킹 스레드에서 한다.
async fn resume_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let manager = state.manager.clone();
    match tokio::task::spawn_blocking(move || manager.resume_session(&id)).await {
        Ok(Ok(snapshot)) => Json(snapshot).into_response(),
        Ok(Err(e)) => ApiError::from(e).into_response(),
        Err(e) => ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("세션을 이어 가지 못했습니다: {e}"),
        )
        .into_response(),
    }
}

// ---- 지시 되돌리기 ----

#[derive(Debug, serde::Serialize)]
struct RestorePoints {
    points: Vec<RestorePoint>,
}

/// 세션의 되돌리기 지점 (최근 것부터). 지점이 없으면 빈 목록.
async fn list_restore_points(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<RestorePoints> {
    state.manager.get_session(&id)?;
    let points = state
        .rollback
        .as_ref()
        .map(|store| store.points(&id))
        .unwrap_or_default();
    Ok(Json(RestorePoints { points }))
}

/// 되돌릴 세션의 지점 저장소와 폴더. 에이전트가 일하는 중(작업 중·확인 필요)이면 409.
fn rollback_target(
    state: &AppState,
    id: &str,
) -> Result<(Arc<RollbackStore>, SessionSnapshot, std::path::PathBuf), ApiError> {
    let session = state.manager.get_session(id)?;
    let store = state.rollback.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "되돌리기 지점을 남기지 않는 FIT입니다.".into(),
        )
    })?;
    if matches!(
        session.status,
        SessionStatus::Working | SessionStatus::NeedsReview
    ) {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "에이전트가 일하는 중이라 되돌릴 수 없어요. 멈춘 뒤에 해 주세요.".into(),
        ));
    }
    let folder = session
        .workspace_path
        .clone()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            ApiError(
                StatusCode::CONFLICT,
                "이 세션은 되돌릴 폴더가 없어요.".into(),
            )
        })?;
    Ok((store, session, folder))
}

#[derive(Debug, Deserialize)]
struct RollbackQuery {
    point: u32,
}

/// 지점으로 되돌리면 무엇이 바뀌는지 (파일 목록·그사이 커밋).
async fn preview_rollback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    query: Result<Query<RollbackQuery>, QueryRejection>,
) -> ApiResult<RollbackPreview> {
    let Query(query) = query?;
    let (store, session, folder) = rollback_target(&state, &id)?;
    let shared = session.workspace == WorkspaceKind::Original;
    let preview =
        tokio::task::spawn_blocking(move || store.preview(&id, query.point, &folder, shared))
            .await
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(preview))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollbackRequest {
    point: u32,
    /// 이 파일만 (없으면 미리 보기의 모든 파일)
    #[serde(default)]
    paths: Option<Vec<String>>,
}

/// 지점으로 되돌린다: 파일만 그때 모습으로, 커밋은 그대로. 세션 기록에 남긴다.
async fn rollback_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<RollbackRequest>, JsonRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let result = async {
        let Json(request) = body?;
        let (store, _, folder) = rollback_target(&state, &id)?;
        let session = id.clone();
        let result = tokio::task::spawn_blocking(move || {
            store.restore(&session, request.point, &folder, request.paths.as_deref())
        })
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
        state
            .manager
            .record_rollback(&id, &rollback_summary(&result), !result.restored.is_empty());
        Ok::<_, ApiError>(result)
    }
    .await;
    match result {
        Ok(result) => Json(result).into_response(),
        Err(e) => e.into_response(),
    }
}

/// 세션 기록 한 줄: "2번째 지시("로그인 고쳐 줘") 전으로 되돌림 — 파일 3개 (되돌리기 전 모습은 지점 #5), 그사이 커밋 1개는 그대로".
fn rollback_summary(result: &RollbackResult) -> String {
    let target = match result.point.kind {
        super::rollback::PointKind::Turn => match &result.point.prompt {
            Some(prompt) => format!("{}번째 지시(\"{prompt}\") 전으로", result.point.turn),
            None => format!("{}번째 지시 전으로", result.point.turn),
        },
        super::rollback::PointKind::BeforeRollback => {
            format!("되돌리기 전(지점 #{})으로", result.point.id)
        }
    };
    let mut summary = format!(
        "{target} 되돌림 — 파일 {}개 (되돌리기 전 모습은 지점 #{})",
        result.restored.len(),
        result.undo_point.id
    );
    if !result.commits_since.is_empty() {
        summary.push_str(&format!(
            ", 그사이 커밋 {}개는 그대로",
            result.commits_since.len()
        ));
    }
    summary
}

/// 끝난 세션을 목록(과 저장된 기록)에서 뺀다. 작업 폴더·브랜치는 그대로 남는다.
async fn remove_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    if let Err(e) = state.manager.remove_session(&id) {
        return ApiError::from(e).into_response();
    }
    if let Some(store) = &state.session_store {
        store.mark_dirty(&id);
    }
    if let Some(diffs) = &state.diffs {
        diffs.remove(&id);
    }
    if let Some(rollback) = &state.rollback {
        rollback.remove(&id);
    }
    state.terminals.remove_record(&id);
    let _ = state.events.send(json!({ "removedId": id }).to_string());
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Deserialize)]
struct RenameSession {
    title: String,
}

/// 세션 이름 바꾸기 (`PATCH /api/sessions/{id}`, `{"title": "…"}`). 바뀐 세션은 WebSocket으로도 알리고 저장한다.
async fn rename_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<RenameSession>, JsonRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let result = body
        .map_err(ApiError::from)
        .and_then(|Json(request)| Ok(state.manager.rename_session(&id, &request.title)?));
    match result {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePreferences {
    autonomy_level: Option<AutonomyLevel>,
    notification_level: Option<NotificationLevel>,
    permission_mode: Option<PermissionMode>,
}

/// 세션 설정 바꾸기. 권한 모드를 넓힐 수 있어서 다른 출처(Origin)의 요청은 403으로 막는다.
async fn update_preferences(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<UpdatePreferences>, JsonRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let result = body.map_err(ApiError::from).and_then(|Json(request)| {
        Ok(state.manager.update_preferences(
            &id,
            request.autonomy_level,
            request.notification_level,
            request.permission_mode,
        )?)
    });
    match result {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(e) => e.into_response(),
    }
}

/// 출처 검사를 업그레이드 요청 검증보다 먼저 해서, 허용되지 않은 출처는 항상 403으로 막는다.
async fn session_socket(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let receiver = state.events.subscribe();
    upgrade.on_upgrade(move |socket| relay_snapshots(socket, receiver))
}

/// 브로드캐스트 채널의 스냅샷 JSON을 클라이언트로 흘려보낸다. 전송이 실패하거나 클라이언트가 닫으면 이 연결만 정리한다.
async fn relay_snapshots(mut socket: WebSocket, mut receiver: broadcast::Receiver<String>) {
    loop {
        tokio::select! {
            message = receiver.recv() => match message {
                Ok(text) => {
                    if socket.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::debug!("느린 WebSocket 클라이언트가 스냅샷 {skipped}개를 건너뛰었습니다");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            // Close 프레임을 받아도 바로 끊지 않고 한 번 더 읽는다. 그때 Close 응답이 나가고 None이 와서 정상 종료된다.
            incoming = socket.recv() => match incoming {
                Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

/// CLI hook 수신: `fit.exe hook`이 보낸 hook JSON을 세션 상태로 바꾼다. 브라우저 요청·틀린 토큰은 거절한다.
async fn receive_hook(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return (
            StatusCode::FORBIDDEN,
            "브라우저에서 보낸 hook은 받지 않습니다.",
        )
            .into_response();
    }
    let Some(hooks) = state.hooks.clone() else {
        return (StatusCode::NOT_FOUND, "hook 수신이 꺼져 있습니다.").into_response();
    };
    let token = headers
        .get(TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            "hook JSON 형식이 올바르지 않습니다.",
        )
            .into_response();
    };
    let manager = state.manager.clone();
    let rollback = state.rollback.clone();
    let delivered = tokio::task::spawn_blocking(move || {
        let delivered = hooks.deliver(&id, &token, &payload);
        // CLI 대화 ID(claude·codex `session_id`, agy는 FIT가 같은 이름으로 바꿔 보냄)를 세션에 남겨 이어 가기에 쓴다.
        if delivered.is_ok()
            && let Some(conversation) = payload["session_id"].as_str()
        {
            manager.link_conversation(&id, conversation);
        }
        // 지시를 보냈으면 되돌리기 지점을 남긴다. CLI는 이 응답(hook 끝)을 기다린 뒤 일을 시작하므로 일하기 전 모습이다.
        if delivered.is_ok()
            && payload["hook_event_name"] == "UserPromptSubmit"
            && let Some(store) = &rollback
            && let Ok(session) = manager.get_session(&id)
            && let Some(folder) = &session.workspace_path
            && let Err(e) = store.take_turn_point(
                &id,
                std::path::Path::new(folder),
                payload["prompt"].as_str(),
            )
        {
            tracing::warn!("세션 {id}의 되돌리기 지점을 남기지 못했습니다: {e}");
        }
        delivered
    })
    .await;
    match delivered {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(HookError::NotFound)) => {
            (StatusCode::NOT_FOUND, "hook을 받을 세션이 없습니다.").into_response()
        }
        Ok(Err(HookError::Forbidden)) => {
            (StatusCode::FORBIDDEN, "hook 토큰이 맞지 않습니다.").into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("hook 처리 중 오류: {e}"),
        )
            .into_response(),
    }
}

/// git을 부르는 작업 폴더 일을 블로킹 스레드에서 돌린다. 정리 서비스가 꺼져 있으면 404.
async fn with_worktrees<T: Send + 'static>(
    state: &AppState,
    work: impl FnOnce(&WorktreeService) -> Result<T, WorktreeError> + Send + 'static,
) -> ApiResult<T> {
    let service = state.worktrees.clone().ok_or_else(|| {
        ApiError(
            StatusCode::NOT_FOUND,
            "터미널 세션(워크트리)이 꺼져 있습니다. fit.toml의 [terminal]을 확인하세요."
                .to_string(),
        )
    })?;
    let result = tokio::task::spawn_blocking(move || work(&service))
        .await
        .map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("워크트리 처리 중 오류: {e}"),
            )
        })?;
    Ok(Json(result?))
}

async fn list_worktrees(State(state): State<AppState>) -> impl IntoResponse {
    with_worktrees(&state, |s| s.list()).await
}

async fn get_worktree(State(state): State<AppState>, Path(id): Path<String>) -> impl IntoResponse {
    with_worktrees(&state, move |s| s.get(&id)).await
}

async fn worktree_diff(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    // 원본 폴더 세션은 작업 폴더가 없으니 그 폴더에서 시작 커밋 이후 바뀐 것을 보여 준다.
    // 일을 마친 세션은 마친 순간에 저장해 둔 것을 보여 준다 (그 뒤 다른 세션·사람의 커밋이 섞이지 않게).
    if let Ok(session) = state.manager.get_session(&id)
        && session.workspace == WorkspaceKind::Original
    {
        if session.workspace_path.is_some() && session.base_commit.as_deref() == Some("") {
            return ApiError(
                StatusCode::NOT_FOUND,
                "git 저장소가 아닌 폴더라 바뀐 것을 보여 줄 수 없어요.".to_string(),
            )
            .into_response();
        }
        let (Some(path), Some(base)) = (session.workspace_path, session.base_commit) else {
            return ApiError(
                StatusCode::NOT_FOUND,
                "아직 시작하지 않은 세션이라 바뀐 것이 없습니다.".to_string(),
            )
            .into_response();
        };
        let saved = session
            .status
            .is_terminal()
            .then(|| state.diffs.clone())
            .flatten();
        let diffed = tokio::task::spawn_blocking(move || {
            if let Some(diff) = saved.and_then(|diffs| diffs.load(&id)) {
                return Ok(diff);
            }
            WorktreeService::original_diff(std::path::Path::new(&path), &base)
        })
        .await;
        return match diffed {
            Ok(Ok(diff)) => Json(diff).into_response(),
            Ok(Err(e)) => ApiError::from(e).into_response(),
            Err(e) => ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        };
    }
    with_worktrees(&state, move |s| s.diff(&id))
        .await
        .into_response()
}

async fn keep_worktree(State(state): State<AppState>, Path(id): Path<String>) -> impl IntoResponse {
    guard_flow_worktree(&state, &id)?;
    with_worktrees(&state, move |s| s.keep(&id)).await
}

async fn discard_worktree(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    guard_flow_worktree(&state, &id)?;
    with_worktrees(&state, move |s| {
        s.discard(&id).map(|()| json!({ "discarded": id }))
    })
    .await
}

/// 아직 끝나지 않은 오케스트레이션의 워크트리는 정리하지 않는다 (흐름이 거기에 작업자 결과를 합친다).
fn guard_flow_worktree(state: &AppState, id: &str) -> Result<(), ApiError> {
    let in_use = state
        .flows
        .as_ref()
        .is_some_and(|flows| flows.get(id).is_ok_and(|f| !f.stage.is_finished()));
    if in_use {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "오케스트레이션이 쓰고 있는 워크트리라 정리할 수 없어요. 흐름이 끝난 뒤 정리해 주세요."
                .to_string(),
        ));
    }
    Ok(())
}

fn reject_origin(headers: &HeaderMap) -> Option<Response> {
    let origin = headers
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or("(읽을 수 없는 Origin)"));
    (!is_allowed_origin(origin)).then(|| {
        ApiError(
            StatusCode::FORBIDDEN,
            "허용되지 않은 출처의 WebSocket 연결입니다.".to_string(),
        )
        .into_response()
    })
}

/// 출처 검사 → 터미널 찾기(없으면 404) → 업그레이드 순서로 처리한다.
async fn terminal_socket(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Some(forbidden) = reject_origin(&headers) {
        return forbidden;
    }
    let Some(terminal) = state.terminals.get(&id) else {
        // FIT를 다시 켜서 터미널은 없지만 남겨 둔 출력이 있으면, 그 마지막 화면만 보여 준다.
        let terminals = state.terminals.clone();
        let lookup = id.clone();
        let saved = tokio::task::spawn_blocking(move || terminals.recorded(&lookup))
            .await
            .ok()
            .flatten();
        return match (saved, upgrade) {
            (None, _) => ApiError(
                StatusCode::NOT_FOUND,
                format!("터미널을 찾을 수 없습니다: {id}"),
            )
            .into_response(),
            (Some(saved), Ok(upgrade)) => {
                upgrade.on_upgrade(move |socket| replay_terminal(socket, saved))
            }
            (Some(_), Err(rejection)) => rejection.into_response(),
        };
    };
    // 작업 중에 사람이 Esc를 누르면 그 턴을 멈춘 것으로 본다 (터미널 ID = 세션 ID, `HookRegistry::escape_pressed`).
    let on_escape = move || {
        if let Some(hooks) = &state.hooks {
            let status = state.manager.get_session(&id).ok().map(|s| s.status);
            hooks.escape_pressed(&id, status);
        }
    };
    match upgrade {
        Ok(upgrade) => {
            upgrade.on_upgrade(move |socket| relay_terminal(socket, terminal, on_escape))
        }
        Err(rejection) => rejection.into_response(),
    }
}

/// 남겨 둔 출력을 보내고 바로 종료를 알린다 (`saved: true`, 입력은 받지 않는다). 브라우저가 닫을 때까지 연결은 둔다.
async fn replay_terminal(mut socket: WebSocket, saved: Vec<u8>) {
    if !saved.is_empty() && socket.send(Message::Binary(saved.into())).await.is_err() {
        return;
    }
    let exit = json!({ "type": "exit", "code": null, "saved": true });
    if socket
        .send(Message::Text(exit.to_string().into()))
        .await
        .is_err()
    {
        return;
    }
    while let Some(Ok(_)) = socket.recv().await {}
}

/// 브라우저에서 오는 터미널 메시지.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum TerminalInput {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

/// 지금까지의 화면을 먼저 보내고, 이후 출력과 종료 소식을 흘려보내며, 키 입력·크기 변경을 터미널에 전달한다.
/// 키 입력이 Esc 한 번이면 `on_escape`를 부른다.
async fn relay_terminal(mut socket: WebSocket, terminal: Arc<Terminal>, on_escape: impl Fn()) {
    let subscription = terminal.subscribe();
    let mut events = subscription.events;
    if !subscription.history.is_empty()
        && socket
            .send(Message::Binary(subscription.history.into()))
            .await
            .is_err()
    {
        return;
    }
    if let Some(code) = subscription.exited {
        let _ = socket.send(exit_message(code)).await;
    }
    loop {
        tokio::select! {
            event = events.recv() => {
                let message = match event {
                    Ok(TerminalEvent::Output(bytes)) => Message::Binary(bytes.into()),
                    Ok(TerminalEvent::Exited(code)) => exit_message(code),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::debug!("느린 터미널 화면이 출력 {skipped}개를 건너뛰었습니다");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                if socket.send(message).await.is_err() {
                    break;
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if apply_terminal_input(&terminal, text.as_str()) {
                        on_escape();
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            },
        }
    }
}

/// 브라우저 메시지를 터미널에 전달한다. Esc 키 한 번을 전달했으면 true.
fn apply_terminal_input(terminal: &Terminal, text: &str) -> bool {
    let (result, escape) = match serde_json::from_str::<TerminalInput>(text) {
        Ok(TerminalInput::Input { data }) => (
            terminal.write_input(data.as_bytes()),
            super::hooks::is_escape_key(&data),
        ),
        Ok(TerminalInput::Resize { cols, rows }) => (terminal.resize(cols, rows), false),
        Err(e) => (Err(format!("터미널 메시지를 읽지 못했습니다: {e}")), false),
    };
    match result {
        Ok(()) => escape,
        Err(message) => {
            tracing::debug!("터미널 입력을 처리하지 못했습니다: {message}");
            false
        }
    }
}

fn exit_message(code: Option<u32>) -> Message {
    Message::Text(json!({ "type": "exit", "code": code }).to_string().into())
}

/// Origin 헤더가 없거나(로컬 도구) `http://localhost[:port]`·`http://127.0.0.1[:port]`일 때만 허용한다.
pub fn is_allowed_origin(origin: Option<&str>) -> bool {
    let Some(origin) = origin else {
        return true;
    };
    ["http://localhost", "http://127.0.0.1"]
        .iter()
        .any(|host| match origin.strip_prefix(host) {
            Some("") => true,
            Some(rest) => rest
                .strip_prefix(':')
                .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())),
            None => false,
        })
}
