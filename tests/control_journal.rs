//! 프로젝트별 기록(배우기) 테스트: 남길 일 고르기, 쌓기·묶어 세기, 세션에서 남기기, API.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use fit::control::adapter::{AdapterRun, AgentAdapter};
use fit::control::hooks::{
    BLOCKED_PREFIX, ESCAPE_MESSAGE, INTERRUPTED_MESSAGE, INTERRUPTED_TOOL_MESSAGE,
};
use fit::control::journal::{JournalKind, JournalView, MAX_ENTRIES, ProjectJournal, notable};
use fit::control::model::SessionStatus;
use fit::control::projects::ProjectRegistry;
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::TerminalRegistry;
use fit::control::web::build_app_full;
use fit::control::worktree::WorktreeManager;
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, noop_listener};
use serde_json::json;
use tempfile::TempDir;
use tower::ServiceExt;

fn tool_done(output: &str, is_error: bool) -> AgentEvent {
    AgentEvent::ToolExecuted {
        session_id: "s1".into(),
        tool_call_id: String::new(),
        tool_name: "Bash".into(),
        output: output.into(),
        is_error,
        duration_ms: 0,
        call_key: None,
        test: None,
        timestamp: Utc::now(),
    }
}

fn completed(message: &str) -> AgentEvent {
    AgentEvent::TurnCompleted {
        session_id: "s1".into(),
        final_message: message.into(),
        turn_count: 1,
        timestamp: Utc::now(),
    }
}

#[test]
fn 프로젝트_기록에_남길_일만_골라낸다() {
    assert_eq!(
        notable(&tool_done(&format!("{BLOCKED_PREFIX}폴더 밖 쓰기"), true)),
        Some((JournalKind::Blocked, "폴더 밖 쓰기".into()))
    );
    assert_eq!(
        notable(&completed(ESCAPE_MESSAGE)),
        Some((JournalKind::Stopped, "Esc로 멈췄어요".into()))
    );
    assert_eq!(
        notable(&completed(INTERRUPTED_MESSAGE)),
        Some((JournalKind::Stopped, "답하는 중에 멈췄어요 (Esc)".into()))
    );
    assert_eq!(
        notable(&completed(INTERRUPTED_TOOL_MESSAGE)),
        Some((
            JournalKind::Stopped,
            "도구를 쓰려다 멈췄어요 (거절 또는 Esc)".into()
        ))
    );
    // 보통 도구 실패·보통 답·차단이 아닌 오류는 남기지 않는다.
    assert_eq!(notable(&tool_done("실패: Exit code 1", true)), None);
    assert_eq!(
        notable(&tool_done(&format!("{BLOCKED_PREFIX}오류 아님"), false)),
        None
    );
    assert_eq!(notable(&completed("다 했어요")), None);
}

#[test]
fn 프로젝트_기록은_최근_것부터_보이고_되풀이된_일을_묶어_세며_오래된_것은_버린다() {
    let dir = TempDir::new().unwrap();
    let journal = ProjectJournal::new(dir.path().join("journal"));
    journal.record("fit", JournalKind::Blocked, "폴더 밖", "s1", "정리");
    journal.record("fit", JournalKind::Stopped, "Esc로 멈췄어요", "s1", "정리");
    journal.record("fit", JournalKind::Blocked, "폴더 밖", "s2", "청소");
    journal.record("fit", JournalKind::Blocked, ".env 읽기", "s2", "청소");
    journal.record("other", JournalKind::Failed, "종료 코드 1", "s3", "다른");

    let view = journal.view("fit");
    let summaries: Vec<&str> = view.entries.iter().map(|e| e.summary.as_str()).collect();
    assert_eq!(
        summaries,
        [".env 읽기", "폴더 밖", "Esc로 멈췄어요", "폴더 밖"],
        "최근 것부터, 다른 프로젝트 것은 섞이지 않는다"
    );
    assert_eq!(view.entries[0].session_title, "청소");
    assert_eq!(view.often.len(), 1, "두 번 이상 있었던 것만");
    assert_eq!(view.often[0].kind, JournalKind::Blocked);
    assert_eq!(view.often[0].summary, "폴더 밖");
    assert_eq!(view.often[0].count, 2);

    // 파일 이름이 될 수 없는 프로젝트 ID는 남기지 않는다.
    journal.record("../밖", JournalKind::Blocked, "x", "s1", "t");
    assert_eq!(journal.view("../밖"), JournalView::default());
    assert!(!dir.path().join("밖.json").exists());

    for i in 0..MAX_ENTRIES + 5 {
        journal.record("busy", JournalKind::Blocked, &format!("{i}"), "s", "t");
    }
    let busy = journal.view("busy");
    assert_eq!(busy.entries.len(), MAX_ENTRIES);
    assert_eq!(busy.entries[0].summary, format!("{}", MAX_ENTRIES + 4));

    journal.remove("fit");
    assert!(journal.view("fit").entries.is_empty());
    assert_eq!(journal.view("other").entries.len(), 1);
}

/// 막힘 두 번 → 허락 기다리다 거절로 멈춤 → 실패로 끝나는 가짜 어댑터.
struct TroubledAdapter;

impl AgentAdapter for TroubledAdapter {
    fn id(&self) -> &str {
        "troubled"
    }
    fn display_name(&self) -> &str {
        "말썽"
    }
    fn description(&self) -> &str {
        "테스트용"
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let id = run.session_id.clone();
        let event = |e: AgentEvent| run.listener.on_event(&e);
        for _ in 0..2 {
            event(AgentEvent::ToolExecuted {
                session_id: id.clone(),
                tool_call_id: String::new(),
                tool_name: "Bash".into(),
                output: format!("{BLOCKED_PREFIX}폴더 밖 쓰기"),
                is_error: true,
                duration_ms: 0,
                call_key: None,
                test: None,
                timestamp: Utc::now(),
            });
        }
        event(AgentEvent::NeedsUserInput {
            session_id: id.clone(),
            reason: "승인 대기: Bash git push".into(),
            attempt_count: 1,
            waiting_tool: None,
            timestamp: Utc::now(),
        });
        event(AgentEvent::TurnCompleted {
            session_id: id,
            final_message: INTERRUPTED_TOOL_MESSAGE.into(),
            turn_count: 1,
            timestamp: Utc::now(),
        });
        Ok(AgentLoopResult {
            status: LoopStatus::Failed,
            message: "터미널이 종료 코드 1로 끝났습니다.".into(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

fn session_request(project: Option<&str>) -> NewSession {
    NewSession {
        adapter_id: Some("troubled".into()),
        project_id: project.map(str::to_string),
        base_ref: None,
        model: None,
        title: Some("배포 준비".into()),
        prompt: Some("배포해 줘".into()),
        autonomy_level: None,
        notification_level: None,
        permission_mode: None,
        workspace: None,
        worktree: None,
        folder: None,
        no_wait: false,
    }
}

#[test]
fn 세션에서_막힘_멈춤_실패_되돌리기가_그_프로젝트_기록에_남는다() {
    let dir = TempDir::new().unwrap();
    let journal = ProjectJournal::new(dir.path().join("journal"));
    let manager = SessionManager::new(
        vec![Arc::new(TroubledAdapter)],
        noop_listener(),
        noop_broadcaster(),
    );
    manager.set_journal(journal.clone());
    let id = manager
        .start_session(session_request(Some("shop")))
        .unwrap()
        .id;
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.get_session(&id).unwrap().running {
        assert!(Instant::now() < deadline, "세션이 끝나야 한다");
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        manager.get_session(&id).unwrap().status,
        SessionStatus::Failed
    );
    manager.record_rollback(
        &id,
        "1번째 지시(\"배포해 줘\") 전으로 되돌림 — 파일 2개",
        true,
    );

    let view = journal.view("shop");
    let got: Vec<(JournalKind, &str)> = view
        .entries
        .iter()
        .map(|e| (e.kind, e.summary.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            (
                JournalKind::RolledBack,
                "1번째 지시(\"배포해 줘\") 전으로 되돌림 — 파일 2개"
            ),
            (JournalKind::Failed, "터미널이 종료 코드 1로 끝났습니다."),
            (
                JournalKind::Stopped,
                "도구를 쓰려다 멈췄어요 (거절 또는 Esc) — 승인 대기: Bash git push"
            ),
            (JournalKind::Blocked, "폴더 밖 쓰기"),
            (JournalKind::Blocked, "폴더 밖 쓰기"),
        ]
    );
    assert!(view.entries.iter().all(|e| e.session_id == id));
    assert!(view.entries.iter().all(|e| e.session_title == "배포 준비"));
    assert_eq!(view.often[0].count, 2);

    // 프로젝트 없는 세션은 남기지 않는다.
    let loose = manager.start_session(session_request(None)).unwrap().id;
    while manager.get_session(&loose).unwrap().running {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(journal.view("shop").entries.len(), 5);
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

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

async fn call(app: &axum::Router, method: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .clone()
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
async fn 프로젝트_기록_api는_프로젝트별로_돌려주고_프로젝트를_빼면_기록도_지운다() {
    let dir = TempDir::new().unwrap();
    let (root, worktrees) = repo(&dir);
    let data = root.join("fit-data");
    // FIT를 다시 켜도 기록이 남아 있다.
    ProjectJournal::new(data.join("journal")).record(
        "repo",
        JournalKind::Blocked,
        "폴더 밖",
        "s1",
        "정리",
    );
    let projects = ProjectRegistry::new(
        worktrees,
        root.join("worktrees"),
        Some(data.join("projects.json")),
    );
    let app = build_app_full(
        Vec::new(),
        noop_listener(),
        TerminalRegistry::new(),
        None,
        None,
        Some(projects),
    );

    let (status, body) = call(&app, "GET", "/api/projects/repo/journal").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["entries"][0]["kind"], json!("BLOCKED"));
    assert_eq!(view["entries"][0]["summary"], json!("폴더 밖"));
    assert_eq!(view["entries"][0]["sessionTitle"], json!("정리"));
    assert_eq!(view["often"], json!([]));

    let (status, _) = call(&app, "GET", "/api/projects/none/journal").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(&app, "DELETE", "/api/projects/repo").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!data.join("journal").join("repo.json").exists());
}
