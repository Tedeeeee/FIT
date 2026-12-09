//! CLI 구독 사용량: 상태 막대 오른쪽에 보이는 Claude·Codex·Antigravity의 5시간·주간 사용률과 리셋 시각.
//! - Codex: `codex app-server`를 잠깐 띄워 JSON-RPC `account/rateLimits/read`로 묻는다. 로그인은 codex가 처리하고 FIT는 토큰을 보지 않는다.
//! - Antigravity: `agy -p /usage --output-format json`을 실행한다. 로그인은 agy가 처리한다.
//!   1.1.11보다 낮은 agy는 이 조회에 할당량을 쓰므로 묻지 않는다.
//! - Claude: `~/.claude/.credentials.json`(또는 `CLAUDE_CONFIG_DIR`)의 로그인 토큰으로 `GET https://api.anthropic.com/api/oauth/usage`를 부른다.
//!   토큰은 이 요청 헤더에만 쓰고 저장·기록·갱신하지 않는다. 만료됐거나 401이면 1시간 동안 다시 묻지 않는다
//!   (claude를 한 번 실행하면 토큰이 새로 생긴다).
//! - 공식 문서에 없는 방법이라(Orca와 같은 방법) 응답 모양이 바뀌면 그 CLI만 "확인 못 함"으로 보인다.
//! - 결과는 기억해 두고 5분 안에는 다시 묻지 않는다. 새로고침(`?refresh=1`)도 15초 안에는 다시 묻지 않는다.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::config::CliConfigs;
use crate::harness::process::{KillableChild, WaitOutcome, drain_capped};

const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const MIN_REFETCH: Duration = Duration::from_secs(5 * 60);
const MIN_FORCED_REFETCH: Duration = Duration::from_secs(15);
const AUTH_BACKOFF: Duration = Duration::from_secs(60 * 60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);
const CODEX_INIT_TIMEOUT: Duration = Duration::from_secs(30);
const CODEX_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const AGY_TIMEOUT: Duration = Duration::from_secs(30);
const AGY_MIN_VERSION: (u32, u32, u32) = (1, 1, 11);
const SESSION_MINUTES: i64 = 300;
const WEEKLY_MINUTES: i64 = 10_080;
const MONTHLY_MINUTES: i64 = 43_200;

/// 상태 막대가 받는 전체 사용량
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    pub providers: Vec<ProviderUsage>,
}

/// CLI 하나의 사용량
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsage {
    /// `claude` · `codex` · `agy`
    pub id: String,
    pub name: String,
    pub status: UsageStatus,
    /// 확인 못 했을 때 그 이유 (사용자에게 보이는 한국어)
    pub message: Option<String>,
    pub groups: Vec<UsageGroup>,
    pub fetched_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageStatus {
    Ok,
    /// 로그인이 없거나 CLI가 없는 등 지금은 알 수 없음
    Unavailable,
    Error,
}

/// 한도 묶음. Claude·Codex는 하나, Antigravity는 agy가 주는 묶음(예: Gemini, Claude/GPT)마다 하나.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageGroup {
    pub name: String,
    pub windows: Vec<UsageWindow>,
}

/// 한도 창 하나 (5시간, 주간, 모델별 주간)
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageWindow {
    /// 화면에 보일 이름: `5h` · `주간` · `Fable 주간`
    pub label: String,
    /// 0~100
    pub used_percent: f64,
    /// 리셋 시각 (RFC 3339, UTC)
    pub resets_at: Option<String>,
}

impl UsageWindow {
    fn new(label: &str, used_percent: f64, resets_at: Option<DateTime<Utc>>) -> Self {
        Self {
            label: label.to_string(),
            used_percent: used_percent.clamp(0.0, 100.0),
            resets_at: resets_at.map(|t| t.to_rfc3339()),
        }
    }
}

// ================= 응답 해석 (순수 함수, 테스트 대상) =================

/// 리셋 시각: 숫자면 epoch(1e10보다 크면 밀리초, 아니면 초), 글자면 RFC 3339. 0이나 1970년은 "없음".
pub fn parse_reset_time(value: &Value) -> Option<DateTime<Utc>> {
    let parsed = match value {
        Value::Number(n) => {
            let n = n.as_f64()?;
            let millis = if n > 1e10 { n } else { n * 1000.0 };
            DateTime::from_timestamp_millis(millis as i64)
        }
        Value::String(s) if !s.trim().is_empty() => match s.trim().parse::<f64>() {
            Ok(n) => parse_reset_time(&json!(n)),
            Err(_) => DateTime::parse_from_rfc3339(s.trim())
                .ok()
                .map(|t| t.with_timezone(&Utc)),
        },
        _ => None,
    }?;
    (parsed.timestamp() > 0).then_some(parsed)
}

/// Claude 사용량 API 응답 → 5h·주간·(있으면) Fable 주간
pub fn parse_claude_usage(data: &Value) -> Option<UsageGroup> {
    let window = |raw: &Value, label: &str| -> Option<UsageWindow> {
        let used = raw
            .get("utilization")
            .and_then(Value::as_f64)
            .or_else(|| raw.get("used_percentage").and_then(Value::as_f64))?;
        let resets = raw.get("resets_at").and_then(parse_reset_time);
        Some(UsageWindow::new(label, used, resets))
    };
    let mut windows = Vec::new();
    if let Some(w) = data.get("five_hour").and_then(|v| window(v, "5h")) {
        windows.push(w);
    }
    if let Some(w) = data.get("seven_day").and_then(|v| window(v, "주간")) {
        windows.push(w);
    }
    let fable = data
        .get("limits")
        .and_then(Value::as_array)
        .and_then(|limits| {
            limits.iter().find(|l| {
                l.get("kind").and_then(Value::as_str) == Some("weekly_scoped")
                    && l.pointer("/scope/model/display_name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.trim().eq_ignore_ascii_case("fable"))
            })
        })
        .and_then(|l| {
            let used = l.get("percent").and_then(Value::as_f64)?;
            let resets = l.get("resets_at").and_then(parse_reset_time);
            Some(UsageWindow::new("Fable 주간", used, resets))
        })
        .or_else(|| {
            ["fable_weekly", "fable_seven_day", "seven_day_fable"]
                .iter()
                .find_map(|key| data.get(*key).and_then(|v| window(v, "Fable 주간")))
        });
    windows.extend(fable);
    (!windows.is_empty()).then(|| UsageGroup {
        name: "Claude".to_string(),
        windows,
    })
}

/// 한도 창 길이(분) → 화면 이름. 오래된 Codex는 길이가 1분씩 어긋나서 ±1분은 같은 창으로 본다.
fn window_label(minutes: i64) -> Option<String> {
    let near = |target: i64| (minutes - target).abs() <= 1;
    Some(match minutes {
        _ if near(SESSION_MINUTES) => "5h".to_string(),
        _ if near(WEEKLY_MINUTES) => "주간".to_string(),
        _ if near(MONTHLY_MINUTES) => "월간".to_string(),
        m if m > 0 && m % 1440 == 0 => format!("{}일", m / 1440),
        m if m > 0 && m % 60 == 0 => format!("{}h", m / 60),
        _ => return None,
    })
}

/// Codex `account/rateLimits/read` 결과 → 창 길이 순으로 (보통 5h·주간, 무료 요금제는 월간 하나).
/// 창 길이를 알면 그 길이로 이름을 붙이고, 모르면 primary를 5h, secondary를 주간으로 본다.
pub fn parse_codex_rate_limits(result: &Value) -> Option<UsageGroup> {
    let limits = result.get("rateLimits")?;
    let mut windows: Vec<(i64, UsageWindow)> = [("primary", "5h", 0), ("secondary", "주간", 1)]
        .into_iter()
        .filter_map(|(key, fallback, order)| {
            let raw = limits.get(key)?;
            let used = raw.get("usedPercent").and_then(Value::as_f64)?;
            let minutes = raw.get("windowDurationMins").and_then(Value::as_i64);
            let label = minutes
                .and_then(window_label)
                .unwrap_or_else(|| fallback.to_string());
            let resets = raw.get("resetsAt").and_then(parse_reset_time);
            Some((
                minutes.unwrap_or(order),
                UsageWindow::new(&label, used, resets),
            ))
        })
        .collect();
    windows.sort_by_key(|(minutes, _)| *minutes);
    (!windows.is_empty()).then(|| UsageGroup {
        name: "Codex".to_string(),
        windows: windows.into_iter().map(|(_, w)| w).collect(),
    })
}

/// `agy -p /usage --output-format json` 출력 → agy가 주는 묶음마다 5h·주간 (같은 창이 여럿이면 가장 많이 쓴 것).
/// 출력 앞뒤에 로그가 섞여도 `{`로 시작하는 줄 중 사용량 응답을 찾는다.
pub fn parse_agy_usage(stdout: &str) -> Option<Vec<UsageGroup>> {
    let envelope = stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .chain(serde_json::from_str::<Value>(stdout.trim()).ok())
        .find(|v| {
            v.get("status").and_then(Value::as_str) == Some("SUCCESS")
                && v.pointer("/command/name").and_then(Value::as_str) == Some("usage")
        })?;
    let groups = envelope.pointer("/command/data/groups")?.as_array()?;
    let mut parsed = Vec::new();
    for group in groups {
        let Some(name) = group.get("name").and_then(Value::as_str) else {
            continue;
        };
        let buckets = group.get("buckets").and_then(Value::as_array);
        let mut session: Option<UsageWindow> = None;
        let mut weekly: Option<UsageWindow> = None;
        for bucket in buckets.into_iter().flatten() {
            if bucket.get("disabled").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(fraction) = bucket.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let used = ((1.0 - fraction) * 100.0).round();
            let resets = bucket.get("reset_time").and_then(parse_reset_time);
            let slot = match bucket.get("window").and_then(Value::as_str) {
                Some("5h") => (&mut session, "5h"),
                Some("weekly") => (&mut weekly, "주간"),
                _ => continue,
            };
            if slot.0.as_ref().is_none_or(|w| used > w.used_percent) {
                *slot.0 = Some(UsageWindow::new(slot.1, used, resets));
            }
        }
        let windows: Vec<UsageWindow> = session.into_iter().chain(weekly).collect();
        if !windows.is_empty() {
            parsed.push(UsageGroup {
                name: name.to_string(),
                windows,
            });
        }
    }
    (!parsed.is_empty() || groups.is_empty()).then_some(parsed)
}

/// `agy --version` 출력에서 버전 (예: `1.5.14`)
pub fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .find_map(|word| {
            let mut parts = word.split('.').map(|p| p.parse::<u32>().ok());
            match (parts.next(), parts.next(), parts.next()) {
                (Some(Some(a)), Some(Some(b)), Some(Some(c))) => Some((a, b, c)),
                _ => None,
            }
        })
}

/// Claude 로그인 파일에서 토큰과 만료 시각(epoch 밀리초)
pub fn claude_token(credentials: &Value) -> Option<(String, Option<i64>)> {
    let oauth = credentials.get("claudeAiOauth")?;
    let token = oauth.get("accessToken")?.as_str()?.trim();
    if token.is_empty() {
        return None;
    }
    Some((
        token.to_string(),
        oauth.get("expiresAt").and_then(Value::as_i64),
    ))
}

// ================= 실제로 묻기 (파일·네트워크·프로세스) =================

struct Fetched {
    status: UsageStatus,
    message: Option<String>,
    groups: Vec<UsageGroup>,
    /// 로그인 문제라 한동안 다시 묻지 않을지
    auth_problem: bool,
}

impl Fetched {
    fn ok(groups: Vec<UsageGroup>) -> Self {
        Self {
            status: UsageStatus::Ok,
            message: None,
            groups,
            auth_problem: false,
        }
    }
    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: UsageStatus::Unavailable,
            message: Some(message.into()),
            groups: Vec::new(),
            auth_problem: false,
        }
    }
    fn error(message: impl Into<String>) -> Self {
        Self {
            status: UsageStatus::Error,
            message: Some(message.into()),
            groups: Vec::new(),
            auth_problem: false,
        }
    }
    fn auth(message: impl Into<String>) -> Self {
        Self {
            auth_problem: true,
            ..Self::unavailable(message)
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn fetch_claude() -> Fetched {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".claude")));
    let Some(path) = dir.map(|d| d.join(".credentials.json")) else {
        return Fetched::unavailable("홈 폴더를 찾지 못했어요");
    };
    let Some((token, expires_at)) = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .as_ref()
        .and_then(claude_token)
    else {
        return Fetched::unavailable("claude 로그인이 없어요");
    };
    if expires_at.is_some_and(|ms| ms <= Utc::now().timestamp_millis()) {
        return Fetched::auth("claude를 한 번 실행하면 다시 보여요 (로그인 토큰 만료)");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let response = agent
        .get(CLAUDE_USAGE_URL)
        .header("Authorization", &format!("Bearer {token}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", concat!("fit/", env!("CARGO_PKG_VERSION")))
        .call();
    let mut response = match response {
        Ok(r) => r,
        Err(e) => return Fetched::error(format!("Claude 사용량을 묻지 못했어요: {e}")),
    };
    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return Fetched::auth("claude를 한 번 실행하면 다시 보여요 (로그인 확인 필요)");
    }
    if status != 200 {
        return Fetched::error(format!("Claude 사용량 응답이 {status}이에요"));
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    match serde_json::from_str::<Value>(&body)
        .ok()
        .as_ref()
        .and_then(parse_claude_usage)
    {
        Some(group) => Fetched::ok(vec![group]),
        None => Fetched::error("Claude 사용량 응답 모양을 알아보지 못했어요"),
    }
}

fn fetch_codex(executable: &str) -> Fetched {
    let codex_home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".codex")));
    if !codex_home.is_some_and(|h| h.join("auth.json").is_file()) {
        return Fetched::unavailable("codex 로그인이 없어요");
    }
    let mut command = Command::new(executable);
    command
        .args([
            "-c",
            "approval_policy=never",
            "-c",
            "features.plugins=false",
            "app-server",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match KillableChild::spawn(&mut command) {
        Ok(child) => child,
        Err(e) => return Fetched::unavailable(format!("codex를 실행하지 못했어요: {e}")),
    };
    let result = codex_rpc(&mut child);
    child.kill_tree();
    match result {
        Ok(result) => match parse_codex_rate_limits(&result) {
            Some(group) => Fetched::ok(vec![group]),
            None => Fetched::unavailable(
                "Codex가 사용량을 알려 주지 않았어요 (API 키 로그인일 수 있어요)",
            ),
        },
        Err(message) => Fetched::error(message),
    }
}

/// 줄 단위 JSON-RPC: initialize → initialized → account/rateLimits/read
fn codex_rpc(child: &mut KillableChild) -> Result<Value, String> {
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .ok_or("codex 출력을 잡지 못했어요")?;
    let mut stdin = child
        .child_mut()
        .stdin
        .take()
        .ok_or("codex 입력을 잡지 못했어요")?;
    let (lines_tx, lines) = mpsc::channel::<String>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut send = |message: Value| -> Result<(), String> {
        writeln!(stdin, "{message}")
            .and_then(|_| stdin.flush())
            .map_err(|e| format!("codex에 말을 걸지 못했어요: {e}"))
    };
    let wait_for = |id: i64, timeout: Duration| -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = lines
                .recv_timeout(left)
                .map_err(|_| "codex가 제때 답하지 않았어요".to_string())?;
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("id").and_then(Value::as_i64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("알 수 없는 오류");
                return Err(format!("codex 오류: {text}"));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    };
    send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"clientInfo": {"name": "fit", "version": env!("CARGO_PKG_VERSION")}}}))?;
    wait_for(1, CODEX_INIT_TIMEOUT)?;
    send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}))?;
    send(json!({"jsonrpc": "2.0", "id": 2, "method": "account/rateLimits/read", "params": {}}))?;
    wait_for(2, CODEX_RPC_TIMEOUT)
}

fn fetch_agy(executable: &str) -> Fetched {
    let version = run_capture(executable, &["--version"], Duration::from_secs(10));
    let version = match version {
        Ok(out) => parse_version(&out),
        Err(e) => return Fetched::unavailable(format!("agy를 실행하지 못했어요: {e}")),
    };
    match version {
        Some(v) if v >= AGY_MIN_VERSION => {}
        Some((a, b, c)) => {
            return Fetched::unavailable(format!(
                "agy {a}.{b}.{c}은 사용량 조회에 할당량을 써서 묻지 않아요 (1.1.11 이상 필요)"
            ));
        }
        None => return Fetched::unavailable("agy 버전을 알아보지 못했어요"),
    }
    let args = [
        "-p",
        "/usage",
        "--output-format",
        "json",
        "--print-timeout",
        "20s",
    ];
    match run_capture(executable, &args, AGY_TIMEOUT) {
        Ok(out) => match parse_agy_usage(&out) {
            Some(groups) => Fetched::ok(groups),
            None => {
                Fetched::unavailable("agy 사용량을 알아보지 못했어요 (로그인이 필요할 수 있어요)")
            }
        },
        Err(e) => Fetched::error(format!("agy 사용량을 묻지 못했어요: {e}")),
    }
}

/// 명령을 실행해 표준 출력을 받는다. 시간 안에 안 끝나면 프로세스 트리째 끝낸다.
fn run_capture(executable: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = KillableChild::spawn(&mut command).map_err(|e| e.to_string())?;
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .ok_or("출력을 잡지 못했어요")?;
    let reader = drain_capped(stdout, 512 * 1024);
    let outcome = child
        .wait_until(Instant::now() + timeout, &|| false)
        .map_err(|e| e.to_string())?;
    let (text, _) = reader
        .join()
        .map_err(|_| "출력을 읽지 못했어요".to_string())?;
    match outcome {
        WaitOutcome::Exited(_) => Ok(text),
        _ => Err("제한 시간 안에 끝나지 않았어요".to_string()),
    }
}

// ================= 기억해 두기 + 웹 길 =================

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Claude,
    Codex,
    Agy,
}

impl Provider {
    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude",
            Self::Codex => "Codex",
            Self::Agy => "Antigravity",
        }
    }
}

struct Slot {
    provider: Provider,
    executable: String,
    last: Option<(Instant, ProviderUsage)>,
    /// 로그인 문제로 이때까지는 다시 묻지 않는다
    quiet_until: Option<Instant>,
}

/// CLI 사용량을 묻고 기억해 두는 곳. 같은 CLI를 동시에 두 번 묻지 않게 하나의 잠금으로 묶는다.
pub struct UsageService {
    slots: Mutex<Vec<Slot>>,
}

impl UsageService {
    pub fn from_config(cli: &CliConfigs) -> Arc<Self> {
        let slot = |provider, executable: &str| Slot {
            provider,
            executable: executable.to_string(),
            last: None,
            quiet_until: None,
        };
        Arc::new(Self {
            slots: Mutex::new(vec![
                slot(Provider::Agy, &cli.agy.executable),
                slot(Provider::Claude, &cli.claude.executable),
                slot(Provider::Codex, &cli.codex.executable),
            ]),
        })
    }

    /// 오래된 것만 다시 묻고(세 CLI를 동시에), 모아서 돌려준다. 시간이 걸리므로 비동기 쪽에서는 별도 스레드로 부른다.
    pub fn report(&self, force: bool) -> UsageReport {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let min_age = if force {
            MIN_FORCED_REFETCH
        } else {
            MIN_REFETCH
        };
        thread::scope(|scope| {
            for slot in slots.iter_mut() {
                let fresh = slot
                    .last
                    .as_ref()
                    .is_some_and(|(at, _)| now.duration_since(*at) < min_age);
                let quiet = !force && slot.quiet_until.is_some_and(|until| now < until);
                if fresh || (quiet && slot.last.is_some()) {
                    continue;
                }
                scope.spawn(move || {
                    let fetched = match slot.provider {
                        Provider::Claude => fetch_claude(),
                        Provider::Codex => fetch_codex(&slot.executable),
                        Provider::Agy => fetch_agy(&slot.executable),
                    };
                    slot.quiet_until = fetched.auth_problem.then(|| Instant::now() + AUTH_BACKOFF);
                    // 이번에 못 알아냈으면 지난번 숫자는 남기고 상태 문구만 바꾼다.
                    let groups = match (&fetched.status, &slot.last) {
                        (UsageStatus::Ok, _) | (_, None) => fetched.groups,
                        (_, Some((_, previous))) => previous.groups.clone(),
                    };
                    let usage = ProviderUsage {
                        id: slot.provider.id().to_string(),
                        name: slot.provider.name().to_string(),
                        status: fetched.status,
                        message: fetched.message,
                        groups,
                        fetched_at: Some(Utc::now().to_rfc3339()),
                    };
                    slot.last = Some((Instant::now(), usage));
                });
            }
        });
        UsageReport {
            providers: slots
                .iter()
                .filter_map(|slot| slot.last.as_ref().map(|(_, usage)| usage.clone()))
                .collect(),
        }
    }
}

#[derive(Deserialize)]
struct UsageQuery {
    refresh: Option<String>,
}

/// `GET /api/usage` (`?refresh=1`이면 새로 묻기)
pub fn router(service: Arc<UsageService>) -> Router {
    Router::new()
        .route("/api/usage", get(usage_report))
        .with_state(service)
}

async fn usage_report(
    State(service): State<Arc<UsageService>>,
    Query(query): Query<UsageQuery>,
) -> Json<UsageReport> {
    let force = query
        .refresh
        .as_deref()
        .is_some_and(|v| v == "1" || v == "true");
    let report = tokio::task::spawn_blocking(move || service.report(force))
        .await
        .unwrap_or(UsageReport {
            providers: Vec::new(),
        });
    Json(report)
}
