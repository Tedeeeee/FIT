//! Antigravity(`agy`) 터미널 세션 테스트: 실행 인자, 작업 폴더 hook 파일, hook 입력 변환, `fit agy-hook` 판단,
//! 그리고 FIT가 써 넣은 hook 파일이 변경 보기·커밋에 섞이지 않는지.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use fit::control::adapter::{agy_args, agy_resume_args, write_agy_hooks};
use fit::control::hooks::{
    AGY_ENV_NO_WAIT, AGY_HOOKS_FILE, AGY_HOOKS_NAME, agy_hook_spec, agy_last_answer, agy_to_claude,
    map_hook,
};
use fit::control::worktree::WorktreeManager;
use fit::harness::event::AgentEvent;
use serde_json::{Value, json};
use tempfile::TempDir;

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

#[test]
fn agy는_모델과_첫_프롬프트를_대화형으로_넘기고_이어_가기는_continue다() {
    assert_eq!(
        agy_args(Some("gemini-4-hydrogen-low"), "-로 시작하는 일"),
        vec!["--model", "gemini-4-hydrogen-low", "-i", "-로 시작하는 일"]
    );
    assert_eq!(agy_args(None, "일"), vec!["-i", "일"]);
    assert_eq!(
        agy_resume_args(Some("gemini-4-neon-low"), None),
        vec!["--continue", "--model", "gemini-4-neon-low"]
    );
    assert_eq!(
        agy_resume_args(None, Some("conv-1")),
        vec!["--conversation", "conv-1"],
        "대화 ID를 알면 그 대화를 연다 (원본 폴더는 여러 세션이 같이 쓴다)"
    );
}

#[test]
fn hook_파일은_fit_묶음만_더하고_원래_있던_hook은_남긴다() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(AGY_HOOKS_FILE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"lint": {"Stop": [{"command": "lint.cmd"}]}}"#).unwrap();

    let spec = agy_hook_spec(Path::new(r"C:\Program Files\fit\fit.exe"));
    write_agy_hooks(dir.path(), spec).unwrap();
    let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert!(written["lint"].is_object(), "저장소의 hook은 그대로");
    let fit = &written[AGY_HOOKS_NAME];
    for event in ["PreInvocation", "Stop"] {
        assert!(fit[event][0]["command"].is_string(), "{event}");
    }
    for event in ["PreToolUse", "PostToolUse"] {
        assert_eq!(fit[event][0]["matcher"], "*");
    }
    let command = fit["Stop"][0]["command"].as_str().unwrap();
    assert_eq!(
        command, r#""C:\Program Files\fit\fit.exe" agy-hook"#,
        "세션 정보는 환경값으로 넘겨 파일 하나를 여러 세션이 같이 쓴다. 바깥은 agy가 감싸므로 경로만 따옴표로"
    );
}

#[test]
fn agy_hook_입력을_fit가_읽는_모양으로_바꾼다() {
    let start = agy_to_claude(
        &json!({ "hookEventName": "PreInvocation", "invocationNum": 0, "cwd": "C:/wt" }),
    )
    .unwrap();
    assert_eq!(start["hook_event_name"], "UserPromptSubmit");
    assert_eq!(start["cwd"], "C:/wt");
    assert!(
        agy_to_claude(&json!({ "hookEventName": "PreInvocation", "invocationNum": 2 })).is_none(),
        "턴 안의 모델 호출마다 오므로 첫 번째만 턴 시작"
    );

    let command = agy_to_claude(&json!({
        "hookEventName": "PostToolUse",
        "toolCall": { "id": "t1", "name": "run_command", "args": { "CommandLine": "git status" } }
    }))
    .unwrap();
    assert_eq!(command["tool_name"], "Bash");
    assert_eq!(command["tool_input"]["command"], "git status");

    let elsewhere = agy_to_claude(&json!({
        "hookEventName": "PreToolUse",
        "toolCall": { "name": "run_command", "args": { "CommandLine": "rm a.txt", "Cwd": "C:/other" } }
    }))
    .unwrap();
    assert_eq!(
        elsewhere["tool_input"]["cwd"], "C:/other",
        "명령을 돌릴 폴더도 넘겨 안전장치가 그 기준으로 본다"
    );

    let write = agy_to_claude(&json!({
        "hookEventName": "PreToolUse",
        "toolCall": { "id": "t2", "name": "write_file", "args": { "Path": "C:/wt/a.txt", "Content": "x" } }
    }))
    .unwrap();
    assert_eq!(write["tool_name"], "Write");
    assert_eq!(write["tool_input"]["file_path"], "C:/wt/a.txt");

    let read = agy_to_claude(&json!({
        "hookEventName": "PreToolUse",
        "toolCall": { "name": "view_file", "args": { "AbsolutePath": "C:/wt/.env" } }
    }))
    .unwrap();
    assert_eq!(read["tool_name"], "Read");

    assert!(
        agy_to_claude(&json!({ "hookEventName": "Stop", "fullyIdle": false })).is_none(),
        "아직 이어서 일하는 중인 멈춤은 턴 끝이 아니다"
    );
}

#[test]
fn agy_도구가_실패하면_실패_hook으로_바꿔_실패_기록이_된다() {
    // 실제 agy에서 받은 모양: 명령이 실패해도 error는 비어 있고 result 첫 줄에 종료 코드가 있다.
    let call = json!({ "id": "c1", "name": "run_command", "args": { "CommandLine": "node --no-such-flag-xyz" } });
    let failed = agy_to_claude(&json!({
        "hookEventName": "PostToolUse",
        "toolCall": call,
        "error": "",
        "result": "Command exited with code 1.\n\nCommand output:\nnode.exe: bad option: --no-such-flag-xyz",
    }))
    .unwrap();
    assert_eq!(failed["hook_event_name"], "PostToolUseFailure");
    assert_eq!(failed["error"], "Exit code 1");
    match map_hook("s1", &failed, 1) {
        Some(AgentEvent::ToolExecuted {
            output, is_error, ..
        }) => {
            assert!(is_error);
            assert_eq!(output, "실패 · Exit code 1 · node --no-such-flag-xyz");
        }
        other => panic!("{other:?}"),
    }

    let ok = agy_to_claude(&json!({
        "hookEventName": "PostToolUse",
        "toolCall": call,
        "error": "",
        "result": "Command exited with code 0.\n\nNo output from the command.",
    }))
    .unwrap();
    assert_eq!(ok["hook_event_name"], "PostToolUse", "종료 코드 0은 성공");

    let tool_error = agy_to_claude(&json!({
        "hookEventName": "PostToolUse",
        "toolCall": { "name": "view_file", "args": { "AbsolutePath": "C:/wt/없는파일.txt" } },
        "error": "file not found",
    }))
    .unwrap();
    assert_eq!(tool_error["hook_event_name"], "PostToolUseFailure");
    assert_eq!(tool_error["error"], "file not found");
}

#[test]
fn agy_테스트_명령은_결과_글로_통과_실패를_본다() {
    let test_call = json!({ "id": "c2", "name": "run_command", "args": { "CommandLine": "npm test 2>&1 | Select-Object -Last 5" } });
    let piped = agy_to_claude(&json!({
        "hookEventName": "PostToolUse",
        "toolCall": test_call,
        "error": "",
        "result": "Command exited with code 0.\n\nCommand output:\nTests:       1 failed, 2 passed, 3 total",
    }))
    .unwrap();
    assert_eq!(piped["hook_event_name"], "PostToolUse");
    match map_hook("s1", &piped, 1) {
        Some(AgentEvent::ToolExecuted {
            test: Some(run), ..
        }) => assert_eq!(
            run.passed,
            Some(false),
            "종료 코드는 0이지만 출력에 실패가 보인다"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn 턴_끝에는_대화_기록의_마지막_답을_담는다() {
    let dir = TempDir::new().unwrap();
    let transcript = dir.path().join("transcript_full.jsonl");
    let lines = [
        json!({ "source": "USER", "type": "USER_INPUT", "content": "일해 줘" }),
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "중간 답" }),
        json!({ "source": "MODEL", "type": "GENERIC", "status": "ERROR", "content": "도구 오류" }),
        json!({ "source": "MODEL", "type": "PLANNER_RESPONSE", "content": "  다 했어요  " }),
    ];
    let text: Vec<String> = lines.iter().map(Value::to_string).collect();
    fs::write(&transcript, text.join("\n")).unwrap();
    assert_eq!(agy_last_answer(&transcript).as_deref(), Some("다 했어요"));

    let stop = agy_to_claude(&json!({
        "hookEventName": "Stop",
        "fullyIdle": true,
        "transcriptPath": transcript.to_string_lossy()
    }))
    .unwrap();
    assert_eq!(stop["hook_event_name"], "Stop");
    assert_eq!(stop["last_assistant_message"], "다 했어요");
}

fn run_agy_hook(payload: &Value) -> Value {
    run_agy_hook_with(&[], payload)
}

fn run_agy_hook_with(env: &[(&str, &str)], payload: &Value) -> Value {
    let worktree = if cfg!(windows) {
        r"C:\wt\sess-1"
    } else {
        "/wt/sess-1"
    };
    let mut child = Command::new(env!("CARGO_BIN_EXE_fit"))
        // 받는 곳이 없는 주소: 알리기는 조용히 실패하고 판단만 본다.
        .args([
            "agy-hook",
            worktree,
            "http://127.0.0.1:9/api/hooks/sess-1",
            "tok",
        ])
        .env_remove(AGY_ENV_NO_WAIT)
        .envs(env.iter().copied())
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
    assert!(output.status.success());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn pre_tool(name: &str, args: Value) -> Value {
    let cwd = if cfg!(windows) {
        r"C:\wt\sess-1"
    } else {
        "/wt/sess-1"
    };
    json!({ "hookEventName": "PreToolUse", "cwd": cwd, "toolCall": { "id": "t", "name": name, "args": args } })
}

#[test]
fn fit_agy_hook은_허락_막음_사람_확인을_agy_말로_답한다() {
    let decision = |payload: Value| {
        run_agy_hook(&payload)["decision"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    assert_eq!(
        decision(pre_tool(
            "run_command",
            json!({ "CommandLine": "git status" })
        )),
        "allow"
    );
    assert_eq!(
        decision(pre_tool("write_file", json!({ "Path": "a.txt" }))),
        "allow"
    );
    assert_eq!(
        decision(pre_tool(
            "run_command",
            json!({ "CommandLine": "git push origin main" })
        )),
        "deny"
    );
    assert_eq!(
        decision(pre_tool("write_file", json!({ "Path": "../outside.txt" }))),
        "deny"
    );
    assert_eq!(
        decision(pre_tool("view_file", json!({ "AbsolutePath": ".env" }))),
        "deny"
    );
    assert_eq!(
        decision(pre_tool(
            "run_command",
            json!({ "CommandLine": "rm -rf ../outside" })
        )),
        "deny",
        "명령으로 작업 폴더 밖을 지우면 막는다"
    );

    let ask = run_agy_hook(&pre_tool(
        "run_command",
        json!({ "CommandLine": "rm -rf build" }),
    ));
    assert_eq!(
        ask["decision"], "force_ask",
        "캐시된 허락도 무시하고 매번 사람에게"
    );
    assert!(ask["reason"].as_str().unwrap().contains("사람 확인"));

    assert_eq!(
        run_agy_hook(&json!({ "hookEventName": "PostInvocation" })),
        json!({}),
        "판단이 필요 없는 hook은 빈 답"
    );
    assert_eq!(run_agy_hook(&json!("깨진 입력")), json!({}));
}

#[test]
fn 사람을_기다리지_않는_agy_세션은_사람_확인_명령을_묻지_않고_거절한다() {
    let no_wait = [(AGY_ENV_NO_WAIT, "1")];
    let remove = pre_tool("run_command", json!({ "CommandLine": "rm -rf build" }));
    let deferred = run_agy_hook_with(&no_wait, &remove);
    assert_eq!(deferred["decision"], "deny", "force_ask 대신 거절");
    let reason = deferred["reason"].as_str().unwrap();
    assert!(
        reason.contains("사람 확인") && reason.contains("기다리지 않아서"),
        "{reason}"
    );

    assert_eq!(
        run_agy_hook_with(
            &no_wait,
            &pre_tool("run_command", json!({ "CommandLine": "git status 2>&1" }))
        )["decision"],
        "allow"
    );
    let push = run_agy_hook_with(
        &no_wait,
        &pre_tool(
            "run_command",
            json!({ "CommandLine": "git push origin main" }),
        ),
    );
    assert_eq!(push["decision"], "deny");
    assert!(!push["reason"].as_str().unwrap().contains("기다리지 않아서"));
    assert_eq!(
        run_agy_hook_with(&[(AGY_ENV_NO_WAIT, "")], &remove)["decision"],
        "force_ask",
        "빈 값은 꺼진 것"
    );
}

#[test]
fn fit가_써_넣은_hook_파일은_변경_보기와_커밋에_섞이지_않는다() {
    let dir = TempDir::new().unwrap();
    let root = dunce::canonicalize(dir.path()).unwrap();
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "FIT 테스트"]);
    git(&repo, &["config", "user.email", "fit-test@localhost"]);
    fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let manager = WorktreeManager::new(&repo, &root.join("worktrees")).unwrap();
    let wt = manager.create_from("sess-agy", None).unwrap();

    write_agy_hooks(&wt.path, json!({ "Stop": [] })).unwrap();
    assert!(manager.changed_files(&wt).unwrap().is_empty());
    assert!(
        !manager.status(&wt).unwrap().dirty,
        "hook 파일만 있으면 깨끗한 것으로 본다"
    );
    assert!(!manager.commit_all(&wt, "빈 커밋").unwrap());

    fs::write(wt.path.join("work.txt"), "일\n").unwrap();
    let changed: Vec<String> = manager
        .changed_files(&wt)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(changed, vec!["work.txt"]);
    assert!(!manager.diff(&wt).unwrap().contains("hooks.json"));
    assert!(manager.commit_all(&wt, "일").unwrap());
    let committed = git(&wt.path, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "work.txt");

    // FIT는 agy hook 파일을 로컬 무시 목록에도 넣는다. 그래도 변경 보기·커밋이 실패하지 않는다
    // (git은 무시된 파일을 pathspec으로 빼라고 하면 거절한다 — 오케스트레이션 합치기에서 실제로 실패했음).
    fit::control::worktree::exclude_locally(&wt.path, AGY_HOOKS_FILE).unwrap();
    fs::write(wt.path.join("more.txt"), "더\n").unwrap();
    let changed: Vec<String> = manager
        .changed_files(&wt)
        .unwrap()
        .into_iter()
        .map(|f| f.path)
        .collect();
    assert_eq!(changed, vec!["more.txt", "work.txt"]);
    assert!(manager.commit_all(&wt, "더").unwrap());
    let committed = git(&wt.path, &["show", "--name-only", "--format=", "HEAD"]);
    assert_eq!(committed.trim(), "more.txt");
}

#[test]
fn 작업_폴더를_agy_신뢰_목록에_넣고_지워진_fit_작업_폴더는_뺀다() {
    use fit::control::adapter::trust_agy_workspace;
    let dir = TempDir::new().unwrap();
    let worktrees = dir.path().join("worktrees").join("proj");
    let live = worktrees.join("sess-live");
    let gone = worktrees.join("sess-gone");
    let new = worktrees.join("sess-new");
    fs::create_dir_all(&live).unwrap();
    fs::create_dir_all(&new).unwrap();
    let other_gone = dir.path().join("elsewhere").join("missing");
    let settings = dir.path().join("agy").join("settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let s = |p: &Path| p.to_string_lossy().into_owned();
    fs::write(
        &settings,
        json!({
            "colorScheme": "dark",
            "title": { "type": "command", "command": "a > b" },
            "trustedWorkspaces": [s(dir.path()), s(&live), s(&gone), s(&other_gone)]
        })
        .to_string(),
    )
    .unwrap();

    trust_agy_workspace(&settings, &new, Some(&worktrees)).unwrap();
    trust_agy_workspace(&settings, &new, Some(&worktrees)).unwrap();
    let text = fs::read_to_string(&settings).unwrap();
    let written: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        written["trustedWorkspaces"],
        json!([s(dir.path()), s(&live), s(&other_gone), s(&new)]),
        "새 폴더는 한 번만, 지워진 FIT 작업 폴더만 빠지고 다른 곳은 그대로"
    );
    assert_eq!(written["title"]["command"], "a > b");
    let keys: Vec<&String> = written.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["colorScheme", "title", "trustedWorkspaces"],
        "순서 유지"
    );
    assert!(!settings.with_extension("json.fit-tmp").exists());
}

#[test]
fn agy_설정_파일이_json이_아니면_건드리지_않는다() {
    use fit::control::adapter::trust_agy_workspace;
    let dir = TempDir::new().unwrap();
    let settings = dir.path().join("settings.json");
    fs::write(&settings, "// 주석 { 깨진").unwrap();
    assert!(trust_agy_workspace(&settings, &dir.path().join("wt"), None).is_err());
    assert_eq!(fs::read_to_string(&settings).unwrap(), "// 주석 { 깨진");

    let fresh = dir.path().join("new").join("settings.json");
    trust_agy_workspace(&fresh, &dir.path().join("wt"), None).unwrap();
    let written: Value = serde_json::from_str(&fs::read_to_string(&fresh).unwrap()).unwrap();
    assert_eq!(written["trustedWorkspaces"].as_array().unwrap().len(), 1);
}
