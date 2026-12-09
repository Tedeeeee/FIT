//! 세션별 Git Worktree(WorktreeManager) 테스트: 임시 git 저장소를 실제로 만들어 생성·격리·변경 보기·남기기·버리기를 확인한다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use fit::control::worktree::{ChangedFile, WorktreeManager, validate_session_id};
use tempfile::TempDir;

/// 임시 저장소(커밋 1개, 브랜치 main)와 저장소 밖 worktree 폴더.
struct Fixture {
    _repo_dir: TempDir,
    _worktrees_dir: TempDir,
    repo: PathBuf,
    worktrees: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let repo_dir = TempDir::new().unwrap();
        let worktrees_dir = TempDir::new().unwrap();
        let repo = dunce::canonicalize(repo_dir.path()).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "FIT 테스트"]);
        git(&repo, &["config", "user.email", "fit-test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("README.md"), "원본\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "초기 커밋"]);
        Self {
            worktrees: worktrees_dir.path().join("sessions"),
            repo,
            _repo_dir: repo_dir,
            _worktrees_dir: worktrees_dir,
        }
    }

    fn manager(&self) -> WorktreeManager {
        WorktreeManager::new(&self.repo, &self.worktrees).unwrap()
    }

    fn head(&self) -> String {
        git(&self.repo, &["rev-parse", "HEAD"]).trim().to_string()
    }

    fn current_branch(&self) -> String {
        git(&self.repo, &["branch", "--show-current"])
            .trim()
            .to_string()
    }

    fn branch_exists(&self, branch: &str) -> bool {
        !git(&self.repo, &["branch", "--list", branch])
            .trim()
            .is_empty()
    }
}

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

fn changed(status: &str, path: &str) -> ChangedFile {
    ChangedFile {
        status: status.to_string(),
        path: path.to_string(),
    }
}

#[test]
fn 세션_worktree를_만들면_fit_브랜치와_저장소_밖_폴더가_생기고_원본_브랜치는_그대로다() {
    let fx = Fixture::new();
    let head_before = fx.head();

    let wt = fx.manager().create("sess-0001").unwrap();

    assert_eq!(wt.branch, "fit/sess-0001");
    assert_eq!(wt.path, fx.worktrees.join("sess-0001"));
    assert_eq!(wt.base_commit, head_before);
    assert!(wt.path.join("README.md").is_file());
    assert!(!wt.path.starts_with(&fx.repo));
    assert_eq!(
        git(&wt.path, &["branch", "--show-current"]).trim(),
        "fit/sess-0001"
    );
    assert_eq!(fx.current_branch(), "main");
    assert_eq!(fx.head(), head_before);
}

#[test]
fn worktree에서_만들고_고친_파일은_원본_작업_폴더에_나타나지_않는다() {
    let fx = Fixture::new();
    let wt = fx.manager().create("sess-0002").unwrap();

    fs::write(wt.path.join("hello.txt"), "안녕\n").unwrap();
    fs::write(wt.path.join("README.md"), "에이전트가 고침\n").unwrap();

    assert!(!fx.repo.join("hello.txt").exists());
    assert_eq!(
        fs::read_to_string(fx.repo.join("README.md")).unwrap(),
        "원본\n"
    );
    assert!(git(&fx.repo, &["status", "--porcelain"]).trim().is_empty());
}

#[test]
fn 변경_파일_목록과_diff에_새_파일_수정_파일_커밋한_변경이_모두_보인다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("sess-0003").unwrap();

    fs::write(wt.path.join("committed.txt"), "커밋함\n").unwrap();
    git(&wt.path, &["add", "committed.txt"]);
    git(&wt.path, &["commit", "-q", "-m", "에이전트 커밋"]);
    fs::write(wt.path.join("README.md"), "수정\n").unwrap();
    fs::write(wt.path.join("새 파일.txt"), "새로 만듦\n").unwrap();

    let mut files = manager.changed_files(&wt).unwrap();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(
        files,
        vec![
            changed("M", "README.md"),
            changed("A", "committed.txt"),
            changed("A", "새 파일.txt"),
        ]
    );

    let diff = manager.diff(&wt).unwrap();
    assert!(diff.contains("+수정"));
    assert!(diff.contains("+새로 만듦"));
    assert!(diff.contains("+커밋함"));
}

#[test]
fn 변경이_없으면_변경_파일_목록과_diff가_비어_있다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("sess-0004").unwrap();

    assert!(manager.changed_files(&wt).unwrap().is_empty());
    assert!(manager.diff(&wt).unwrap().trim().is_empty());
}

#[test]
fn 버리기는_worktree_폴더와_브랜치를_모두_지우고_원본은_그대로다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let head_before = fx.head();
    let wt = manager.create("sess-0005").unwrap();
    fs::write(wt.path.join("hello.txt"), "버려질 내용\n").unwrap();
    manager.changed_files(&wt).unwrap();

    manager.discard(&wt).unwrap();

    assert!(!wt.path.exists());
    assert!(!fx.branch_exists("fit/sess-0005"));
    assert!(!git(&fx.repo, &["worktree", "list"]).contains("sess-0005"));
    assert_eq!(fx.head(), head_before);
    assert!(!fx.repo.join("hello.txt").exists());
}

#[test]
fn 버리기를_두_번_해도_오류_없이_끝난다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("sess-0006").unwrap();

    manager.discard(&wt).unwrap();
    manager.discard(&wt).unwrap();
}

#[test]
fn 남기기는_커밋_안_된_변경을_브랜치에_커밋하고_폴더만_정리한다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let head_before = fx.head();
    let wt = manager.create("sess-0007").unwrap();
    fs::write(wt.path.join("hello.txt"), "남길 내용\n").unwrap();

    let outcome = manager.keep(&wt).unwrap();

    assert_eq!(outcome.branch, "fit/sess-0007");
    assert!(outcome.committed);
    assert!(!wt.path.exists());
    assert!(fx.branch_exists("fit/sess-0007"));
    let kept = git(&fx.repo, &["show", "fit/sess-0007:hello.txt"]);
    assert_eq!(kept, "남길 내용\n");
    assert_eq!(fx.current_branch(), "main");
    assert_eq!(fx.head(), head_before);
}

#[test]
fn 남길_변경이_없으면_빈_커밋을_만들지_않는다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("sess-0008").unwrap();

    let outcome = manager.keep(&wt).unwrap();

    assert!(!outcome.committed);
    assert_eq!(
        git(&fx.repo, &["rev-parse", "fit/sess-0008"]).trim(),
        wt.base_commit
    );
}

#[test]
fn 같은_세션_id로_두_번_만들면_거절한다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    manager.create("sess-0009").unwrap();

    let error = manager.create("sess-0009").unwrap_err();

    assert!(error.contains("이미 있는"), "{error}");
}

#[test]
fn 남긴_세션의_브랜치가_있으면_같은_id로_다시_만들지_않는다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("sess-0010").unwrap();
    manager.keep(&wt).unwrap();

    let error = manager.create("sess-0010").unwrap_err();

    assert!(error.contains("이미 있는 브랜치"), "{error}");
}

#[test]
fn 세션_id에_경로나_브랜치를_벗어나는_문자가_있으면_거절한다() {
    for bad in [
        "",
        "../escape",
        "a/b",
        "a\\b",
        "공백 있음",
        "x..y.lock?",
        &"a".repeat(65),
    ] {
        assert!(validate_session_id(bad).is_err(), "{bad:?}는 거절돼야 한다");
    }
    for good in ["sess-1a2b3c4d", "abc_DEF-123"] {
        assert!(
            validate_session_id(good).is_ok(),
            "{good:?}는 허용돼야 한다"
        );
    }

    let fx = Fixture::new();
    assert!(fx.manager().create("../escape").is_err());
    assert!(!fx.worktrees.parent().unwrap().join("escape").exists());
}

#[test]
fn git_저장소가_아니면_git_기능만_끄고_워크트리는_만들지_않는다() {
    let plain = TempDir::new().unwrap();
    let worktrees = TempDir::new().unwrap();

    let manager = WorktreeManager::new(plain.path(), worktrees.path()).unwrap();

    assert!(!manager.is_git());
    assert_eq!(manager.head().unwrap(), (String::new(), None));
    assert_eq!(manager.list().unwrap().len(), 0);
    assert!(manager.prune().is_ok());
    let error = manager.create("sess-plain").unwrap_err();
    assert!(error.contains("git 저장소가 아닌 폴더"), "{error}");
    assert!(WorktreeManager::new(&plain.path().join("없음"), worktrees.path()).is_err());
}

#[test]
fn worktree_폴더가_저장소_안이면_거절한다() {
    let fx = Fixture::new();

    let error = match WorktreeManager::new(&fx.repo, &fx.repo.join(".worktrees")) {
        Ok(_) => panic!("저장소 안 폴더가 허용됐다"),
        Err(e) => e,
    };

    assert!(error.contains("저장소 밖"), "{error}");
}

#[test]
fn 하위_폴더를_주어도_저장소_최상위를_찾는다() {
    let fx = Fixture::new();
    let sub = fx.repo.join("src");
    fs::create_dir_all(&sub).unwrap();

    let manager = WorktreeManager::new(&sub, &fx.worktrees).unwrap();

    assert_eq!(manager.repo_root(), fx.repo);
}

// ---- 다시 열기 · 목록 · 상태 · 자동 정리(은퇴) ----

fn commit_in(dir: &Path, file: &str, text: &str) {
    fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "작업"]);
}

#[test]
fn 만든_worktree는_기준_커밋과_기준_브랜치를_기억해_다시_열_수_있다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let created = manager.create("s1").unwrap();
    assert_eq!(created.base_branch.as_deref(), Some("main"));

    let reopened = fx.manager().open("s1").unwrap();

    assert_eq!(reopened, created);
}

#[test]
fn 없는_세션은_다시_열_수_없다() {
    let fx = Fixture::new();
    assert!(fx.manager().open("nope").is_err());
}

#[test]
fn 목록은_fit_세션만_보여_주고_폴더를_정리해_브랜치만_남은_세션도_포함한다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    manager.create("a1").unwrap();
    manager.create("b2").unwrap();
    git(&fx.repo, &["branch", "other"]);

    let mut ids: Vec<_> = manager
        .list()
        .unwrap()
        .into_iter()
        .map(|w| w.session_id)
        .collect();
    ids.sort();

    assert_eq!(ids, vec!["a1", "b2"]);

    let a1 = manager.open("a1").unwrap();
    manager.keep(&a1).unwrap();
    assert_eq!(manager.list().unwrap().len(), 2);
    assert!(!manager.status(&a1).unwrap().exists);
}

#[test]
fn 상태는_변경_여부와_커밋_수와_합쳐짐을_알려_준다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("s1").unwrap();

    let fresh = manager.status(&wt).unwrap();
    assert!(fresh.exists && !fresh.dirty && fresh.commits_ahead == 0 && !fresh.merged);

    fs::write(wt.path.join("new.txt"), "새 파일\n").unwrap();
    assert!(manager.status(&wt).unwrap().dirty);

    commit_in(&wt.path, "new.txt", "새 파일\n");
    let committed = manager.status(&wt).unwrap();
    assert_eq!(
        (committed.dirty, committed.commits_ahead, committed.merged),
        (false, 1, false)
    );

    git(&fx.repo, &["merge", "-q", "--no-edit", &wt.branch]);
    assert!(manager.status(&wt).unwrap().merged);
}

#[test]
fn 은퇴는_폴더만_지우고_브랜치는_남긴다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("s1").unwrap();
    commit_in(&wt.path, "new.txt", "새 파일\n");

    manager.retire(&wt).unwrap();

    assert!(!wt.path.exists());
    assert!(fx.branch_exists(&wt.branch));
}

#[test]
fn 커밋_안_한_변경이_있으면_은퇴를_거절한다() {
    let fx = Fixture::new();
    let manager = fx.manager();
    let wt = manager.create("s1").unwrap();
    fs::write(wt.path.join("new.txt"), "아직 커밋 안 함\n").unwrap();

    assert!(manager.retire(&wt).is_err());
    assert!(wt.path.join("new.txt").exists());
}
