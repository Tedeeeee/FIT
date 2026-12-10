//! 관제실 터미널 세션: CLI를 진짜 터미널(PTY, Windows는 ConPTY)로 띄우고 웹 UI와 출력·입력을 주고받는다
//! ([ADR-0003](../../docs/adr/0003-terminal-sessions.md)).
//! - 출력은 최근 `HISTORY_LIMIT` 바이트까지 보관해, 나중에 화면을 연 사람도 지금까지의 화면을 받는다.
//! - 구독하면 "지금까지의 출력"과 "이후 출력"을 빈틈·중복 없이 이어 받는다 (보관과 전송을 같은 잠금 안에서 한다).
//! - 프로세스는 PID로 묶어(`ProcessTree`) 취소 시 손자 프로세스까지 정리한다.
//! - 끝나면 PTY를 닫아 남은 출력을 모두 읽은 뒤에 종료를 알린다.
//! - Windows ConPTY는 시작하자마자 커서 위치를 묻고(`ESC[6n`) 답이 올 때까지 출력을 멈춘다. 화면을 아직 아무도
//!   안 열었어도 CLI가 일할 수 있게 이 첫 질문에는 FIT가 직접 답하고, 기록에서도 뺀다
//!   (기록을 다시 보여 줄 때 브라우저가 또 답해 입력에 끼어드는 것을 막는다).
//! - FIT를 어디서 띄웠든 CLI가 같은 환경에서 돌도록, 물려받은 환경 변수 중 색 끄기(`NO_COLOR` 등)와
//!   부모 에이전트의 세션 표시(`CLAUDECODE`, `AI_AGENT`, `ORCA_*` 등)는 넘기지 않는다 (`is_blocked_inherited_env`).

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::sync::broadcast;

use crate::control::hooks::{AGY_ENV_TOKEN, AGY_ENV_URL, AGY_ENV_WORKSPACE};
use crate::harness::process::ProcessTree;

/// 화면을 새로 연 사람에게 다시 보내 줄 최근 출력 크기.
pub const HISTORY_LIMIT: usize = 1024 * 1024;
const EVENT_BUFFER: usize = 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// 종료 후 남은 출력을 기다리는 최대 시간, 취소 후 프로세스가 끝나기를 기다리는 최대 시간.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
/// 커서 위치 질문(DSR)과 FIT가 대신 보내는 답 (1행 1열).
const CURSOR_QUERY: &[u8] = b"\x1b[6n";
const CURSOR_REPLY: &[u8] = b"\x1b[1;1R";

type SharedWriter = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

/// 터미널로 띄울 프로그램.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
}

impl TerminalSpec {
    pub fn new(program: &str, args: Vec<String>, cwd: PathBuf) -> Self {
        Self {
            program: program.to_string(),
            args,
            cwd,
            env: vec![
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
            ],
            cols: 120,
            rows: 32,
        }
    }
}

/// 부모 프로세스에서 물려받아도 터미널 세션의 CLI에는 넘기지 않는 환경 변수.
const BLOCKED_INHERITED_ENV: &[&str] = &[
    // 색 끄기: FIT 터미널은 색을 그리므로, 색을 끈 셸에서 FIT를 띄워도 CLI는 색을 쓴다
    // (남아 있으면 로고·강조가 모두 흰색이 된다).
    "NO_COLOR",
    "FORCE_COLOR",
    // 부모 에이전트가 자기 자식에게 넣는 세션 표시: 남아 있으면 CLI가 그 에이전트의 하위 세션처럼 굴고,
    // 부모 세션 ID·메시지 통로로 상태를 보낼 수 있다 (다른 에이전트 안에서 FIT를 띄운 경우).
    "AI_AGENT",
    "CLAUDECODE",
    "CLAUDE_PID",
    "CLAUDE_EFFORT",
    "CLAUDE_AGENT_SDK_VERSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_ARTIFACT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_STARTER_READS_FOLDER_SETTINGS",
    "CODEX_SANDBOX",
    "CODEX_SANDBOX_NETWORK_DISABLED",
    // 바깥 FIT 세션의 hook 주소: 필요한 세션은 어댑터가 자기 값을 다시 넣는다.
    AGY_ENV_URL,
    AGY_ENV_TOKEN,
    AGY_ENV_WORKSPACE,
];
/// 이 접두어로 시작하는 변수도 넘기지 않는다 (Orca가 자기 세션에 넣는 세션 ID·토큰 등).
const BLOCKED_INHERITED_ENV_PREFIXES: &[&str] = &["ORCA_"];

/// 물려받은 환경 변수 `key`를 터미널 세션의 CLI에 넘기지 않는지.
/// Windows 환경 변수 이름은 대소문자를 가리지 않으므로 대소문자 없이 비교한다.
/// `TerminalSpec::env`로 직접 넣는 값은 이 규칙과 상관없이 넘어간다.
pub fn is_blocked_inherited_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    BLOCKED_INHERITED_ENV.contains(&upper.as_str())
        || BLOCKED_INHERITED_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
}

/// 구독자에게 보내는 터미널 소식.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    Output(Vec<u8>),
    /// 프로세스 종료. 종료 코드를 모르면 None.
    Exited(Option<u32>),
}

/// 터미널이 끝난 방식.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalOutcome {
    Exited(Option<u32>),
    Cancelled,
}

/// 구독 시작 시점의 화면.
pub struct TerminalSubscription {
    pub history: Vec<u8>,
    /// 이미 끝났으면 Some(종료 코드)
    pub exited: Option<Option<u32>>,
    pub events: broadcast::Receiver<TerminalEvent>,
}

struct History {
    bytes: VecDeque<u8>,
    exited: Option<Option<u32>>,
}

pub struct Terminal {
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: SharedWriter,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    tree: Option<ProcessTree>,
    history: Arc<Mutex<History>>,
    events: broadcast::Sender<TerminalEvent>,
    reader_done: Mutex<Option<mpsc::Receiver<()>>>,
}

impl Terminal {
    /// PTY를 열고 프로그램을 띄운 뒤, 출력을 읽는 스레드를 시작한다.
    pub fn spawn(spec: &TerminalSpec) -> Result<Arc<Self>, String> {
        let size = pty_size(spec.cols, spec.rows)?;
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|e| format!("터미널(PTY)을 열지 못했습니다: {e}"))?;
        let mut command = CommandBuilder::new(resolve_program(&spec.program));
        command.args(&spec.args);
        command.cwd(&spec.cwd);
        remove_blocked_inherited_env(&mut command);
        for (key, value) in &spec.env {
            command.env(key, value);
        }
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| format!("터미널에서 {}을(를) 실행하지 못했습니다: {e}", spec.program))?;
        drop(pair.slave);
        let tree = child.process_id().map(ProcessTree::attach);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("터미널 출력을 열지 못했습니다: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("터미널 입력을 열지 못했습니다: {e}"))?;

        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let history = Arc::new(Mutex::new(History {
            bytes: VecDeque::new(),
            exited: None,
        }));
        let writer: SharedWriter = Arc::new(Mutex::new(Some(writer)));
        let (done_tx, done_rx) = mpsc::channel();
        spawn_reader(
            reader,
            history.clone(),
            events.clone(),
            writer.clone(),
            done_tx,
        )?;
        Ok(Arc::new(Self {
            master: Mutex::new(Some(pair.master)),
            writer,
            child: Mutex::new(child),
            tree,
            history,
            events,
            reader_done: Mutex::new(Some(done_rx)),
        }))
    }

    /// 지금까지의 출력과, 이후 출력을 받을 수신기를 함께 돌려준다.
    pub fn subscribe(&self) -> TerminalSubscription {
        let history = lock(&self.history);
        TerminalSubscription {
            history: history.bytes.iter().copied().collect(),
            exited: history.exited,
            events: self.events.subscribe(),
        }
    }

    /// 지금까지의 출력 (테스트·진단용).
    pub fn history_text(&self) -> String {
        let history = lock(&self.history);
        let bytes: Vec<u8> = history.bytes.iter().copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// 최근 출력 끝부분 `max` 바이트 (화면 감시용).
    pub fn history_tail(&self, max: usize) -> String {
        let history = lock(&self.history);
        let skip = history.bytes.len().saturating_sub(max);
        let bytes: Vec<u8> = history.bytes.iter().skip(skip).copied().collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn exit_code(&self) -> Option<Option<u32>> {
        lock(&self.history).exited
    }

    /// 키 입력을 그대로 프로그램에 보낸다.
    pub fn write_input(&self, bytes: &[u8]) -> Result<(), String> {
        let mut writer = lock(&self.writer);
        let writer = writer
            .as_mut()
            .ok_or("터미널이 이미 종료되었습니다.".to_string())?;
        writer
            .write_all(bytes)
            .and_then(|_| writer.flush())
            .map_err(|e| format!("터미널에 입력하지 못했습니다: {e}"))
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        let size = pty_size(cols, rows)?;
        match lock(&self.master).as_ref() {
            Some(master) => master
                .resize(size)
                .map_err(|e| format!("터미널 크기를 바꾸지 못했습니다: {e}")),
            None => Ok(()),
        }
    }

    /// 프로세스가 끝나거나 취소될 때까지 기다린다. 취소면 프로세스 트리를 끝낸다.
    /// 어느 쪽이든 남은 출력을 다 읽은 뒤 종료를 알리고 돌아온다.
    pub fn wait(&self, cancel: &AtomicBool) -> TerminalOutcome {
        loop {
            if let Some(code) = self.try_exit() {
                self.finish(Some(code));
                return TerminalOutcome::Exited(Some(code));
            }
            if cancel.load(Ordering::SeqCst) {
                self.kill();
                self.finish(None);
                return TerminalOutcome::Cancelled;
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// 프로세스 트리를 끝내고, 끝날 때까지 잠깐 기다린다.
    pub fn kill(&self) {
        if let Some(tree) = &self.tree {
            tree.kill();
        }
        let _ = lock(&self.child).kill();
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        while self.try_exit().is_none() && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn try_exit(&self) -> Option<u32> {
        match lock(&self.child).try_wait() {
            Ok(Some(status)) => Some(status.exit_code()),
            _ => None,
        }
    }

    /// 입력·PTY를 닫아 출력 읽기를 끝내고(남은 출력까지), 종료를 기록·알린다. 두 번 불려도 한 번만 알린다.
    fn finish(&self, code: Option<u32>) {
        lock(&self.writer).take();
        lock(&self.master).take();
        if let Some(done) = lock(&self.reader_done).take() {
            let _ = done.recv_timeout(DRAIN_TIMEOUT);
        }
        let mut history = lock(&self.history);
        if history.exited.is_none() {
            history.exited = Some(code);
            let _ = self.events.send(TerminalEvent::Exited(code));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if self.exit_code().is_none()
            && let Some(tree) = &self.tree
        {
            tree.kill();
        }
    }
}

/// 세션 ID별 터미널 보관소. 관제실 어댑터가 넣고 웹 계층이 꺼내 쓴다.
#[derive(Default)]
pub struct TerminalRegistry {
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
}

impl TerminalRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn insert(&self, session_id: &str, terminal: Arc<Terminal>) {
        lock(&self.terminals).insert(session_id.to_string(), terminal);
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<Terminal>> {
        lock(&self.terminals).get(session_id).cloned()
    }

    /// 끝난 터미널이면 보관소에서 내린다 (세션을 이어 가기 전에, 화면이 옛 터미널에 붙지 않게). 내렸으면 true.
    pub fn remove_exited(&self, session_id: &str) -> bool {
        let mut terminals = lock(&self.terminals);
        let exited = terminals
            .get(session_id)
            .is_some_and(|t| t.exit_code().is_some());
        if exited {
            terminals.remove(session_id);
        }
        exited
    }
}

fn spawn_reader(
    mut reader: Box<dyn Read + Send>,
    history: Arc<Mutex<History>>,
    events: broadcast::Sender<TerminalEvent>,
    writer: SharedWriter,
    done: mpsc::Sender<()>,
) -> Result<(), String> {
    thread::Builder::new()
        .name("fit-terminal-reader".into())
        .spawn(move || {
            let mut chunk = [0u8; 8192];
            let mut startup = true;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let mut bytes = chunk[..read].to_vec();
                        if startup {
                            startup = false;
                            if answer_startup_query(&mut bytes, &writer) && bytes.is_empty() {
                                startup = true;
                                continue;
                            }
                        }
                        let bytes = bytes.as_slice();
                        let mut history = lock(&history);
                        history.bytes.extend(bytes);
                        let overflow = history.bytes.len().saturating_sub(HISTORY_LIMIT);
                        history.bytes.drain(..overflow);
                        let _ = events.send(TerminalEvent::Output(bytes.to_vec()));
                    }
                }
            }
            let _ = done.send(());
        })
        .map(|_| ())
        .map_err(|e| format!("터미널 출력 스레드를 만들지 못했습니다: {e}"))
}

/// 첫 출력에 커서 위치 질문이 있으면 빼고 대신 답한다. 답했으면 true.
fn answer_startup_query(bytes: &mut Vec<u8>, writer: &SharedWriter) -> bool {
    let Some(at) = bytes
        .windows(CURSOR_QUERY.len())
        .position(|w| w == CURSOR_QUERY)
    else {
        return false;
    };
    bytes.drain(at..at + CURSOR_QUERY.len());
    if let Some(writer) = lock(writer).as_mut() {
        let _ = writer.write_all(CURSOR_REPLY).and_then(|_| writer.flush());
    }
    true
}

/// 터미널 크기는 가로 2~500칸, 세로 1~200줄만 받는다.
fn pty_size(cols: u16, rows: u16) -> Result<PtySize, String> {
    if !(2..=500).contains(&cols) || !(1..=200).contains(&rows) {
        return Err(format!("터미널 크기가 올바르지 않습니다: {cols}x{rows}"));
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

/// 물려받은 환경 변수(프로세스·Windows 레지스트리) 중 넘기지 않을 것을 뺀다 (`is_blocked_inherited_env`).
fn remove_blocked_inherited_env(command: &mut CommandBuilder) {
    let blocked: Vec<String> = command
        .iter_full_env_as_str()
        .map(|(key, _)| key)
        .filter(|key| is_blocked_inherited_env(key))
        .map(str::to_string)
        .collect();
    for key in blocked {
        command.env_remove(key);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// 이름만 준 실행 파일을 PATH에서 찾아 전체 경로로 바꾼다 (못 찾으면 그대로).
/// - PTY 라이브러리는 PATH에서 같은 이름의 **폴더**(예: `AppData\Local\agy`)도 실행 파일로 잡아 실행에 실패한다.
///   여기서는 파일만 보고, Windows면 `PATHEXT` 확장자(.exe, .cmd 등)도 붙여 본다.
pub fn resolve_program(program: &str) -> std::ffi::OsString {
    let path = std::path::Path::new(program);
    if path.components().count() > 1 {
        return program.into();
    }
    let Some(dirs) = std::env::var_os("PATH") else {
        return program.into();
    };
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".to_string())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        Vec::new()
    };
    for dir in std::env::split_paths(&dirs) {
        let bare = dir.join(program);
        if bare.is_file() && (!cfg!(windows) || path.extension().is_some()) {
            return bare.into_os_string();
        }
        for ext in &exts {
            let candidate = dir.join(format!("{program}{ext}"));
            if candidate.is_file() {
                return candidate.into_os_string();
            }
        }
    }
    program.into()
}
