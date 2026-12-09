//! 아래층 하네스 코어 루프(AgentLoop)의 제어 흐름, 안전장치, 오류 격리, 취소 타이밍 테스트.
//! - 정상 TOOL_USE → 도구 실행 → PostToolUse 안내/차단 → END_TURN 흐름과 append-only·toolCallId 짝
//! - MAX_TOKENS 잘린 응답의 tool_use 미실행, 이력 미오염, ceiling 상한, 재시도 초과 시 FAILED
//! - PreToolUse 다중 도구 부분 차단, 훅 오류 시 fail-closed 차단
//! - Stop 완료 게이트 재시도(stopAttempt 증가), 연속/누적 차단 상한 초과 시 NeedsUserInput
//! - LlmClient·리스너 오류 격리와 경계 stopReason(빈 TOOL_USE, REFUSAL, maxTurns)
//! - 취소(시작 전, LLM 응답 직후, 다중 도구 실행 도중)와 별도 스레드 실행

#![allow(non_snake_case)]

mod harness_support;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use fit::harness::agent_loop::{AgentLoop, AgentLoopConfig, LoopStatus};
use fit::harness::event::{AgentEvent, noop_listener};
use fit::harness::hook::{HookDecision, HookPoint, HookRunner};
use fit::harness::llm::{LlmRequest, LlmResponse, MessageRole, ToolCall};
use fit::harness::tool::{ToolRegistry, ToolResult};
use harness_support::{EventLog, ScriptedLlm, SimpleTool, args, hook};
use serde_json::json;

fn not_cancelled() -> AtomicBool {
    AtomicBool::new(false)
}

#[test]
fn 정상_루프는_append_only_접두사와_tool_use_tool_result_짝과_PostToolUse_안내와_이벤트_순서를_지킨다()
 {
    let llm = ScriptedLlm::new(vec![
        LlmResponse::tool_use(
            "파일을 읽어볼게요.",
            vec![ToolCall::new(
                "call-1",
                "read_file",
                args(json!({ "path": "README.md" })),
            )],
        ),
        LlmResponse::end_turn("요약을 완료했습니다."),
    ]);
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("read_file", &["path"], |a| {
            Ok(ToolResult::ok(format!(
                "content of {}",
                a["path"].as_str().unwrap()
            )))
        }))
        .unwrap();
    let post_hook = hook("post-note", HookPoint::PostToolUse, |_| {
        Ok(HookDecision::allow_with_context("중요 규칙을 잊지 마세요."))
    });
    let events = EventLog::new();
    let agent_loop = AgentLoop::new(
        llm.clone(),
        registry,
        HookRunner::of(vec![post_hook]),
        AgentLoopConfig::defaults(),
        events.clone(),
    );

    let result = agent_loop.run(
        "sess-1",
        "system prompt",
        "README 요약해 줘",
        &not_cancelled(),
    );

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(result.message, "요약을 완료했습니다.");
    assert_eq!(result.turns_used, 2);
    assert_eq!(
        events.type_names(),
        [
            "TurnStarted",
            "ToolRequested",
            "ToolExecuted",
            "TurnStarted",
            "TurnCompleted"
        ]
    );

    // append-only: 요청 1의 전체 메시지가 요청 2 메시지의 정확한 접두사여야 한다
    let requests = llm.requests();
    let first = &requests[0].messages;
    let second = &requests[1].messages;
    assert_eq!(&second[..first.len()], first.as_slice());

    // assistant(tool_use) 바로 뒤에 같은 toolCallId의 tool_result가 짝을 이뤄야 한다
    let assistant = &second[first.len()];
    let tool_result = &second[first.len() + 1];
    assert_eq!(assistant.role, MessageRole::Assistant);
    assert_eq!(
        assistant
            .tool_calls
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        ["call-1"]
    );
    assert_eq!(tool_result.role, MessageRole::ToolResult);
    assert_eq!(tool_result.tool_call_id.as_deref(), Some("call-1"));
    assert!(!tool_result.is_error);
    assert!(tool_result.content.contains("content of README.md"));
    assert!(
        tool_result
            .content
            .contains("[Hook 안내] 중요 규칙을 잊지 마세요.")
    );
}

#[test]
fn MAX_TOKENS로_잘린_응답의_tool_use는_실행하지_않고_이력에서도_빼며_ceiling_상한_안에서_재시도한다()
 {
    let executions = Arc::new(AtomicU32::new(0));
    let llm = ScriptedLlm::new(vec![
        LlmResponse::max_tokens(
            "잘린 응답",
            vec![ToolCall::new(
                "call-trunc",
                "bash",
                args(json!({ "command": "git checkout -- src/" })),
            )],
        ),
        LlmResponse::end_turn("안전하게 다시 답했습니다."),
    ]);
    let counter = executions.clone();
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("bash", &["command"], move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(ToolResult::ok("executed"))
        }))
        .unwrap();
    let events = EventLog::new();
    let config = AgentLoopConfig::new(10, 3, 6, 1024, 1500, 2).unwrap();
    let agent_loop = AgentLoop::new(
        llm.clone(),
        registry,
        HookRunner::empty(),
        config,
        events.clone(),
    );

    let result = agent_loop.run("sess-2", "sys", "작업해 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert_eq!(events.count("ToolRequested"), 0);
    assert!(events.events().iter().any(|e| matches!(
        e,
        AgentEvent::TurnRetried {
            next_max_tokens: 1500,
            ..
        }
    )));
    let requests = llm.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].max_tokens, 1024);
    assert_eq!(requests[1].max_tokens, 1500);
    // 잘린 메시지와 call-trunc ID가 다음 요청 이력을 오염시키지 않아야 한다
    assert_eq!(requests[1].messages, requests[0].messages);
    assert!(
        !requests[1]
            .messages
            .iter()
            .any(|m| m.tool_calls.iter().any(|c| c.id == "call-trunc"))
    );
}

#[test]
fn MAX_TOKENS_재시도_상한을_넘기면_도구를_실행하지_않고_FAILED와_TurnFailed를_돌려준다() {
    let executions = Arc::new(AtomicU32::new(0));
    let llm = ScriptedLlm::new(vec![
        LlmResponse::max_tokens(
            "잘림 1",
            vec![ToolCall::new(
                "c1",
                "bash",
                args(json!({ "command": "echo 1" })),
            )],
        ),
        LlmResponse::max_tokens(
            "잘림 2",
            vec![ToolCall::new(
                "c2",
                "bash",
                args(json!({ "command": "echo 2" })),
            )],
        ),
    ]);
    let counter = executions.clone();
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("bash", &["command"], move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(ToolResult::ok("executed"))
        }))
        .unwrap();
    let events = EventLog::new();
    let config = AgentLoopConfig::new(10, 3, 6, 1024, 4096, 1).unwrap();
    let agent_loop = AgentLoop::new(llm, registry, HookRunner::empty(), config, events.clone());

    let result = agent_loop.run("sess-max-fail", "sys", "길게 써 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::Failed);
    assert!(result.message.contains("MAX_TOKENS"));
    assert_eq!(executions.load(Ordering::SeqCst), 0);
    assert!(events.count("TurnFailed") > 0);
}

#[test]
fn 한_응답의_다중_도구_중_가운데_하나만_PreToolUse로_막히면_나머지만_실행하고_tool_result_세_개의_짝을_지킨다()
 {
    let executed = Arc::new(Mutex::new(Vec::<String>::new()));
    let llm = ScriptedLlm::new(vec![
        LlmResponse::tool_use(
            "3개 실행할게요.",
            vec![
                ToolCall::new("c1", "bash", args(json!({ "command": "echo first" }))),
                ToolCall::new("c2", "bash", args(json!({ "command": "rm -rf /" }))),
                ToolCall::new("c3", "bash", args(json!({ "command": "echo third" }))),
            ],
        ),
        LlmResponse::end_turn("안전한 명령만 실행했습니다."),
    ]);
    let order = executed.clone();
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("bash", &["command"], move |a| {
            let command = a["command"].as_str().unwrap().to_string();
            order.lock().unwrap().push(command.clone());
            Ok(ToolResult::ok(format!("ran: {command}")))
        }))
        .unwrap();
    let block_rm = hook("block-rm", HookPoint::PreToolUse, |ctx| {
        let command = ctx
            .tool_call
            .as_ref()
            .and_then(|c| c.arguments.get("command"))
            .and_then(|v| v.as_str());
        Ok(match command {
            Some(cmd) if cmd.contains("rm -rf") => {
                HookDecision::block("위험한 삭제 명령(rm -rf)은 금지됩니다.")
            }
            _ => HookDecision::allow(),
        })
    });
    let events = EventLog::new();
    let agent_loop = AgentLoop::new(
        llm.clone(),
        registry,
        HookRunner::of(vec![block_rm]),
        AgentLoopConfig::defaults(),
        events.clone(),
    );

    let result = agent_loop.run("sess-multi", "sys", "정리해 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(*executed.lock().unwrap(), ["echo first", "echo third"]);
    assert_eq!(events.count("ToolExecuted"), 2);
    assert_eq!(events.count("ToolBlocked"), 1);
    let requests = llm.requests();
    let tool_results: Vec<_> = requests[1]
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::ToolResult)
        .collect();
    assert_eq!(
        tool_results
            .iter()
            .map(|m| m.tool_call_id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["c1", "c2", "c3"]
    );
    assert_eq!(
        tool_results.iter().map(|m| m.is_error).collect::<Vec<_>>(),
        [false, true, false]
    );
}

#[test]
fn PostToolUse_훅이_Block을_돌려주면_그_tool_result를_오류로_표시하고_사유를_덧붙인다() {
    let llm = ScriptedLlm::new(vec![
        LlmResponse::tool_use(
            "실행",
            vec![ToolCall::new(
                "c1",
                "read_file",
                args(json!({ "path": ".env" })),
            )],
        ),
        LlmResponse::end_turn("중단했습니다."),
    ]);
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("read_file", &["path"], |_| {
            Ok(ToolResult::ok("SECRET=123"))
        }))
        .unwrap();
    let post_block = hook("secret-leak-check", HookPoint::PostToolUse, |_| {
        Ok(HookDecision::block(
            "민감한 비밀값이 출력에 포함되었습니다.",
        ))
    });
    let agent_loop = AgentLoop::new(
        llm.clone(),
        registry,
        HookRunner::of(vec![post_block]),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );

    agent_loop.run("sess-post-block", "sys", "확인해 줘", &not_cancelled());

    let requests = llm.requests();
    let tool_result = requests[1]
        .messages
        .iter()
        .find(|m| m.role == MessageRole::ToolResult)
        .unwrap();
    assert!(tool_result.is_error);
    assert!(
        tool_result
            .content
            .contains("[PostToolUse 차단] 민감한 비밀값이 출력에 포함되었습니다.")
    );
}

#[test]
fn Stop_완료_게이트는_stopAttempt를_1에서_2로_올리며_한_번_막은_뒤_다음_턴에_통과시킨다() {
    let attempts = Arc::new(Mutex::new(Vec::<u32>::new()));
    let llm = ScriptedLlm::new(vec![
        LlmResponse::end_turn("첫 번째 완료 시도"),
        LlmResponse::end_turn("테스트 고치고 다시 완료했습니다."),
    ]);
    let observed = attempts.clone();
    let stop_gate = hook("test-gate", HookPoint::Stop, move |ctx| {
        observed.lock().unwrap().push(ctx.stop_attempt);
        Ok(if ctx.stop_attempt == 1 {
            HookDecision::block("테스트 1건 실패: OrderServiceTest:42")
        } else {
            HookDecision::allow()
        })
    });
    let agent_loop = AgentLoop::new(
        llm.clone(),
        ToolRegistry::new(),
        HookRunner::of(vec![stop_gate]),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );

    let result = agent_loop.run("sess-4", "sys", "버그 고쳐 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(*attempts.lock().unwrap(), [1, 2]);
    assert!(
        llm.requests()[1]
            .messages
            .iter()
            .any(|m| m.content.contains("OrderServiceTest:42"))
    );
}

#[test]
fn Stop_완료_게이트가_연속_3회_막히면_TurnCompleted_없이_NeedsUserInput으로_올린다() {
    let llm = ScriptedLlm::new(vec![
        LlmResponse::end_turn("시도 1"),
        LlmResponse::end_turn("시도 2"),
        LlmResponse::end_turn("시도 3"),
    ]);
    let always_fail = hook("failing-db-gate", HookPoint::Stop, |_| {
        Ok(HookDecision::block("로컬 DB 연결 실패"))
    });
    let events = EventLog::new();
    let agent_loop = AgentLoop::new(
        llm,
        ToolRegistry::new(),
        HookRunner::of(vec![always_fail]),
        AgentLoopConfig::defaults(),
        events.clone(),
    );

    let result = agent_loop.run("sess-5", "sys", "마이그레이션 실행해 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::NeedsUserInput);
    assert_eq!(result.turns_used, 3);
    assert_eq!(events.count("TurnCompleted"), 0);
    assert!(events.events().iter().any(|e| matches!(
        e,
        AgentEvent::NeedsUserInput { attempt_count: 3, reason, .. } if reason.contains("로컬 DB 연결 실패")
    )));
}

#[test]
fn END_TURN_차단과_사소한_TOOL_USE를_번갈아_연속_카운터를_우회해도_누적_차단_상한에서_올린다() {
    let llm = ScriptedLlm::new(vec![
        LlmResponse::end_turn("시도 1"),
        LlmResponse::tool_use(
            "시간 끌기 1",
            vec![ToolCall::new("t1", "noop", args(json!({})))],
        ),
        LlmResponse::end_turn("시도 2"),
        LlmResponse::tool_use(
            "시간 끌기 2",
            vec![ToolCall::new("t2", "noop", args(json!({})))],
        ),
        LlmResponse::end_turn("시도 3"),
    ]);
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("noop", &[], |_| Ok(ToolResult::ok("ok"))))
        .unwrap();
    let always_fail = hook("always-fail", HookPoint::Stop, |_| {
        Ok(HookDecision::block("테스트 실패"))
    });
    let config = AgentLoopConfig::new(20, 2, 3, 4096, 8192, 1).unwrap();
    let agent_loop = AgentLoop::new(
        llm,
        registry,
        HookRunner::of(vec![always_fail]),
        config,
        noop_listener(),
    );

    let result = agent_loop.run("sess-total-stop", "sys", "고쳐 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::NeedsUserInput);
    assert!(
        result.message.contains("누적 3회 차단"),
        "{}",
        result.message
    );
}

#[test]
fn LlmClient_오류는_TurnFailed로_끝내고_리스너_패닉은_격리하며_훅_오류_시_도구를_막는다() {
    // 1) LlmClient 오류 → TurnFailed + FAILED
    let failing_events = EventLog::new();
    let failing_loop = AgentLoop::new(
        Arc::new(|_: &LlmRequest| -> Result<LlmResponse, String> {
            Err("CLI 프로세스 연결 끊김".to_string())
        }),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        failing_events.clone(),
    );
    let failed = failing_loop.run("sess-llm-err", "sys", "실행", &not_cancelled());
    assert_eq!(failed.status, LoopStatus::Failed);
    assert!(failed.message.contains("CLI 프로세스 연결 끊김"));
    assert!(failing_events.count("TurnFailed") > 0);

    // 1-1) LlmClient 패닉도 같은 방식으로 FAILED
    let panicking_loop = AgentLoop::new(
        Arc::new(|_: &LlmRequest| -> Result<LlmResponse, String> { panic!("CLI 파서 버그") }),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let panicked = panicking_loop.run("sess-llm-panic", "sys", "실행", &not_cancelled());
    assert_eq!(panicked.status, LoopStatus::Failed);
    assert!(panicked.message.contains("CLI 파서 버그"));

    // 2) 리스너 패닉은 격리되어 루프가 정상 완료
    let bad_listener_loop = AgentLoop::new(
        ScriptedLlm::new(vec![LlmResponse::end_turn("정상 완료")]),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        Arc::new(|_: &AgentEvent| panic!("UI 렌더링 버그")),
    );
    let listener_result =
        bad_listener_loop.run("sess-listener-err", "sys", "안녕", &not_cancelled());
    assert_eq!(listener_result.status, LoopStatus::Completed);

    // 3) PreToolUse 훅이 판정 대신 오류를 돌려주면 fail-closed로 도구 실행을 막는다
    let tool_count = Arc::new(AtomicU32::new(0));
    let counter = tool_count.clone();
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("bash", &["command"], move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(ToolResult::ok("ran"))
        }))
        .unwrap();
    let broken_hook = hook("broken-hook", HookPoint::PreToolUse, |_| {
        Err("판정을 만들지 못했습니다".to_string())
    });
    let broken_hook_loop = AgentLoop::new(
        ScriptedLlm::new(vec![
            LlmResponse::tool_use(
                "실행",
                vec![ToolCall::new(
                    "c1",
                    "bash",
                    args(json!({ "command": "ls" })),
                )],
            ),
            LlmResponse::end_turn("차단 확인"),
        ]),
        registry,
        HookRunner::of(vec![broken_hook]),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let hook_result = broken_hook_loop.run("sess-null-hook", "sys", "실행", &not_cancelled());
    assert_eq!(hook_result.status, LoopStatus::Completed);
    assert_eq!(tool_count.load(Ordering::SeqCst), 0);
}

#[test]
fn 경계_stopReason_빈_TOOL_USE와_REFUSAL은_바로_FAILED_maxTurns_초과는_NEEDS_USER_INPUT을_돌려준다()
{
    // 빈 TOOL_USE → 바로 FAILED (공회전 방지)
    let empty_loop = AgentLoop::new(
        ScriptedLlm::new(vec![LlmResponse::tool_use("호출", vec![])]),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let empty = empty_loop.run("sess-empty-tool", "sys", "해 줘", &not_cancelled());
    assert_eq!(empty.status, LoopStatus::Failed);
    assert_eq!(empty.turns_used, 1);
    assert!(empty.message.contains("호출할 도구가 비어 있습니다"));

    // REFUSAL → 바로 FAILED
    let refusal_loop = AgentLoop::new(
        ScriptedLlm::new(vec![LlmResponse::refusal("정책 위반 요청")]),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let refusal = refusal_loop.run("sess-refusal", "sys", "위험한 일", &not_cancelled());
    assert_eq!(refusal.status, LoopStatus::Failed);
    assert!(refusal.message.contains("정책 위반 요청"));

    // maxTurns 초과 → NEEDS_USER_INPUT
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("ping", &[], |_| Ok(ToolResult::ok("pong"))))
        .unwrap();
    let max_turns_loop = AgentLoop::new(
        Arc::new(|_: &LlmRequest| -> Result<LlmResponse, String> {
            Ok(LlmResponse::tool_use(
                "반복",
                vec![ToolCall::new("c", "ping", args(json!({})))],
            ))
        }),
        registry,
        HookRunner::empty(),
        AgentLoopConfig::new(2, 3, 6, 4096, 8192, 1).unwrap(),
        noop_listener(),
    );
    let max_turns = max_turns_loop.run("sess-max-turns", "sys", "계속", &not_cancelled());
    assert_eq!(max_turns.status, LoopStatus::NeedsUserInput);
    assert_eq!(max_turns.turns_used, 2);
}

#[test]
fn 취소는_시작_전이든_LLM_응답_직후든_다중_도구_실행_도중이든_남은_작업을_멈춘다() {
    // (a) 시작 전 취소 → SessionStart 훅·LLM 모두 호출 안 됨
    let start_hook_calls = Arc::new(AtomicU32::new(0));
    let llm_calls = Arc::new(AtomicU32::new(0));
    let (hook_counter, llm_counter) = (start_hook_calls.clone(), llm_calls.clone());
    let pre_cancel_loop = AgentLoop::new(
        Arc::new(move |_: &LlmRequest| -> Result<LlmResponse, String> {
            llm_counter.fetch_add(1, Ordering::SeqCst);
            Ok(LlmResponse::end_turn("안 불려야 함"))
        }),
        ToolRegistry::new(),
        HookRunner::of(vec![hook("start", HookPoint::SessionStart, move |_| {
            hook_counter.fetch_add(1, Ordering::SeqCst);
            Ok(HookDecision::allow())
        })]),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let pre = pre_cancel_loop.run("sess-c1", "sys", "작업", &AtomicBool::new(true));
    assert_eq!(pre.status, LoopStatus::Cancelled);
    assert_eq!(start_hook_calls.load(Ordering::SeqCst), 0);
    assert_eq!(llm_calls.load(Ordering::SeqCst), 0);

    // (b) LLM 대기 중 취소 → 돌아온 tool_use를 실행하지 않음
    let mid_llm_cancel = Arc::new(AtomicBool::new(false));
    let tool_runs = Arc::new(AtomicU32::new(0));
    let (cancel_flag, tool_counter) = (mid_llm_cancel.clone(), tool_runs.clone());
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("bash", &[], move |_| {
            tool_counter.fetch_add(1, Ordering::SeqCst);
            Ok(ToolResult::ok("ran"))
        }))
        .unwrap();
    let mid_llm_loop = AgentLoop::new(
        Arc::new(move |_: &LlmRequest| -> Result<LlmResponse, String> {
            cancel_flag.store(true, Ordering::SeqCst);
            Ok(LlmResponse::tool_use(
                "실행",
                vec![ToolCall::new("t1", "bash", args(json!({})))],
            ))
        }),
        registry,
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let mid_llm = mid_llm_loop.run("sess-c2", "sys", "작업", &mid_llm_cancel);
    assert_eq!(mid_llm.status, LoopStatus::Cancelled);
    assert_eq!(tool_runs.load(Ordering::SeqCst), 0);

    // (c) 다중 도구 중 1번 도구에서 취소 → 2번 도구 미실행 + tool_result 2개 짝 유지
    let mid_tool_cancel = Arc::new(AtomicBool::new(false));
    let ran = Arc::new(Mutex::new(Vec::<String>::new()));
    let (cancel_flag, ran_tools) = (mid_tool_cancel.clone(), ran.clone());
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("step", &["n"], move |a| {
            let n = a["n"].as_str().unwrap().to_string();
            ran_tools.lock().unwrap().push(n.clone());
            cancel_flag.store(true, Ordering::SeqCst);
            Ok(ToolResult::ok(format!("done-{n}")))
        }))
        .unwrap();
    let mid_tool_loop = AgentLoop::new(
        ScriptedLlm::new(vec![LlmResponse::tool_use(
            "2단계",
            vec![
                ToolCall::new("s1", "step", args(json!({ "n": "1" }))),
                ToolCall::new("s2", "step", args(json!({ "n": "2" }))),
            ],
        )]),
        registry,
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let mid_tool = mid_tool_loop.run("sess-c3", "sys", "작업", &mid_tool_cancel);
    assert_eq!(mid_tool.status, LoopStatus::Cancelled);
    assert_eq!(*ran.lock().unwrap(), ["1"]);
    let result_ids: Vec<_> = mid_tool
        .transcript
        .iter()
        .filter(|m| m.role == MessageRole::ToolResult)
        .map(|m| m.tool_call_id.as_deref().unwrap())
        .collect();
    assert_eq!(result_ids, ["s1", "s2"]);
}

#[test]
fn LLM_호출_도중_취소되어_LlmClient가_오류를_돌려주면_FAILED가_아니라_CANCELLED로_끝낸다() {
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let events = EventLog::new();
    let agent_loop = AgentLoop::new(
        Arc::new(move |_: &LlmRequest| -> Result<LlmResponse, String> {
            flag.store(true, Ordering::SeqCst);
            Err("CLAUDE CLI 실행이 사용자 요청으로 취소되었습니다.".to_string())
        }),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        events.clone(),
    );

    let result = agent_loop.run("sess-cancel-err", "sys", "작업", &cancel);

    assert_eq!(result.status, LoopStatus::Cancelled);
    assert_eq!(events.count("TurnFailed"), 1);
}

#[test]
fn ToolCall_인자에_JSON_null_값이_들어와도_누락_파라미터_피드백을_모델에_돌려준다() {
    let llm = ScriptedLlm::new(vec![
        LlmResponse::tool_use(
            "읽기",
            vec![ToolCall::new(
                "c-null",
                "read_file",
                args(json!({ "path": null })),
            )],
        ),
        LlmResponse::end_turn("경로를 확인하겠습니다."),
    ]);
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("read_file", &["path"], |_| {
            Ok(ToolResult::ok("ok"))
        }))
        .unwrap();
    let agent_loop = AgentLoop::new(
        llm.clone(),
        registry,
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );

    let result = agent_loop.run("sess-null-arg", "sys", "파일 읽어 줘", &not_cancelled());

    assert_eq!(result.status, LoopStatus::Completed);
    let requests = llm.requests();
    let tool_result = requests[1]
        .messages
        .iter()
        .find(|m| m.role == MessageRole::ToolResult)
        .unwrap();
    assert!(tool_result.is_error);
    assert!(
        tool_result
            .content
            .contains("필수 파라미터가 누락되었습니다: path")
    );
}

/// Java 버전의 runAsync(Virtual Thread) 테스트 대체: 관제실은 세션마다 별도 스레드에서 루프를 돌린다.
#[test]
fn 루프는_별도_스레드로_옮겨_실행해도_제한_시간_안에_결과를_돌려준다() {
    let main_thread = thread::current().id();
    let llm_thread = Arc::new(Mutex::new(None));
    let observed = llm_thread.clone();
    let agent_loop = AgentLoop::new(
        Arc::new(move |_: &LlmRequest| -> Result<LlmResponse, String> {
            *observed.lock().unwrap() = Some(thread::current().id());
            Ok(LlmResponse::end_turn("비동기 완료"))
        }),
        ToolRegistry::new(),
        HookRunner::empty(),
        AgentLoopConfig::defaults(),
        noop_listener(),
    );
    let (sender, receiver) = mpsc::channel();

    thread::spawn(move || {
        let result = agent_loop.run("sess-async", "sys", "안녕", &AtomicBool::new(false));
        sender.send(result).unwrap();
    });
    let result = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("5초 안에 끝나야 한다");

    assert_eq!(result.status, LoopStatus::Completed);
    assert_eq!(result.message, "비동기 완료");
    assert_ne!(
        llm_thread.lock().unwrap().expect("LLM이 호출되어야 한다"),
        main_thread
    );
}
