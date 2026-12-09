//! 추가 API·CLI 호출 없이 FIT 하네스(루프 + 로컬 도구 + 보안 훅 + 완료 게이트)를 바로 체험하는 내장 어댑터.
//! - 프롬프트에 "막힘"·"승인"이 있거나 자율성이 MANUAL이면: 완료 게이트 3회 차단 → 확인 필요
//! - 프롬프트에 ".env"가 있으면: 보안 훅이 .env 읽기를 막는 시나리오
//! - 그 밖에는: 워크스페이스 파일 조회 후 정상 완료

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::{AdapterRun, AgentAdapter};
use crate::control::model::AutonomyLevel;
use crate::harness::agent_loop::{AgentLoop, AgentLoopConfig, AgentLoopResult};
use crate::harness::event::ToolArgs;
use crate::harness::hook::security::WorkspaceSecurityHook;
use crate::harness::hook::{Hook, HookContext, HookDecision, HookPoint, HookRunner};
use crate::harness::llm::{LlmRequest, LlmResponse, ToolCall};
use crate::harness::tool::ToolRegistry;
use crate::harness::tool::local::{ListFilesTool, ReadFileTool};
use crate::harness::tool::path_guard::WorkspacePathGuard;

pub struct DemoHarnessAdapter {
    workspace_root: PathBuf,
}

impl DemoHarnessAdapter {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            workspace_root: workspace_root.to_path_buf(),
        }
    }

    fn script(prompt: &str, needs_review: bool, env_block: bool) -> VecDeque<LlmResponse> {
        if needs_review {
            return VecDeque::from([
                LlmResponse::end_turn("초안 작업을 마쳤습니다."),
                LlmResponse::end_turn("테스트 재확인 후 다시 완료를 시도합니다."),
                LlmResponse::end_turn("환경 설정 확인이 필요합니다."),
            ]);
        }
        if env_block {
            return VecDeque::from([
                LlmResponse::tool_use(
                    "환경 설정 파일 확인을 시도합니다.",
                    vec![ToolCall::new(
                        "demo-env",
                        "read_file",
                        args(json!({ "path": ".env" })),
                    )],
                ),
                LlmResponse::end_turn(
                    "보안 훅에 의해 .env 접근이 차단되어 안전하게 작업을 종료했습니다.",
                ),
            ]);
        }
        VecDeque::from([
            LlmResponse::tool_use(
                "워크스페이스 구성을 먼저 확인합니다.",
                vec![ToolCall::new(
                    "demo-list",
                    "list_files",
                    args(json!({ "maxDepth": 2 })),
                )],
            ),
            LlmResponse::end_turn(&format!("요청하신 '{prompt}' 확인을 완료했습니다.")),
        ])
    }
}

impl AgentAdapter for DemoHarnessAdapter {
    fn id(&self) -> &str {
        "fit-demo"
    }

    fn display_name(&self) -> &str {
        "FIT 로컬 하네스 (체험)"
    }

    fn description(&self) -> &str {
        "FIT 코어 루프·보안 훅·완료 게이트 즉시 체험 (키워드: '승인'/'막힘' → 확인 필요, '.env' → 보안 차단)"
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        let guard = WorkspacePathGuard::new(&self.workspace_root);
        let tools = ToolRegistry::new()
            .register(ListFilesTool::new(guard.clone()))?
            .register(ReadFileTool::new(guard.clone()))?;
        let needs_review = run.autonomy_level == AutonomyLevel::Manual
            || run.prompt.contains("승인")
            || run.prompt.contains("막힘");
        let mut hooks: Vec<Arc<dyn Hook>> = vec![Arc::new(WorkspaceSecurityHook::new(guard))];
        if needs_review {
            hooks.push(Arc::new(FailingStopGate));
        }
        let script = Mutex::new(Self::script(
            &run.prompt,
            needs_review,
            run.prompt.contains(".env"),
        ));
        let cancel = run.cancel.clone();
        let scripted_llm = move |_: &LlmRequest| {
            if !cancel.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(150));
            }
            let next = script.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            Ok(next.unwrap_or_else(|| LlmResponse::end_turn("작업을 마쳤습니다.")))
        };
        let agent_loop = AgentLoop::new(
            Arc::new(scripted_llm),
            tools,
            HookRunner::of(hooks),
            AgentLoopConfig::defaults(),
            run.listener,
        );
        Ok(agent_loop.run(
            &run.session_id,
            "FIT Demo System Prompt",
            &run.prompt,
            &run.cancel,
        ))
    }
}

/// 항상 막는 완료 게이트: 확인 필요(에스컬레이션) 흐름 체험용.
struct FailingStopGate;

impl Hook for FailingStopGate {
    fn name(&self) -> &str {
        "demo-stop-gate"
    }

    fn point(&self) -> HookPoint {
        HookPoint::Stop
    }

    fn evaluate(&self, _: &HookContext) -> Result<HookDecision, String> {
        Ok(HookDecision::block(
            "사람 승인(Gate) 또는 환경 확인이 필요합니다.",
        ))
    }
}

fn args(value: serde_json::Value) -> ToolArgs {
    match value {
        serde_json::Value::Object(map) => map,
        _ => ToolArgs::new(),
    }
}
