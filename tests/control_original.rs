//! 단일 세션 "원본 폴더에서 바로" 테스트: 작업 폴더 없이 저장소 폴더·지금 브랜치에서 돌고, 바뀐 것은
//! 사람의 스테이징을 건드리지 않고 보여 주며, 이어 가기는 같은 폴더에서 대화 ID로 연다.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use fit::control::adapter::{AgentAdapter, TerminalAgentAdapter};
use fit::control::diff_store::DiffStore;
use fit::control::hooks::{AGY_ENV_TOKEN, AGY_ENV_URL, AGY_ENV_WORKSPACE, AGY_HOOKS_FILE};
use fit::control::model::{SessionSnapshot, SessionStatus, WorkspaceKind};
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::{TerminalRegistry, TerminalSpec};
use fit::control::worktree::{WorktreeManager, exclude_locally};
use fit::control::worktree_service::WorktreeService;
use fit::harness::event::noop_listener;
use serde_json::{Value, json};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(20);

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?} 실패: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

struct Repo {
    repo: PathBuf,
    worktrees: PathBuf,
    _dirs: (TempDir, TempDir),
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
        _dirs: (repo_dir, worktrees_dir),
    }
}

fn shell(command: &str, cwd: &Path) -> TerminalSpec {
    let (program, args) = if cfg!(windows) {
        ("cmd", vec!["/c".to_string(), command.to_string()])
    } else {
        ("sh", vec!["-c".to_string(), command.to_string()])
    };
    TerminalSpec::new(program, args, cwd.to_path_buf())
}

/// 시작하면 `command`, 이어 가면 "resumed <대화ID>"를 찍고 끝나는 터미널 어댑터.
fn adapter(
    repo: &Repo,
    terminals: Arc<TerminalRegistry>,
    command: &'static str,
) -> Arc<dyn AgentAdapter> {
    let worktrees = Arc::new(WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap());
    Arc::new(
        TerminalAgentAdapter::new(
            "test-terminal",
            "테스트 터미널",
            "테스트용",
            worktrees,
            terminals,
            move |_run, worktree| shell(command, &worktree.path),
        )
        .with_resume(|run, worktree| {
            let id = run.conversation_id.clone().unwrap_or_else(|| "없음".into());
            shell(&format!("echo resumed-{id}"), &worktree.path)
        }),
    )
}

fn start(
    manager: &SessionManager,
    workspace: Option<WorkspaceKind>,
    base_ref: Option<&str>,
) -> SessionSnapshot {
    manager
        .start_session(NewSession {
            adapter_id: Some("test-terminal".into()),
            prompt: Some("원본 테스트".into()),
            base_ref: base_ref.map(str::to_string),
            workspace,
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
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn 단일_세션은_기본으로_작업_폴더_없이_원본_폴더와_지금_브랜치에서_돈다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let command = if cfg!(windows) { "cd" } else { "pwd" };
    let manager = SessionManager::new(
        vec![adapter(&repo, terminals.clone(), command)],
        noop_listener(),
        noop_broadcaster(),
    );
    let head = git(&repo.repo, &["rev-parse", "HEAD"]).trim().to_string();

    let started = start(&manager, None, None);
    assert_eq!(started.workspace, WorkspaceKind::Original);
    assert!(started.running, "시작하면 터미널이 살아 있다");
    let done = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Unread && !s.running
    });

    assert_eq!(
        done.workspace_path.as_deref().map(PathBuf::from),
        Some(repo.repo.clone())
    );
    assert_eq!(done.branch.as_deref(), Some("main"));
    assert_eq!(done.base_commit.as_deref(), Some(head.as_str()));
    let screen = terminals.get(&started.id).unwrap().history_text();
    assert!(
        screen.contains(&repo.repo.to_string_lossy().to_string()),
        "원본 폴더에서 실행돼야 한다: {screen:?}"
    );
    assert!(!repo.worktrees.exists(), "작업 폴더를 만들지 않는다");
    assert!(
        git(&repo.repo, &["branch", "--list", "fit/*"])
            .trim()
            .is_empty()
    );
    assert!(done.final_message.unwrap().contains("원본 폴더"));
}

#[test]
fn 시작점을_준_요청은_작업_폴더로_돈다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let manager = SessionManager::new(
        vec![adapter(&repo, terminals, "echo ok")],
        noop_listener(),
        noop_broadcaster(),
    );
    let started = start(&manager, None, Some("HEAD"));
    assert_eq!(
        started.workspace,
        WorkspaceKind::Worktree,
        "오케스트레이션처럼 시작점을 주면 작업 폴더"
    );
    let done = wait_until(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    assert_eq!(done.branch, Some(format!("fit/{}", started.id)));
    assert!(repo.worktrees.join(&started.id).is_dir());
}

#[test]
fn 같은_원본에서_이미_돌고_있는_세션이_있으면_기록에_알린다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let long = if cfg!(windows) {
        "ping -n 30 127.0.0.1 >NUL"
    } else {
        "sleep 30"
    };
    let manager = SessionManager::new(
        vec![adapter(&repo, terminals, long)],
        noop_listener(),
        noop_broadcaster(),
    );
    let first = start(&manager, Some(WorkspaceKind::Original), None);
    let second = start(&manager, Some(WorkspaceKind::Original), None);
    assert!(
        !first.logs.iter().any(|l| l.event_type == "SharedOriginal"),
        "처음 세션은 알림 없음"
    );
    let note = second
        .logs
        .iter()
        .find(|l| l.event_type == "SharedOriginal")
        .expect("두 번째 세션에는 같은 원본 알림");
    assert!(note.summary.contains("원본 테스트"), "{}", note.summary);
    assert!(!note.is_error);
    for id in [&first.id, &second.id] {
        manager.cancel_session(id).unwrap();
        wait_until(&manager, id, |s| s.status == SessionStatus::Cancelled);
    }
}

#[test]
fn 원본_세션을_이어_가면_같은_원본_폴더에서_알게_된_대화를_연다() {
    let repo = repo();
    let terminals = TerminalRegistry::new();
    let manager = SessionManager::new(
        vec![adapter(&repo, terminals.clone(), "echo first")],
        noop_listener(),
        noop_broadcaster(),
    );
    let started = start(&manager, None, None);
    wait_until(&manager, &started.id, |s| s.status == SessionStatus::Unread);
    manager.link_conversation(&started.id, "  ");
    assert_eq!(
        manager.get_session(&started.id).unwrap().conversation_id,
        None,
        "빈 ID는 무시"
    );
    manager.link_conversation(&started.id, "conv-42");
    assert_eq!(
        manager
            .get_session(&started.id)
            .unwrap()
            .conversation_id
            .as_deref(),
        Some("conv-42")
    );

    manager.resume_session(&started.id).unwrap();
    let resumed = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Unread && s.logs.iter().any(|l| l.event_type == "Resumed")
    });
    let screen = terminals.get(&started.id).unwrap().history_text();
    assert!(screen.contains("resumed-conv-42"), "{screen:?}");
    assert_eq!(resumed.workspace, WorkspaceKind::Original);
    assert!(!repo.worktrees.exists());
}

#[test]
fn 원본_세션의_바뀐_것은_사람의_스테이징을_건드리지_않고_fit_파일은_뺀다() {
    let repo = repo();
    let base = git(&repo.repo, &["rev-parse", "HEAD"]).trim().to_string();
    fs::write(repo.repo.join("README.md"), "고침\n").unwrap();
    fs::write(repo.repo.join("new.txt"), "새 파일\n").unwrap();
    let hooks = repo.repo.join(AGY_HOOKS_FILE);
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    fs::write(&hooks, "{}").unwrap();
    let before = git(&repo.repo, &["status", "--porcelain"]);

    let diff = WorktreeService::original_diff(&repo.repo, &base).unwrap();

    let mut files: Vec<(String, String)> =
        diff.files.into_iter().map(|f| (f.status, f.path)).collect();
    files.sort();
    assert_eq!(
        files,
        vec![
            ("A".to_string(), "new.txt".to_string()),
            ("M".to_string(), "README.md".to_string())
        ]
    );
    assert!(diff.diff.contains("새 파일") && diff.diff.contains("고침"));
    assert!(!diff.diff.contains("hooks.json"));
    assert_eq!(
        git(&repo.repo, &["status", "--porcelain"]),
        before,
        "사람의 스테이징(index)은 그대로 — 새 파일도 여전히 추적 안 함"
    );
    assert!(
        git(&repo.repo, &["diff", "--cached", "--name-only"])
            .trim()
            .is_empty()
    );

    // 실제로는 hook 파일이 로컬 무시 목록에 있다. 그래도 바뀐 것을 읽을 수 있어야 한다.
    exclude_locally(&repo.repo, AGY_HOOKS_FILE).unwrap();
    let ignored = WorktreeService::original_diff(&repo.repo, &base).unwrap();
    assert_eq!(ignored.files.len(), 2, "{:?}", ignored.files);
}

#[test]
fn fit_hook_파일은_저장소의_로컬_무시_목록에_한_번만_더한다() {
    let repo = repo();
    exclude_locally(&repo.repo, AGY_HOOKS_FILE).unwrap();
    exclude_locally(&repo.repo, AGY_HOOKS_FILE).unwrap();
    let exclude = fs::read_to_string(repo.repo.join(".git/info/exclude")).unwrap();
    assert_eq!(
        exclude
            .lines()
            .filter(|l| l.trim() == AGY_HOOKS_FILE)
            .count(),
        1
    );
    let hooks = repo.repo.join(AGY_HOOKS_FILE);
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    fs::write(&hooks, "{}").unwrap();
    assert!(
        git(&repo.repo, &["status", "--porcelain"])
            .trim()
            .is_empty(),
        "git에 안 보인다"
    );
}

fn agy_hook(payload: &Value, env: &[(&str, &str)]) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fit"));
    command
        .arg("agy-hook")
        .env_remove(AGY_ENV_URL)
        .env_remove(AGY_ENV_TOKEN)
        .env_remove(AGY_ENV_WORKSPACE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn agy_hook은_fit가_넣은_환경값으로_세션을_알고_없으면_아무것도_안_한다() {
    let workspace = if cfg!(windows) { r"C:\repo" } else { "/repo" };
    let outside = json!({
        "hookEventName": "PreToolUse",
        "cwd": workspace,
        "toolCall": { "name": "write_file", "args": { "Path": "../outside.txt" } }
    });
    let env = [
        (AGY_ENV_URL, "http://127.0.0.1:9/api/hooks/sess-1"),
        (AGY_ENV_TOKEN, "tok"),
        (AGY_ENV_WORKSPACE, workspace),
    ];
    assert_eq!(agy_hook(&outside, &env)["decision"], "deny");
    assert_eq!(
        agy_hook(&outside, &[]),
        json!({}),
        "사람이 그 폴더에서 agy를 직접 띄우면 FIT hook은 끼어들지 않는다"
    );
}

#[test]
fn git이_아닌_폴더에서도_단일_세션은_그_폴더에서_돌고_브랜치는_없다() {
    let plain_dir = TempDir::new().unwrap();
    let worktrees_dir = TempDir::new().unwrap();
    let plain = Repo {
        repo: dunce::canonicalize(plain_dir.path()).unwrap(),
        worktrees: worktrees_dir.path().join("sessions"),
        _dirs: (plain_dir, worktrees_dir),
    };
    let terminals = TerminalRegistry::new();
    let command = if cfg!(windows) { "cd" } else { "pwd" };
    let manager = SessionManager::new(
        vec![adapter(&plain, terminals.clone(), command)],
        noop_listener(),
        noop_broadcaster(),
    );

    let started = start(&manager, None, None);
    let done = wait_until(&manager, &started.id, |s| {
        s.status == SessionStatus::Unread && !s.running
    });

    assert_eq!(done.workspace, WorkspaceKind::Original);
    assert_eq!(
        done.workspace_path.as_deref().map(PathBuf::from),
        Some(plain.repo.clone())
    );
    assert_eq!(done.branch, None, "git이 아니면 브랜치가 없다");
    assert_eq!(done.base_commit.as_deref(), Some(""));
    assert!(!plain.worktrees.exists(), "워크트리를 만들지 않는다");

    let worktree = start(&manager, Some(WorkspaceKind::Worktree), None);
    let failed = wait_until(&manager, &worktree.id, |s| {
        s.status == SessionStatus::Failed
    });
    assert!(
        failed
            .attention_reason
            .as_deref()
            .is_some_and(|r| r.contains("git 저장소가 아닌 폴더")),
        "{failed:?}"
    );
}

#[test]
fn 이름_붙인_워크트리는_적은_이름_그대로_브랜치가_되고_목록에_나온다() {
    let repo = repo();
    let manager = WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap();

    let made = manager.create_named("login-기능", None).unwrap();

    assert_eq!(made.branch, "login-기능");
    assert!(made.managed);
    assert!(
        made.path
            .starts_with(dunce::canonicalize(&repo.worktrees).unwrap())
    );
    assert_eq!(
        git(&made.path, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "login-기능",
        "fit/을 붙이지 않는다"
    );
    let listed = manager.named_worktrees().unwrap();
    assert_eq!(listed, vec![made.clone()]);

    let nested = manager.create_named("feature/a", None).unwrap();
    assert!(nested.path.ends_with("feature-a"), "{:?}", nested.path);

    assert!(
        manager.create_named("login-기능", None).is_err(),
        "이미 열린 브랜치"
    );
    assert!(
        manager.create_named("main", None).is_err(),
        "저장소에서 열린 브랜치"
    );
    assert!(
        manager.create_named("fit/x", None).is_err(),
        "FIT 세션용 이름"
    );
    assert!(
        manager.create_named("bad..name", None).is_err(),
        "브랜치 이름 규칙"
    );
    assert!(manager.create_named("  ", None).is_err());

    git(&repo.repo, &["branch", "old-work"]);
    let opened = manager.create_named("old-work", None).unwrap();
    assert_eq!(
        git(&opened.path, &["symbolic-ref", "--short", "HEAD"]).trim(),
        "old-work",
        "이미 있는 브랜치는 그 브랜치를 연다"
    );

    // FIT 세션 워크트리(fit/…)는 이름 붙인 목록에 안 나온다.
    manager.create("sess-hidden1").unwrap();
    assert_eq!(manager.named_worktrees().unwrap().len(), 3);
}

#[test]
fn 이름_붙인_워크트리에서_세션_여러_개가_같은_폴더를_쓴다() {
    let repo = repo();
    let worktrees = WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap();
    let shared = worktrees.create_named("shared-work", None).unwrap();
    let terminals = TerminalRegistry::new();
    let command = if cfg!(windows) {
        "ping -n 3 127.0.0.1 >nul & cd"
    } else {
        "sleep 2; pwd"
    };
    let manager = SessionManager::new(
        vec![adapter(&repo, terminals.clone(), command)],
        noop_listener(),
        noop_broadcaster(),
    );
    let in_shared = || NewSession {
        adapter_id: Some("test-terminal".into()),
        prompt: Some("같이 쓰기".into()),
        worktree: Some("shared-work".into()),
        folder: Some(shared.path.clone()),
        ..NewSession::default()
    };

    let first = manager.start_session(in_shared()).unwrap();
    let second = manager.start_session(in_shared()).unwrap();
    let in_root = start(&manager, None, None);

    assert!(
        second.logs.iter().any(|l| l.event_type == "SharedOriginal"),
        "같은 워크트리 경고: {:?}",
        second.logs
    );
    assert!(
        !in_root
            .logs
            .iter()
            .any(|l| l.event_type == "SharedOriginal"),
        "저장소 폴더는 다른 폴더라 경고 없음"
    );
    for id in [&first.id, &second.id] {
        let done = wait_until(&manager, id, |s| {
            s.status == SessionStatus::Unread && !s.running
        });
        assert_eq!(done.workspace, WorkspaceKind::Original);
        assert_eq!(done.branch.as_deref(), Some("shared-work"));
        assert_eq!(
            done.workspace_path.as_deref().map(PathBuf::from),
            Some(shared.path.clone())
        );
    }
    wait_until(&manager, &in_root.id, |s| !s.running);
    assert_eq!(
        worktrees.list().unwrap().len(),
        0,
        "세션 전용 워크트리를 만들지 않는다"
    );
}

#[test]
fn 이름_붙인_워크트리_정리는_변경이_있으면_거절하고_합치지_않은_브랜치는_남긴다() {
    let repo = repo();
    let manager = WorktreeManager::new(&repo.repo, &repo.worktrees).unwrap();
    let made = manager.create_named("cleanup", None).unwrap();

    fs::write(made.path.join("new.txt"), "x").unwrap();
    let refused = manager.remove_named("cleanup", true).unwrap_err();
    assert!(refused.contains("커밋 안 한 변경"), "{refused}");
    assert!(made.path.exists());

    git(&made.path, &["add", "-A"]);
    git(&made.path, &["commit", "-q", "-m", "작업"]);
    let message = manager.remove_named("cleanup", true).unwrap();
    assert!(message.contains("합치지 않은 커밋"), "{message}");
    assert!(!made.path.exists());
    git(&repo.repo, &["rev-parse", "--verify", "cleanup"]);

    let plain = manager.create_named("merged", None).unwrap();
    let message = manager.remove_named("merged", true).unwrap();
    assert!(message.contains("브랜치 merged를 정리"), "{message}");
    assert!(!plain.path.exists());
    assert!(manager.named_worktrees().unwrap().is_empty());
}

/// 원본 폴더 세션 스냅샷 (바뀐 것 저장 테스트용).
fn original_snapshot(repo: &Path, base: &str, status: SessionStatus) -> SessionSnapshot {
    serde_json::from_value(json!({
        "id": "sess-diff",
        "title": "바뀐 것 저장",
        "adapterId": "claude",
        "prompt": "파일 하나 만들어",
        "status": status,
        "autonomyLevel": "AUTO",
        "notificationLevel": "ERRORS_AND_APPROVALS",
        "shouldNotify": false,
        "createdAt": "2026-12-10T00:00:00Z",
        "updatedAt": "2026-12-10T00:00:00Z",
        "logs": [],
        "workspace": "ORIGINAL",
        "workspacePath": repo,
        "baseCommit": base,
    }))
    .unwrap()
}

fn file_names(diff: &fit::control::worktree_service::WorktreeDiff) -> Vec<String> {
    let mut names: Vec<String> = diff.files.iter().map(|f| f.path.clone()).collect();
    names.sort();
    names
}

#[test]
fn 원본_세션이_일을_마치면_그때의_바뀐_것을_저장해_뒤에_한_커밋이_섞이지_않는다() {
    let repo = repo();
    let data = TempDir::new().unwrap();
    let base = git(&repo.repo, &["rev-parse", "HEAD"]).trim().to_string();
    let store = DiffStore::new(data.path().join("diffs"));

    store.observe(&original_snapshot(
        &repo.repo,
        &base,
        SessionStatus::Working,
    ));
    assert!(
        store.load("sess-diff").is_none(),
        "일하는 동안은 저장하지 않는다"
    );
    fs::write(repo.repo.join("mine.txt"), "세션이 만든 파일\n").unwrap();
    store.observe(&original_snapshot(&repo.repo, &base, SessionStatus::Unread));
    let deadline = Instant::now() + WAIT;
    let saved = loop {
        if let Some(saved) = store.load("sess-diff") {
            break saved;
        }
        assert!(
            Instant::now() < deadline,
            "일을 마친 순간의 바뀐 것이 저장되지 않았다"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(file_names(&saved), vec!["mine.txt"]);

    // 세션이 끝난 뒤 다른 세션(또는 사람)이 같은 폴더에서 커밋한다.
    fs::write(repo.repo.join("other.txt"), "다른 세션의 파일\n").unwrap();
    git(&repo.repo, &["add", "other.txt"]);
    git(&repo.repo, &["commit", "-q", "-m", "다른 세션의 커밋"]);
    let live = WorktreeService::original_diff(&repo.repo, &base).unwrap();
    assert_eq!(
        file_names(&live),
        vec!["mine.txt", "other.txt"],
        "그때그때 계산하면 남의 커밋이 섞인다"
    );
    assert_eq!(
        file_names(&store.load("sess-diff").unwrap()),
        vec!["mine.txt"],
        "저장해 둔 것에는 섞이지 않는다"
    );

    store.remove("sess-diff");
    assert!(store.load("sess-diff").is_none(), "목록에서 빼면 지운다");
}

#[test]
fn 바뀐_것은_일을_마친_순간에만_저장하고_git이_아닌_폴더는_저장하지_않는다() {
    let repo = repo();
    let data = TempDir::new().unwrap();
    let base = git(&repo.repo, &["rev-parse", "HEAD"]).trim().to_string();
    let store = DiffStore::new(data.path().join("diffs"));

    // 처음 본 상태가 이미 끝난 상태면(FIT를 다시 켜서 불러온 세션 등) 마친 "순간"이 아니다.
    store.observe(&original_snapshot(&repo.repo, &base, SessionStatus::Done));
    // git이 아닌 폴더는 시작 커밋이 빈 값이다.
    store.observe(&original_snapshot(&repo.repo, "", SessionStatus::Working));
    store.observe(&original_snapshot(&repo.repo, "", SessionStatus::Unread));
    thread::sleep(Duration::from_millis(500));
    assert!(store.load("sess-diff").is_none());
    assert!(!data.path().join("diffs").exists());
}
