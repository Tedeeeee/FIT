//! 구독 CLI(claude · agy · codex) 연동 계층 테스트.
//! 실제 캡처한 stream-json / JSONL 출력 파싱, stdin 전용 명령 구성(argv 인젝션 차단과 내장 도구 비활성화),
//! agy 잠금 설정과 내장 도구 실행 감지, CliLlmClient의 도구 이력 직렬화를 검증한다.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fit::harness::cli::{
    AGY_LOCKDOWN_SETTINGS, CliExecutionResult, CliLlmClient, CliProcessRunner, CliVendor,
    PromptExecutor, parse,
};
use fit::harness::llm::{ConversationMessage, LlmClient, LlmRequest, StopReason, ToolCall};
use serde_json::{Value, json};

fn runner(vendor: CliVendor, executable: &str, model: Option<&str>) -> CliProcessRunner {
    CliProcessRunner::new(
        vendor,
        executable,
        model,
        Some(Path::new(".")),
        Duration::from_secs(30),
        Arc::new(|| false),
    )
}

/// `expected`가 `actual` 안에 (사이에 다른 값이 끼어도) 순서대로 들어 있는지 본다.
fn contains_subsequence(actual: &[String], expected: &[&str]) -> bool {
    let mut rest = actual.iter();
    expected.iter().all(|want| rest.any(|item| item == want))
}

fn error_of(result: &CliExecutionResult) -> &str {
    result.error_message.as_deref().unwrap_or_default()
}

#[test]
fn claude_stream_json에서_응답_텍스트_stop_reason_세션_id_토큰_비용을_파싱한다() {
    let lines = [
        "non-json warning line ignored",
        r#"{"type":"system","subtype":"init","session_id":"claude-sess-1","model":"claude-opus-5-5"}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","session_id":"claude-sess-1","result":"OK","total_cost_usd":0.13,"usage":{"input_tokens":2,"cache_read_input_tokens":100,"cache_creation_input_tokens":50,"output_tokens":4}}"#,
    ];

    let result = parse(CliVendor::Claude, &lines, 0);

    assert!(result.success);
    assert_eq!(result.vendor, CliVendor::Claude);
    assert_eq!(result.remote_session_id.as_deref(), Some("claude-sess-1"));
    assert_eq!(result.response_text, "OK");
    assert_eq!(result.stop_reason, StopReason::EndTurn);
    assert_eq!(result.input_tokens, 152);
    assert_eq!(result.output_tokens, 4);
    assert_eq!(result.cost_usd, 0.13);
}

#[test]
fn agy_stream_json에서_conversation_id_응답_텍스트_토큰_사용량을_파싱한다() {
    let lines = [
        r#"{"event":"init","conversation_id":"agy-conv-1","init":{"model":"Gemini 4 Hydrogen (Low)"}}"#,
        r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"OK"}}"#,
        r#"{"event":"result","result":{"conversation_id":"agy-conv-1","status":"SUCCESS","response":"OK\n","usage":{"input_tokens":1200,"output_tokens":20}}}"#,
    ];

    let result = parse(CliVendor::Agy, &lines, 0);

    assert!(result.success);
    assert_eq!(result.vendor, CliVendor::Agy);
    assert_eq!(result.remote_session_id.as_deref(), Some("agy-conv-1"));
    assert_eq!(result.response_text, "OK\n");
    assert_eq!(result.input_tokens, 1200);
    assert_eq!(result.output_tokens, 20);
}

#[test]
fn result_이벤트가_없거나_cli_오류면_실패_결과와_오류_메시지를_돌려준다() {
    let missing = parse(CliVendor::Agy, &[r#"{"event":"init"}"#], 1);
    assert!(!missing.success);
    assert!(
        error_of(&missing).contains("result 이벤트를 찾지 못했습니다"),
        "{missing:?}"
    );

    let claude_error = parse(
        CliVendor::Claude,
        &[r#"{"type":"result","is_error":true,"result":"로그인 만료"}"#],
        1,
    );
    assert!(!claude_error.success);
    assert!(
        error_of(&claude_error).contains("로그인 만료"),
        "{claude_error:?}"
    );
}

#[test]
fn claude와_agy는_프롬프트를_argv에_넣지_않고_stdin_모드로_구성하며_claude_내장_도구를_항상_끈다() {
    let claude = runner(CliVendor::Claude, "claude", Some("claude-sonnet"));
    assert_eq!(
        claude.build_command(None).unwrap(),
        [
            "claude",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--tools",
            "",
            "--model",
            "claude-sonnet",
        ]
    );

    let agy = runner(CliVendor::Agy, "agy", Some("Gemini 4 Hydrogen (Low)"));
    let lockdown = Path::new("fit-agy-lockdown.json");
    let agy_cmd = agy.build_command(Some(lockdown)).unwrap();
    assert_eq!(
        agy_cmd,
        [
            "agy",
            "--input-format",
            "text",
            "--output-format",
            "stream-json",
            "--settings",
            "fit-agy-lockdown.json",
            "--model",
            "Gemini 4 Hydrogen (Low)",
            "--print-timeout",
            "30s",
        ]
    );
    assert!(!agy_cmd.iter().any(|arg| arg == "-p"));
    assert_eq!(
        agy.build_command(None).unwrap_err(),
        "agy 잠금 설정 파일이 필요합니다."
    );
}

#[test]
fn codex는_exec_stdin_모드에_개인_설정_무시_기록_미저장_read_only_샌드박스_셸_도구_웹_검색_끄기를_적용한다()
 {
    let cmd = runner(CliVendor::Codex, "codex.cmd", None)
        .build_command(None)
        .unwrap();

    assert_eq!(
        cmd[..8],
        [
            "codex.cmd",
            "exec",
            "--json",
            "--ephemeral",
            "--skip-git-repo-check",
            "--ignore-user-config",
            "--sandbox",
            "read-only"
        ]
    );
    assert_eq!(cmd.last().map(String::as_str), Some("-"));
    let joined = cmd.join(" ");
    for feature in [
        "shell_tool",
        "unified_exec",
        "apps",
        "plugins",
        "browser_use",
        "computer_use",
    ] {
        assert!(
            joined.contains(&format!("--disable {feature}")),
            "{feature} 비활성화 누락: {joined}"
        );
    }
    assert!(
        contains_subsequence(&cmd, &["-c", "web_search=disabled", "-"]),
        "{joined}"
    );
    assert!(
        !cmd.iter()
            .any(|arg| arg == "-m" || arg == "--dangerously-bypass-approvals-and-sandbox"),
        "{joined}"
    );

    let with_model = runner(CliVendor::Codex, "codex.cmd", Some("gpt-5.5"))
        .build_command(None)
        .unwrap();
    assert!(
        contains_subsequence(&with_model, &["-m", "gpt-5.5", "-"]),
        "{with_model:?}"
    );
}

#[test]
fn codex_jsonl에서_thread_id_마지막_agent_message_토큰을_읽고_경고_item은_실패로_보지_않는다() {
    let lines = [
        "2026-12-09T07:21:56Z ERROR rmcp::transport::worker: stderr 경고 줄은 무시",
        r#"{"type":"thread.started","thread_id":"codex-thread-1"}"#,
        r#"{"type":"turn.started"}"#,
        r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Model metadata not found"}}"#,
        r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"확인하겠습니다."}}"#,
        r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"최종 답변"}}"#,
        r#"{"type":"turn.completed","usage":{"input_tokens":36327,"cached_input_tokens":12928,"output_tokens":293}}"#,
    ];

    let result = parse(CliVendor::Codex, &lines, 0);

    assert!(result.success, "{result:?}");
    assert_eq!(result.vendor, CliVendor::Codex);
    assert_eq!(result.remote_session_id.as_deref(), Some("codex-thread-1"));
    assert_eq!(result.response_text, "최종 답변");
    assert_eq!(result.input_tokens, 36327);
    assert_eq!(result.output_tokens, 293);
}

#[test]
fn codex_turn_failed는_오류_메시지와_함께_실패로_완료_이벤트가_없으면_결과_누락_실패로_처리한다() {
    let failed = parse(
        CliVendor::Codex,
        &[
            r#"{"type":"thread.started","thread_id":"t1"}"#,
            r#"{"type":"error","message":"model_not_found"}"#,
            r#"{"type":"turn.failed","error":{"message":"The model is not supported"}}"#,
        ],
        1,
    );
    assert!(!failed.success);
    assert!(error_of(&failed).contains("not supported"), "{failed:?}");

    let missing = parse(
        CliVendor::Codex,
        &[r#"{"type":"thread.started","thread_id":"t2"}"#],
        0,
    );
    assert!(!missing.success);
    assert!(
        error_of(&missing).contains("찾지 못했습니다"),
        "{missing:?}"
    );
}

#[test]
fn codex가_명령_실행_파일_변경_같은_내장_도구를_완료하면_응답이_성공이어도_실패로_바꾼다() {
    let result = parse(
        CliVendor::Codex,
        &[
            r#"{"type":"item.completed","item":{"type":"command_execution","command":"type .env","status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"type":"file_change","status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"완료"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":1,"output_tokens":1}}"#,
        ],
        0,
    );

    assert!(!result.success);
    assert!(error_of(&result).contains("FIT 보안 훅"), "{result:?}");
    assert!(
        error_of(&result).contains("command_execution, file_change"),
        "{result:?}"
    );
}

#[test]
fn agy_잠금_설정은_strict_모드와_셸_파일_읽기_쓰기_mcp_url_읽기_deny_규칙을_담은_유효한_json이다() {
    let settings: Value = serde_json::from_str(AGY_LOCKDOWN_SETTINGS).expect("유효한 JSON");

    assert_eq!(settings["toolPermission"], json!("strict"));
    let mut deny: Vec<&str> = settings["permissions"]["deny"]
        .as_array()
        .expect("deny 배열")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    deny.sort_unstable();
    let mut expected = [
        "command(*)",
        "read_file(*)",
        "write_file(*)",
        "mcp(*)",
        "read_url(*)",
    ];
    expected.sort_unstable();
    assert_eq!(deny, expected);
}

#[test]
fn agy가_내장_도구를_실제로_실행하면_응답이_성공이어도_실패로_바꾸고_거부된_도구는_문제_삼지_않는다()
 {
    let result = r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"완료"}}"#;

    let ran = parse(
        CliVendor::Agy,
        &[
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"write_file"}}"#,
            r#"{"event":"step_update","step_update":{"state":"DONE","step_type":"tool","tool_name":"run_command"}}"#,
            result,
        ],
        0,
    );
    assert!(!ran.success);
    assert!(error_of(&ran).contains("FIT 보안 훅"), "{ran:?}");
    assert!(
        error_of(&ran).contains("write_file, run_command"),
        "{ran:?}"
    );

    let denied = parse(
        CliVendor::Agy,
        &[
            r#"{"event":"step_update","step_update":{"state":"ACTIVE","step_type":"tool","tool_name":"read_file"}}"#,
            r#"{"event":"step_update","step_update":{"state":"ERROR","step_type":"tool","tool_name":"read_file"}}"#,
            result,
        ],
        0,
    );
    assert!(denied.success, "{denied:?}");
    assert_eq!(denied.response_text, "완료");
}

/// 받은 프롬프트를 기록하고 정해 둔 결과를 돌려주는 가짜 CLI 실행기.
struct StubExecutor {
    result: CliExecutionResult,
    prompts: Mutex<Vec<String>>,
}

impl PromptExecutor for StubExecutor {
    fn execute_prompt(&self, prompt: &str) -> Result<CliExecutionResult, String> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        Ok(self.result.clone())
    }
}

impl PromptExecutor for &StubExecutor {
    fn execute_prompt(&self, prompt: &str) -> Result<CliExecutionResult, String> {
        (**self).execute_prompt(prompt)
    }
}

fn cli_result(
    vendor: CliVendor,
    success: bool,
    text: &str,
    exit_code: i32,
    error: Option<&str>,
) -> CliExecutionResult {
    CliExecutionResult {
        vendor,
        remote_session_id: None,
        success,
        response_text: text.to_string(),
        stop_reason: StopReason::EndTurn,
        input_tokens: 0,
        output_tokens: 0,
        cost_usd: 0.0,
        exit_code,
        error_message: error.map(str::to_string),
    }
}

#[test]
fn cli_llm_client는_도구_호출과_결과_이력을_빠짐없이_직렬화해_넘기고_성공_응답을_llm_response로_바꾼다()
 {
    let stub = StubExecutor {
        result: CliExecutionResult {
            remote_session_id: Some("s1".to_string()),
            input_tokens: 10,
            output_tokens: 5,
            cost_usd: 0.01,
            ..cli_result(CliVendor::Claude, true, "반갑습니다\n", 0, None)
        },
        prompts: Mutex::new(Vec::new()),
    };
    let mut args = serde_json::Map::new();
    args.insert("path".to_string(), json!("README.md"));
    let request = LlmRequest {
        session_id: "sess-1".to_string(),
        messages: vec![
            ConversationMessage::system("규칙"),
            ConversationMessage::user("README 읽어 줘"),
            ConversationMessage::assistant(
                "읽겠습니다.",
                vec![ToolCall::new("c1", "read_file", args)],
            ),
            ConversationMessage::tool_result("c1", "파일 없음", true),
        ],
        tools: Vec::new(),
        max_tokens: 1024,
    };

    let response = CliLlmClient::new(&stub)
        .complete(&request)
        .expect("성공 응답");

    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(response.text, "반갑습니다");
    let prompts = stub.prompts.lock().unwrap();
    let prompt = prompts.first().expect("프롬프트 전달");
    for expected in [
        "[SYSTEM]",
        "규칙",
        "[TOOL_CALL id=c1 name=read_file args={path=README.md}]",
        "[TOOL_RESULT callId=c1 ERROR]",
        "파일 없음",
    ] {
        assert!(prompt.contains(expected), "'{expected}' 누락:\n{prompt}");
    }
}

#[test]
fn cli_llm_client는_cli_실행이_실패하면_오류를_돌려줘_agent_loop가_turn_failed로_처리하게_한다() {
    let stub = StubExecutor {
        result: cli_result(CliVendor::Agy, false, "", 1, Some("인증 필요")),
        prompts: Mutex::new(Vec::new()),
    };
    let request = LlmRequest {
        session_id: "sess-1".to_string(),
        messages: vec![ConversationMessage::user("안녕")],
        tools: Vec::new(),
        max_tokens: 1024,
    };

    let error = CliLlmClient::new(&stub).complete(&request).unwrap_err();

    assert!(error.contains("인증 필요"), "{error}");
}
