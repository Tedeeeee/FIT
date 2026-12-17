//! 터미널 세션(M3) 테스트: 진짜 PTY로 프로그램을 띄워 출력·입력·종료 코드·취소를 확인하고,
//! 터미널 어댑터가 세션마다 worktree를 만들어 그 안에서 실행하는지, 세션 상태가 맞게 바뀌는지, 웹소켓 접근 제어를 확인한다.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use fit::control::adapter::{AgentAdapter, HookStyle, TerminalAgentAdapter, claude_args};
use fit::control::config::FitConfig;
use fit::control::model::{SessionSnapshot, SessionStatus, WorkspaceKind};
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::{
    Terminal, TerminalOutcome, TerminalRegistry, TerminalSpec, is_blocked_inherited_env,
};
use fit::control::web::build_app_with_terminals;
use fit::control::worktree::WorktreeManager;
use fit::harness::event::noop_listener;
use tempfile::TempDir;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(20);

/// 운영체제별 셸 명령 (Windows는 cmd, 그 밖에는 sh).
fn shell(command: &str) -> (String, Vec<String>) {
    if cfg!(windows) {
        ("cmd".into(), vec!["/c".into(), command.into()])
    } else {
        ("sh".into(), vec!["-c".into(), command.into()])
    }
}

fn spec(command: &str, cwd: &Path) -> TerminalSpec {
    let (program, args) = shell(command);
    TerminalSpec::new(&program, args, cwd.to_path_buf())
}

/// 다른 스레드에서 끝날 때까지 기다린다. 제한 시간을 넘기면 테스트 실패.
fn wait_with_timeout(terminal: &Arc<Terminal>, cancel: Arc<AtomicBool>) -> TerminalOutcome {
    let (tx, rx) = mpsc::channel();
    let terminal = terminal.clone();
    thread::spawn(move || {
        let _ = tx.send(terminal.wait(&cancel));
    });
    rx.recv_timeout(WAIT)
        .expect("터미널이 제한 시간 안에 끝나지 않았다")
}

fn wait_for_text(terminal: &Terminal, needle: &str) {
    let deadline = Instant::now() + WAIT;
    while !terminal.history_text().contains(needle) {
        assert!(
            Instant::now() < deadline,
            "터미널 출력에 {needle:?}가 나오지 않았다: {:?}",
            terminal.history_text()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn 터미널은_프로그램_출력을_기록하고_정상_종료_코드를_알린다() {
    let dir = TempDir::new().unwrap();
    let terminal = Terminal::spawn(&spec("echo hello-fit", dir.path())).unwrap();
    let subscription = terminal.subscribe();

    let outcome = wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    assert_eq!(outcome, TerminalOutcome::Exited(Some(0)));
    assert!(terminal.history_text().contains("hello-fit"));
    assert_eq!(terminal.exit_code(), Some(Some(0)));
    assert!(
        !terminal.history_text().contains("\x1b[6n"),
        "ConPTY의 첫 커서 위치 질문은 FIT가 답하고 기록에서 뺀다"
    );
    assert_eq!(subscription.exited, None);
}

#[test]
fn 종료_코드가_0이_아니면_그_코드를_알린다() {
    let dir = TempDir::new().unwrap();
    let terminal = Terminal::spawn(&spec("exit 3", dir.path())).unwrap();

    let outcome = wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    assert_eq!(outcome, TerminalOutcome::Exited(Some(3)));
}

#[test]
fn 색_끄기와_부모_에이전트의_세션_표시는_물려받지_않는다() {
    for key in [
        "NO_COLOR",
        "FORCE_COLOR",
        "AI_AGENT",
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CODEX_SANDBOX",
        "ORCA_AGENT_SESSION_ID",
        "FIT_HOOK_URL",
        "FIT_PROJECT",
        "no_color",
    ] {
        assert!(is_blocked_inherited_env(key), "{key}는 넘기지 않아야 한다");
    }
    for key in [
        "PATH",
        "USERPROFILE",
        "TERM",
        "COLORTERM",
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_GIT_BASH_PATH",
        "CODEX_HOME",
        "ORCAS",
    ] {
        assert!(!is_blocked_inherited_env(key), "{key}는 그대로 넘겨야 한다");
    }
}

#[test]
fn 터미널_프로그램은_막은_환경_변수를_물려받지_않고_직접_넣은_값은_받는다() {
    // SAFETY: 이 두 변수는 이 테스트만 쓴다. std의 환경 변수 함수는 내부 잠금으로 서로 막는다.
    unsafe {
        std::env::set_var("CLAUDE_CODE_MESSAGING_SOCKET", "parent-socket");
        std::env::set_var("FIT_TEST_KEEP_ENV", "kept");
    }
    let dir = TempDir::new().unwrap();
    let (command, expected) = if cfg!(windows) {
        (
            "echo [%CLAUDE_CODE_MESSAGING_SOCKET%][%FIT_TEST_KEEP_ENV%][%FIT_HOOK_URL%]",
            "[%CLAUDE_CODE_MESSAGING_SOCKET%][kept][http://hook]",
        )
    } else {
        (
            "echo \"[$CLAUDE_CODE_MESSAGING_SOCKET][$FIT_TEST_KEEP_ENV][$FIT_HOOK_URL]\"",
            "[][kept][http://hook]",
        )
    };
    let mut spec = spec(command, dir.path());
    spec.env
        .push(("FIT_HOOK_URL".to_string(), "http://hook".to_string()));

    let terminal = Terminal::spawn(&spec).unwrap();
    let outcome = wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    assert_eq!(outcome, TerminalOutcome::Exited(Some(0)));
    assert!(
        terminal.history_text().contains(expected),
        "{:?}",
        terminal.history_text()
    );
}

#[test]
fn 키_입력을_보내면_프로그램이_받아서_처리한다() {
    let dir = TempDir::new().unwrap();
    let spec = if cfg!(windows) {
        TerminalSpec::new(
            "powershell",
            vec![
                "-NoProfile".into(),
                "-Command".into(),
                "$line = Read-Host 'ready'; Write-Output ('got:' + $line)".into(),
            ],
            dir.path().to_path_buf(),
        )
    } else {
        spec("printf ready; read line; echo got:$line", dir.path())
    };
    let terminal = Terminal::spawn(&spec).unwrap();
    wait_for_text(&terminal, "ready");

    terminal.write_input(b"abc123\r").unwrap();
    let outcome = wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    assert_eq!(outcome, TerminalOutcome::Exited(Some(0)));
    assert!(
        terminal.history_text().contains("got:abc123"),
        "{:?}",
        terminal.history_text()
    );
}

#[test]
fn 취소하면_오래_도는_프로그램을_끝내고_cancelled를_돌려준다() {
    let dir = TempDir::new().unwrap();
    let long = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    let terminal = Terminal::spawn(&spec(long, dir.path())).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let trigger = cancel.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        trigger.store(true, Ordering::SeqCst);
    });
    let started = Instant::now();

    let outcome = wait_with_timeout(&terminal, cancel);

    assert_eq!(outcome, TerminalOutcome::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(terminal.exit_code(), Some(None));
    assert!(terminal.write_input(b"x").is_err());
}

#[test]
fn 나중에_구독해도_지금까지의_출력과_종료_소식을_받는다() {
    let dir = TempDir::new().unwrap();
    let terminal = Terminal::spawn(&spec("echo late-viewer", dir.path())).unwrap();
    wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    let subscription = terminal.subscribe();

    assert!(String::from_utf8_lossy(&subscription.history).contains("late-viewer"));
    assert_eq!(subscription.exited, Some(Some(0)));
}

#[test]
fn 터미널_출력은_기록_폴더에도_남아_다시_켠_뒤에도_읽을_수_있다() {
    let dir = TempDir::new().unwrap();
    let records = dir.path().join("terminals");
    let registry = TerminalRegistry::new();
    registry.set_record_dir(records.clone());
    let terminal =
        Terminal::spawn(&spec("echo first-line && echo second-line", dir.path())).unwrap();
    registry.insert("sess-rec", terminal.clone());
    wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));

    let saved = registry.recorded("sess-rec").expect("출력 기록 파일");
    let text = String::from_utf8_lossy(&saved);
    assert!(
        text.contains("first-line") && text.contains("second-line"),
        "보관소에 넣기 전 출력까지 남긴다: {text:?}"
    );
    assert_eq!(saved, terminal.history_text().into_bytes());

    // FIT를 다시 켠 것처럼 새 보관소
    let restarted = TerminalRegistry::new();
    assert!(
        restarted.recorded("sess-rec").is_none(),
        "기록 폴더를 정하기 전에는 없다"
    );
    restarted.set_record_dir(records.clone());
    assert_eq!(restarted.recorded("sess-rec"), Some(saved));
    assert!(
        restarted.recorded("../sess-rec").is_none(),
        "세션 ID가 아니면 읽지 않는다"
    );

    restarted.prune_records(&HashSet::from(["sess-other".to_string()]));
    assert!(
        restarted.recorded("sess-rec").is_none(),
        "목록에 없는 세션 것은 지운다"
    );
}

#[test]
fn 같은_세션의_새_터미널은_옛_기록을_새로_쓰고_목록에서_빼면_지운다() {
    let dir = TempDir::new().unwrap();
    let registry = TerminalRegistry::new();
    registry.set_record_dir(dir.path().join("terminals"));
    for word in ["old-run", "new-run"] {
        let terminal = Terminal::spawn(&spec(&format!("echo {word}"), dir.path())).unwrap();
        registry.remove_exited("sess-again");
        registry.insert("sess-again", terminal.clone());
        wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));
    }

    let text = String::from_utf8_lossy(&registry.recorded("sess-again").unwrap()).into_owned();
    assert!(
        text.contains("new-run") && !text.contains("old-run"),
        "{text:?}"
    );

    registry.remove_record("sess-again");
    assert!(registry.recorded("sess-again").is_none());
}

#[test]
fn 터미널_크기는_허용_범위_안만_받는다() {
    let dir = TempDir::new().unwrap();
    let terminal = Terminal::spawn(&spec("echo size", dir.path())).unwrap();

    assert!(terminal.resize(100, 30).is_ok());
    assert!(terminal.resize(0, 30).is_err());
    assert!(terminal.resize(100, 0).is_err());
    assert!(terminal.resize(501, 30).is_err());
    wait_with_timeout(&terminal, Arc::new(AtomicBool::new(false)));
}

#[test]
fn 없는_프로그램이면_실행_오류를_돌려준다() {
    let dir = TempDir::new().unwrap();
    let spec = TerminalSpec::new("fit-no-such-program-xyz", vec![], dir.path().to_path_buf());

    assert!(Terminal::spawn(&spec).is_err());
}

#[test]
fn claude_명령은_모델을_넘기고_프롬프트를_옵션_뒤에_둔다() {
    assert_eq!(
        claude_args(Some("haiku"), "--help 말고 일해줘"),
        vec!["--model", "haiku", "--", "--help 말고 일해줘"]
    );
    assert_eq!(claude_args(None, "안녕"), vec!["--", "안녕"]);
    assert_eq!(claude_args(Some("  "), "안녕"), vec!["--", "안녕"]);
}

// ---- 세션 연결 ----

struct Repo {
    _repo_dir: TempDir,
    _worktrees_dir: TempDir,
    repo: PathBuf,
    worktrees: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} 실패");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn repo() -> Repo {
    let repo_dir = TempDir::new().unwrap();
    let worktrees_dir = TempDir::new().unwrap();
    let repo = dunce::canonicalize(repo_dir.path()).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "FIT 테스트"]);
    git(&repo, &["config", "user.email", "fit-test@localhost"]);
    fs::write(repo.join("README.md"), "원본\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "초기 커밋"]);
    Repo {
        worktrees: worktrees_dir.path().join("sessions"),
        repo,
        _repo_dir: repo_dir,
        _worktrees_dir: worktrees_dir,
    }
}

fn terminal_adapter(
    repo: &Repo,
    terminals: Arc<TerminalRegistry>,
    command: &'static str,
) -> Arc<dyn AgentAdapter> {
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    Arc::new(TerminalAgentAdapter::new(
        "test-terminal",
        "테스트 터미널",
        "테스트용",
        worktrees,
        terminals,
        move |_run, worktree| spec(command, &worktree.path),
    ))
}

fn start(manager: &SessionManager, adapter_id: &str) -> SessionSnapshot {
    manager
        .start_session(NewSession {
            adapter_id: Some(adapter_id.to_string()),
            project_id: None,
            base_ref: None,
            model: None,
            title: None,
            prompt: Some("터미널 세션 테스트".to_string()),
            autonomy_level: None,
            notification_level: None,
            permission_mode: None,
            workspace: Some(WorkspaceKind::Worktree),
            worktree: None,
            folder: None,
            no_wait: false,
        })
        .unwrap()
}

fn wait_status(manager: &SessionManager, id: &str, wanted: SessionStatus) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.get_session(id).unwrap();
        if snapshot.status == wanted {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "{wanted:?}가 되지 않았다: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn 터미널_세션은_자기_worktree_안에서_실행되고_정상_종료되면_안_읽음이_된다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let command = if cfg!(windows) { "cd" } else { "pwd" };
    let adapter = terminal_adapter(&repo, terminals.clone(), command);
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let started = start(&manager, "test-terminal");
    let done = wait_status(&manager, &started.id, SessionStatus::Unread);

    let terminal = terminals.get(&started.id).expect("터미널이 등록돼야 한다");
    let worktree_path = repo.worktrees.join(&started.id);
    assert!(worktree_path.is_dir());
    assert!(
        terminal.history_text().contains(&started.id),
        "터미널이 worktree 폴더에서 실행돼야 한다: {:?}",
        terminal.history_text()
    );
    let branch = format!("fit/{}", started.id);
    assert!(
        !git(&repo.repo, &["branch", "--list", &branch])
            .trim()
            .is_empty()
    );
    assert_eq!(
        git(&repo.repo, &["branch", "--show-current"]).trim(),
        "main"
    );
    let message = done.final_message.unwrap();
    assert!(message.contains("정상 종료"), "{message}");
    assert!(message.contains(&branch), "{message}");
    assert!(done.logs.iter().any(|l| l.event_type == "TurnStarted"));
}

#[test]
fn 터미널이_0이_아닌_코드로_끝나면_세션이_실패한다() {
    let repo = repo();
    let adapter = terminal_adapter(&repo, TerminalRegistry::new(), "exit 7");
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let started = start(&manager, "test-terminal");
    let failed = wait_status(&manager, &started.id, SessionStatus::Failed);

    assert!(failed.attention_reason.unwrap().contains("종료 코드 7"));
}

#[test]
fn 터미널_세션을_취소하면_프로그램이_끝나고_취소_상태가_유지된다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let long = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    let adapter = terminal_adapter(&repo, terminals.clone(), long);
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());
    let started = start(&manager, "test-terminal");
    let deadline = Instant::now() + WAIT;
    while terminals.get(&started.id).is_none() {
        assert!(Instant::now() < deadline, "터미널이 등록되지 않았다");
        thread::sleep(Duration::from_millis(50));
    }

    manager.cancel_session(&started.id).unwrap();

    let terminal = terminals.get(&started.id).unwrap();
    let deadline = Instant::now() + WAIT;
    while terminal.exit_code().is_none() {
        assert!(Instant::now() < deadline, "취소 후 터미널이 끝나지 않았다");
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_millis(300));
    assert_eq!(
        manager.get_session(&started.id).unwrap().status,
        SessionStatus::Cancelled
    );
}

#[test]
fn worktree를_만들_수_없으면_세션이_실패하고_터미널을_띄우지_않는다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let adapter = terminal_adapter(&repo, terminals.clone(), "echo never");
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());
    // 다음 세션 ID를 알 수 없으므로, worktree 폴더 자리를 파일로 막아 생성 자체를 실패시킨다.
    fs::create_dir_all(repo.worktrees.parent().unwrap()).unwrap();
    fs::write(&repo.worktrees, "폴더 자리를 막는 파일").unwrap();

    let started = start(&manager, "test-terminal");
    let failed = wait_status(&manager, &started.id, SessionStatus::Failed);

    assert!(failed.attention_reason.is_some());
    assert!(terminals.get(&started.id).is_none());
}

#[test]
fn 터미널_어댑터는_목록에서_터미널로_표시된다() {
    let repo = repo();
    let adapter = terminal_adapter(&repo, TerminalRegistry::new(), "echo x");
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let summary = manager.list_adapters();

    assert!(summary[0].terminal);
}

#[test]
fn 설정에_terminal_절이_없으면_터미널_어댑터를_만들지_않는다() {
    let mut config = FitConfig::embedded();
    config.terminal = None;

    assert!(
        config
            .build_terminal_adapters(TerminalRegistry::new())
            .unwrap()
            .is_empty()
    );
    assert!(FitConfig::embedded().terminal.is_some());
}

// ---- 웹소켓 접근 제어 ----

async fn ws_status(uri: &str, origin: Option<&str>) -> StatusCode {
    ws_status_with(TerminalRegistry::new(), uri, origin).await
}

async fn ws_status_with(
    terminals: Arc<TerminalRegistry>,
    uri: &str,
    origin: Option<&str>,
) -> StatusCode {
    let app = build_app_with_terminals(Vec::new(), noop_listener(), terminals);
    let mut request = Request::builder().uri(uri);
    if let Some(origin) = origin {
        request = request.header(header::ORIGIN, origin);
    }
    app.oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn 외부_출처의_터미널_웹소켓은_403으로_막는다() {
    assert_eq!(
        ws_status("/ws/terminals/sess-1234", Some("http://evil.example")).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn 없는_세션의_터미널_웹소켓은_404를_돌려준다() {
    assert_eq!(
        ws_status("/ws/terminals/sess-none", Some("http://localhost:8080")).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn 터미널이_없어도_남겨_둔_출력이_있으면_웹소켓을_받는다() {
    let dir = TempDir::new().unwrap();
    let terminals = TerminalRegistry::new();
    terminals.set_record_dir(dir.path().to_path_buf());
    fs::write(dir.path().join("sess-saved.log"), "옛 화면").unwrap();

    let status = ws_status_with(
        terminals.clone(),
        "/ws/terminals/sess-saved",
        Some("http://localhost:8080"),
    )
    .await;
    assert_ne!(
        status,
        StatusCode::NOT_FOUND,
        "남겨 둔 화면으로 연결을 받는다"
    );
    assert_eq!(
        ws_status_with(
            terminals,
            "/ws/terminals/sess-none",
            Some("http://localhost:8080")
        )
        .await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn 웹_터미널_화면_파일을_내장해_제공한다() {
    for (uri, kind) in [
        ("/vendor/xterm.js", "javascript"),
        ("/vendor/xterm.css", "css"),
        ("/vendor/addon-fit.js", "javascript"),
        ("/vendor/addon-webgl.js", "javascript"),
    ] {
        let app = build_app_with_terminals(Vec::new(), noop_listener(), TerminalRegistry::new());
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{uri}");
        let content_type = response.headers()[header::CONTENT_TYPE].to_str().unwrap();
        assert!(content_type.contains(kind), "{uri}: {content_type}");
    }
}

#[test]
fn worktree_폴더를_비우면_fit_데이터_폴더_아래_저장소_이름_폴더를_쓴다() {
    let config = FitConfig::embedded().terminal.unwrap();
    assert_eq!(config.worktree_dir, "");

    let dir = config
        .resolve_worktree_dir(Path::new("C:/work/my-repo"))
        .unwrap();

    assert!(
        dir.ends_with(Path::new("worktrees").join("my-repo")),
        "{dir:?}"
    );
    assert_eq!(
        dir.parent().unwrap().parent().unwrap(),
        fit::control::config::fit_data_dir().unwrap()
    );
}

#[test]
fn worktree_폴더를_적으면_그_경로를_쓴다() {
    let mut config = FitConfig::embedded().terminal.unwrap();
    config.worktree_dir = "D:/agent-worktrees".to_string();

    let dir = config
        .resolve_worktree_dir(Path::new("C:/work/my-repo"))
        .unwrap();

    assert_eq!(dir, PathBuf::from("D:/agent-worktrees"));
}

// ---- 작업 폴더 정리 서비스 ----

mod worktree_service {
    use super::*;
    use fit::control::worktree_service::{WorktreeError, WorktreeService};

    struct Setup {
        _repo: Repo,
        repo_path: PathBuf,
        manager: Arc<WorktreeManager>,
        terminals: Arc<TerminalRegistry>,
        service: Arc<WorktreeService>,
    }

    fn setup() -> Setup {
        let repo = super::repo();
        let manager = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
        let terminals = TerminalRegistry::new();
        let service = WorktreeService::single(manager.clone(), terminals.clone());
        Setup {
            repo_path: repo.repo.clone(),
            _repo: repo,
            manager,
            terminals,
            service,
        }
    }

    fn commit_in(dir: &Path, file: &str) {
        fs::write(dir.join(file), "작업 결과\n").unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "작업"]);
    }

    #[test]
    fn 터미널이_돌고_있으면_남기기와_버리기를_거절한다() {
        let s = setup();
        let wt = s.manager.create("busy1").unwrap();
        let command = if cfg!(windows) {
            "ping -n 30 127.0.0.1"
        } else {
            "sleep 30"
        };
        let terminal = Terminal::spawn(&spec(command, &wt.path)).unwrap();
        s.terminals.insert("busy1", terminal.clone());

        assert!(s.service.get("busy1").unwrap().running);
        assert!(matches!(
            s.service.discard("busy1"),
            Err(WorktreeError::Busy(_))
        ));
        assert!(matches!(
            s.service.keep("busy1"),
            Err(WorktreeError::Busy(_))
        ));
        assert!(wt.path.exists());

        terminal.kill();
        terminal.wait(&AtomicBool::new(false));
        s.service.discard("busy1").unwrap();
        assert!(!wt.path.exists());
    }

    #[test]
    fn 변경_보기는_바뀐_파일과_diff를_돌려준다() {
        let s = setup();
        let wt = s.manager.create("diff1").unwrap();
        fs::write(wt.path.join("hello.txt"), "안녕\n").unwrap();

        let diff = s.service.diff("diff1").unwrap();

        assert_eq!(diff.files.len(), 1);
        assert_eq!(diff.files[0].path, "hello.txt");
        assert!(diff.diff.contains("+안녕"));
        assert!(!diff.truncated);
    }

    #[test]
    fn 없는_작업_폴더는_찾을_수_없다고_알린다() {
        let s = setup();
        assert!(matches!(
            s.service.get("ghost"),
            Err(WorktreeError::NotFound(_))
        ));
        assert!(matches!(
            s.service.discard("ghost"),
            Err(WorktreeError::NotFound(_))
        ));
    }

    #[test]
    fn 자동_정리는_합쳐지고_깨끗하고_꺼진_작업_폴더만_정리한다() {
        let s = setup();
        // 합쳐짐 + 깨끗함 → 정리 대상
        let merged = s.manager.create("merged1").unwrap();
        commit_in(&merged.path, "a.txt");
        git(&s.repo_path, &["merge", "-q", "--no-edit", &merged.branch]);
        // 합쳐졌지만 커밋 안 한 변경이 남음 → 그대로
        let dirty = s.manager.create("dirty1").unwrap();
        commit_in(&dirty.path, "b.txt");
        git(&s.repo_path, &["merge", "-q", "--no-edit", &dirty.branch]);
        fs::write(dirty.path.join("c.txt"), "남은 변경\n").unwrap();
        // 아직 안 합쳐짐 → 그대로
        let open = s.manager.create("open1").unwrap();
        commit_in(&open.path, "d.txt");
        // 아무 커밋도 없음 → 그대로
        let empty = s.manager.create("empty1").unwrap();

        let retired = s.service.auto_cleanup();

        assert_eq!(retired, vec!["merged1".to_string()]);
        assert!(!merged.path.exists());
        assert!(
            !git(&s.repo_path, &["branch", "--list", &merged.branch])
                .trim()
                .is_empty()
        );
        assert!(dirty.path.exists() && open.path.exists() && empty.path.exists());
        let list = s.service.list().unwrap();
        assert!(list.iter().any(|w| w.session_id == "merged1" && !w.exists));
    }

    #[test]
    fn 자동_정리는_사람이_닫지_않은_세션의_작업_폴더는_합쳐졌어도_남긴다() {
        let s = setup();
        let kept = s.manager.create("keep1").unwrap();
        commit_in(&kept.path, "a.txt");
        git(&s.repo_path, &["merge", "-q", "--no-edit", &kept.branch]);
        let closed = s.manager.create("closed1").unwrap();
        commit_in(&closed.path, "b.txt");
        git(&s.repo_path, &["merge", "-q", "--no-edit", &closed.branch]);
        // 터미널은 꺼졌지만 사람이 닫지 않은 세션 (FIT를 다시 켠 뒤 등): 지우면 이어 갈 수 없다
        s.service
            .set_in_use(std::sync::Arc::new(|id: &str| id == "keep1"));

        let retired = s.service.auto_cleanup();

        assert_eq!(retired, vec!["closed1".to_string()]);
        assert!(kept.path.exists());
        assert!(!closed.path.exists());
    }

    async fn call(app: axum::Router, method: &str, uri: &str) -> (StatusCode, String) {
        let response = app
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn 작업_폴더_api는_목록과_변경과_버리기를_제공한다() {
        let s = setup();
        let wt = s.manager.create("api1").unwrap();
        fs::write(wt.path.join("hello.txt"), "안녕\n").unwrap();
        let app = || {
            fit::control::web::build_app_with_worktrees(
                Vec::new(),
                noop_listener(),
                s.terminals.clone(),
                Some(s.service.clone()),
            )
        };

        let (status, body) = call(app(), "GET", "/api/worktrees").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("\"sessionId\":\"api1\"") && body.contains("\"dirty\":true"),
            "{body}"
        );

        let (status, body) = call(app(), "GET", "/api/worktrees/api1/diff").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("hello.txt"), "{body}");

        let (status, _) = call(app(), "POST", "/api/worktrees/ghost/discard").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = call(app(), "POST", "/api/worktrees/api1/discard").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!wt.path.exists());
    }

    #[tokio::test]
    async fn 터미널_설정이_꺼져_있으면_작업_폴더_api는_404다() {
        let app = build_app_with_terminals(Vec::new(), noop_listener(), TerminalRegistry::new());
        let (status, body) = call(app, "GET", "/api/worktrees").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("[terminal]"), "{body}");
    }

    #[test]
    fn 남기기는_변경을_커밋하고_폴더를_정리한다() {
        let s = setup();
        let wt = s.manager.create("keep1").unwrap();
        fs::write(wt.path.join("hello.txt"), "안녕\n").unwrap();

        let kept = s.service.keep("keep1").unwrap();

        assert!(kept.committed);
        assert_eq!(kept.branch, "fit/keep1");
        assert!(!wt.path.exists());
    }
}

#[test]
fn hook을_켜면_프롬프트_구분자_앞에_settings를_넣고_끝나면_설정_파일을_지운다() {
    use fit::control::hooks::{HookError, HookRegistry};

    let repo = repo();
    let terminals = TerminalRegistry::new();
    let hooks_dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(hooks_dir.path().to_path_buf());
    registry.set_base_url("http://127.0.0.1:9");
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(
        TerminalAgentAdapter::new(
            "hooked",
            "hook 테스트",
            "테스트용",
            worktrees,
            terminals.clone(),
            |_run, worktree| {
                let (program, mut args) = shell("echo 시작");
                args.extend(["--".to_string(), "프롬프트".to_string()]);
                TerminalSpec::new(&program, args, worktree.path.clone())
            },
        )
        .with_hooks(registry.clone(), PathBuf::from("C:/tools/fit.exe")),
    );
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let id = start(&manager, "hooked").id;
    wait_status(&manager, &id, SessionStatus::Unread);

    let output = terminals.get(&id).unwrap().history_text();
    let settings = hooks_dir.path().join(format!("claude-hooks-{id}.json"));
    let at_settings = output.find("--settings").expect(&output);
    assert!(output[at_settings..].contains("claude-hooks-"), "{output}");
    assert!(at_settings < output.find("프롬프트").unwrap(), "{output}");
    assert!(!settings.exists(), "끝나면 설정 파일을 지운다");
    assert_eq!(
        registry.deliver(&id, "아무거나", &serde_json::json!({})),
        Err(HookError::NotFound)
    );
}

#[test]
fn claude_세션에도_기억_카드를_제안할_세션_주소와_토큰을_환경값으로_넣는다() {
    use fit::control::hooks::HookRegistry;

    let repo = repo();
    let terminals = TerminalRegistry::new();
    let hooks_dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(hooks_dir.path().to_path_buf());
    registry.set_base_url("http://127.0.0.1:9");
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    // 에이전트가 돌린 `fit memory propose`도 같은 환경값을 물려받는다.
    let command = if cfg!(windows) {
        "echo [%FIT_HOOK_URL%]& echo [%FIT_HOOK_TOKEN%]"
    } else {
        "echo \"[$FIT_HOOK_URL]\"; echo \"[$FIT_HOOK_TOKEN]\""
    };
    let adapter: Arc<dyn AgentAdapter> = Arc::new(
        TerminalAgentAdapter::new(
            "hooked",
            "hook 테스트",
            "테스트용",
            worktrees,
            terminals.clone(),
            move |_run, worktree| {
                let (program, args) = shell(command);
                TerminalSpec::new(&program, args, worktree.path.clone())
            },
        )
        .with_hooks(registry.clone(), PathBuf::from("C:/tools/fit.exe")),
    );
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let id = start(&manager, "hooked").id;
    wait_status(&manager, &id, SessionStatus::Unread);

    let output = terminals.get(&id).unwrap().history_text();
    assert!(
        output.contains(&format!("[http://127.0.0.1:9/api/hooks/{id}]")),
        "{output}"
    );
    let token = regex::Regex::new(r"\[[0-9a-f]{64}\]").unwrap();
    assert!(token.is_match(&output), "세션 토큰: {output}");
}

#[test]
fn claude_신뢰는_어댑터에_준_설정_파일에만_써_넣는다() {
    use fit::control::hooks::HookRegistry;

    let repo = repo();
    let terminals = TerminalRegistry::new();
    let hooks_dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(hooks_dir.path().to_path_buf());
    registry.set_base_url("http://127.0.0.1:9");
    let config_dir = TempDir::new().unwrap();
    let config = config_dir.path().join(".claude.json");
    fs::write(&config, r#"{"numStartups": 3}"#).unwrap();
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(
        TerminalAgentAdapter::new(
            "trusted",
            "신뢰 테스트",
            "테스트용",
            worktrees,
            terminals.clone(),
            |_run, worktree| {
                let (program, args) = shell("echo 시작");
                TerminalSpec::new(&program, args, worktree.path.clone())
            },
        )
        .with_hooks(registry, PathBuf::from("C:/tools/fit.exe"))
        .with_trust_config(Some(config.clone())),
    );
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let id = start(&manager, "trusted").id;
    wait_status(&manager, &id, SessionStatus::Unread);

    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    assert_eq!(saved["numStartups"], 3, "다른 설정은 그대로 둔다: {saved}");
    let projects = saved["projects"].as_object().expect("projects를 만든다");
    let (_, entry) = projects
        .iter()
        .find(|(key, _)| key.ends_with(&id))
        .unwrap_or_else(|| panic!("이 세션 작업 폴더를 신뢰해야 한다: {saved}"));
    assert_eq!(entry["hasTrustDialogAccepted"], true);
}

#[test]
fn codex_방식_hook은_실행_옵션으로_프롬프트_앞에_넣는다() {
    use fit::control::hooks::HookRegistry;

    let repo = repo();
    let terminals = TerminalRegistry::new();
    let hooks_dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(hooks_dir.path().to_path_buf());
    registry.set_base_url("http://127.0.0.1:9");
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(
        TerminalAgentAdapter::new(
            "hooked-codex",
            "codex hook 테스트",
            "테스트용",
            worktrees,
            terminals.clone(),
            |_run, worktree| {
                let (program, mut args) = shell("echo 시작");
                args.extend(["--".to_string(), "프롬프트".to_string()]);
                TerminalSpec::new(&program, args, worktree.path.clone())
            },
        )
        .with_hook_style(HookStyle::Codex)
        .with_hooks(registry.clone(), PathBuf::from("C:/tools/fit.exe")),
    );
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let id = start(&manager, "hooked-codex").id;
    wait_status(&manager, &id, SessionStatus::Unread);

    let output = terminals.get(&id).unwrap().history_text();
    let at_flag = output
        .find("--dangerously-bypass-hook-trust")
        .expect(&output);
    assert!(output.contains("hooks.Stop="), "{output}");
    assert!(at_flag < output.find("프롬프트").unwrap(), "{output}");
    assert!(
        !hooks_dir
            .path()
            .join(format!("claude-hooks-{id}.json"))
            .exists(),
        "codex는 설정 파일을 쓰지 않는다"
    );
}

#[test]
fn 첫_프롬프트_전에_폴더_신뢰를_물으면_확인_필요가_된다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    let command = if cfg!(windows) {
        "echo Do you trust the files in this folder? & ping -n 20 127.0.0.1 >nul"
    } else {
        "echo 'Do you trust the files in this folder?'; sleep 19"
    };
    let adapter: Arc<dyn AgentAdapter> = Arc::new(TerminalAgentAdapter::new(
        "trust",
        "신뢰 질문 테스트",
        "테스트용",
        worktrees,
        terminals.clone(),
        move |_run, worktree| spec(command, &worktree.path),
    ));
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());

    let id = start(&manager, "trust").id;
    let snapshot = wait_status(&manager, &id, SessionStatus::NeedsReview);

    assert_eq!(
        snapshot.attention_reason.as_deref(),
        Some("폴더 신뢰 확인 — 터미널에서 답해 주세요")
    );
    manager.cancel_session(&id).unwrap();
    wait_status(&manager, &id, SessionStatus::Cancelled);
}

#[test]
fn 워크트리를_claude_신뢰_폴더로_넣고_지워진_fit_워크트리는_빼며_다른_설정과_순서는_그대로_둔다() {
    use fit::control::adapter::{claude_project_key, trust_claude_folder};
    let dir = tempfile::TempDir::new().unwrap();
    let managed = dunce::canonicalize(dir.path()).unwrap().join("worktrees");
    let live = managed.join("live");
    fs::create_dir_all(&live).unwrap();
    let gone = claude_project_key(&managed.join("gone"));
    let config = dir.path().join(".claude.json");
    let start = serde_json::json!({
        "numStartups": 3,
        "projects": {
            "C:/fit": { "hasTrustDialogAccepted": true, "allowedTools": [] },
            gone.clone(): { "hasTrustDialogAccepted": true },
            "D:/elsewhere/gone": { "hasTrustDialogAccepted": true },
            claude_project_key(&live): { "hasTrustDialogAccepted": false, "lastCost": 1 }
        },
        "userID": "x"
    });
    fs::write(&config, serde_json::to_string(&start).unwrap()).unwrap();

    assert!(
        trust_claude_folder(&config, &live, Some(&managed)).unwrap(),
        "바꿨다"
    );
    let after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    let key = claude_project_key(&live);
    assert!(!key.contains('\\'), "{key}");
    assert_eq!(after["projects"][&key]["hasTrustDialogAccepted"], true);
    assert_eq!(after["projects"][&key]["lastCost"], 1, "있던 값은 그대로");
    assert!(
        after["projects"].get(&gone).is_none(),
        "지워진 FIT 워크트리는 뺀다"
    );
    assert!(
        after["projects"].get("D:/elsewhere/gone").is_some(),
        "FIT 보관 폴더 밖은 그대로"
    );
    assert_eq!(after["projects"]["C:/fit"]["hasTrustDialogAccepted"], true);
    let keys: Vec<&String> = after.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["numStartups", "projects", "userID"], "순서 그대로");

    let before = fs::read_to_string(&config).unwrap();
    assert!(
        !trust_claude_folder(&config, &live, Some(&managed)).unwrap(),
        "이미 신뢰돼 있으면 안 바꾼다"
    );
    assert_eq!(fs::read_to_string(&config).unwrap(), before);

    fs::write(&config, "이건 JSON이 아님").unwrap();
    assert!(trust_claude_folder(&config, &live, Some(&managed)).is_err());
    assert_eq!(fs::read_to_string(&config).unwrap(), "이건 JSON이 아님");
    assert!(trust_claude_folder(&dir.path().join("없음.json"), &live, None).is_err());
}
