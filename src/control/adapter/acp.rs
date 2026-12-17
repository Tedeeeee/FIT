//! ACP(Agent Client Protocol) 어댑터: 터미널 화면 없이 JSON-RPC 메시지로 CLI와 주고받는다 (Antigravity `agy acp`).
//! - 세션마다 Git Worktree를 만들고 그 폴더에서 `agy acp`를 띄운다. 모델은 사용자가 고른 것으로 설정한다
//!   (`gemini-4-hydrogen-low` → 모델 `gemini-4-hydrogen` + 생각 수준 `low`).
//! - 상태: 메시지를 보내면 일하는 중, 답이 끝나면(`end_turn`) 안 읽음. 도구 사용은 세션 기록에 쌓인다.
//! - 턴이 끝나도 프로세스는 살아 있어, 흐름이나 사람이 [`AgentAdapter::send_message`]로 이어서 시킬 수 있다.
//! - 안전장치
//!   1. CLI가 허락을 구하면([`session/request_permission`]) FIT가 답한다: 명령은 [`guard::classify_command`]로
//!      자동 허락·막음·사람 확인을 나누고, 파일은 작업 폴더 밖이거나 비밀 파일이면 막는다.
//!      사람 확인이면 "확인 필요"로 멈추고 [`AgentAdapter::answer_permission`]을 기다린다.
//!   2. CLI가 묻지 않고 쓴 파일(CLI 설정의 신뢰 폴더 안이면 묻지 않는다)이 작업 폴더 밖이거나 비밀 파일이면,
//!      그 자리에서 턴을 멈추고 "확인 필요"로 알린다. 이 경우 그 한 번의 쓰기는 이미 일어난 뒤다.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Map, Value, json};

use super::{AdapterRun, AgentAdapter};
use crate::control::config;
use crate::control::guard::{self, CommandVerdict};
use crate::control::projects::{self, ProjectRegistry};
use crate::control::worktree::WorktreeManager;
use crate::harness::agent_loop::{AgentLoopResult, LoopStatus};
use crate::harness::event::AgentEvent;

/// 띄운 ACP 프로세스와 주고받을 통로. 테스트는 가짜 에이전트를 같은 모양으로 만든다.
pub struct AcpProcess {
    /// 에이전트의 표준 입력 (FIT → 에이전트)
    pub input: Box<dyn Write + Send>,
    /// 에이전트의 표준 출력 (에이전트 → FIT, 한 줄에 JSON 하나)
    pub output: Box<dyn Read + Send>,
    /// 프로세스를 끝낸다.
    pub kill: Box<dyn FnMut() + Send>,
}

/// 작업 폴더에서 ACP 에이전트를 띄운다.
pub type AcpLauncher = dyn Fn(&Path) -> Result<AcpProcess, String> + Send + Sync;

const INIT_TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(100);
const THOUGHT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh"];

pub struct AcpAgentAdapter {
    id: String,
    display_name: String,
    description: String,
    models: Vec<String>,
    default_model: Option<String>,
    worktrees: Arc<WorktreeManager>,
    projects: Option<Arc<ProjectRegistry>>,
    launcher: Box<AcpLauncher>,
    live: Mutex<HashMap<String, Arc<Live>>>,
}

/// 실행 중인 세션: 메시지·허락 답을 실행 스레드로 넘기는 통로와 지금 상태.
struct Live {
    tx: Sender<Input>,
    state: Mutex<LiveState>,
}

#[derive(Default)]
struct LiveState {
    /// 턴이 도는 중 (새 메시지를 받지 않는다)
    busy: bool,
    /// 사람의 허락을 기다리는 일 (설명)
    pending: Option<String>,
}

enum Input {
    Agent(Value),
    Closed,
    Prompt(String),
    Permission(bool),
}

impl AcpAgentAdapter {
    pub fn new(
        id: &str,
        display_name: &str,
        description: &str,
        models: Vec<String>,
        default_model: Option<String>,
        worktrees: Arc<WorktreeManager>,
        launcher: Box<AcpLauncher>,
    ) -> Self {
        Self {
            id: id.to_string(),
            display_name: display_name.to_string(),
            description: description.to_string(),
            models,
            default_model,
            worktrees,
            projects: None,
            launcher,
            live: Mutex::new(HashMap::new()),
        }
    }

    /// Antigravity: `<executable> acp`.
    pub fn antigravity(
        executable: &str,
        models: Vec<String>,
        default_model: Option<String>,
        worktrees: Arc<WorktreeManager>,
    ) -> Self {
        let executable = executable.to_string();
        Self::new(
            "agy-acp",
            "Antigravity",
            "Antigravity(agy)를 ACP 메시지로 실행 — 세션마다 별도 워크트리, 허락 요청은 FIT 안전장치가 답함",
            models,
            default_model,
            worktrees,
            Box::new(move |dir| spawn_process(&executable, &["acp"], dir)),
        )
    }

    pub fn with_projects(mut self, projects: Arc<ProjectRegistry>) -> Self {
        self.projects = Some(projects);
        self
    }

    fn worktree_manager(&self, project_id: Option<&str>) -> Result<Arc<WorktreeManager>, String> {
        match &self.projects {
            Some(projects) => Ok(projects
                .get(project_id)
                .map_err(|e| e.message().to_string())?
                .1),
            None => Ok(self.worktrees.clone()),
        }
    }

    fn live(&self) -> MutexGuard<'_, HashMap<String, Arc<Live>>> {
        self.live.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn find_live(&self, session_id: &str) -> Result<Arc<Live>, String> {
        self.live().get(session_id).cloned().ok_or_else(|| {
            format!(
                "실행 중인 {} 세션이 아닙니다: {session_id}",
                self.display_name
            )
        })
    }
}

impl AgentAdapter for AcpAgentAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn models(&self) -> &[String] {
        &self.models
    }

    fn default_model(&self) -> Option<&str> {
        self.default_model.as_deref()
    }

    fn accepts_messages(&self) -> bool {
        true
    }

    fn send_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("보낼 내용이 비어 있습니다.".to_string());
        }
        let live = self.find_live(session_id)?;
        let mut state = lock(&live.state);
        if state.pending.is_some() {
            return Err("허락을 기다리는 중입니다. 먼저 허락하거나 거절해 주세요.".to_string());
        }
        if state.busy {
            return Err("아직 일하는 중입니다. 답이 끝난 뒤에 보내 주세요.".to_string());
        }
        state.busy = true;
        live.tx
            .send(Input::Prompt(text.to_string()))
            .map_err(|_| "세션이 이미 끝났습니다.".to_string())
    }

    fn answer_permission(&self, session_id: &str, allow: bool) -> Result<(), String> {
        let live = self.find_live(session_id)?;
        let mut state = lock(&live.state);
        if state.pending.take().is_none() {
            return Err("허락을 기다리는 일이 없습니다.".to_string());
        }
        live.tx
            .send(Input::Permission(allow))
            .map_err(|_| "세션이 이미 끝났습니다.".to_string())
    }

    fn execute(&self, run: AdapterRun) -> Result<AgentLoopResult, String> {
        if run.resume {
            return Err(format!(
                "{}는 세션 이어 가기를 지원하지 않습니다.",
                self.display_name
            ));
        }
        let manager = self.worktree_manager(run.project_id.as_deref())?;
        let worktree = manager.create_from(&run.session_id, run.base_ref.as_deref())?;
        let mut process = (self.launcher)(&worktree.path)?;
        let (tx, rx) = mpsc::channel();
        spawn_reader(process.output, tx.clone());
        let live = Arc::new(Live {
            tx,
            state: Mutex::new(LiveState {
                busy: true,
                pending: None,
            }),
        });
        self.live().insert(run.session_id.clone(), live.clone());

        let mut conn = Conn {
            out: process.input,
            inbox: rx,
            next_id: 0,
            agent_session: String::new(),
            run: &run,
            worktree: worktree.path.clone(),
            live,
            turns: 0,
            final_message: String::new(),
        };
        let outcome = conn.drive(run.prompt.clone(), run.model.as_deref());
        self.live().remove(&run.session_id);
        drop(conn);
        (process.kill)();

        let location = format!(
            "워크트리: {} (브랜치 {})",
            worktree.path.display(),
            worktree.branch
        );
        Ok(match outcome {
            Ok(End::Cancelled) => result(
                LoopStatus::Cancelled,
                format!("사용자가 세션을 취소했습니다. {location}"),
            ),
            Ok(End::Closed { final_message }) => result(
                LoopStatus::Completed,
                if final_message.is_empty() {
                    format!("{}가 종료되었습니다. {location}", self.display_name)
                } else {
                    final_message
                },
            ),
            Err(reason) => result(LoopStatus::Failed, format!("{reason} {location}")),
        })
    }
}

enum End {
    Cancelled,
    /// 턴 사이에 에이전트가 끝났다.
    Closed {
        final_message: String,
    },
}

enum TurnEnd {
    Done,
    Cancelled,
}

struct Conn<'a> {
    out: Box<dyn Write + Send>,
    inbox: Receiver<Input>,
    next_id: u64,
    agent_session: String,
    run: &'a AdapterRun,
    worktree: PathBuf,
    live: Arc<Live>,
    turns: u32,
    final_message: String,
}

impl Conn<'_> {
    fn drive(&mut self, prompt: String, model: Option<&str>) -> Result<End, String> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": { "readTextFile": false, "writeTextFile": false },
                    "terminal": false
                }
            }),
        )?;
        let session = self.request(
            "session/new",
            json!({ "cwd": self.worktree.to_string_lossy(), "mcpServers": [] }),
        )?;
        self.agent_session = session["sessionId"]
            .as_str()
            .ok_or("에이전트가 세션 ID를 주지 않았습니다.")?
            .to_string();
        if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
            let (base, level) = split_model(model);
            self.set_option("model", &base)?;
            if let Some(level) = level {
                self.set_option("thought_level", &level)?;
            }
        }

        let mut next = Some(prompt);
        loop {
            if let Some(prompt) = next.take() {
                match self.turn(&prompt)? {
                    TurnEnd::Done => lock(&self.live.state).busy = false,
                    TurnEnd::Cancelled => return Ok(End::Cancelled),
                }
            }
            if self.cancelled() {
                return Ok(End::Cancelled);
            }
            match self.inbox.recv_timeout(POLL) {
                Ok(Input::Prompt(text)) => next = Some(text),
                Ok(Input::Agent(message)) => self.reject_request(&message)?,
                Ok(Input::Permission(_)) | Err(RecvTimeoutError::Timeout) => {}
                Ok(Input::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return Ok(End::Closed {
                        final_message: std::mem::take(&mut self.final_message),
                    });
                }
            }
        }
    }

    fn set_option(&mut self, config: &str, value: &str) -> Result<(), String> {
        self.request(
            "session/set_config_option",
            json!({ "sessionId": self.agent_session, "configId": config, "value": value }),
        )
        .map(|_| ())
        .map_err(|e| format!("{config}을(를) {value}(으)로 설정하지 못했습니다: {e}"))
    }

    /// 프롬프트 하나를 보내고 그 턴이 끝날 때까지 메시지를 처리한다.
    fn turn(&mut self, prompt: &str) -> Result<TurnEnd, String> {
        self.turns += 1;
        self.emit(AgentEvent::TurnStarted {
            session_id: self.session_id(),
            turn_index: self.turns,
            timestamp: Utc::now(),
        });
        let id = self.send_request(
            "session/prompt",
            json!({
                "sessionId": self.agent_session,
                "prompt": [{ "type": "text", "text": prompt }]
            }),
        )?;
        let mut turn = Turn::default();
        loop {
            if self.cancelled() {
                self.notify_cancel();
                return Ok(TurnEnd::Cancelled);
            }
            let message = match self.inbox.recv_timeout(POLL) {
                Err(RecvTimeoutError::Timeout) => continue,
                Ok(Input::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "에이전트가 일하는 도중 종료되었습니다 ({}번째 턴).",
                        self.turns
                    ));
                }
                Ok(Input::Prompt(_)) => continue,
                Ok(Input::Permission(allow)) => {
                    self.answer_pending(&mut turn, allow)?;
                    continue;
                }
                Ok(Input::Agent(message)) => message,
            };
            if message.get("method").is_none() && message["id"] == json!(id) {
                lock(&self.live.state).pending = None;
                self.finish_turn(&turn, &message);
                return Ok(TurnEnd::Done);
            }
            match message["method"].as_str() {
                Some("session/update") => self.on_update(&mut turn, &message["params"]["update"]),
                Some("session/request_permission") => self.on_permission(&mut turn, &message)?,
                _ => self.reject_request(&message)?,
            }
        }
    }

    fn finish_turn(&mut self, turn: &Turn, response: &Value) {
        if turn.stopped {
            // 안전장치가 멈췄다: "확인 필요" 상태를 그대로 둔다.
            return;
        }
        let session_id = self.session_id();
        let event = if let Some(error) = response.get("error") {
            AgentEvent::TurnFailed {
                session_id,
                reason: format!(
                    "에이전트 오류: {}",
                    error["message"].as_str().unwrap_or("알 수 없음")
                ),
                timestamp: Utc::now(),
            }
        } else {
            match response["result"]["stopReason"].as_str() {
                Some("end_turn") => {
                    let text = turn.text.trim();
                    self.final_message = if text.is_empty() {
                        "(답이 없습니다)".to_string()
                    } else {
                        text.to_string()
                    };
                    AgentEvent::TurnCompleted {
                        session_id,
                        final_message: self.final_message.clone(),
                        turn_count: self.turns,
                        timestamp: Utc::now(),
                    }
                }
                other => AgentEvent::TurnFailed {
                    session_id,
                    reason: format!(
                        "에이전트가 답을 끝내지 못했습니다 ({})",
                        other.unwrap_or("이유 없음")
                    ),
                    timestamp: Utc::now(),
                },
            }
        };
        self.emit(event);
    }

    fn on_update(&mut self, turn: &mut Turn, update: &Value) {
        match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => {
                if let Some(text) = update["content"]["text"].as_str() {
                    turn.text.push_str(text);
                }
            }
            Some("tool_call" | "tool_call_update") => {
                let id = update["toolCallId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if let Some(title) = update["title"].as_str().or(update["name"].as_str()) {
                    turn.titles.insert(id.clone(), title.to_string());
                }
                if turn.stopped {
                    return;
                }
                let status = update["status"].as_str().unwrap_or_default();
                if status != "pending"
                    && let Some(reason) = self.after_the_fact(update)
                {
                    turn.stopped = true;
                    self.notify_cancel();
                    self.emit(AgentEvent::NeedsUserInput {
                        session_id: self.session_id(),
                        reason: format!(
                            "FIT 안전장치가 세션을 멈췄어요: {reason} — 변경을 확인한 뒤 이어서 시키거나 버려 주세요."
                        ),
                        attempt_count: 1,
                        waiting_tool: None,
                        timestamp: Utc::now(),
                    });
                    return;
                }
                if matches!(status, "completed" | "failed") && turn.reported.insert(id.clone()) {
                    let title = turn.titles.get(&id).cloned().unwrap_or_default();
                    self.emit(AgentEvent::ToolExecuted {
                        session_id: self.session_id(),
                        tool_call_id: id,
                        tool_name: title,
                        output: tool_output(update),
                        is_error: status == "failed",
                        duration_ms: 0,
                        call_key: None,
                        test: None,
                        timestamp: Utc::now(),
                    });
                }
            }
            _ => {}
        }
    }

    /// 묻지 않고 한 도구 사용이 규칙에 걸리는지 (작업 폴더 밖 쓰기, 비밀 파일).
    fn after_the_fact(&self, update: &Value) -> Option<String> {
        let writes = is_write(update);
        for path in tool_paths(update) {
            if let Some(name) = guard::secret_name(&path) {
                return Some(format!("비밀 파일({name})을 다뤘습니다"));
            }
            let target = guard::resolve(&self.worktree, &path);
            if writes && !self.writable(&target) {
                return Some(format!(
                    "워크트리 밖 파일을 썼습니다 ({})",
                    target.display()
                ));
            }
        }
        None
    }

    fn writable(&self, target: &Path) -> bool {
        let mut roots = vec![self.worktree.clone(), std::env::temp_dir()];
        if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
            // agy 자신의 설정·기록 폴더
            roots.push(PathBuf::from(home).join(".gemini"));
        }
        roots.iter().any(|root| guard::is_within(target, root))
    }

    fn on_permission(&mut self, turn: &mut Turn, message: &Value) -> Result<(), String> {
        let params = &message["params"];
        let tool = &params["toolCall"];
        let options = params["options"].clone();
        let title = tool["title"]
            .as_str()
            .or(tool["name"].as_str())
            .unwrap_or("도구")
            .to_string();
        match self.decide(tool) {
            Decision::Allow => self.reply_permission(&message["id"], &options, true),
            Decision::Block(reason) => {
                self.reply_permission(&message["id"], &options, false)?;
                self.emit(AgentEvent::ToolBlocked {
                    session_id: self.session_id(),
                    tool_call_id: tool["toolCallId"].as_str().unwrap_or_default().to_string(),
                    tool_name: title,
                    reason,
                    timestamp: Utc::now(),
                });
                Ok(())
            }
            Decision::Ask(why) => {
                let what = command_of(tool).unwrap_or(title.clone());
                lock(&self.live.state).pending = Some(what.clone());
                turn.pending = Some(Pending {
                    id: message["id"].clone(),
                    options,
                    tool_call_id: tool["toolCallId"].as_str().unwrap_or_default().to_string(),
                    title,
                });
                self.emit(AgentEvent::NeedsUserInput {
                    session_id: self.session_id(),
                    reason: format!("허락을 기다려요: {what} — {why}. 허락하거나 거절해 주세요."),
                    attempt_count: 1,
                    waiting_tool: None,
                    timestamp: Utc::now(),
                });
                Ok(())
            }
        }
    }

    fn answer_pending(&mut self, turn: &mut Turn, allow: bool) -> Result<(), String> {
        let Some(pending) = turn.pending.take() else {
            return Ok(());
        };
        self.reply_permission(&pending.id, &pending.options, allow)?;
        let session_id = self.session_id();
        self.emit(if allow {
            let mut arguments = Map::new();
            arguments.insert("decision".into(), json!("사람이 허락함"));
            AgentEvent::ToolRequested {
                session_id,
                tool_call_id: pending.tool_call_id,
                tool_name: pending.title,
                arguments,
                timestamp: Utc::now(),
            }
        } else {
            AgentEvent::ToolBlocked {
                session_id,
                tool_call_id: pending.tool_call_id,
                tool_name: pending.title,
                reason: "사람이 거절했습니다.".to_string(),
                timestamp: Utc::now(),
            }
        });
        Ok(())
    }

    /// 허락 요청에 FIT가 답할 내용.
    fn decide(&self, tool: &Value) -> Decision {
        if let Some(command) = command_of(tool) {
            // 이 세션 작업 폴더 안 `cd`·`mkdir`와 프로젝트에서 허락한 명령(ADR-0011)도 자동 허락.
            let allowed = config::fit_data_dir()
                .map(|data| projects::allowed_commands(&data, &self.worktree))
                .unwrap_or_default();
            return match guard::classify_command_in(&command, Some(&self.worktree), &allowed) {
                CommandVerdict::Allow => Decision::Allow,
                CommandVerdict::Ask(why) => Decision::Ask(why),
                CommandVerdict::Block(reason) => Decision::Block(reason),
            };
        }
        let paths = tool_paths(tool);
        if paths.is_empty() {
            return Decision::Ask("FIT가 무엇을 하는지 알 수 없는 요청입니다".to_string());
        }
        let writes = is_write(tool);
        for path in &paths {
            if let Some(name) = guard::secret_name(path) {
                return Decision::Block(format!(
                    "FIT 안전장치: 비밀 파일({name})은 읽거나 고칠 수 없습니다. 필요한 값은 사람에게 물어보세요."
                ));
            }
            let target = guard::resolve(&self.worktree, path);
            if writes && !self.writable(&target) {
                return Decision::Block(format!(
                    "FIT 안전장치: 이 세션이 일하는 폴더 밖 파일은 고칠 수 없습니다 ({}). 이 세션의 폴더는 {} 입니다.",
                    target.display(),
                    self.worktree.display()
                ));
            }
            if !writes && !guard::is_within(&target, &self.worktree) {
                return Decision::Ask(format!(
                    "워크트리 밖 파일을 읽으려 합니다 ({})",
                    target.display()
                ));
            }
        }
        Decision::Allow
    }

    fn reply_permission(&mut self, id: &Value, options: &Value, allow: bool) -> Result<(), String> {
        let option = pick_option(options, allow);
        self.write(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "outcome": { "outcome": "selected", "optionId": option } }
        }))
    }

    /// 에이전트가 보낸 요청 중 FIT가 다루지 않는 것은 "없는 기능"으로 답한다 (알림은 무시).
    fn reject_request(&mut self, message: &Value) -> Result<(), String> {
        if message.get("method").is_some() && message.get("id").is_some() {
            self.write(&json!({
                "jsonrpc": "2.0",
                "id": message["id"],
                "error": { "code": -32601, "message": "FIT는 이 요청을 지원하지 않습니다." }
            }))?;
        }
        Ok(())
    }

    fn notify_cancel(&mut self) {
        let _ = self.write(&json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": { "sessionId": self.agent_session }
        }));
    }

    /// 요청을 보내고 그 응답을 기다린다 (초기화용, 그사이 온 다른 메시지는 버린다).
    fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.send_request(method, params)?;
        let deadline = Instant::now() + INIT_TIMEOUT;
        while Instant::now() < deadline {
            if self.cancelled() {
                return Err("사용자가 세션을 취소했습니다.".to_string());
            }
            match self.inbox.recv_timeout(POLL) {
                Ok(Input::Agent(message)) => {
                    if message.get("method").is_none() && message["id"] == json!(id) {
                        if let Some(error) = message.get("error") {
                            return Err(format!(
                                "{method} 실패: {}",
                                error["message"].as_str().unwrap_or("알 수 없는 오류")
                            ));
                        }
                        return Ok(message["result"].clone());
                    }
                    self.reject_request(&message)?;
                }
                Ok(Input::Closed) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!(
                        "에이전트가 {method} 응답 전에 종료되었습니다. 실행 파일·로그인 상태를 확인해 주세요."
                    ));
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            }
        }
        Err(format!("에이전트가 {method}에 답하지 않습니다."))
    }

    fn send_request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        Ok(id)
    }

    fn write(&mut self, message: &Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        self.out
            .write_all(line.as_bytes())
            .and_then(|()| self.out.flush())
            .map_err(|e| format!("에이전트에 메시지를 보내지 못했습니다: {e}"))
    }

    fn cancelled(&self) -> bool {
        self.run.cancel.load(Ordering::SeqCst)
    }

    fn session_id(&self) -> String {
        self.run.session_id.clone()
    }

    fn emit(&self, event: AgentEvent) {
        self.run.listener.on_event(&event);
    }
}

#[derive(Default)]
struct Turn {
    text: String,
    titles: HashMap<String, String>,
    reported: HashSet<String>,
    /// 안전장치가 이 턴을 멈췄다.
    stopped: bool,
    pending: Option<Pending>,
}

struct Pending {
    id: Value,
    options: Value,
    tool_call_id: String,
    title: String,
}

enum Decision {
    Allow,
    Ask(String),
    Block(String),
}

/// `gemini-4-hydrogen-low` → (`gemini-4-hydrogen`, `low`). 생각 수준이 안 붙었으면 그대로.
pub fn split_model(model: &str) -> (String, Option<String>) {
    match model.rsplit_once('-') {
        Some((base, level)) if !base.is_empty() && THOUGHT_LEVELS.contains(&level) => {
            (base.to_string(), Some(level.to_string()))
        }
        _ => (model.to_string(), None),
    }
}

/// 도구가 실행하려는 셸 명령.
fn command_of(tool: &Value) -> Option<String> {
    ["args", "rawInput"]
        .iter()
        .flat_map(|field| ["CommandLine", "command", "cmd"].map(|key| &tool[*field][key]))
        .find_map(|v| v.as_str())
        .map(str::to_string)
}

/// 파일을 바꾸는 도구인지.
fn is_write(tool: &Value) -> bool {
    if matches!(tool["kind"].as_str(), Some("edit" | "delete" | "move")) {
        return true;
    }
    let name = tool["name"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    ["write", "edit", "replace", "delete", "move", "create"]
        .iter()
        .any(|w| name.contains(w))
}

/// 도구가 다루는 파일 경로들 (`locations`, diff 내용, 인자).
fn tool_paths(tool: &Value) -> Vec<String> {
    const KEYS: &[&str] = &[
        "Path",
        "TargetFile",
        "AbsolutePath",
        "FilePath",
        "SourcePath",
        "DestinationPath",
        "path",
        "file_path",
        "filePath",
    ];
    let mut paths = Vec::new();
    for location in tool["locations"].as_array().into_iter().flatten() {
        paths.extend(location["path"].as_str().map(str::to_string));
    }
    for content in tool["content"].as_array().into_iter().flatten() {
        paths.extend(content["path"].as_str().map(str::to_string));
    }
    for field in ["args", "rawInput"] {
        for key in KEYS {
            paths.extend(tool[field][*key].as_str().map(str::to_string));
        }
    }
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .map(|p| clean_path(&p))
        .filter(|p| !p.is_empty() && seen.insert(p.clone()))
        .collect()
}

/// `file:///C:/a` · `/C:/a` → `C:/a`.
fn clean_path(path: &str) -> String {
    let path = path.trim().strip_prefix("file://").unwrap_or(path.trim());
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[2] == b':' && bytes[1].is_ascii_alphabetic() {
        path[1..].to_string()
    } else {
        path.to_string()
    }
}

fn tool_output(update: &Value) -> String {
    let mut parts = Vec::new();
    for content in update["content"].as_array().into_iter().flatten() {
        match content["type"].as_str() {
            Some("diff") => parts.push(format!(
                "파일 변경: {}",
                clean_path(content["path"].as_str().unwrap_or_default())
            )),
            _ => parts.extend(content["content"]["text"].as_str().map(str::to_string)),
        }
    }
    let text = parts.join("\n");
    let mut out: String = text.chars().take(500).collect();
    if text.chars().count() > 500 {
        out.push('…');
    }
    out
}

fn pick_option(options: &Value, allow: bool) -> Value {
    let kinds: &[&str] = if allow {
        &["allow_once", "allow_always"]
    } else {
        &["reject_once", "reject_always"]
    };
    let list = options.as_array().cloned().unwrap_or_default();
    kinds
        .iter()
        .find_map(|kind| list.iter().find(|o| o["kind"] == *kind))
        .map(|o| o["optionId"].clone())
        .unwrap_or_else(|| json!(if allow { "allow" } else { "deny" }))
}

fn spawn_reader(output: Box<dyn Read + Send>, tx: Sender<Input>) {
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { break };
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && tx.send(Input::Agent(message)).is_err()
            {
                return;
            }
        }
        let _ = tx.send(Input::Closed);
    });
}

/// 실제 프로세스 띄우기: 표준 입출력을 잇고, 끝낼 때는 하위 프로세스까지 끝낸다.
fn spawn_process(executable: &str, args: &[&str], dir: &Path) -> Result<AcpProcess, String> {
    let mut command = std::process::Command::new(executable);
    command
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("{executable}를 실행하지 못했습니다: {e}"))?;
    let input = child.stdin.take().ok_or("표준 입력을 열지 못했습니다.")?;
    let output = child.stdout.take().ok_or("표준 출력을 열지 못했습니다.")?;
    let pid = child.id();
    Ok(AcpProcess {
        input: Box::new(input),
        output: Box::new(output),
        kill: Box::new(move || {
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
            #[cfg(not(windows))]
            let _ = pid;
            let _ = child.kill();
            let _ = child.wait();
        }),
    })
}

fn result(status: LoopStatus, message: String) -> AgentLoopResult {
    AgentLoopResult {
        status,
        message,
        transcript: Vec::new(),
        turns_used: 1,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
