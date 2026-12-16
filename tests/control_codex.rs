//! codex 터미널 세션 테스트: 실행 인자, hook 옵션(`-c hooks.…`), 응답 끝 답변, `apply_patch` 안전장치.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use fit::control::adapter::codex_args;
use fit::control::guard::{check, patch_paths};
use fit::control::hooks::{CODEX_GUARDED_TOOLS, HookRegistry, codex_hook_args, map_hook};
use fit::harness::event::AgentEvent;
use serde_json::{Value, json};

fn worktree() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\data\FIT\worktrees\shop\sess-1")
    } else {
        PathBuf::from("/data/FIT/worktrees/shop/sess-1")
    }
}

// ---- 실행 인자 ----

#[test]
fn codex는_모델을_m으로_주고_프롬프트를_구분자_뒤에_둔다() {
    assert_eq!(
        codex_args(Some("gpt-5.6-luna"), "-h 말고 검토해줘"),
        vec!["-m", "gpt-5.6-luna", "--", "-h 말고 검토해줘"]
    );
    assert_eq!(codex_args(None, "검토"), vec!["--", "검토"]);
    assert_eq!(codex_args(Some(" "), "검토"), vec!["--", "검토"]);
}

/// `-c hooks.<이벤트>=<TOML 값>` 목록을 (이벤트, 값)으로 읽는다.
fn parse_overrides(args: &[String]) -> Vec<(String, toml::Value)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-c" {
            let (key, value) = args[i + 1].split_once('=').unwrap();
            let table: toml::Table = toml::from_str(&format!("v = {value}")).unwrap();
            out.push((
                key.trim_start_matches("hooks.").to_string(),
                table["v"].clone(),
            ));
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn 사람을_기다리지_않는_codex_세션은_안전장치에_no_wait를_붙인다() {
    let exe = Path::new("fit.exe");
    let guard = |no_wait: bool| {
        let args = codex_hook_args(exe, "http://h/s1", "tok", &worktree(), None, no_wait);
        parse_overrides(&args)
            .into_iter()
            .find(|(event, _)| event == "PreToolUse")
            .map(|(_, value)| {
                value[0]["hooks"][0]["command"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .unwrap()
    };
    let deferred = guard(true);
    assert!(deferred.contains("'--codex' '--no-wait'"), "{deferred}");
    assert!(!guard(false).contains("--no-wait"));
}

#[test]
fn codex_hook_옵션은_신뢰_확인을_건너뛰고_상태_hook과_안전장치를_담는다() {
    let exe = if cfg!(windows) {
        Path::new(r"C:\Program Files\FIT\fit.exe")
    } else {
        Path::new("/opt/my fit/fit")
    };
    let args = codex_hook_args(
        exe,
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok'en",
        &worktree(),
        None,
        false,
    );

    assert_eq!(args[0], "--dangerously-bypass-hook-trust");
    let overrides = parse_overrides(&args);
    let events: Vec<&str> = overrides.iter().map(|(e, _)| e.as_str()).collect();
    assert_eq!(
        events,
        vec![
            "UserPromptSubmit",
            "PostToolUse",
            "PermissionRequest",
            "Stop",
            "PreToolUse"
        ]
    );
    for (event, value) in &overrides {
        let group = &value.as_array().unwrap()[0];
        let handler = &group["hooks"].as_array().unwrap()[0];
        assert_eq!(handler["type"].as_str(), Some("command"));
        assert_eq!(handler["timeout"].as_integer(), Some(10));
        let command = handler["command"].as_str().unwrap();
        let sub = if event == "PreToolUse" {
            "'guard'"
        } else {
            "'hook'"
        };
        assert!(command.contains(sub), "{command}");
        if event == "PreToolUse" {
            assert!(
                command.contains("'--codex'"),
                "codex는 ask 대신 거절로: {command}"
            );
        }
        assert!(
            command.contains(&*exe.to_string_lossy()),
            "공백 있는 경로도 통째로: {command}"
        );
        if cfg!(windows) {
            assert!(
                command.starts_with("& '"),
                "PowerShell 호출 연산자: {command}"
            );
            assert!(
                command.contains("'tok''en'"),
                "작은따옴표 이스케이프: {command}"
            );
        }
        if event == "PreToolUse" {
            assert_eq!(group["matcher"].as_str(), Some(CODEX_GUARDED_TOOLS));
            assert!(
                command.contains(&*worktree().to_string_lossy()),
                "{command}"
            );
        } else {
            assert!(group.get("matcher").is_none());
        }
    }
}

// ---- 응답 끝 ----

#[test]
fn codex_응답_끝은_hook에_담긴_마지막_답변을_결과로_쓴다() {
    let payload = json!({
        "hook_event_name": "Stop",
        "transcript_path": "C:/없는/rollout.jsonl",
        "last_assistant_message": "  검토 끝: 문제 2건  ",
    });
    let Some(AgentEvent::TurnCompleted { final_message, .. }) = map_hook("s1", &payload, 1) else {
        panic!("TurnCompleted가 아니다");
    };
    assert_eq!(final_message, "검토 끝: 문제 2건");
}

#[test]
fn codex_응답_끝은_기다리지_않고_바로_안_읽음_이벤트를_보낸다() {
    let dir = tempfile::TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let events: Arc<Mutex<Vec<AgentEvent>>> = Arc::default();
    let sink = events.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |event: &AgentEvent| sink.lock().unwrap().push(event.clone())),
    );

    registry
        .deliver(
            "s1",
            &token,
            &json!({ "hook_event_name": "Stop", "last_assistant_message": "끝" }),
        )
        .unwrap();

    let events = events.lock().unwrap();
    assert!(
        matches!(&events[..], [AgentEvent::TurnCompleted { final_message, .. }] if final_message == "끝"),
        "{events:?}"
    );
}

// ---- apply_patch 안전장치 ----

fn patch(lines: &[&str]) -> Value {
    let body = format!("*** Begin Patch\n{}\n*** End Patch", lines.join("\n"));
    json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "apply_patch",
        "tool_input": { "command": body },
        "cwd": worktree().to_string_lossy(),
    })
}

#[test]
fn 패치에서_건드리는_파일_경로를_모두_찾는다() {
    let text = "*** Begin Patch\n*** Add File: a.txt\n+hi\n*** Update File: src/b.rs\n*** Move to: src/c.rs\n@@\n-x\n+y\n*** Delete File: d.md\n*** End Patch";
    assert_eq!(
        patch_paths(text),
        vec!["a.txt", "src/b.rs", "src/c.rs", "d.md"]
    );
}

#[test]
fn 작업_폴더_안_패치는_통과하고_밖이나_비밀_파일_패치는_막는다() {
    assert_eq!(
        check(
            &patch(&["*** Add File: src/new.rs", "+fn main() {}"]),
            &worktree()
        ),
        None
    );

    let outside = check(
        &patch(&["*** Update File: ../../fit/src/main.rs", "@@", "-a", "+b"]),
        &worktree(),
    )
    .unwrap();
    assert!(outside.contains("일하는 폴더 밖"), "{outside}");

    let moved = check(
        &patch(&["*** Update File: a.rs", "*** Move to: ../elsewhere/a.rs"]),
        &worktree(),
    );
    assert!(moved.is_some(), "옮기는 곳도 본다");

    let secret = check(&patch(&["*** Add File: .env", "+KEY=1"]), &worktree()).unwrap();
    assert!(secret.contains("비밀 파일(.env)"), "{secret}");
}

#[test]
fn fit_guard는_codex_패치도_거절한다() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fit"))
        .args(["guard", &worktree().to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            patch(&["*** Add File: ../outside.txt", "+x"])
                .to_string()
                .as_bytes(),
        )
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let decision: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(decision["hookSpecificOutput"]["permissionDecision"], "deny");
}

// ---- npm 실행 파일 ----

#[test]
fn npm_cmd_실행_파일은_cmd를_거치지_않고_node로_스크립트를_실행한다() {
    use fit::control::adapter::{CODEX_NPM_SCRIPT, npm_shim_target};

    let dir = tempfile::TempDir::new().unwrap();
    let shim = dir.path().join("codex.cmd");
    std::fs::write(&shim, "@echo off\r\n").unwrap();
    assert_eq!(
        npm_shim_target(&shim.to_string_lossy(), CODEX_NPM_SCRIPT),
        None,
        "스크립트가 없으면 그대로"
    );

    let script = dir.path().join(CODEX_NPM_SCRIPT);
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "").unwrap();
    let (program, args) = npm_shim_target(&shim.to_string_lossy(), CODEX_NPM_SCRIPT).unwrap();
    assert_eq!(program, "node");
    assert_eq!(args, vec![script.to_string_lossy().into_owned()]);

    std::fs::write(dir.path().join("node.exe"), "").unwrap();
    let (program, _) = npm_shim_target(&shim.to_string_lossy(), CODEX_NPM_SCRIPT).unwrap();
    assert_eq!(program, dir.path().join("node.exe").to_string_lossy());

    let exe = dir.path().join("codex.exe");
    std::fs::write(&exe, "").unwrap();
    assert_eq!(
        npm_shim_target(&exe.to_string_lossy(), CODEX_NPM_SCRIPT),
        None,
        "실행 파일은 그대로"
    );
}

// ---- 시작 질문(폴더 신뢰) ----

#[test]
fn 폴더_신뢰_질문을_화면에서_알아본다() {
    use fit::control::adapter::startup_question;

    let codex = "\u{1b}[2m  Note:\u{1b}[0m You\u{2019}re in a subdirectory\u{1b}[1;5HTrust\u{1b}[1Cthis\u{1b}[1Cfolder?Codex can read\r\n\u{203a} 1. Trust and continue";
    let claude = "\u{1b}]0;claude\u{7}Do you trust the files in this folder?\r\n  Is this a project you trust?\r\n \u{276f} 1. Yes, proceed";
    assert_eq!(startup_question(codex), Some("폴더 신뢰 확인"));
    assert_eq!(startup_question(claude), Some("폴더 신뢰 확인"));
    assert_eq!(
        startup_question("› Ask Codex to do anything\r\n? for shortcuts"),
        None
    );
    assert_eq!(
        startup_question("I trust this approach; the folder is fine"),
        None
    );
}
