//! CLI hook으로 터미널 세션 상태 읽기 테스트: hook → 상태 변환, 토큰 확인, 세션 상태 흐름, HTTP 수신, `fit hook` 전송.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use fit::control::adapter::{AdapterRun, AgentAdapter};
use fit::control::hooks::{
    HookError, HookRegistry, TOKEN_HEADER, claude_hook_settings, forward_hook, last_assistant_text,
    map_hook,
};
use fit::control::model::{SessionSnapshot, SessionStatus};
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::TerminalRegistry;
use fit::control::web::build_app_full;
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, noop_listener};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(10);

fn hook(event: &str, extra: Value) -> Value {
    let mut payload =
        json!({ "hook_event_name": event, "session_id": "claude-xyz", "cwd": "C:/w" });
    if let (Some(target), Some(fields)) = (payload.as_object_mut(), extra.as_object()) {
        target.extend(fields.clone());
    }
    payload
}

fn transcript(dir: &Path, lines: &[Value]) -> String {
    let path = dir.join("transcript.jsonl");
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    fs::write(&path, text.join("\n")).unwrap();
    path.to_string_lossy().into_owned()
}

// ---- hook → 상태 이벤트 ----

#[test]
fn 프롬프트를_보내면_작업_중_이벤트가_된다() {
    let event = map_hook(
        "s1",
        &hook("UserPromptSubmit", json!({ "prompt": "안녕" })),
        2,
    );
    assert!(matches!(
        event,
        Some(AgentEvent::TurnStarted { turn_index: 2, .. })
    ));
}

#[test]
fn 선택지_질문은_확인_필요가_되고_질문_내용을_이유로_보여_준다() {
    let payload = hook(
        "PreToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": { "questions": [{ "question": "어떤 DB를 쓸까요?" }] } }),
    );
    match map_hook("s1", &payload, 1) {
        Some(AgentEvent::NeedsUserInput { reason, .. }) => {
            assert_eq!(reason, "질문: 어떤 DB를 쓸까요?")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 승인_요청과_입력_요청은_확인_필요가_된다() {
    let permission = hook(
        "PermissionRequest",
        json!({ "tool_name": "Bash", "tool_input": { "command": "npm install\n두번째 줄" } }),
    );
    match map_hook("s1", &permission, 1) {
        Some(AgentEvent::NeedsUserInput { reason, .. }) => {
            assert_eq!(reason, "승인 대기: Bash npm install")
        }
        other => panic!("{other:?}"),
    }
    for kind in [
        "permission_prompt",
        "elicitation_dialog",
        "elicitation_url_dialog",
    ] {
        let payload = hook(
            "Notification",
            json!({ "notification_type": kind, "message": "확인해 주세요" }),
        );
        assert!(
            matches!(
                map_hook("s1", &payload, 1),
                Some(AgentEvent::NeedsUserInput { .. })
            ),
            "{kind}"
        );
    }
}

#[test]
fn 도구를_쓰고_나면_다시_작업_중_이벤트가_된다() {
    let payload = hook(
        "PostToolUse",
        json!({ "tool_name": "Edit", "tool_use_id": "t1", "tool_input": { "file_path": "src/app.ts" } }),
    );
    match map_hook("s1", &payload, 1) {
        Some(AgentEvent::ToolExecuted {
            tool_name, output, ..
        }) => {
            assert_eq!(tool_name, "Edit");
            assert_eq!(output, "src/app.ts");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 응답이_끝나면_마지막_답변을_결과로_담아_안_읽음_이벤트가_된다() {
    let dir = TempDir::new().unwrap();
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "user", "message": { "role": "user", "content": "만들어 줘" } }),
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "첫 답" }] } }),
            json!({ "type": "assistant", "message": { "content": [
                { "type": "tool_use", "name": "Write" },
                { "type": "text", "text": "hello.txt를 만들었어요." }
            ] } }),
            json!({ "type": "user", "message": { "content": [{ "type": "tool_result" }] } }),
        ],
    );
    match map_hook("s1", &hook("Stop", json!({ "transcript_path": path })), 3) {
        Some(AgentEvent::TurnCompleted {
            final_message,
            turn_count,
            ..
        }) => {
            assert_eq!(final_message, "hello.txt를 만들었어요.");
            assert_eq!(turn_count, 3);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 대화_기록을_못_읽어도_응답_끝은_안내_문구로_알린다() {
    let event = map_hook(
        "s1",
        &hook("Stop", json!({ "transcript_path": "C:/없는/파일.jsonl" })),
        1,
    );
    assert!(
        matches!(event, Some(AgentEvent::TurnCompleted { final_message, .. }) if final_message.contains("터미널"))
    );
    assert_eq!(last_assistant_text(Path::new("C:/없는/파일.jsonl")), None);
}

#[test]
fn 상태와_상관없는_hook은_무시한다() {
    for payload in [
        hook("PreToolUse", json!({ "tool_name": "Bash" })),
        hook(
            "Notification",
            json!({ "notification_type": "idle_prompt" }),
        ),
        hook("SessionStart", json!({})),
        json!({ "no_event": true }),
    ] {
        assert_eq!(map_hook("s1", &payload, 1), None, "{payload}");
    }
}

#[test]
fn claude_hook_설정은_셸_없이_fit_hook을_실행하고_필요한_이벤트를_모두_담는다() {
    let settings = claude_hook_settings(
        Path::new("C:/tools/fit.exe"),
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok",
        Path::new("C:/wt/s1"),
    );
    let hooks = settings["hooks"].as_object().unwrap();
    for event in [
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "Notification",
        "Stop",
        "StopFailure",
    ] {
        let handler = &hooks[event][0]["hooks"][0];
        assert_eq!(handler["type"], "command", "{event}");
        assert_eq!(handler["command"], "C:/tools/fit.exe", "{event}");
        assert_eq!(
            handler["args"],
            json!(["hook", "http://127.0.0.1:8080/api/hooks/s1", "tok"]),
            "{event}"
        );
    }
    assert_eq!(hooks["PreToolUse"][0]["matcher"], "AskUserQuestion");
    let notification = hooks["Notification"][0]["matcher"].as_str().unwrap();
    assert!(
        notification.contains("elicitation_dialog"),
        "{notification}"
    );
    assert!(
        !notification.contains("permission_prompt"),
        "승인 대기는 PermissionRequest로만 알린다"
    );
}

// ---- 수신처: 토큰 · 등록 해제 ----

#[test]
fn 토큰이_틀리거나_없는_세션이면_거절한다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let token = registry.register("s1", noop_listener());
    let payload = hook("UserPromptSubmit", json!({}));

    assert_eq!(registry.deliver("s1", &token, &payload), Ok(()));
    assert_eq!(
        registry.deliver("s1", "틀린토큰", &payload),
        Err(HookError::Forbidden)
    );
    assert_eq!(
        registry.deliver("s2", &token, &payload),
        Err(HookError::NotFound)
    );
    let again = registry.register("s1", noop_listener());
    assert_ne!(again, token, "다시 등록하면 토큰이 바뀐다");
}

#[test]
fn 서버_주소를_알면_설정_파일을_쓰고_등록을_해제하면_지운다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().join("hooks"));
    let token = registry.register("s1", noop_listener());
    assert_eq!(
        registry
            .write_claude_settings("s1", &token, Path::new("fit.exe"), Path::new("wt"))
            .unwrap(),
        None,
        "주소를 모르면 hook 없이 실행"
    );

    registry.set_base_url("http://127.0.0.1:9999/");
    let path = registry
        .write_claude_settings("s1", &token, Path::new("fit.exe"), Path::new("wt"))
        .unwrap()
        .unwrap();
    let settings: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["args"][1],
        "http://127.0.0.1:9999/api/hooks/s1"
    );

    registry.unregister("s1");
    assert!(!path.exists());
    assert_eq!(
        registry.deliver("s1", &token, &hook("Stop", json!({}))),
        Err(HookError::NotFound)
    );
}

// ---- 세션 상태 흐름 ----

/// 터미널 대신 취소될 때까지 기다리는 가짜 어댑터. hook 수신처에 세션을 등록하고 토큰을 알려 준다.
struct WaitingAdapter {
    registry: Arc<HookRegistry>,
    token: Arc<Mutex<Option<String>>>,
}

impl AgentAdapter for WaitingAdapter {
    fn id(&self) -> &str {
        "waiting"
    }
    fn display_name(&self) -> &str {
        "대기"
    }
    fn description(&self) -> &str {
        "테스트용"
    }
    fn is_terminal(&self) -> bool {
        true
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let token = self
            .registry
            .register(&run.session_id, run.listener.clone());
        *self.token.lock().unwrap() = Some(token);
        while !run.cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        self.registry.unregister(&run.session_id);
        Ok(AgentLoopResult {
            status: LoopStatus::Cancelled,
            message: "취소".into(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

fn wait_until(
    manager: &SessionManager,
    id: &str,
    check: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.get_session(id).unwrap();
        if check(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "기다린 상태가 되지 않았다: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn hook을_따라_작업_중_확인_필요_안_읽음_완료가_차례로_바뀐다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let token = Arc::new(Mutex::new(None));
    let adapter: Arc<dyn AgentAdapter> = Arc::new(WaitingAdapter {
        registry: registry.clone(),
        token: token.clone(),
    });
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());
    let id = manager
        .start_session(NewSession {
            adapter_id: Some("waiting".into()),
            project_id: None,
            base_ref: None,
            model: None,
            title: None,
            prompt: Some("쇼핑몰 만들어 줘".into()),
            autonomy_level: None,
            notification_level: None,
            workspace: None,
            worktree: None,
            folder: None,
        })
        .unwrap()
        .id;
    let deadline = Instant::now() + WAIT;
    let token = loop {
        if let Some(t) = token.lock().unwrap().clone() {
            break t;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    };
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    send(hook(
        "PreToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": { "questions": [{ "question": "결제는 무엇으로?" }] } }),
    ));
    let asking = wait_until(&manager, &id, |s| s.status == SessionStatus::NeedsReview);
    assert_eq!(
        asking.attention_reason.as_deref(),
        Some("질문: 결제는 무엇으로?")
    );

    send(hook(
        "PostToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": {} }),
    ));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "상품 목록을 만들었어요." }] } }),
        ],
    );
    send(hook("Stop", json!({ "transcript_path": path })));
    let done = wait_until(&manager, &id, |s| s.status == SessionStatus::Unread);
    assert_eq!(
        done.final_message.as_deref(),
        Some("상품 목록을 만들었어요.")
    );

    manager.mark_read(&id).unwrap();
    wait_until(&manager, &id, |s| s.status == SessionStatus::Done);

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    manager.cancel_session(&id).unwrap();
    wait_until(&manager, &id, |s| s.status == SessionStatus::Cancelled);
    // 어댑터가 끝나면 등록이 풀려 늦게 온 hook은 받지 않는다.
    let deadline = Instant::now() + WAIT;
    while registry.deliver(&id, &token, &hook("Stop", json!({}))) != Err(HookError::NotFound) {
        assert!(Instant::now() < deadline, "끝난 세션이 hook을 계속 받는다");
        thread::sleep(Duration::from_millis(20));
    }
}

// ---- HTTP 수신 · fit hook 전송 ----

fn app_with(registry: &Arc<HookRegistry>) -> axum::Router {
    build_app_full(
        Vec::new(),
        noop_listener(),
        TerminalRegistry::new(),
        None,
        Some(registry.clone()),
        None,
    )
}

async fn post_hook(
    app: axum::Router,
    id: &str,
    token: Option<&str>,
    origin: Option<&str>,
) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/hooks/{id}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header(TOKEN_HEADER, token);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    app.oneshot(
        request
            .body(Body::from(hook("UserPromptSubmit", json!({})).to_string()))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

#[tokio::test]
async fn hook_api는_맞는_토큰만_받고_브라우저_요청은_막는다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let received = Arc::new(AtomicBool::new(false));
    let flag = received.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |_: &AgentEvent| flag.store(true, Ordering::SeqCst)),
    );

    assert_eq!(
        post_hook(app_with(&registry), "s1", None, None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_hook(app_with(&registry), "s1", Some("wrong-token"), None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_hook(app_with(&registry), "nope", Some(&token), None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_hook(
            app_with(&registry),
            "s1",
            Some(&token),
            Some("https://evil.example")
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert!(!received.load(Ordering::SeqCst));

    assert_eq!(
        post_hook(app_with(&registry), "s1", Some(&token), None).await,
        StatusCode::NO_CONTENT
    );
    assert!(received.load(Ordering::SeqCst));
}

#[tokio::test]
async fn fit_hook은_실제_서버로_hook을_보내고_서버가_없으면_조용히_실패한다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let received = Arc::new(AtomicBool::new(false));
    let flag = received.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |_: &AgentEvent| flag.store(true, Ordering::SeqCst)),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = app_with(&registry);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let url = format!("http://127.0.0.1:{port}/api/hooks/s1");
    let body = hook("UserPromptSubmit", json!({})).to_string();
    let sent = tokio::task::spawn_blocking(move || forward_hook(&url, &token, body.as_bytes()))
        .await
        .unwrap();
    assert_eq!(sent, Ok(()));
    assert!(received.load(Ordering::SeqCst));

    let closed = tokio::task::spawn_blocking(|| {
        forward_hook("http://127.0.0.1:1/api/hooks/s1", "tok", b"{}")
    })
    .await
    .unwrap();
    assert!(closed.is_err());
}

#[test]
fn 질문_도구의_승인_요청은_따로_알리지_않는다() {
    let payload = hook(
        "PermissionRequest",
        json!({ "tool_name": "AskUserQuestion", "tool_input": {} }),
    );
    assert_eq!(map_hook("s1", &payload, 1), None);
}

#[test]
fn 마지막_프롬프트_뒤에_답변이_아직_없으면_이전_답변을_가져오지_않는다() {
    let dir = TempDir::new().unwrap();
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "이전 턴 답변" }] } }),
            json!({ "type": "user", "message": { "content": "새 질문" } }),
            json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Read" }] } }),
            json!({ "type": "system" }),
        ],
    );
    assert_eq!(last_assistant_text(Path::new(&path)), None);
    assert_eq!(
        fit::control::hooks::wait_final_message(Path::new(&path), Duration::from_millis(200)),
        None
    );

    let mut text = fs::read_to_string(&path).unwrap();
    text.push('\n');
    text.push_str(&json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "새 답변" }] } }).to_string());
    fs::write(&path, text).unwrap();
    assert_eq!(
        last_assistant_text(Path::new(&path)).as_deref(),
        Some("새 답변")
    );
}
