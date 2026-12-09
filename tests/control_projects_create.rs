//! 프로젝트 추가 확장 테스트: 새 폴더를 만들어 저장소로 시작하기, 폴더 이름 검사, 흔한 위치에서 저장소 찾기.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use fit::control::projects::{ProjectError, ProjectRegistry, discover_in, validate_folder_name};
use fit::control::worktree::WorktreeManager;
use tempfile::TempDir;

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

/// 기본 프로젝트 하나(`fit`)를 가진 목록 + 새 프로젝트를 만들 빈 폴더
fn registry(dir: &TempDir) -> (Arc<ProjectRegistry>, PathBuf) {
    let root = dunce::canonicalize(dir.path()).unwrap();
    let fit_repo = make_repo(&root, "fit");
    let worktrees = root.join("worktrees");
    let manager = Arc::new(WorktreeManager::new(&fit_repo, &worktrees.join("fit")).unwrap());
    let registry = ProjectRegistry::new(manager, worktrees, None);
    let parent = root.join("새 프로젝트들");
    fs::create_dir_all(&parent).unwrap();
    (registry, parent)
}

#[test]
fn 새_폴더를_만들면_git_저장소로_시작하고_첫_커밋이_있으며_프로젝트로_추가된다() {
    let dir = TempDir::new().unwrap();
    let (registry, parent) = registry(&dir);
    let project = registry.create(&parent, "my-app").unwrap();
    assert_eq!(project.name, "my-app");
    assert_eq!(project.id, "my-app");
    let folder = parent.join("my-app");
    assert!(folder.join(".git").is_dir());
    assert_eq!(git(&folder, &["rev-list", "--count", "HEAD"]).trim(), "1");
    assert_eq!(git(&folder, &["branch", "--show-current"]).trim(), "main");
    assert!(registry.list().iter().any(|p| p.id == "my-app"));
    // 그 프로젝트에서 바로 작업 폴더를 만들 수 있다 (커밋이 있어야 가능)
    let (_, manager) = registry.get(Some("my-app")).unwrap();
    manager.create("sess-test01").unwrap();
}

#[test]
fn 이미_있는_폴더_이름으로는_새로_만들지_않고_기존_폴더는_그대로다() {
    let dir = TempDir::new().unwrap();
    let (registry, parent) = registry(&dir);
    fs::create_dir_all(parent.join("있는폴더")).unwrap();
    fs::write(parent.join("있는폴더").join("메모.txt"), "그대로").unwrap();
    let error = registry.create(&parent, "있는폴더").unwrap_err();
    assert!(matches!(error, ProjectError::BadRequest(_)), "{error:?}");
    assert_eq!(
        fs::read_to_string(parent.join("있는폴더").join("메모.txt")).unwrap(),
        "그대로"
    );
    assert!(!parent.join("있는폴더").join(".git").exists());
}

#[test]
fn 만들_위치가_없으면_거절한다() {
    let dir = TempDir::new().unwrap();
    let (registry, parent) = registry(&dir);
    let error = registry.create(&parent.join("없는곳"), "app").unwrap_err();
    assert!(matches!(error, ProjectError::BadRequest(_)), "{error:?}");
}

#[test]
fn 폴더_이름에_경로_구분자나_윈도우에서_못_쓰는_이름이_있으면_거절한다() {
    for bad in [
        "",
        "a/b",
        "a\\b",
        "..",
        ".",
        "con",
        "COM1",
        "lpt9.txt",
        "끝점.",
        " 앞공백",
        "물음표?",
        "별*",
    ] {
        assert!(validate_folder_name(bad).is_err(), "{bad:?}는 거절해야 함");
    }
    for good in ["my-app", "새 프로젝트", "shop_v2", "console", "com10"] {
        assert!(validate_folder_name(good).is_ok(), "{good:?}는 허용해야 함");
    }
}

#[test]
fn 저장소_찾기는_한_단계_아래의_git_저장소만_이름순으로_보여_주고_이미_있는_것과_숨김_폴더는_뺀다()
{
    let dir = TempDir::new().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let known = make_repo(&root, "already");
    make_repo(&root, "zeta");
    make_repo(&root, "Alpha");
    make_repo(&root, ".hidden");
    fs::create_dir_all(root.join("plain-folder")).unwrap();
    make_repo(&root.join("plain-folder"), "too-deep");

    let found = discover_in(std::slice::from_ref(&root), &[known]);
    let names: Vec<&str> = found.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "zeta"]);
    assert_eq!(found[0].path, root.join("Alpha"));
}

#[test]
fn 같은_위치를_두_번_찾아도_한_번만_보여_준다() {
    let dir = TempDir::new().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    make_repo(&root, "only");
    let found = discover_in(&[root.clone(), root.clone()], &[]);
    assert_eq!(found.len(), 1);
}
