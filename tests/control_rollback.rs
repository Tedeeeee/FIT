//! 지시 되돌리기 테스트: 지시마다 폴더 모습을 찍고, 그 지점으로 파일만 되돌리고, 되돌린 것도 다시 되돌린다.

use std::fs;
use std::path::Path;
use std::process::Command;

use fit::control::rollback::{PointKind, RollbackStore};
use fit::control::worktree_service::{FileChange, WorktreeError};
use tempfile::TempDir;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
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

/// a.txt·b.txt·.gitignore가 커밋된 저장소.
fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a.txt"), "a1\n").unwrap();
    fs::write(root.join("b.txt"), "b1\n").unwrap();
    fs::write(root.join(".gitignore"), "build/\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    dir
}

/// 파일 내용 (줄바꿈은 git 설정(`core.autocrlf`)에 따라 CRLF로 되살아날 수 있어 LF로 맞춰 본다).
fn read(root: &Path, name: &str) -> Option<String> {
    fs::read_to_string(root.join(name))
        .ok()
        .map(|text| text.replace("\r\n", "\n"))
}

fn change(status: &str, path: &str) -> FileChange {
    FileChange {
        status: status.into(),
        path: path.into(),
    }
}

#[test]
fn 지시_전_모습으로_파일만_되돌리고_커밋은_남긴다() {
    let repo = repo();
    let root = repo.path();
    let data = TempDir::new().unwrap();
    let store = RollbackStore::new(data.path());
    // 사람이 지시 전에 고쳐 둔 것(커밋 안 함)도 지점에 들어간다.
    fs::write(root.join("a.txt"), "a2-사람\n").unwrap();
    let point = store
        .take_turn_point("sess-1", root, Some("로그인 만들어 줘\n자세히"))
        .unwrap()
        .unwrap();
    assert_eq!(point.kind, PointKind::Turn);
    assert_eq!(point.turn, 1);
    assert_eq!(point.prompt.as_deref(), Some("로그인 만들어 줘"));

    // 에이전트가 한 일: 고치고, 지우고, 새로 만들고, 커밋까지
    fs::write(root.join("a.txt"), "a3-에이전트\n").unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    fs::create_dir_all(root.join("src/login")).unwrap();
    fs::write(root.join("src/login/mod.rs"), "fn login() {}\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "로그인"]);
    fs::write(root.join("c.txt"), "커밋 안 한 새 파일\n").unwrap();
    fs::create_dir_all(root.join("build")).unwrap();
    fs::write(root.join("build/out.bin"), "무시된 파일\n").unwrap();

    let preview = store.preview("sess-1", point.id, root, false).unwrap();
    assert_eq!(
        preview.files,
        vec![
            change("M", "a.txt"),
            change("D", "b.txt"),
            change("A", "c.txt"),
            change("A", "src/login/mod.rs"),
        ],
        "무시된 파일(build/)은 목록에 없다"
    );
    assert_eq!(preview.commits_since.len(), 1);
    assert!(preview.commits_since[0].ends_with("로그인"));

    let result = store.restore("sess-1", point.id, root, None).unwrap();
    assert_eq!(result.restored.len(), 4);
    assert_eq!(
        read(root, "a.txt").as_deref(),
        Some("a2-사람\n"),
        "지시 전 모습 (사람이 고친 것까지)"
    );
    assert_eq!(read(root, "b.txt").as_deref(), Some("b1\n"));
    assert_eq!(read(root, "c.txt"), None);
    assert!(!root.join("src").exists(), "빈 폴더도 정리");
    assert_eq!(
        read(root, "build/out.bin").as_deref(),
        Some("무시된 파일\n"),
        "무시된 파일은 그대로"
    );
    assert!(
        git(root, &["log", "--oneline", "-1"]).contains("로그인"),
        "커밋은 그대로"
    );

    // 되돌리기 직전 모습으로 다시 되돌리면 되돌린 것이 취소된다.
    assert_eq!(result.undo_point.kind, PointKind::BeforeRollback);
    store
        .restore("sess-1", result.undo_point.id, root, None)
        .unwrap();
    assert_eq!(read(root, "a.txt").as_deref(), Some("a3-에이전트\n"));
    assert_eq!(read(root, "b.txt"), None);
    assert_eq!(read(root, "c.txt").as_deref(), Some("커밋 안 한 새 파일\n"));
    assert!(root.join("src/login/mod.rs").exists());
}

#[test]
fn 되돌려도_사람의_스테이징은_건드리지_않는다() {
    let repo = repo();
    let root = repo.path();
    let data = TempDir::new().unwrap();
    let store = RollbackStore::new(data.path());
    let point = store
        .take_turn_point("sess-1", root, None)
        .unwrap()
        .unwrap();
    fs::write(root.join("a.txt"), "a2\n").unwrap();
    fs::write(root.join("b.txt"), "b2\n").unwrap();
    git(root, &["add", "b.txt"]);
    let staged = git(root, &["diff", "--cached", "--name-only"]);
    assert_eq!(
        staged.trim(),
        "b.txt",
        "지점을 찍어도 사람의 index는 그대로"
    );

    store
        .restore("sess-1", point.id, root, Some(&["a.txt".to_string()]))
        .unwrap();
    assert_eq!(read(root, "a.txt").as_deref(), Some("a1\n"));
    assert_eq!(
        read(root, "b.txt").as_deref(),
        Some("b2\n"),
        "고른 파일만 되돌린다"
    );
    assert_eq!(
        git(root, &["diff", "--cached", "--name-only"]).trim(),
        "b.txt",
        "스테이징 그대로"
    );
}

#[test]
fn 지점은_지시마다_쌓이고_최근_것부터_보인다() {
    let repo = repo();
    let root = repo.path();
    let data = TempDir::new().unwrap();
    let store = RollbackStore::new(data.path());
    store
        .take_turn_point("sess-1", root, Some("첫 지시"))
        .unwrap();
    fs::write(root.join("a.txt"), "a2\n").unwrap();
    store
        .take_turn_point("sess-1", root, Some("둘째 지시"))
        .unwrap();
    let points = store.points("sess-1");
    assert_eq!(
        points
            .iter()
            .map(|p| (p.turn, p.prompt.as_deref().unwrap_or_default()))
            .collect::<Vec<_>>(),
        vec![(2, "둘째 지시"), (1, "첫 지시")]
    );
    assert!(store.points("sess-2").is_empty(), "세션마다 따로");

    // 둘째 지시 전 모습에는 a2가 들어 있다
    let second = &points[0];
    let preview = store.preview("sess-1", second.id, root, true).unwrap();
    assert!(preview.files.is_empty(), "그 뒤로 바뀐 게 없다");
    assert!(preview.shared_folder);

    store.remove("sess-1");
    assert!(store.points("sess-1").is_empty());
}

#[test]
fn git이_아닌_폴더는_지점을_만들지_않고_없는_지점은_찾지_못한다() {
    let plain = TempDir::new().unwrap();
    let data = TempDir::new().unwrap();
    let store = RollbackStore::new(data.path());
    assert_eq!(
        store.take_turn_point("sess-1", plain.path(), None).unwrap(),
        None
    );
    assert!(store.points("sess-1").is_empty());

    let repo = repo();
    match store.preview("sess-1", 99, repo.path(), false) {
        Err(WorktreeError::NotFound(message)) => assert!(message.contains("#99"), "{message}"),
        other => panic!("{other:?}"),
    }
}
