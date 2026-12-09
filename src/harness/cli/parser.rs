//! Claude Code·Antigravity(agy)의 `--output-format stream-json`, Codex의 `exec --json`(JSONL) 출력을 해석한다.
//! 내장 도구가 실제로 실행된 흔적이 보이면 응답이 성공이어도 실패로 바꾼다 (FIT 보안 훅 우회 방지 2차 방어).

use serde_json::Value;

use super::{CliExecutionResult, CliVendor};
use crate::harness::llm::StopReason;

pub fn parse(vendor: CliVendor, lines: &[impl AsRef<str>], exit_code: i32) -> CliExecutionResult {
    let nodes: Vec<Value> = lines
        .iter()
        .filter_map(|line| parse_json(line.as_ref()))
        .collect();
    match vendor {
        CliVendor::Claude => parse_claude(&nodes, exit_code),
        CliVendor::Agy => parse_agy(&nodes, exit_code),
        CliVendor::Codex => parse_codex(&nodes, exit_code),
    }
}

fn parse_claude(nodes: &[Value], exit_code: i32) -> CliExecutionResult {
    let session_id = nodes
        .iter()
        .find(|n| str_of(n, "type") == "system")
        .and_then(|n| text(n, "session_id"));
    let Some(result) = nodes.iter().rev().find(|n| str_of(n, "type") == "result") else {
        return missing_result(CliVendor::Claude, session_id, String::new(), exit_code);
    };
    let result_text = str_of(result, "result").to_string();
    let is_error = result
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || exit_code != 0;
    let usage = result.get("usage").cloned().unwrap_or(Value::Null);
    let error_message = is_error.then(|| {
        if result_text.trim().is_empty() {
            format!("Claude CLI 실행 오류 (exitCode={exit_code})")
        } else {
            result_text.clone()
        }
    });
    CliExecutionResult {
        vendor: CliVendor::Claude,
        remote_session_id: first_non_blank(text(result, "session_id"), session_id),
        success: !is_error,
        stop_reason: map_stop_reason(
            result
                .get("stop_reason")
                .and_then(Value::as_str)
                .unwrap_or("end_turn"),
        ),
        input_tokens: u64_of(&usage, "input_tokens")
            + u64_of(&usage, "cache_read_input_tokens")
            + u64_of(&usage, "cache_creation_input_tokens"),
        output_tokens: u64_of(&usage, "output_tokens"),
        cost_usd: result
            .get("total_cost_usd")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        response_text: result_text,
        exit_code,
        error_message,
    }
}

fn parse_agy(nodes: &[Value], exit_code: i32) -> CliExecutionResult {
    let mut conversation_id = None;
    let mut delta_fallback = String::new();
    let mut executed_tools = Vec::new();
    let mut result = None;
    for node in nodes {
        match str_of(node, "event") {
            "init" => {
                conversation_id = first_non_blank(text(node, "conversation_id"), conversation_id)
            }
            "step_update" => collect_agy_step(
                &node["step_update"],
                &mut delta_fallback,
                &mut executed_tools,
            ),
            "result" => result = Some(&node["result"]),
            _ => {}
        }
    }
    let Some(result) = result else {
        return missing_result(CliVendor::Agy, conversation_id, delta_fallback, exit_code);
    };
    let status = str_of(result, "status");
    let success = status.eq_ignore_ascii_case("SUCCESS") && exit_code == 0;
    let response = str_of(result, "response");
    let usage = &result["usage"];
    let parsed = CliExecutionResult {
        vendor: CliVendor::Agy,
        remote_session_id: first_non_blank(text(result, "conversation_id"), conversation_id),
        success,
        response_text: if response.is_empty() {
            delta_fallback
        } else {
            response.to_string()
        },
        stop_reason: StopReason::EndTurn,
        input_tokens: u64_of(usage, "input_tokens"),
        output_tokens: u64_of(usage, "output_tokens"),
        cost_usd: 0.0,
        exit_code,
        error_message: (!success).then(|| {
            first_non_blank(text(result, "error"), None).unwrap_or_else(|| {
                format!("Agy CLI 실행 실패 (status={status}, exitCode={exit_code})")
            })
        }),
    };
    reject_native_tool_use(parsed, &executed_tools)
}

/// agy 단계 이벤트: 응답 조각은 모으고, 실제로 끝난(DONE) 도구 실행만 기록한다 (거부된 ERROR는 문제 삼지 않음).
fn collect_agy_step(step: &Value, delta_fallback: &mut String, executed_tools: &mut Vec<String>) {
    match str_of(step, "step_type") {
        "agent_response" => delta_fallback.push_str(str_of(step, "text_delta")),
        "tool" if str_of(step, "state") == "DONE" => {
            let name = step
                .get("tool_name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            push_unique(executed_tools, name);
        }
        _ => {}
    }
}

/// codex exec --json 이벤트를 모은 상태.
/// - 응답은 마지막 agent_message만 쓴다 (앞선 메시지는 "확인하겠습니다" 같은 진행 안내).
/// - item 타입 error는 경고라 실패로 보지 않고 turn.failed만 실패로 본다.
#[derive(Default)]
struct CodexState {
    thread_id: Option<String>,
    last_agent_message: String,
    error_message: Option<String>,
    turn_completed: bool,
    turn_failed: bool,
    input_tokens: u64,
    output_tokens: u64,
    executed_tools: Vec<String>,
}

const CODEX_TOOL_ITEM_TYPES: [&str; 4] = [
    "command_execution",
    "file_change",
    "mcp_tool_call",
    "web_search",
];

impl CodexState {
    fn accept(&mut self, node: &Value) {
        match str_of(node, "type") {
            "thread.started" => self.thread_id = text(node, "thread_id"),
            "item.completed" => self.accept_item(&node["item"]),
            "turn.completed" => {
                self.turn_completed = true;
                self.input_tokens = u64_of(&node["usage"], "input_tokens");
                self.output_tokens = u64_of(&node["usage"], "output_tokens");
            }
            "turn.failed" => {
                self.turn_failed = true;
                self.error_message =
                    first_non_blank(text(&node["error"], "message"), self.error_message.take());
            }
            "error" => {
                self.error_message =
                    first_non_blank(text(node, "message"), self.error_message.take())
            }
            _ => {}
        }
    }

    fn accept_item(&mut self, item: &Value) {
        let item_type = str_of(item, "type");
        if item_type == "agent_message" {
            self.last_agent_message = str_of(item, "text").to_string();
        } else if CODEX_TOOL_ITEM_TYPES.contains(&item_type) {
            push_unique(&mut self.executed_tools, item_type);
        }
    }
}

fn parse_codex(nodes: &[Value], exit_code: i32) -> CliExecutionResult {
    let mut state = CodexState::default();
    nodes.iter().for_each(|node| state.accept(node));
    if !state.turn_completed && !state.turn_failed {
        return missing_result(
            CliVendor::Codex,
            state.thread_id,
            state.last_agent_message,
            exit_code,
        );
    }
    let success = state.turn_completed && !state.turn_failed && exit_code == 0;
    let parsed = CliExecutionResult {
        vendor: CliVendor::Codex,
        remote_session_id: state.thread_id,
        success,
        response_text: state.last_agent_message,
        stop_reason: StopReason::EndTurn,
        input_tokens: state.input_tokens,
        output_tokens: state.output_tokens,
        cost_usd: 0.0,
        exit_code,
        error_message: (!success).then(|| {
            state
                .error_message
                .unwrap_or_else(|| format!("Codex CLI 실행 실패 (exitCode={exit_code})"))
        }),
    };
    reject_native_tool_use(parsed, &state.executed_tools)
}

/// 잠금이 우회되거나 CLI 업데이트로 무시돼 내장 도구가 실제로 실행됐다면, 응답을 믿지 않고 실패로 바꾼다 (fail-closed).
fn reject_native_tool_use(
    result: CliExecutionResult,
    executed_tools: &[String],
) -> CliExecutionResult {
    if executed_tools.is_empty() {
        return result;
    }
    let message = format!(
        "{} 내장 도구가 FIT 보안 훅을 거치지 않고 실행되었습니다: {}",
        result.vendor,
        executed_tools.join(", ")
    );
    CliExecutionResult {
        success: false,
        error_message: Some(message),
        ..result
    }
}

fn missing_result(
    vendor: CliVendor,
    id: Option<String>,
    fallback_text: String,
    exit_code: i32,
) -> CliExecutionResult {
    CliExecutionResult {
        vendor,
        remote_session_id: id,
        success: false,
        response_text: fallback_text,
        stop_reason: StopReason::EndTurn,
        input_tokens: 0,
        output_tokens: 0,
        cost_usd: 0.0,
        exit_code,
        error_message: Some(format!(
            "{vendor} stream-json에서 result 이벤트를 찾지 못했습니다 (exitCode={exit_code})"
        )),
    }
}

fn parse_json(line: &str) -> Option<Value> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

fn map_stop_reason(raw: &str) -> StopReason {
    match raw.to_lowercase().as_str() {
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::Refusal,
        _ => StopReason::EndTurn,
    }
}

/// 문자열 필드 (없거나 문자열이 아니면 빈 문자열).
fn str_of<'a>(node: &'a Value, key: &str) -> &'a str {
    node.get(key).and_then(Value::as_str).unwrap_or("")
}

/// 값이 있으면 문자열로 (null·없음은 None).
fn text(node: &Value, key: &str) -> Option<String> {
    match node.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn u64_of(node: &Value, key: &str) -> u64 {
    node.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn first_non_blank(primary: Option<String>, fallback: Option<String>) -> Option<String> {
    primary.filter(|p| !p.trim().is_empty()).or(fallback)
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v == value) {
        list.push(value.to_string());
    }
}
