//! 관제실 웹 계층 통합 테스트: 내장 UI 페이지, REST API 전체 흐름, 400/404 오류 응답, WebSocket 출처 검사.
//! 실제 포트를 열지 않고 라우터에 요청을 직접 넣어(oneshot) 검증한다.

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use fit::control::config::FitConfig;
use fit::control::web::{build_app, is_allowed_origin};
use fit::harness::event::noop_listener;
use fit::harness::log::JsonlEventLogger;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

fn app() -> Router {
    build_app(FitConfig::embedded().build_adapters(), noop_listener())
}

struct Reply {
    status: StatusCode,
    content_type: String,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text)
            .unwrap_or_else(|e| panic!("JSON 응답이어야 함 ({e}): {}", self.text))
    }
}

async fn send(app: &Router, request: Request<Body>) -> Reply {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        content_type,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> Reply {
    let builder = Request::builder().method(method).uri(uri);
    let request = match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    };
    send(app, request.unwrap()).await
}

async fn poll_until_status(app: &Router, id: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let reply = call(app, Method::GET, &format!("/api/sessions/{id}"), None).await;
        assert_eq!(reply.status, StatusCode::OK);
        let snapshot = reply.json();
        if snapshot["status"] == expected || Instant::now() >= deadline {
            assert_eq!(
                snapshot["status"], expected,
                "세션 {id}가 {expected} 상태에 도달해야 함"
            );
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn ids(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect()
}

fn adapter<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id)
        .unwrap_or_else(|| panic!("어댑터 {id}가 있어야 함"))
}

#[tokio::test]
async fn 내장_기본_설정과_jsonl_로거로_관제실_앱을_조립하면_바로_요청을_받는다() {
    let logs = tempfile::tempdir().unwrap();
    let config = FitConfig::embedded();
    let app = build_app(
        config.build_adapters(),
        Arc::new(JsonlEventLogger::new(logs.path())),
    );

    let reply = call(&app, Method::GET, "/", None).await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn 루트_경로와_index_html은_로컬_웹_관제실_html_페이지를_반환한다() {
    let app = app();
    for uri in ["/", "/index.html"] {
        let reply = call(&app, Method::GET, uri, None).await;
        assert_eq!(reply.status, StatusCode::OK, "{uri}");
        assert!(
            reply.content_type.starts_with("text/html"),
            "{uri}: {}",
            reply.content_type
        );
        assert!(reply.text.contains("FIT Control Room"), "{uri}");
    }
}

#[tokio::test]
async fn 화면_글꼴_pretendard를_내장해_woff2로_제공하고_화면이_그_글꼴을_쓴다() {
    let app = app();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/vendor/pretendard-variable.woff2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert!(bytes.starts_with(b"wOF2"), "woff2 파일 머리말이어야 함");
    assert!(bytes.len() > 1_000_000, "가변 글꼴 전체가 들어 있어야 함");

    let page = call(&app, Method::GET, "/", None).await;
    assert!(page.text.contains("/vendor/pretendard-variable.woff2"));
}

#[tokio::test]
async fn 등록된_어댑터_목록은_체험_하네스와_claude_agy_codex_구독_cli_어댑터를_등록_순서대로_돌려준다()
 {
    let reply = call(&app(), Method::GET, "/api/adapters", None).await;
    assert_eq!(reply.status, StatusCode::OK);
    let list = reply.json();
    assert_eq!(
        ids(&list),
        ["fit-demo", "claude-cli", "agy-cli", "codex-cli"]
    );
    assert_eq!(
        adapter(&list, "claude-cli")["displayName"],
        "Claude Code (구독 CLI)"
    );
    assert_eq!(
        adapter(&list, "codex-cli")["description"],
        "로컬에 로그인된 codex CLI로 실행 (추가 API 과금 없음)"
    );
}

#[tokio::test]
async fn 어댑터_목록은_cli별_모델_목록과_기본_모델을_함께_내려주고_체험_하네스는_모델_선택이_없다()
{
    let list = call(&app(), Method::GET, "/api/adapters", None)
        .await
        .json();

    assert_eq!(
        adapter(&list, "claude-cli")["models"],
        json!([
            "claude-opus-5-5",
            "claude-fable-5-2",
            "claude-sonnet-5-5",
            "claude-haiku-5-5"
        ])
    );
    assert_eq!(
        adapter(&list, "claude-cli")["defaultModel"],
        "claude-opus-5-5"
    );
    let agy_models = adapter(&list, "agy-cli")["models"].as_array().unwrap();
    assert!(agy_models.contains(&json!("gemini-4-hydrogen-low")));
    assert!(agy_models.contains(&json!("claude-opus-5-5-high")));
    assert_eq!(
        adapter(&list, "agy-cli")["defaultModel"],
        "gemini-4-hydrogen-low"
    );
    assert_eq!(
        adapter(&list, "codex-cli")["models"],
        json!(["gpt-5.6-luna", "gpt-5.6-terra"])
    );
    assert_eq!(adapter(&list, "codex-cli")["defaultModel"], Value::Null);
    assert_eq!(adapter(&list, "fit-demo")["models"], json!([]));
    assert_eq!(adapter(&list, "fit-demo")["defaultModel"], Value::Null);
}

#[tokio::test]
async fn 세션_생성_후_확인_필요_필터_조회_읽음_처리_설정_변경_취소_흐름이_rest_api로_동작한다() {
    let app = app();

    // 1. 확인 필요 세션 생성
    let created = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({
            "adapterId": "fit-demo",
            "title": "승인 게이트 검증",
            "prompt": "운영 반영 전 승인 요청",
            "autonomyLevel": "ASSISTED",
            "notificationLevel": "ERRORS_AND_APPROVALS"
        })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let created = created.json();
    assert_eq!(created["adapterId"], "fit-demo");
    assert_eq!(created["status"], "WORKING");
    let needs_id = created["id"].as_str().unwrap().to_string();
    assert!(
        needs_id.starts_with("sess-") && needs_id.len() == "sess-".len() + 8,
        "{needs_id}"
    );

    let needs_snapshot = poll_until_status(&app, &needs_id, "NEEDS_REVIEW").await;
    assert_eq!(needs_snapshot["shouldNotify"], true);

    // needsReviewOnly=true 필터에 해당 세션이 포함되는지 확인
    let filtered = call(
        &app,
        Method::GET,
        "/api/sessions?needsReviewOnly=true",
        None,
    )
    .await;
    assert_eq!(filtered.status, StatusCode::OK);
    let filtered = filtered.json();
    assert!(ids(&filtered).contains(&needs_id.as_str()));
    assert!(
        filtered
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["status"] == "NEEDS_REVIEW")
    );

    // 2. 취소 API로 확인 필요 세션 취소
    let cancelled = call(
        &app,
        Method::POST,
        &format!("/api/sessions/{needs_id}/cancel"),
        None,
    )
    .await;
    assert_eq!(cancelled.status, StatusCode::OK);
    assert_eq!(cancelled.json()["status"], "CANCELLED");

    // 3. 정상 완료 세션 생성 -> UNREAD -> 설정 변경 -> 읽음(DONE)
    let normal = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({
            "adapterId": "fit-demo",
            "title": "정상 조회",
            "prompt": "프로젝트 구조 조회",
            "autonomyLevel": "ASSISTED",
            "notificationLevel": "ERRORS_AND_APPROVALS"
        })),
    )
    .await;
    assert_eq!(normal.status, StatusCode::CREATED);
    let normal_id = normal.json()["id"].as_str().unwrap().to_string();
    poll_until_status(&app, &normal_id, "UNREAD").await;

    let updated = call(
        &app,
        Method::PATCH,
        &format!("/api/sessions/{normal_id}/preferences"),
        Some(json!({ "autonomyLevel": "AUTO", "notificationLevel": "ALL" })),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK);
    let updated = updated.json();
    assert_eq!(updated["autonomyLevel"], "AUTO");
    assert_eq!(updated["notificationLevel"], "ALL");
    assert_eq!(updated["shouldNotify"], true);

    let read = call(
        &app,
        Method::POST,
        &format!("/api/sessions/{normal_id}/read"),
        None,
    )
    .await;
    assert_eq!(read.status, StatusCode::OK);
    assert_eq!(read.json()["status"], "DONE");

    // 전체 목록은 사이드바 순서(진행 상태 우선순위)로 내려온다: DONE이 CANCELLED보다 위
    let all = call(&app, Method::GET, "/api/sessions", None).await.json();
    assert_eq!(ids(&all), [normal_id.as_str(), needs_id.as_str()]);
}

#[tokio::test]
async fn 잘못된_요청은_400_존재하지_않는_세션_id는_404를_error_본문과_함께_반환한다() {
    let app = app();

    let unknown_adapter = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({ "adapterId": "unknown-agent", "prompt": "테스트" })),
    )
    .await;
    assert_eq!(unknown_adapter.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown_adapter.json()["error"],
        "알 수 없는 어댑터입니다: unknown-agent"
    );

    let unsupported_model = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({ "adapterId": "fit-demo", "model": "sonnet", "prompt": "테스트" })),
    )
    .await;
    assert_eq!(unsupported_model.status, StatusCode::BAD_REQUEST);
    assert!(
        unsupported_model.json()["error"]
            .as_str()
            .unwrap()
            .contains("지원하지 않는 모델")
    );

    let not_found = call(&app, Method::GET, "/api/sessions/sess-nonexistent", None).await;
    assert_eq!(not_found.status, StatusCode::NOT_FOUND);
    assert_eq!(
        not_found.json()["error"],
        "세션을 찾을 수 없습니다: sess-nonexistent"
    );
    for (method, uri) in [
        (Method::POST, "/api/sessions/sess-nonexistent/read"),
        (Method::POST, "/api/sessions/sess-nonexistent/cancel"),
    ] {
        let reply = call(&app, method, uri, None).await;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let missing_preferences = call(
        &app,
        Method::PATCH,
        "/api/sessions/sess-nonexistent/preferences",
        Some(json!({})),
    )
    .await;
    assert_eq!(missing_preferences.status, StatusCode::NOT_FOUND);

    // 본문·쿼리 형식 오류도 400 + error 본문으로 통일한다.
    let broken_json = send(
        &app,
        Request::post("/api/sessions")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{"))
            .unwrap(),
    )
    .await;
    let bad_enum = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({ "adapterId": "fit-demo", "prompt": "테스트", "autonomyLevel": "YOLO" })),
    )
    .await;
    let bad_query = call(
        &app,
        Method::GET,
        "/api/sessions?needsReviewOnly=maybe",
        None,
    )
    .await;
    for reply in [broken_json, bad_enum, bad_query] {
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text);
        assert!(!reply.json()["error"].as_str().unwrap().is_empty());
    }
}

#[tokio::test]
async fn 웹소켓은_허용되지_않은_출처를_업그레이드_검증보다_먼저_403으로_막는다() {
    let app = app();
    let request = |origin: &str| {
        Request::get("/ws/sessions")
            .header(header::ORIGIN, origin)
            .header(header::CONNECTION, "upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, "dGhlIHNhbXBsZSBub25jZQ==")
            .body(Body::empty())
            .unwrap()
    };

    let evil = send(&app, request("http://evil.example")).await;
    assert_eq!(evil.status, StatusCode::FORBIDDEN);
    assert!(
        evil.json()["error"]
            .as_str()
            .unwrap()
            .contains("허용되지 않은 출처")
    );

    // 허용된 출처는 출처 검사를 통과한다 (oneshot에는 실제 연결 업그레이드가 없어 그 다음 단계에서 거절될 뿐이다).
    let local = send(&app, request("http://localhost:8080")).await;
    assert_ne!(local.status, StatusCode::FORBIDDEN);
}

#[test]
fn 웹소켓_출처는_origin이_없거나_localhost_127_0_0_1의_http_출처만_허용한다() {
    for allowed in [
        None,
        Some("http://localhost:8080"),
        Some("http://127.0.0.1:18080"),
        Some("http://localhost"),
        Some("http://127.0.0.1"),
    ] {
        assert!(is_allowed_origin(allowed), "{allowed:?}는 허용되어야 함");
    }
    for rejected in [
        "http://evil.example",
        "http://localhost.evil.example",
        "http://localhost.evil.example:8080",
        "http://127.0.0.1.evil.example",
        "https://localhost:8080",
        "http://localhost:",
        "http://localhost:80abc",
        "http://localhost:8080/",
        "http://localhost:@evil.example",
        "null",
        "",
    ] {
        assert!(
            !is_allowed_origin(Some(rejected)),
            "{rejected}는 거절되어야 함"
        );
    }
}

#[tokio::test]
async fn 세션_이름을_바꾸면_목록에도_새_이름이_보이고_빈_이름과_너무_긴_이름은_거절한다() {
    let app = app();
    let created = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({ "adapterId": "fit-demo", "title": "처음 이름", "prompt": "프로젝트 구조 조회" })),
    )
    .await;
    let id = created.json()["id"].as_str().unwrap().to_string();
    poll_until_status(&app, &id, "UNREAD").await;
    let uri = format!("/api/sessions/{id}");

    let renamed = call(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "title": "  계산기\n곱하기 작업  " })),
    )
    .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.text);
    assert_eq!(
        renamed.json()["title"],
        "계산기 곱하기 작업",
        "앞뒤 공백을 떼고 한 줄로"
    );
    let listed = call(&app, Method::GET, "/api/sessions", None).await.json();
    let mine = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id.as_str())
        .unwrap();
    assert_eq!(mine["title"], "계산기 곱하기 작업");

    for title in ["   ", &"가".repeat(37)] {
        let rejected = call(&app, Method::PATCH, &uri, Some(json!({ "title": title }))).await;
        assert_eq!(rejected.status, StatusCode::BAD_REQUEST, "{title}");
        assert!(rejected.json()["error"].is_string(), "{}", rejected.text);
    }
    let fits = call(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "title": "가".repeat(36) })),
    )
    .await;
    assert_eq!(fits.status, StatusCode::OK, "36자까지는 된다");

    let missing = call(
        &app,
        Method::PATCH,
        "/api/sessions/sess-nonexistent",
        Some(json!({ "title": "아무개" })),
    )
    .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let foreign = Request::builder()
        .method(Method::PATCH)
        .uri(&uri)
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "title": "몰래" }).to_string()))
        .unwrap();
    assert_eq!(send(&app, foreign).await.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn 세션_권한_모드는_만들_때_고르고_나중에_바꾸면_기록에_남고_다른_출처는_막는다() {
    let app = app();
    let created = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({
            "adapterId": "fit-demo",
            "title": "권한 모드",
            "prompt": "프로젝트 구조 조회",
            "permissionMode": "AUTO"
        })),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text);
    assert_eq!(created.json()["permissionMode"], "AUTO");
    let id = created.json()["id"].as_str().unwrap().to_string();
    poll_until_status(&app, &id, "UNREAD").await;
    let uri = format!("/api/sessions/{id}/preferences");

    let changed = call(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "permissionMode": "FULL" })),
    )
    .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.text);
    let changed = changed.json();
    assert_eq!(changed["permissionMode"], "FULL");
    let last = changed["logs"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["eventType"], "PermissionModeChanged");
    assert_eq!(last["summary"], "대신 승인 → 전체 액세스");

    let same = call(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "permissionMode": "FULL" })),
    )
    .await
    .json();
    assert_eq!(
        same["logs"].as_array().unwrap().len(),
        changed["logs"].as_array().unwrap().len(),
        "같은 모드로 바꾸면 기록하지 않는다"
    );

    let bad = call(
        &app,
        Method::PATCH,
        &uri,
        Some(json!({ "permissionMode": "YOLO" })),
    )
    .await;
    assert!(bad.status.is_client_error(), "{}", bad.status);

    let other = call(
        &app,
        Method::POST,
        "/api/sessions",
        Some(json!({ "adapterId": "fit-demo", "prompt": "프로젝트 구조 조회" })),
    )
    .await;
    assert_eq!(
        other.json()["permissionMode"],
        "ACCEPT_EDITS",
        "고르지 않으면 편집 허용"
    );

    let foreign = Request::builder()
        .method(Method::PATCH)
        .uri(&uri)
        .header(header::ORIGIN, "https://evil.example")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({ "permissionMode": "FULL" }).to_string()))
        .unwrap();
    assert_eq!(send(&app, foreign).await.status, StatusCode::FORBIDDEN);
}
