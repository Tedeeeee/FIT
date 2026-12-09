//! 하네스 테스트들이 함께 쓰는 가짜 LLM · 도구 · 훅 · 이벤트 수집기.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use fit::harness::event::{AgentEvent, AgentEventListener, ToolArgs};
use fit::harness::hook::{Hook, HookContext, HookDecision, HookPoint};
use fit::harness::llm::{LlmClient, LlmRequest, LlmResponse};
use fit::harness::tool::{Tool, ToolDefinition, ToolResult};
use serde_json::Value;

/// `json!({...})` 객체를 도구 인자로 바꾼다.
pub fn args(value: Value) -> ToolArgs {
    value
        .as_object()
        .cloned()
        .expect("도구 인자는 JSON 객체여야 한다")
}

/// 준비된 응답을 차례대로 돌려주고, 받은 요청을 모두 기록하는 가짜 LLM.
pub struct ScriptedLlm {
    requests: Mutex<Vec<LlmRequest>>,
    responses: Mutex<VecDeque<LlmResponse>>,
}

impl ScriptedLlm {
    pub fn new(responses: Vec<LlmResponse>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(responses.into()),
        })
    }

    pub fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmClient for ScriptedLlm {
    fn complete(&self, request: &LlmRequest) -> Result<LlmResponse, String> {
        self.requests.lock().unwrap().push(request.clone());
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "MockLlmClient에 준비된 응답이 모두 소진되었습니다.".to_string())
    }
}

type ToolHandler = Box<dyn Fn(&ToolArgs) -> Result<ToolResult, String> + Send + Sync>;

/// 이름·필수 파라미터·처리 함수만으로 만드는 테스트 도구.
pub struct SimpleTool {
    definition: ToolDefinition,
    handler: ToolHandler,
}

impl SimpleTool {
    pub fn new(
        name: &str,
        required: &[&str],
        handler: impl Fn(&ToolArgs) -> Result<ToolResult, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            definition: ToolDefinition::new(name, "테스트 도구", required),
            handler: Box::new(handler),
        }
    }
}

impl Tool for SimpleTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String> {
        (self.handler)(arguments)
    }
}

type HookHandler = Box<dyn Fn(&HookContext) -> Result<HookDecision, String> + Send + Sync>;

/// 이름·시점·판정 함수만으로 만드는 테스트 훅.
pub struct SimpleHook {
    name: String,
    point: HookPoint,
    handler: HookHandler,
}

pub fn hook(
    name: &str,
    point: HookPoint,
    handler: impl Fn(&HookContext) -> Result<HookDecision, String> + Send + Sync + 'static,
) -> Arc<dyn Hook> {
    Arc::new(SimpleHook {
        name: name.to_string(),
        point,
        handler: Box::new(handler),
    })
}

impl Hook for SimpleHook {
    fn name(&self) -> &str {
        &self.name
    }

    fn point(&self) -> HookPoint {
        self.point
    }

    fn evaluate(&self, context: &HookContext) -> Result<HookDecision, String> {
        (self.handler)(context)
    }
}

/// 루프가 내보낸 이벤트를 순서대로 모으는 구독자.
#[derive(Default)]
pub struct EventLog {
    events: Mutex<Vec<AgentEvent>>,
}

impl EventLog {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn events(&self) -> Vec<AgentEvent> {
        self.events.lock().unwrap().clone()
    }

    pub fn type_names(&self) -> Vec<&'static str> {
        self.events().iter().map(|e| e.type_name()).collect()
    }

    pub fn count(&self, type_name: &str) -> usize {
        self.type_names()
            .iter()
            .filter(|n| **n == type_name)
            .count()
    }
}

impl AgentEventListener for EventLog {
    fn on_event(&self, event: &AgentEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}
