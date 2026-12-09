//! 모델이 호출하는 공통 도구 계약과, 도구를 안전하게 실행하는 등록소(ToolRegistry).

pub mod local;
pub mod path_guard;

use std::sync::Arc;

use serde_json::Value;

use super::event::ToolArgs;
use crate::util::catch_panic;

/// 모델에게 전달하는 도구 메타데이터.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub required_parameters: Vec<String>,
}

impl ToolDefinition {
    pub fn new(name: &str, description: &str, required_parameters: &[&str]) -> Self {
        Self {
            name: name.to_string(),
            description: description.to_string(),
            required_parameters: required_parameters.iter().map(|p| p.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub output: String,
    pub is_error: bool,
}

impl ToolResult {
    pub fn ok(output: impl Into<String>) -> Self {
        Self {
            output: output.into(),
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        let output = if message.trim().is_empty() {
            "Unknown tool error".to_string()
        } else {
            message
        };
        Self {
            output,
            is_error: true,
        }
    }
}

/// 도구 계약. 처리할 수 없는 상황(경로 탈출 등)은 `Err(사유)`로 돌려주면 등록소가 오류 결과로 바꾼다.
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String>;
}

/// 도구 등록소 겸 실행 파이프라인: 존재 확인 → 필수 파라미터 검증 → 실행(오류·패닉 포착).
#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: Vec<Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 같은 이름을 다시 등록하면 조용히 덮어쓰지 않고 거절한다.
    pub fn register(mut self, tool: impl Tool + 'static) -> Result<Self, String> {
        let name = tool.definition().name;
        if name.trim().is_empty() {
            return Err("도구 이름은 비어 있을 수 없습니다.".to_string());
        }
        if self.find(&name).is_some() {
            return Err(format!("이미 등록된 도구 이름입니다: {name}"));
        }
        self.tools.push(Arc::new(tool));
        Ok(self)
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(|t| t.definition()).collect()
    }

    pub fn execute(&self, tool_name: &str, arguments: &ToolArgs) -> ToolResult {
        let Some(tool) = self.find(tool_name) else {
            let available: Vec<String> = self.tools.iter().map(|t| t.definition().name).collect();
            return ToolResult::error(format!(
                "등록되지 않은 도구입니다: '{tool_name}'. 사용 가능한 도구: {}",
                available.join(", ")
            ));
        };
        let missing = missing_parameters(&tool.definition(), arguments);
        if !missing.is_empty() {
            return ToolResult::error(format!(
                "도구 '{tool_name}'의 필수 파라미터가 누락되었습니다: {}. 필수 파라미터를 채워 다시 호출하세요.",
                missing.join(", ")
            ));
        }
        match catch_panic(|| tool.execute(arguments)) {
            Ok(Ok(result)) => result,
            Ok(Err(detail)) | Err(detail) => ToolResult::error(format!(
                "도구 '{tool_name}' 실행 중 오류가 발생했습니다: {detail}"
            )),
        }
    }

    fn find(&self, name: &str) -> Option<&Arc<dyn Tool>> {
        self.tools.iter().find(|t| t.definition().name == name)
    }
}

/// null이거나 공백 문자열인 필수 파라미터를 찾는다.
fn missing_parameters(definition: &ToolDefinition, arguments: &ToolArgs) -> Vec<String> {
    definition
        .required_parameters
        .iter()
        .filter(|name| match arguments.get(name.as_str()) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(_) => false,
        })
        .cloned()
        .collect()
}

/// 인자를 문자열로 꺼낸다 (숫자 등은 문자열로 바꾸고, 없거나 null이면 None).
pub fn arg_text(arguments: &ToolArgs, key: &str) -> Option<String> {
    match arguments.get(key) {
        None | Some(Value::Null) => None,
        Some(value) => Some(super::event::value_text(value)),
    }
}

/// 양의 정수 인자를 읽고, 없거나 잘못된 값이면 기본값을 쓴다.
pub fn arg_positive_int(arguments: &ToolArgs, key: &str, default: u64) -> u64 {
    arg_text(arguments, key)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}
