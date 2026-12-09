//! JSONL 전수 로깅 통합 테스트: AgentLoop + 로컬 도구 + 보안 훅 실행 중 나온 모든 이벤트가
//! 세션별 JSONL 파일에 빠짐없이 기록되는지(실제 파일 쓰기, .env 차단, 완료 이벤트 포함) 확인한다.

#![allow(non_snake_case)]

mod harness_support;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fit::harness::agent_loop::{AgentLoop, AgentLoopConfig, LoopStatus};
use fit::harness::hook::HookRunner;
use fit::harness::hook::security::WorkspaceSecurityHook;
use fit::harness::llm::{LlmResponse, ToolCall};
use fit::harness::log::JsonlEventLogger;
use fit::harness::tool::ToolRegistry;
use fit::harness::tool::local::{ReadFileTool, WriteFileTool};
use fit::harness::tool::path_guard::WorkspacePathGuard;
use harness_support::{ScriptedLlm, args};
use serde_json::{Value, json};

#[test]
fn AgentLoop과_로컬_도구와_보안_훅과_JSONL_기록기를_함께_돌리면_모든_이벤트가_JSONL로_남는다() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let logs = temp.path().join("logs");
    fs::create_dir_all(&workspace).unwrap();

    let guard = WorkspacePathGuard::new(&workspace);
    let registry = ToolRegistry::new()
        .register(WriteFileTool::new(guard.clone()))
        .unwrap()
        .register(ReadFileTool::new(guard.clone()))
        .unwrap();
    let hooks = HookRunner::of(vec![Arc::new(WorkspaceSecurityHook::new(guard))]);
    let logger = Arc::new(JsonlEventLogger::new(&logs));
    let llm = ScriptedLlm::new(vec![
        LlmResponse::tool_use(
            "메모 파일 저장과 .env 확인 시도",
            vec![
                ToolCall::new(
                    "c1",
                    "write_file",
                    args(json!({ "path": "notes/demo.txt", "content": "hello fit" })),
                ),
                ToolCall::new("c2", "read_file", args(json!({ "path": ".env" }))),
            ],
        ),
        LlmResponse::end_turn("안전한 파일만 저장하고 종료했습니다."),
    ]);
    let agent_loop = AgentLoop::new(
        llm,
        registry,
        hooks,
        AgentLoopConfig::defaults(),
        logger.clone(),
    );

    let result = agent_loop.run("session/001", "sys", "데모 작업", &AtomicBool::new(false));

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(
        fs::read_to_string(workspace.join("notes/demo.txt")).unwrap(),
        "hello fit"
    );

    let log_file = logger.log_file_for("session/001");
    assert!(log_file.exists(), "{}", log_file.display());
    let lines: Vec<Value> = fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event_types: Vec<&str> = lines
        .iter()
        .map(|l| l["eventType"].as_str().unwrap())
        .collect();
    assert_eq!(
        event_types,
        [
            "TurnStarted",
            "ToolRequested",
            "ToolExecuted",
            "ToolRequested",
            "ToolBlocked",
            "TurnStarted",
            "TurnCompleted"
        ]
    );
    let blocked = &lines[4];
    assert_eq!(blocked["toolName"], "read_file");
    assert!(blocked["reason"].as_str().unwrap().contains(".env"));
    assert!(lines.iter().all(|l| l["sessionId"] == "session/001"));
    // 시각은 API 스냅샷과 같은 UTC `Z` 형식으로 남긴다 (Java Instant 표기와 동일).
    assert!(
        lines
            .iter()
            .all(|l| l["timestamp"].as_str().is_some_and(|t| t.ends_with('Z')))
    );
}
