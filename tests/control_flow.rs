//! 멀티 에이전트 흐름 테스트: 가짜 AI(어댑터)로 계획 → 검토 → Gate 1 → 작업자 → 합치기 → 결과 검토 → Gate 2를 돈다.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use fit::control::adapter::{AdapterRun, AgentAdapter};
use fit::control::flow::{
    ADVICE_FILE, AdviceAction, AdviceState, AgentChoice, ApprovedTask, FlowError, FlowManager,
    FlowSnapshot, FlowStage, FlowTask, Gate1Decision, Gate2Decision, LeaderAdvice, NewFlow,
    PLAN_FILE, PlanTask, REPORT_FILE, ReportDecision, ReportIntent, RetryTask, TaskState,
    TimelineEntry, TimelineSource, assign_ids, parse_advice, parse_plan, parse_report,
};
use fit::control::projects::ProjectRegistry;
use fit::control::session_manager::{SessionManager, noop_broadcaster};
use fit::control::terminal::TerminalRegistry;
use fit::control::worktree::{Worktree, WorktreeManager};
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, AgentEventListener, TokenUsage, noop_listener};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(60);

type Behave = dyn Fn(&AdapterRun, &Worktree) -> Result<String, String> + Send + Sync;

/// 터미널 대신 바로 일하고 답하는 가짜 AI. 작업 폴더는 진짜로 만든다.
struct FakeAgent {
    id: String,
    manager: Arc<WorktreeManager>,
    behave: Box<Behave>,
}

impl AgentAdapter for FakeAgent {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.id
    }
    fn description(&self) -> &str {
        "테스트용 가짜 AI"
    }
    fn models(&self) -> &[String] {
        &[]
    }
    fn is_terminal(&self) -> bool {
        true
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let worktree = self
            .manager
            .create_from(&run.session_id, run.base_ref.as_deref())?;
        let reply = (self.behave)(&run, &worktree)?;
        Ok(AgentLoopResult {
            status: LoopStatus::Completed,
            message: reply,
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

/// 터미널 세션이 아닌 어댑터 (흐름에 못 쓴다).
struct PlainAgent;
impl AgentAdapter for PlainAgent {
    fn id(&self) -> &str {
        "plain"
    }
    fn display_name(&self) -> &str {
        "일반"
    }
    fn description(&self) -> &str {
        "테스트용"
    }
    fn execute(&self, _run: AdapterRun) -> Result<AgentLoopResult, String> {
        Err("쓰면 안 됨".into())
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

fn write(dir: &Path, path: &str, text: &str) {
    let file = dir.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

struct Fixture {
    _dir: TempDir,
    repo: PathBuf,
    manager: Arc<WorktreeManager>,
    registry: Arc<ProjectRegistry>,
    store: PathBuf,
    terminals: Arc<TerminalRegistry>,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let repo = root.join("shop");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "FIT 테스트"]);
        git(&repo, &["config", "user.email", "fit-test@localhost"]);
        write(&repo, "README.md", "쇼핑몰\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "초기 커밋"]);
        let manager = Arc::new(
            WorktreeManager::new(&repo, &root.join("data").join("worktrees").join("shop")).unwrap(),
        );
        let registry =
            ProjectRegistry::new(manager.clone(), root.join("data").join("worktrees"), None);
        Self {
            store: root.join("data").join("flow-defaults.json"),
            terminals: TerminalRegistry::new(),
            _dir: dir,
            repo,
            manager,
            registry,
        }
    }

    fn agent(
        &self,
        id: &str,
        behave: impl Fn(&AdapterRun, &Worktree) -> Result<String, String> + Send + Sync + 'static,
    ) -> Arc<dyn AgentAdapter> {
        Arc::new(FakeAgent {
            id: id.to_string(),
            manager: self.manager.clone(),
            behave: Box::new(behave),
        })
    }

    fn flows(
        &self,
        adapters: Vec<Arc<dyn AgentAdapter>>,
    ) -> (Arc<FlowManager>, Arc<SessionManager>) {
        let sessions = Arc::new(SessionManager::new(
            adapters,
            noop_listener(),
            noop_broadcaster(),
        ));
        let flows = FlowManager::new(
            sessions.clone(),
            self.registry.clone(),
            self.terminals.clone(),
            Some(self.store.clone()),
        )
        .with_tick(Duration::from_millis(30));
        (flows, sessions)
    }
}

const PLAN: &str = r#"계획입니다:
```json
{"summary": "목록과 장바구니", "tasks": [
  {"title": "상품 목록", "detail": "목록 페이지", "files": ["src/list.txt"], "doneWhen": "목록이 보인다"},
  {"title": "장바구니", "detail": "담기 버튼", "files": ["src/cart.txt"], "doneWhen": "담긴다"}
]}
```"#;

fn planner(fx: &Fixture) -> Arc<dyn AgentAdapter> {
    fx.agent("planner-ai", |_run, wt| {
        write(&wt.path, PLAN_FILE, PLAN);
        Ok("두 작업으로 나눴어요".into())
    })
}

/// 프롬프트에 적힌 고칠 파일에 내용을 쓰는 작업자. `commit`이면 스스로 커밋한다.
fn worker(fx: &Fixture, id: &str, commit: bool) -> Arc<dyn AgentAdapter> {
    let name = id.to_string();
    fx.agent(id, move |run, wt| work(run, wt, &name, commit))
}

fn work(run: &AdapterRun, wt: &Worktree, id: &str, commit: bool) -> Result<String, String> {
    // 앞 작업 요약에도 파일 이름이 나올 수 있어 "고칠 파일" 줄만 본다.
    let files = run
        .prompt
        .lines()
        .find(|line| line.starts_with("고칠 파일:"))
        .unwrap_or_default();
    let file = if files.contains("src/list.txt") {
        "src/list.txt"
    } else {
        "src/cart.txt"
    };
    write(&wt.path, file, &format!("{id}가 만듦\n"));
    if commit {
        git(&wt.path, &["add", "-A"]);
        git(&wt.path, &["commit", "-q", "-m", "작업"]);
    }
    Ok(format!("{file} 완료"))
}

fn choice(id: &str) -> AgentChoice {
    AgentChoice {
        adapter_id: id.into(),
        model: None,
    }
}

fn new_flow(plan_reviewer: Option<&str>, result_reviewer: Option<&str>) -> NewFlow {
    NewFlow {
        goal: "상품 목록과 장바구니 만들기".into(),
        project_id: None,
        planner: choice("planner-ai"),
        plan_reviewer: plan_reviewer.map(choice),
        result_reviewer: result_reviewer.map(choice),
    }
}

fn wait_for(flows: &FlowManager, id: &str, check: impl Fn(&FlowSnapshot) -> bool) -> FlowSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = flows.get(id).unwrap();
        if check(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "기다리던 상태가 오지 않았다: {snapshot:#?}"
        );
        thread::sleep(Duration::from_millis(30));
    }
}

fn approve(snapshot: &FlowSnapshot, agents: &[&str]) -> Gate1Decision {
    let plan = snapshot.plan.as_ref().unwrap();
    Gate1Decision::Approve {
        tasks: plan
            .tasks
            .iter()
            .zip(agents)
            .map(|(task, agent)| ApprovedTask {
                task: task.clone(),
                agent: choice(agent),
            })
            .collect(),
    }
}

// ---- 한 바퀴 ----

#[test]
fn 계획부터_합치기까지_한_바퀴_돌고_작업마다_다른_ai를_쓸_수_있다() {
    let fx = Fixture::new();
    let plan_reviewer = fx.agent("review-ai", |run, _wt| {
        assert!(
            run.prompt.contains("상품 목록"),
            "계획이 프롬프트에 들어간다"
        );
        Ok("문제 없음".into())
    });
    let result_reviewer = fx.agent("result-ai", |_run, wt| {
        // 결과 검토는 작업자들의 결과를 합친 브랜치에서 시작한다.
        let both = wt.path.join("src/list.txt").is_file() && wt.path.join("src/cart.txt").is_file();
        Ok(if both {
            "두 결과가 다 있어요".into()
        } else {
            "결과가 빠졌어요".into()
        })
    });
    let (flows, _) = fx.flows(vec![
        planner(&fx),
        plan_reviewer,
        result_reviewer,
        worker(&fx, "worker-a", true),
        worker(&fx, "worker-b", false),
    ]);

    let started = flows
        .start(new_flow(Some("review-ai"), Some("result-ai")))
        .unwrap();
    assert_eq!(started.stage, FlowStage::Planning);
    let gate1 = wait_for(&flows, &started.id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.plan.as_ref().unwrap().tasks.len(), 2);
    assert_eq!(gate1.plan_review.as_deref(), Some("문제 없음"));

    // 작업마다 다른 AI를 고른다.
    let working = flows
        .decide_gate1(&started.id, approve(&gate1, &["worker-a", "worker-b"]))
        .unwrap();
    assert_eq!(working.stage, FlowStage::Working);
    let gate2 = wait_for(&flows, &started.id, |s| s.stage == FlowStage::Gate2);

    assert_eq!(gate2.attention, None);
    assert_eq!(gate2.result_review.as_deref(), Some("두 결과가 다 있어요"));
    assert_eq!(gate2.tasks[0].agent.adapter_id, "worker-a");
    assert_eq!(gate2.tasks[1].agent.adapter_id, "worker-b");
    assert_eq!(gate2.tasks[0].changed_files, vec!["src/list.txt"]);
    assert_eq!(
        gate2.tasks[1].changed_files,
        vec!["src/cart.txt"],
        "커밋 안 한 변경도 커밋해서 합친다"
    );
    assert_eq!(gate2.tasks[1].summary.as_deref(), Some("src/cart.txt 완료"));
    assert_eq!(
        gate2.integration_files,
        vec!["src/cart.txt", "src/list.txt"]
    );
    assert!(
        !fx.repo.join("src/list.txt").exists(),
        "Gate 2 전에는 main에 안 들어간다"
    );
    // Gate 2에서 볼 합친 결과 전체 변경 (기준 커밋 → 합친 브랜치)
    let diff = flows.diff(&started.id).unwrap();
    let files: Vec<_> = diff
        .files
        .iter()
        .map(|f| (f.status.as_str(), f.path.as_str()))
        .collect();
    assert_eq!(files, vec![("A", "src/cart.txt"), ("A", "src/list.txt")]);
    assert!(diff.diff.contains("+++ b/src/list.txt"), "{}", diff.diff);
    assert!(!diff.truncated);

    let merged = flows
        .decide_gate2(&started.id, Gate2Decision::Merge)
        .unwrap();
    assert_eq!(merged.stage, FlowStage::Merged);
    assert!(fx.repo.join("src/list.txt").is_file());
    assert!(fx.repo.join("src/cart.txt").is_file());
    assert!(git(&fx.repo, &["log", "-1", "--format=%s"]).contains(&started.id));
}

#[test]
fn 오케스트레이션_워크트리를_처음부터_두고_사람이_직접_고친_것도_같이_합친다() {
    let fx = Fixture::new();
    let (flows, _) = fx.flows(vec![
        planner(&fx),
        worker(&fx, "worker-a", true),
        worker(&fx, "worker-b", false),
    ]);

    let started = flows.start(new_flow(None, None)).unwrap();
    let id = started.id.clone();
    assert_eq!(
        started.integration_branch.as_deref(),
        Some(format!("fit/{id}").as_str()),
        "시작하자마자 오케스트레이션 워크트리가 생긴다"
    );
    let integration = fx.manager.open(&id).unwrap();
    assert!(integration.path.is_dir());

    // 계획을 기다리는 동안 사람이 오케스트레이션 워크트리에서 직접 고친다 (커밋 안 함).
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    write(&integration.path, "docs/note.txt", "사람이 씀\n");
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "worker-b"]))
        .unwrap();
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.attention, None);
    assert_eq!(
        gate2.integration_files,
        vec!["docs/note.txt", "src/cart.txt", "src/list.txt"],
        "작업자 결과가 사람이 고친 것과 같은 워크트리에 모인다"
    );
    assert!(
        integration.path.join("src/list.txt").is_file(),
        "합친 뒤에도 폴더를 남겨 둔다"
    );

    // Gate 2를 기다리는 동안 또 고치면 변경 보기에 바로 보이고, 합칠 때 같이 들어간다.
    write(&integration.path, "docs/gate2.txt", "합치기 전에 고침\n");
    let diff = flows.diff(&id).unwrap();
    assert!(
        diff.files
            .iter()
            .any(|f| f.status == "A" && f.path == "docs/gate2.txt"),
        "{:?}",
        diff.files
    );
    let merged = flows.decide_gate2(&id, Gate2Decision::Merge).unwrap();
    assert_eq!(merged.stage, FlowStage::Merged);
    assert!(
        merged
            .integration_files
            .contains(&"docs/gate2.txt".to_string())
    );
    for file in [
        "docs/note.txt",
        "docs/gate2.txt",
        "src/list.txt",
        "src/cart.txt",
    ] {
        assert!(fx.repo.join(file).is_file(), "{file}가 main에 들어간다");
    }
    assert!(
        !integration.path.exists(),
        "합친 뒤에는 폴더를 치운다 (브랜치는 남김)"
    );
    assert!(fx.manager.open(&id).is_ok());
}

#[test]
fn 리더가_붙인_담당_이름을_작업과_세션_이름에_쓴다() {
    let fx = Fixture::new();
    let leader = fx.agent("planner-ai", |run, wt| {
        assert!(run.prompt.contains("'리더'"), "리더라고 부른다");
        assert!(run.prompt.contains("\"role\""), "담당 이름을 붙이라고 한다");
        write(
            &wt.path,
            PLAN_FILE,
            r#"{"summary": "목록·장바구니·결제", "tasks": [
                {"title": "상품 목록", "role": "목록 담당", "files": ["src/list.txt"]},
                {"title": "장바구니", "files": ["src/cart.txt"]},
                {"title": "결제", "files": ["src/pay.txt"]}
            ]}"#,
        );
        Ok("세 작업으로 나눴어요".into())
    });
    let (flows, sessions) = fx.flows(vec![leader, worker(&fx, "worker-a", true)]);
    let started = flows.start(new_flow(None, None)).unwrap();
    let id = started.id.clone();
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.plan.as_ref().unwrap().tasks[0].role, "목록 담당");
    let leader_title = sessions
        .get_session(gate1.planner_session.as_deref().unwrap())
        .unwrap()
        .title;
    assert!(leader_title.starts_with("[리더]"), "{leader_title}");

    // 화면이 담당 이름을 안 보내면 계획에서 찾고, 사람이 고친 이름은 그대로 쓰고, 둘 다 없으면 "작업 N".
    let mut decision = approve(&gate1, &["worker-a", "worker-a", "worker-a"]);
    if let Gate1Decision::Approve { tasks } = &mut decision {
        tasks[0].task.role = String::new();
        tasks[1].task.role = "  장바구니   담당 ".into();
    }
    let working = flows.decide_gate1(&id, decision).unwrap();
    let roles: Vec<&str> = working.tasks.iter().map(|t| t.task.role.as_str()).collect();
    assert_eq!(roles, vec!["목록 담당", "장바구니 담당", "작업 3"]);
    for task in &working.tasks {
        let title = sessions
            .get_session(task.session_id.as_deref().unwrap())
            .unwrap()
            .title;
        assert!(
            title.starts_with(&format!("[{}]", task.task.role)),
            "{title}"
        );
    }
    let _ = flows.cancel(&id);
}

#[test]
fn 검토를_없음으로_고르면_바로_gate로_간다() {
    let fx = Fixture::new();
    let (flows, sessions) = fx.flows(vec![planner(&fx), worker(&fx, "worker-a", true)]);

    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.plan_review_session, None);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "worker-a"]))
        .unwrap();
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.result_review_session, None);

    let discarded = flows.decide_gate2(&id, Gate2Decision::Discard).unwrap();
    assert_eq!(discarded.stage, FlowStage::Discarded);
    assert!(
        !fx.repo.join("src/list.txt").exists(),
        "버리면 main은 그대로"
    );
    let branch = gate2.integration_branch.unwrap();
    assert!(
        git(&fx.repo, &["branch", "--list", &branch]).contains(&branch),
        "합친 브랜치는 남는다"
    );
    assert_eq!(sessions.list_sessions(false).len(), 3);
}

// ---- 멈추는 경우 ----

/// 작업 `task_id`가 돌고 있지 않을 때까지 기다린다.
fn wait_task(flows: &FlowManager, id: &str, task_id: &str) -> FlowSnapshot {
    wait_for(flows, id, |s| {
        s.tasks
            .iter()
            .any(|t| t.task.id == task_id && t.state != TaskState::Running)
    })
}

fn task<'a>(flow: &'a FlowSnapshot, task_id: &str) -> &'a FlowTask {
    flow.tasks.iter().find(|t| t.task.id == task_id).unwrap()
}

#[test]
fn 끝난_작업부터_합치고_충돌한_작업만_멈췄다가_그_작업만_다시_하면_이어_간다() {
    use std::sync::Mutex;
    let fx = Fixture::new();
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = prompts.clone();
    let clash = fx.agent("clash-ai", move |run, wt| {
        seen.lock().unwrap().push(run.prompt.clone());
        write(&wt.path, "README.md", &format!("{}\n", run.session_id));
        Ok("README 고침".into())
    });
    let (flows, _) = fx.flows(vec![planner(&fx), clash]);

    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    let ids: Vec<&str> = gate1
        .plan
        .as_ref()
        .unwrap()
        .tasks
        .iter()
        .map(|t| t.id.as_str())
        .collect();
    assert_eq!(ids, vec!["t1", "t2"], "리더가 ID를 안 붙여도 FIT가 붙인다");
    flows
        .decide_gate1(&id, approve(&gate1, &["clash-ai", "clash-ai"]))
        .unwrap();
    let stuck = wait_for(&flows, &id, |s| {
        s.tasks.iter().all(|t| t.state != TaskState::Running)
    });

    // 먼저 합친 작업은 그대로, 같은 곳을 고친 작업만 충돌로 멈추고 흐름은 작업 단계에 남는다.
    assert_eq!(stuck.stage, FlowStage::Working);
    let merged = stuck
        .tasks
        .iter()
        .find(|t| t.state == TaskState::Merged)
        .expect("하나는 합쳐진다");
    let conflicted = stuck
        .tasks
        .iter()
        .find(|t| t.state == TaskState::Conflict)
        .expect("하나는 충돌");
    let problem = conflicted.problem.clone().unwrap();
    assert!(
        problem.contains("충돌") && problem.contains("README.md"),
        "{problem}"
    );
    let attention = stuck.attention.clone().unwrap();
    assert!(attention.contains(&conflicted.task.title), "{attention}");
    let integration = fx.manager.open(&id).unwrap();
    let readme = || fs::read_to_string(integration.path.join("README.md")).unwrap();
    assert_eq!(
        readme().trim(),
        merged.session_id.as_deref().unwrap(),
        "끝난 작업은 기다리지 않고 바로 합친다"
    );

    // 충돌한 작업만 다시: 먼저 합친 결과 위에서 새 세션이 시작한다.
    let retried = flows
        .retry_task(&id, &conflicted.task.id, RetryTask::default())
        .unwrap();
    let again = task(&retried, &conflicted.task.id);
    assert_eq!(again.state, TaskState::Running);
    assert_eq!(again.attempts.len(), 1);
    assert_eq!(again.attempts[0].session_id, conflicted.session_id);
    assert_eq!(again.attempts[0].problem, problem);
    assert_ne!(again.session_id, conflicted.session_id);
    assert_eq!(retried.attention, None);

    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    let redone = task(&gate2, &conflicted.task.id);
    assert_eq!(redone.state, TaskState::Merged);
    assert_eq!(readme().trim(), redone.session_id.as_deref().unwrap());
    assert_eq!(
        task(&gate2, &merged.task.id).session_id,
        merged.session_id,
        "이미 합친 작업은 다시 돌리지 않는다"
    );
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 3);
    let note = prompts.last().unwrap();
    assert!(
        note.contains("한 번 멈췄어요") && note.contains("README.md"),
        "지난번 이유를 알려 준다: {note}"
    );
    assert!(
        note.contains(conflicted.branch.as_deref().unwrap()),
        "지난 시도의 브랜치를 알려 준다: {note}"
    );
}

#[test]
fn 실패한_작업은_ai와_할_일을_바꿔_그_작업만_다시_할_수_있다() {
    let fx = Fixture::new();
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
    let (flows, _) = fx.flows(vec![
        planner(&fx),
        broken,
        worker(&fx, "worker-a", true),
        worker(&fx, "worker-b", false),
    ]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    let stuck = wait_task(&flows, &id, "t2");
    let failed = task(&stuck, "t2");
    assert_eq!(failed.state, TaskState::Failed);
    assert!(
        failed
            .problem
            .as_deref()
            .unwrap()
            .contains("CLI가 죽었어요"),
        "{failed:?}"
    );
    let stuck = wait_for(&flows, &id, |s| task(s, "t1").state == TaskState::Merged);
    assert_eq!(stuck.stage, FlowStage::Working);
    assert!(stuck.attention.unwrap().contains("작업 2"));

    // 합친 작업·없는 작업·없는 AI는 다시 할 수 없다.
    assert!(matches!(
        flows.retry_task(&id, "t1", RetryTask::default()),
        Err(FlowError::Conflict(m)) if m.contains("이미 합친")
    ));
    assert!(matches!(
        flows.retry_task(&id, "t9", RetryTask::default()),
        Err(FlowError::NotFound(_))
    ));
    let ghost = RetryTask {
        agent: Some(choice("ghost")),
        ..Default::default()
    };
    assert!(matches!(
        flows.retry_task(&id, "t2", ghost),
        Err(FlowError::BadRequest(_))
    ));

    let change = RetryTask {
        agent: Some(choice("worker-b")),
        detail: Some("  담기 버튼을 다시 만들기 ".into()),
        ..Default::default()
    };
    let retried = flows.retry_task(&id, "t2", change).unwrap();
    let again = task(&retried, "t2");
    assert_eq!(again.agent.adapter_id, "worker-b");
    assert_eq!(again.task.detail, "담기 버튼을 다시 만들기");
    assert_eq!(again.attempts[0].agent.adapter_id, "broken-ai");

    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.attention, None);
    assert_eq!(
        gate2.integration_files,
        vec!["src/cart.txt", "src/list.txt"]
    );
    assert!(matches!(
        flows.retry_task(&id, "t2", RetryTask::default()),
        Err(FlowError::Conflict(_))
    ));
}

#[test]
fn 실패한_작업을_빼면_남은_작업만으로_결과_검토와_gate2로_간다() {
    let fx = Fixture::new();
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
    // 결과 검토 담당은 받은 프롬프트를 그대로 답한다.
    let reviewer = fx.agent("result-ai", |run, _wt| Ok(run.prompt.clone()));
    let (flows, _) = fx.flows(vec![
        planner(&fx),
        broken,
        reviewer,
        worker(&fx, "worker-a", true),
    ]);
    let id = flows.start(new_flow(None, Some("result-ai"))).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    wait_task(&flows, &id, "t2");

    let skipped = flows.skip_task(&id, "t2").unwrap();
    assert_eq!(task(&skipped, "t2").state, TaskState::Skipped);
    assert!(matches!(
        flows.skip_task(&id, "t2"),
        Err(FlowError::Conflict(m)) if m.contains("이미 뺀")
    ));
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.integration_files, vec!["src/list.txt"]);
    assert_eq!(gate2.attention, None);
    let review = gate2.result_review.unwrap();
    assert!(
        review.contains("작업자들이 한 작업: 1. 상품 목록\n"),
        "{review}"
    );
    assert!(
        review.contains("사람이 뺀 작업(결과에 없음): 2. 장바구니"),
        "{review}"
    );
}

// ---- 쓴 토큰 ----

/// 가짜 AI가 대화 기록에서 토큰을 센 것처럼 알린다 (입력·출력만).
fn spend(run: &AdapterRun, input: u64, output: u64) {
    run.listener.on_event(&AgentEvent::TranscriptRead {
        session_id: run.session_id.clone(),
        transcript: format!("{}.jsonl", run.session_id),
        usage: Some(TokenUsage {
            input,
            output,
            ..Default::default()
        }),
        grew: true,
        timestamp: chrono::Utc::now(),
    });
}

fn io(input: u64, output: u64) -> Option<TokenUsage> {
    Some(TokenUsage {
        input,
        output,
        ..Default::default()
    })
}

#[test]
fn 흐름은_작업마다_지난_시도까지와_흐름_전체가_쓴_토큰을_더한다() {
    let fx = Fixture::new();
    let leader = fx.agent("planner-ai", |run, wt| {
        spend(run, 100, 10);
        write(&wt.path, PLAN_FILE, PLAN);
        Ok("두 작업으로 나눴어요".into())
    });
    let broken = fx.agent("broken-ai", |run, _wt| {
        spend(run, 5, 1);
        Err("CLI가 죽었어요".into())
    });
    let spending = |id: &'static str, commit: bool, input: u64, output: u64| {
        fx.agent(id, move |run, wt| {
            spend(run, input, output);
            work(run, wt, id, commit)
        })
    };
    let (flows, _) = fx.flows(vec![
        leader,
        broken,
        spending("spend-a", true, 30, 3),
        spending("spend-b", false, 20, 2),
    ]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.usage, io(100, 10), "리더도 센다");
    flows
        .decide_gate1(&id, approve(&gate1, &["spend-a", "broken-ai"]))
        .unwrap();
    wait_task(&flows, &id, "t2");
    let retry = RetryTask {
        agent: Some(choice("spend-b")),
        ..Default::default()
    };
    flows.retry_task(&id, "t2", retry).unwrap();

    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(task(&gate2, "t1").usage, io(30, 3));
    assert_eq!(task(&gate2, "t2").usage, io(25, 3), "지난 시도까지 더한다");
    assert_eq!(gate2.usage, io(155, 16));
    let discarded = flows.decide_gate2(&id, Gate2Decision::Discard).unwrap();
    assert_eq!(discarded.usage, io(155, 16));
}

// ---- 작업 순서 (dependsOn) ----

/// 장바구니(t2)가 상품 목록(t1)을 기다리는 계획.
const PLAN_IN_ORDER: &str = r#"{"summary": "목록 다음 장바구니", "tasks": [
  {"id": "t1", "title": "상품 목록", "files": ["src/list.txt"]},
  {"id": "t2", "title": "장바구니", "files": ["src/cart.txt"], "dependsOn": ["t1"]}
]}"#;

fn planner_with(fx: &Fixture, plan: &'static str) -> Arc<dyn AgentAdapter> {
    fx.agent("planner-ai", move |_run, wt| {
        write(&wt.path, PLAN_FILE, plan);
        Ok("계획 저장".into())
    })
}

#[test]
fn 앞_작업이_합쳐진_뒤에_기다리던_작업이_그_결과_위에서_시작한다() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    let fx = Fixture::new();
    let release = Arc::new(AtomicBool::new(false));
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let (open, seen) = (release.clone(), prompts.clone());
    let ordered = fx.agent("worker-a", move |run, wt| {
        seen.lock().unwrap().push(run.prompt.clone());
        if run.prompt.contains("(1번)") {
            while !open.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
            write(&wt.path, "src/list.txt", "목록\n");
            return Ok("목록 파일을 만들었어요".into());
        }
        let saw = wt.path.join("src/list.txt").is_file();
        write(&wt.path, "src/cart.txt", "장바구니\n");
        Ok(if saw {
            "목록 위에 장바구니"
        } else {
            "목록이 없음"
        }
        .into())
    });
    let (flows, _) = fx.flows(vec![planner_with(&fx, PLAN_IN_ORDER), ordered]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.plan.as_ref().unwrap().tasks[1].depends_on, vec!["t1"]);

    // 사람이 Gate 1에서 순서를 고치다 서로 기다리게 만들면 승인하지 않는다.
    let mut circular = approve(&gate1, &["worker-a", "worker-a"]);
    if let Gate1Decision::Approve { tasks } = &mut circular {
        tasks[0].task.depends_on = vec!["t2".into()];
    }
    assert!(matches!(
        flows.decide_gate1(&id, circular),
        Err(FlowError::BadRequest(m)) if m.contains("순환")
    ));
    assert_eq!(flows.get(&id).unwrap().stage, FlowStage::Gate1);

    let working = flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "worker-a"]))
        .unwrap();
    assert_eq!(task(&working, "t1").state, TaskState::Running);
    let waiting = task(&working, "t2");
    assert_eq!(waiting.state, TaskState::Waiting);
    assert_eq!(waiting.session_id, None, "기다리는 동안은 세션이 없다");
    // 앞 작업을 기다리는 작업은 아직 다시 할 수 없다 (빼기는 된다).
    assert!(matches!(
        flows.retry_task(&id, "t2", RetryTask::default()),
        Err(FlowError::Conflict(m)) if m.contains("기다리는 중")
    ));
    thread::sleep(Duration::from_millis(200));
    let still = flows.get(&id).unwrap();
    assert_eq!(task(&still, "t2").state, TaskState::Waiting);
    assert_eq!(still.attention, None, "기다리는 것은 문제가 아니다");

    release.store(true, Ordering::SeqCst);
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(
        task(&gate2, "t2").summary.as_deref(),
        Some("목록 위에 장바구니"),
        "합친 오케스트레이션 브랜치 위에서 시작한다"
    );
    assert_eq!(
        task(&gate2, "t2").changed_files,
        vec!["src/cart.txt"],
        "앞 작업의 파일은 이 작업이 바꾼 것에 넣지 않는다"
    );
    assert_eq!(
        gate2.integration_files,
        vec!["src/cart.txt", "src/list.txt"]
    );
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[0].contains("다른 작업자가 동시에 하는 작업: 없음"),
        "자기를 기다리는 작업은 동시에 도는 작업이 아니다: {}",
        prompts[0]
    );
    assert!(
        prompts[1].contains(
            "먼저 끝나 이 폴더에 이미 합쳐진 작업: 1. 상품 목록 — 목록 파일을 만들었어요"
        ),
        "앞 작업 요약을 넣는다: {}",
        prompts[1]
    );
}

#[test]
fn 앞_작업을_빼면_그_작업을_기다리던_작업도_같이_빠진다() {
    let fx = Fixture::new();
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
    let plan = r#"{"tasks": [
      {"id": "t1", "title": "상품 목록", "files": ["src/list.txt"]},
      {"id": "t2", "title": "장바구니", "files": ["src/cart.txt"], "dependsOn": ["t1"]},
      {"id": "t3", "title": "결제", "files": ["src/pay.txt"], "dependsOn": ["t2"]},
      {"id": "t4", "title": "안내문", "files": ["src/cart.txt"]}
    ]}"#;
    let (flows, _) = fx.flows(vec![
        planner_with(&fx, plan),
        broken,
        worker(&fx, "worker-a", true),
    ]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(
            &id,
            approve(&gate1, &["broken-ai", "worker-a", "worker-a", "worker-a"]),
        )
        .unwrap();
    let stuck = wait_for(&flows, &id, |s| {
        task(s, "t1").state == TaskState::Failed && task(s, "t4").state == TaskState::Merged
    });
    assert_eq!(stuck.stage, FlowStage::Working);
    assert_eq!(task(&stuck, "t2").state, TaskState::Waiting);
    assert_eq!(task(&stuck, "t3").state, TaskState::Waiting);
    let attention = stuck.attention.unwrap();
    assert!(
        attention.contains("작업 1") && !attention.contains("작업 2"),
        "{attention}"
    );

    let skipped = flows.skip_task(&id, "t1").unwrap();
    for id in ["t1", "t2", "t3"] {
        assert_eq!(task(&skipped, id).state, TaskState::Skipped, "{id}");
    }
    assert_eq!(
        task(&skipped, "t3").problem.as_deref(),
        Some("먼저 끝나야 할 작업(t1)을 빼서 같이 뺐어요"),
        "거쳐서 기다리던 작업도 같이 뺀다"
    );
    assert_eq!(task(&skipped, "t4").state, TaskState::Merged);
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.attention, None);
    assert_eq!(gate2.integration_files, vec!["src/cart.txt"]);
}

// ---- 사람을 기다리지 않는 작업자·검토 담당 (5-3) ----

fn defer(run: &AdapterRun, tool: &str, detail: &str) {
    run.listener.on_event(&AgentEvent::ToolDeferred {
        session_id: run.session_id.clone(),
        tool_name: tool.into(),
        detail: detail.into(),
        reason: "FIT 안전장치: 사람 확인이 필요한 명령입니다 — 설치".into(),
        timestamp: chrono::Utc::now(),
    });
}

#[test]
fn 작업자와_검토_담당은_사람을_기다리지_않고_돌려보낸_명령을_gate2에서_본다() {
    use std::sync::Mutex;
    let fx = Fixture::new();
    let leader = fx.agent("planner-ai", |run, wt| {
        assert!(!run.no_wait, "리더는 사람과 이야기한다");
        write(&wt.path, PLAN_FILE, PLAN);
        Ok("두 작업으로 나눴어요".into())
    });
    let plan_reviewer = fx.agent("review-ai", |run, _wt| {
        assert!(run.no_wait);
        assert!(
            run.prompt
                .contains("사람에게 묻거나 허락을 기다리지 마세요")
        );
        defer(run, "AskUserQuestion", "작업을 더 쪼갤까요?");
        Ok("문제 없음".into())
    });
    let worker = fx.agent("worker-a", |run, wt| {
        assert!(run.no_wait, "작업자는 사람을 기다리지 않는다");
        assert!(
            run.prompt
                .contains("사람에게 묻거나 허락을 기다리지 마세요"),
            "{}",
            run.prompt
        );
        let file = if run.prompt.contains("고칠 파일: src/list.txt") {
            defer(run, "Bash", "npm install left-pad");
            "src/list.txt"
        } else {
            "src/cart.txt"
        };
        write(&wt.path, file, "만듦\n");
        Ok(format!("{file} 완료"))
    });
    let review_prompt = Arc::new(Mutex::new(String::new()));
    let seen = review_prompt.clone();
    let result_reviewer = fx.agent("result-ai", move |run, _wt| {
        assert!(run.no_wait);
        *seen.lock().unwrap() = run.prompt.clone();
        Ok("설치를 못 했지만 결과에는 필요 없어요".into())
    });
    let (flows, sessions) = fx.flows(vec![leader, plan_reviewer, worker, result_reviewer]);
    let dir = fx.store.with_file_name("flows");
    flows.restore(dir.clone());

    let id = flows
        .start(new_flow(Some("review-ai"), Some("result-ai")))
        .unwrap()
        .id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(
        gate1.deferred.len(),
        1,
        "계획 검토가 미룬 질문은 Gate 1에서 보인다"
    );
    assert_eq!(gate1.deferred[0].role, "계획 검토");
    assert_eq!(gate1.deferred[0].task_id, None);
    assert_eq!(gate1.deferred[0].call.detail, "작업을 더 쪼갤까요?");

    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "worker-a"]))
        .unwrap();
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(gate2.attention, None, "미룬 명령 때문에 멈추지 않는다");
    assert_eq!(gate2.deferred.len(), 2, "{:#?}", gate2.deferred);
    let by_worker = &gate2.deferred[1];
    assert_eq!(by_worker.task_id.as_deref(), Some("t1"));
    assert_eq!(by_worker.role, task(&gate2, "t1").task.role);
    assert_eq!(
        by_worker.session_id,
        task(&gate2, "t1").session_id.clone().unwrap()
    );
    assert_eq!(by_worker.call.tool, "Bash");
    assert_eq!(by_worker.call.detail, "npm install left-pad");
    assert!(by_worker.call.reason.ends_with("설치"));

    let prompt = review_prompt.lock().unwrap().clone();
    assert!(
        prompt.contains(&format!(
            "작업자들이 사람 확인이 필요해 실행하지 못한 명령·질문: {}: npm install left-pad.",
            by_worker.role
        )),
        "{prompt}"
    );
    assert!(
        !prompt.contains("작업을 더 쪼갤까요"),
        "계획 검토가 미룬 것은 빼고"
    );

    // 세션에도 남는다 (세션 화면·기록).
    let session = sessions.get_session(&by_worker.session_id).unwrap();
    assert_eq!(session.deferred.len(), 1);
    assert!(
        session
            .logs
            .iter()
            .any(|l| l.summary.starts_with("Bash · npm install left-pad")),
        "{:?}",
        session.logs
    );

    // 흐름 기록에 남아 다시 켜도 그대로.
    let again = restarted(&fx, &sessions);
    assert_eq!(again.restore(dir), 1);
    let restored = again.get(&id).unwrap();
    assert_eq!(restored.deferred, gate2.deferred);
}

// ---- 리더 조언 (5-4) ----

type Answer = dyn Fn(&str, &Path) -> Option<String> + Send + Sync;
/// 세션 ID → (이벤트 받는 곳, 작업 폴더)
type LeaderRuns = HashMap<String, (Arc<dyn AgentEventListener>, PathBuf)>;

/// 메시지로 이어서 시킬 수 있는 가짜 리더 (ACP 세션처럼). 계획을 쓰고 기다리다가, 메시지를 받으면
/// `answer(메시지, 작업 폴더)`가 돌려준 답으로 턴을 하나 더 끝낸다 (`None`이면 답하지 않는다).
struct MessageLeader {
    manager: Arc<WorktreeManager>,
    runs: Mutex<LeaderRuns>,
    received: Arc<Mutex<Vec<String>>>,
    answer: Box<Answer>,
}

impl AgentAdapter for MessageLeader {
    fn id(&self) -> &str {
        "leader-ai"
    }
    fn display_name(&self) -> &str {
        "리더"
    }
    fn description(&self) -> &str {
        "테스트용 메시지 리더"
    }
    fn accepts_messages(&self) -> bool {
        true
    }
    fn send_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        self.received.lock().unwrap().push(text.to_string());
        let (listener, path) = self
            .runs
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or("세션 없음")?;
        let Some(reply) = (self.answer)(text, &path) else {
            return Ok(());
        };
        let session = session_id.to_string();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            listener.on_event(&AgentEvent::TurnStarted {
                session_id: session.clone(),
                turn_index: 2,
                timestamp: chrono::Utc::now(),
            });
            listener.on_event(&AgentEvent::TurnCompleted {
                session_id: session,
                final_message: reply,
                turn_count: 2,
                timestamp: chrono::Utc::now(),
            });
        });
        Ok(())
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let wt = self
            .manager
            .create_from(&run.session_id, run.base_ref.as_deref())?;
        write(&wt.path, PLAN_FILE, PLAN);
        // 지난번 조언이 남아 있어도 FIT가 묻기 전에 지운다.
        write(
            &wt.path,
            ADVICE_FILE,
            r#"[{"taskId": "t2", "action": "skip", "note": "지난 조언"}]"#,
        );
        self.runs.lock().unwrap().insert(
            run.session_id.clone(),
            (run.listener.clone(), wt.path.clone()),
        );
        run.listener.on_event(&AgentEvent::TurnCompleted {
            session_id: run.session_id.clone(),
            final_message: "계획 저장".into(),
            turn_count: 1,
            timestamp: chrono::Utc::now(),
        });
        while !run.cancel.load(std::sync::atomic::Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(AgentLoopResult {
            status: LoopStatus::Completed,
            message: "끝".into(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

fn message_leader(
    fx: &Fixture,
    received: Arc<Mutex<Vec<String>>>,
    answer: impl Fn(&str, &Path) -> Option<String> + Send + Sync + 'static,
) -> Arc<dyn AgentAdapter> {
    Arc::new(MessageLeader {
        manager: fx.manager.clone(),
        runs: Mutex::new(HashMap::new()),
        received,
        answer: Box::new(answer),
    })
}

fn leader_flow() -> NewFlow {
    NewFlow {
        planner: choice("leader-ai"),
        ..new_flow(None, None)
    }
}

#[test]
fn 작업이_멈추면_리더_조언을_받아_붙이고_사람이_따르면_조언을_넣어_다시_한다() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let fx = Fixture::new();
    let received = Arc::new(Mutex::new(Vec::new()));
    let stale_removed = Arc::new(AtomicBool::new(false));
    let removed = stale_removed.clone();
    let leader = message_leader(&fx, received.clone(), move |_text, wt| {
        removed.store(!wt.join(ADVICE_FILE).exists(), Ordering::SeqCst);
        write(
            wt,
            ADVICE_FILE,
            "조언입니다:\n[{\"taskId\": \"t2\", \"action\": \"RETRY\", \"note\": \"src/cart.txt만 고치라고 다시 시키세요\"}]",
        );
        Some("t2는 다시 하길 권해요".into())
    });
    let tries = Arc::new(AtomicUsize::new(0));
    let (count, prompts) = (tries.clone(), Arc::new(Mutex::new(Vec::<String>::new())));
    let seen = prompts.clone();
    let flaky = fx.agent("flaky-ai", move |run, wt| {
        seen.lock().unwrap().push(run.prompt.clone());
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err("한도 초과".into());
        }
        write(&wt.path, "src/cart.txt", "장바구니\n");
        Ok("다시 해서 됐어요".into())
    });
    let (flows, _) = fx.flows(vec![leader, flaky, worker(&fx, "worker-a", true)]);
    let id = flows.start(leader_flow()).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "flaky-ai"]))
        .unwrap();

    let advised = wait_for(&flows, &id, |s| {
        task(s, "t2")
            .advice
            .as_ref()
            .is_some_and(|a| a.state == AdviceState::Ready)
            && task(s, "t1").state == TaskState::Merged
    });
    let advice = task(&advised, "t2").advice.clone().unwrap();
    assert_eq!(advice.action, Some(AdviceAction::Retry));
    assert_eq!(advice.note, "src/cart.txt만 고치라고 다시 시키세요");
    assert!(
        advised.updated_at >= advice.at,
        "조언이 붙은 것도 흐름이 바뀐 때로 친다 (화면이 다시 그린다)"
    );
    assert_eq!(
        task(&advised, "t1").advice,
        None,
        "잘 끝난 작업으로는 부르지 않는다"
    );
    assert_eq!(
        task(&advised, "t2").state,
        TaskState::Failed,
        "조언만 하고 정하지 않는다"
    );
    assert!(
        stale_removed.load(Ordering::SeqCst),
        "지난 조언 파일은 묻기 전에 지운다"
    );
    {
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 1, "{received:?}");
        let asked = &received[0];
        assert!(!asked.contains('\n'), "한 줄로 보낸다");
        assert!(!asked.contains(".."), "마침표가 겹치지 않는다: {asked}");
        for part in [
            "[t2] 장바구니",
            "실패: 실패 — 한도 초과",
            // t1은 이 순간 합쳤을 수도, 아직 일하는 중일 수도 있다.
            "나머지 작업: [t1] 상품 목록 ",
            ADVICE_FILE,
            "retry",
            "git -C",
        ] {
            assert!(asked.contains(part), "{part}: {asked}");
        }
    }

    let retried = flows
        .retry_task(
            &id,
            "t2",
            RetryTask {
                follow_advice: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(task(&retried, "t2").advice, None, "다시 하면 조언을 지운다");
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(task(&gate2, "t2").state, TaskState::Merged);
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 2);
    assert!(
        prompts[1].contains("리더 조언: src/cart.txt만 고치라고 다시 시키세요"),
        "{}",
        prompts[1]
    );
    assert!(!prompts[0].contains("리더 조언"));
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "다시 해서 끝나면 더 묻지 않는다"
    );
}

#[test]
fn 리더가_조언을_남기지_않거나_이어서_시킬_수_없으면_받지_못했다고_남긴다() {
    let fx = Fixture::new();
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));

    // 리더가 답은 했지만 조언 파일을 안 남김.
    let received = Arc::new(Mutex::new(Vec::new()));
    let silent = message_leader(&fx, received.clone(), |_text, _wt| Some("음…".into()));
    let (flows, _) = fx.flows(vec![silent, broken.clone(), worker(&fx, "worker-a", true)]);
    let id = flows.start(leader_flow()).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    let missed = wait_for(&flows, &id, |s| {
        task(s, "t2")
            .advice
            .as_ref()
            .is_some_and(|a| a.state == AdviceState::Unavailable)
    });
    let advice = task(&missed, "t2").advice.clone().unwrap();
    assert_eq!(advice.action, None);
    assert!(advice.note.contains("남기지 않았어요"), "{}", advice.note);
    assert!(matches!(
        flows.retry_task(&id, "t2", RetryTask { follow_advice: true, ..Default::default() }),
        Err(FlowError::Conflict(m)) if m.contains("따를 리더 조언")
    ));
    thread::sleep(Duration::from_millis(200));
    assert_eq!(
        received.lock().unwrap().len(),
        1,
        "같은 멈춤으로 다시 묻지 않는다"
    );
    let skipped = flows.skip_task(&id, "t2").unwrap();
    assert_eq!(task(&skipped, "t2").advice, None);

    // 이어서 시킬 수 없는 리더(터미널이 닫힘).
    let fx = Fixture::new();
    let (flows, _) = fx.flows(vec![planner(&fx), broken, worker(&fx, "worker-a", true)]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    let closed = wait_for(&flows, &id, |s| task(s, "t2").advice.is_some());
    let advice = task(&closed, "t2").advice.clone().unwrap();
    assert_eq!(advice.state, AdviceState::Unavailable);
    assert!(
        advice.note.starts_with("리더에게 묻지 못했어요"),
        "{}",
        advice.note
    );
}

#[test]
fn 리더에게_묻던_중에_fit를_다시_켜면_조언을_받지_못했다고_남긴다() {
    let fx = Fixture::new();
    let dir = fx.store.with_file_name("flows");
    let received = Arc::new(Mutex::new(Vec::new()));
    let never = message_leader(&fx, received.clone(), |_text, _wt| None);
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
    let (flows, sessions) = fx.flows(vec![never, broken, worker(&fx, "worker-a", true)]);
    flows.restore(dir.clone());
    let id = flows.start(leader_flow()).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    let asking = wait_for(&flows, &id, |s| {
        task(s, "t2")
            .advice
            .as_ref()
            .is_some_and(|a| a.state == AdviceState::Asking)
    });
    assert_eq!(task(&asking, "t2").advice.as_ref().unwrap().note, "");

    let again = restarted(&fx, &sessions);
    assert_eq!(again.restore(dir), 1);
    let advice = task(&again.get(&id).unwrap(), "t2").advice.clone().unwrap();
    assert_eq!(advice.state, AdviceState::Unavailable);
    assert!(advice.note.contains("FIT가 꺼져서"), "{}", advice.note);
}

#[test]
fn 리더_조언_파일은_목록_하나_감싼_모양을_읽고_모르는_동작은_뺀다() {
    let list = parse_advice(
        r#"설명
[{"taskId": "t1", "action": "retry", "note": "  다시  "}, {"taskId": "t2", "action": "다시"}, {"action": "skip"}]"#,
    )
    .unwrap();
    assert_eq!(
        list,
        vec![LeaderAdvice {
            task_id: "t1".into(),
            action: AdviceAction::Retry,
            note: "다시".into(),
        }]
    );
    let one = parse_advice(r#"{"taskId": "t3", "action": "Wait"}"#).unwrap();
    assert_eq!(one[0].action, AdviceAction::Wait);
    assert_eq!(one[0].note, "");
    let wrapped =
        parse_advice(r#"{"advice": [{"taskId": "t1", "action": "skip", "note": "빼요"}]}"#)
            .unwrap();
    assert_eq!(wrapped[0].action, AdviceAction::Skip);
    let long = parse_advice(&format!(
        r#"[{{"taskId": "t1", "action": "retry", "note": "{}"}}]"#,
        "가".repeat(700)
    ))
    .unwrap();
    assert_eq!(long[0].note.chars().count(), 601, "600자 + …");
    assert!(parse_advice("조언 없음").is_err());
    assert!(parse_advice(r#"[{"taskId": "t1", "action": "merge"}]"#).is_err());
}

#[test]
fn 계획_파일이_없으면_알리고_gate로_가지_않는다() {
    let fx = Fixture::new();
    let lazy = fx.agent("planner-ai", |_run, _wt| {
        Ok("계획 세웠어요 (파일은 안 씀)".into())
    });
    let (flows, _) = fx.flows(vec![lazy]);

    let id = flows.start(new_flow(None, None)).unwrap().id;
    let stuck = wait_for(&flows, &id, |s| s.attention.is_some());

    assert_eq!(stuck.stage, FlowStage::Planning);
    assert!(stuck.attention.unwrap().contains(PLAN_FILE));
}

#[test]
fn 작업자가_실패하면_알린다() {
    let fx = Fixture::new();
    let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
    let (flows, _) = fx.flows(vec![planner(&fx), broken, worker(&fx, "worker-a", true)]);

    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "broken-ai"]))
        .unwrap();
    let stuck = wait_for(&flows, &id, |s| s.attention.is_some());

    assert_eq!(stuck.stage, FlowStage::Working);
    let attention = stuck.attention.clone().unwrap();
    assert!(attention.contains("작업 2"), "{stuck:#?}");
}

// ---- 사람의 결정 ----

#[test]
fn 고르는_ai는_터미널_세션이고_있는_모델이어야_한다() {
    let fx = Fixture::new();
    let (flows, _) = fx.flows(vec![planner(&fx), Arc::new(PlainAgent)]);

    let mut plain = new_flow(None, None);
    plain.planner = choice("plain");
    let mut ghost = new_flow(None, None);
    ghost.plan_reviewer = Some(choice("ghost"));
    let mut empty = new_flow(None, None);
    empty.goal = "  ".into();

    for request in [plain, ghost, empty] {
        assert!(matches!(
            flows.start(request),
            Err(FlowError::BadRequest(_))
        ));
    }
}

#[test]
fn 단계에_맞지_않는_결정은_거절하고_작업이_없으면_승인할_수_없다() {
    let fx = Fixture::new();
    let (flows, _) = fx.flows(vec![planner(&fx), worker(&fx, "worker-a", true)]);
    let id = flows.start(new_flow(None, None)).unwrap().id;

    assert!(matches!(
        flows.decide_gate2(&id, Gate2Decision::Merge),
        Err(FlowError::Conflict(_))
    ));
    wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert!(matches!(
        flows.decide_gate1(&id, Gate1Decision::Approve { tasks: Vec::new() }),
        Err(FlowError::BadRequest(_))
    ));
    let nameless = Gate1Decision::Approve {
        tasks: vec![ApprovedTask {
            task: PlanTask {
                title: " ".into(),
                ..PlanTask::default()
            },
            agent: choice("worker-a"),
        }],
    };
    assert!(matches!(
        flows.decide_gate1(&id, nameless),
        Err(FlowError::BadRequest(_))
    ));
    assert!(matches!(
        flows.get("flow-없음"),
        Err(FlowError::NotFound(_))
    ));
}

#[test]
fn 취소하면_흐름에서_돌고_있는_세션도_취소한다() {
    use std::sync::atomic::Ordering;
    let fx = Fixture::new();
    let slow = fx.agent("planner-ai", |run, _wt| {
        while !run.cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok("취소됨".into())
    });
    let (flows, sessions) = fx.flows(vec![slow]);
    let started = flows.start(new_flow(None, None)).unwrap();
    let planner_session = started.planner_session.clone().unwrap();

    let cancelled = flows.cancel(&started.id).unwrap();

    assert_eq!(cancelled.stage, FlowStage::Cancelled);
    let deadline = Instant::now() + WAIT;
    while format!(
        "{:?}",
        sessions.get_session(&planner_session).unwrap().status
    ) != "Cancelled"
    {
        assert!(
            Instant::now() < deadline,
            "계획 담당 세션이 취소되지 않았다"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn 마지막에_고른_ai를_기억하고_다음에_다시_읽는다() {
    let fx = Fixture::new();
    let (flows, _) = fx.flows(vec![planner(&fx), worker(&fx, "worker-a", true)]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["worker-a", "worker-a"]))
        .unwrap();

    let (reloaded, _) = fx.flows(vec![]);
    let defaults = reloaded.defaults();
    assert_eq!(defaults.planner, Some(choice("planner-ai")));
    assert_eq!(defaults.plan_reviewer, None);
    assert_eq!(defaults.worker, Some(choice("worker-a")));
}

// ---- FIT를 다시 켠 뒤 ----

/// FIT를 다시 켠 것처럼 흐름 관리자만 새로 만든다 (세션 기록은 그대로, 터미널은 모두 꺼짐).
fn restarted(fx: &Fixture, sessions: &Arc<SessionManager>) -> Arc<FlowManager> {
    FlowManager::new(
        sessions.clone(),
        fx.registry.clone(),
        TerminalRegistry::new(),
        None,
    )
    .with_tick(Duration::from_millis(30))
}

#[test]
fn 흐름_기록을_남겨_다시_켜도_사람_차례부터_이어_간다() {
    let fx = Fixture::new();
    let dir = fx.store.with_file_name("flows");
    let (flows, sessions) = fx.flows(vec![
        planner(&fx),
        worker(&fx, "worker-a", true),
        worker(&fx, "worker-b", false),
    ]);
    assert_eq!(flows.restore(dir.clone()), 0, "처음엔 남은 기록이 없다");
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert!(dir.join(format!("{id}.json")).is_file());

    // 다시 켜면 계획 승인 차례로 돌아온다.
    let second = restarted(&fx, &sessions);
    assert_eq!(second.restore(dir.clone()), 1);
    let back = second.get(&id).unwrap();
    assert_eq!(back.stage, FlowStage::Gate1);
    assert_eq!(back.plan, gate1.plan);
    // 계획 담당 터미널은 FIT와 함께 꺼졌으니 의견을 보낼 수 없다고 알린다.
    let err = second
        .decide_gate1(
            &id,
            Gate1Decision::Revise {
                feedback: "하나로 합쳐 주세요".into(),
            },
        )
        .unwrap_err();
    assert!(
        matches!(&err, FlowError::Conflict(m) if m.contains("이어 가기")),
        "{err:?}"
    );
    assert_eq!(second.get(&id).unwrap().stage, FlowStage::Gate1);

    // 승인하면 작업자부터 그대로 이어 간다.
    second
        .decide_gate1(&id, approve(&back, &["worker-a", "worker-b"]))
        .unwrap();
    let gate2 = wait_for(&second, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(
        gate2.integration_files,
        vec!["src/cart.txt", "src/list.txt"]
    );

    // 합칠지 결정 차례도 다시 켠 뒤에 합칠 수 있다.
    let third = restarted(&fx, &sessions);
    assert_eq!(third.restore(dir.clone()), 1);
    let merged = third.decide_gate2(&id, Gate2Decision::Merge).unwrap();
    assert_eq!(merged.stage, FlowStage::Merged);
    assert!(fx.repo.join("src/list.txt").is_file());

    // 끝난 흐름도 기록에 남아 목록에 돌아온다.
    let fourth = restarted(&fx, &sessions);
    assert_eq!(fourth.restore(dir), 1);
    assert_eq!(fourth.list()[0].stage, FlowStage::Merged);
}

#[test]
fn 다시_켤_때_ai가_돌던_흐름은_끝내고_검토_중이던_흐름은_사람_차례로_넘긴다() {
    let fx = Fixture::new();
    let (flows, sessions) = fx.flows(vec![planner(&fx)]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let base = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);

    let dir = fx.store.with_file_name("flows");
    fs::create_dir_all(&dir).unwrap();
    let save = |id: &str, stage: FlowStage, attention: Option<&str>| {
        let mut flow = base.clone();
        flow.id = id.into();
        flow.stage = stage;
        flow.attention = attention.map(Into::into);
        fs::write(
            dir.join(format!("{id}.json")),
            serde_json::to_string(&flow).unwrap(),
        )
        .unwrap();
    };
    save("flow-plan", FlowStage::Planning, None);
    save("flow-work", FlowStage::Working, Some("작업 1: 확인 필요"));
    save("flow-merge", FlowStage::Merging, None);
    save(
        "flow-conflict",
        FlowStage::Merging,
        Some("작업 2를 합치다 충돌"),
    );
    save("flow-plan-review", FlowStage::PlanReview, None);
    save("flow-result-review", FlowStage::ResultReview, None);
    save("flow-gate2", FlowStage::Gate2, None);
    save("flow-merged", FlowStage::Merged, None);
    fs::write(dir.join("flow-broken.json"), "{").unwrap();
    fs::write(dir.join("notes.txt"), "흐름 기록 아님").unwrap();

    let flows = restarted(&fx, &sessions);
    assert_eq!(flows.restore(dir.clone()), 8, "읽지 못한 파일은 건너뛴다");
    let get = |id: &str| flows.get(id).unwrap();

    for id in ["flow-plan", "flow-work", "flow-merge"] {
        assert_eq!(get(id).stage, FlowStage::Cancelled, "{id}");
        assert_eq!(get(id).attention, None, "{id}");
    }
    let conflict = get("flow-conflict");
    assert_eq!(
        conflict.stage,
        FlowStage::Merging,
        "충돌로 멈춘 합치기는 그대로"
    );
    assert_eq!(conflict.attention.as_deref(), Some("작업 2를 합치다 충돌"));
    let plan_review = get("flow-plan-review");
    assert_eq!(plan_review.stage, FlowStage::Gate1);
    assert!(plan_review.plan_review.unwrap().contains("FIT가 꺼져서"));
    let result_review = get("flow-result-review");
    assert_eq!(result_review.stage, FlowStage::Gate2);
    assert!(
        result_review
            .result_review
            .unwrap()
            .contains("FIT가 꺼져서")
    );
    assert_eq!(get("flow-gate2"), {
        let mut flow = base.clone();
        flow.id = "flow-gate2".into();
        flow.stage = FlowStage::Gate2;
        flow
    });
    assert_eq!(get("flow-merged").stage, FlowStage::Merged);

    // 바꾼 단계는 파일에도 남는다.
    let text = fs::read_to_string(dir.join("flow-plan.json")).unwrap();
    let saved: FlowSnapshot = serde_json::from_str(&text).unwrap();
    assert_eq!(saved.stage, FlowStage::Cancelled);
}

#[test]
fn 다시_켜도_작업_중이던_흐름은_합친_작업을_두고_꺼진_작업만_다시_하게_한다() {
    let fx = Fixture::new();
    let (flows, sessions) = fx.flows(vec![planner(&fx), worker(&fx, "worker-a", true)]);
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);

    // FIT가 꺼질 때: 1번 작업은 합쳐 두었고, 2번 작업자는 일하던 중이었다(그 세션은 이제 없다).
    let integration = fx.manager.open(&id).unwrap();
    write(&integration.path, "src/list.txt", "worker-a가 만듦\n");
    git(&integration.path, &["add", "-A"]);
    git(&integration.path, &["commit", "-q", "-m", "merge: 작업 1"]);
    let plan = gate1.plan.clone().unwrap();
    let flow_task = |task: &PlanTask, session: &str, state: TaskState| FlowTask {
        task: task.clone(),
        agent: choice("worker-a"),
        session_id: Some(session.into()),
        status: None,
        summary: None,
        branch: None,
        changed_files: Vec::new(),
        state,
        problem: None,
        attempts: Vec::new(),
        advice: None,
        usage: None,
        report: None,
    };
    let mut working = gate1.clone();
    working.stage = FlowStage::Working;
    working.tasks = vec![
        flow_task(&plan.tasks[0], "sess-done0000", TaskState::Merged),
        flow_task(&plan.tasks[1], "sess-gone0000", TaskState::Running),
    ];
    let dir = fx.store.with_file_name("flows");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(format!("{id}.json")),
        serde_json::to_string(&working).unwrap(),
    )
    .unwrap();

    // 작업마다 상태·ID가 없던 옛 기록 (Gate 2까지 간 흐름): 다 합친 것으로 읽고 ID를 붙인다.
    let mut legacy = serde_json::to_value({
        let mut flow = working.clone();
        flow.id = "flow-legacy".into();
        flow.stage = FlowStage::Gate2;
        flow
    })
    .unwrap();
    for task in legacy["tasks"].as_array_mut().unwrap() {
        let task = task.as_object_mut().unwrap();
        task.remove("state");
        task.remove("problem");
        task.remove("attempts");
        task["task"].as_object_mut().unwrap().remove("id");
    }
    fs::write(dir.join("flow-legacy.json"), legacy.to_string()).unwrap();

    let second = restarted(&fx, &sessions);
    assert_eq!(second.restore(dir), 2);
    let old = second.get("flow-legacy").unwrap();
    let states: Vec<(&str, TaskState)> = old
        .tasks
        .iter()
        .map(|t| (t.task.id.as_str(), t.state))
        .collect();
    assert_eq!(
        states,
        vec![("t1", TaskState::Merged), ("t2", TaskState::Merged)]
    );

    let stuck = wait_task(&second, &id, "t2");
    assert_eq!(stuck.stage, FlowStage::Working, "흐름은 끝내지 않는다");
    assert_eq!(task(&stuck, "t1").state, TaskState::Merged);
    assert_eq!(task(&stuck, "t2").state, TaskState::Failed);
    assert!(stuck.attention.unwrap().contains("작업 2"));

    second.retry_task(&id, "t2", RetryTask::default()).unwrap();
    let gate2 = wait_for(&second, &id, |s| s.stage == FlowStage::Gate2);
    assert_eq!(
        gate2.integration_files,
        vec!["src/cart.txt", "src/list.txt"]
    );
}

// ---- 의견 보내 다시 ----

/// 턴을 끝낸 뒤에도 살아 있는 가짜 AI: 진짜 터미널(입력은 무시)을 등록하고, 턴 끝을 알린 뒤 취소될 때까지 기다린다.
fn idle_agent(
    fx: &Fixture,
    id: &str,
    closed: Arc<std::sync::atomic::AtomicBool>,
    work: impl Fn(&Worktree) -> String + Send + Sync + 'static,
) -> Arc<dyn AgentAdapter> {
    use fit::control::terminal::{Terminal, TerminalSpec};
    use fit::harness::event::AgentEvent;
    use std::sync::atomic::Ordering;
    let terminals = fx.terminals.clone();
    fx.agent(id, move |run, wt| {
        let (program, args) = if cfg!(windows) {
            (
                "cmd",
                vec!["/c".to_string(), "ping -n 120 127.0.0.1 >nul".to_string()],
            )
        } else {
            ("sh", vec!["-c".to_string(), "sleep 120".to_string()])
        };
        let terminal = Terminal::spawn(&TerminalSpec::new(program, args, wt.path.clone()))?;
        terminals.insert(&run.session_id, terminal.clone());
        let reply = work(wt);
        run.listener.on_event(&AgentEvent::TurnCompleted {
            session_id: run.session_id.clone(),
            final_message: reply.clone(),
            turn_count: 1,
            timestamp: chrono::Utc::now(),
        });
        while !run.cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        terminal.kill();
        closed.store(true, Ordering::SeqCst);
        Ok(reply)
    })
}

#[test]
fn 의견을_보내면_이전_검토_세션을_닫고_의견이_안_먹히면_알린다() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fx = Fixture::new();
    let planner_closed = Arc::new(AtomicBool::new(false));
    let review_closed = Arc::new(AtomicBool::new(false));
    let planner = idle_agent(&fx, "planner-ai", planner_closed.clone(), |wt| {
        write(&wt.path, PLAN_FILE, PLAN);
        "계획 저장".into()
    });
    let reviewer = idle_agent(&fx, "review-ai", review_closed.clone(), |_wt| {
        "문제 없음".into()
    });
    let sessions = Arc::new(SessionManager::new(
        vec![planner, reviewer],
        noop_listener(),
        noop_broadcaster(),
    ));
    let flows = FlowManager::new(sessions, fx.registry.clone(), fx.terminals.clone(), None)
        .with_tick(Duration::from_millis(30))
        .with_ask_timeout(Duration::from_millis(500));

    let id = flows.start(new_flow(Some("review-ai"), None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    assert_eq!(gate1.plan_review.as_deref(), Some("문제 없음"));
    assert_eq!(gate1.sessions.len(), 2);
    assert!(
        flows.diff(&id).unwrap().files.is_empty(),
        "합치기 전 오케스트레이션 워크트리에는 바뀐 것이 없다"
    );

    let revised = flows
        .decide_gate1(
            &id,
            Gate1Decision::Revise {
                feedback: "작업을\n하나로   합쳐 주세요".into(),
            },
        )
        .unwrap();
    assert_eq!(revised.stage, FlowStage::Planning);
    assert_eq!(revised.plan_review_session, None);
    let deadline = Instant::now() + WAIT;
    while !review_closed.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "이전 검토 세션이 닫히지 않았다");
        thread::sleep(Duration::from_millis(20));
    }

    // 가짜 터미널은 입력을 무시하므로 새 턴이 시작되지 않는다 → 사람에게 알린다.
    let stuck = wait_for(&flows, &id, |s| s.attention.is_some());
    assert_eq!(stuck.stage, FlowStage::Planning);
    assert!(stuck.attention.unwrap().contains("의견을 받지 못한"));
    assert!(
        !planner_closed.load(Ordering::SeqCst),
        "계획 담당은 살아 있다"
    );

    flows.cancel(&id).unwrap();
    let deadline = Instant::now() + WAIT;
    while !planner_closed.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "취소하면 계획 담당도 닫힌다");
        thread::sleep(Duration::from_millis(20));
    }
}

// ---- 계획 읽기 ----

#[test]
fn 계획은_설명이_섞여도_json만_읽고_빈_작업은_거절한다() {
    let plan = parse_plan(PLAN).unwrap();
    assert_eq!(plan.summary, "목록과 장바구니");
    assert_eq!(plan.tasks[1].done_when, "담긴다");
    assert!(parse_plan("계획 없음").is_err());
    assert!(parse_plan(r#"{"tasks": []}"#).is_err());
    assert!(parse_plan(r#"{"tasks": [{"title": "  "}]}"#).is_err());
    let many: Vec<String> = (0..7).map(|i| format!(r#"{{"title": "t{i}"}}"#)).collect();
    assert!(parse_plan(&format!(r#"{{"tasks": [{}]}}"#, many.join(","))).is_err());
}

#[test]
fn 작업_id는_비었거나_겹치거나_못_쓰는_글자면_안_쓴_t번호로_붙인다() {
    let mut tasks: Vec<PlanTask> = ["t2", "", "t2", "목록", " api ", "x".repeat(17).as_str()]
        .iter()
        .map(|id| PlanTask {
            id: (*id).into(),
            title: "작업".into(),
            ..PlanTask::default()
        })
        .collect();
    assign_ids(&mut tasks);
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, vec!["t2", "t3", "t4", "t5", "api", "t6"]);
}

#[test]
fn 작업_순서는_없는_작업_자기_자신_순환_겹친_id면_거절하고_빈칸과_겹친_것은_정리한다() {
    let plan = |tasks: &str| parse_plan(&format!(r#"{{"tasks": [{tasks}]}}"#));
    let err = |tasks: &str| plan(tasks).unwrap_err();

    let tidy = plan(r#"{"title": "목록"}, {"title": "장바구니", "dependsOn": [" t1 ", "", "t1"]}"#)
        .unwrap();
    assert_eq!(
        tidy.tasks[1].depends_on,
        vec!["t1"],
        "ID가 없어도 순서대로 붙인 t번호로 가리킬 수 있다"
    );
    assert!(tidy.tasks[0].depends_on.is_empty());

    let missing = err(r#"{"id": "a", "title": "목록", "dependsOn": ["t9"]}"#);
    assert!(missing.contains("a") && missing.contains("t9"), "{missing}");
    assert!(err(r#"{"id": "a", "title": "목록", "dependsOn": ["a"]}"#).contains("자기 자신"));
    let cycle = err(r#"{"id": "a", "title": "목록", "dependsOn": ["c"]},
           {"id": "b", "title": "장바구니"},
           {"id": "c", "title": "결제", "dependsOn": ["a"]}"#);
    assert!(cycle.contains("순환") && cycle.contains("a, c"), "{cycle}");
    assert!(
        err(r#"{"id": "a", "title": "목록"}, {"id": " a", "title": "장바구니"}"#)
            .contains("겹칩니다")
    );
}

// ---- API ----

mod api {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use fit::control::web::build_app_full;
    use fit::control::worktree_service::WorktreeService;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn call(
        app: axum::Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
        origin: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        if let Some(origin) = origin {
            request = request.header("origin", origin);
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

    async fn wait_stage(app: &axum::Router, id: &str, stage: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let (status, body) =
                call(app.clone(), "GET", &format!("/api/flows/{id}"), None, None).await;
            assert_eq!(status, StatusCode::OK);
            if body["stage"] == stage {
                return body;
            }
            assert!(Instant::now() < deadline, "{stage}가 되지 않았다: {body}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn api로_흐름을_시작하고_두_gate를_결정하고_통합_타임라인을_본다() {
        let fx = Fixture::new();
        let terminals = TerminalRegistry::new();
        let app = build_app_full(
            vec![
                planner(&fx),
                worker(&fx, "worker-a", true),
                Arc::new(PlainAgent),
            ],
            noop_listener(),
            terminals.clone(),
            Some(WorktreeService::new(fx.registry.clone(), terminals)),
            None,
            Some(fx.registry.clone()),
        );

        let (status, body) = call(
            app.clone(),
            "POST",
            "/api/flows",
            Some(json!({ "goal": "목록 만들기", "planner": { "adapterId": "plain" } })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("이어서 시킬 수 없는 AI")
        );

        let (status, _) = call(
            app.clone(),
            "POST",
            "/api/flows",
            Some(json!({ "goal": "목록 만들기", "planner": { "adapterId": "planner-ai" } })),
            Some("https://evil.example"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = call(
            app.clone(),
            "POST",
            "/api/flows",
            Some(json!({ "goal": "목록 만들기", "planner": { "adapterId": "planner-ai" }, "planReviewer": null })),
            Some("http://127.0.0.1:8080"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["id"].as_str().unwrap().to_string();
        assert_eq!(body["stage"], "PLANNING");
        assert_eq!(body["integrationBranch"], format!("fit/{id}"));

        // 흐름이 쓰는 오케스트레이션 워크트리는 "정리할 워크트리"에서 지울 수 없다.
        for action in ["keep", "discard"] {
            let (status, body) = call(
                app.clone(),
                "POST",
                &format!("/api/worktrees/{id}/{action}"),
                None,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}: {body}");
            assert!(body["error"].as_str().unwrap().contains("오케스트레이션"));
        }
        assert!(fx.manager.open(&id).unwrap().path.is_dir());

        let gate1 = wait_stage(&app, &id, "GATE1").await;
        let mut tasks = gate1["plan"]["tasks"].as_array().unwrap().clone();
        assert_eq!(tasks[0]["id"], "t1");
        assert_eq!(tasks[1]["dependsOn"], json!([]), "순서가 없으면 빈 목록");
        for task in &mut tasks {
            task["agent"] = json!({ "adapterId": "worker-a" });
        }
        let mut unknown = tasks.clone();
        unknown[1]["dependsOn"] = json!(["t9"]);
        let (status, body) = call(
            app.clone(),
            "POST",
            &format!("/api/flows/{id}/gate1"),
            Some(json!({ "decision": "approve", "tasks": unknown })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("t9"), "{body}");
        let (status, _) = call(
            app.clone(),
            "POST",
            &format!("/api/flows/{id}/gate2"),
            Some(json!({ "decision": "merge" })),
            None,
        )
        .await;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "Gate 1 단계에서 Gate 2 결정은 안 된다"
        );

        let (status, body) = call(
            app.clone(),
            "POST",
            &format!("/api/flows/{id}/gate1"),
            Some(json!({ "decision": "approve", "tasks": tasks })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["stage"], "WORKING");
        assert_eq!(body["tasks"][0]["agent"]["adapterId"], "worker-a");

        wait_stage(&app, &id, "GATE2").await;
        let (status, body) = call(
            app.clone(),
            "POST",
            &format!("/api/flows/{id}/gate2"),
            Some(json!({ "decision": "merge" })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["stage"], "MERGED");
        assert!(fx.repo.join("src/list.txt").is_file());

        let (status, list) = call(app.clone(), "GET", "/api/flows", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list.as_array().unwrap().len(), 1);
        let (status, defaults) = call(app.clone(), "GET", "/api/flows/defaults", None, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(defaults["planner"]["adapterId"], "planner-ai");

        let (status, timeline) = call(
            app.clone(),
            "GET",
            &format!("/api/flows/{id}/timeline"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{timeline}");
        let timeline = timeline.as_array().unwrap();
        let first = &timeline[0];
        assert_eq!(first["source"], "FLOW");
        assert_eq!(first["kind"], "FLOW_STARTED");
        assert_eq!(first["role"], "사람");
        assert!(
            first["at"].is_string() && first["isError"] == false,
            "{first}"
        );
        let merged = timeline
            .iter()
            .find(|e| e["kind"] == "TASK_MERGED")
            .expect("작업을 합친 일이 보인다");
        assert_eq!(merged["taskId"], "t1", "{merged}");
        assert!(merged["sessionId"].is_string(), "{merged}");
        assert_eq!(timeline.last().unwrap()["kind"], "GATE2_MERGED");

        let (status, _) = call(app.clone(), "GET", "/api/flows/flow-없음", None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(app, "GET", "/api/flows/flow-없음/timeline", None, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn api로_멈춘_작업만_다시_한다() {
        let fx = Fixture::new();
        let terminals = TerminalRegistry::new();
        let broken = fx.agent("broken-ai", |_run, _wt| Err("CLI가 죽었어요".into()));
        let app = build_app_full(
            vec![planner(&fx), worker(&fx, "worker-a", true), broken],
            noop_listener(),
            terminals.clone(),
            Some(WorktreeService::new(fx.registry.clone(), terminals)),
            None,
            Some(fx.registry.clone()),
        );
        let (status, body) = call(
            app.clone(),
            "POST",
            "/api/flows",
            Some(json!({ "goal": "목록과 장바구니", "planner": { "adapterId": "planner-ai" } })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let id = body["id"].as_str().unwrap().to_string();
        let gate1 = wait_stage(&app, &id, "GATE1").await;
        let mut tasks = gate1["plan"]["tasks"].as_array().unwrap().clone();
        tasks[0]["agent"] = json!({ "adapterId": "worker-a" });
        tasks[1]["agent"] = json!({ "adapterId": "broken-ai" });
        let (status, body) = call(
            app.clone(),
            "POST",
            &format!("/api/flows/{id}/gate1"),
            Some(json!({ "decision": "approve", "tasks": tasks })),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let deadline = Instant::now() + WAIT;
        let stuck = loop {
            let (_, body) = call(app.clone(), "GET", &format!("/api/flows/{id}"), None, None).await;
            if body["tasks"][0]["state"] == "MERGED" && body["tasks"][1]["state"] == "FAILED" {
                break body;
            }
            assert!(Instant::now() < deadline, "작업이 멈추지 않았다: {body}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        assert_eq!(stuck["stage"], "WORKING");
        assert_eq!(stuck["tasks"][1]["task"]["id"], "t2");
        assert_eq!(stuck["tasks"][1]["advice"]["state"], "UNAVAILABLE");
        assert_eq!(stuck["tasks"][0]["advice"], Value::Null);
        assert!(
            stuck["tasks"][1]["problem"]
                .as_str()
                .unwrap()
                .contains("CLI가 죽었어요")
        );

        let task_uri = |task: &str, action: &str| format!("/api/flows/{id}/tasks/{task}/{action}");
        for (uri, body, origin, expected) in [
            (task_uri("t2", "redo"), None, None, StatusCode::NOT_FOUND),
            (
                task_uri("t2", "retry"),
                None,
                Some("https://evil.example"),
                StatusCode::FORBIDDEN,
            ),
            (task_uri("t1", "retry"), None, None, StatusCode::CONFLICT),
            (task_uri("t9", "skip"), None, None, StatusCode::NOT_FOUND),
            (
                task_uri("t2", "retry"),
                Some(json!({ "agent": { "adapterId": "ghost" } })),
                None,
                StatusCode::BAD_REQUEST,
            ),
            // 따를 리더 조언(다시 하기)이 없다 (이 리더는 이어서 시킬 수 없다).
            (
                task_uri("t2", "retry"),
                Some(json!({ "followAdvice": true })),
                None,
                StatusCode::CONFLICT,
            ),
        ] {
            let (status, reply) = call(app.clone(), "POST", &uri, body, origin).await;
            assert_eq!(status, expected, "{uri}: {reply}");
        }

        let (status, body) = call(
            app.clone(),
            "POST",
            &task_uri("t2", "retry"),
            Some(json!({ "agent": { "adapterId": "worker-a" } })),
            Some("http://127.0.0.1:8080"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["tasks"][1]["state"], "RUNNING");
        assert_eq!(
            body["tasks"][1]["attempts"][0]["agent"]["adapterId"],
            "broken-ai"
        );
        let gate2 = wait_stage(&app, &id, "GATE2").await;
        assert_eq!(gate2["tasks"][1]["state"], "MERGED");
    }
}

// ---- 작업 뒤 복기 (ADR-0010) ----

const REPORT: &str = r#"복기입니다:
{"decisions": [{"choice": "목록을 텍스트 파일로", "rejected": ["DB", "JSON"], "why": "아직 저장소가 없어서"}],
 "intents": [{"file": "./src/list.txt", "why": "목록 화면 글"}],
 "checks": ["상품이 0개일 때 빈 줄이 나오는지"]}"#;

#[test]
fn 작업자가_남긴_복기를_작업에_붙이고_바꾼_파일과_맞춰_보고_커밋에서는_뺀다() {
    let fx = Fixture::new();
    let prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = prompts.clone();
    let reporter = fx.agent("report-ai", move |run, wt| {
        seen.lock().unwrap().push(run.prompt.clone());
        write(&wt.path, "src/list.txt", "목록\n");
        write(&wt.path, "src/extra.txt", "덤\n");
        write(&wt.path, REPORT_FILE, REPORT);
        Ok("목록 완료".into())
    });
    let review = Arc::new(Mutex::new(String::new()));
    let reviewed = review.clone();
    let result_reviewer = fx.agent("result-ai", move |run, _wt| {
        *reviewed.lock().unwrap() = run.prompt.clone();
        Ok("문제 없음".into())
    });
    let (flows, _) = fx.flows(vec![
        planner(&fx),
        reporter,
        result_reviewer,
        worker(&fx, "worker-b", false),
    ]);
    let id = flows.start(new_flow(None, Some("result-ai"))).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["report-ai", "worker-b"]))
        .unwrap();
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);

    assert!(
        prompts.lock().unwrap()[0].contains(REPORT_FILE),
        "작업자에게 복기를 남기라고 한다"
    );
    let done = task(&gate2, "t1");
    let report = done.report.clone().unwrap();
    assert_eq!(report.missing, None);
    assert_eq!(
        report.decisions,
        vec![ReportDecision {
            choice: "목록을 텍스트 파일로".into(),
            rejected: "DB, JSON".into(),
            why: "아직 저장소가 없어서".into(),
        }]
    );
    assert_eq!(
        report.intents,
        vec![ReportIntent {
            file: "./src/list.txt".into(),
            why: "목록 화면 글".into(),
        }]
    );
    assert_eq!(report.checks, vec!["상품이 0개일 때 빈 줄이 나오는지"]);
    assert_eq!(
        report.unexplained,
        vec!["src/extra.txt"],
        "바꿨는데 의도를 안 적은 파일을 FIT가 찾는다"
    );
    assert_eq!(
        done.changed_files,
        vec!["src/extra.txt", "src/list.txt"],
        "복기 파일은 커밋하지 않는다"
    );
    assert!(
        !gate2
            .integration_files
            .iter()
            .any(|f| f.starts_with(".fit")),
        "{:?}",
        gate2.integration_files
    );
    assert_eq!(done.summary.as_deref(), Some("목록 완료"));
    // 복기를 안 남겼고 다시 물을 수도 없는 작업자(한 번 답하고 끝나는 가짜)는 없다고 남는다.
    let missing = task(&gate2, "t2").report.clone().unwrap();
    assert!(
        missing
            .missing
            .as_deref()
            .is_some_and(|m| m.contains("남기지 않았어요") && m.contains("다시 묻지 못했어요")),
        "{missing:?}"
    );

    let review = review.lock().unwrap().clone();
    for part in [
        "목록을 텍스트 파일로 (버림: DB, JSON) — 아직 저장소가 없어서",
        "의도를 안 적은 파일: src/extra.txt",
        "상품이 0개일 때 빈 줄이 나오는지",
        "[t2 ",
        "복기 없음",
        "실제 변경과 맞는지",
    ] {
        assert!(review.contains(part), "{part}: {review}");
    }

    flows.decide_gate2(&id, Gate2Decision::Merge).unwrap();
    let body = git(&fx.repo, &["log", "-1", "--format=%B"]);
    for part in [
        "작업자가 정한 것 (FIT 복기)",
        "목록을 텍스트 파일로 (버림: DB, JSON) — 아직 저장소가 없어서",
        "확인할 곳",
        "상품이 0개일 때 빈 줄이 나오는지",
    ] {
        assert!(body.contains(part), "{part}: {body}");
    }
    assert!(
        !fx.repo.join(REPORT_FILE).exists(),
        "복기 파일은 합치지 않는다"
    );
}

/// 메시지로 이어서 시킬 수 있는 가짜 작업자. 처음에는 프롬프트의 고칠 파일만 쓰고 "목록 완료"로 답하고 기다린다.
/// 메시지를 받으면 `answer(메시지, 작업 폴더)`가 돌려준 답으로 턴을 하나 더 끝낸다 (`None`이면 답하지 않는다).
struct MessageWorker {
    id: String,
    manager: Arc<WorktreeManager>,
    runs: Mutex<LeaderRuns>,
    received: Arc<Mutex<Vec<String>>>,
    answer: Box<Answer>,
}

impl AgentAdapter for MessageWorker {
    fn id(&self) -> &str {
        &self.id
    }
    fn display_name(&self) -> &str {
        &self.id
    }
    fn description(&self) -> &str {
        "테스트용 메시지 작업자"
    }
    fn accepts_messages(&self) -> bool {
        true
    }
    fn send_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        self.received.lock().unwrap().push(text.to_string());
        let (listener, path) = self
            .runs
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .ok_or("세션 없음")?;
        let Some(reply) = (self.answer)(text, &path) else {
            return Ok(());
        };
        let session = session_id.to_string();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            listener.on_event(&AgentEvent::TurnStarted {
                session_id: session.clone(),
                turn_index: 2,
                timestamp: chrono::Utc::now(),
            });
            listener.on_event(&AgentEvent::TurnCompleted {
                session_id: session,
                final_message: reply,
                turn_count: 2,
                timestamp: chrono::Utc::now(),
            });
        });
        Ok(())
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let wt = self
            .manager
            .create_from(&run.session_id, run.base_ref.as_deref())?;
        work(&run, &wt, &self.id, false)?;
        self.runs.lock().unwrap().insert(
            run.session_id.clone(),
            (run.listener.clone(), wt.path.clone()),
        );
        run.listener.on_event(&AgentEvent::TurnCompleted {
            session_id: run.session_id.clone(),
            final_message: "목록 완료".into(),
            turn_count: 1,
            timestamp: chrono::Utc::now(),
        });
        while !run.cancel.load(std::sync::atomic::Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(AgentLoopResult {
            status: LoopStatus::Completed,
            message: "끝".into(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

fn message_worker(
    fx: &Fixture,
    id: &str,
    received: Arc<Mutex<Vec<String>>>,
    answer: impl Fn(&str, &Path) -> Option<String> + Send + Sync + 'static,
) -> Arc<dyn AgentAdapter> {
    Arc::new(MessageWorker {
        id: id.to_string(),
        manager: fx.manager.clone(),
        runs: Mutex::new(HashMap::new()),
        received,
        answer: Box::new(answer),
    })
}

#[test]
fn 복기를_남기지_않은_작업자에게_한_번만_더_묻고_답이_없으면_기다리지_않고_합친다() {
    let fx = Fixture::new();
    let late_received = Arc::new(Mutex::new(Vec::new()));
    let late = message_worker(&fx, "late-ai", late_received.clone(), |_text, wt| {
        write(
            wt,
            REPORT_FILE,
            r#"{"decisions": ["목록은 글로"], "intents": {"src\\list.txt": "목록"}, "checks": []}"#,
        );
        Some("복기를 남겼어요".into())
    });
    let silent_received = Arc::new(Mutex::new(Vec::new()));
    let silent = message_worker(&fx, "silent-ai", silent_received.clone(), |_text, _wt| None);
    let sessions = Arc::new(SessionManager::new(
        vec![planner(&fx), late, silent],
        noop_listener(),
        noop_broadcaster(),
    ));
    let flows = FlowManager::new(sessions, fx.registry.clone(), fx.terminals.clone(), None)
        .with_tick(Duration::from_millis(30))
        .with_ask_timeout(Duration::from_millis(500));
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["late-ai", "silent-ai"]))
        .unwrap();
    let gate2 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);

    // 다시 물어서 받은 복기
    let late_task = task(&gate2, "t1");
    assert_eq!(late_task.state, TaskState::Merged);
    let report = late_task.report.clone().unwrap();
    assert_eq!(report.missing, None, "{report:?}");
    assert_eq!(report.decisions[0].choice, "목록은 글로");
    assert_eq!(
        report.unexplained,
        Vec::<String>::new(),
        "\\ 경로도 같은 파일로 본다"
    );
    assert_eq!(
        late_task.summary.as_deref(),
        Some("목록 완료"),
        "요약은 일을 끝낸 턴의 답이다"
    );
    {
        let received = late_received.lock().unwrap();
        assert_eq!(received.len(), 1, "한 번만 묻는다: {received:?}");
        assert!(!received[0].contains('\n'), "한 줄로 보낸다");
        assert!(received[0].contains(REPORT_FILE), "{}", received[0]);
    }

    // 다시 물었는데 답하지 않으면 기다리지 않고 복기 없이 합친다.
    let silent_task = task(&gate2, "t2");
    assert_eq!(silent_task.state, TaskState::Merged);
    let missing = silent_task.report.clone().unwrap();
    assert!(
        missing
            .missing
            .as_deref()
            .is_some_and(|m| m.contains("답하지 않았어요")),
        "{missing:?}"
    );
    assert_eq!(silent_received.lock().unwrap().len(), 1);
}

#[test]
fn 복기_파일은_여러_모양을_읽고_개수와_길이를_줄인다() {
    let long = "가".repeat(400);
    let text = format!(
        r#"복기: {{"report": {{"decisions": ["a", "b", "c", "d", "e", "f", {{"decision": "g"}}], "intents": {{"src\\a.rs": "A", ".fit\\report.json": "다시 물어서 남김"}}, "checks": [{{"text": "{long}"}}, "", "둘"]}}}}"#
    );
    let report = parse_report(&text).unwrap();
    assert_eq!(report.decisions.len(), 5, "판단은 5개까지");
    assert_eq!(report.decisions[0].choice, "a");
    assert_eq!(
        report.intents,
        vec![ReportIntent {
            file: "src\\a.rs".into(),
            why: "A".into(),
        }],
        "복기 파일 자신은 바꾼 파일로 치지 않는다"
    );
    assert_eq!(report.checks.len(), 2, "빈 글은 뺀다");
    assert_eq!(report.checks[0].chars().count(), 301, "300자 + …");
    assert!(report.checks[0].ends_with('…'));
    assert_eq!(report.checks[1], "둘");

    // 정한 게 없으면 빈 목록 — 그것도 복기다.
    let empty = parse_report(r#"{"decisions": [], "intents": [], "checks": []}"#).unwrap();
    assert!(empty.decisions.is_empty() && empty.intents.is_empty() && empty.missing.is_none());

    assert!(parse_report("복기 없음").is_err());
    assert!(parse_report(r#"{"decisions": ["#).is_err());
}

// ---- 통합 타임라인 ----

/// `expected`가 `kinds` 안에 이 순서대로 (사이에 다른 것이 끼어도) 들어 있는지.
fn in_order(kinds: &[&str], expected: &[&str]) -> bool {
    let mut rest = kinds.iter();
    expected.iter().all(|want| rest.any(|kind| kind == want))
}

/// 도구를 한 번 돌린 기록을 남긴다 (`ok`가 아니면 실패). 가짜 AI는 턴 끝 기록(`TurnCompleted`)을 남기지 않아서
/// 세션 기록이 타임라인에 들어가는지는 이걸로 본다.
fn ran_tool(run: &AdapterRun, output: &str, ok: bool) {
    run.listener.on_event(&AgentEvent::ToolExecuted {
        session_id: run.session_id.clone(),
        tool_call_id: "call-1".into(),
        tool_name: "Bash".into(),
        output: output.into(),
        is_error: !ok,
        duration_ms: 0,
        call_key: None,
        test: None,
        timestamp: chrono::Utc::now(),
    });
}

/// 계획을 쓰기 전에 도구 하나가 실패하는 리더.
fn stumbling_planner(fx: &Fixture) -> Arc<dyn AgentAdapter> {
    fx.agent("planner-ai", |run, wt| {
        ran_tool(run, "실패 · Exit code 1 · ls docs", false);
        ran_tool(run, "ls", true);
        write(&wt.path, PLAN_FILE, PLAN);
        Ok("두 작업으로 나눴어요".into())
    })
}

fn flow_kinds(timeline: &[TimelineEntry]) -> Vec<&str> {
    timeline
        .iter()
        .filter(|e| e.source == TimelineSource::Flow)
        .map(|e| e.kind.as_str())
        .collect()
}

#[test]
fn 통합_타임라인은_리더부터_gate2까지_역할마다의_핵심_사건을_시간순_하나로_합친다() {
    let fx = Fixture::new();
    // 두 작업 모두 README를 고쳐 뒤에 끝난 작업이 충돌한다. 목록 작업은 미룬 명령도 남긴다.
    let clash = fx.agent("clash-ai", |run, wt| {
        if run.prompt.contains("고칠 파일: src/list.txt") {
            defer(run, "Bash", "npm install left-pad");
        }
        ran_tool(run, "실패 · Exit code 1 · git status", false);
        write(&wt.path, "README.md", &format!("{}\n", run.session_id));
        Ok("README 고침".into())
    });
    let plan_reviewer = fx.agent("review-ai", |run, _wt| {
        ran_tool(run, "실패 · Exit code 1 · cat 없음.md", false);
        Ok("계획 좋아요".into())
    });
    let result_reviewer = fx.agent("result-ai", |run, _wt| {
        ran_tool(run, "테스트 실패 · cargo test", false);
        Ok("결과 좋아요".into())
    });
    let (flows, _) = fx.flows(vec![
        stumbling_planner(&fx),
        plan_reviewer,
        clash,
        result_reviewer,
    ]);
    let id = flows
        .start(new_flow(Some("review-ai"), Some("result-ai")))
        .unwrap()
        .id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    flows
        .decide_gate1(&id, approve(&gate1, &["clash-ai", "clash-ai"]))
        .unwrap();
    // 충돌한 작업에 리더 조언(받지 못함 포함)까지 붙은 뒤에 다시 시킨다.
    let stuck = wait_for(&flows, &id, |s| {
        s.tasks.iter().all(|t| {
            t.state == TaskState::Merged
                || (t.state == TaskState::Conflict
                    && t.advice
                        .as_ref()
                        .is_some_and(|a| a.state != AdviceState::Asking))
        })
    });
    let conflicted = stuck
        .tasks
        .iter()
        .find(|t| t.state == TaskState::Conflict)
        .expect("하나는 충돌")
        .clone();
    let retried = flows
        .retry_task(&id, &conflicted.task.id, RetryTask::default())
        .unwrap();
    let new_session = task(&retried, &conflicted.task.id).session_id.clone();
    wait_for(&flows, &id, |s| s.stage == FlowStage::Gate2);
    flows.decide_gate2(&id, Gate2Decision::Merge).unwrap();

    let timeline = flows.timeline(&id).unwrap();
    assert!(
        timeline.windows(2).all(|w| w[0].at <= w[1].at),
        "시간순이다: {timeline:#?}"
    );
    let kinds = flow_kinds(&timeline);
    assert!(
        in_order(
            &kinds,
            &[
                "FLOW_STARTED",
                "PLAN_READY",
                "PLAN_REVIEWED",
                "GATE1_APPROVED",
                "TASK_STARTED",
                "TASK_STARTED",
                "TASK_REPORTED",
                "TASK_MERGED",
                "TASK_REPORTED",
                "TASK_CONFLICT",
                "TASK_RETRIED",
                "TASK_MERGED",
                "WORK_FINISHED",
                "RESULT_REVIEWED",
                "GATE2_MERGED",
            ]
        ),
        "{kinds:?}"
    );
    let find = |kind: &str| timeline.iter().find(|e| e.kind == kind).unwrap();

    // 누가 했는지: 사람의 결정, 리더·검토 담당, 작업은 그 작업의 담당 이름과 ID.
    assert_eq!(find("GATE1_APPROVED").role, "사람");
    assert_eq!(find("PLAN_READY").role, "리더");
    assert_eq!(find("PLAN_REVIEWED").role, "계획 검토");
    assert!(find("PLAN_REVIEWED").summary.contains("계획 좋아요"));
    assert_eq!(find("RESULT_REVIEWED").role, "결과 검토");
    let conflict = find("TASK_CONFLICT");
    assert_eq!(conflict.role, conflicted.task.role);
    assert_eq!(
        conflict.task_id.as_deref(),
        Some(conflicted.task.id.as_str())
    );
    assert_eq!(conflict.session_id, conflicted.session_id);
    assert!(
        conflict.is_error && conflict.summary.contains("README.md"),
        "{conflict:?}"
    );
    let retry = find("TASK_RETRIED");
    assert_eq!(retry.role, "사람");
    assert_eq!(
        retry.session_id, new_session,
        "다시 시켜 띄운 세션을 가리킨다"
    );
    assert!(find("TASK_REPORTED").summary.contains("복기 없음"));
    assert!(
        timeline
            .iter()
            .any(|e| e.kind == "ADVICE_UNAVAILABLE" || e.kind == "ADVICE_READY"),
        "멈춘 작업의 리더 조언도 보인다: {kinds:?}"
    );

    // 참여 세션의 핵심 기록: 미룬 명령은 그 작업 이름으로, 지난 시도의 기록도 그 작업으로 붙는다.
    let deferred = timeline
        .iter()
        .find(|e| e.source == TimelineSource::Session && e.kind == "ToolDeferred")
        .expect("미룬 명령이 보인다");
    let list_task = retried
        .tasks
        .iter()
        .find(|t| t.task.files.contains(&"src/list.txt".to_string()))
        .unwrap();
    assert_eq!(
        deferred.task_id.as_deref(),
        Some(list_task.task.id.as_str())
    );
    assert_eq!(deferred.role, list_task.task.role);
    assert!(
        deferred.summary.contains("npm install left-pad"),
        "{deferred:?}"
    );
    let deferred_at = timeline
        .iter()
        .position(|e| e.kind == "ToolDeferred")
        .unwrap();
    let approved_at = timeline
        .iter()
        .position(|e| e.kind == "GATE1_APPROVED")
        .unwrap();
    assert!(
        approved_at < deferred_at,
        "흐름 사건과 세션 기록이 시간순으로 섞인다"
    );
    let old_attempt: Vec<&TimelineEntry> = timeline
        .iter()
        .filter(|e| e.source == TimelineSource::Session && e.session_id == conflicted.session_id)
        .collect();
    assert!(!old_attempt.is_empty());
    assert!(
        old_attempt
            .iter()
            .all(|e| e.task_id.as_deref() == Some(conflicted.task.id.as_str())),
        "{old_attempt:#?}"
    );
    for role in ["리더", "계획 검토", "결과 검토"] {
        assert!(
            timeline.iter().any(|e| e.source == TimelineSource::Session
                && e.kind == "ToolExecuted"
                && e.is_error
                && e.role == role),
            "{role}의 도구 실패가 보인다: {timeline:#?}"
        );
    }
    assert!(
        !timeline
            .iter()
            .any(|e| e.kind == "ToolExecuted" && !e.is_error),
        "잘 된 도구 실행 같은 자잘한 기록은 넣지 않는다"
    );
}

#[test]
fn 흐름_사건은_기록에_남아_다시_켜도_이어지고_옛_흐름은_시작_시각으로_시작한다() {
    let fx = Fixture::new();
    let dir = fx.store.with_file_name("flows");
    let (flows, sessions) = fx.flows(vec![stumbling_planner(&fx)]);
    flows.restore(dir.clone());
    let id = flows.start(new_flow(None, None)).unwrap().id;
    let gate1 = wait_for(&flows, &id, |s| s.stage == FlowStage::Gate1);
    let kinds: Vec<_> = gate1.events.iter().map(|e| e.kind).collect();
    assert_eq!(kinds.len(), 2, "{kinds:?}");

    // 다시 켜도 남긴 사건이 그대로이고, 사람 차례라 "다시 켬"은 남기지 않는다.
    let second = restarted(&fx, &sessions);
    second.restore(dir.clone());
    assert_eq!(second.get(&id).unwrap().events, gate1.events);
    let cancelled = second.cancel(&id).unwrap();
    let last = cancelled.events.last().unwrap();
    assert_eq!(last.role, "사람");
    assert_eq!(last.summary, "흐름 종료 · 계획 승인 차례에서");
    assert_eq!(
        flow_kinds(&second.timeline(&id).unwrap()),
        vec!["FLOW_STARTED", "PLAN_READY", "FLOW_CANCELLED"]
    );

    // AI가 돌던 단계에서 꺼졌으면 다시 켤 때 그 일을 남긴다.
    let mut planning = cancelled.clone();
    planning.id = "flow-planning".into();
    planning.stage = FlowStage::Planning;
    fs::write(
        dir.join("flow-planning.json"),
        serde_json::to_string(&planning).unwrap(),
    )
    .unwrap();
    // 흐름 사건을 남기기 전의 옛 기록
    let mut legacy = serde_json::to_value({
        let mut flow = cancelled.clone();
        flow.id = "flow-legacy".into();
        flow
    })
    .unwrap();
    legacy.as_object_mut().unwrap().remove("events");
    fs::write(dir.join("flow-legacy.json"), legacy.to_string()).unwrap();

    let third = restarted(&fx, &sessions);
    assert_eq!(third.restore(dir), 3);
    let restarted_event = third.get("flow-planning").unwrap().events.pop().unwrap();
    assert_eq!(
        restarted_event.summary,
        "FIT를 다시 켬 · 계획 세우는 중 → 종료됨"
    );
    assert!(restarted_event.is_error);

    let old = third.timeline("flow-legacy").unwrap();
    assert_eq!(flow_kinds(&old), vec!["FLOW_STARTED"]);
    assert_eq!(old[0].at, cancelled.created_at, "시작 시각으로 만든다");
    assert!(old[0].summary.contains("상품 목록과 장바구니 만들기"));
    assert!(
        old.iter()
            .any(|e| e.source == TimelineSource::Session && e.role == "리더"),
        "세션 기록은 옛 흐름에도 들어간다"
    );
}
