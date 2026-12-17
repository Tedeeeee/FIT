//! 세션 기록 저장·이어 가기 테스트: FIT를 껐다 켜도 FIT에서 띄운 세션이 목록에 남는지,
//! 일하던 세션은 다시 켜면 취소로 바뀌는지, 끝난 터미널 세션을 같은 작업 폴더에서 이어 가는지, 목록에서 빼는지.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::Utc;
use fit::control::adapter::{
    AdapterRun, AgentAdapter, TerminalAgentAdapter, claude_resume_args, codex_resume_args,
};
use fit::control::guard::PermissionMode;
use fit::control::model::{
    AutonomyLevel, NotificationLevel, SessionLogEntry, SessionSnapshot, SessionStatus,
    TranscriptUsage,
};
use fit::control::projects::ProjectRegistry;
use fit::control::session_manager::{
    NewSession, SessionBroadcaster, SessionError, SessionManager, noop_broadcaster,
};
use fit::control::session_store::{SessionStore, saved_permission_mode};
use fit::control::terminal::{TerminalRegistry, TerminalSpec};
use fit::control::web::build_app_full;
use fit::control::worktree::WorktreeManager;
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, TokenUsage, noop_listener};
use tempfile::TempDir;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(20);

/// 실행할 때마다 이어 가기였는지 적어 두고, 턴을 시작한 뒤 `hold`가 풀릴 때까지 기다렸다가 턴을 끝내는 어댑터.
struct RecordingAdapter {
    resumable: bool,
    runs: Mutex<Vec<bool>>,
    hold: Arc<AtomicBool>,
    /// 실행이 실패로 끝난다 (CLI가 비정상으로 꺼진 것처럼).
    fails: bool,
}

impl RecordingAdapter {
    fn new(resumable: bool) -> Arc<Self> {
        Arc::new(Self {
            resumable,
            runs: Mutex::new(Vec::new()),
            hold: Arc::new(AtomicBool::new(false)),
            fails: false,
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Self {
            resumable: true,
            runs: Mutex::new(Vec::new()),
            hold: Arc::new(AtomicBool::new(false)),
            fails: true,
        })
    }

    fn runs(&self) -> Vec<bool> {
        self.runs.lock().unwrap().clone()
    }
}

impl AgentAdapter for RecordingAdapter {
    fn id(&self) -> &str {
        "rec"
    }

    fn display_name(&self) -> &str {
        "기록 어댑터"
    }

    fn description(&self) -> &str {
        "테스트용"
    }

    fn prepare_resume(
        &self,
        _session_id: &str,
        _project_id: Option<&str>,
        _workspace: fit::control::model::WorkspaceKind,
    ) -> Result<(), String> {
        if self.resumable {
            Ok(())
        } else {
            Err("이 어댑터는 이어 갈 수 없어요".to_string())
        }
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        self.runs.lock().unwrap().push(run.resume);
        run.listener.on_event(&AgentEvent::TurnStarted {
            session_id: run.session_id.clone(),
            turn_index: 1,
            timestamp: Utc::now(),
        });
        while self.hold.load(Ordering::SeqCst) && !run.cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        run.listener.on_event(&AgentEvent::TurnCompleted {
            session_id: run.session_id.clone(),
            final_message: format!("답변 (이어 가기: {})", run.resume),
            turn_count: 1,
            timestamp: Utc::now(),
        });
        if self.fails {
            return Ok(AgentLoopResult {
                status: LoopStatus::Failed,
                message: "터미널이 코드 1로 끝났어요".to_string(),
                transcript: Vec::new(),
                turns_used: 1,
            });
        }
        Ok(AgentLoopResult {
            status: LoopStatus::Completed,
            message: "끝".to_string(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

/// FIT 서버와 같은 연결: 상태가 바뀔 때마다 저장소에 표시하고, 쓰는 스레드가 관리자에게 최신 상태를 묻는다.
fn manager_with_store(
    adapter: Arc<dyn AgentAdapter>,
    store: &Arc<SessionStore>,
) -> Arc<SessionManager> {
    let dirty = store.clone();
    let broadcaster: Arc<dyn SessionBroadcaster> =
        Arc::new(move |snapshot: &SessionSnapshot| dirty.mark_dirty(&snapshot.id));
    let manager = Arc::new(SessionManager::new(
        vec![adapter],
        noop_listener(),
        broadcaster,
    ));
    manager.restore(store.load());
    store.start(Arc::downgrade(&manager));
    manager
}

fn start(manager: &SessionManager, adapter_id: &str) -> SessionSnapshot {
    manager
        .start_session(NewSession {
            adapter_id: Some(adapter_id.to_string()),
            prompt: Some("세션 저장 테스트".to_string()),
            workspace: Some(fit::control::model::WorkspaceKind::Worktree),
            ..NewSession::default()
        })
        .unwrap()
}

fn wait_until(
    manager: &SessionManager,
    id: &str,
    done: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.get_session(id).unwrap();
        if done(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "기다린 상태가 되지 않았다: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// 어댑터가 끝나 결과("끝")까지 반영된 상태.
fn wait_finished(manager: &SessionManager, id: &str) -> SessionSnapshot {
    wait_until(manager, id, |s| {
        s.status == SessionStatus::Unread && s.final_message.as_deref() == Some("끝")
    })
}

/// 저장 파일이 조건을 만족할 때까지 기다린다 (쓰는 스레드가 따로 돌기 때문).
fn wait_saved(dir: &Path, id: &str, done: impl Fn(&SessionSnapshot) -> bool) -> SessionSnapshot {
    let file = dir.join(format!("{id}.json"));
    let deadline = Instant::now() + WAIT;
    loop {
        let saved = fs::read_to_string(&file)
            .ok()
            .and_then(|text| serde_json::from_str::<SessionSnapshot>(&text).ok());
        if let Some(saved) = saved.filter(|s| done(s)) {
            return saved;
        }
        assert!(
            Instant::now() < deadline,
            "저장 파일이 기다린 상태가 되지 않았다: {}",
            file.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn turn_started(snapshot: &SessionSnapshot) -> bool {
    snapshot.logs.iter().any(|l| l.event_type == "TurnStarted")
}

fn turns_completed(snapshot: &SessionSnapshot) -> usize {
    snapshot
        .logs
        .iter()
        .filter(|l| l.event_type == "TurnCompleted")
        .count()
}

/// 실행 스레드가 `running`을 끌 때까지 이어 가기를 다시 시도한다.
fn resume_when_idle(manager: &SessionManager, id: &str) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        match manager.resume_session(id) {
            Ok(snapshot) => return snapshot,
            Err(SessionError::BadRequest(message)) if message.contains("돌고 있습니다") => {
                assert!(Instant::now() < deadline, "실행이 끝나지 않았다");
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("이어 가기 실패: {e}"),
        }
    }
}

#[test]
fn 세션을_저장하고_다시_켜면_같은_세션이_기록과_함께_목록에_돌아온다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let adapter = RecordingAdapter::new(false);
    let manager = manager_with_store(adapter, &store);
    let started = start(&manager, "rec");
    let finished = wait_finished(&manager, &started.id);
    let saved = wait_saved(&dir.path().join("sessions"), &started.id, |s| {
        s.final_message.as_deref() == Some("끝")
    });
    assert_eq!(saved.logs, finished.logs);

    // FIT를 다시 켠 것처럼 새 관리자가 같은 폴더에서 불러온다.
    let again = SessionStore::new(dir.path().join("sessions"));
    let manager2 = manager_with_store(RecordingAdapter::new(false), &again);
    let restored = manager2.get_session(&started.id).unwrap();
    assert_eq!(restored.title, finished.title);
    assert_eq!(restored.status, SessionStatus::Unread);
    assert_eq!(restored.final_message, finished.final_message);
    assert_eq!(restored.created_at, finished.created_at);
    assert_eq!(restored.logs, finished.logs);
    assert_eq!(manager2.list_sessions(false).len(), 1);
}

#[test]
fn 일하던_세션은_다시_켜면_취소로_바뀌고_이유가_남으며_지난_기록은_그대로다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let adapter = RecordingAdapter::new(false);
    adapter.hold.store(true, Ordering::SeqCst);
    let manager = manager_with_store(adapter.clone(), &store);
    let started = start(&manager, "rec");
    let working = wait_saved(&dir.path().join("sessions"), &started.id, turn_started);
    assert_eq!(working.status, SessionStatus::Working);

    let manager2 = manager_with_store(
        RecordingAdapter::new(false),
        &SessionStore::new(dir.path().join("sessions")),
    );
    let restored = manager2.get_session(&started.id).unwrap();
    assert_eq!(restored.status, SessionStatus::Cancelled);
    assert!(
        restored
            .attention_reason
            .as_deref()
            .unwrap()
            .contains("FIT가 꺼지면서"),
        "{restored:?}"
    );
    assert_eq!(restored.logs[..working.logs.len()], working.logs[..]);
    assert_eq!(
        restored.logs.last().unwrap().event_type,
        "TerminalClosedWithFit"
    );
    adapter.hold.store(false, Ordering::SeqCst);
}

#[test]
fn 목록에서_빼면_저장_파일도_지워지고_다시_켜도_안_보인다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let manager = manager_with_store(RecordingAdapter::new(false), &store);
    let started = start(&manager, "rec");
    wait_finished(&manager, &started.id);
    wait_saved(&dir.path().join("sessions"), &started.id, |_| true);
    let file = dir
        .path()
        .join("sessions")
        .join(format!("{}.json", started.id));

    let deadline = Instant::now() + WAIT;
    while let Err(e) = manager.remove_session(&started.id) {
        assert!(Instant::now() < deadline, "빼지 못했다: {e}");
        thread::sleep(Duration::from_millis(20));
    }
    store.mark_dirty(&started.id);
    assert!(store.flush(WAIT));
    assert!(!file.exists());
    assert!(matches!(
        manager.get_session(&started.id),
        Err(SessionError::NotFound(_))
    ));
    let manager2 = manager_with_store(
        RecordingAdapter::new(false),
        &SessionStore::new(dir.path().join("sessions")),
    );
    assert!(manager2.list_sessions(false).is_empty());
}

#[test]
fn 실행이_돌고_있으면_목록에서_빼기와_이어_가기를_거절한다() {
    let adapter = RecordingAdapter::new(true);
    adapter.hold.store(true, Ordering::SeqCst);
    let manager = SessionManager::new(vec![adapter.clone()], noop_listener(), noop_broadcaster());
    let started = start(&manager, "rec");
    wait_until(&manager, &started.id, turn_started);

    let removed = manager.remove_session(&started.id).unwrap_err();
    assert!(
        matches!(removed, SessionError::BadRequest(_)),
        "{removed:?}"
    );
    let resumed = manager.resume_session(&started.id).unwrap_err();
    assert!(
        matches!(resumed, SessionError::BadRequest(_)),
        "{resumed:?}"
    );
    assert_eq!(adapter.runs(), [false]);
    adapter.hold.store(false, Ordering::SeqCst);
}

#[test]
fn 끝난_세션을_이어_가면_이어_가기로_다시_실행되고_완료_기록이_이어서_늘어난다() {
    let adapter = RecordingAdapter::new(true);
    let manager = SessionManager::new(vec![adapter.clone()], noop_listener(), noop_broadcaster());
    let started = start(&manager, "rec");
    let first = wait_finished(&manager, &started.id);
    assert_eq!(turns_completed(&first), 1);

    let resumed = resume_when_idle(&manager, &started.id);
    assert_eq!(resumed.status, SessionStatus::Working);
    assert_eq!(resumed.final_message, None);
    assert_eq!(resumed.logs.last().unwrap().event_type, "Resumed");

    let second = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Unread
            && turns_completed(s) == 2
            && s.final_message.as_deref() == Some("끝")
    });
    assert_eq!(adapter.runs(), [false, true]);
    assert_eq!(second.final_message.as_deref(), Some("끝"));
    assert!(second.logs.len() > first.logs.len());
}

#[test]
fn 이어_가기를_못_하는_어댑터면_거절하고_상태를_바꾸지_않는다() {
    let adapter = RecordingAdapter::new(false);
    let manager = SessionManager::new(vec![adapter.clone()], noop_listener(), noop_broadcaster());
    let started = start(&manager, "rec");
    let before = wait_finished(&manager, &started.id);
    thread::sleep(Duration::from_millis(50));

    let error = manager.resume_session(&started.id).unwrap_err();
    assert_eq!(
        error,
        SessionError::BadRequest("이 어댑터는 이어 갈 수 없어요".to_string())
    );
    assert_eq!(manager.get_session(&started.id).unwrap(), before);
    assert_eq!(adapter.runs(), [false]);
}

#[test]
fn 다시_켜도_세션이_쓴_토큰과_마지막_활동이_남는다() {
    let dir = TempDir::new().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let usage = TokenUsage {
        input: 4,
        output: 17,
        cache_read: 210,
        cache_creation: 20,
    };
    let mut saved = saved_snapshot("sess-paid", SessionStatus::Done);
    saved.last_activity_at = Some(saved.created_at);
    // 합계는 저장된 값이 아니라 파일마다 센 것에서 다시 낸다.
    saved.usage_parts = vec![TranscriptUsage {
        transcript: "C:/claude/conversation.jsonl".into(),
        usage,
    }];
    fs::write(
        sessions.join("sess-paid.json"),
        serde_json::to_string(&saved).unwrap(),
    )
    .unwrap();

    let manager = manager_with_store(RecordingAdapter::new(false), &SessionStore::new(&sessions));
    let restored = manager.get_session("sess-paid").unwrap();
    assert_eq!(restored.usage, Some(usage));
    assert_eq!(restored.last_activity_at, Some(saved.created_at));
    let json = serde_json::to_value(&restored).unwrap();
    assert_eq!(
        json["usage"],
        serde_json::json!({ "input": 4, "output": 17, "cacheRead": 210, "cacheCreation": 20 })
    );
    assert!(json["lastActivityAt"].is_string(), "{json}");
    assert_eq!(json["usageParts"].as_array().unwrap().len(), 1);
}

#[test]
fn 저장_폴더의_깨진_파일과_이름이_다른_파일은_건너뛴다() {
    let dir = TempDir::new().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let good = saved_snapshot("sess-good", SessionStatus::Done);
    fs::write(
        sessions.join("sess-good.json"),
        serde_json::to_string(&good).unwrap(),
    )
    .unwrap();
    fs::write(sessions.join("sess-broken.json"), "{ 깨진").unwrap();
    fs::write(
        sessions.join("sess-other.json"),
        serde_json::to_string(&saved_snapshot("sess-else", SessionStatus::Done)).unwrap(),
    )
    .unwrap();
    fs::write(sessions.join("메모.txt"), "세션 아님").unwrap();

    let loaded = SessionStore::new(&sessions).load();
    assert_eq!(loaded, vec![good]);
    assert!(
        SessionStore::new(dir.path().join("없는 폴더"))
            .load()
            .is_empty()
    );
}

#[test]
fn 이어_가기_명령은_대화_id가_있으면_그_대화를_없으면_지금_폴더의_최근_대화를_고른다() {
    assert_eq!(claude_resume_args(None, None), ["--continue"]);
    assert_eq!(
        claude_resume_args(Some("opus"), None),
        ["--continue", "--model", "opus"]
    );
    assert_eq!(
        claude_resume_args(Some("opus"), Some("c-1")),
        ["--resume", "c-1", "--model", "opus"]
    );
    assert_eq!(codex_resume_args(Some(" "), None), ["resume", "--last"]);
    assert_eq!(
        codex_resume_args(Some("gpt-5.5"), None),
        ["resume", "--last", "-m", "gpt-5.5"]
    );
    assert_eq!(codex_resume_args(None, Some("c-2")), ["resume", "c-2"]);
}

// ---- 터미널 어댑터: 같은 작업 폴더에서 이어 가기 ----

fn shell(command: &str, cwd: &Path) -> TerminalSpec {
    let (program, args) = if cfg!(windows) {
        ("cmd", vec!["/c".to_string(), command.to_string()])
    } else {
        ("sh", vec!["-c".to_string(), command.to_string()])
    };
    TerminalSpec::new(program, args, cwd.to_path_buf())
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} 실패");
}

/// 커밋 1개짜리 저장소와 그 worktree 관리자.
fn repo(dir: &TempDir) -> (PathBuf, Arc<WorktreeManager>) {
    let root = dunce::canonicalize(dir.path()).unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "FIT 테스트"]);
    git(&repo, &["config", "user.email", "fit-test@localhost"]);
    fs::write(repo.join("README.md"), "원본\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "초기 커밋"]);
    let manager = Arc::new(WorktreeManager::new(&repo, &root.join("worktrees")).unwrap());
    (root, manager)
}

fn resumable_terminal(worktrees: Arc<WorktreeManager>) -> Arc<dyn AgentAdapter> {
    Arc::new(
        TerminalAgentAdapter::new(
            "test-terminal",
            "테스트 터미널",
            "테스트용",
            worktrees,
            TerminalRegistry::new(),
            |_run, worktree| shell("echo first", &worktree.path),
        )
        .with_resume(|_run, worktree| shell("echo resumed> resumed.txt", &worktree.path)),
    )
}

#[test]
fn 터미널_세션을_이어_가면_새_폴더를_만들지_않고_같은_작업_폴더에서_이어_가기_명령을_띄운다() {
    let dir = TempDir::new().unwrap();
    let (root, worktrees) = repo(&dir);
    let manager = SessionManager::new(
        vec![resumable_terminal(worktrees)],
        noop_listener(),
        noop_broadcaster(),
    );
    let started = start(&manager, "test-terminal");
    wait_until(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    let folder = root.join("worktrees").join(&started.id);
    assert!(folder.is_dir());
    assert!(!folder.join("resumed.txt").exists());

    resume_when_idle(&manager, &started.id);
    wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Unread && s.logs.iter().any(|l| l.event_type == "Resumed")
    });
    assert!(folder.join("resumed.txt").is_file());
    let folders = fs::read_dir(root.join("worktrees")).unwrap().count();
    assert_eq!(folders, 1, "이어 가기는 새 작업 폴더를 만들지 않는다");
}

#[test]
fn 작업_폴더가_정리된_터미널_세션은_이어_갈_수_없다고_알린다() {
    let dir = TempDir::new().unwrap();
    let (_root, worktrees) = repo(&dir);
    let manager = SessionManager::new(
        vec![resumable_terminal(worktrees.clone())],
        noop_listener(),
        noop_broadcaster(),
    );
    let started = start(&manager, "test-terminal");
    wait_until(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    let worktree = worktrees.open(&started.id).unwrap();
    worktrees.retire(&worktree).unwrap();

    let error = manager.resume_session(&started.id).unwrap_err();
    match error {
        SessionError::BadRequest(message) => {
            assert!(message.contains("워크트리가 정리돼서"), "{message}");
            assert!(message.contains(&worktree.branch), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

// ---- 웹: 다시 켤 때 불러오기 · 이어 가기 · 목록에서 빼기 ----

fn saved_snapshot(id: &str, status: SessionStatus) -> SessionSnapshot {
    let at = Utc::now();
    SessionSnapshot {
        id: id.to_string(),
        title: "지난 세션".to_string(),
        adapter_id: "rec".to_string(),
        project_id: None,
        model: None,
        prompt: "예전에 맡긴 일".to_string(),
        status,
        autonomy_level: AutonomyLevel::Assisted,
        notification_level: NotificationLevel::ErrorsAndApprovals,
        permission_mode: Default::default(),
        attention_reason: None,
        final_message: None,
        should_notify: false,
        created_at: at,
        updated_at: at,
        logs: vec![SessionLogEntry {
            event_type: "TurnStarted".to_string(),
            summary: "턴 #1 시작".to_string(),
            is_error: false,
            timestamp: at,
        }],
        workspace: Default::default(),
        workspace_path: None,
        branch: None,
        base_commit: None,
        conversation_id: None,
        running: false,
        tests: Default::default(),
        deferred: Vec::new(),
        last_activity_at: None,
        usage: None,
        usage_parts: Vec::new(),
        open: false,
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    origin: Option<&str>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn 서버는_켤_때_저장된_세션을_불러오고_이어_가기와_목록에서_빼기를_제공한다() {
    let dir = TempDir::new().unwrap();
    let (root, worktrees) = repo(&dir);
    let data = root.join("fit-data");
    let sessions_dir = data.join("sessions");
    fs::create_dir_all(&sessions_dir).unwrap();
    let saved = saved_snapshot("sess-old", SessionStatus::Working);
    fs::write(
        sessions_dir.join("sess-old.json"),
        serde_json::to_string(&saved).unwrap(),
    )
    .unwrap();
    let projects = ProjectRegistry::new(
        worktrees,
        root.join("worktrees"),
        Some(data.join("projects.json")),
    );
    let adapter: Arc<dyn AgentAdapter> = RecordingAdapter::new(false);
    let app = build_app_full(
        vec![adapter],
        noop_listener(),
        TerminalRegistry::new(),
        None,
        None,
        Some(projects),
    );

    let (status, body) = call(&app, "GET", "/api/sessions/sess-old", None).await;
    assert_eq!(status, StatusCode::OK);
    let restored: SessionSnapshot = serde_json::from_str(&body).unwrap();
    assert_eq!(restored.status, SessionStatus::Cancelled);
    assert_eq!(restored.prompt, "예전에 맡긴 일");

    let (status, body) = call(&app, "POST", "/api/sessions/sess-old/resume", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("이어 갈 수 없어요"), "{body}");

    let (status, _) = call(
        &app,
        "DELETE",
        "/api/sessions/sess-old",
        Some("https://evil.example"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &app,
        "DELETE",
        "/api/sessions/sess-old",
        Some("http://127.0.0.1:8080"),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&app, "GET", "/api/sessions/sess-old", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, "DELETE", "/api/sessions/sess-old", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let file = sessions_dir.join("sess-old.json");
    let deadline = Instant::now() + WAIT;
    while file.exists() {
        assert!(
            Instant::now() < deadline,
            "목록에서 뺀 세션의 저장 파일이 지워지지 않았다"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
fn 바꾼_세션_이름은_저장되어_다시_켜도_남는다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let manager = manager_with_store(RecordingAdapter::new(false), &store);
    let started = start(&manager, "rec");
    wait_finished(&manager, &started.id);
    let renamed = manager.rename_session(&started.id, "곱하기 작업").unwrap();
    assert_eq!(renamed.title, "곱하기 작업");
    wait_saved(&dir.path().join("sessions"), &started.id, |s| {
        s.title == "곱하기 작업"
    });

    let again = SessionStore::new(dir.path().join("sessions"));
    let manager2 = manager_with_store(RecordingAdapter::new(false), &again);
    assert_eq!(
        manager2.get_session(&started.id).unwrap().title,
        "곱하기 작업"
    );
}

#[test]
fn 바꾼_세션_권한_모드는_저장되어_hook이_세션_파일에서_읽고_다시_켜도_남는다() {
    let dir = TempDir::new().unwrap();
    let sessions = dir.path().join("sessions");
    let store = SessionStore::new(sessions.clone());
    let manager = manager_with_store(RecordingAdapter::new(false), &store);
    let started = start(&manager, "rec");
    wait_finished(&manager, &started.id);
    assert_eq!(
        saved_permission_mode(&sessions, &started.id),
        PermissionMode::AcceptEdits
    );
    manager
        .update_preferences(&started.id, None, None, Some(PermissionMode::Ask))
        .unwrap();
    wait_saved(&sessions, &started.id, |s| {
        s.permission_mode == PermissionMode::Ask
    });
    assert_eq!(
        saved_permission_mode(&sessions, &started.id),
        PermissionMode::Ask
    );
    assert_eq!(
        saved_permission_mode(&sessions, "../sessions/x"),
        PermissionMode::AcceptEdits,
        "이상한 세션 ID는 기본 모드"
    );
    assert_eq!(
        saved_permission_mode(&sessions, "sess-none"),
        PermissionMode::AcceptEdits
    );

    let again = SessionStore::new(sessions.clone());
    let manager2 = manager_with_store(RecordingAdapter::new(false), &again);
    assert_eq!(
        manager2.get_session(&started.id).unwrap().permission_mode,
        PermissionMode::Ask
    );
}

// ---- 닫기 전까지 남는 세션 (ADR-0013) ----

#[test]
fn 새_세션은_열려_있고_스스로_정상_종료하면_닫히고_실패로_끝나면_열린_채_남는다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let adapter = RecordingAdapter::new(false);
    adapter.hold.store(true, Ordering::SeqCst);
    let manager = manager_with_store(adapter.clone(), &store);
    let started = start(&manager, "rec");
    assert!(started.open, "만들면 열린 세션");
    let working = wait_until(&manager, &started.id, turn_started);
    assert!(working.open && working.running);
    adapter.hold.store(false, Ordering::SeqCst);
    let finished = wait_until(&manager, &started.id, |s| {
        s.final_message.as_deref() == Some("끝") && !s.running
    });
    assert!(
        !finished.open,
        "CLI가 스스로 정상 종료하면 닫힌다 (지난 세션으로)"
    );
    assert!(!manager.is_open(&started.id));

    // 다른 FIT 데이터 폴더 (한 저장소에 관리자 둘을 붙이면 쓰는 스레드가 엇갈린다)
    let other = TempDir::new().unwrap();
    let store = SessionStore::new(other.path().join("sessions"));
    let manager = manager_with_store(RecordingAdapter::failing(), &store);
    let started = start(&manager, "rec");
    let failed = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Failed && !s.running
    });
    assert!(failed.open, "비정상으로 꺼지면 열린 채 (이어 갈 수 있게)");
    assert!(manager.is_open(&started.id));
}

#[test]
fn 사람이_종료하면_닫히고_터미널이_꺼진_열린_세션은_상태와_이유를_그대로_두고_닫기만_한다() {
    let dir = TempDir::new().unwrap();
    let store = SessionStore::new(dir.path().join("sessions"));
    let adapter = RecordingAdapter::new(false);
    adapter.hold.store(true, Ordering::SeqCst);
    let manager = manager_with_store(adapter.clone(), &store);
    let started = start(&manager, "rec");
    wait_until(&manager, &started.id, turn_started);
    let cancelled = manager.cancel_session(&started.id).unwrap();
    assert!(!cancelled.open);
    assert_eq!(cancelled.status, SessionStatus::Cancelled);
    assert_eq!(cancelled.logs.last().unwrap().event_type, "CancelRequested");
    adapter.hold.store(false, Ordering::SeqCst);

    let other = TempDir::new().unwrap();
    let store = SessionStore::new(other.path().join("sessions"));
    let manager = manager_with_store(RecordingAdapter::failing(), &store);
    let started = start(&manager, "rec");
    let failed = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Failed && !s.running
    });
    let closed = manager.cancel_session(&started.id).unwrap();
    assert!(!closed.open);
    assert_eq!(closed.status, SessionStatus::Failed, "상태는 그대로");
    assert_eq!(
        closed.attention_reason, failed.attention_reason,
        "실패 이유도 그대로"
    );
    let last = closed.logs.last().unwrap();
    assert_eq!(last.event_type, "Closed");
    assert!(last.summary.contains("닫았어요"), "{}", last.summary);
    wait_saved(&other.path().join("sessions"), &started.id, |s| !s.open);
}

#[test]
fn 닫지_않은_세션은_fit을_다시_켜도_열린_채_돌아오고_닫은_세션도_이어_가면_다시_열린다() {
    let dir = TempDir::new().unwrap();
    let sessions = dir.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    // 답을 끝내고 다음 지시를 기다리던 터미널이 FIT와 함께 꺼진 세션
    let mut waiting = saved_snapshot("sess-open01", SessionStatus::Unread);
    waiting.open = true;
    waiting.running = true;
    fs::write(
        sessions.join("sess-open01.json"),
        serde_json::to_string(&waiting).unwrap(),
    )
    .unwrap();
    // 이 기능 전에 저장된 세션 (open 값 없음)
    let mut old =
        serde_json::to_value(saved_snapshot("sess-old001", SessionStatus::Cancelled)).unwrap();
    old.as_object_mut().unwrap().remove("open");
    fs::write(sessions.join("sess-old001.json"), old.to_string()).unwrap();

    let store = SessionStore::new(sessions.clone());
    let manager = manager_with_store(RecordingAdapter::new(true), &store);
    let restored = manager.get_session("sess-open01").unwrap();
    assert!(restored.open, "다시 켜도 사이드바에 남는다");
    assert!(!restored.running, "터미널은 FIT와 함께 꺼졌다");
    assert_eq!(restored.status, SessionStatus::Unread, "상태는 그대로");
    assert_eq!(
        restored.logs.last().unwrap().event_type,
        "TerminalClosedWithFit"
    );
    let old = manager.get_session("sess-old001").unwrap();
    assert!(!old.open, "옛 기록은 지난 세션 그대로");

    // 닫은 세션도 이어 가면 다시 열린다
    manager.cancel_session("sess-open01").unwrap();
    assert!(!manager.is_open("sess-open01"));
    let resumed = resume_when_idle(&manager, "sess-open01");
    assert!(resumed.open);
}
