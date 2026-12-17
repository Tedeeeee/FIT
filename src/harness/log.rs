//! 모든 AgentEvent를 세션별 JSONL 파일(한 줄에 JSON 하나)로 빠짐없이 남기는 구독자.
//! 보안 감사, 실패 원인 분석, 나중의 모니터링·평가 재료로 쓴다.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::SecondsFormat;
use serde_json::{Map, Value, json};

use super::event::{AgentEvent, AgentEventListener};

pub struct JsonlEventLogger {
    log_dir: PathBuf,
    write_lock: Mutex<()>,
}

impl JsonlEventLogger {
    pub fn new(log_dir: &Path) -> Self {
        Self {
            log_dir: log_dir.to_path_buf(),
            write_lock: Mutex::new(()),
        }
    }

    /// 세션 ID에서 파일 이름에 못 쓰는 문자를 `_`로 바꾼 로그 파일 경로.
    pub fn log_file_for(&self, session_id: &str) -> PathBuf {
        let base = if session_id.trim().is_empty() {
            "unknown"
        } else {
            session_id
        };
        let safe: String = base
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.log_dir.join(format!("{safe}.jsonl"))
    }

    pub fn record(&self, event: &AgentEvent) -> std::io::Result<()> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(&self.log_dir)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_file_for(event.session_id()))?;
        writeln!(file, "{}", to_json(event))
    }
}

impl AgentEventListener for JsonlEventLogger {
    fn on_event(&self, event: &AgentEvent) {
        // 대화 기록을 읽은 소식(토큰·활동)은 1초마다 올 수 있어 남기지 않는다. 값은 세션 스냅샷에 남는다.
        if matches!(event, AgentEvent::TranscriptRead { .. }) {
            return;
        }
        if let Err(e) = self.record(event) {
            tracing::warn!(
                session_id = event.session_id(),
                "JSONL 이벤트 기록 실패: {e}"
            );
        }
    }
}

fn to_json(event: &AgentEvent) -> Value {
    let mut payload = Map::new();
    payload.insert("eventType".into(), json!(event.type_name()));
    payload.insert("sessionId".into(), json!(event.session_id()));
    payload.insert(
        "timestamp".into(),
        json!(
            event
                .timestamp()
                .to_rfc3339_opts(SecondsFormat::AutoSi, true)
        ),
    );
    let details = match event {
        AgentEvent::TurnStarted { turn_index, .. } => json!({ "turnIndex": turn_index }),
        AgentEvent::TurnRetried {
            turn_index,
            next_max_tokens,
            reason,
            ..
        } => {
            json!({ "turnIndex": turn_index, "nextMaxTokens": next_max_tokens, "reason": reason })
        }
        AgentEvent::ToolRequested {
            tool_call_id,
            tool_name,
            arguments,
            ..
        } => {
            json!({ "toolCallId": tool_call_id, "toolName": tool_name, "arguments": arguments })
        }
        AgentEvent::ToolBlocked {
            tool_call_id,
            tool_name,
            reason,
            ..
        } => {
            json!({ "toolCallId": tool_call_id, "toolName": tool_name, "reason": reason })
        }
        AgentEvent::ToolExecuted {
            tool_call_id,
            tool_name,
            is_error,
            duration_ms,
            output,
            ..
        } => json!({
            "toolCallId": tool_call_id, "toolName": tool_name, "isError": is_error,
            "durationMs": duration_ms, "output": output
        }),
        AgentEvent::ToolDeferred {
            tool_name,
            detail,
            reason,
            ..
        } => json!({ "toolName": tool_name, "detail": detail, "reason": reason }),
        AgentEvent::NeedsUserInput {
            reason,
            attempt_count,
            ..
        } => {
            json!({ "reason": reason, "attemptCount": attempt_count })
        }
        AgentEvent::TurnCompleted {
            turn_count,
            final_message,
            ..
        } => {
            json!({ "turnCount": turn_count, "finalMessage": final_message })
        }
        AgentEvent::TurnFailed { reason, .. } => json!({ "reason": reason }),
        AgentEvent::TranscriptRead {
            transcript,
            usage,
            grew,
            ..
        } => json!({ "transcript": transcript, "usage": usage, "grew": grew }),
    };
    if let Value::Object(fields) = details {
        payload.extend(fields);
    }
    Value::Object(payload)
}
