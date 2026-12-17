//! FIT 관제실 실행 파일: 설정을 읽고 어댑터를 조립해 로컬 관제실 서버를 띄우고, 기본으로 FIT 창에 화면을 연다.
//! 사용법: fit [--config <fit.toml 경로>] [--port <포트>] [--server]
//! - 기본: 데스크톱 창 모드. 서버는 뒤에서 돌고, 창을 닫으면 트레이로 숨는다 (트레이 메뉴 `완전 종료`로 끝남, ADR-0013).
//! - `--server`: 창 없이 서버만 띄운다 (브라우저로 `http://127.0.0.1:<포트>` 접속, Ctrl+C로 종료).
//! - 같은 데이터 폴더로 FIT가 이미 떠 있으면 새로 띄우지 않는다: 창 모드는 떠 있는 창을 보여 주고 끝나고,
//!   `--server`는 오류로 끝난다 (`fit::instance`).
//! - `fit hook <주소> <토큰>`: FIT가 띄운 claude의 hook이 부르는 내부 명령. stdin의 hook JSON을 FIT로 보낸다.
//!   아무것도 출력하지 않고 항상 정상 종료한다 (출력이 claude 대화에 끼어들지 않게).
//! - `fit memory read|search|context …`: 프로젝트 기억 카드를 읽기만 하는 명령 (에이전트·세션 시작 hook이 부른다).
//!   `fit memory propose …`: 에이전트가 카드를 제안한다 (FIT 세션 안에서만, 사람이 승인해야 카드가 된다).

mod desktop;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use axum::Router;
use fit::control::config::FitConfig;
use fit::control::terminal::TerminalRegistry;
use fit::control::web;
use fit::control::worktree_service::WorktreeService;
use fit::harness::log::JsonlEventLogger;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

/// 합쳐진 작업 폴더를 자동 정리하는 간격.
const CLEANUP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

const USAGE: &str = "사용법: fit [--config <fit.toml 경로>] [--port <포트>] [--server]";

struct Args {
    config: Option<PathBuf>,
    port: Option<u16>,
    /// 창 없이 서버만 띄운다
    server_only: bool,
    /// 콘솔 창 없이 다시 띄운 실행이다 (내부용, `relaunch_without_console`).
    detached: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        config: None,
        port: None,
        server_only: false,
        detached: false,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--config" => {
                args.config = Some(
                    iter.next()
                        .ok_or("--config 뒤에 경로가 필요합니다.")?
                        .into(),
                )
            }
            "--port" => {
                let value = iter.next().ok_or("--port 뒤에 포트 번호가 필요합니다.")?;
                args.port = Some(
                    value
                        .parse()
                        .map_err(|_| format!("올바른 포트 번호가 아닙니다: {value}"))?,
                );
            }
            "--server" => args.server_only = true,
            DETACHED_FLAG => args.detached = true,
            "-h" | "--help" => return Err(USAGE.to_string()),
            other => return Err(format!("알 수 없는 인자입니다: {other}")),
        }
    }
    Ok(args)
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some("hook") {
        run_hook(&raw[1..]);
        return ExitCode::SUCCESS;
    }
    if raw.first().map(String::as_str) == Some("agy-hook") {
        run_agy_hook(&raw[1..]);
        return ExitCode::SUCCESS;
    }
    if raw.first().map(String::as_str) == Some("guard") {
        run_guard(&raw[1..]);
        return ExitCode::SUCCESS;
    }
    if raw.first().map(String::as_str) == Some("memory") {
        return run_memory(&raw[1..]);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    #[cfg(windows)]
    if !args.server_only && !args.detached && relaunch_without_console() {
        return Ok(());
    }
    // 같은 데이터 폴더의 FIT는 하나만 (두 FIT가 같은 세션 기록을 쓰지 않게). 데이터 폴더를 모르면 막지 않는다.
    let instance = match fit::control::config::fit_data_dir()
        .map(|dir| fit::instance::acquire(&dir))
    {
        Ok(fit::instance::Instance::First(guard)) => Some(guard),
        Ok(fit::instance::Instance::Running(running)) => {
            if args.server_only {
                return Err(
                    "같은 데이터 폴더로 FIT가 이미 떠 있어요. 그 FIT를 완전 종료한 뒤에 다시 하세요."
                        .to_string(),
                );
            }
            running.ask_to_show();
            tracing::info!("FIT가 이미 떠 있어 그 창을 보여 줬어요.");
            return Ok(());
        }
        Err(_) => None,
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("비동기 런타임을 만들지 못했습니다: {e}"))?;
    let (app, listener, terminals) = runtime.block_on(prepare(&args))?;
    let address = listener
        .local_addr()
        .map_err(|e| format!("서버 주소를 확인하지 못했습니다: {e}"))?;
    let url = format!("http://{address}");
    tracing::info!("FIT 관제실: {url}");

    if args.server_only {
        let served = runtime.block_on(serve(listener, app, async {
            let _ = tokio::signal::ctrl_c().await;
        }));
        drop(instance);
        return served;
    }
    runtime.spawn(async move {
        if let Err(e) = serve(listener, app, std::future::pending()).await {
            tracing::error!("{e}");
        }
    });
    desktop::run(&url, instance, move || terminals.alive_count())
}

/// 콘솔 창 없이 다시 띄운 실행에 붙이는 내부 인자.
const DETACHED_FLAG: &str = "--detached";

/// 탐색기·바로가기로 켜면 FIT 혼자 쓰는 콘솔 창(로그)이 함께 뜬다 (fit.exe는 hook 명령 때문에 콘솔 프로그램이다).
/// 창을 트레이로 숨겨도 그 콘솔 창이 작업 표시줄에 남고, 그 창을 닫으면 FIT와 모든 CLI가 끝난다 (ADR-0013).
/// 그래서 창 모드에서 콘솔을 FIT 혼자 쓰면, 창 없는 콘솔(`CREATE_NO_WINDOW`)로 자신을 다시 띄우고 이 실행은 끝낸다.
/// - 창 없는 콘솔이라도 콘솔은 있어서, FIT가 띄우는 git 같은 콘솔 프로그램이 새 창을 띄우지 않는다.
/// - 터미널에서 켰으면(`cargo run` 등, 콘솔을 다른 프로세스와 같이 씀) 그대로 둔다 — 로그가 그 터미널에 보인다.
/// - 다시 띄웠으면 true (이 실행은 바로 끝낸다). 다시 띄우지 못하면 false (예전처럼 콘솔과 함께 뜬다).
#[cfg(windows)]
fn relaunch_without_console() -> bool {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use windows_sys::Win32::System::Console::GetConsoleProcessList;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut attached = [0u32; 2];
    let count = unsafe { GetConsoleProcessList(attached.as_mut_ptr(), attached.len() as u32) };
    if count != 1 {
        return false;
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    Command::new(exe)
        .args(std::env::args_os().skip(1))
        .arg(DETACHED_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .inspect_err(|e| tracing::warn!("콘솔 창 없이 다시 띄우지 못했어요: {e}"))
        .is_ok()
}

/// 설정을 읽고 어댑터를 조립해 라우터를 만들고, 서버 포트를 연다.
/// 창 모드에서 설정한 포트가 이미 쓰이고 있으면 빈 포트로 대신 연다 (창은 그 주소를 연다).
/// `fit hook <주소> <토큰>`: 실패해도 claude를 방해하지 않도록 조용히 끝난다.
fn run_hook(args: &[String]) {
    use std::io::Read;
    let (Some(url), Some(token)) = (args.first(), args.get(1)) else {
        return;
    };
    let mut body = Vec::new();
    if std::io::stdin().read_to_end(&mut body).is_ok() {
        let _ = fit::control::hooks::forward_hook(url, token, &body);
    }
}

/// Antigravity(`agy`) hook: `<작업 폴더> <hook 주소> <토큰>`. stdin의 agy hook 입력을 읽어
/// - 도구 사용 직전(PreToolUse)이면 안전장치로 판단해 agy에 답한다: 막음 → `deny`, 사람 확인 → `force_ask`
///   (agy가 터미널에서 묻고 FIT는 "확인 필요"), 그 밖 → `allow`. agy가 따로 묻지 않게 FIT가 모두 정한다.
/// - 그 밖의 hook은 `{}`로 답하고, FIT에 필요한 것만 claude 모양으로 바꿔 보낸다.
/// - 입력을 못 읽으면 `{}` (agy는 hook 오류면 그냥 진행한다).
fn run_agy_hook(args: &[String]) {
    use fit::control::guard::{GuardDecision, no_wait_reply};
    use fit::control::hooks::{
        AGY_ENV_NO_WAIT, AGY_ENV_PROJECT, AGY_ENV_TOKEN, AGY_ENV_URL, AGY_ENV_WORKSPACE,
        GUARD_BLOCKED_EVENT, GUARD_DEFERRED_EVENT, agy_to_claude, forward_hook,
    };
    use std::io::Read;
    let mut body = Vec::new();
    let payload = std::io::stdin()
        .read_to_end(&mut body)
        .ok()
        .and_then(|_| serde_json::from_slice::<serde_json::Value>(&body).ok());
    // 세션 정보는 인자 또는 FIT가 agy에 넣은 환경값. 둘 다 없으면 FIT가 띄운 agy가 아니다.
    let from_env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    // 새 대화 시작: 프로젝트 기억 카드 요약을 넣는다 (카드가 없으면 `{}`).
    if payload
        .as_ref()
        .is_some_and(|p| p["hookEventName"] == "SessionStart")
    {
        let reply = from_env(AGY_ENV_PROJECT)
            .zip(fit::control::config::fit_data_dir().ok())
            .map(|(project, data)| {
                let store = fit::control::memory::MemoryStore::new(data.join("memory"));
                fit::control::memory::session_start_reply(&store, &project, &fit_exe_path(), true)
            });
        println!("{}", reply.as_deref().unwrap_or("{}"));
        return;
    }
    let (Some(worktree), Some(url), Some(token)) = (
        args.first()
            .cloned()
            .or_else(|| from_env(AGY_ENV_WORKSPACE)),
        args.get(1).cloned().or_else(|| from_env(AGY_ENV_URL)),
        args.get(2).cloned().or_else(|| from_env(AGY_ENV_TOKEN)),
    ) else {
        println!("{{}}");
        return;
    };
    let Some(mut claude) = payload.as_ref().and_then(agy_to_claude) else {
        println!("{{}}");
        return;
    };
    let forward = |payload: &serde_json::Value| {
        let _ = forward_hook(&url, &token, payload.to_string().as_bytes());
    };
    if claude["hook_event_name"] != "PreToolUse" {
        println!("{{}}");
        forward(&claude);
        return;
    }
    let reply = |decision: &str, reason: &str| {
        println!(
            "{}",
            serde_json::json!({ "decision": decision, "reason": reason })
        );
    };
    let worktree_path = std::path::Path::new(&worktree);
    match fit::control::guard::decide(
        &claude,
        worktree_path,
        &project_allow_rules(worktree_path),
        session_permission_mode(&url),
    ) {
        // agy 터미널 sandbox는 localhost를 막아 `fit memory propose`가 FIT에 닿지 못한다
        // (`BypassSandbox`는 agy가 사람에게 따로 물어서 쓰지 않는다). sandbox 밖인 이 hook이 제안을 대신 보내고,
        // 명령은 그 결과만 보여 주는 `fit memory propose --reply …`로 바꾼다 (agy hook의 `overwrite`).
        GuardDecision::Pass | GuardDecision::Allow => match claude["tool_input"]["command"]
            .as_str()
            .and_then(|c| fit::control::guard::fit_memory_propose_args(c).map(|a| (c, a)))
            .filter(|(_, args)| args.first().map(String::as_str) != Some("--reply"))
        {
            Some((command, args)) => {
                use fit::control::memory::{HookAddress, propose_command, reply_command};
                let hook = HookAddress {
                    url: url.clone(),
                    token: token.clone(),
                };
                let out = propose_command(&args, Some(&hook));
                let replaced =
                    reply_command(&out, &fit_exe_path(), command.trim_start().starts_with('&'));
                println!(
                    "{}",
                    serde_json::json!({ "decision": "allow", "reason": "", "overwrite": { "CommandLine": replaced } })
                );
            }
            None => reply("allow", ""),
        },
        GuardDecision::Block(reason) => {
            reply("deny", &reason);
            claude["hook_event_name"] = GUARD_BLOCKED_EVENT.into();
            claude["fit_reason"] = reason.into();
            forward(&claude);
        }
        // 사람을 기다리지 않는 세션(오케스트레이션 작업자·검토 담당): 묻지 않고 돌려보내고 미룬 명령으로 남긴다.
        GuardDecision::Ask(reason) if from_env(AGY_ENV_NO_WAIT).is_some() => {
            reply("deny", &no_wait_reply(&reason));
            claude["hook_event_name"] = GUARD_DEFERRED_EVENT.into();
            claude["fit_reason"] = reason.into();
            forward(&claude);
        }
        GuardDecision::Ask(reason) => {
            reply("force_ask", &reason);
            claude["hook_event_name"] = "PermissionRequest".into();
            forward(&claude);
        }
    }
}

/// 이 hook 주소(`…/api/hooks/<세션ID>`)의 세션 권한 모드 (`<FIT 데이터>\sessions\<세션ID>.json`, ADR-0012).
/// hook은 도구 호출마다 새로 읽어서, 사람이 모드를 바꾸면 돌고 있는 세션에도 바로 적용된다. 모르면 기본 모드.
fn session_permission_mode(hook_url: &str) -> fit::control::guard::PermissionMode {
    use fit::control::session_store::{SESSIONS_DIR, saved_permission_mode};
    let Some(session) = fit::control::hooks::session_of_hook_url(hook_url) else {
        return Default::default();
    };
    fit::control::config::fit_data_dir()
        .map(|data| saved_permission_mode(&data.join(SESSIONS_DIR), session))
        .unwrap_or_default()
}

/// 작업 폴더가 속한 프로젝트에서 사람이 허락한 명령 (`<FIT 데이터>\projects.json`, ADR-0011).
/// hook은 명령마다 새로 읽어서, 사람이 목록을 바꾸면 돌고 있는 세션에도 바로 적용된다.
fn project_allow_rules(worktree: &std::path::Path) -> Vec<String> {
    fit::control::config::fit_data_dir()
        .map(|data| fit::control::projects::allowed_commands(&data, worktree))
        .unwrap_or_default()
}

/// `fit memory …`: 프로젝트 기억 카드 읽기·제안 ([`fit::control::memory::memory_command`]).
/// 세션 시작 hook(`context`)은 무엇이 잘못돼도 조용히 정상 종료한다.
fn run_memory(args: &[String]) -> ExitCode {
    use std::io::Write;
    let command = args.first().map(String::as_str);
    let data_dir = match fit::control::config::fit_data_dir() {
        Ok(dir) => dir,
        Err(_) if command == Some("context") => return ExitCode::SUCCESS,
        // 제안은 FIT 서버로 보내기만 해서 데이터 폴더가 필요 없다.
        Err(_) if command == Some("propose") => PathBuf::new(),
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let exe = fit_exe_path();
    // FIT가 띄운 세션이면 그 세션 주소 (`fit memory propose`가 제안을 보낸다).
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    let hook = env(fit::control::hooks::AGY_ENV_URL)
        .zip(env(fit::control::hooks::AGY_ENV_TOKEN))
        .map(|(url, token)| fit::control::memory::HookAddress { url, token });
    let out = fit::control::memory::memory_command(args, &data_dir, &cwd, &exe, hook.as_ref());
    print!("{}", out.stdout);
    eprint!("{}", out.stderr);
    let _ = std::io::stdout().flush();
    ExitCode::from(out.code)
}

/// 지금 실행 중인 `fit.exe` 경로 (모르면 `fit`).
fn fit_exe_path() -> PathBuf {
    std::env::current_exe()
        .map(|p| dunce::simplified(&p).to_path_buf())
        .unwrap_or_else(|_| PathBuf::from("fit"))
}

/// claude PreToolUse hook: 안전장치 규칙에 걸리면 거절 JSON을 stdout에 쓰고 FIT에 알린다.
/// 인자: `[--codex] [--no-wait] <작업 폴더> [<hook 주소> <토큰>]`. 입력을 못 읽으면 막지 않는다(아무것도 안 씀).
/// - `--no-wait`(사람을 기다리지 않는 세션): 사람 확인 명령·선택지 질문·claude의 허락 요청을 돌려보내고
///   FIT에 "미룬 명령"으로 알린다 (되풀이 막힘으로 세지 않는다).
fn run_guard(args: &[String]) {
    use fit::control::guard::{
        ALLOW_REASON, GuardDecision, NO_WAIT_QUESTION, PermissionMode, is_edit_tool, no_wait_reply,
    };
    use fit::control::hooks::{GUARD_BLOCKED_EVENT, GUARD_DEFERRED_EVENT, NO_WAIT_FLAG};
    use std::io::Read;
    // codex는 PreToolUse의 "ask"를 받지 않아, 사람 확인이 필요하면 거절하고 사람에게 물어보라고 한다.
    let (mut codex, mut no_wait, mut args) = (false, false, args);
    while let Some(flag) = args.first().map(String::as_str) {
        match flag {
            "--codex" => codex = true,
            NO_WAIT_FLAG => no_wait = true,
            _ => break,
        }
        args = &args[1..];
    }
    let Some(worktree) = args.first() else {
        return;
    };
    let mut body = Vec::new();
    if std::io::stdin().read_to_end(&mut body).is_err() {
        return;
    }
    let Ok(mut payload) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return;
    };
    let tell_fit = |payload: &mut serde_json::Value, event: &str, reason: &str| {
        if let (Some(url), Some(token)) = (args.get(1), args.get(2)) {
            payload["hook_event_name"] = event.into();
            payload["fit_reason"] = reason.into();
            let _ = fit::control::hooks::forward_hook(url, token, payload.to_string().as_bytes());
        }
    };
    let mode = args
        .get(1)
        .map(|url| session_permission_mode(url))
        .unwrap_or_default();
    if payload["hook_event_name"] == "PermissionRequest" {
        // claude가 스스로 허락을 물었다 (안전장치가 끼어들지 않는 도구 등, 안전장치의 사람 확인과 별개).
        // 막을 것은 거절, 전체 액세스면 FIT가 허락, 사람을 기다리지 않는 세션이면 거절하고 미룬 명령으로 남기고,
        // 아니면 FIT에 알리기만 한다 (사람이 터미널에서 답하고 FIT는 "확인 필요").
        let reply = |decision: serde_json::Value| {
            println!(
                "{}",
                serde_json::json!({
                    "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision }
                })
            );
        };
        if let Some(reason) = fit::control::guard::check(&payload, std::path::Path::new(worktree)) {
            reply(serde_json::json!({ "behavior": "deny", "message": reason }));
            return;
        }
        if mode == PermissionMode::Full {
            reply(serde_json::json!({ "behavior": "allow" }));
            return;
        }
        if no_wait {
            let reason = "CLI가 사람에게 허락을 물었어요";
            reply(serde_json::json!({ "behavior": "deny", "message": no_wait_reply(reason) }));
            tell_fit(&mut payload, GUARD_DEFERRED_EVENT, reason);
            return;
        }
        if let (Some(url), Some(token)) = (args.get(1), args.get(2)) {
            let _ = fit::control::hooks::forward_hook(url, token, &body);
        }
        return;
    }
    if no_wait && payload["tool_name"] == "AskUserQuestion" {
        let decision = serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": NO_WAIT_QUESTION,
            }
        });
        println!("{decision}");
        tell_fit(
            &mut payload,
            GUARD_DEFERRED_EVENT,
            "사람에게 물어보려 했어요",
        );
        return;
    }
    let worktree = std::path::Path::new(worktree);
    let tool = payload["tool_name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let (kind, reason) = match fit::control::guard::decide(
        &payload,
        worktree,
        &project_allow_rules(worktree),
        mode,
    ) {
        GuardDecision::Pass => return,
        // codex는 "ask"를 받지 않고, 거절하면 사람이 허락해도 다시 거절된다 → 파일 수정 확인(승인 요청)은 codex 설정대로.
        GuardDecision::Ask(_) if codex && is_edit_tool(&tool) => return,
        // codex는 이번 범위 밖: 자기 승인 정책대로 둔다.
        GuardDecision::Allow if codex => return,
        // 자동 허락 명령은 claude에도 허락으로 답한다 (claude 자기 권한 모드가 다시 묻거나,
        // 사람을 기다리지 않는 세션에서 그 물음이 미룬 명령이 되지 않게).
        GuardDecision::Allow => {
            let decision = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "permissionDecisionReason": ALLOW_REASON,
                }
            });
            println!("{decision}");
            return;
        }
        GuardDecision::Block(reason) => ("deny", reason),
        GuardDecision::Ask(reason) if no_wait => {
            let decision = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": no_wait_reply(&reason),
                }
            });
            println!("{decision}");
            tell_fit(&mut payload, GUARD_DEFERRED_EVENT, &reason);
            return;
        }
        GuardDecision::Ask(reason) if codex => (
            "deny",
            format!(
                "{reason}. 이 명령은 실행하지 말고, 필요한 이유와 함께 사람에게 직접 실행해 달라고 답하세요."
            ),
        ),
        GuardDecision::Ask(reason) => {
            // claude가 터미널에 허락 창을 띄운다 → PermissionRequest hook으로 "확인 필요"가 된다.
            let decision = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "ask",
                    "permissionDecisionReason": reason,
                }
            });
            println!("{decision}");
            return;
        }
    };
    let decision = serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": kind,
            "permissionDecisionReason": reason,
        }
    });
    println!("{decision}");
    tell_fit(&mut payload, GUARD_BLOCKED_EVENT, &reason);
}

async fn prepare(args: &Args) -> Result<(Router, TcpListener, Arc<TerminalRegistry>), String> {
    let (config, source) = FitConfig::load(args.config.as_deref())?;
    let port = args.port.unwrap_or(config.server.port);
    let address: SocketAddr = format!("{}:{port}", config.server.address)
        .parse()
        .map_err(|e| {
            format!(
                "서버 주소가 올바르지 않습니다 ({}:{port}): {e}",
                config.server.address
            )
        })?;

    let logger = Arc::new(JsonlEventLogger::new(&config.log_dir()));
    let terminals = TerminalRegistry::new();
    // 목록에는 실제로 작업 폴더에서 일하는 AI(Claude Code·Codex·Antigravity)만 보인다.
    // 답만 하는 초기 CLI 어댑터와 체험 하네스는 작업 폴더 세션을 못 쓸 때(저장소가 아님 등)만 대신 쓴다.
    let mut adapters = Vec::new();
    let (worktrees, hooks, projects) = match config.build_terminal_setup(terminals.clone()) {
        Ok(Some(setup)) => {
            adapters.extend(setup.adapters);
            (
                Some(setup.worktrees),
                Some(setup.hooks),
                Some(setup.projects),
            )
        }
        Ok(None) => (None, None, None),
        Err(e) => {
            tracing::warn!("터미널 세션을 끄고 시작합니다: {e}");
            (None, None, None)
        }
    };
    if adapters.is_empty() {
        adapters = config.build_adapters();
    }
    // 자동 정리는 세션을 불러온 뒤에 시작한다 (닫지 않은 세션의 작업 폴더를 빼려고, ADR-0013).
    let cleanup = worktrees.clone();
    let app = web::build_app_full(
        adapters,
        logger,
        terminals.clone(),
        worktrees,
        hooks.clone(),
        projects,
    )
    .merge(fit::control::usage::router(
        fit::control::usage::UsageService::from_config(&config.cli),
    ));
    let listener = match TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(e) if !args.server_only => {
            tracing::warn!("{address}를 쓸 수 없어 빈 포트로 엽니다: {e}");
            TcpListener::bind(SocketAddr::new(address.ip(), 0))
                .await
                .map_err(|e| format!("서버를 열지 못했습니다: {e}"))?
        }
        Err(e) => return Err(format!("{address}에서 서버를 열지 못했습니다: {e}")),
    };

    if let (Some(hooks), Ok(mut bound)) = (&hooks, listener.local_addr()) {
        if bound.ip().is_unspecified() {
            bound.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
        }
        hooks.set_base_url(&format!("http://{bound}"));
    }
    if let Some(cleanup) = cleanup {
        spawn_auto_cleanup(cleanup);
    }
    tracing::info!("설정: {source}");
    tracing::info!("워크스페이스: {}", config.workspace_root().display());
    Ok((app, listener, terminals))
}

/// 시작할 때 한 번, 그 뒤 1분마다 합쳐진 작업 폴더를 정리한다.
fn spawn_auto_cleanup(service: Arc<WorktreeService>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(CLEANUP_INTERVAL);
        loop {
            ticker.tick().await;
            let service = service.clone();
            let _ = tokio::task::spawn_blocking(move || service.auto_cleanup()).await;
        }
    });
}

async fn serve(
    listener: TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|e| format!("서버 실행 중 오류: {e}"))
}
