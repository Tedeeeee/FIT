//! 관제실 웹 계층: REST API + `/ws/sessions` WebSocket + 내장 UI 페이지.
//! - UI는 이 API와 WebSocket만 통해 SessionManager와 통신한다.
//! - 잘못된 요청은 400, 없는 세션은 404로 `{"error": "..."}` 본문을 돌려준다.
//! - WebSocket은 localhost·127.0.0.1 출처(또는 Origin 없는 로컬 도구)만 받는다.

use std::sync::Arc;

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;

use super::adapter::AgentAdapter;
use super::model::{AutonomyLevel, NotificationLevel, SessionSnapshot};
use super::session_manager::{NewSession, SessionBroadcaster, SessionError, SessionManager};
use crate::harness::event::AgentEventListener;

const INDEX_HTML: &str = include_str!("../../ui/index.html");
const BROADCAST_BUFFER: usize = 256;

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<SessionManager>,
    events: broadcast::Sender<String>,
}

/// 어댑터와 이벤트 영구 기록기로 SessionManager와 WebSocket 브로드캐스트를 묶어 라우터를 만든다.
pub fn build_app(
    adapters: Vec<Arc<dyn AgentAdapter>>,
    persistence: Arc<dyn AgentEventListener>,
) -> Router {
    let (events, _) = broadcast::channel::<String>(BROADCAST_BUFFER);
    let sender = events.clone();
    let broadcaster: Arc<dyn SessionBroadcaster> = Arc::new(move |snapshot: &SessionSnapshot| {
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
    router(AppState { manager, events })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/index.html", get(index))
        .route("/api/adapters", get(list_adapters))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/{id}", get(get_session))
        .route("/api/sessions/{id}/read", post(mark_read))
        .route("/api/sessions/{id}/cancel", post(cancel_session))
        .route("/api/sessions/{id}/preferences", patch(update_preferences))
        .route("/ws/sessions", get(session_socket))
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

type ApiResult<T> = Result<Json<T>, ApiError>;

async fn index() -> Html<&'static str> {
    Html(INDEX_HTML)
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
    let Json(request) = body?;
    Ok((
        StatusCode::CREATED,
        Json(state.manager.start_session(request)?),
    ))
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePreferences {
    autonomy_level: Option<AutonomyLevel>,
    notification_level: Option<NotificationLevel>,
}

async fn update_preferences(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<UpdatePreferences>, JsonRejection>,
) -> ApiResult<SessionSnapshot> {
    let Json(request) = body?;
    Ok(Json(state.manager.update_preferences(
        &id,
        request.autonomy_level,
        request.notification_level,
    )?))
}

/// 출처 검사를 업그레이드 요청 검증보다 먼저 해서, 허용되지 않은 출처는 항상 403으로 막는다.
async fn session_socket(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let origin = headers
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or("(읽을 수 없는 Origin)"));
    if !is_allowed_origin(origin) {
        return ApiError(
            StatusCode::FORBIDDEN,
            "허용되지 않은 출처의 WebSocket 연결입니다.".to_string(),
        )
        .into_response();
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
