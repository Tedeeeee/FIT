//! Antigravity(`agy`) 터미널 세션 테스트: 실행 인자, 작업 폴더 hook 파일, hook 입력 변환, `fit agy-hook` 판단,
//! 그리고 FIT가 써 넣은 hook 파일이 변경 보기·커밋에 섞이지 않는지.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use fit::control::adapter::{agy_args, agy_resume_args, write_agy_hooks};
use fit::control::hooks::{
    AGY_HOOKS_FILE, AGY_HOOKS_NAME, agy_hook_spec, agy_last_answer, agy_to_claude,
};
use fit::control::worktree::WorktreeManager;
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
        agy_resume_args(Some("gemini-4-neon-low")),
        vec!["--continue", "--model", "gemini-4-neon-low"]
    );
}

#[test]
fn hook_파일은_fit_묶음만_더하고_원래_있던_hook은_남긴다() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join(AGY_HOOKS_FILE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"lint": {"Stop": [{"command": "lint.cmd"}]}}"#).unwrap();

    let spec = agy_hook_spec(
        Path::new(r"C:\Program Files\fit\fit.exe"),
        "http://127.0.0.1:8080/api/hooks/sess-1",
        "tok",
        Path::new(r"C:\wt\sess-1"),
    );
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
        command,
        r#""C:\Program Files\fit\fit.exe" agy-hook "C:\wt\sess-1" "http://127.0.0.1:8080/api/hooks/sess-1" "tok""#,
        "바깥은 agy가 감싸므로 인자만 따옴표로"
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
}
