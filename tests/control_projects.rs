//! 프로젝트 선택 테스트: 저장소 추가·중복·검증·저장, 프로젝트별 worktree, 모든 프로젝트의 작업 폴더 목록, API.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use fit::control::adapter::{AgentAdapter, TerminalAgentAdapter};
use fit::control::model::{SessionStatus, WorkspaceKind};
use fit::control::projects::{ProjectError, ProjectRegistry};
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::{TerminalRegistry, TerminalSpec};
use fit::control::web::build_app_full;
use fit::control::worktree::WorktreeManager;
use fit::control::worktree_service::WorktreeService;
use fit::harness::event::noop_listener;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(20);

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} 실패");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `parent/<name>`에 커밋 1개짜리 저장소를 만든다.
fn make_repo(parent: &Path, name: &str) -> PathBuf {
    let repo = parent.join(name);
    fs::create_dir_all(&repo).unwrap();
    let repo = dunce::canonicalize(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "FIT 테스트"]);
    git(&repo, &["config", "user.email", "fit-test@localhost"]);
    fs::write(repo.join("README.md"), format!("{name}\n")).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "초기 커밋"]);
    repo
}

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    fit_repo: PathBuf,
    worktrees: PathBuf,
    store: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let fit_repo = make_repo(&root.join("code"), "fit");
        Self {
            worktrees: root.join("data").join("worktrees"),
            store: root.join("data").join("projects.json"),
            fit_repo,
            root,
            _dir: dir,
        }
    }

    fn registry(&self) -> Arc<ProjectRegistry> {
        let default =
            Arc::new(WorktreeManager::new(&self.fit_repo, &self.worktrees.join("fit")).unwrap());
        ProjectRegistry::new(default, self.worktrees.clone(), Some(self.store.clone()))
    }
}

// ---- 목록 ----

#[test]
fn 처음_켜면_fit를_켠_폴더가_첫_프로젝트이고_폴더_이름을_id로_쓴다() {
    let fx = Fixture::new();
    let registry = fx.registry();

    let projects = registry.list();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, "fit");
    assert_eq!(projects[0].path, fx.fit_repo);
    assert_eq!(
        registry.get(None).unwrap().0.id,
        "fit",
        "안 고르면 첫 프로젝트"
    );
}

#[test]
fn 다른_저장소를_추가하고_하위_폴더로_다시_추가해도_하나만_남는다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let shop = make_repo(&fx.root.join("code"), "shop");
    fs::create_dir_all(shop.join("src")).unwrap();

    let added = registry.add(&shop).unwrap();
    let again = registry.add(&shop.join("src")).unwrap();

    assert_eq!(added.id, "shop");
    assert_eq!(added.name, "shop");
    assert_eq!(again, added);
    assert_eq!(registry.list().len(), 2);
    let (_, manager) = registry.get(Some("shop")).unwrap();
    assert_eq!(manager.worktrees_dir(), fx.worktrees.join("shop"));
}

#[test]
fn 폴더_이름이_같은_저장소는_id에_번호를_붙인다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let other_fit = make_repo(&fx.root.join("other"), "fit");

    let added = registry.add(&other_fit).unwrap();

    assert_eq!(added.id, "fit-2");
    assert_eq!(added.name, "fit");
}

#[test]
fn 없는_폴더는_추가하지_않고_git이_아닌_폴더는_git_없이_추가한다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let plain = fx.root.join("plain");
    fs::create_dir_all(&plain).unwrap();

    assert!(matches!(
        registry.add(&fx.root.join("없는 폴더")),
        Err(ProjectError::BadRequest(_))
    ));
    let added = registry.add(&plain).unwrap();
    assert!(!added.git, "git이 아닌 폴더");
    assert_eq!(added.branch, None);
    let listed = registry.list();
    assert_eq!(listed.len(), 2);
    assert!(listed[0].git, "fit를 켠 폴더는 git 저장소");
    assert_eq!(listed[0].branch.as_deref(), Some("main"));
}

#[test]
fn 추가한_프로젝트는_저장되고_뺀_프로젝트는_다음에_안_보인다() {
    let fx = Fixture::new();
    let shop = make_repo(&fx.root.join("code"), "shop");
    let blog = make_repo(&fx.root.join("code"), "blog");
    let registry = fx.registry();
    registry.add(&shop).unwrap();
    registry.add(&blog).unwrap();
    registry.remove("blog").unwrap();

    let reloaded = fx.registry();

    let ids: Vec<String> = reloaded.list().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["fit", "shop"]);
}

#[test]
fn fit를_켠_폴더도_다른_프로젝트처럼_빼면_다음에_켜도_안_돌아온다() {
    let fx = Fixture::new();
    let shop = make_repo(&fx.root.join("code"), "shop");
    let registry = fx.registry();
    registry.add(&shop).unwrap();

    registry.remove("fit").unwrap();

    let reloaded = fx.registry();
    let ids: Vec<String> = reloaded.list().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["shop"]);
    assert_eq!(
        reloaded.get(None).unwrap().0.id,
        "shop",
        "안 고르면 남은 첫 프로젝트"
    );

    // 다 빼면 안 고른 요청은 갈 곳이 없다고 알린다.
    reloaded.remove("shop").unwrap();
    assert!(fx.registry().list().is_empty());
    assert!(matches!(
        fx.registry().get(None),
        Err(ProjectError::NotFound(_))
    ));
}

#[test]
fn 예전_목록_파일은_fit를_켠_폴더를_맨_앞에_넣어_읽는다() {
    let fx = Fixture::new();
    let shop = make_repo(&fx.root.join("code"), "shop");
    // 예전에는 추가한 프로젝트만 배열로 적었다.
    fs::create_dir_all(fx.store.parent().unwrap()).unwrap();
    fs::write(
        &fx.store,
        serde_json::to_string(&json!([{ "path": shop }])).unwrap(),
    )
    .unwrap();

    let registry = fx.registry();

    let ids: Vec<String> = registry.list().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["fit", "shop"]);
    // 한 번 바뀌면 지금 모양으로 다시 쓴다 (fit도 적힌다).
    registry.remove("shop").unwrap();
    let saved: Value = serde_json::from_str(&fs::read_to_string(&fx.store).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 1);
}

#[test]
fn 없는_프로젝트는_뺄_수도_찾을_수도_없다() {
    let fx = Fixture::new();
    let registry = fx.registry();

    assert!(matches!(
        registry.remove("nope"),
        Err(ProjectError::NotFound(_))
    ));
    assert!(matches!(
        registry.get(Some("nope")),
        Err(ProjectError::NotFound(_))
    ));
}

// ---- 프로젝트에서 허락한 명령 (ADR-0011) ----

#[test]
fn 프로젝트에서_허락한_명령은_저장되어_다시_켜도_남고_잘못되면_통째로_거절한다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let saved = registry
        .set_allow_commands(
            "fit",
            &[
                "  node  ".into(),
                "npm run dev".into(),
                "node".into(),
                "".into(),
            ],
        )
        .unwrap();
    assert_eq!(saved, vec!["node", "npm run dev"]);

    let reloaded = fx.registry();
    assert_eq!(
        reloaded.list()[0].allow_commands,
        vec!["node", "npm run dev"]
    );
    assert!(matches!(
        reloaded.set_allow_commands("fit", &["node".into(), "node; rm -rf x".into()]),
        Err(ProjectError::BadRequest(_))
    ));
    assert!(matches!(
        reloaded.set_allow_commands("fit", &["bash".into()]),
        Err(ProjectError::BadRequest(_))
    ));
    assert_eq!(
        fx.registry().list()[0].allow_commands,
        vec!["node", "npm run dev"],
        "거절하면 그대로"
    );
    assert!(matches!(
        reloaded.set_allow_commands("ghost", &[]),
        Err(ProjectError::NotFound(_))
    ));
    // 비우면 파일에서도 빠진다.
    reloaded.set_allow_commands("fit", &[]).unwrap();
    let text = fs::read_to_string(&fx.store).unwrap();
    assert!(!text.contains("allowCommands"), "{text}");
}

#[test]
fn 안전장치는_작업_폴더나_저장소_폴더로_프로젝트의_허락_명령을_찾는다() {
    use fit::control::projects::allowed_commands;
    let fx = Fixture::new();
    let shop = make_repo(&fx.root.join("code"), "shop");
    let registry = fx.registry();
    registry.add(&shop).unwrap();
    registry
        .set_allow_commands("shop", &["node".into()])
        .unwrap();
    let data = fx.store.parent().unwrap();

    assert_eq!(
        allowed_commands(data, &fx.worktrees.join("shop").join("sess-1")),
        vec!["node"],
        "세션 작업 폴더"
    );
    assert_eq!(
        allowed_commands(data, &shop.join("src")),
        vec!["node"],
        "원본 폴더 세션"
    );
    assert!(
        allowed_commands(data, &fx.fit_repo).is_empty(),
        "다른 프로젝트"
    );
    assert!(allowed_commands(data, &fx.root.join("elsewhere")).is_empty());

    // 사람이 파일을 손으로 고쳐 잘못된 줄을 넣어도 그 줄은 쓰지 않는다.
    let mut stored: Value = serde_json::from_str(&fs::read_to_string(&fx.store).unwrap()).unwrap();
    stored["projects"][1]["allowCommands"] = json!(["node", "sh -c", "npm run dev && rm -rf x"]);
    fs::write(&fx.store, stored.to_string()).unwrap();
    assert_eq!(
        allowed_commands(data, &fx.worktrees.join("shop").join("sess-1")),
        vec!["node"]
    );
}

// ---- 프로젝트별 세션 · 작업 폴더 ----

fn terminal_adapter(
    registry: &Arc<ProjectRegistry>,
    terminals: Arc<TerminalRegistry>,
) -> Arc<dyn AgentAdapter> {
    let (default_project, default_manager) = registry.get(None).unwrap();
    assert_eq!(default_project.id, "fit");
    let command = if cfg!(windows) { "cd" } else { "pwd" };
    Arc::new(
        TerminalAgentAdapter::new(
            "test-terminal",
            "테스트 터미널",
            "테스트용",
            default_manager,
            terminals,
            move |_run, worktree| {
                let (program, args) = if cfg!(windows) {
                    ("cmd", vec!["/c".to_string(), command.to_string()])
                } else {
                    ("sh", vec!["-c".to_string(), command.to_string()])
                };
                TerminalSpec::new(program, args, worktree.path.clone())
            },
        )
        .with_projects(registry.clone()),
    )
}

fn start(manager: &SessionManager, project: Option<&str>) -> String {
    manager
        .start_session(NewSession {
            adapter_id: Some("test-terminal".into()),
            project_id: project.map(str::to_string),
            base_ref: None,
            prompt: Some("프로젝트 테스트".into()),
            workspace: Some(WorkspaceKind::Worktree),
            ..Default::default()
        })
        .unwrap()
        .id
}

fn wait_done(manager: &SessionManager, id: &str) -> fit::control::model::SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.get_session(id).unwrap();
        if snapshot.status != SessionStatus::Working {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "끝나지 않았다: {snapshot:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn 세션은_고른_프로젝트_저장소에서_작업_폴더를_만든다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let shop = make_repo(&fx.root.join("code"), "shop");
    registry.add(&shop).unwrap();
    let terminals = TerminalRegistry::new();
    let manager = SessionManager::new(
        vec![terminal_adapter(&registry, terminals.clone())],
        noop_listener(),
        noop_broadcaster(),
    );

    let in_shop = start(&manager, Some("shop"));
    let in_default = start(&manager, None);
    let shop_done = wait_done(&manager, &in_shop);
    wait_done(&manager, &in_default);

    assert_eq!(shop_done.project_id.as_deref(), Some("shop"));
    assert_eq!(shop_done.status, SessionStatus::Unread);
    let shop_output = terminals.get(&in_shop).unwrap().history_text();
    assert!(
        shop_output.contains(&*fx.worktrees.join("shop").join(&in_shop).to_string_lossy()),
        "{shop_output}"
    );
    assert!(git(&shop, &["branch", "--list", &format!("fit/{in_shop}")]).contains(&in_shop));
    assert!(
        git(
            &fx.fit_repo,
            &["branch", "--list", &format!("fit/{in_shop}")]
        )
        .is_empty()
    );
    assert!(
        git(
            &fx.fit_repo,
            &["branch", "--list", &format!("fit/{in_default}")]
        )
        .contains(&in_default)
    );

    // 작업 폴더 목록은 두 프로젝트를 함께 보여 주고, 버리기는 그 프로젝트에서 한다.
    let service = WorktreeService::new(registry.clone(), terminals);
    let list = service.list().unwrap();
    let shop_row = list.iter().find(|w| w.session_id == in_shop).unwrap();
    assert_eq!(
        (shop_row.project_id.as_str(), shop_row.project_name.as_str()),
        ("shop", "shop")
    );
    assert!(
        list.iter()
            .any(|w| w.session_id == in_default && w.project_id == "fit")
    );
    service.discard(&in_shop).unwrap();
    assert!(git(&shop, &["branch", "--list", &format!("fit/{in_shop}")]).is_empty());
}

#[test]
fn 없는_프로젝트로_시작한_세션은_실패한다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let manager = SessionManager::new(
        vec![terminal_adapter(&registry, TerminalRegistry::new())],
        noop_listener(),
        noop_broadcaster(),
    );

    let id = start(&manager, Some("ghost"));
    let snapshot = wait_done(&manager, &id);

    assert_eq!(snapshot.status, SessionStatus::Failed);
    assert!(
        snapshot
            .attention_reason
            .unwrap_or_default()
            .contains("ghost")
    );
}

// ---- API ----

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let response = app
        .oneshot(
            request
                .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn 프로젝트_api로_목록을_보고_추가하고_세션을_고른_프로젝트에_띄운다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let shop = make_repo(&fx.root.join("code"), "shop");
    let terminals = TerminalRegistry::new();
    let adapter = terminal_adapter(&registry, terminals.clone());
    let app = || {
        build_app_full(
            vec![adapter.clone()],
            noop_listener(),
            terminals.clone(),
            None,
            None,
            Some(registry.clone()),
        )
    };

    let (status, body) = call(app(), "GET", "/api/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.get("defaultId").is_none(), "기본 프로젝트는 없다");
    assert_eq!(body["projects"].as_array().unwrap().len(), 1);

    let (status, body) = call(
        app(),
        "POST",
        "/api/projects",
        Some(json!({ "path": shop.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["id"], "shop");

    let (status, body) = call(
        app(),
        "POST",
        "/api/projects",
        Some(json!({ "path": fx.root.join("없음").to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("폴더가 없습니다"));

    let (status, _) = call(
        app(),
        "POST",
        "/api/sessions",
        Some(json!({ "adapterId": "test-terminal", "projectId": "ghost", "prompt": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = call(
        app(),
        "POST",
        "/api/sessions",
        Some(json!({ "adapterId": "test-terminal", "prompt": "첫 프로젝트로" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["projectId"], "fit", "고르지 않으면 목록의 첫 프로젝트");

    // fit를 켠 폴더도 다른 프로젝트처럼 뺄 수 있다.
    let (status, _) = call(app(), "DELETE", "/api/projects/fit", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(app(), "DELETE", "/api/projects/shop", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, body) = call(app(), "GET", "/api/projects", None).await;
    assert!(body["projects"].as_array().unwrap().is_empty());
    // 프로젝트가 하나도 없으면 안 고른 터미널 세션은 띄울 곳이 없다.
    let (status, body) = call(
        app(),
        "POST",
        "/api/sessions",
        Some(json!({ "adapterId": "test-terminal", "prompt": "갈 곳 없음" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn 권한_api로_프로젝트의_허락_명령을_보고_통째로_바꾼다() {
    let fx = Fixture::new();
    let registry = fx.registry();
    let terminals = TerminalRegistry::new();
    let adapter = terminal_adapter(&registry, terminals.clone());
    let app = || {
        build_app_full(
            vec![adapter.clone()],
            noop_listener(),
            terminals.clone(),
            None,
            None,
            Some(registry.clone()),
        )
    };
    let uri = "/api/projects/fit/permissions";

    let (status, body) = call(app(), "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "allowCommands": [] }));

    let (status, body) = call(
        app(),
        "PUT",
        uri,
        Some(json!({ "allowCommands": ["node", " npm run dev "] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({ "allowCommands": ["node", "npm run dev"] }));
    let (_, list) = call(app(), "GET", "/api/projects", None).await;
    assert_eq!(
        list["projects"][0]["allowCommands"],
        json!(["node", "npm run dev"]),
        "프로젝트 목록에도 실린다"
    );

    let (status, body) = call(
        app(),
        "PUT",
        uri,
        Some(json!({ "allowCommands": ["rm -rf build; echo"] })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["error"].as_str().unwrap().contains("`;`"), "{body}");

    let (status, _) = call(
        app(),
        "PUT",
        "/api/projects/ghost/permissions",
        Some(json!({ "allowCommands": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
