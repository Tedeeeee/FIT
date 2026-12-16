//! 공용 기억(M4) 테스트: 기억 카드 저장·검사, 통합 검색, 세션 시작 주입, `fit memory` 명령.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::Utc;
use fit::control::guard::{CommandVerdict, classify_command};
use fit::control::hooks::{agy_hook_spec, claude_hook_settings, codex_hook_args};
use fit::control::journal::{JournalKind, ProjectJournal};
use fit::control::memory::{
    CONTEXT_BUDGET, CardInput, MAX_BODY, MAX_SUMMARY, MemoryError, MemoryStore, context_text,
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
            None,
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
    let mut request = Request::builder().method(method).uri(uri);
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
    let reply = session_start_reply(&store, "shop", Path::new("C:/fit/fit.exe"), false).unwrap();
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
    let without = claude_hook_settings(exe, "http://h/api/hooks/s1", "t", Path::new("C:/wt"), None);
    assert!(without["hooks"].get("SessionStart").is_none());
    let codex = codex_hook_args(
        exe,
        "http://h/api/hooks/s1",
        "t",
        Path::new("C:/wt"),
        Some("repo"),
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
    assert_eq!(
        session_start_reply(&store, "repo", exe, false),
        None,
        "카드가 없으면 아무것도 넣지 않는다"
    );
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
    let text = context_text("repo", &cards, exe).unwrap();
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

    // hook 답: claude·codex는 additionalContext, agy는 injectSteps. ASCII만 써서 인코딩과 상관없다.
    let claude = session_start_reply(&store, "repo", exe, false).unwrap();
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
    let agy: Value =
        serde_json::from_str(&session_start_reply(&store, "repo", exe, true).unwrap()).unwrap();
    assert_eq!(
        agy["injectSteps"][0]["systemMessage"]["systemMessage"],
        json!(text)
    );

    // `fit memory context`가 hook 답을 그대로 쓴다. 카드가 없는 프로젝트는 아무것도 안 쓰고 정상 종료.
    let data = dir.path();
    let out = memory_command(&args(&["context", "--project", "repo"]), data, data, exe);
    assert_eq!(out.code, 0);
    assert_eq!(serde_json::from_str::<Value>(&out.stdout).unwrap(), claude);
    let out = memory_command(&args(&["context", "--project", "shop"]), data, data, exe);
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
        let out = memory_command(&args(&["read", &mine.id]), &data, &cwd, &exe);
        assert_eq!(out.code, 0, "{}", out.stderr);
        assert!(out.stdout.starts_with("# 빌드 규칙\n"), "{}", out.stdout);
        assert!(out.stdout.contains("요약: release로 빌드"));
        assert!(out.stdout.contains("태그: build"));
        assert!(out.stdout.contains("cargo build --release 를 쓴다"));
        assert!(!out.stdout.contains("shop 원문"), "한 건만");
    }
    // 다른 프로젝트 카드는 그 폴더에서 못 읽는다. `--project`로 고르면 읽는다.
    let out = memory_command(&args(&["read", &other.id]), &data, &root.join("repo"), &exe);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("찾을 수 없어요"), "{}", out.stderr);
    let out = memory_command(
        &args(&["read", &other.id, "--project", "shop"]),
        &data,
        &root.join("repo"),
        &exe,
    );
    assert!(out.stdout.contains("shop 원문"));
    // 어느 프로젝트도 아닌 폴더는 `--project`를 붙이라고 한다.
    let out = memory_command(&args(&["read", &mine.id]), &data, &root, &exe);
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("--project"), "{}", out.stderr);
    let out = memory_command(&args(&["read"]), &data, &root.join("repo"), &exe);
    assert!(out.stderr.contains("사용법"), "{}", out.stderr);

    // 찾기도 그 프로젝트 카드만.
    let out = memory_command(&args(&["search", "규칙"]), &data, &root.join("repo"), &exe);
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
