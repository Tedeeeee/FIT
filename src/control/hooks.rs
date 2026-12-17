//! CLI hook으로 터미널 세션 상태 읽기 (마일스톤 3 상태 읽기, [ADR-0003](../../docs/adr/0003-terminal-sessions.md)).
//! - FIT가 `claude`를 띄울 때 `--settings <파일>`로 hook을 넣는다. hook은 셸 없이 `fit.exe hook <주소> <토큰>`을 직접
//!   실행하고(exec 형식), `fit.exe hook`은 claude가 stdin으로 준 hook JSON을 그대로 FIT 서버로 보낸다.
//! - FIT 서버는 세션별 토큰을 확인한 뒤 hook을 기존 하네스 이벤트로 바꿔 상태 머신에 넣는다.
//!   - 프롬프트 보냄 → 작업 중, 승인 요청·질문·입력 요청 → 확인 필요, 응답 끝 → 안 읽음(마지막 답변을 결과로).
//! - 사용자의 개인 `~/.claude` hook은 그대로 함께 돈다 (Claude Code는 설정별 hook을 합친다).
//! - `fit.exe hook`은 아무것도 출력하지 않고 항상 정상 종료한다. 프롬프트 제출 hook의 출력은 대화에 끼어들기 때문이다.
//! - 사람이 턴 도중에 끊으면(Esc, 허락 창에서 거절) claude는 응답 끝 hook을 부르지 않는다. 그래서 턴이 열려 있는 동안
//!   대화 기록 파일(`transcript_path`)에 새로 붙는 줄을 [`INTERRUPT_POLL`]마다 읽어, 끊었다는 줄
//!   (`[Request interrupted by user…]`)이 나오면 턴을 끝낸다 ([`HookRegistry::check_interrupts`]).
//!   생각하는 중의 Esc는 기록에도 안 남아서, 작업 중에 FIT 터미널로 들어온 Esc 키로 안다 ([`HookRegistry::escape_pressed`]).

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::guard;
use super::model::SessionStatus;
use crate::harness::event::{AgentEvent, AgentEventListener, TOOL_SEP, TestRun, TokenUsage};

/// FIT 서버에 hook을 보낼 때 쓰는 헤더 이름.
pub const TOKEN_HEADER: &str = "x-fit-hook-token";
/// claude가 hook 명령 하나를 기다리는 최대 시간(초). `fit.exe hook`은 보통 수십 ms 안에 끝난다.
const HOOK_TIMEOUT_SECS: u32 = 10;
/// 마지막 답변을 찾을 때 대화 기록(transcript) 끝에서 읽는 양.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;
/// 결과로 보여 줄 마지막 답변의 최대 길이(글자).
const FINAL_MESSAGE_LIMIT: usize = 4000;
/// 응답 끝 hook 뒤 마지막 답변이 대화 기록에 써질 때까지 기다리는 최대 시간.
const FINAL_MESSAGE_WAIT: Duration = Duration::from_secs(3);
const NO_FINAL_MESSAGE: &str = "응답을 마쳤어요. 터미널에서 내용을 확인하세요.";
/// 턴 도중 끊었는지 대화 기록을 확인하는 간격.
pub const INTERRUPT_POLL: Duration = Duration::from_secs(1);
/// 사람이 끊어서 끝난 턴의 결과 글.
pub const INTERRUPTED_MESSAGE: &str =
    "답하는 중에 멈췄어요 (Esc). 터미널에서 다음 지시를 기다려요.";
pub const INTERRUPTED_TOOL_MESSAGE: &str =
    "도구를 쓰려다 멈췄어요 (거절 또는 Esc). 터미널에서 다음 지시를 기다려요.";
/// 작업 중에 사람이 FIT 터미널에서 Esc를 눌러 끝낸 턴의 결과 글.
pub const ESCAPE_MESSAGE: &str = "Esc로 멈췄어요. 터미널에서 다음 지시를 기다려요.";

/// 터미널 키 입력이 Esc 한 번인지. 방향키·Alt 조합은 `\x1b[A`처럼 뒤에 글자가 붙어 함께 오므로 다르다.
pub fn is_escape_key(data: &str) -> bool {
    data == "\u{1b}"
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookError {
    /// 등록된 세션이 없다 (이미 끝났거나 잘못된 주소)
    NotFound,
    /// 토큰이 맞지 않다
    Forbidden,
}

struct HookTarget {
    token: String,
    listener: Arc<dyn AgentEventListener>,
    turns: AtomicU32,
    /// 이번 지시에서 안전장치가 막은 수 (프롬프트가 오면 0부터)
    blocks: AtomicU32,
    /// 열려 있는 턴의 대화 기록 파일과 이미 읽은 위치 (턴이 끝나면 None)
    watch: Mutex<Option<TurnWatch>>,
    /// 토큰을 세는 대화 기록 파일 (hook에서 경로를 알게 된 뒤로, 턴이 끝나도 계속)
    tally: Mutex<Option<UsageTally>>,
}

impl HookTarget {
    /// 대화 기록에 새로 붙은 줄에서 토큰을 세고, 토큰이 바뀌었거나 턴이 열린 동안 기록이 늘었으면 알린다.
    /// 알림은 세는 잠금을 쥔 채 보내서, 여러 스레드가 불러도 옛 합계가 새 합계를 덮지 않는다.
    fn read_transcript(&self, session_id: &str) {
        let turn_open = lock(&self.watch).is_some();
        let mut tally = lock(&self.tally);
        let Some(tally) = tally.as_mut() else {
            return;
        };
        let (grew, changed) = tally.scan();
        if (grew && turn_open) || changed {
            self.listener.on_event(&AgentEvent::TranscriptRead {
                session_id: session_id.to_string(),
                transcript: tally.path.to_string_lossy().into_owned(),
                usage: tally.total(),
                grew: grew && turn_open,
                timestamp: Utc::now(),
            });
        }
    }
}

/// 대화 기록 파일 하나에서 센 토큰. 처음 보는 파일은 처음부터 읽는다 (이어 간 대화의 지난 사용량도 그 파일 몫).
struct UsageTally {
    path: PathBuf,
    /// 여기까지 읽었다 (덜 쓴 마지막 줄은 다음에 읽는다)
    offset: u64,
    /// API 호출 하나당 토큰. claude는 응답 ID(`message.id`), agy는 단계 번호(`step_index`)로 묶는다 —
    /// claude는 응답 하나를 내용 블록마다 여러 줄로 나눠 같은 사용량을 되풀이해 남긴다(실측).
    calls: HashMap<String, TokenUsage>,
    /// 묶을 키가 없는 줄의 토큰 (줄마다 더함)
    loose: Option<TokenUsage>,
    /// codex는 누적 합계를 남긴다 (마지막 것)
    running: Option<TokenUsage>,
}

/// 대화 기록 한 줄에서 읽은 토큰.
enum LineUsage {
    /// API 호출 하나 (같은 키가 또 나오면 바꿔 넣는다)
    Call(Option<String>, TokenUsage),
    /// 지금까지의 누적 합계 (codex)
    Total(TokenUsage),
}

impl UsageTally {
    fn new(path: &str) -> Self {
        Self {
            path: PathBuf::from(path),
            offset: 0,
            calls: HashMap::new(),
            loose: None,
            running: None,
        }
    }

    /// 센 토큰 합계. 토큰을 남긴 줄이 없었으면 None.
    fn total(&self) -> Option<TokenUsage> {
        let mut parts = self
            .calls
            .values()
            .copied()
            .chain(self.loose)
            .chain(self.running);
        let mut total = parts.next()?;
        for usage in parts {
            total += usage;
        }
        Some(total)
    }

    /// 지난번 이후 새로 붙은 완성된 줄을 읽는다 → (기록이 늘었나, 합계가 바뀌었나).
    fn scan(&mut self) -> (bool, bool) {
        let Ok(file) = fs::File::open(&self.path) else {
            return (false, false);
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return (false, false);
        };
        let before = self.total();
        if len < self.offset {
            // 파일이 새로 써졌다
            *self = Self::new(&self.path.to_string_lossy());
        }
        if len == self.offset {
            return (false, before != self.total());
        }
        let mut reader = BufReader::new(file);
        if reader.seek(SeekFrom::Start(self.offset)).is_err() {
            return (false, false);
        }
        let mut reader = reader.take(len - self.offset);
        let mut line = Vec::new();
        let mut grew = false;
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                // 줄바꿈이 아직 안 붙은 마지막 줄도 JSON이 온전하면 다 쓴 줄이다 — claude는 응답 끝 hook 뒤에
                // 마지막 답 줄을 쓰는데, 줄바꿈보다 먼저 읽힐 때가 있었다(실측). 덜 쓴 JSON은 온전할 수 없다.
                Ok(n)
                    if n > 0
                        && (line.ends_with(b"\n")
                            || serde_json::from_slice::<Value>(&line).is_ok()) =>
                {
                    self.offset += n as u64;
                    grew = true;
                    match line_usage(&String::from_utf8_lossy(&line)) {
                        Some(LineUsage::Call(Some(key), usage)) => {
                            self.calls.insert(key, usage);
                        }
                        Some(LineUsage::Call(None, usage)) => {
                            *self.loose.get_or_insert_default() += usage;
                        }
                        Some(LineUsage::Total(usage)) => self.running = Some(usage),
                        None => {}
                    }
                }
                _ => break,
            }
        }
        (grew, before != self.total())
    }
}

/// 대화 기록 한 줄의 토큰 (세 CLI 모두 실측한 모양). 토큰이 없는 줄이면 None.
/// - claude: `message.usage` (`input_tokens`·`output_tokens`·`cache_read_input_tokens`·`cache_creation_input_tokens`),
///   응답 ID `message.id`로 묶는다.
/// - agy(`transcript_full.jsonl`): 모델 답(`PLANNER_RESPONSE`)마다 `input_tokens`·`output_tokens`·`cache_read_tokens`,
///   단계 번호 `step_index`로 묶는다. `input_tokens`는 캐시 읽은 것을 뺀 값이다.
/// - codex(rollout): `event_msg`의 `token_count` → `info.total_token_usage` 누적 합계.
///   `input_tokens`가 캐시 읽은 것(`cached_input_tokens`)을 포함해서 빼 준다.
fn line_usage(line: &str) -> Option<LineUsage> {
    if !line.contains("output_tokens") {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    let count = |value: &Value, key: &str| value[key].as_u64().unwrap_or(0);
    let usage = &entry["message"]["usage"];
    if usage.is_object() {
        let key = entry["message"]["id"]
            .as_str()
            .or_else(|| entry["requestId"].as_str())
            .map(str::to_string);
        return Some(LineUsage::Call(
            key,
            TokenUsage {
                input: count(usage, "input_tokens"),
                output: count(usage, "output_tokens"),
                cache_read: count(usage, "cache_read_input_tokens"),
                cache_creation: count(usage, "cache_creation_input_tokens"),
            },
        ));
    }
    if entry["type"] == "PLANNER_RESPONSE" && entry["output_tokens"].is_u64() {
        let key = entry["step_index"].as_i64().map(|i| format!("step-{i}"));
        return Some(LineUsage::Call(
            key,
            TokenUsage {
                input: count(&entry, "input_tokens"),
                output: count(&entry, "output_tokens"),
                cache_read: count(&entry, "cache_read_tokens"),
                cache_creation: 0,
            },
        ));
    }
    let total = &entry["payload"]["info"]["total_token_usage"];
    if entry["type"] == "event_msg"
        && entry["payload"]["type"] == "token_count"
        && total.is_object()
    {
        let cached = count(total, "cached_input_tokens");
        return Some(LineUsage::Total(TokenUsage {
            input: count(total, "input_tokens").saturating_sub(cached),
            output: count(total, "output_tokens"),
            cache_read: cached,
            cache_creation: count(total, "cache_write_input_tokens"),
        }));
    }
    None
}

/// 턴 도중 끊었는지 지켜보는 대화 기록 파일.
struct TurnWatch {
    path: PathBuf,
    /// 여기까지는 읽었다 (턴이 시작될 때의 파일 끝에서 시작)
    offset: u64,
}

impl TurnWatch {
    fn at_end(path: &str) -> Self {
        let path = PathBuf::from(path);
        let offset = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self { path, offset }
    }

    /// 지난번 이후 새로 붙은 줄에서 끊었다는 줄을 찾는다. 아직 덜 쓴 마지막 줄은 다음에 읽는다.
    fn scan(&mut self) -> Option<&'static str> {
        let mut file = fs::File::open(&self.path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < self.offset {
            // 파일이 새로 써졌다
            self.offset = 0;
        }
        if len == self.offset {
            return None;
        }
        file.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut bytes = Vec::new();
        file.take(len - self.offset).read_to_end(&mut bytes).ok()?;
        let complete = bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        self.offset += complete as u64;
        String::from_utf8_lossy(&bytes[..complete])
            .lines()
            .find_map(interrupt_note)
    }
}

/// 대화 기록 한 줄이 "사람이 끊었다"는 표시면 결과 글을 돌려준다 (둘 다 실측).
/// - claude: 사람 메시지로 `[Request interrupted by user]`(답하는 중 Esc) 또는
///   `[Request interrupted by user for tool use]`(허락 창에서 거절, 도구 도중 Esc)를 남긴다.
///   답을 쓰기 전(생각하는 중)에 Esc를 누르면 아무것도 남기지 않고 프롬프트를 입력칸에 되돌린다
///   — 이때는 키 입력으로 안다([`HookRegistry::escape_pressed`]).
/// - agy: 끊긴 단계를 `"status": "CANCELED"`로, 허락 창에서 거절한 도구 단계를 `ERROR`(`user denied permission`)로 남긴다.
fn interrupt_note(line: &str) -> Option<&'static str> {
    const MARKER: &str = "[Request interrupted by user";
    const AGY_DENIED: &str = "user denied permission";
    if !line.contains(MARKER) && !line.contains("\"CANCELED\"") && !line.contains(AGY_DENIED) {
        return None;
    }
    let entry: Value = serde_json::from_str(line).ok()?;
    if entry["source"] == "MODEL" {
        return match entry["status"].as_str() {
            Some("CANCELED") if entry["type"] == "PLANNER_RESPONSE" => Some(INTERRUPTED_MESSAGE),
            Some("CANCELED") => Some(INTERRUPTED_TOOL_MESSAGE),
            Some("ERROR") if line.contains(AGY_DENIED) => Some(INTERRUPTED_TOOL_MESSAGE),
            _ => None,
        };
    }
    if entry["type"] != "user" || entry["isSidechain"] == true {
        return None;
    }
    let content = &entry["message"]["content"];
    let texts: Vec<&str> = match content {
        Value::String(text) => vec![text.as_str()],
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect(),
        _ => Vec::new(),
    };
    texts.iter().find_map(|text| {
        if text.starts_with("[Request interrupted by user for tool use") {
            Some(INTERRUPTED_TOOL_MESSAGE)
        } else if text.starts_with(MARKER) {
            Some(INTERRUPTED_MESSAGE)
        } else {
            None
        }
    })
}

/// 터미널 세션별 hook 수신처. 세션이 시작될 때 등록하고 끝나면 지운다.
pub struct HookRegistry {
    targets: Mutex<HashMap<String, Arc<HookTarget>>>,
    base_url: Mutex<Option<String>>,
    settings_dir: PathBuf,
}

impl HookRegistry {
    /// `settings_dir`: 세션별 claude 설정 파일(hook 포함)을 둘 폴더.
    pub fn new(settings_dir: PathBuf) -> Arc<Self> {
        let registry = Arc::new(Self {
            targets: Mutex::new(HashMap::new()),
            base_url: Mutex::new(None),
            settings_dir,
        });
        // 끊었는지 지켜보는 스레드: 보관소가 사라지면 끝난다.
        let weak = Arc::downgrade(&registry);
        let _ = std::thread::Builder::new()
            .name("fit-interrupt-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(INTERRUPT_POLL);
                    let Some(registry) = weak.upgrade() else {
                        break;
                    };
                    registry.check_interrupts();
                }
            });
        registry
    }

    /// 서버가 실제로 연 주소 (`http://127.0.0.1:<포트>`). 서버를 열기 전에는 hook을 넣지 않는다.
    pub fn set_base_url(&self, url: &str) {
        *lock(&self.base_url) = Some(url.trim_end_matches('/').to_string());
    }

    pub fn base_url(&self) -> Option<String> {
        lock(&self.base_url).clone()
    }

    /// 세션을 등록하고 새 토큰을 돌려준다. 같은 세션을 다시 등록하면 토큰이 바뀐다.
    pub fn register(&self, session_id: &str, listener: Arc<dyn AgentEventListener>) -> String {
        let token = new_token();
        lock(&self.targets).insert(
            session_id.to_string(),
            Arc::new(HookTarget {
                token: token.clone(),
                listener,
                turns: AtomicU32::new(0),
                blocks: AtomicU32::new(0),
                watch: Mutex::new(None),
                tally: Mutex::new(None),
            }),
        );
        token
    }

    /// 지금까지 받은 프롬프트 수 (등록 안 된 세션이면 None).
    pub fn turns(&self, session_id: &str) -> Option<u32> {
        lock(&self.targets)
            .get(session_id)
            .map(|t| t.turns.load(Ordering::SeqCst))
    }

    /// 토큰만 확인한다 (상태는 바꾸지 않는다). hook이 아닌 세션 요청(`fit memory propose`)에 쓴다.
    pub fn check_token(&self, session_id: &str, token: &str) -> Result<(), HookError> {
        let target = lock(&self.targets)
            .get(session_id)
            .cloned()
            .ok_or(HookError::NotFound)?;
        if constant_time_eq(target.token.as_bytes(), token.as_bytes()) {
            Ok(())
        } else {
            Err(HookError::Forbidden)
        }
    }

    /// 세션을 지운다. 그 전에 대화 기록을 마지막으로 한 번 더 읽어 늦게 써진 토큰까지 센다.
    pub fn unregister(&self, session_id: &str) {
        let target = lock(&self.targets).remove(session_id);
        if let Some(target) = target {
            target.read_transcript(session_id);
        }
        let _ = fs::remove_file(self.settings_path(session_id));
    }

    /// hook 하나를 받아 상태 이벤트로 바꿔 전달한다. 상태와 상관없는 hook이면 아무 일도 하지 않는다.
    pub fn deliver(&self, session_id: &str, token: &str, payload: &Value) -> Result<(), HookError> {
        let target = lock(&self.targets)
            .get(session_id)
            .cloned()
            .ok_or(HookError::NotFound)?;
        if !constant_time_eq(target.token.as_bytes(), token.as_bytes()) {
            return Err(HookError::Forbidden);
        }
        let event_name = payload["hook_event_name"].as_str().unwrap_or_default();
        let turn = if event_name == "UserPromptSubmit" {
            target.blocks.store(0, Ordering::SeqCst);
            target.turns.fetch_add(1, Ordering::SeqCst) + 1
        } else {
            target.turns.load(Ordering::SeqCst)
        };
        let transcript = payload["transcript_path"]
            .as_str()
            .filter(|path| !path.is_empty());
        {
            let mut watch = lock(&target.watch);
            match (event_name, transcript) {
                ("Stop" | "StopFailure", _) => *watch = None,
                ("UserPromptSubmit", Some(path)) => *watch = Some(TurnWatch::at_end(path)),
                // 프롬프트 hook에 경로가 없었으면 턴 도중 hook에서 알게 된 때부터 지켜본다.
                (_, Some(path)) if watch.is_none() => *watch = Some(TurnWatch::at_end(path)),
                _ => {}
            }
        }
        // 토큰은 처음 알게 된 기록 파일부터 센다. 다른 파일이 오면(`/clear` 등) 그 파일을 새로 센다 —
        // 앞 파일에서 센 것은 세션에 파일별로 남아 있다.
        if let Some(path) = transcript {
            let mut tally = lock(&target.tally);
            if tally.as_ref().map(|t| t.path.as_path()) != Some(Path::new(path)) {
                *tally = Some(UsageTally::new(path));
            }
        }
        if event_name == "Stop"
            && let Some(final_message) = payload_final_message(payload)
        {
            // codex는 응답 끝 hook에 마지막 답변을 바로 담아 보낸다 (agy는 `fit agy-hook`이 기록에서 읽어 담는다).
            // 끝난 턴의 토큰을 먼저 세어, 안 읽음이 된 모습에 이번 턴까지 들어 있게 한다.
            target.read_transcript(session_id);
            target.listener.on_event(&AgentEvent::TurnCompleted {
                session_id: session_id.to_string(),
                final_message,
                turn_count: turn,
                timestamp: Utc::now(),
            });
            return Ok(());
        }
        if event_name == "Stop" {
            // claude는 응답 끝 hook을 부른 뒤에 마지막 답변을 대화 기록에 쓴다 (실측). hook에는 바로 답하고,
            // 답변이 써질 때까지 잠깐 기다렸다가 안 읽음으로 바꾼다.
            let session_id = session_id.to_string();
            let transcript = payload["transcript_path"].as_str().map(PathBuf::from);
            std::thread::spawn(move || {
                let final_message = transcript
                    .and_then(|path| wait_final_message(&path, FINAL_MESSAGE_WAIT))
                    .unwrap_or_else(|| NO_FINAL_MESSAGE.to_string());
                // 마지막 답변 줄(토큰 포함)이 써졌으니 끝난 턴의 토큰까지 센다.
                target.read_transcript(&session_id);
                target.listener.on_event(&AgentEvent::TurnCompleted {
                    session_id,
                    final_message,
                    turn_count: turn,
                    timestamp: Utc::now(),
                });
            });
            return Ok(());
        }
        if let Some(event) = map_hook(session_id, payload, turn) {
            target.listener.on_event(&event);
        }
        if event_name == GUARD_BLOCKED_EVENT {
            // 에이전트가 막힌 일을 되풀이하면 사람이 방향을 잡아 주도록 확인 필요로 올린다 (에이전트에게는 아무것도 넣지 않는다).
            let blocks = target.blocks.fetch_add(1, Ordering::SeqCst) + 1;
            if blocks >= REPEATED_BLOCK_LIMIT {
                target.listener.on_event(&AgentEvent::NeedsUserInput {
                    session_id: session_id.to_string(),
                    reason: format!(
                        "이번 지시에서 안전장치가 {blocks}번 막았어요 — 막힌 일을 되풀이하는 것 같아요. 터미널에서 방향을 알려 주세요 (마지막: {})",
                        guard_reason(payload)
                    ),
                    attempt_count: blocks,
                    waiting_tool: Some(REPEATED_BLOCK_WAIT.to_string()),
                    timestamp: Utc::now(),
                });
            }
        }
        Ok(())
    }

    /// 턴이 열린 세션들의 대화 기록에서 사람이 끊었다는 줄을 찾아, 있으면 그 턴을 끝낸다 (안 읽음, 멈춘 까닭을 결과로).
    /// 지켜보는 스레드가 [`INTERRUPT_POLL`]마다 부른다.
    pub fn check_interrupts(&self) {
        let targets: Vec<(String, Arc<HookTarget>)> = lock(&self.targets)
            .iter()
            .map(|(id, target)| (id.clone(), target.clone()))
            .collect();
        for (session_id, target) in targets {
            let note = {
                let mut watch = lock(&target.watch);
                let note = watch.as_mut().and_then(TurnWatch::scan);
                if note.is_some() {
                    *watch = None;
                }
                note
            };
            if let Some(note) = note {
                target.listener.on_event(&AgentEvent::TurnCompleted {
                    session_id: session_id.clone(),
                    final_message: note.to_string(),
                    turn_count: target.turns.load(Ordering::SeqCst),
                    timestamp: Utc::now(),
                });
            }
            target.read_transcript(&session_id);
        }
    }

    /// 사람이 FIT 터미널에서 Esc를 눌렀다. 세션이 작업 중이면 그 턴을 멈춘 것으로 끝낸다 (안 읽음, [`ESCAPE_MESSAGE`]).
    /// - claude는 답을 쓰기 전(생각하는 중)이나 프롬프트 hook이 도는 중에 끊기면 hook도 대화 기록도 남기지 않는다(실측).
    ///   그래서 대화 기록 대신 사람의 키 입력으로 안다.
    /// - Esc가 메뉴만 닫고 CLI가 계속 일했다면, 다음 hook(도구 끝·응답 끝)이 상태를 다시 맞춘다.
    /// - 작업 중이 아니면(확인 필요의 허락 창 거절 등) 아무것도 하지 않는다 — 그건 대화 기록으로 안다.
    ///
    /// 턴을 끝냈으면 true.
    pub fn escape_pressed(&self, session_id: &str, status: Option<SessionStatus>) -> bool {
        if status != Some(SessionStatus::Working) {
            return false;
        }
        let Some(target) = lock(&self.targets).get(session_id).cloned() else {
            return false;
        };
        // 대화 기록에 끊김 줄이 뒤따라 와도 같은 턴을 두 번 끝내지 않는다. CLI가 계속하면 다음 hook에서 다시 지켜본다.
        *lock(&target.watch) = None;
        target.listener.on_event(&AgentEvent::TurnCompleted {
            session_id: session_id.to_string(),
            final_message: ESCAPE_MESSAGE.to_string(),
            turn_count: target.turns.load(Ordering::SeqCst),
            timestamp: Utc::now(),
        });
        true
    }

    /// claude 설정 파일을 써서 그 경로를 돌려준다. 서버 주소를 아직 모르면 None (hook 없이 실행).
    pub fn write_claude_settings(
        &self,
        session_id: &str,
        token: &str,
        fit_exe: &Path,
        worktree: &Path,
        project: Option<&str>,
        no_wait: bool,
    ) -> Result<Option<PathBuf>, String> {
        let Some(base_url) = self.base_url() else {
            return Ok(None);
        };
        let url = format!("{base_url}/api/hooks/{session_id}");
        let settings = claude_hook_settings(fit_exe, &url, token, worktree, project, no_wait);
        fs::create_dir_all(&self.settings_dir)
            .map_err(|e| format!("hook 설정 폴더를 만들지 못했습니다: {e}"))?;
        let path = self.settings_path(session_id);
        let text = serde_json::to_string_pretty(&settings)
            .map_err(|e| format!("hook 설정을 만들지 못했습니다: {e}"))?;
        fs::write(&path, text).map_err(|e| format!("hook 설정 파일을 쓰지 못했습니다: {e}"))?;
        Ok(Some(path))
    }

    fn settings_path(&self, session_id: &str) -> PathBuf {
        self.settings_dir
            .join(format!("claude-hooks-{session_id}.json"))
    }
}

/// FIT가 claude에 넣는 hook 설정. 모든 hook은 셸 없이 `fit.exe hook <주소> <토큰>`을 실행한다.
/// - 상태 읽기 hook(`fit hook`)과 안전장치 hook(`fit guard`, [`crate::control::guard`])을 함께 넣는다.
/// - `no_wait`(사람을 기다리지 않는 세션): 안전장치에 `--no-wait`를 붙이고, 선택지 질문과 claude 스스로의
///   허락 요청(`PermissionRequest`)도 안전장치가 받아 돌려보낸다 (사람 확인 대신 "미룬 명령").
pub fn claude_hook_settings(
    fit_exe: &Path,
    url: &str,
    token: &str,
    worktree: &Path,
    project: Option<&str>,
    no_wait: bool,
) -> Value {
    let worktree = worktree.to_string_lossy();
    let mut guard_args: Vec<&str> = vec!["guard"];
    if no_wait {
        guard_args.push(NO_WAIT_FLAG);
    }
    guard_args.extend([worktree.as_ref(), url, token]);
    let guard = json!([{
        "type": "command",
        "command": fit_exe.to_string_lossy(),
        "args": guard_args,
        "timeout": HOOK_TIMEOUT_SECS,
    }]);
    let handler = json!([{
        "type": "command",
        "command": fit_exe.to_string_lossy(),
        "args": ["hook", url, token],
        "timeout": HOOK_TIMEOUT_SECS,
    }]);
    let all = json!([{ "hooks": handler }]);
    let mut hooks = Map::new();
    for event in [
        "UserPromptSubmit",
        "PostToolUse",
        // 도구가 실패하면(예: 명령 종료 코드가 0이 아님) PostToolUse 대신 이것만 온다.
        "PostToolUseFailure",
        "PermissionRequest",
        "Stop",
        "StopFailure",
    ] {
        hooks.insert(event.to_string(), all.clone());
    }
    let ask = if no_wait { &guard } else { &handler };
    // claude 스스로의 허락 요청도 안전장치가 받는다: 사람을 기다리지 않는 세션은 돌려보내고, 전체 액세스면
    // FIT가 허락하고, 그 밖에는 FIT에 알리기만 한다 (세션 권한 모드는 도중에 바뀔 수 있어 늘 넣는다).
    hooks.insert("PermissionRequest".to_string(), json!([{ "hooks": guard }]));
    hooks.insert(
        "PreToolUse".to_string(),
        json!([
            { "matcher": "AskUserQuestion", "hooks": ask },
            { "matcher": GUARDED_TOOLS, "hooks": guard },
        ]),
    );
    hooks.insert(
        "Notification".to_string(),
        // 승인 대기는 PermissionRequest가 바로 알린다 (permission_prompt 알림은 약 6초 늦게 같은 일을 또 알림).
        json!([{ "matcher": "elicitation_dialog|elicitation_url_dialog", "hooks": handler }]),
    );
    if let Some(project) = project {
        // 프로젝트 기억 카드 요약을 새 대화가 시작될 때 한 번 넣는다 (이어 가기는 이미 대화에 들어 있다).
        let memory = json!([{
            "type": "command",
            "command": fit_exe.to_string_lossy(),
            "args": ["memory", "context", "--project", project],
            "timeout": HOOK_TIMEOUT_SECS,
        }]);
        hooks.insert(
            "SessionStart".to_string(),
            json!([{ "matcher": "startup|clear|compact", "hooks": memory }]),
        );
    }
    json!({ "hooks": hooks })
}

/// Antigravity(`agy`)가 작업 폴더에서 읽는 hook 파일 (작업 폴더 기준 상대 경로).
/// FIT가 세션마다 써 넣고, git 변경·커밋에서는 뺀다([`crate::control::worktree`]).
pub const AGY_HOOKS_FILE: &str = ".agents/hooks.json";
/// `hooks.json` 안에서 FIT hook 묶음의 이름.
pub const AGY_HOOKS_NAME: &str = "fit";

/// agy hook이 받는 세션 정보 (FIT가 agy를 띄울 때 환경값으로 넣고, agy가 hook 명령에 그대로 물려준다).
/// 환경값이 없으면(사람이 그 폴더에서 agy를 직접 띄움) hook은 아무것도 하지 않는다 — Orca의 `ORCA_PANE_KEY`와 같은 방식.
/// 주소·토큰은 claude·codex 세션에도 넣는다: 에이전트가 돌린 `fit memory propose`가 이 세션으로 제안을 보낸다.
pub const AGY_ENV_URL: &str = "FIT_HOOK_URL";
pub const AGY_ENV_TOKEN: &str = "FIT_HOOK_TOKEN";
pub const AGY_ENV_WORKSPACE: &str = "FIT_WORKSPACE";
/// 세션의 프로젝트 ID. agy 세션 시작 hook이 이 프로젝트의 기억 카드 요약을 넣는다.
pub const AGY_ENV_PROJECT: &str = "FIT_PROJECT";
/// 사람을 기다리지 않는 agy 세션이면 `1`. agy hook 파일은 폴더마다 하나라 세션별 표시는 환경값으로 넘긴다.
pub const AGY_ENV_NO_WAIT: &str = "FIT_NO_WAIT";
/// `fit guard`에 붙이는 "사람을 기다리지 않는 세션" 표시 (claude·codex).
pub const NO_WAIT_FLAG: &str = "--no-wait";

/// FIT가 agy 작업 폴더의 `.agents/hooks.json`에 넣는 hook 묶음 (사용자 전체 설정은 건드리지 않는다).
/// - 모든 hook은 `fit.exe agy-hook`을 실행한다: 안전장치 판단 + FIT에 상태 전달. 세션 정보는 환경값([`AGY_ENV_URL`] 등).
/// - 세션 시작(`SessionStart`)에는 프로젝트 기억 카드 요약을 넣는다 ([`AGY_ENV_PROJECT`]).
/// - 내용이 세션과 상관없어서, 원본 폴더를 여러 세션이 같이 써도 파일 하나로 된다.
/// - agy는 hook 명령을 `cmd /c`에 넘길 때 스스로 한 번 감싼다. 바깥을 또 감싸면 경로가 깨져 hook이 실패하고,
///   agy는 hook이 실패하면 **도구를 그냥 실행한다**. 그래서 각 인자만 따옴표로 감싼다.
pub fn agy_hook_spec(fit_exe: &Path) -> Value {
    let command = format!("\"{}\" agy-hook", fit_exe.to_string_lossy());
    let handler = json!({ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECS });
    json!({
        "SessionStart": [handler],
        "PreInvocation": [handler],
        "Stop": [handler],
        "PreToolUse": [{ "matcher": "*", "hooks": [handler] }],
        "PostToolUse": [{ "matcher": "*", "hooks": [handler] }],
    })
}

/// agy 도구 호출(`toolCall`)을 claude 모양(`tool_name`, `tool_input`)으로 바꾼다 — 안전장치와 상태 읽기를 그대로 쓰기 위해.
pub fn agy_tool_as_claude(tool_call: &Value) -> (String, Value) {
    let name = tool_call["name"].as_str().unwrap_or_default();
    let args = &tool_call["args"];
    let path = [
        "Path",
        "TargetFile",
        "AbsolutePath",
        "FilePath",
        "File",
        "path",
        "file_path",
    ]
    .iter()
    .find_map(|key| args[*key].as_str());
    let lower = name.to_ascii_lowercase();
    if let Some(command) = args["CommandLine"].as_str().or(args["command"].as_str()) {
        let mut input = json!({ "command": command });
        // 명령을 돌릴 폴더 (안전장치가 상대 경로를 이 폴더 기준으로 푼다).
        if let Some(cwd) = args["Cwd"].as_str().or(args["cwd"].as_str()) {
            input["cwd"] = json!(cwd);
        }
        return ("Bash".to_string(), input);
    }
    if let Some(path) = path {
        let writes = ["write", "edit", "replace", "delete", "move", "create"]
            .iter()
            .any(|w| lower.contains(w));
        let tool = if writes { "Write" } else { "Read" };
        return (tool.to_string(), json!({ "file_path": path }));
    }
    (name.to_string(), args.clone())
}

/// agy hook 입력을 FIT가 받는 claude 모양 hook으로 바꾼다. FIT에 알릴 필요가 없는 hook이면 None.
/// - 첫 모델 호출 전(`PreInvocation`, `invocationNum` 0) → 턴 시작, 도구 실행 뒤 → 도구 기록(실패면 실패 기록),
///   멈춤(`Stop`) → 턴 끝(대화 기록 파일의 마지막 답을 담는다).
pub fn agy_to_claude(payload: &Value) -> Option<Value> {
    let (tool_name, tool_input) = agy_tool_as_claude(&payload["toolCall"]);
    let mut out = match payload["hookEventName"].as_str()? {
        "PreInvocation" if payload["invocationNum"].as_u64() == Some(0) => {
            json!({ "hook_event_name": "UserPromptSubmit" })
        }
        // agy는 실패해도 PostToolUse 하나만 보낸다. 실패면 claude의 실패 hook 모양으로 바꾼다.
        "PostToolUse" => match agy_tool_failure(payload) {
            Some(error) => json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": tool_name,
                "tool_input": tool_input,
                "tool_use_id": payload["toolCall"]["id"],
                "error": error,
                "is_interrupt": false,
            }),
            // 결과 글은 테스트 출력의 실패 표시를 보는 데 쓴다.
            None => json!({
                "hook_event_name": "PostToolUse",
                "tool_name": tool_name,
                "tool_input": tool_input,
                "tool_use_id": payload["toolCall"]["id"],
                "tool_response": payload["result"],
            }),
        },
        "PreToolUse" => json!({
            "hook_event_name": "PreToolUse",
            "tool_name": tool_name,
            "tool_input": tool_input,
            "tool_use_id": payload["toolCall"]["id"],
        }),
        "Stop" if payload["fullyIdle"].as_bool() != Some(false) => {
            let message = payload["transcriptPath"]
                .as_str()
                .and_then(|path| agy_last_answer(Path::new(path)));
            json!({ "hook_event_name": "Stop", "last_assistant_message": message })
        }
        _ => return None,
    };
    if let Some(cwd) = payload["cwd"].as_str() {
        out["cwd"] = json!(cwd);
    }
    // 모든 agy hook에 들어 있다. FIT는 턴 도중 끊었는지 이 파일에서 찾는다 ([`HookRegistry::check_interrupts`]).
    if let Some(transcript) = payload["transcriptPath"].as_str() {
        out["transcript_path"] = json!(transcript);
    }
    // agy 대화 ID: FIT가 세션에 남겨 두었다가 이어 가기에서 이 대화를 연다 (`agy --conversation`).
    if let Some(conversation) = payload["conversationId"].as_str() {
        out["session_id"] = json!(conversation);
    }
    Some(out)
}

/// agy 도구가 실패했으면 그 까닭 (실측, agy `PostToolUse`):
/// - `error`가 비어 있지 않으면 그 글.
/// - 명령은 `error`가 비고 `result`가 `Command exited with code 1.`로 시작한다 → 0이 아니면 `Exit code 1`.
fn agy_tool_failure(payload: &Value) -> Option<String> {
    if let Some(error) = payload["error"].as_str().filter(|e| !e.trim().is_empty()) {
        return Some(error.to_string());
    }
    let code = payload["result"]
        .as_str()?
        .strip_prefix("Command exited with code ")?
        .split(|c: char| !c.is_ascii_digit() && c != '-')
        .next()?
        .parse::<i64>()
        .ok()?;
    (code != 0).then(|| format!("Exit code {code}"))
}

/// 대화 기록 파일의 끝부분 (긴 기록은 마지막 [`TRANSCRIPT_TAIL`]만).
fn read_tail(transcript: &Path) -> Option<String> {
    let mut file = fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(TRANSCRIPT_TAIL)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// agy 대화 기록(`transcript_full.jsonl`)의 마지막 모델 답 (`PLANNER_RESPONSE`).
pub fn agy_last_answer(transcript: &Path) -> Option<String> {
    let text = read_tail(transcript)?;
    text.lines().rev().find_map(|line| {
        let entry: Value = serde_json::from_str(line).ok()?;
        (entry["type"] == "PLANNER_RESPONSE" && entry["source"] == "MODEL")
            .then(|| {
                entry["content"]
                    .as_str()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string()
            })
            .filter(|t| !t.is_empty())
            .map(|t| abbreviate(&t, FINAL_MESSAGE_LIMIT))
    })
}

/// 응답 끝 hook에 담겨 온 마지막 답변 (codex의 `last_assistant_message`). claude는 담아 보내지 않는다.
pub fn payload_final_message(payload: &Value) -> Option<String> {
    payload["last_assistant_message"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| abbreviate(text, FINAL_MESSAGE_LIMIT))
}

/// codex 실행 옵션으로 넣는 hook 설정 (`-c hooks.<이벤트>=[...]`). 개인 `~/.codex` 설정은 건드리지 않는다.
/// - codex는 hook 명령을 셸 문자열로 실행한다 (Windows는 PowerShell → `& '경로' '인자'` 꼴).
/// - FIT가 방금 만든 hook이라 신뢰 확인을 건너뛴다 (`--dangerously-bypass-hook-trust`, 이번 실행에만 적용).
pub fn codex_hook_args(
    fit_exe: &Path,
    url: &str,
    token: &str,
    worktree: &Path,
    project: Option<&str>,
    no_wait: bool,
) -> Vec<String> {
    let exe = fit_exe.to_string_lossy();
    let worktree = worktree.to_string_lossy();
    let hook = shell_command(&[&exe, "hook", url, token]);
    let mut guard_parts: Vec<&str> = vec![&exe, "guard", "--codex"];
    if no_wait {
        guard_parts.push(NO_WAIT_FLAG);
    }
    guard_parts.extend([worktree.as_ref(), url, token]);
    let guard = shell_command(&guard_parts);
    let handler = |command: &str, matcher: Option<&str>| {
        let matcher = matcher
            .map(|m| format!("matcher={},", toml_string(m)))
            .unwrap_or_default();
        format!(
            "[{{{matcher}hooks=[{{type=\"command\",command={},timeout={HOOK_TIMEOUT_SECS}}}]}}]",
            toml_string(command)
        )
    };
    let mut args = vec!["--dangerously-bypass-hook-trust".to_string()];
    for event in [
        "UserPromptSubmit",
        "PostToolUse",
        "PermissionRequest",
        "Stop",
    ] {
        args.push("-c".to_string());
        args.push(format!("hooks.{event}={}", handler(&hook, None)));
    }
    args.push("-c".to_string());
    args.push(format!(
        "hooks.PreToolUse={}",
        handler(&guard, Some(CODEX_GUARDED_TOOLS))
    ));
    if let Some(project) = project {
        // 프로젝트 기억 카드 요약 (claude와 같은 `additionalContext` 답). 실제 codex로는 아직 확인하지 않았다.
        let memory = shell_command(&[&exe, "memory", "context", "--project", project]);
        args.push("-c".to_string());
        args.push(format!("hooks.SessionStart={}", handler(&memory, None)));
    }
    args
}

/// codex에서 안전장치가 검사하는 도구 (`apply_patch`는 파일 수정, `Bash`는 셸 명령).
pub const CODEX_GUARDED_TOOLS: &str = "^(Bash|apply_patch)$";

/// 셸 하나로 실행할 명령 문자열. 모든 인자를 작은따옴표로 감싼다.
fn shell_command(parts: &[&str]) -> String {
    let quoted: Vec<String> = parts
        .iter()
        .map(|p| {
            if cfg!(windows) {
                format!("'{}'", p.replace('\'', "''"))
            } else {
                format!("'{}'", p.replace('\'', "'\\''"))
            }
        })
        .collect();
    let line = quoted.join(" ");
    if cfg!(windows) {
        format!("& {line}")
    } else {
        line
    }
}

/// TOML 기본 문자열 ("...").
fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// hook 주소(`<서버>/api/hooks/<세션ID>`)의 세션 ID. 안전장치 hook이 세션 권한 모드를 찾을 때 쓴다.
pub fn session_of_hook_url(url: &str) -> Option<&str> {
    url.rsplit_once("/api/hooks/")
        .map(|(_, id)| id.trim_end_matches('/'))
        .filter(|id| !id.is_empty() && !id.contains(['/', '\\', '?', '#']))
}

/// 안전장치가 검사하는 도구 (claude hook matcher).
pub const GUARDED_TOOLS: &str = "Write|Edit|MultiEdit|NotebookEdit|Read|Bash|Glob|Grep";

/// 안전장치가 막은 일을 FIT에 알릴 때 쓰는 hook 이름 (claude가 아니라 `fit guard`가 보낸다).
pub const GUARD_BLOCKED_EVENT: &str = "FitGuardBlocked";
/// 사람을 기다리지 않는 세션에서 사람 확인 명령·질문을 돌려보냈다고 FIT에 알릴 때 쓰는 hook 이름.
/// 막은 것이 아니라서 되풀이 막힘([`REPEATED_BLOCK_LIMIT`])으로 세지 않는다.
pub const GUARD_DEFERRED_EVENT: &str = "FitGuardDeferred";
/// 안전장치가 막은 도구 기록(`ToolExecuted::output`)의 머리글. 뒤에 막은 이유가 붙는다.
pub const BLOCKED_PREFIX: &str = "막힘 · ";
/// 한 지시(프롬프트 하나) 안에서 안전장치가 이만큼 막으면 `확인 필요`로 올린다.
pub const REPEATED_BLOCK_LIMIT: u32 = 3;
/// 되풀이해서 막혀 올린 `확인 필요`가 기다리는 것. 어떤 도구 호출과도 맞지 않아, 에이전트가 계속 다른 도구를 써도
/// `작업 중`으로 덮이지 않는다 (사람이 다음 지시를 보내거나 턴이 끝나면 풀린다).
pub const REPEATED_BLOCK_WAIT: &str = "fit:repeated-block";

fn guard_reason(payload: &Value) -> &str {
    payload["fit_reason"].as_str().unwrap_or("안전장치 규칙")
}

/// 막은 이유에서 앞머리(`FIT 안전장치: `)를 뗀 글 — 기록 줄은 이미 "막힘"이라고 말한다.
fn blocked_reason(payload: &Value) -> &str {
    let reason = guard_reason(payload);
    reason.strip_prefix(GUARD_PREFIX).unwrap_or(reason)
}

/// 안전장치가 에이전트에게 돌려주는 글의 앞머리.
const GUARD_PREFIX: &str = "FIT 안전장치: ";

/// hook JSON → 하네스 이벤트. 상태와 상관없는 hook이면 None.
pub fn map_hook(session_id: &str, payload: &Value, turn: u32) -> Option<AgentEvent> {
    let session_id = session_id.to_string();
    let timestamp = Utc::now();
    let tool = payload["tool_name"].as_str().unwrap_or("도구");
    let input = &payload["tool_input"];
    // 파일 경로는 세션 폴더(`cwd`) 기준으로 줄여 보인다.
    let brief = tool_brief(input, payload["cwd"].as_str());
    // 어떤 도구를 기다리는지 모르는 요청 (알림·오류)
    let needs = |reason: String| AgentEvent::NeedsUserInput {
        session_id: session_id.clone(),
        reason,
        attempt_count: 1,
        waiting_tool: None,
        timestamp,
    };
    // 이 도구 호출의 허락·답을 기다리는 요청
    let needs_for_tool = |reason: String| AgentEvent::NeedsUserInput {
        session_id: session_id.clone(),
        reason,
        attempt_count: 1,
        waiting_tool: Some(tool_call_key(tool, input)),
        timestamp,
    };
    // 도구 하나가 끝났다는 소식 (성공·실패·차단)
    let executed =
        |output: String, is_error: bool, test: Option<TestRun>| AgentEvent::ToolExecuted {
            session_id: session_id.clone(),
            tool_call_id: payload["tool_use_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            tool_name: tool.to_string(),
            output,
            is_error,
            duration_ms: 0,
            call_key: Some(tool_call_key(tool, input)),
            test,
            timestamp,
        };
    // 테스트 명령이었으면 그 결과: 출력에 실패가 보이면 실패, 종료 코드가 테스트 것이면 그대로,
    // 아니면(`| tail`로 가려짐) 출력에 통과 표시가 있을 때만 통과, 없으면 모름.
    let test_run = |exit_ok: bool| {
        let command = input["command"].as_str().filter(|_| tool == "Bash")?;
        let exit = guard::test_command(command)?;
        let output = format!(
            "{}\n{}",
            response_text(payload),
            payload["error"].as_str().unwrap_or_default()
        );
        let passed = if test_output_failed(&output) {
            Some(false)
        } else if exit == guard::TestExit::Counts {
            Some(exit_ok)
        } else {
            test_output_passed(&output).then_some(true)
        };
        Some(TestRun {
            command: brief.clone(),
            passed,
        })
    };
    match payload["hook_event_name"].as_str()? {
        "UserPromptSubmit" => Some(AgentEvent::TurnStarted {
            session_id: session_id.clone(),
            turn_index: turn,
            timestamp,
        }),
        "PreToolUse" if tool == "AskUserQuestion" => Some(needs_for_tool(format!(
            "질문: {}",
            question_text(input).unwrap_or("에이전트가 선택지를 물어봤어요")
        ))),
        GUARD_BLOCKED_EVENT => Some(executed(
            format!("{BLOCKED_PREFIX}{}", blocked_reason(payload)),
            true,
            None,
        )),
        GUARD_DEFERRED_EVENT => Some(AgentEvent::ToolDeferred {
            session_id: session_id.clone(),
            tool_name: tool.to_string(),
            detail: deferred_detail(tool, input),
            reason: guard_reason(payload).to_string(),
            timestamp,
        }),
        // 종료 코드가 0이어도(`cargo test | tail`) 출력에 실패가 보이면 테스트 실패로 본다.
        "PostToolUse" => {
            let test = test_run(true);
            let output = match test.as_ref().map(|t| t.passed) {
                Some(Some(false)) => with_status("테스트 실패", &brief),
                Some(None) => with_status("테스트 결과 모름", &brief),
                _ => brief.clone(),
            };
            let failed = test.as_ref().is_some_and(|t| t.passed == Some(false));
            Some(executed(output, failed, test))
        }
        // 사람이 끊은 테스트는 돌렸다고 치지 않는다.
        "PostToolUseFailure" => {
            let interrupted = payload["is_interrupt"].as_bool() == Some(true);
            let test = test_run(false).filter(|_| !interrupted);
            Some(executed(failure_brief(&brief, payload), true, test))
        }
        // 선택지 질문은 PreToolUse에서 질문 내용으로 이미 알렸다.
        "PermissionRequest" if tool == "AskUserQuestion" => None,
        "PermissionRequest" => Some(needs_for_tool(with_status(
            &format!("{tool} {APPROVAL_WAIT}"),
            &brief,
        ))),
        "Notification" => match payload["notification_type"].as_str().unwrap_or_default() {
            "permission_prompt" => Some(needs(with_status(
                APPROVAL_WAIT,
                payload["message"].as_str().unwrap_or("권한 요청"),
            ))),
            "elicitation_dialog" | "elicitation_url_dialog" => Some(needs(format!(
                "입력 요청: {}",
                payload["message"].as_str().unwrap_or("입력이 필요해요")
            ))),
            _ => None,
        },
        "Stop" => Some(AgentEvent::TurnCompleted {
            session_id: session_id.clone(),
            final_message: payload_final_message(payload)
                .or_else(|| {
                    payload["transcript_path"]
                        .as_str()
                        .and_then(|path| last_assistant_text(Path::new(path)))
                })
                .unwrap_or_else(|| NO_FINAL_MESSAGE.to_string()),
            turn_count: turn,
            timestamp,
        }),
        "StopFailure" => Some(needs(
            "응답 중 오류가 났어요. 터미널을 확인하세요.".to_string(),
        )),
        _ => None,
    }
}

fn question_text(input: &Value) -> Option<&str> {
    input["questions"][0]["question"]
        .as_str()
        .or_else(|| input["question"].as_str())
}

/// 돌려보낸 호출을 사람이 나중에 볼 글: 질문이면 질문, 명령이면 명령 전체(줄은 이어 붙임, 길면 줄임).
fn deferred_detail(tool: &str, input: &Value) -> String {
    if tool == "AskUserQuestion" {
        return question_text(input)
            .unwrap_or("에이전트가 선택지를 물어보려 했어요")
            .to_string();
    }
    match input["command"].as_str() {
        Some(command) => abbreviate(
            &command
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ⏎ "),
            DEFERRED_DETAIL_LIMIT,
        ),
        None => tool_brief(input, None),
    }
}

/// 미룬 명령 글 길이 상한.
const DEFERRED_DETAIL_LIMIT: usize = 400;

/// 허락을 기다리는 확인 필요의 이름 (`Bash 허락 대기 · 명령`).
pub const APPROVAL_WAIT: &str = "허락 대기";

/// `상태 · 내용` (내용이 없으면 상태만).
fn with_status(status: &str, text: &str) -> String {
    if text.is_empty() {
        status.to_string()
    } else {
        format!("{status}{TOOL_SEP}{text}")
    }
}

/// 도구 입력에서 사람이 알아볼 한 줄 (명령, 파일 경로, 검색 패턴·검색어 등).
/// - 경로는 `cwd`(세션 폴더) 안이면 그 기준 상대 경로로 줄인다. 밖이면 그대로.
/// - 검색(Glob·Grep)은 패턴을 먼저 보이고, 찾은 폴더가 세션 폴더가 아니면 괄호로 붙인다.
fn tool_brief(input: &Value, cwd: Option<&str>) -> String {
    let field = |key: &str| input[key].as_str().filter(|t| !t.trim().is_empty());
    let path = |key: &str| field(key).map(|p| relative_path(p, cwd));
    let text = if let Some(command) = field("command") {
        command.to_string()
    } else if let Some(file) = path("file_path").or_else(|| path("notebook_path")) {
        file
    } else if let Some(pattern) = field("pattern") {
        match path("path").filter(|p| p != ".") {
            Some(folder) => format!("{pattern} ({folder})"),
            None => pattern.to_string(),
        }
    } else {
        ["query", "url", "skill", "description", "prompt"]
            .iter()
            .find_map(|key| field(key).map(str::to_string))
            .or_else(|| path("path"))
            .unwrap_or_default()
    };
    abbreviate(text.lines().next().unwrap_or_default(), 160)
}

/// `cwd` 안의 절대 경로를 상대 경로로 (`/` 구분). 세션 폴더 자체는 `.`. 밖이거나 `cwd`를 모르면 그대로.
fn relative_path(path: &str, cwd: Option<&str>) -> String {
    let Some(cwd) = cwd.filter(|c| !c.trim().is_empty()) else {
        return path.to_string();
    };
    let target = Path::new(path);
    if !target.is_absolute() || !guard::is_within(target, Path::new(cwd)) {
        return path.to_string();
    }
    let root = guard::resolve(Path::new(cwd), ".");
    let rest: Vec<String> = guard::resolve(&root, path)
        .components()
        .skip(root.components().count())
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if rest.is_empty() {
        ".".to_string()
    } else {
        rest.join("/")
    }
}

/// 도구 결과 글 (claude `tool_response`의 `stdout`·`stderr`, agy는 `result` 글 그대로).
fn response_text(payload: &Value) -> String {
    match &payload["tool_response"] {
        Value::String(text) => text.clone(),
        Value::Object(fields) => ["stdout", "stderr", "output", "result"]
            .iter()
            .filter_map(|key| fields.get(*key).and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 테스트 출력에 실패가 보이는지. 흔한 테스트 도구의 실패 표시만 본다:
/// `FAILED`(cargo·pytest·unittest·gradle), 줄 앞 `FAIL`(go·jest·vitest), `1 failed`·`2 failing`(jest·pytest·mocha),
/// `Failed!`(dotnet), `BUILD FAILURE`(maven), `could not compile`(cargo 컴파일 오류),
/// `ℹ fail 1`·`# fail 1`·`not ok 1`(node 기본 테스트·TAP). `0 failed`·`fail 0`은 실패가 아니다.
pub fn test_output_failed(output: &str) -> bool {
    static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)\bFAILED\b|^\s*(?:--- )?FAIL\b|(?i:\b[1-9]\d* (?:failed|failing)\b)|Failed!|BUILD FAILURE|could not compile|^\s*(?:ℹ |# )?fail [1-9]|^\s*not ok \d",
        )
        .expect("테스트 실패 표시 정규식")
    });
    FAILURE.is_match(output)
}

/// 테스트 출력에 통과 표시가 보이는지 (실패 표시는 [`test_output_failed`]로 먼저 본다):
/// `test result: ok`(cargo), `5 passed`(pytest·jest·vitest), 줄 앞 `ok`(go·TAP), `ℹ pass 1`(node), `3 passing`(mocha),
/// `Passed!`(dotnet), `BUILD SUCCESS`(maven·gradle), 줄 앞 `OK`(unittest).
pub fn test_output_passed(output: &str) -> bool {
    static PASS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)test result: ok\b|\b[1-9]\d* (?:passed|passing)\b|^ok\s|^\s*(?:ℹ |# )?pass [1-9]|Passed!|BUILD SUCCESS|^OK(?:\s|$)",
        )
        .expect("테스트 통과 표시 정규식")
    });
    PASS.is_match(output)
}

/// 실패한 도구 한 줄: 왜 실패했는지(오류 첫 줄, 예: `Exit code 1`)를 앞에, 무엇을 하다가(`brief`)를 뒤에.
/// 명령이 길어 줄여도 실패 사유는 남는다.
fn failure_brief(brief: &str, payload: &Value) -> String {
    if payload["is_interrupt"].as_bool() == Some(true) {
        return with_status("중단됨", brief);
    }
    let error = payload["error"]
        .as_str()
        .and_then(|e| e.lines().find(|line| !line.trim().is_empty()))
        .map(|line| abbreviate(line.trim(), 160))
        .unwrap_or_else(|| "오류".to_string());
    with_status("실패", &with_status(&error, brief))
}

/// 도구 호출 하나를 가리키는 키: 도구 이름 + 입력값 해시.
/// 허락 요청(`PermissionRequest`)에는 호출 ID(`tool_use_id`)가 없어서, 같은 입력이면 같은 호출로 본다.
/// - 입력의 키 순서는 따지지 않는다. 한 FIT 실행 안에서만 비교한다(저장하지 않음).
/// - 선택지 질문(`AskUserQuestion`)은 한 번에 하나뿐이고 답한 뒤 입력이 달라질 수 있어 이름만 쓴다.
pub fn tool_call_key(tool: &str, input: &Value) -> String {
    if tool == "AskUserQuestion" {
        return tool.to_string();
    }
    let mut hasher = DefaultHasher::new();
    hash_value(input, &mut hasher);
    format!("{tool}#{:016x}", hasher.finish())
}

fn hash_value(value: &Value, state: &mut DefaultHasher) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            state.write_u8(b'{');
            for key in keys {
                key.hash(state);
                hash_value(&map[key], state);
            }
            state.write_u8(b'}');
        }
        Value::Array(items) => {
            state.write_u8(b'[');
            for item in items {
                hash_value(item, state);
            }
            state.write_u8(b']');
        }
        other => other.to_string().hash(state),
    }
}

/// 마지막 답변이 대화 기록에 써질 때까지 최대 `wait` 동안 기다린다.
pub fn wait_final_message(transcript: &Path, wait: Duration) -> Option<String> {
    let deadline = std::time::Instant::now() + wait;
    loop {
        if let Some(text) = last_assistant_text(transcript) {
            return Some(text);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 대화 기록(JSONL) 끝부분에서 **마지막 사용자 프롬프트 뒤의** 마지막 assistant 텍스트를 찾는다.
/// 프롬프트 뒤에 답변이 아직 없으면(기록이 덜 써졌으면) None.
pub fn last_assistant_text(transcript: &Path) -> Option<String> {
    let text = read_tail(transcript)?;
    for line in text.lines().rev() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let joined = message_text(&entry["message"]["content"]);
        match entry["type"].as_str() {
            Some("assistant") if !joined.trim().is_empty() => {
                return Some(abbreviate(joined.trim(), FINAL_MESSAGE_LIMIT));
            }
            // 사용자 프롬프트(도구 결과가 아닌 글)를 만나면 그 뒤에는 답변이 없는 것이다.
            Some("user") if !joined.trim().is_empty() => return None,
            _ => {}
        }
    }
    None
}

/// 메시지 내용에서 글(text)만 이어 붙인다. 도구 호출·도구 결과는 뺀다.
fn message_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| p["type"] == "text")
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `fit.exe hook <주소> <토큰>`: stdin의 hook JSON을 FIT 서버로 보낸다. 실패해도 조용히 넘어간다.
pub fn forward_hook(url: &str, token: &str, body: &[u8]) -> Result<(), String> {
    let mut stream = send_post(url, token, body)?;
    let mut status = [0u8; 12];
    stream.read_exact(&mut status).map_err(|e| e.to_string())?;
    if status.starts_with(b"HTTP/1.1 2") {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&status).into_owned())
    }
}

/// hook 주소로 JSON을 보내고 답(상태 코드, 본문)을 받는다. `fit memory propose`가 쓴다.
pub fn post_hook(url: &str, token: &str, body: &[u8]) -> Result<(u16, String), String> {
    let mut stream = send_post(url, token, body)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let unreadable = || "FIT 답을 읽지 못했습니다".to_string();
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(unreadable)?;
    // FIT의 답(JSON·글)은 늘 길이를 알려 주는 한 덩어리라 `Connection: close`로 끝까지 읽으면 된다.
    let status = String::from_utf8_lossy(&raw[..end])
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(unreadable)?;
    Ok((
        status,
        String::from_utf8_lossy(&raw[end + 4..]).into_owned(),
    ))
}

/// `http://<호스트>/<경로>`로 hook 토큰을 붙인 POST를 보낸다 (응답은 부르는 쪽이 읽는다).
fn send_post(url: &str, token: &str, body: &[u8]) -> Result<TcpStream, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or("http:// 주소만 지원합니다")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let addr: SocketAddr = host
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .next()
        .ok_or("주소를 찾지 못했습니다")?;
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .map_err(|e| e.to_string())?;
    let head = format!(
        "POST /{path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\n{TOKEN_HEADER}: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .map_err(|e| e.to_string())?;
    Ok(stream)
}

fn abbreviate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        let cut: String = text.chars().take(limit).collect();
        format!("{cut}…")
    }
}

fn new_token() -> String {
    // UUID v4 두 개(운영체제 난수 244비트). 같은 PC의 다른 프로그램·브라우저가 세션 상태를 바꾸지 못하게 한다.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
