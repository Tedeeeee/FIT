//! CLI hook으로 터미널 세션 상태 읽기 테스트: hook → 상태 변환, 토큰 확인, 세션 상태 흐름, HTTP 수신, `fit hook` 전송.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use fit::control::adapter::{AdapterRun, AgentAdapter};
use fit::control::hooks::{
    ESCAPE_MESSAGE, HookError, HookRegistry, TOKEN_HEADER, claude_hook_settings, forward_hook,
    is_escape_key, last_assistant_text, map_hook, test_output_failed, test_output_passed,
    tool_call_key,
};
use fit::control::model::{SessionSnapshot, SessionStatus, WorkspaceKind};
use fit::control::session_manager::{NewSession, SessionManager, noop_broadcaster};
use fit::control::terminal::TerminalRegistry;
use fit::control::web::build_app_full;
use fit::harness::agent_loop::{AgentLoopResult, LoopStatus};
use fit::harness::event::{AgentEvent, TestRun, TokenUsage, noop_listener};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const WAIT: Duration = Duration::from_secs(10);

fn hook(event: &str, extra: Value) -> Value {
    let mut payload =
        json!({ "hook_event_name": event, "session_id": "claude-xyz", "cwd": "C:/w" });
    if let (Some(target), Some(fields)) = (payload.as_object_mut(), extra.as_object()) {
        target.extend(fields.clone());
    }
    payload
}

fn transcript(dir: &Path, lines: &[Value]) -> String {
    let path = dir.join("transcript.jsonl");
    let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    fs::write(&path, text.join("\n")).unwrap();
    path.to_string_lossy().into_owned()
}

// ---- hook → 상태 이벤트 ----

#[test]
fn 프롬프트를_보내면_작업_중_이벤트가_된다() {
    let event = map_hook(
        "s1",
        &hook("UserPromptSubmit", json!({ "prompt": "안녕" })),
        2,
    );
    assert!(matches!(
        event,
        Some(AgentEvent::TurnStarted { turn_index: 2, .. })
    ));
}

#[test]
fn 선택지_질문은_확인_필요가_되고_질문_내용을_이유로_보여_준다() {
    let payload = hook(
        "PreToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": { "questions": [{ "question": "어떤 DB를 쓸까요?" }] } }),
    );
    match map_hook("s1", &payload, 1) {
        Some(AgentEvent::NeedsUserInput { reason, .. }) => {
            assert_eq!(reason, "질문: 어떤 DB를 쓸까요?")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 승인_요청과_입력_요청은_확인_필요가_된다() {
    let permission = hook(
        "PermissionRequest",
        json!({ "tool_name": "Bash", "tool_input": { "command": "npm install\n두번째 줄" } }),
    );
    match map_hook("s1", &permission, 1) {
        Some(AgentEvent::NeedsUserInput {
            reason,
            waiting_tool,
            ..
        }) => {
            assert_eq!(reason, "Bash 허락 대기 · npm install");
            assert_eq!(
                waiting_tool,
                Some(tool_call_key(
                    "Bash",
                    &json!({ "command": "npm install\n두번째 줄" })
                )),
                "기다리는 호출(도구 이름 + 입력)을 알린다"
            );
        }
        other => panic!("{other:?}"),
    }
    for kind in [
        "permission_prompt",
        "elicitation_dialog",
        "elicitation_url_dialog",
    ] {
        let payload = hook(
            "Notification",
            json!({ "notification_type": kind, "message": "확인해 주세요" }),
        );
        assert!(
            matches!(
                map_hook("s1", &payload, 1),
                Some(AgentEvent::NeedsUserInput { .. })
            ),
            "{kind}"
        );
    }
}

#[test]
fn 도구를_쓰고_나면_다시_작업_중_이벤트가_된다() {
    let payload = hook(
        "PostToolUse",
        json!({ "tool_name": "Edit", "tool_use_id": "t1", "tool_input": { "file_path": "src/app.ts" } }),
    );
    match map_hook("s1", &payload, 1) {
        Some(AgentEvent::ToolExecuted {
            tool_name,
            output,
            is_error,
            call_key,
            ..
        }) => {
            assert_eq!(tool_name, "Edit");
            assert_eq!(output, "src/app.ts");
            assert!(!is_error);
            assert_eq!(
                call_key,
                Some(tool_call_key("Edit", &json!({ "file_path": "src/app.ts" })))
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 도구가_실패하면_실패_이유를_담은_오류_도구_이벤트가_된다() {
    // 실제 claude 2.1.348에서 `false`(종료 코드 1)를 실행했을 때 받은 모양
    let failed = hook(
        "PostToolUseFailure",
        json!({
            "tool_name": "Bash",
            "tool_use_id": "toolu_1",
            "tool_input": { "command": "false", "description": "실패하는 명령" },
            "error": "Exit code 1\n\n\n(Bash returned no output)",
            "is_interrupt": false,
        }),
    );
    match map_hook("s1", &failed, 1) {
        Some(AgentEvent::ToolExecuted {
            tool_call_id,
            output,
            is_error,
            call_key,
            ..
        }) => {
            assert_eq!(tool_call_id, "toolu_1");
            assert_eq!(output, "실패 · Exit code 1 · false", "실패 사유를 앞에");
            assert!(is_error);
            assert_eq!(
                call_key,
                Some(tool_call_key(
                    "Bash",
                    &json!({ "description": "실패하는 명령", "command": "false" })
                )),
                "입력 키 순서가 달라도 같은 호출이다"
            );
        }
        other => panic!("{other:?}"),
    }

    let interrupted = hook(
        "PostToolUseFailure",
        json!({ "tool_name": "Bash", "tool_input": { "command": "sleep 60" }, "error": "", "is_interrupt": true }),
    );
    match map_hook("s1", &interrupted, 1) {
        Some(AgentEvent::ToolExecuted { output, .. }) => assert_eq!(output, "중단됨 · sleep 60"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn 도구_한_줄은_세션_폴더_기준_상대_경로와_검색어를_보인다() {
    let root = std::env::temp_dir().join("fit-brief").join("sess-1");
    let cwd = root.to_string_lossy().to_string();
    let inside = root
        .join("src")
        .join("calc.js")
        .to_string_lossy()
        .to_string();
    let outside = std::env::temp_dir()
        .join("fit-brief")
        .join("note.md")
        .to_string_lossy()
        .to_string();
    let output = |tool: &str, input: Value| {
        let payload = hook(
            "PostToolUse",
            json!({ "tool_name": tool, "tool_input": input, "cwd": cwd }),
        );
        match map_hook("s1", &payload, 1) {
            Some(AgentEvent::ToolExecuted { output, .. }) => output,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(
        output("Read", json!({ "file_path": inside })),
        "src/calc.js"
    );
    assert_eq!(
        output("Write", json!({ "file_path": outside })),
        outside,
        "세션 폴더 밖은 그대로"
    );
    assert_eq!(
        output("WebSearch", json!({ "query": "청년 지원 정책 2026" })),
        "청년 지원 정책 2026"
    );
    assert_eq!(
        output("Glob", json!({ "pattern": "**/*.js", "path": cwd })),
        "**/*.js",
        "세션 폴더에서 찾으면 패턴만"
    );
    assert_eq!(
        output(
            "Grep",
            json!({ "pattern": "divide", "path": root.join("src").to_string_lossy() })
        ),
        "divide (src)"
    );
    assert_eq!(output("TodoWrite", json!({ "todos": [] })), "");
}

fn test_of(payload: &Value) -> (Option<TestRun>, bool, String) {
    match map_hook("s1", payload, 1) {
        Some(AgentEvent::ToolExecuted {
            test,
            is_error,
            output,
            ..
        }) => (test, is_error, output),
        other => panic!("{other:?}"),
    }
}

#[test]
fn 테스트_명령이_끝나면_통과_실패를_도구_이벤트에_담는다() {
    let bash = |event: &str, command: &str, extra: Value| {
        let mut payload = hook(
            event,
            json!({ "tool_name": "Bash", "tool_input": { "command": command } }),
        );
        for (key, value) in extra.as_object().unwrap() {
            payload[key] = value.clone();
        }
        payload
    };
    let passed = bash(
        "PostToolUse",
        "cargo test",
        json!({ "tool_response": { "stdout": "test result: ok. 5 passed; 0 failed", "stderr": "" } }),
    );
    let (test, is_error, _) = test_of(&passed);
    assert_eq!(
        test,
        Some(TestRun {
            command: "cargo test".into(),
            passed: Some(true)
        })
    );
    assert!(!is_error);
    let quiet = bash("PostToolUse", "cd shop && npm test", json!({}));
    assert_eq!(
        test_of(&quiet).0.unwrap().passed,
        Some(true),
        "종료 코드가 테스트 것이면 출력이 없어도 통과"
    );

    // `| tail`로 종료 코드가 0이어도 출력에 실패가 보이면 실패
    let piped = bash(
        "PostToolUse",
        "cargo test 2>&1 | tail -5",
        json!({ "tool_response": { "stdout": "test result: FAILED. 4 passed; 1 failed", "stderr": "" } }),
    );
    let (test, is_error, output) = test_of(&piped);
    assert_eq!(test.unwrap().passed, Some(false));
    assert!(is_error);
    assert_eq!(output, "테스트 실패 · cargo test 2>&1 | tail -5");

    // 종료 코드가 가려졌는데 잘린 출력에 실패도 통과도 안 보이면 모름
    let cut = bash(
        "PostToolUse",
        "npm test 2>&1 | tail -3",
        json!({ "tool_response": { "stdout": "    expected: 5,\n    operator: 'strictEqual'\n  }", "stderr": "" } }),
    );
    let (test, is_error, output) = test_of(&cut);
    assert_eq!(test.unwrap().passed, None);
    assert!(!is_error);
    assert_eq!(output, "테스트 결과 모름 · npm test 2>&1 | tail -3");
    let cut_pass = bash(
        "PostToolUse",
        "npm test 2>&1 | tail -3",
        json!({ "tool_response": { "stdout": "ℹ tests 1\nℹ pass 1\nℹ fail 0", "stderr": "" } }),
    );
    assert_eq!(test_of(&cut_pass).0.unwrap().passed, Some(true));

    let failed = bash(
        "PostToolUseFailure",
        "npm test",
        json!({ "error": "Exit code 1", "is_interrupt": false }),
    );
    assert_eq!(test_of(&failed).0.unwrap().passed, Some(false));

    let interrupted = bash(
        "PostToolUseFailure",
        "pytest",
        json!({ "error": "", "is_interrupt": true }),
    );
    assert_eq!(
        test_of(&interrupted).0,
        None,
        "사람이 끊은 테스트는 안 돌린 것"
    );

    let build = bash("PostToolUse", "cargo build", json!({}));
    assert_eq!(test_of(&build).0, None, "빌드는 테스트가 아니다");
    let write = hook(
        "PostToolUse",
        json!({ "tool_name": "Write", "tool_input": { "file_path": "a.rs" } }),
    );
    assert_eq!(test_of(&write).0, None);
}

#[test]
fn 테스트_출력의_실패_표시를_알아본다() {
    for failed in [
        "test result: FAILED. 4 passed; 1 failed",
        "error: could not compile `shop` (lib test) due to 2 previous errors",
        "FAILED tests/test_a.py::test_x - assert 1 == 2\n==== 1 failed, 3 passed in 0.2s ====",
        "--- FAIL: TestAdd (0.00s)\nFAIL\tshop/calc\t0.01s",
        " FAIL  src/a.test.ts > adds",
        "Tests:       1 failed, 4 passed, 5 total",
        "  2 failing",
        "Failed!  - Failed:     1, Passed:     4",
        "[INFO] BUILD FAILURE",
        "BUILD FAILED in 3s",
        "ℹ tests 1\nℹ pass 0\nℹ fail 1",
        "not ok 1 - adds\n# fail 1",
    ] {
        assert!(test_output_failed(failed), "{failed}");
    }
    for passed in [
        "test result: ok. 5 passed; 0 failed; 0 ignored",
        "==== 3 passed in 0.12s ====",
        "ok  \tshop/calc\t0.01s",
        "Tests:       5 passed, 5 total",
        "Passed!  - Failed:     0, Passed:     5",
        "BUILD SUCCESSFUL in 2s",
        "ℹ tests 1\nℹ pass 1\nℹ fail 0",
        "ok 1 - adds\n# fail 0",
        "",
    ] {
        assert!(!test_output_failed(passed), "{passed}");
        assert_eq!(test_output_passed(passed), !passed.is_empty(), "{passed}");
    }
}

#[test]
fn 호출_키는_이름이_같아도_입력이_다르면_다르다() {
    let install = tool_call_key("Bash", &json!({ "command": "npm install" }));
    assert_eq!(
        install,
        tool_call_key("Bash", &json!({ "command": "npm install" }))
    );
    assert_ne!(install, tool_call_key("Bash", &json!({ "command": "ls" })));
    assert_ne!(
        install,
        tool_call_key("PowerShell", &json!({ "command": "npm install" }))
    );
    assert_eq!(
        tool_call_key("AskUserQuestion", &json!({ "questions": [] })),
        tool_call_key("AskUserQuestion", &json!({ "answers": { "a": "b" } })),
        "선택지 질문은 답한 뒤 입력이 달라져도 같은 호출로 본다"
    );
}

#[test]
fn 응답이_끝나면_마지막_답변을_결과로_담아_안_읽음_이벤트가_된다() {
    let dir = TempDir::new().unwrap();
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "user", "message": { "role": "user", "content": "만들어 줘" } }),
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "첫 답" }] } }),
            json!({ "type": "assistant", "message": { "content": [
                { "type": "tool_use", "name": "Write" },
                { "type": "text", "text": "hello.txt를 만들었어요." }
            ] } }),
            json!({ "type": "user", "message": { "content": [{ "type": "tool_result" }] } }),
        ],
    );
    match map_hook("s1", &hook("Stop", json!({ "transcript_path": path })), 3) {
        Some(AgentEvent::TurnCompleted {
            final_message,
            turn_count,
            ..
        }) => {
            assert_eq!(final_message, "hello.txt를 만들었어요.");
            assert_eq!(turn_count, 3);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn 대화_기록을_못_읽어도_응답_끝은_안내_문구로_알린다() {
    let event = map_hook(
        "s1",
        &hook("Stop", json!({ "transcript_path": "C:/없는/파일.jsonl" })),
        1,
    );
    assert!(
        matches!(event, Some(AgentEvent::TurnCompleted { final_message, .. }) if final_message.contains("터미널"))
    );
    assert_eq!(last_assistant_text(Path::new("C:/없는/파일.jsonl")), None);
}

#[test]
fn 상태와_상관없는_hook은_무시한다() {
    for payload in [
        hook("PreToolUse", json!({ "tool_name": "Bash" })),
        hook(
            "Notification",
            json!({ "notification_type": "idle_prompt" }),
        ),
        hook("SessionStart", json!({})),
        json!({ "no_event": true }),
    ] {
        assert_eq!(map_hook("s1", &payload, 1), None, "{payload}");
    }
}

#[test]
fn claude_hook_설정은_셸_없이_fit_hook을_실행하고_필요한_이벤트를_모두_담고_허락_요청은_안전장치가_받는다()
 {
    let settings = claude_hook_settings(
        Path::new("C:/tools/fit.exe"),
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok",
        Path::new("C:/wt/s1"),
        None,
        false,
    );
    let hooks = settings["hooks"].as_object().unwrap();
    for event in [
        "UserPromptSubmit",
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "Notification",
        "Stop",
        "StopFailure",
    ] {
        let handler = &hooks[event][0]["hooks"][0];
        assert_eq!(handler["type"], "command", "{event}");
        assert_eq!(handler["command"], "C:/tools/fit.exe", "{event}");
        assert_eq!(
            handler["args"],
            json!(["hook", "http://127.0.0.1:8080/api/hooks/s1", "tok"]),
            "{event}"
        );
    }
    assert_eq!(hooks["PreToolUse"][0]["matcher"], "AskUserQuestion");
    // claude 스스로의 허락 요청은 안전장치가 받는다: 전체 액세스면 FIT가 허락하고, 아니면 FIT에 알리기만 한다
    // (세션 권한 모드는 도중에 바뀔 수 있어 늘 넣는다, ADR-0012).
    assert_eq!(
        hooks["PermissionRequest"][0]["hooks"][0]["args"],
        json!([
            "guard",
            "C:/wt/s1",
            "http://127.0.0.1:8080/api/hooks/s1",
            "tok"
        ])
    );
    let notification = hooks["Notification"][0]["matcher"].as_str().unwrap();
    assert!(
        notification.contains("elicitation_dialog"),
        "{notification}"
    );
    assert!(
        !notification.contains("permission_prompt"),
        "승인 대기는 PermissionRequest로만 알린다"
    );
}

#[test]
fn 사람을_기다리지_않는_claude_세션은_질문과_허락_요청도_안전장치가_받는다() {
    let settings = claude_hook_settings(
        Path::new("C:/tools/fit.exe"),
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok",
        Path::new("C:/wt/s1"),
        None,
        true,
    );
    let hooks = &settings["hooks"];
    let guard = json!([
        "guard",
        "--no-wait",
        "C:/wt/s1",
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok"
    ]);
    assert_eq!(hooks["PreToolUse"][0]["matcher"], "AskUserQuestion");
    assert_eq!(hooks["PreToolUse"][0]["hooks"][0]["args"], guard);
    assert_eq!(hooks["PreToolUse"][1]["hooks"][0]["args"], guard);
    assert_eq!(hooks["PermissionRequest"][0]["hooks"][0]["args"], guard);
    assert_eq!(
        hooks["PermissionRequest"].as_array().unwrap().len(),
        1,
        "허락 요청은 확인 필요로 올리지 않는다"
    );
    assert_eq!(
        hooks["Stop"][0]["hooks"][0]["args"][0], "hook",
        "나머지 상태 읽기는 그대로"
    );

    let waiting = claude_hook_settings(
        Path::new("C:/tools/fit.exe"),
        "http://127.0.0.1:8080/api/hooks/s1",
        "tok",
        Path::new("C:/wt/s1"),
        None,
        false,
    );
    assert_eq!(
        waiting["hooks"]["PreToolUse"][1]["hooks"][0]["args"],
        json!([
            "guard",
            "C:/wt/s1",
            "http://127.0.0.1:8080/api/hooks/s1",
            "tok"
        ])
    );
}

#[test]
fn 돌려보낸_명령과_질문은_미룬_명령_이벤트가_된다() {
    let command = hook(
        "FitGuardDeferred",
        json!({
            "tool_name": "Bash",
            "tool_input": { "command": "npm install left-pad\n\nnpm test" },
            "fit_reason": "FIT 안전장치: 사람 확인이 필요한 명령입니다 — 설치",
        }),
    );
    let Some(AgentEvent::ToolDeferred {
        session_id,
        tool_name,
        detail,
        reason,
        ..
    }) = map_hook("s1", &command, 1)
    else {
        panic!("ToolDeferred가 아니다");
    };
    assert_eq!(session_id, "s1");
    assert_eq!(tool_name, "Bash");
    assert_eq!(
        detail, "npm install left-pad ⏎ npm test",
        "명령 전체, 줄은 이어 붙임"
    );
    assert!(reason.ends_with("설치"), "{reason}");

    let question = hook(
        "FitGuardDeferred",
        json!({
            "tool_name": "AskUserQuestion",
            "tool_input": { "questions": [{ "question": "파일 이름을 뭘로 할까요?" }] },
            "fit_reason": "사람에게 물어보려 했어요",
        }),
    );
    match map_hook("s1", &question, 1) {
        Some(AgentEvent::ToolDeferred { detail, .. }) => {
            assert_eq!(detail, "파일 이름을 뭘로 할까요?")
        }
        other => panic!("{other:?}"),
    }
}

// ---- 수신처: 토큰 · 등록 해제 ----

#[test]
fn 토큰이_틀리거나_없는_세션이면_거절한다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let token = registry.register("s1", noop_listener());
    let payload = hook("UserPromptSubmit", json!({}));

    assert_eq!(registry.deliver("s1", &token, &payload), Ok(()));
    assert_eq!(
        registry.deliver("s1", "틀린토큰", &payload),
        Err(HookError::Forbidden)
    );
    assert_eq!(
        registry.deliver("s2", &token, &payload),
        Err(HookError::NotFound)
    );
    let again = registry.register("s1", noop_listener());
    assert_ne!(again, token, "다시 등록하면 토큰이 바뀐다");
}

#[test]
fn 서버_주소를_알면_설정_파일을_쓰고_등록을_해제하면_지운다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().join("hooks"));
    let token = registry.register("s1", noop_listener());
    assert_eq!(
        registry
            .write_claude_settings(
                "s1",
                &token,
                Path::new("fit.exe"),
                Path::new("wt"),
                None,
                false
            )
            .unwrap(),
        None,
        "주소를 모르면 hook 없이 실행"
    );

    registry.set_base_url("http://127.0.0.1:9999/");
    let path = registry
        .write_claude_settings(
            "s1",
            &token,
            Path::new("fit.exe"),
            Path::new("wt"),
            None,
            false,
        )
        .unwrap()
        .unwrap();
    let settings: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["args"][1],
        "http://127.0.0.1:9999/api/hooks/s1"
    );

    registry.unregister("s1");
    assert!(!path.exists());
    assert_eq!(
        registry.deliver("s1", &token, &hook("Stop", json!({}))),
        Err(HookError::NotFound)
    );
}

// ---- 세션 상태 흐름 ----

/// 터미널 대신 취소될 때까지 기다리는 가짜 어댑터. hook 수신처에 세션을 등록하고 토큰을 알려 준다.
struct WaitingAdapter {
    registry: Arc<HookRegistry>,
    token: Arc<Mutex<Option<String>>>,
}

impl AgentAdapter for WaitingAdapter {
    fn id(&self) -> &str {
        "waiting"
    }
    fn display_name(&self) -> &str {
        "대기"
    }
    fn description(&self) -> &str {
        "테스트용"
    }
    fn is_terminal(&self) -> bool {
        true
    }
    fn prepare_resume(
        &self,
        _session_id: &str,
        _project_id: Option<&str>,
        _workspace: WorkspaceKind,
    ) -> Result<(), String> {
        Ok(())
    }
    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let token = self
            .registry
            .register(&run.session_id, run.listener.clone());
        *self.token.lock().unwrap() = Some(token);
        while !run.cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(20));
        }
        self.registry.unregister(&run.session_id);
        Ok(AgentLoopResult {
            status: LoopStatus::Cancelled,
            message: "취소".into(),
            transcript: Vec::new(),
            turns_used: 1,
        })
    }
}

/// [`WaitingAdapter`] 세션 하나를 띄우고 (관리자, 세션 ID, hook 토큰)을 돌려준다.
fn start_waiting_session(
    registry: &Arc<HookRegistry>,
    prompt: &str,
) -> (SessionManager, String, String) {
    let (manager, id, slot) = start_waiting_session_with_slot(registry, prompt);
    let token = wait_token(&slot);
    (manager, id, token)
}

/// 새로 등록할 때마다(이어 가기 포함) hook 토큰이 들어오는 칸을 같이 돌려준다.
fn start_waiting_session_with_slot(
    registry: &Arc<HookRegistry>,
    prompt: &str,
) -> (SessionManager, String, Arc<Mutex<Option<String>>>) {
    let token = Arc::new(Mutex::new(None));
    let adapter: Arc<dyn AgentAdapter> = Arc::new(WaitingAdapter {
        registry: registry.clone(),
        token: token.clone(),
    });
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());
    let id = manager
        .start_session(NewSession {
            adapter_id: Some("waiting".into()),
            project_id: None,
            base_ref: None,
            model: None,
            title: None,
            prompt: Some(prompt.into()),
            autonomy_level: None,
            notification_level: None,
            permission_mode: None,
            workspace: None,
            worktree: None,
            folder: None,
            no_wait: false,
        })
        .unwrap()
        .id;
    (manager, id, token)
}

fn wait_token(slot: &Mutex<Option<String>>) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(t) = slot.lock().unwrap().clone() {
            return t;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    }
}

fn wait_until(
    manager: &SessionManager,
    id: &str,
    check: impl Fn(&SessionSnapshot) -> bool,
) -> SessionSnapshot {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.get_session(id).unwrap();
        if check(&snapshot) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "기다린 상태가 되지 않았다: {snapshot:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn hook을_따라_작업_중_확인_필요_안_읽음_완료가_차례로_바뀐다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let token = Arc::new(Mutex::new(None));
    let adapter: Arc<dyn AgentAdapter> = Arc::new(WaitingAdapter {
        registry: registry.clone(),
        token: token.clone(),
    });
    let manager = SessionManager::new(vec![adapter], noop_listener(), noop_broadcaster());
    let id = manager
        .start_session(NewSession {
            adapter_id: Some("waiting".into()),
            project_id: None,
            base_ref: None,
            model: None,
            title: None,
            prompt: Some("쇼핑몰 만들어 줘".into()),
            autonomy_level: None,
            notification_level: None,
            permission_mode: None,
            workspace: None,
            worktree: None,
            folder: None,
            no_wait: false,
        })
        .unwrap()
        .id;
    let deadline = Instant::now() + WAIT;
    let token = loop {
        if let Some(t) = token.lock().unwrap().clone() {
            break t;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(20));
    };
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    send(hook(
        "PreToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": { "questions": [{ "question": "결제는 무엇으로?" }] } }),
    ));
    let asking = wait_until(&manager, &id, |s| s.status == SessionStatus::NeedsReview);
    assert_eq!(
        asking.attention_reason.as_deref(),
        Some("질문: 결제는 무엇으로?")
    );

    send(hook(
        "PostToolUse",
        json!({ "tool_name": "AskUserQuestion", "tool_input": {} }),
    ));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "상품 목록을 만들었어요." }] } }),
        ],
    );
    send(hook("Stop", json!({ "transcript_path": path })));
    let done = wait_until(&manager, &id, |s| s.status == SessionStatus::Unread);
    assert_eq!(
        done.final_message.as_deref(),
        Some("상품 목록을 만들었어요.")
    );

    manager.mark_read(&id).unwrap();
    wait_until(&manager, &id, |s| s.status == SessionStatus::Done);

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);

    manager.cancel_session(&id).unwrap();
    wait_until(&manager, &id, |s| s.status == SessionStatus::Cancelled);
    // 어댑터가 끝나면 등록이 풀려 늦게 온 hook은 받지 않는다.
    let deadline = Instant::now() + WAIT;
    while registry.deliver(&id, &token, &hook("Stop", json!({}))) != Err(HookError::NotFound) {
        assert!(Instant::now() < deadline, "끝난 세션이 hook을 계속 받는다");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn 한_지시에서_안전장치가_세_번_막으면_확인_필요로_올리고_다음_지시에서_다시_센다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (manager, id, token) = start_waiting_session(&registry, "정리해 줘");
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();
    let block = |reason: &str| {
        hook(
            "FitGuardBlocked",
            json!({ "tool_name": "Bash", "tool_input": { "command": "rm -rf ../x" }, "fit_reason": reason }),
        )
    };

    send(hook("UserPromptSubmit", json!({})));
    send(block("폴더 밖"));
    send(block("폴더 밖"));
    let twice = wait_until(&manager, &id, |s| {
        s.logs
            .iter()
            .filter(|l| l.summary.starts_with("Bash 막힘 · "))
            .count()
            == 2
    });
    assert_eq!(twice.status, SessionStatus::Working, "두 번까지는 그대로");

    send(block("비밀 파일"));
    let stuck = wait_until(&manager, &id, |s| s.status == SessionStatus::NeedsReview);
    let reason = stuck.attention_reason.unwrap();
    assert!(
        reason.contains("3번 막았어요") && reason.contains("(마지막: 비밀 파일)"),
        "{reason}"
    );

    // 에이전트가 다른 도구를 계속 써도 확인 필요가 덮이지 않는다.
    send(hook(
        "PostToolUse",
        json!({ "tool_name": "Read", "tool_input": { "file_path": "a.txt" } }),
    ));
    send(block("폴더 밖"));
    let still = wait_until(&manager, &id, |s| {
        s.attention_reason
            .as_deref()
            .is_some_and(|r| r.contains("4번"))
    });
    assert_eq!(still.status, SessionStatus::NeedsReview);

    // 사람이 다음 지시를 보내면 풀리고 처음부터 센다.
    send(hook("UserPromptSubmit", json!({})));
    send(block("폴더 밖"));
    let fresh = wait_until(&manager, &id, |s| {
        s.logs
            .iter()
            .filter(|l| l.summary.starts_with("Bash 막힘 · "))
            .count()
            == 5
    });
    assert_eq!(fresh.status, SessionStatus::Working);

    manager.cancel_session(&id).unwrap();
}

#[test]
fn 미룬_명령은_세션에_모이고_기록에_남지만_막힘으로_세지_않는다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (manager, id, token) = start_waiting_session(&registry, "정리해 줘");
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();
    let deferred = |command: &str| {
        hook(
            "FitGuardDeferred",
            json!({
                "tool_name": "Bash",
                "tool_input": { "command": command },
                "fit_reason": "FIT 안전장치: 사람 확인이 필요한 명령입니다 — 삭제",
            }),
        )
    };

    send(hook("UserPromptSubmit", json!({})));
    for command in ["rm -rf build", "rm -rf dist", "rm -rf out", "rm -rf tmp"] {
        send(deferred(command));
    }
    let snapshot = wait_until(&manager, &id, |s| s.deferred.len() == 4);
    assert_eq!(
        snapshot.status,
        SessionStatus::Working,
        "사람을 기다리지 않는다"
    );
    assert_eq!(snapshot.attention_reason, None);
    assert_eq!(snapshot.deferred[0].tool, "Bash");
    assert_eq!(snapshot.deferred[0].detail, "rm -rf build");
    assert!(snapshot.deferred[3].reason.ends_with("삭제"));
    let logged: Vec<_> = snapshot
        .logs
        .iter()
        .filter(|l| l.summary.starts_with("Bash · "))
        .collect();
    assert_eq!(logged.len(), 4, "{:?}", snapshot.logs);
    assert!(logged.iter().all(|l| !l.summary.contains("막힘")));

    manager.cancel_session(&id).unwrap();
}

// ---- HTTP 수신 · fit hook 전송 ----

fn app_with(registry: &Arc<HookRegistry>) -> axum::Router {
    build_app_full(
        Vec::new(),
        noop_listener(),
        TerminalRegistry::new(),
        None,
        Some(registry.clone()),
        None,
    )
}

async fn post_hook(
    app: axum::Router,
    id: &str,
    token: Option<&str>,
    origin: Option<&str>,
) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/hooks/{id}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header(TOKEN_HEADER, token);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    app.oneshot(
        request
            .body(Body::from(hook("UserPromptSubmit", json!({})).to_string()))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

#[tokio::test]
async fn hook_api는_맞는_토큰만_받고_브라우저_요청은_막는다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let received = Arc::new(AtomicBool::new(false));
    let flag = received.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |_: &AgentEvent| flag.store(true, Ordering::SeqCst)),
    );

    assert_eq!(
        post_hook(app_with(&registry), "s1", None, None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_hook(app_with(&registry), "s1", Some("wrong-token"), None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_hook(app_with(&registry), "nope", Some(&token), None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post_hook(
            app_with(&registry),
            "s1",
            Some(&token),
            Some("https://evil.example")
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert!(!received.load(Ordering::SeqCst));

    assert_eq!(
        post_hook(app_with(&registry), "s1", Some(&token), None).await,
        StatusCode::NO_CONTENT
    );
    assert!(received.load(Ordering::SeqCst));
}

#[tokio::test]
async fn fit_hook은_실제_서버로_hook을_보내고_서버가_없으면_조용히_실패한다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let received = Arc::new(AtomicBool::new(false));
    let flag = received.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |_: &AgentEvent| flag.store(true, Ordering::SeqCst)),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = app_with(&registry);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let url = format!("http://127.0.0.1:{port}/api/hooks/s1");
    let body = hook("UserPromptSubmit", json!({})).to_string();
    let sent = tokio::task::spawn_blocking(move || forward_hook(&url, &token, body.as_bytes()))
        .await
        .unwrap();
    assert_eq!(sent, Ok(()));
    assert!(received.load(Ordering::SeqCst));

    let closed = tokio::task::spawn_blocking(|| {
        forward_hook("http://127.0.0.1:1/api/hooks/s1", "tok", b"{}")
    })
    .await
    .unwrap();
    assert!(closed.is_err());
}

#[test]
fn 질문_도구의_승인_요청은_따로_알리지_않는다() {
    let payload = hook(
        "PermissionRequest",
        json!({ "tool_name": "AskUserQuestion", "tool_input": {} }),
    );
    assert_eq!(map_hook("s1", &payload, 1), None);
}

#[test]
fn 마지막_프롬프트_뒤에_답변이_아직_없으면_이전_답변을_가져오지_않는다() {
    let dir = TempDir::new().unwrap();
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "이전 턴 답변" }] } }),
            json!({ "type": "user", "message": { "content": "새 질문" } }),
            json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Read" }] } }),
            json!({ "type": "system" }),
        ],
    );
    assert_eq!(last_assistant_text(Path::new(&path)), None);
    assert_eq!(
        fit::control::hooks::wait_final_message(Path::new(&path), Duration::from_millis(200)),
        None
    );

    let mut text = fs::read_to_string(&path).unwrap();
    text.push('\n');
    text.push_str(&json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "새 답변" }] } }).to_string());
    fs::write(&path, text).unwrap();
    assert_eq!(
        last_assistant_text(Path::new(&path)).as_deref(),
        Some("새 답변")
    );
}

// ---- 턴 도중 끊기(Esc, 허락 창에서 거절) ----

/// 받은 이벤트를 모아 두는 수신기와 그 세션의 토큰.
fn interrupt_target(registry: &HookRegistry) -> (String, Arc<Mutex<Vec<AgentEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let token = registry.register(
        "s1",
        Arc::new(move |event: &AgentEvent| sink.lock().unwrap().push(event.clone())),
    );
    (token, events)
}

fn append(path: &Path, text: &str) {
    use std::io::Write;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn completed_messages(events: &Mutex<Vec<AgentEvent>>) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TurnCompleted { final_message, .. } => Some(final_message.clone()),
            _ => None,
        })
        .collect()
}

fn claude_line(kind: &str, content: Value) -> String {
    format!(
        "{}\n",
        json!({ "type": kind, "isSidechain": false, "message": { "role": kind, "content": content } })
    )
}

#[test]
fn claude가_턴_도중_끊었다고_기록하면_그_턴을_끝낸다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    // 지난 턴에 끊은 기록은 이번 턴과 상관없다.
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } }),
        ],
    );
    append(Path::new(&path), "\n");
    let prompt = hook("UserPromptSubmit", json!({ "transcript_path": path }));
    registry.deliver("s1", &token, &prompt).unwrap();
    registry.check_interrupts();
    assert!(
        completed_messages(&events).is_empty(),
        "턴 시작 전 기록은 보지 않는다"
    );

    // 도구 결과에 같은 글이 들어 있거나, 덜 쓴 줄이면 아직 아니다.
    append(
        Path::new(&path),
        &claude_line(
            "user",
            json!([{ "type": "tool_result", "content": "grep: [Request interrupted by user]" }]),
        ),
    );
    append(
        Path::new(&path),
        &claude_line(
            "assistant",
            json!([{ "type": "text", "text": "이야기를 쓰는 중" }]),
        ),
    );
    let interrupted = claude_line(
        "user",
        json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
    );
    let (head, tail) = interrupted.split_at(20);
    append(Path::new(&path), head);
    registry.check_interrupts();
    assert!(completed_messages(&events).is_empty());

    append(Path::new(&path), tail);
    registry.check_interrupts();
    registry.check_interrupts();
    assert_eq!(
        completed_messages(&events),
        vec!["답하는 중에 멈췄어요 (Esc). 터미널에서 다음 지시를 기다려요."],
        "한 번만 끝낸다"
    );

    // 다음 턴에서 허락 창을 거절한다.
    registry.deliver("s1", &token, &prompt).unwrap();
    append(
        Path::new(&path),
        &claude_line(
            "user",
            json!([{ "type": "text", "text": "[Request interrupted by user for tool use]" }]),
        ),
    );
    registry.check_interrupts();
    assert_eq!(
        completed_messages(&events).last().unwrap(),
        "도구를 쓰려다 멈췄어요 (거절 또는 Esc). 터미널에서 다음 지시를 기다려요."
    );
}

#[test]
fn 터미널_키_입력_중_esc_한_번만_esc로_본다() {
    assert!(is_escape_key("\u{1b}"));
    assert!(!is_escape_key("\u{1b}[A"), "방향키");
    assert!(!is_escape_key("\u{1b}b"), "Alt 조합");
    assert!(!is_escape_key("\r"));
}

#[test]
fn 작업_중에_esc를_누르면_그_턴을_한_번만_끝내고_작업_중이_아니면_그대로_둔다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    let path = transcript(dir.path(), &[]);
    let prompt = hook("UserPromptSubmit", json!({ "transcript_path": path }));
    registry.deliver("s1", &token, &prompt).unwrap();

    // 허락 창·끝난 세션·모르는 세션에서는 Esc로 턴을 끝내지 않는다 (허락 창 거절은 대화 기록으로 안다).
    for status in [
        Some(SessionStatus::NeedsReview),
        Some(SessionStatus::Unread),
        None,
    ] {
        assert!(!registry.escape_pressed("s1", status), "{status:?}");
    }
    assert!(!registry.escape_pressed("없는세션", Some(SessionStatus::Working)));
    assert!(completed_messages(&events).is_empty());

    // 생각하는 중 Esc: claude는 아무것도 남기지 않는다(실측) → 키 입력으로 끝낸다.
    assert!(registry.escape_pressed("s1", Some(SessionStatus::Working)));
    assert_eq!(completed_messages(&events), vec![ESCAPE_MESSAGE]);

    // 답하는 중 Esc였다면 끊김 줄이 뒤따라 오지만 같은 턴을 두 번 끝내지 않는다.
    append(
        Path::new(&path),
        &claude_line(
            "user",
            json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
        ),
    );
    registry.check_interrupts();
    assert_eq!(completed_messages(&events).len(), 1);
}

#[test]
fn esc가_메뉴만_닫고_claude가_계속_일하면_다음_hook이_상태를_다시_맞춘다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (manager, id, token) = start_waiting_session(&registry, "오래 생각해 줘");
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();
    let press_escape = || {
        let status = manager.get_session(&id).ok().map(|s| s.status);
        registry.escape_pressed(&id, status)
    };

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);
    assert!(press_escape());
    let stopped = wait_until(&manager, &id, |s| s.status == SessionStatus::Unread);
    assert_eq!(stopped.final_message.as_deref(), Some(ESCAPE_MESSAGE));
    assert!(
        !press_escape(),
        "이미 멈춘 세션에서 또 누르면 아무 일도 없다"
    );

    // 사실은 계속 일하고 있었다 → 도구 소식에 작업 중, 응답 끝에 진짜 답으로.
    send(hook(
        "PostToolUse",
        json!({ "tool_name": "Read", "tool_input": { "file_path": "a.txt" } }),
    ));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);
    let path = transcript(
        dir.path(),
        &[
            json!({ "type": "user", "message": { "content": "오래 생각해 줘" } }),
            json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "다 생각했어요." }] } }),
        ],
    );
    send(hook("Stop", json!({ "transcript_path": path })));
    let done = wait_until(&manager, &id, |s| {
        s.final_message.as_deref() == Some("다 생각했어요.")
    });
    assert_eq!(done.status, SessionStatus::Unread);
    manager.cancel_session(&id).unwrap();
}

#[test]
fn 응답_오류로_확인_필요가_된_세션에_다시_시키면_새_턴이_시작된다() {
    // 터미널 세션의 "실패"는 CLI 프로세스가 꺼진 것뿐이라(이어 가기로 다시 연다), 살아 있는 터미널에서 다시
    // 시키는 경우는 응답 오류(StopFailure → 확인 필요)나 턴이 끝난 뒤(안 읽음·완료)다.
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (manager, id, token) = start_waiting_session(&registry, "만들어 줘");
    let send = |payload: Value| registry.deliver(&id, &token, &payload).unwrap();

    send(hook("UserPromptSubmit", json!({})));
    wait_until(&manager, &id, |s| s.status == SessionStatus::Working);
    send(hook("StopFailure", json!({})));
    let error = wait_until(&manager, &id, |s| s.status == SessionStatus::NeedsReview);
    assert!(
        error.attention_reason.unwrap().contains("응답 중 오류"),
        "응답 오류는 확인 필요로 알린다"
    );

    // 사람이 터미널에 다시 입력 → 새 턴
    send(hook("UserPromptSubmit", json!({})));
    let again = wait_until(&manager, &id, |s| s.status == SessionStatus::Working);
    assert_eq!(
        again
            .logs
            .iter()
            .filter(|l| l.event_type == "TurnStarted")
            .count(),
        2
    );
    assert_eq!(registry.turns(&id), Some(2));
    manager.cancel_session(&id).unwrap();
}

#[test]
fn 턴이_끝난_뒤의_끊김_기록이나_하위_에이전트의_끊김은_보지_않는다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    let path = transcript(dir.path(), &[]);
    registry
        .deliver(
            "s1",
            &token,
            &hook("UserPromptSubmit", json!({ "transcript_path": path })),
        )
        .unwrap();
    let sidechain = json!({ "type": "user", "isSidechain": true,
        "message": { "content": [{ "type": "text", "text": "[Request interrupted by user]" }] } });
    append(Path::new(&path), &format!("{sidechain}\n"));
    registry.check_interrupts();
    assert!(completed_messages(&events).is_empty());

    // 응답 끝 hook(답을 담은 codex 방식)으로 턴이 끝난 뒤
    registry
        .deliver(
            "s1",
            &token,
            &hook("Stop", json!({ "last_assistant_message": "끝" })),
        )
        .unwrap();
    append(
        Path::new(&path),
        &claude_line(
            "user",
            json!([{ "type": "text", "text": "[Request interrupted by user]" }]),
        ),
    );
    registry.check_interrupts();
    assert_eq!(completed_messages(&events), vec!["끝"]);
}

#[test]
fn agy가_단계를_취소하거나_허락을_거절했다고_기록하면_그_턴을_끝낸다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    let path = transcript(
        dir.path(),
        &[
            json!({ "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "status": "DONE" }),
        ],
    );
    append(Path::new(&path), "\n");
    // agy hook은 FIT 모양으로 바뀔 때 대화 기록 경로를 함께 가져온다.
    let prompt = fit::control::hooks::agy_to_claude(&json!({
        "hookEventName": "PreInvocation", "invocationNum": 0, "transcriptPath": path,
    }))
    .unwrap();
    assert_eq!(prompt["transcript_path"], json!(path));
    registry.deliver("s1", &token, &prompt).unwrap();

    let step = |status: &str, kind: &str, content: &str| {
        format!(
            "{}\n",
            json!({ "step_index": 1, "source": "MODEL", "type": kind, "status": status, "content": content })
        )
    };
    append(
        Path::new(&path),
        &step("DONE", "PLANNER_RESPONSE", "Step was canceled 라는 글"),
    );
    registry.check_interrupts();
    assert!(completed_messages(&events).is_empty());
    append(
        Path::new(&path),
        &step("CANCELED", "PLANNER_RESPONSE", "등대지기 이야기"),
    );
    registry.check_interrupts();
    assert_eq!(
        completed_messages(&events),
        vec!["답하는 중에 멈췄어요 (Esc). 터미널에서 다음 지시를 기다려요."]
    );

    registry.deliver("s1", &token, &prompt).unwrap();
    append(
        Path::new(&path),
        &format!(
            "{}\n",
            json!({ "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "ERROR",
                "error": "permission check failed for run_command: user denied permission for run_command(git log)" })
        ),
    );
    registry.check_interrupts();
    assert_eq!(
        completed_messages(&events).last().unwrap(),
        "도구를 쓰려다 멈췄어요 (거절 또는 Esc). 터미널에서 다음 지시를 기다려요."
    );
}

// ---- 대화 기록의 토큰 · 마지막 활동 ----

/// claude 응답 한 줄 (응답 ID·토큰). 같은 응답은 내용 블록마다 같은 토큰을 되풀이해 남긴다(실측).
fn claude_usage_line(id: &str, block: Value, usage: [u64; 4]) -> String {
    let [input, output, read, create] = usage;
    format!(
        "{}\n",
        json!({ "type": "assistant", "isSidechain": false, "message": {
            "id": id, "role": "assistant", "content": [block],
            "usage": { "input_tokens": input, "output_tokens": output,
                "cache_read_input_tokens": read, "cache_creation_input_tokens": create, "service_tier": "standard" } } })
    )
}

fn tokens(input: u64, output: u64, cache_read: u64, cache_creation: u64) -> TokenUsage {
    TokenUsage {
        input,
        output,
        cache_read,
        cache_creation,
    }
}

/// 받은 이벤트 중 마지막으로 센 토큰.
fn last_usage(events: &Mutex<Vec<AgentEvent>>) -> Option<TokenUsage> {
    events.lock().unwrap().iter().rev().find_map(|e| match e {
        AgentEvent::TranscriptRead { usage, .. } => *usage,
        _ => None,
    })
}

#[test]
fn claude_대화_기록의_토큰은_같은_응답을_한_번만_세고_덜_쓴_줄은_다음에_센다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    // 이어 간 대화라 지난 응답이 이미 있다: 이 파일 몫이라 처음부터 센다.
    let path = dir.path().join("transcript.jsonl");
    fs::write(
        &path,
        claude_usage_line(
            "msg_1",
            json!({ "type": "thinking", "thinking": "..." }),
            [3, 10, 100, 20],
        ) + &claude_usage_line(
            "msg_1",
            json!({ "type": "text", "text": "output_tokens 라는 글도 있어요" }),
            [3, 10, 100, 20],
        ),
    )
    .unwrap();
    let path = path.to_string_lossy().into_owned();
    registry
        .deliver(
            "s1",
            &token,
            &hook("UserPromptSubmit", json!({ "transcript_path": path })),
        )
        .unwrap();
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(3, 10, 100, 20)));

    // 덜 쓴 줄은 다 써진 뒤에 센다.
    let next = claude_usage_line(
        "msg_2",
        json!({ "type": "tool_use", "name": "Bash" }),
        [1, 7, 110, 0],
    );
    let (head, tail) = next.split_at(40);
    append(Path::new(&path), head);
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(3, 10, 100, 20)));
    append(Path::new(&path), tail);
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(4, 17, 210, 20)));

    // 줄바꿈이 아직 안 붙었어도 JSON이 온전하면 센다 (뒤에 붙는 줄바꿈으로 두 번 세지 않는다).
    let last = claude_usage_line(
        "msg_3",
        json!({ "type": "text", "text": "끝" }),
        [1, 1, 0, 0],
    );
    append(Path::new(&path), last.trim_end());
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(5, 18, 210, 20)));
    append(Path::new(&path), "\n");
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(5, 18, 210, 20)));

    // 도구 결과처럼 토큰이 없는 줄은 합계를 바꾸지 않는다.
    append(
        Path::new(&path),
        &claude_line(
            "user",
            json!([{ "type": "tool_result", "content": "\"output_tokens\": 999" }]),
        ),
    );
    registry.check_interrupts();
    assert_eq!(last_usage(&events), Some(tokens(5, 18, 210, 20)));
}

#[test]
fn agy와_codex_대화_기록의_토큰도_센다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (token, events) = interrupt_target(&registry);
    let send = |path: &Path| {
        let path = path.to_string_lossy();
        registry
            .deliver(
                "s1",
                &token,
                &hook("UserPromptSubmit", json!({ "transcript_path": path })),
            )
            .unwrap();
        registry.check_interrupts();
    };

    // agy `transcript_full.jsonl`: 모델 답마다 토큰, 단계 번호로 묶는다 (같은 단계가 다시 써져도 한 번).
    let agy = dir.path().join("transcript_full.jsonl");
    let answer = |step: u64, input: u64, read: u64, output: u64| {
        json!({ "step_index": step, "source": "MODEL", "type": "PLANNER_RESPONSE", "status": "DONE",
            "content": "", "model": "gemini-4-hydrogen-low",
            "input_tokens": input, "cache_read_tokens": read, "output_tokens": output })
        .to_string()
    };
    let lines = [
        json!({ "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "content": "목록 만들어 줘" })
            .to_string(),
        answer(1, 12124, 0, 154),
        json!({ "step_index": 2, "source": "MODEL", "type": "GENERIC", "status": "DONE" }).to_string(),
        answer(4, 2992, 10075, 109),
        answer(4, 2992, 10075, 109),
    ];
    fs::write(&agy, lines.join("\n") + "\n").unwrap();
    send(&agy);
    assert_eq!(last_usage(&events), Some(tokens(15116, 263, 10075, 0)));

    // codex rollout: 누적 합계의 마지막 것. 입력에 캐시 읽은 것이 들어 있어 뺀다.
    let codex = dir.path().join("rollout.jsonl");
    let count = |input: u64, cached: u64, output: u64| {
        json!({ "type": "event_msg", "payload": { "type": "token_count", "info": {
            "total_token_usage": { "input_tokens": input, "cached_input_tokens": cached,
                "cache_write_input_tokens": 0, "output_tokens": output, "reasoning_output_tokens": 1,
                "total_tokens": input + output } } } })
        .to_string()
    };
    let lines = [
        json!({ "type": "event_msg", "payload": { "type": "token_count", "info": null,
            "rate_limits": { "primary": { "used_percent": 38.0 } } } })
        .to_string(),
        count(20326, 6912, 285),
        count(46334, 26112, 721),
    ];
    fs::write(&codex, lines.join("\n") + "\n").unwrap();
    send(&codex);
    assert_eq!(last_usage(&events), Some(tokens(20222, 721, 26112, 0)));
}

#[test]
fn 세션은_토큰과_마지막_활동을_남기고_이어_가도_같은_기록을_두_번_세지_않는다() {
    let dir = TempDir::new().unwrap();
    let registry = HookRegistry::new(dir.path().to_path_buf());
    let (manager, id, slot) = start_waiting_session_with_slot(&registry, "목록 만들어 줘");
    let token = wait_token(&slot);
    let started = manager.get_session(&id).unwrap();
    assert_eq!(started.last_activity_at, None, "아직 활동이 없다");
    assert_eq!(started.usage, None);

    let path = dir.path().join("conversation.jsonl");
    fs::write(&path, claude_line("user", json!("목록 만들어 줘"))).unwrap();
    let path = path.to_string_lossy().into_owned();
    registry
        .deliver(
            &id,
            &token,
            &hook("UserPromptSubmit", json!({ "transcript_path": path })),
        )
        .unwrap();
    let working = wait_until(&manager, &id, |s| s.last_activity_at.is_some());

    // 도구 없이 생각만 해도 턴이 열린 동안 기록이 늘면 활동이다.
    thread::sleep(Duration::from_millis(20));
    append(
        Path::new(&path),
        &claude_usage_line(
            "msg_1",
            json!({ "type": "thinking", "thinking": "..." }),
            [3, 10, 100, 20],
        ),
    );
    registry.check_interrupts();
    let thinking = wait_until(&manager, &id, |s| s.usage == Some(tokens(3, 10, 100, 20)));
    assert!(thinking.last_activity_at > working.last_activity_at);
    assert_eq!(thinking.updated_at, working.updated_at, "상태는 그대로");
    assert_eq!(
        thinking.logs.len(),
        working.logs.len(),
        "세션 기록에 안 남김"
    );

    // 응답 끝: 마지막 답 줄의 토큰까지 센 뒤에 안 읽음이 된다.
    append(
        Path::new(&path),
        &claude_usage_line(
            "msg_2",
            json!({ "type": "text", "text": "다 만들었어요" }),
            [1, 7, 110, 0],
        ),
    );
    registry
        .deliver(
            &id,
            &token,
            &hook("Stop", json!({ "transcript_path": path })),
        )
        .unwrap();
    let done = wait_until(&manager, &id, |s| s.status == SessionStatus::Unread);
    assert_eq!(done.usage, Some(tokens(4, 17, 210, 20)));
    let finished_at = done.last_activity_at;

    // 턴이 끝난 뒤에 늘어난 기록, 사람의 읽음 처리는 활동이 아니다.
    append(Path::new(&path), &claude_line("user", json!([])));
    registry.check_interrupts();
    manager.mark_read(&id).unwrap();
    let read = manager.get_session(&id).unwrap();
    assert_eq!(read.last_activity_at, finished_at);

    // 이어 가기: 같은 대화 기록을 처음부터 다시 세도 두 번 더하지 않는다.
    manager.cancel_session(&id).unwrap();
    wait_until(&manager, &id, |s| !s.running);
    *slot.lock().unwrap() = None;
    manager.resume_session(&id).unwrap();
    let token = wait_token(&slot);
    registry
        .deliver(
            &id,
            &token,
            &hook("UserPromptSubmit", json!({ "transcript_path": path })),
        )
        .unwrap();
    append(
        Path::new(&path),
        &claude_usage_line(
            "msg_3",
            json!({ "type": "text", "text": "이어서 했어요" }),
            [2, 3, 0, 0],
        ),
    );
    registry.check_interrupts();
    wait_until(&manager, &id, |s| s.usage == Some(tokens(6, 20, 210, 20)));

    // `/clear`로 새 대화 기록이 생기면 따로 세어 더한다.
    let fresh = dir.path().join("fresh.jsonl");
    fs::write(
        &fresh,
        claude_usage_line(
            "msg_9",
            json!({ "type": "text", "text": "새 대화" }),
            [5, 5, 0, 0],
        ),
    )
    .unwrap();
    let fresh = fresh.to_string_lossy().into_owned();
    registry
        .deliver(
            &id,
            &token,
            &hook("UserPromptSubmit", json!({ "transcript_path": fresh })),
        )
        .unwrap();
    registry.check_interrupts();
    let both = wait_until(&manager, &id, |s| s.usage == Some(tokens(11, 25, 210, 20)));
    assert_eq!(both.usage_parts.len(), 2);
    manager.cancel_session(&id).unwrap();
}
