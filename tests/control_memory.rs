//! 공용 기억(M4) 테스트: 기억 카드 저장·검사, 통합 검색, 세션 시작 주입, `fit memory` 명령.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use fit::control::guard::{CommandVerdict, classify_command};
use fit::control::hooks::{HookRegistry, agy_hook_spec, claude_hook_settings, codex_hook_args};
use fit::control::journal::{JournalKind, ProjectJournal};
use fit::control::memory::{
    CONTEXT_BUDGET, CardInput, CliOutput, HookAddress, MAX_BODY, MAX_PROJECT_PROPOSALS,
    MAX_SESSION_PROPOSALS, MAX_SUMMARY, MemoryError, MemoryStore, ProposalStatus, context_text,
    memory_command, session_start_reply,
};
use fit::control::projects::ProjectRegistry;
use fit::control::search::{DocKind, SearchDoc, SearchIndex, SearchQuery};
use fit::control::terminal::TerminalRegistry;
use fit::control::web::build_app_full;
use fit::control::worktree::WorktreeManager;
use fit::harness::event::noop_listener;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn card(title: &str, summary: &str, tags: &[&str], body: &str) -> CardInput {
    CardInput {
        title: title.into(),
        summary: summary.into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        body: body.into(),
    }
}

#[test]
fn 카드를_만들면_마크다운_파일로_남고_다시_켜도_읽힌다() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    let made = store
        .create(
            "repo",
            card(
                " 커밋 \"규칙\" ",
                "경로를 하나씩 git add 한다.\n커밋 전에 테스트.",
                &["git", " commit ", "git"],
                "## 순서\n1. cargo fmt\n2. cargo test\n",
            ),
        )
        .unwrap();
    assert!(
        made.id.starts_with("m-") && made.id.len() == 10,
        "{}",
        made.id
    );
    assert_eq!(made.title, "커밋 \"규칙\"", "앞뒤 공백은 다듬는다");
    assert_eq!(
        made.tags,
        vec!["git", "commit"],
        "빈칸을 다듬고 겹친 태그는 하나로"
    );

    let file = dir
        .path()
        .join("memory")
        .join("repo")
        .join(format!("{}.md", made.id));
    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.starts_with("---\ntitle: \"커밋 \\\"규칙\\\"\"\n"),
        "{text}"
    );
    assert!(text.contains("\ntags: [\"git\",\"commit\"]\n"), "{text}");
    assert!(
        text.contains("\n---\n\n## 순서\n1. cargo fmt\n2. cargo test\n"),
        "{text}"
    );

    // FIT를 다시 켜면(새 저장소) 파일에서 그대로 읽는다.
    let reopened = MemoryStore::new(dir.path().join("memory"));
    let read = reopened.get("repo", &made.id).unwrap();
    assert_eq!(read.title, made.title);
    assert_eq!(read.summary, made.summary);
    assert_eq!(read.tags, made.tags);
    assert_eq!(read.body, made.body);
    assert_eq!(read.updated_at.timestamp(), made.updated_at.timestamp());

    // 사람이 직접 넣은 파일: 따옴표 없는 값, 머리말 없는 파일도 읽는다.
    fs::write(
        dir.path().join("memory").join("repo").join("deploy-notes.md"),
        "---\r\ntitle: 배포 메모\r\nsummary: 금요일에는 배포하지 않는다\r\ntags: [deploy, 'ops']\r\nupdated: 2020-01-01T00:00:00Z\r\n---\r\n본문\r\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("memory").join("repo").join("plain.md"),
        "# 머리말 없는 카드\n그냥 적은 글\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("memory").join("repo").join("bad name.md"),
        "x",
    )
    .unwrap();
    let list = reopened.list("repo");
    let ids: Vec<&str> = list.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids.len(),
        3,
        "카드 ID가 될 수 없는 파일 이름은 건너뛴다: {ids:?}"
    );
    assert_eq!(ids[2], "deploy-notes", "최근에 고친 것부터");
    let notes = &list[2];
    assert_eq!(notes.title, "배포 메모");
    assert_eq!(notes.summary, "금요일에는 배포하지 않는다");
    assert_eq!(notes.tags, vec!["deploy", "ops"]);
    assert_eq!(notes.body, "본문");
    let plain = reopened.get("repo", "plain").unwrap();
    assert_eq!(plain.title, "머리말 없는 카드");
    assert_eq!(plain.body, "# 머리말 없는 카드\n그냥 적은 글");

    // 고치기는 통째로 바꾸고, 지우면 파일도 없어진다.
    let changed = reopened
        .update("repo", &made.id, card("커밋 규칙", "", &[], ""))
        .unwrap();
    assert_eq!(changed.id, made.id);
    assert_eq!(
        reopened.get("repo", &made.id).unwrap().tags,
        Vec::<String>::new()
    );
    reopened.delete("repo", &made.id).unwrap();
    assert!(!file.exists());
    assert!(matches!(
        reopened.delete("repo", &made.id),
        Err(MemoryError::NotFound(_))
    ));
    assert!(matches!(
        reopened.update("repo", "m-none", card("x", "", &[], "")),
        Err(MemoryError::NotFound(_))
    ));
    assert!(matches!(
        reopened.get("repo", "../secret"),
        Err(MemoryError::NotFound(_))
    ));
    assert!(matches!(
        reopened.create("../x", card("x", "", &[], "")),
        Err(MemoryError::BadRequest(_))
    ));
}

#[test]
fn 요약이나_본문이_너무_길거나_비밀값이_섞이면_저장하지_않는다() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    let rejected = |input: CardInput| match store.create("repo", input) {
        Err(MemoryError::BadRequest(message)) => message,
        other => panic!("저장하면 안 된다: {other:?}"),
    };

    let message = rejected(card("t", &"가".repeat(MAX_SUMMARY + 1), &[], ""));
    assert!(message.contains("요약이 너무 길어요 (301자)"), "{message}");
    let message = rejected(card("t", "", &[], &"a".repeat(MAX_BODY + 1)));
    assert!(message.contains("본문이 너무 길어요"), "{message}");
    rejected(card("", "요약", &[], ""));
    rejected(card("두\n줄", "", &[], ""));
    rejected(card("t", "", &["a,b"], ""));
    let long_tag = "태".repeat(31);
    rejected(card("t", "", &[long_tag.as_str()], ""));

    let secrets = [
        "토큰은 ghp_abcdefghijklmnopqrstuvwxyz0123456789 이다",
        "키: sk-ant-api03-abcdefghijklmnopqrstuvwx",
        "AWS AKIAIOSFODNN7EXAMPLE 를 쓴다",
        "-----BEGIN OPENSSH PRIVATE KEY-----\nabc",
        "github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
    ];
    for secret in secrets {
        let message = rejected(card("t", "", &[], secret));
        assert!(message.contains("비밀값처럼 보이는 글"), "{message}");
        assert!(!message.contains(secret), "비밀값 자체는 되풀이하지 않는다");
    }
    let message = rejected(card("t", "AKIAIOSFODNN7EXAMPLE", &[], ""));
    assert!(message.contains("AWS"), "요약도 본다: {message}");
    assert!(
        !dir.path().join("memory").join("repo").exists()
            || fs::read_dir(dir.path().join("memory").join("repo"))
                .unwrap()
                .next()
                .is_none(),
        "거절한 카드는 파일을 남기지 않는다"
    );

    // 상한까지는 저장된다. 비밀값과 비슷하지만 아닌 글(짧은 sk-, task-)도 괜찮다.
    store
        .create(
            "repo",
            card(
                "t",
                &"가".repeat(MAX_SUMMARY),
                &[],
                &format!("task-runner sk-short {}", "a".repeat(MAX_BODY - 21)),
            ),
        )
        .unwrap();
}

fn index_with(docs: Vec<SearchDoc>) -> SearchIndex {
    let index = SearchIndex::new().unwrap();
    let mut by_kind: std::collections::HashMap<DocKind, Vec<SearchDoc>> = Default::default();
    for doc in docs {
        by_kind.entry(doc.kind).or_default().push(doc);
    }
    for (kind, docs) in by_kind {
        index.sync(kind, docs);
    }
    index
}

fn doc(id: &str, title: &str, body: &str) -> SearchDoc {
    SearchDoc {
        key: id.into(),
        kind: DocKind::Card,
        id: id.into(),
        project: Some("repo".into()),
        title: title.into(),
        body: body.into(),
        at: Utc::now(),
    }
}

fn find(index: &SearchIndex, text: &str) -> Vec<String> {
    index
        .search(&SearchQuery {
            text,
            project: None,
            kinds: &[],
            limit: 20,
        })
        .into_iter()
        .map(|hit| hit.id)
        .collect()
}

#[test]
fn 한글_조사가_붙은_말과_두_글자_검색어도_찾는다() {
    let index = index_with(vec![
        doc("login", "인증 규칙", "로그인을 할 때는 토큰을 확인한다."),
        doc("db", "DB 연결", "연결 문자열은 환경값에서 읽는다."),
        doc("other", "배포", "금요일 배포 금지 50% 이상"),
    ]);
    assert_eq!(
        find(&index, "로그인"),
        vec!["login"],
        "조사가 붙은 '로그인을'"
    );
    assert_eq!(find(&index, "토큰"), vec!["login"], "두 글자");
    assert_eq!(find(&index, "db"), vec!["db"], "대소문자 상관없이");
    assert_eq!(
        find(&index, "로그인 토큰"),
        vec!["login"],
        "모든 검색어가 들어 있어야"
    );
    assert!(find(&index, "로그인 배포").is_empty());
    assert_eq!(find(&index, "%"), vec!["other"], "% 는 글자 그대로");
    assert!(find(&index, "_").is_empty());
    assert!(find(&index, "   ").is_empty());

    // 두 글자 검색어만 있어도 제목에 든 것이 먼저.
    let index = index_with(vec![
        doc("body", "다른 일", "배포 순서를 적었다"),
        doc("title", "배포 메모", "순서"),
    ]);
    assert_eq!(find(&index, "배포"), vec!["title", "body"]);

    let hit = &index.search(&SearchQuery {
        text: "순서를",
        project: None,
        kinds: &[],
        limit: 5,
    })[0];
    assert_eq!(hit.snippet, "배포 순서를 적었다");
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn make_repo(path: &Path) {
    fs::create_dir_all(path).unwrap();
    git(path, &["init", "-q", "-b", "main"]);
    git(path, &["config", "user.name", "FIT 테스트"]);
    git(path, &["config", "user.email", "fit-test@localhost"]);
    fs::write(path.join("README.md"), "원본\n").unwrap();
    git(path, &["add", "-A"]);
    git(path, &["commit", "-q", "-m", "초기 커밋"]);
}

/// 저장소 `repo`·`shop` 두 프로젝트가 있는 FIT 데이터 폴더.
struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    data: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        make_repo(&root.join("repo"));
        make_repo(&root.join("shop"));
        let data = root.join("fit-data");
        Self {
            _dir: dir,
            root,
            data,
        }
    }

    /// FIT를 켠다 (같은 데이터 폴더면 껐다 켠 것과 같다).
    fn app(&self) -> axum::Router {
        self.app_with_hooks(None)
    }

    /// hook 수신처(세션 토큰)까지 연결해 켠다.
    fn app_with_hooks(&self, hooks: Option<Arc<HookRegistry>>) -> axum::Router {
        let manager = Arc::new(
            WorktreeManager::new(
                &self.root.join("repo"),
                &self.data.join("worktrees").join("repo"),
            )
            .unwrap(),
        );
        let projects = ProjectRegistry::new(
            manager,
            self.data.join("worktrees"),
            Some(self.data.join("projects.json")),
        );
        projects.add(&self.root.join("shop")).unwrap();
        build_app_full(
            Vec::new(),
            noop_listener(),
            TerminalRegistry::new(),
            None,
            hooks,
            Some(projects),
        )
    }
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_with(app, method, uri, &[], body).await
}

/// 헤더(hook 토큰, 출처)를 붙여 부른다.
async fn call_with(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let response = app
        .clone()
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
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

/// 쿼리 글자를 URL에 넣을 수 있게 (`%XX`).
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn search_ids(app: &axum::Router, query: &str) -> Vec<String> {
    let (status, body) = call(app, "GET", &format!("/api/search?{query}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn 카드를_고치거나_지우면_검색_결과도_따라간다() {
    let fx = Fixture::new();
    let app = fx.app();
    let (status, made) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "캐시 무효화", "summary": "키를 바꾸면 캐시를 지운다", "tags": ["cache"], "body": "본문" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_str().unwrap().to_string();
    assert_eq!(
        made["updatedAt"].as_str().map(|s| !s.is_empty()),
        Some(true)
    );

    let (status, list) = call(&app, "GET", "/api/projects/repo/memory", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["cards"][0]["id"], json!(id));
    assert_eq!(
        list["cards"][0]["summary"],
        json!("키를 바꾸면 캐시를 지운다")
    );
    assert!(
        list["cards"][0].get("body").is_none(),
        "목록에는 본문이 없다"
    );
    let (status, one) = call(
        &app,
        "GET",
        &format!("/api/projects/repo/memory/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["body"], json!("본문"));

    let q = |text: &str| format!("q={}&kind=CARD", encode(text));
    assert_eq!(search_ids(&app, &q("무효화")).await, vec![id.clone()]);

    let (status, changed) = call(
        &app,
        "PUT",
        &format!("/api/projects/repo/memory/{id}"),
        Some(json!({ "title": "세션 만료", "summary": "토큰은 30분" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert!(
        search_ids(&app, &q("무효화")).await.is_empty(),
        "옛 글로는 못 찾는다"
    );
    assert_eq!(search_ids(&app, &q("30분")).await, vec![id.clone()]);

    let (status, _) = call(
        &app,
        "DELETE",
        &format!("/api/projects/repo/memory/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(search_ids(&app, &q("만료")).await.is_empty());
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/projects/repo/memory/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // 길이·비밀값 규칙은 API에서도 400, 다른 출처는 403.
    let (status, body) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "t", "summary": "가".repeat(MAX_SUMMARY + 1) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "t", "body": "ghp_abcdefghijklmnopqrstuvwxyz0123456789" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/projects/repo/memory")
                .header("origin", "http://evil.example")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "title": "t" }).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let (status, _) = call(&app, "GET", "/api/search?q=", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = call(&app, "GET", "/api/search?q=abc&kind=FILE", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn 카드_세션_프로젝트_기록을_한_번에_찾고_관련도_순으로_보여_준다() {
    let fx = Fixture::new();
    // FIT 세션 기록 (저장해 둔 세션을 켤 때 불러온다)과 프로젝트 기록.
    let sessions = fx.data.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let session = json!({
        "id": "sess-mig00001", "title": "DB 작업", "adapterId": "claude-terminal",
        "projectId": "repo", "model": null, "prompt": "주문 테이블 마이그레이션 돌려 줘",
        "status": "DONE", "autonomyLevel": "ASSISTED", "notificationLevel": "ALL",
        "attentionReason": null, "finalMessage": "끝냈어요", "shouldNotify": false,
        "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z",
        "logs": [{ "eventType": "ToolExecuted", "summary": "cargo run --bin migrate", "isError": false, "timestamp": "2026-12-01T00:00:00Z" }]
    });
    fs::write(sessions.join("sess-mig00001.json"), session.to_string()).unwrap();
    ProjectJournal::new(fx.data.join("journal")).record(
        "repo",
        JournalKind::Blocked,
        "운영 DB 마이그레이션 명령은 막았어요",
        "sess-mig00002",
        "운영 반영",
    );
    let app = fx.app();
    let (status, made) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "마이그레이션 순서", "summary": "백업 먼저" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    for n in 0..4 {
        call(
            &app,
            "POST",
            "/api/projects/repo/memory",
            Some(json!({ "title": format!("상관없는 카드 {n}"), "body": "로그 보관 기간" })),
        )
        .await;
    }

    let (status, body) = call(
        &app,
        "GET",
        &format!("/api/search?q={}&project=repo", encode("마이그레이션")),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().unwrap();
    let kinds: Vec<&str> = results
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert_eq!(results.len(), 3, "{body}");
    assert_eq!(kinds[0], "CARD", "제목에 든 것이 먼저: {body}");
    assert_eq!(results[0]["id"], made["id"]);
    assert!(
        kinds.contains(&"SESSION") && kinds.contains(&"JOURNAL"),
        "{kinds:?}"
    );
    let session_hit = results.iter().find(|r| r["kind"] == "SESSION").unwrap();
    assert_eq!(session_hit["id"], json!("sess-mig00001"));
    assert_eq!(session_hit["title"], json!("DB 작업"));
    assert_eq!(session_hit["projectId"], json!("repo"));
    assert!(
        session_hit["snippet"]
            .as_str()
            .unwrap()
            .contains("마이그레이션")
    );
    let journal_hit = results.iter().find(|r| r["kind"] == "JOURNAL").unwrap();
    assert_eq!(
        journal_hit["id"],
        json!("sess-mig00002"),
        "그 일이 있었던 세션"
    );
    assert_eq!(journal_hit["title"], json!("안전장치가 막음: 운영 반영"));
    assert!(results[0]["score"].as_f64().unwrap() >= results[1]["score"].as_f64().unwrap());
    assert_eq!(body["terms"], json!(["마이그레이션"]));

    // 종류를 고르면 그 종류만.
    assert_eq!(
        search_ids(&app, &format!("q={}&kind=SESSION", encode("마이그레이션"))).await,
        vec!["sess-mig00001"]
    );
    assert_eq!(
        search_ids(
            &app,
            &format!("q={}&kind=SESSION&limit=5", encode("migrate"))
        )
        .await,
        vec!["sess-mig00001"],
        "세션 로그 요약도 찾는다"
    );
}

#[tokio::test]
async fn 다른_프로젝트_카드는_섞이지_않는다() {
    let fx = Fixture::new();
    let app = fx.app();
    let (_, repo_card) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "결제 모듈 규칙", "body": "repo 본문" })),
    )
    .await;
    let (_, shop_card) = call(
        &app,
        "POST",
        "/api/projects/shop/memory",
        Some(json!({ "title": "결제 화면 규칙", "body": "shop 본문" })),
    )
    .await;
    let repo_id = repo_card["id"].as_str().unwrap();
    let shop_id = shop_card["id"].as_str().unwrap();

    let (_, list) = call(&app, "GET", "/api/projects/shop/memory", None).await;
    assert_eq!(list["cards"].as_array().unwrap().len(), 1);
    assert_eq!(list["cards"][0]["id"], json!(shop_id));
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/projects/shop/memory/{repo_id}"),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "다른 프로젝트 카드는 그 프로젝트로만"
    );
    let (status, _) = call(&app, "GET", "/api/projects/none/memory", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    assert_eq!(
        search_ids(&app, &format!("q={}&project=shop", encode("결제"))).await,
        vec![shop_id.to_string()]
    );
    let mut both = search_ids(&app, &format!("q={}", encode("결제"))).await;
    both.sort();
    let mut expected = vec![repo_id.to_string(), shop_id.to_string()];
    expected.sort();
    assert_eq!(both, expected, "프로젝트를 안 고르면 모두");

    // 세션 시작 때 넣는 글도 그 프로젝트 카드만.
    let store = MemoryStore::new(fx.data.join("memory"));
    let reply = session_start_reply(&store, "shop", Path::new("C:/fit/fit.exe"), false);
    let context: Value = serde_json::from_str(&reply).unwrap();
    let text = context["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(text.contains(shop_id) && !text.contains(repo_id), "{text}");
}

#[tokio::test]
async fn 껐다_켜거나_카드_파일을_직접_고쳐도_검색이_원본을_따라간다() {
    let fx = Fixture::new();
    let app = fx.app();
    let (_, made) = call(
        &app,
        "POST",
        "/api/projects/repo/memory",
        Some(json!({ "title": "릴리스 체크리스트", "body": "태그를 먼저 만든다" })),
    )
    .await;
    let id = made["id"].as_str().unwrap().to_string();
    let q = |text: &str| format!("q={}", encode(text));
    assert_eq!(search_ids(&app, &q("체크리스트")).await, vec![id.clone()]);
    drop(app);

    // 다시 켜면 색인은 비어 있지만 원본(카드 파일)에서 다시 만든다.
    let app = fx.app();
    assert_eq!(search_ids(&app, &q("체크리스트")).await, vec![id.clone()]);

    // 사람이 파일을 직접 고치거나 지워도 다음 검색에 반영된다.
    let file = fx.data.join("memory").join("repo").join(format!("{id}.md"));
    let text = fs::read_to_string(&file)
        .unwrap()
        .replace("체크리스트", "점검표");
    fs::write(&file, text).unwrap();
    assert!(search_ids(&app, &q("체크리스트")).await.is_empty());
    assert_eq!(search_ids(&app, &q("점검표")).await, vec![id.clone()]);
    fs::remove_file(&file).unwrap();
    assert!(search_ids(&app, &q("점검표")).await.is_empty());
}

#[test]
fn 세션을_시작하면_그_프로젝트_카드_요약만_글자_예산_안에서_넣는다() {
    // CLI마다 세션 시작 hook이 프로젝트를 알고 `fit memory context`(agy는 `agy-hook`)를 부른다.
    let exe = Path::new("C:/tools/fit.exe");
    let settings = claude_hook_settings(
        exe,
        "http://h/api/hooks/s1",
        "t",
        Path::new("C:/wt"),
        Some("repo"),
        false,
    );
    let start = &settings["hooks"]["SessionStart"][0];
    assert_eq!(
        start["matcher"],
        json!("startup|clear|compact"),
        "이어 가기는 이미 대화에 들어 있다"
    );
    assert_eq!(start["hooks"][0]["command"], json!("C:/tools/fit.exe"));
    assert_eq!(
        start["hooks"][0]["args"],
        json!(["memory", "context", "--project", "repo"])
    );
    let without = claude_hook_settings(
        exe,
        "http://h/api/hooks/s1",
        "t",
        Path::new("C:/wt"),
        None,
        false,
    );
    assert!(without["hooks"].get("SessionStart").is_none());
    let codex = codex_hook_args(
        exe,
        "http://h/api/hooks/s1",
        "t",
        Path::new("C:/wt"),
        Some("repo"),
        false,
    );
    let start = codex
        .iter()
        .find(|a| a.starts_with("hooks.SessionStart="))
        .expect("codex SessionStart hook");
    assert!(
        start.contains("memory") && start.contains("repo"),
        "{start}"
    );
    assert!(agy_hook_spec(exe)["SessionStart"][0]["command"].is_string());

    // 카드 40개 (요약 250자씩): 최근 것부터 예산 안에서만, 넘치면 개수만 알린다.
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    for n in 0..40 {
        let file = dir.path().join("memory").join("repo");
        fs::create_dir_all(&file).unwrap();
        fs::write(
            file.join(format!("card-{n:02}.md")),
            format!(
                "---\ntitle: \"카드 {n:02}\"\nsummary: \"{}\"\nupdated: 2026-12-01T00:{n:02}:00Z\n---\n본문-비밀-{n:02}\n",
                "요".repeat(250)
            ),
        )
        .unwrap();
    }
    let cards = store.list("repo");
    let text = context_text("repo", &cards, exe);
    assert!(
        text.chars().count() <= CONTEXT_BUDGET,
        "{}",
        text.chars().count()
    );
    assert!(
        text.starts_with("[FIT 프로젝트 기억 — 프로젝트 \"repo\", 카드 40개]"),
        "{text}"
    );
    assert!(
        text.contains("- card-39: 카드 39 — 요요"),
        "최근 것부터: {text}"
    );
    assert!(!text.contains("card-00"), "예산을 넘는 카드는 빼고");
    assert!(text.contains("개 더 있어요"), "{text}");
    assert!(!text.contains("본문-비밀"), "본문은 넣지 않는다");
    assert!(
        text.contains("\"C:/tools/fit.exe\" memory read <카드ID> --project repo"),
        "{text}"
    );
    assert!(
        text.contains("\"C:/tools/fit.exe\" memory propose --title"),
        "제안 방법도 예산 안에: {text}"
    );

    // hook 답: claude·codex는 additionalContext, agy는 injectSteps. ASCII만 써서 인코딩과 상관없다.
    let claude = session_start_reply(&store, "repo", exe, false);
    assert!(claude.is_ascii());
    let claude: Value = serde_json::from_str(&claude).unwrap();
    assert_eq!(
        claude["hookSpecificOutput"]["hookEventName"],
        json!("SessionStart")
    );
    assert_eq!(
        claude["hookSpecificOutput"]["additionalContext"],
        json!(text)
    );
    let agy: Value = serde_json::from_str(&session_start_reply(&store, "repo", exe, true)).unwrap();
    assert_eq!(
        agy["injectSteps"][0]["systemMessage"]["systemMessage"],
        json!(text)
    );

    // `fit memory context`가 hook 답을 그대로 쓴다. 프로젝트를 모르면 아무것도 안 쓰고 정상 종료.
    let data = dir.path();
    let out = memory_command(
        &args(&["context", "--project", "repo"]),
        data,
        data,
        exe,
        None,
    );
    assert_eq!(out.code, 0);
    assert_eq!(serde_json::from_str::<Value>(&out.stdout).unwrap(), claude);
    let out = memory_command(&args(&["context"]), data, data, exe, None);
    assert_eq!((out.code, out.stdout.as_str()), (0, ""));
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| a.to_string()).collect()
}

#[test]
fn fit_memory_read는_지금_폴더의_프로젝트_카드_원문_한_건만_보여_준다() {
    let dir = TempDir::new().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let data = root.join("fit-data");
    for name in ["repo", "shop"] {
        fs::create_dir_all(root.join(name).join("src")).unwrap();
    }
    fs::create_dir_all(&data).unwrap();
    fs::write(
        data.join("projects.json"),
        json!({ "projects": [{ "path": root.join("repo") }, { "path": root.join("shop") }] })
            .to_string(),
    )
    .unwrap();
    let store = MemoryStore::new(data.join("memory"));
    let mine = store
        .create(
            "repo",
            card(
                "빌드 규칙",
                "release로 빌드",
                &["build"],
                "cargo build --release 를 쓴다",
            ),
        )
        .unwrap();
    let other = store
        .create("shop", card("가게 규칙", "", &[], "shop 원문"))
        .unwrap();
    let exe = std::env::current_exe().unwrap();

    // 원본 폴더 아래 어디서든, FIT 작업 폴더에서도 그 프로젝트 카드를 읽는다.
    for cwd in [
        root.join("repo").join("src"),
        data.join("worktrees").join("repo").join("sess-1234"),
    ] {
        let out = memory_command(&args(&["read", &mine.id]), &data, &cwd, &exe, None);
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(out.stdout.starts_with("# 빌드 규칙\n"), "{}", out.stdout);
        assert!(out.stdout.contains("요약: release로 빌드"));
        assert!(out.stdout.contains("태그: build"));
        assert!(out.stdout.contains("cargo build --release 를 쓴다"));
        assert!(!out.stdout.contains("shop 원문"), "한 건만");
    }
    // 다른 프로젝트 카드는 그 폴더에서 못 읽는다. `--project`로 고르면 읽는다.
    let out = memory_command(
        &args(&["read", &other.id]),
        &data,
        &root.join("repo"),
        &exe,
        None,
    );
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("찾을 수 없어요"), "{}", out.stderr);
    let out = memory_command(
        &args(&["read", &other.id, "--project", "shop"]),
        &data,
        &root.join("repo"),
        &exe,
        None,
    );
    assert!(out.stdout.contains("shop 원문"));
    // 어느 프로젝트도 아닌 폴더는 `--project`를 붙이라고 한다.
    let out = memory_command(&args(&["read", &mine.id]), &data, &root, &exe, None);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("--project"), "{}", out.stderr);
    let out = memory_command(&args(&["read"]), &data, &root.join("repo"), &exe, None);
    assert!(out.stderr.contains("사용법"), "{}", out.stderr);

    // 찾기도 그 프로젝트 카드만.
    let out = memory_command(
        &args(&["search", "규칙"]),
        &data,
        &root.join("repo"),
        &exe,
        None,
    );
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        out.stdout.contains(&mine.id) && !out.stdout.contains(&other.id),
        "{}",
        out.stdout
    );
    let out = memory_command(
        &args(&["search", "없는말"]),
        &data,
        &root.join("repo"),
        &exe,
        None,
    );
    assert!(
        out.stdout.contains("맞는 기억 카드가 없어요"),
        "{}",
        out.stdout
    );

    // 안전장치: 진짜 FIT 실행 파일의 memory read·search만 읽기로 보고 자동 허락한다.
    let exe_text = exe.to_string_lossy().replace('\\', "/");
    for command in [
        format!("\"{exe_text}\" memory read {} --project repo", mine.id),
        format!("& \"{}\" memory search \"빌드 규칙\"", exe.display()),
    ] {
        assert_eq!(
            classify_command(&command),
            CommandVerdict::Allow,
            "{command}"
        );
    }
    for command in [
        format!("\"{exe_text}\" memory delete {}", mine.id),
        format!("\"{exe_text}\" --server"),
        "./fit memory read m-1".to_string(),
        "C:/somewhere/fit.exe memory read m-1".to_string(),
    ] {
        assert!(
            matches!(classify_command(&command), CommandVerdict::Ask(_)),
            "{command}"
        );
    }
}

// ---- 4-3: 에이전트 카드 제안 + 사람 승인 (ADR-0008) ----

const TOKEN_HEADER: &str = "x-fit-hook-token";

/// 저장해 둔 FIT 세션 (FIT를 켤 때 불러온다). 제안의 프로젝트는 이 세션의 프로젝트로 정해진다.
fn save_session(data: &Path, id: &str, project: &str) {
    let sessions = data.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let session = json!({
        "id": id, "title": "제안 세션", "adapterId": "claude-terminal",
        "projectId": project, "model": null, "prompt": "일해 줘",
        "status": "UNREAD", "autonomyLevel": "ASSISTED", "notificationLevel": "ALL",
        "attentionReason": null, "finalMessage": null, "shouldNotify": false,
        "createdAt": "2026-12-01T00:00:00Z", "updatedAt": "2026-12-01T00:00:00Z", "logs": []
    });
    fs::write(sessions.join(format!("{id}.json")), session.to_string()).unwrap();
}

/// 세션 하나를 저장하고 hook 토큰을 받아 FIT를 켠다.
fn app_with_session(fx: &Fixture, id: &str, project: &str) -> (axum::Router, String) {
    save_session(&fx.data, id, project);
    let hooks = HookRegistry::new(fx.data.join("hooks"));
    let token = hooks.register(id, fit::harness::event::noop_listener());
    (fx.app_with_hooks(Some(hooks)), token)
}

#[tokio::test]
async fn 제안한_카드는_남기기_전에는_카드_목록_검색_시작_요약에_안_나온다() {
    let fx = Fixture::new();
    let (app, token) = app_with_session(&fx, "sess-prop0001", "repo");

    let (status, reply) = call_with(
        &app,
        "POST",
        "/api/hooks/sess-prop0001/memory",
        &[(TOKEN_HEADER, &token)],
        Some(json!({
            "title": "배포는 금요일 금지", "summary": "금요일 배포는 롤백이 어렵다",
            "tags": ["deploy"], "body": "노을-제안-본문"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    let id = reply["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("p-") && id.len() == 10, "{id}");
    assert_eq!(reply["projectId"], json!("repo"));
    assert!(
        reply["message"].as_str().unwrap().contains("남기기"),
        "{reply}"
    );
    assert!(
        fx.data
            .join("memory")
            .join("repo")
            .join("proposals")
            .join(format!("{id}.md"))
            .is_file()
    );

    // 사람이 보는 제안 목록에는 있다.
    let (status, list) = call(&app, "GET", "/api/projects/repo/memory/proposals", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let proposal = &list["proposals"][0];
    assert_eq!(proposal["id"], json!(id));
    assert_eq!(proposal["status"], json!("PENDING"));
    assert_eq!(proposal["sessionId"], json!("sess-prop0001"));
    assert_eq!(proposal["agent"], json!("claude-terminal"));
    assert_eq!(proposal["body"], json!("노을-제안-본문"));

    // 카드 목록·검색·다른 세션의 시작 요약에는 없다.
    let (_, cards) = call(&app, "GET", "/api/projects/repo/memory", None).await;
    assert_eq!(cards["cards"], json!([]));
    assert!(
        search_ids(&app, &format!("q={}&kind=CARD", encode("노을-제안")))
            .await
            .is_empty()
    );
    let store = MemoryStore::new(fx.data.join("memory"));
    let start = context_text("repo", &store.list("repo"), Path::new("fit.exe"));
    assert!(!start.contains("배포는 금요일"), "{start}");
    // 카드 API로는 제안을 읽지 못한다 (제안은 카드가 아니다).
    let (status, _) = call(
        &app,
        "GET",
        &format!("/api/projects/repo/memory/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn 남기기를_누르면_사람이_고친_내용으로_카드가_되고_제안은_사라진다() {
    let fx = Fixture::new();
    let app = fx.app();
    let store = MemoryStore::new(fx.data.join("memory"));
    let first = store
        .propose(
            "repo",
            card("빌드 규칙", "releas로 빌드", &["build"], "오타 있는 본문"),
            "sess-a",
            "agy-terminal",
        )
        .unwrap();
    let second = store
        .propose(
            "repo",
            card("테스트 규칙", "cargo test 먼저", &[], ""),
            "sess-a",
            "agy-terminal",
        )
        .unwrap();

    // 사람이 고쳐서 남긴다.
    let (status, made) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/keep", first.id),
        Some(json!({ "title": "빌드 규칙", "summary": "release로 빌드", "tags": ["build"], "body": "고친 본문" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let card_id = made["id"].as_str().unwrap().to_string();
    assert!(card_id.starts_with("m-"), "{card_id}");
    assert_eq!(made["summary"], json!("release로 빌드"));
    assert_eq!(made["body"], json!("고친 본문"));
    // 고친 내용 없이 남기면 제안 그대로.
    let (status, kept) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/keep", second.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{kept}");
    assert_eq!(kept["summary"], json!("cargo test 먼저"));

    // 제안은 사라지고, 카드로서 목록·검색·시작 요약에 나온다.
    let (_, list) = call(&app, "GET", "/api/projects/repo/memory/proposals", None).await;
    assert_eq!(list["proposals"], json!([]));
    let (status, saved) = call(
        &app,
        "GET",
        &format!("/api/projects/repo/memory/{card_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved["body"], json!("고친 본문"));
    assert_eq!(
        search_ids(&app, &format!("q={}&kind=CARD", encode("고친 본문"))).await,
        vec![card_id.clone()]
    );
    let start = context_text("repo", &store.list("repo"), Path::new("fit.exe"));
    assert!(start.contains(&format!("{card_id}: 빌드 규칙")), "{start}");

    // 없는 제안·고친 내용이 규칙을 어기면 남기지 않는다. 다른 사이트에서 부르면 403.
    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/keep", first.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let third = store
        .propose(
            "repo",
            card("세 번째", "", &[], ""),
            "sess-a",
            "agy-terminal",
        )
        .unwrap();
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/keep", third.id),
        Some(json!({ "title": "세 번째", "summary": "요".repeat(MAX_SUMMARY + 1) })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        store.proposals("repo").len(),
        1,
        "거절된 남기기는 제안을 그대로 둔다"
    );
    let (status, _) = call_with(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/keep", third.id),
        &[("origin", "https://evil.example")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn 거절하면_지워지고_나중에를_누르면_보류로_남는다() {
    let fx = Fixture::new();
    let app = fx.app();
    let store = MemoryStore::new(fx.data.join("memory"));
    let refused = store
        .propose(
            "repo",
            card("거절할 제안", "", &[], ""),
            "sess-a",
            "claude-terminal",
        )
        .unwrap();
    let deferred = store
        .propose(
            "repo",
            card("보류할 제안", "", &[], ""),
            "sess-a",
            "claude-terminal",
        )
        .unwrap();

    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/refuse", refused.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/defer", deferred.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], json!("DEFERRED"));

    // FIT를 다시 켜도(새 저장소) 보류는 보류로 남고, 거절한 것은 없다. 카드도 생기지 않았다.
    let reopened = MemoryStore::new(fx.data.join("memory"));
    let left = reopened.proposals("repo");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, deferred.id);
    assert_eq!(left[0].status, ProposalStatus::Deferred);
    assert!(reopened.list("repo").is_empty());

    let (status, _) = call(
        &app,
        "POST",
        &format!("/api/projects/repo/memory/proposals/{}/refuse", refused.id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(
        &app,
        "POST",
        &format!(
            "/api/projects/repo/memory/proposals/{}/approve",
            deferred.id
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "keep·refuse·defer만");
}

#[test]
fn 제안도_길이_비밀값_규칙으로_거르고_같은_제목의_카드나_제안이_있으면_받지_않는다() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    let rejected =
        |input: CardInput| match store.propose("repo", input, "sess-a", "claude-terminal") {
            Err(MemoryError::BadRequest(message)) => message,
            other => panic!("받으면 안 된다: {other:?}"),
        };

    let long = rejected(card("긴 요약", &"요".repeat(MAX_SUMMARY + 1), &[], ""));
    assert!(long.contains("요약이 너무 길어요"), "{long}");
    let secret = rejected(card(
        "토큰 메모",
        "",
        &[],
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
    ));
    assert!(secret.contains("GitHub 토큰"), "{secret}");
    assert!(!secret.contains("ghp_abc"), "값은 되풀이하지 않는다");

    let made = store
        .create("repo", card("커밋 규칙", "", &[], ""))
        .unwrap();
    let same_card = rejected(card("  커밋   규칙 ", "", &[], ""));
    assert!(same_card.contains(&made.id), "{same_card}");
    let waiting = store
        .propose(
            "repo",
            card("Build Rule", "", &[], ""),
            "sess-a",
            "claude-terminal",
        )
        .unwrap();
    let same_proposal = rejected(card("build rule", "", &[], ""));
    assert!(same_proposal.contains(&waiting.id), "{same_proposal}");

    // 걸러진 제안은 파일로 남지 않는다. 다른 프로젝트에는 같은 제목도 된다.
    assert_eq!(store.proposals("repo").len(), 1);
    assert!(
        store
            .propose(
                "shop",
                card("커밋 규칙", "", &[], ""),
                "sess-b",
                "claude-terminal"
            )
            .is_ok()
    );
}

#[test]
fn 세션_하나는_5개_프로젝트는_쌓인_제안_20개까지만_받는다() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    let propose = |session: &str, n: usize| {
        store.propose(
            "repo",
            card(&format!("{session} 제안 {n}"), "", &[], ""),
            session,
            "claude-terminal",
        )
    };
    let mine: Vec<_> = (0..MAX_SESSION_PROPOSALS)
        .map(|n| propose("sess-a", n).unwrap())
        .collect();
    let Err(MemoryError::BadRequest(message)) = propose("sess-a", 99) else {
        panic!("세션 하나는 {MAX_SESSION_PROPOSALS}개까지");
    };
    assert!(message.contains("사람이 확인한 뒤에"), "{message}");
    // 사람이 하나를 정리하면 다시 받는다 (보류는 쌓인 것으로 센다).
    store.defer_proposal("repo", &mine[0].id).unwrap();
    assert!(propose("sess-a", 99).is_err(), "보류도 센다");
    store.refuse_proposal("repo", &mine[1].id).unwrap();
    assert!(propose("sess-a", 100).is_ok());

    // 여러 세션이 쌓아도 프로젝트에는 20개까지.
    let mut n = 0;
    while store.proposals("repo").len() < MAX_PROJECT_PROPOSALS {
        let session = format!("sess-{}", n / MAX_SESSION_PROPOSALS + 100);
        propose(&session, n).unwrap();
        n += 1;
    }
    let Err(MemoryError::BadRequest(message)) = propose("sess-new", 0) else {
        panic!("프로젝트는 {MAX_PROJECT_PROPOSALS}개까지");
    };
    assert!(message.contains("정리한 뒤에"), "{message}");
}

#[tokio::test]
async fn 토큰이_틀리거나_브라우저에서_보낸_제안은_받지_않고_프로젝트는_세션이_정한다() {
    let fx = Fixture::new();
    let (app, token) = app_with_session(&fx, "sess-shop0001", "shop");
    let uri = "/api/hooks/sess-shop0001/memory";
    let body = || Some(json!({ "title": "가게 규칙", "project": "repo" }));

    let (status, _) = call_with(&app, "POST", uri, &[(TOKEN_HEADER, "wrong-token")], body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call_with(&app, "POST", uri, &[], body()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "토큰이 없으면");
    let (status, _) = call_with(
        &app,
        "POST",
        uri,
        &[(TOKEN_HEADER, &token), ("origin", "http://127.0.0.1:8080")],
        body(),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "브라우저(출처가 있는 요청)는 FIT 화면이라도 안 된다"
    );
    let (status, _) = call_with(
        &app,
        "POST",
        "/api/hooks/sess-none0001/memory",
        &[(TOKEN_HEADER, &token)],
        body(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "등록된 세션이 아니면");
    let store = MemoryStore::new(fx.data.join("memory"));
    assert!(store.proposals("shop").is_empty() && store.proposals("repo").is_empty());

    // 몸에 다른 프로젝트를 적어도 세션의 프로젝트로 간다.
    let (status, reply) = call_with(&app, "POST", uri, &[(TOKEN_HEADER, &token)], body()).await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["projectId"], json!("shop"));
    assert_eq!(store.proposals("shop").len(), 1);
    assert!(store.proposals("repo").is_empty());
    // 규칙에 걸리면 에이전트가 읽을 이유와 함께 400.
    let (status, reply) = call_with(
        &app,
        "POST",
        uri,
        &[(TOKEN_HEADER, &token)],
        Some(json!({ "title": "가게 규칙" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("같은 제목의 제안"),
        "{reply}"
    );
}

#[tokio::test]
async fn 제안하면_그_세션_기록에_한_줄이_남는다() {
    let fx = Fixture::new();
    let (app, token) = app_with_session(&fx, "sess-log00001", "repo");
    let (_, before) = call(&app, "GET", "/api/sessions/sess-log00001", None).await;

    let (status, reply) = call_with(
        &app,
        "POST",
        "/api/hooks/sess-log00001/memory",
        &[(TOKEN_HEADER, &token)],
        Some(json!({ "title": "로그는 30일 보관" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let (status, session) = call(&app, "GET", "/api/sessions/sess-log00001", None).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let last = session["logs"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(last["eventType"], json!("MemoryProposed"));
    let summary = last["summary"].as_str().unwrap();
    assert!(
        summary.contains("로그는 30일 보관") && summary.contains(reply["id"].as_str().unwrap()),
        "{summary}"
    );
    assert_eq!(session["status"], before["status"], "상태는 그대로");
}

/// `fit memory propose`를 블로킹 스레드에서 돌린다 (FIT 서버는 같은 런타임에서 돈다).
async fn propose_cli(list: &[&str], hook: Option<HookAddress>) -> CliOutput {
    let args = args(list);
    tokio::task::spawn_blocking(move || {
        memory_command(
            &args,
            Path::new("."),
            Path::new("."),
            Path::new("fit.exe"),
            hook.as_ref(),
        )
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn fit_memory_propose는_세션_환경값으로_보내고_세션_밖에서는_안내만_한다() {
    let fx = Fixture::new();
    let (app, token) = app_with_session(&fx, "sess-cli00001", "repo");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let hook = HookAddress {
        url: format!("http://{address}/api/hooks/sess-cli00001"),
        token: token.clone(),
    };

    let out = propose_cli(
        &[
            "propose",
            "--title",
            "빌드는 release로",
            "--summary",
            "debug는 느리다",
            "--tags",
            "build, release",
            "--body",
            "줄 하나\n줄 둘 \"따옴표\"",
        ],
        Some(hook.clone()),
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.starts_with("제안했어요 (p-"), "{}", out.stdout);
    let store = MemoryStore::new(fx.data.join("memory"));
    let saved = &store.proposals("repo")[0];
    assert_eq!(saved.title, "빌드는 release로");
    assert_eq!(saved.tags, vec!["build", "release"]);
    assert_eq!(saved.body, "줄 하나\n줄 둘 \"따옴표\"");
    assert_eq!(saved.session_id, "sess-cli00001");

    // FIT가 거절하면 그 이유를 보여 주고 1로 끝난다.
    let out = propose_cli(
        &["propose", "--title", "키", "--body", "AKIAABCDEFGHIJKLMNOP"],
        Some(hook.clone()),
    )
    .await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("제안하지 못했어요") && out.stderr.contains("AWS"),
        "{}",
        out.stderr
    );
    let wrong = HookAddress {
        token: "wrong-token".into(),
        ..hook.clone()
    };
    let out = propose_cli(&["propose", "--title", "아무거나"], Some(wrong)).await;
    assert!(out.stderr.contains("토큰"), "{}", out.stderr);
    // 제목이 없거나 모르는 인자면 사용법.
    let out = propose_cli(&["propose", "--summary", "제목 없음"], Some(hook.clone())).await;
    assert!(out.stderr.contains("--title"), "{}", out.stderr);
    let out = propose_cli(&["propose", "--title", "x", "--what", "y"], Some(hook)).await;
    assert!(out.stderr.contains("사용법"), "{}", out.stderr);

    // FIT 세션 밖(환경값 없음): 안내만 하고 아무것도 보내지 않는다.
    let out = propose_cli(&["propose", "--title", "밖에서"], None).await;
    assert_eq!(out.code, 1);
    assert!(
        out.stderr.contains("FIT가 띄운 세션 안에서만"),
        "{}",
        out.stderr
    );
    assert_eq!(store.proposals("repo").len(), 1);

    // 안전장치: 진짜 FIT 실행 파일의 memory propose는 자동 허락 (따옴표 안의 `;`·`&`·`|`는 글자다).
    let exe = std::env::current_exe().unwrap();
    let exe_text = exe.to_string_lossy().replace('\\', "/");
    for command in [
        format!(
            "\"{exe_text}\" memory propose --title \"빌드 규칙\" --summary \"fmt; clippy & test\" --body \"a | b\""
        ),
        format!("& \"{}\" memory propose --title \"규칙\"", exe.display()),
    ] {
        assert_eq!(
            classify_command(&command),
            CommandVerdict::Allow,
            "{command}"
        );
    }
    assert!(matches!(
        classify_command("C:/elsewhere/fit.exe memory propose --title x"),
        CommandVerdict::Ask(_)
    ));
}

#[test]
fn 카드가_없어도_시작_안내에_제안_방법이_들어간다() {
    let dir = TempDir::new().unwrap();
    let store = MemoryStore::new(dir.path().join("memory"));
    let exe = Path::new("C:/tools/fit.exe");
    let reply: Value =
        serde_json::from_str(&session_start_reply(&store, "repo", exe, false)).unwrap();
    let text = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        text.starts_with("[FIT 프로젝트 기억 — 프로젝트 \"repo\", 카드 0개]"),
        "{text}"
    );
    assert!(
        text.contains("\"C:/tools/fit.exe\" memory propose --title \"<제목>\""),
        "{text}"
    );
    assert!(text.contains("사람이 승인해야"), "{text}");
    assert!(
        !text.contains("memory read"),
        "읽을 카드가 없으면 읽기 안내는 뺀다"
    );
    assert!(text.chars().count() < 400, "짧게: {}", text.chars().count());
    let agy: Value = serde_json::from_str(&session_start_reply(&store, "repo", exe, true)).unwrap();
    assert_eq!(
        agy["injectSteps"][0]["systemMessage"]["systemMessage"],
        json!(text)
    );
}

#[tokio::test]
async fn agy는_sandbox가_localhost를_막아서_hook이_제안을_대신_보내고_명령은_결과만_보여_준다() {
    use std::io::Write;
    use std::process::Stdio;

    let fx = Fixture::new();
    let (app, token) = app_with_session(&fx, "sess-agy00001", "repo");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    // agy가 돌리려는 명령: hook을 돌리는 그 FIT 실행 파일의 `memory propose` (PowerShell 호출 연산자 `&`).
    let fit_bin = env!("CARGO_BIN_EXE_fit").replace('\\', "/");
    let workspace = fx.root.join("repo").to_string_lossy().into_owned();
    let run = |command: String| {
        let (url, token, workspace) = (
            format!("http://{address}/api/hooks/sess-agy00001"),
            token.clone(),
            workspace.clone(),
        );
        let payload = json!({
            "hookEventName": "PreToolUse",
            "cwd": workspace,
            "toolCall": { "name": "run_command", "args": { "CommandLine": command } }
        });
        tokio::task::spawn_blocking(move || {
            let mut child = Command::new(env!("CARGO_BIN_EXE_fit"))
                .arg("agy-hook")
                .env("FIT_HOOK_URL", url)
                .env("FIT_HOOK_TOKEN", token)
                .env("FIT_WORKSPACE", workspace)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.to_string().as_bytes())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            serde_json::from_slice::<Value>(&output.stdout).unwrap()
        })
    };

    let reply = run(format!(
        "& \"{fit_bin}\" memory propose --title \"에이전트 규칙\" --summary \"hook이 대신 보낸다\""
    ))
    .await
    .unwrap();
    assert_eq!(reply["decision"], json!("allow"), "{reply}");
    let replaced = reply["overwrite"]["CommandLine"].as_str().unwrap();
    assert!(
        replaced.starts_with("& \"") && replaced.contains("\" memory propose --reply "),
        "{replaced}"
    );
    let store = MemoryStore::new(fx.data.join("memory"));
    let saved = store.proposals("repo");
    assert_eq!(saved.len(), 1, "hook이 sandbox 밖에서 이미 보냈다");
    assert_eq!(saved[0].title, "에이전트 규칙");
    assert_eq!(saved[0].session_id, "sess-agy00001");

    // 바뀐 명령(sandbox 안에서 돈다)은 FIT에 다시 보내지 않고 결과만 보여 준다.
    let hex = replaced.rsplit(' ').next().unwrap().to_string();
    let output = Command::new(env!("CARGO_BIN_EXE_fit"))
        .args(["memory", "propose", "--reply", &hex])
        .env_remove("FIT_HOOK_URL")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with(&format!("제안했어요 ({}", saved[0].id)),
        "{stdout}"
    );
    assert_eq!(store.proposals("repo").len(), 1);

    // 규칙에 걸린 제안은 거절 이유를 보여 주고 1로 끝나게 바꾼다.
    let reply = run(format!(
        "& \"{fit_bin}\" memory propose --title \"에이전트 규칙\""
    ))
    .await
    .unwrap();
    let replaced = reply["overwrite"]["CommandLine"].as_str().unwrap();
    let hex = replaced.rsplit(' ').next().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fit"))
        .args(["memory", "propose", "--reply", hex])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("같은 제목의 제안"),
        "{output:?}"
    );

    // 다른 명령을 이어 붙였거나 다른 실행 파일이면 대신 보내지 않는다 (평소 안전장치 판단).
    let reply = run(format!(
        "& \"{fit_bin}\" memory propose --title \"이어 붙인 것\"; Remove-Item a.txt"
    ))
    .await
    .unwrap();
    assert!(reply.get("overwrite").is_none(), "{reply}");
    let reply = run("& \"C:/elsewhere/fit.exe\" memory propose --title \"가짜\"".to_string())
        .await
        .unwrap();
    assert!(reply.get("overwrite").is_none(), "{reply}");
    assert_eq!(store.proposals("repo").len(), 1);
}
