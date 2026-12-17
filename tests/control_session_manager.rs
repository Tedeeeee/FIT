//! 관제실 세션 코어(SessionManager) 테스트: 별도 스레드 실행, 체험 하네스 통합, 취소, 오류·패닉 격리, 설정 변경, 모델 선택.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use fit::control::adapter::{AdapterRun, AgentAdapter, DemoHarnessAdapter};
use fit::control::hooks::tool_call_key;
use fit::control::model::{AutonomyLevel, NotificationLevel, SessionSnapshot, SessionStatus};
use fit::control::session_manager::{
    NewSession, SessionBroadcaster, SessionError, SessionManager, noop_broadcaster,
};
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, AgentEventListener, TestRun, ToolArgs, noop_listener};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(5);

type Executor = dyn Fn(&AdapterRun) -> Result<AgentLoopResult, String> + Send + Sync;

/// 실행 본문을 클로저로 갈아끼우는 테스트용 어댑터.
struct StubAdapter {
    id: String,
    executor: Box<Executor>,
}

impl StubAdapter {
    fn arc(
        id: &str,
        executor: impl Fn(&AdapterRun) -> Result<AgentLoopResult, String> + Send + Sync + 'static,
    ) -> Arc<dyn AgentAdapter> {
        Arc::new(Self {
            id: id.to_string(),
            executor: Box::new(executor),
        })
    }
}

impl AgentAdapter for StubAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.id
    }

    fn description(&self) -> &str {
        &self.id
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        (self.executor)(&run)
    }
}

/// 실행 시 넘겨받은 모델을 채널로 알리고 바로 정상 완료하는 테스트용 어댑터.
struct ModelAwareAdapter {
    id: String,
    models: Vec<String>,
    default_model: Option<String>,
    received: Mutex<Sender<Option<String>>>,
}

impl ModelAwareAdapter {
    fn arc(
        id: &str,
        models: &[&str],
        default_model: Option<&str>,
    ) -> (Arc<dyn AgentAdapter>, Receiver<Option<String>>) {
        let (tx, rx) = mpsc::channel();
        let adapter = Self {
            id: id.to_string(),
            models: models.iter().map(|m| m.to_string()).collect(),
            default_model: default_model.map(str::to_string),
            received: Mutex::new(tx),
        };
        (Arc::new(adapter), rx)
    }
}

impl AgentAdapter for ModelAwareAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.id
    }

    fn description(&self) -> &str {
        &self.id
    }

    fn models(&self) -> &[String] {
        &self.models
    }

    fn default_model(&self) -> Option<&str> {
        self.default_model.as_deref()
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let _ = self.received.lock().unwrap().send(run.model.clone());
        Ok(result(LoopStatus::Completed, "완료", 1))
    }
}

fn result(status: LoopStatus, message: &str, turns_used: u32) -> AgentLoopResult {
    AgentLoopResult {
        status,
        message: message.to_string(),
        transcript: Vec::new(),
        turns_used,
    }
}

fn manager(adapters: Vec<Arc<dyn AgentAdapter>>) -> SessionManager {
    SessionManager::new(adapters, noop_listener(), noop_broadcaster())
}

fn request(adapter_id: &str, model: Option<&str>, title: Option<&str>, prompt: &str) -> NewSession {
    NewSession {
        adapter_id: Some(adapter_id.to_string()),
        project_id: None,
        base_ref: None,
        model: model.map(str::to_string),
        title: title.map(str::to_string),
        prompt: Some(prompt.to_string()),
        autonomy_level: None,
        notification_level: None,
        permission_mode: None,
        workspace: None,
        worktree: None,
        folder: None,
        no_wait: false,
    }
}

fn request_with(
    adapter_id: &str,
    title: Option<&str>,
    prompt: &str,
    autonomy: AutonomyLevel,
    notification: NotificationLevel,
) -> NewSession {
    NewSession {
        autonomy_level: Some(autonomy),
        notification_level: Some(notification),
        ..request(adapter_id, None, title, prompt)
    }
}

fn completed_event(session_id: &str, message: &str) -> AgentEvent {
    AgentEvent::TurnCompleted {
        session_id: session_id.to_string(),
        final_message: message.to_string(),
        turn_count: 1,
        timestamp: Utc::now(),
    }
}

/// 세션이 조건을 만족할 때까지 짧게 폴링한다 (최대 5초).
fn await_session(
    manager: &SessionManager,
    id: &str,
    condition: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    let mut latest = manager.get_session(id).unwrap();
    while !condition(&latest) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
        latest = manager.get_session(id).unwrap();
    }
    assert!(
        condition(&latest),
        "세션 {id}가 기대 상태에 도달해야 함 (현재 상태: {:?})",
        latest.status
    );
    latest
}

fn await_cancel(cancel: &AtomicBool) {
    let deadline = Instant::now() + WAIT;
    while !cancel.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
}

fn has_log(snapshot: &SessionSnapshot, event_type: &str, is_error: bool) -> bool {
    snapshot
        .logs
        .iter()
        .any(|log| log.event_type == event_type && log.is_error == is_error)
}

#[test]
fn 여러_세션이_각자_별도_스레드에서_병렬로_실행되며_확인_필요_필터와_우선순위_정렬이_정확히_동작한다()
 {
    let (started_tx, started_rx) = mpsc::channel::<String>();
    let started_tx = Mutex::new(started_tx);
    let stub = StubAdapter::arc("stub", move |run| {
        let thread_name = thread::current().name().unwrap_or_default().to_string();
        started_tx
            .lock()
            .unwrap()
            .send(format!("{}={thread_name}", run.session_id))
            .unwrap();
        if run.prompt.contains("승인") {
            run.listener.on_event(&AgentEvent::NeedsUserInput {
                session_id: run.session_id.clone(),
                reason: "배포 승인 필요".into(),
                attempt_count: 3,
                waiting_tool: None,
                timestamp: Utc::now(),
            });
            return Ok(result(LoopStatus::NeedsUserInput, "배포 승인 필요", 3));
        }
        run.listener
            .on_event(&completed_event(&run.session_id, "정상 완료"));
        Ok(result(LoopStatus::Completed, "정상 완료", 1))
    });

    let manager = manager(vec![stub]);
    let normal = manager
        .start_session(request_with(
            "stub",
            Some("일반 작업"),
            "파일 목록 확인",
            AutonomyLevel::Auto,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();
    let needs_review = manager
        .start_session(request_with(
            "stub",
            Some("승인 대기 작업"),
            "승인 요청 테스트",
            AutonomyLevel::Assisted,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();

    // 두 세션 모두 테스트 스레드가 아닌 세션 전용 스레드(fit-<세션ID>)에서 실행된다.
    let mut started: Vec<String> = (0..2)
        .map(|_| started_rx.recv_timeout(WAIT).unwrap())
        .collect();
    started.sort();
    let mut expected = vec![
        format!("{0}=fit-{0}", normal.id),
        format!("{0}=fit-{0}", needs_review.id),
    ];
    expected.sort();
    assert_eq!(started, expected);

    await_session(&manager, &normal.id, |s| s.status == SessionStatus::Unread);
    await_session(&manager, &needs_review.id, |s| {
        s.status == SessionStatus::NeedsReview
    });

    let all: Vec<String> = manager
        .list_sessions(false)
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(all, [needs_review.id.clone(), normal.id.clone()]);

    let only_needs_review = manager.list_sessions(true);
    assert_eq!(only_needs_review.len(), 1);
    assert_eq!(only_needs_review[0].id, needs_review.id);
    assert_eq!(
        only_needs_review[0].attention_reason.as_deref(),
        Some("배포 승인 필요")
    );
    assert!(only_needs_review[0].should_notify);
}

#[test]
fn 체험_하네스_어댑터로_정상_완료_읽음_확인_필요_env_보안_차단_시나리오가_모두_동작한다() {
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("README.md"), "# demo").unwrap();
    std::fs::write(workspace.path().join(".env"), "SECRET=1234").unwrap();

    let broadcasted: Arc<Mutex<Vec<SessionSnapshot>>> = Arc::default();
    let sink = broadcasted.clone();
    let broadcaster: Arc<dyn SessionBroadcaster> =
        Arc::new(move |snapshot: &SessionSnapshot| sink.lock().unwrap().push(snapshot.clone()));
    let manager = SessionManager::new(
        vec![Arc::new(DemoHarnessAdapter::new(workspace.path()))],
        noop_listener(),
        broadcaster,
    );

    // 1. 정상 완료 -> UNREAD -> 읽음 -> DONE
    let ok = manager
        .start_session(request_with(
            "fit-demo",
            None,
            "워크스페이스 구조 확인",
            AutonomyLevel::Assisted,
            NotificationLevel::All,
        ))
        .unwrap();
    let ok_done = await_session(&manager, &ok.id, |s| s.status == SessionStatus::Unread);
    assert!(
        ok_done
            .final_message
            .as_deref()
            .unwrap()
            .contains("워크스페이스 구조 확인")
    );
    assert!(
        ok_done
            .logs
            .iter()
            .any(|log| log.event_type == "ToolExecuted")
    );
    assert!(ok_done.should_notify);

    let read = manager.mark_read(&ok.id).unwrap();
    assert_eq!(read.status, SessionStatus::Done);
    assert!(!read.should_notify);

    // 2. 승인/막힘 키워드 -> 완료 게이트 3회 차단 -> 확인 필요
    let blocked = manager
        .start_session(request_with(
            "fit-demo",
            Some("승인 필요"),
            "배포 전 승인 확인",
            AutonomyLevel::Assisted,
            NotificationLevel::NeedsReviewOnly,
        ))
        .unwrap();
    let needs = await_session(&manager, &blocked.id, |s| {
        s.status == SessionStatus::NeedsReview
    });
    assert!(
        needs
            .attention_reason
            .as_deref()
            .unwrap()
            .contains("사람 승인")
    );
    assert!(needs.should_notify);

    // 3. .env 키워드 -> 보안 훅 차단 기록
    let env_session = manager
        .start_session(request_with(
            "fit-demo",
            Some(".env 차단 확인"),
            ".env 내용 읽어줘",
            AutonomyLevel::Auto,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();
    let env_done = await_session(&manager, &env_session.id, |s| {
        s.status == SessionStatus::Unread
    });
    assert!(has_log(&env_done, "ToolBlocked", true));
    assert!(!broadcasted.lock().unwrap().is_empty());
}

#[test]
fn 실행_중인_세션을_취소하면_취소_신호가_전달되고_늦은_완료_이벤트가_와도_cancelled_상태가_유지된다()
 {
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let (observed_tx, observed_rx) = mpsc::channel::<()>();
    let (entered_tx, observed_tx) = (Mutex::new(entered_tx), Mutex::new(observed_tx));
    let blocking = StubAdapter::arc("blocking", move |run| {
        entered_tx.lock().unwrap().send(()).unwrap();
        await_cancel(&run.cancel);
        if run.cancel.load(Ordering::SeqCst) {
            observed_tx.lock().unwrap().send(()).unwrap();
        }
        // 취소 이후 늦은 완료 이벤트가 오더라도 CANCELLED가 덮어씌워지면 안 된다.
        run.listener
            .on_event(&completed_event(&run.session_id, "늦은 완료"));
        Ok(result(LoopStatus::Cancelled, "취소됨", 1))
    });

    let manager = manager(vec![blocking]);
    let started = manager
        .start_session(request_with(
            "blocking",
            Some("취소 테스트"),
            "오래 걸리는 작업",
            AutonomyLevel::Assisted,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();

    entered_rx.recv_timeout(WAIT).unwrap();
    let cancelled = manager.cancel_session(&started.id).unwrap();
    assert_eq!(cancelled.status, SessionStatus::Cancelled);
    assert_eq!(
        cancelled.attention_reason.as_deref(),
        Some("사용자가 종료했어요. 바꾼 파일은 그대로 남아요.")
    );
    assert!(has_log(&cancelled, "CancelRequested", false));
    observed_rx.recv_timeout(WAIT).unwrap();

    let after_late_event = await_session(&manager, &started.id, |s| {
        s.logs.iter().any(|log| log.event_type == "TurnCompleted")
    });
    assert_eq!(after_late_event.status, SessionStatus::Cancelled);
}

/// 세션을 시작해 취소한 뒤 어댑터가 `finish`로 끝나게 하고, 결과 반영 직후의 스냅샷을 돌려준다.
fn cancel_then_finish(
    finish: impl Fn() -> Result<AgentLoopResult, String> + Send + Sync + 'static,
) -> SessionSnapshot {
    let (entered_tx, entered_rx) = mpsc::channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let finishing = Arc::new(AtomicBool::new(false));
    let adapter_finishing = finishing.clone();
    let adapter = StubAdapter::arc("late-fail", move |run| {
        entered_tx.lock().unwrap().send(()).unwrap();
        await_cancel(&run.cancel);
        adapter_finishing.store(true, Ordering::SeqCst);
        finish()
    });

    // 어댑터가 끝난 뒤 세션 스레드에서 나가는 브로드캐스트는 결과 반영 직후의 것 하나뿐이다.
    let (final_tx, final_rx) = mpsc::channel::<()>();
    let final_tx = Mutex::new(final_tx);
    let broadcaster: Arc<dyn SessionBroadcaster> = Arc::new(move |_: &SessionSnapshot| {
        let on_session_thread = thread::current()
            .name()
            .is_some_and(|n| n.starts_with("fit-sess-"));
        if finishing.load(Ordering::SeqCst) && on_session_thread {
            let _ = final_tx.lock().unwrap().send(());
        }
    });

    let manager = SessionManager::new(vec![adapter], noop_listener(), broadcaster);
    let started = manager
        .start_session(request_with(
            "late-fail",
            Some("취소 후 실패"),
            "작업",
            AutonomyLevel::Assisted,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();

    entered_rx.recv_timeout(WAIT).unwrap();
    manager.cancel_session(&started.id).unwrap();
    final_rx.recv_timeout(WAIT).unwrap();
    manager.get_session(&started.id).unwrap()
}

#[test]
fn 취소_이후_어댑터가_failed_결과나_오류를_돌려주거나_패닉을_내도_cancelled_상태가_유지된다() {
    let after_failed_result = cancel_then_finish(|| {
        Ok(result(
            LoopStatus::Failed,
            "CLI 실행이 제한 시간을 초과했습니다.",
            1,
        ))
    });
    assert_eq!(after_failed_result.status, SessionStatus::Cancelled);
    assert_eq!(
        after_failed_result.attention_reason.as_deref(),
        Some("사용자가 종료했어요. 바꾼 파일은 그대로 남아요.")
    );

    let after_error = cancel_then_finish(|| Err("CLI 프로세스 강제 종료".to_string()));
    assert_eq!(after_error.status, SessionStatus::Cancelled);
    assert!(has_log(&after_error, "AdapterError", true));

    let after_panic = cancel_then_finish(|| panic!("CLI 프로세스 강제 종료"));
    assert_eq!(after_panic.status, SessionStatus::Cancelled);
    assert!(has_log(&after_panic, "AdapterError", true));
}

#[test]
fn 어댑터가_실행_오류를_돌려주면_세션이_안전하게_failed로_전이된다() {
    let crashing = StubAdapter::arc("crash", |_| Err("CLI 프로세스 강제 종료".to_string()));
    let manager = manager(vec![crashing]);
    let started = manager
        .start_session(request_with(
            "crash",
            Some("예외 테스트"),
            "테스트",
            AutonomyLevel::Auto,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();

    let failed = await_session(&manager, &started.id, |s| s.status == SessionStatus::Failed);
    assert_eq!(
        failed.attention_reason.as_deref(),
        Some("CLI 프로세스 강제 종료")
    );
    assert!(failed.should_notify);
    assert!(has_log(&failed, "AdapterError", true));
}

#[test]
fn 어댑터가_패닉을_내도_세션_스레드가_죽지_않고_failed로_전이되며_패닉_사유가_남는다() {
    let panicking = StubAdapter::arc("panic", |_| panic!("CLI 프로세스 강제 종료"));
    let manager = manager(vec![panicking]);
    let started = manager
        .start_session(request("panic", None, None, "테스트"))
        .unwrap();

    let failed = await_session(&manager, &started.id, |s| s.status == SessionStatus::Failed);
    assert_eq!(
        failed.attention_reason.as_deref(),
        Some("패닉: CLI 프로세스 강제 종료")
    );
    assert!(has_log(&failed, "AdapterError", true));
}

#[test]
fn 영구_로거와_브로드캐스터에서_패닉이_나도_세션_실행은_중단되지_않고_정상_완료된다() {
    let ok = StubAdapter::arc("ok", |run| {
        run.listener.on_event(&AgentEvent::TurnStarted {
            session_id: run.session_id.clone(),
            turn_index: 1,
            timestamp: Utc::now(),
        });
        run.listener
            .on_event(&completed_event(&run.session_id, "무사 완료"));
        Ok(result(LoopStatus::Completed, "무사 완료", 1))
    });
    let failing_logger: Arc<dyn AgentEventListener> =
        Arc::new(|_: &AgentEvent| panic!("디스크 쓰기 실패"));
    let failing_broadcaster: Arc<dyn SessionBroadcaster> =
        Arc::new(|_: &SessionSnapshot| panic!("WebSocket 브로드캐스트 실패"));

    let manager = SessionManager::new(vec![ok], failing_logger, failing_broadcaster);
    let started = manager
        .start_session(request_with(
            "ok",
            Some("격리 테스트"),
            "테스트",
            AutonomyLevel::Auto,
            NotificationLevel::All,
        ))
        .unwrap();

    let done = await_session(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    assert_eq!(done.final_message.as_deref(), Some("무사 완료"));
    assert_eq!(
        done.logs.len(),
        2,
        "기록이 실패해도 타임라인 이벤트는 모두 반영된다"
    );
}

#[test]
fn 자율성_알림_수준을_바꾸면_설정이_즉시_반영되고_알림_여부가_재계산된다() {
    let ok = StubAdapter::arc("ok", |run| {
        run.listener
            .on_event(&completed_event(&run.session_id, "완료"));
        Ok(result(LoopStatus::Completed, "완료", 1))
    });
    let manager = manager(vec![ok]);
    let started = manager
        .start_session(request_with(
            "ok",
            Some("알림 설정"),
            "테스트",
            AutonomyLevel::Assisted,
            NotificationLevel::ErrorsAndApprovals,
        ))
        .unwrap();
    let unread = await_session(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    assert!(!unread.should_notify);

    let updated = manager
        .update_preferences(
            &unread.id,
            Some(AutonomyLevel::Auto),
            Some(NotificationLevel::All),
            None,
        )
        .unwrap();
    assert_eq!(updated.autonomy_level, AutonomyLevel::Auto);
    assert_eq!(updated.notification_level, NotificationLevel::All);
    assert!(updated.should_notify);

    // 값을 비워 보내면 기존 설정을 그대로 둔다.
    let unchanged = manager
        .update_preferences(&unread.id, None, None, None)
        .unwrap();
    assert_eq!(unchanged.autonomy_level, AutonomyLevel::Auto);
    assert_eq!(unchanged.notification_level, NotificationLevel::All);
}

#[test]
fn 빈_프롬프트_미등록_어댑터_존재하지_않는_세션은_명확한_오류로_거절한다() {
    let manager = manager(Vec::new());

    let blank = manager
        .start_session(request("fit-demo", None, None, "   "))
        .unwrap_err();
    assert!(
        matches!(&blank, SessionError::BadRequest(m) if m.contains("프롬프트")),
        "{blank:?}"
    );

    let unknown = manager
        .start_session(request("unknown-adapter", None, None, "안녕"))
        .unwrap_err();
    assert!(
        matches!(&unknown, SessionError::BadRequest(m) if m.contains("알 수 없는 어댑터")),
        "{unknown:?}"
    );

    let missing = manager.get_session("sess-missing").unwrap_err();
    assert!(
        matches!(&missing, SessionError::NotFound(m) if m.contains("세션을 찾을 수 없습니다")),
        "{missing:?}"
    );
    assert!(matches!(
        manager.mark_read("sess-missing"),
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        manager.cancel_session("sess-missing"),
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        manager.update_preferences("sess-missing", None, None, None),
        Err(SessionError::NotFound(_))
    ));
}

#[test]
fn 모델을_비워_두면_어댑터_기본_모델로_실행하고_기본_모델이_없으면_cli_기본값으로_넘긴다() {
    let (with_default, with_default_rx) =
        ModelAwareAdapter::arc("agy", &["low", "high"], Some("low"));
    let (cli_default, cli_default_rx) = ModelAwareAdapter::arc("claude", &["sonnet"], None);
    let manager = manager(vec![with_default, cli_default]);

    let first = manager
        .start_session(request("agy", Some("  "), None, "작업"))
        .unwrap();
    let second = manager
        .start_session(request("claude", None, None, "작업"))
        .unwrap();

    assert_eq!(first.model.as_deref(), Some("low"));
    assert_eq!(
        with_default_rx.recv_timeout(WAIT).unwrap().as_deref(),
        Some("low")
    );
    assert_eq!(second.model, None);
    assert_eq!(cli_default_rx.recv_timeout(WAIT).unwrap(), None);
}

#[test]
fn 목록_안의_모델을_고르면_앞뒤_공백을_정리해_어댑터에_그대로_넘기고_스냅샷에_남긴다() {
    let (adapter, received) = ModelAwareAdapter::arc("codex", &["luna", "terra"], None);
    let manager = manager(vec![adapter]);

    let started = manager
        .start_session(request("codex", Some(" terra "), None, "작업"))
        .unwrap();

    assert_eq!(started.model.as_deref(), Some("terra"));
    assert_eq!(
        received.recv_timeout(WAIT).unwrap().as_deref(),
        Some("terra")
    );
    assert_eq!(manager.list_adapters()[0].models, ["luna", "terra"]);
}

#[test]
fn 목록에_없는_모델이나_모델_선택을_지원하지_않는_어댑터에_모델을_지정하면_세션을_만들지_않고_거절한다()
 {
    let workspace = tempfile::tempdir().unwrap();
    let (adapter, received) = ModelAwareAdapter::arc("codex", &["luna"], None);
    let manager = manager(vec![
        adapter,
        Arc::new(DemoHarnessAdapter::new(workspace.path())),
    ]);

    let unknown_model = manager
        .start_session(request("codex", Some("gpt-unknown"), None, "작업"))
        .unwrap_err();
    assert_eq!(
        unknown_model,
        SessionError::BadRequest("codex에서 지원하지 않는 모델입니다: gpt-unknown".into())
    );
    let demo_model = manager
        .start_session(request("fit-demo", Some("sonnet"), None, "작업"))
        .unwrap_err();
    assert!(
        matches!(&demo_model, SessionError::BadRequest(m) if m.contains("지원하지 않는 모델")),
        "{demo_model:?}"
    );

    assert!(manager.list_sessions(false).is_empty());
    assert!(
        received.try_recv().is_err(),
        "거절된 세션의 어댑터는 실행되지 않아야 한다"
    );
}

#[test]
fn 제목을_비우면_프롬프트를_한_줄로_접어_36자까지_쓰고_타임라인_요약은_사건_이름을_되풀이하지_않는다()
 {
    let ok = StubAdapter::arc("ok", |run| {
        let mut args = ToolArgs::new();
        args.insert("path".into(), json!("a.txt"));
        args.insert("maxChars".into(), json!(10));
        let id = run.session_id.clone();
        let now = Utc::now();
        let long_output = "가".repeat(150);
        let events = [
            AgentEvent::TurnStarted {
                session_id: id.clone(),
                turn_index: 1,
                timestamp: now,
            },
            AgentEvent::TurnRetried {
                session_id: id.clone(),
                turn_index: 1,
                next_max_tokens: 8192,
                reason: "max_tokens".into(),
                timestamp: now,
            },
            AgentEvent::ToolRequested {
                session_id: id.clone(),
                tool_call_id: "tc1".into(),
                tool_name: "read_file".into(),
                arguments: args,
                timestamp: now,
            },
            AgentEvent::ToolBlocked {
                session_id: id.clone(),
                tool_call_id: "tc1".into(),
                tool_name: "read_file".into(),
                reason: "민감 파일".into(),
                timestamp: now,
            },
            AgentEvent::ToolExecuted {
                session_id: id.clone(),
                tool_call_id: "tc2".into(),
                tool_name: "list_files".into(),
                output: long_output,
                is_error: false,
                duration_ms: 7,
                call_key: None,
                test: None,
                timestamp: now,
            },
            // CLI hook에서 온 실패: 시간을 몰라 0ms, 실패 사유가 앞에 온다.
            AgentEvent::ToolExecuted {
                session_id: id.clone(),
                tool_call_id: "tc3".into(),
                tool_name: "Bash".into(),
                output: "실패 · Exit code 1 · for f in a b; do cat \"$f\"; done".into(),
                is_error: true,
                duration_ms: 0,
                call_key: None,
                test: None,
                timestamp: now,
            },
            AgentEvent::ToolExecuted {
                session_id: id.clone(),
                tool_call_id: "tc4".into(),
                tool_name: "WebSearch".into(),
                output: String::new(),
                is_error: false,
                duration_ms: 0,
                call_key: None,
                test: None,
                timestamp: now,
            },
            AgentEvent::NeedsUserInput {
                session_id: id.clone(),
                reason: "승인 필요".into(),
                attempt_count: 3,
                waiting_tool: None,
                timestamp: now,
            },
            AgentEvent::TurnFailed {
                session_id: id.clone(),
                reason: "오류".into(),
                timestamp: now,
            },
            AgentEvent::TurnCompleted {
                session_id: id,
                final_message: "끝\n  났음".into(),
                turn_count: 2,
                timestamp: now,
            },
        ];
        for event in &events {
            run.listener.on_event(event);
        }
        Ok(result(LoopStatus::Completed, "끝 났음", 2))
    });
    let manager = manager(vec![ok]);
    let prompt = "첫 줄\n\n   둘째 줄   그리고 아주 길게 이어지는 프롬프트 내용이 계속됩니다 끝";
    let started = manager
        .start_session(request("ok", None, Some("   "), prompt))
        .unwrap();
    assert_eq!(
        started.title,
        "첫 줄 둘째 줄 그리고 아주 길게 이어지는 프롬프트 내용이 계속됩..."
    );
    assert_eq!(started.title.chars().count(), 36 + 3);
    let titled = manager
        .start_session(request("ok", None, Some("  짧은 제목 "), prompt))
        .unwrap();
    assert_eq!(titled.title, "짧은 제목");

    let done = await_session(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    let summaries: Vec<(&str, &str, bool)> = done
        .logs
        .iter()
        .map(|l| (l.event_type.as_str(), l.summary.as_str(), l.is_error))
        .collect();
    let abbreviated = format!("list_files · {}... · 7ms", "가".repeat(140));
    assert_eq!(
        summaries,
        [
            ("TurnStarted", "턴 #1 시작", false),
            (
                "TurnRetried",
                "토큰 한도 상향 재시도 (maxTokens=8192): max_tokens",
                false
            ),
            (
                "ToolRequested",
                "read_file · {path=a.txt, maxChars=10}",
                false
            ),
            ("ToolBlocked", "read_file 막힘 · 민감 파일", true),
            ("ToolExecuted", abbreviated.as_str(), false),
            (
                "ToolExecuted",
                "Bash 실패 · Exit code 1 · for f in a b; do cat \"$f\"; done",
                true
            ),
            ("ToolExecuted", "WebSearch", false),
            ("NeedsUserInput", "승인 필요 (3번째)", true),
            ("TurnFailed", "오류", true),
            ("TurnCompleted", "2턴 · 끝 났음", false),
        ]
    );
    assert_eq!(done.final_message.as_deref(), Some("끝 났음"));
}

#[test]
fn 허락을_기다리는_동안_같이_돌던_다른_호출이_끝나도_확인_필요가_유지되고_그_호출이_끝나면_작업_중이_된다()
 {
    let (step_tx, step_rx) = mpsc::channel::<AgentEvent>();
    let step_rx = Mutex::new(step_rx);
    let stub = StubAdapter::arc("stub", move |run| {
        // 테스트가 보낸 이벤트를 차례로 세션에 흘린다. TurnCompleted가 오면 끝.
        loop {
            let mut event = step_rx.lock().unwrap().recv_timeout(WAIT).unwrap();
            set_session(&mut event, &run.session_id);
            run.listener.on_event(&event);
            if matches!(event, AgentEvent::TurnCompleted { .. }) {
                return Ok(result(LoopStatus::Completed, "끝", 1));
            }
        }
    });
    let manager = manager(vec![stub]);
    let session = manager
        .start_session(request("stub", None, None, "허락 대기 테스트"))
        .unwrap();
    let key = |name: &str, command: &str| tool_call_key(name, &json!({ "command": command }));
    let tool_done = |name: &str, command: &str, is_error: bool| AgentEvent::ToolExecuted {
        session_id: String::new(),
        tool_call_id: format!("call-{name}"),
        tool_name: name.into(),
        output: String::new(),
        is_error,
        duration_ms: 0,
        call_key: Some(key(name, command)),
        test: None,
        timestamp: Utc::now(),
    };
    let needs = |waiting: Option<String>, reason: &str| AgentEvent::NeedsUserInput {
        session_id: String::new(),
        reason: reason.into(),
        attempt_count: 1,
        waiting_tool: waiting,
        timestamp: Utc::now(),
    };
    let send_and_wait = |event: AgentEvent, logs: usize| {
        step_tx.send(event).unwrap();
        await_session(&manager, &session.id, |s| s.logs.len() >= logs)
    };
    let base = manager.get_session(&session.id).unwrap().logs.len();

    let waiting = send_and_wait(
        needs(
            Some(key("Bash", "npm install")),
            "승인 대기: Bash npm install",
        ),
        base + 1,
    );
    assert_eq!(waiting.status, SessionStatus::NeedsReview);

    // 같은 순간 같이 돌던 Glob이 끝났다 → 확인 필요 그대로, 이유도 그대로
    let after_glob = send_and_wait(tool_done("Glob", "*.rs", false), base + 2);
    assert_eq!(after_glob.status, SessionStatus::NeedsReview);
    assert_eq!(
        after_glob.attention_reason.as_deref(),
        Some("승인 대기: Bash npm install")
    );

    // 뒤따라 오는 "승인 창이 떴다" 알림(호출 모름)은 기다리는 호출을 지우지 않는다
    send_and_wait(needs(None, "승인 대기: 권한 요청"), base + 3);
    let after_read = send_and_wait(tool_done("Read", "a.txt", false), base + 4);
    assert_eq!(after_read.status, SessionStatus::NeedsReview);

    // 이름만 같은 다른 Bash 명령이 끝났다 → 아직 허락 전이라 확인 필요 그대로
    let other_bash = send_and_wait(tool_done("Bash", "ls", false), base + 5);
    assert_eq!(other_bash.status, SessionStatus::NeedsReview);

    // 사람이 허락했는데 그 명령이 실패했다(PostToolUseFailure) → 그래도 기다림은 끝났으니 작업 중
    let approved = send_and_wait(tool_done("Bash", "npm install", true), base + 6);
    assert_eq!(approved.status, SessionStatus::Working);

    // 호출을 모르는 확인 요청은 예전처럼 다음 도구 소식에 작업 중으로 돌아간다
    send_and_wait(needs(None, "응답 중 오류"), base + 7);
    let unknown = send_and_wait(tool_done("Glob", "*.rs", false), base + 8);
    assert_eq!(unknown.status, SessionStatus::Working);

    step_tx.send(completed_event("", "끝")).unwrap();
    await_session(&manager, &session.id, |s| s.status == SessionStatus::Unread);
}

#[test]
fn 에이전트가_돌린_테스트와_그_뒤에_또_고쳤는지가_세션에_남는다() {
    let (step_tx, step_rx) = mpsc::channel::<AgentEvent>();
    let step_rx = Mutex::new(step_rx);
    let stub = StubAdapter::arc("stub", move |run| {
        loop {
            let mut event = step_rx.lock().unwrap().recv_timeout(WAIT).unwrap();
            set_session(&mut event, &run.session_id);
            run.listener.on_event(&event);
            if matches!(event, AgentEvent::TurnCompleted { .. }) {
                return Ok(result(LoopStatus::Completed, "끝", 1));
            }
        }
    });
    let manager = manager(vec![stub]);
    let session = manager
        .start_session(request("stub", None, None, "테스트 기록"))
        .unwrap();
    assert_eq!(session.tests.last, None, "처음에는 테스트를 안 돌렸다");
    let tool = |name: &str, test: Option<(&str, bool)>| AgentEvent::ToolExecuted {
        session_id: String::new(),
        tool_call_id: String::new(),
        tool_name: name.into(),
        output: String::new(),
        is_error: test.is_some_and(|(_, passed)| !passed),
        duration_ms: 0,
        call_key: None,
        test: test.map(|(command, passed)| TestRun {
            command: command.into(),
            passed: Some(passed),
        }),
        timestamp: Utc::now(),
    };
    let mut logs = manager.get_session(&session.id).unwrap().logs.len();
    let mut send = |event: AgentEvent| {
        logs += 1;
        step_tx.send(event).unwrap();
        await_session(&manager, &session.id, |s| s.logs.len() >= logs).tests
    };

    let edited = send(tool("Edit", None));
    assert_eq!(edited.last, None);
    assert!(edited.edited_after, "테스트 없이 고쳤다");

    let passed = send(tool("Bash", Some(("cargo test", true))));
    let last = passed.last.clone().unwrap();
    assert_eq!(
        (last.command.as_str(), last.passed),
        ("cargo test", Some(true))
    );
    assert_eq!(passed.runs, 1);
    assert!(!passed.edited_after, "테스트가 고친 것을 확인했다");

    assert!(
        !send(tool("Read", None)).edited_after,
        "읽기는 고친 게 아니다"
    );
    assert!(
        send(tool("Write", None)).edited_after,
        "테스트 뒤에 또 고침"
    );

    let failed = send(tool("Bash", Some(("npm test", false))));
    assert_eq!(failed.last.unwrap().passed, Some(false));
    assert_eq!(failed.runs, 2);
    assert!(!failed.edited_after);

    step_tx.send(completed_event("", "끝")).unwrap();
    await_session(&manager, &session.id, |s| s.status == SessionStatus::Unread);
}

fn set_session(event: &mut AgentEvent, id: &str) {
    match event {
        AgentEvent::ToolExecuted { session_id, .. }
        | AgentEvent::NeedsUserInput { session_id, .. }
        | AgentEvent::TurnCompleted { session_id, .. } => *session_id = id.to_string(),
        _ => {}
    }
}
