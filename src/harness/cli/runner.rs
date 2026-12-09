//! 로컬 구독 CLI(claude · agy · codex)를 비대화형 JSON 스트림 모드로 실행한다.
//! - 프롬프트는 argv가 아니라 UTF-8 stdin으로 넘겨 Windows 명령줄 인젝션과 32KB 길이 제한을 피한다.
//! - 내장 도구는 항상 끈다: claude는 `--tools ""`, agy는 `--settings` 잠금 파일(strict + deny 규칙),
//!   codex는 셸 도구 기능 플래그 끄기 + read-only 샌드박스 + 웹 검색 끄기.
//!   Worktree 격리(마일스톤 3)가 생기기 전까지는 켜는 경로 자체를 두지 않는다.
//! - 취소 신호를 짧은 간격으로 확인해 제한 시간을 기다리지 않고 프로세스 트리를 바로 정리한다.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{CliExecutionResult, CliVendor, parse};
use crate::harness::process::{KillableChild, WaitOutcome};

/// agy 내장 도구 잠금 설정. agy에는 끄기 옵션이 없어서, 승인이 필요한 도구를 자동 거부하는 strict 모드와
/// 셸·파일 읽기/쓰기·MCP·URL 읽기 deny 규칙으로 막는다. (키 이름은 agy 바이너리와 실측으로 확인한 값)
pub const AGY_LOCKDOWN_SETTINGS: &str = r#"{"toolPermission":"strict","permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)","read_url(*)"]}}"#;

/// codex에서 끄는 기능 플래그: 셸 도구(shell_tool, unified_exec), ChatGPT 커넥터(apps), 플러그인, 브라우저, 컴퓨터 조작, 이미지 생성.
pub const CODEX_DISABLED_FEATURES: [&str; 7] = [
    "shell_tool",
    "unified_exec",
    "apps",
    "plugins",
    "browser_use",
    "computer_use",
    "image_generation",
];

/// 프롬프트 하나를 실행해 결과를 돌려주는 계약. 테스트에서는 실제 CLI 대신 가짜 구현을 끼운다.
pub trait PromptExecutor: Send + Sync {
    fn execute_prompt(&self, prompt: &str) -> Result<CliExecutionResult, String>;
}

pub struct CliProcessRunner {
    vendor: CliVendor,
    executable: String,
    model: Option<String>,
    working_dir: Option<PathBuf>,
    timeout: Duration,
    cancel_requested: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl CliProcessRunner {
    pub fn new(
        vendor: CliVendor,
        executable: &str,
        model: Option<&str>,
        working_dir: Option<&Path>,
        timeout: Duration,
        cancel_requested: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            vendor,
            executable: executable.to_string(),
            model: model.filter(|m| !m.trim().is_empty()).map(str::to_string),
            working_dir: working_dir.map(Path::to_path_buf),
            timeout,
            cancel_requested,
        }
    }

    /// 실행할 명령줄을 만든다. agy는 잠금 설정 파일 경로가 반드시 있어야 한다.
    pub fn build_command(&self, agy_settings_file: Option<&Path>) -> Result<Vec<String>, String> {
        let mut cmd = vec![self.executable.clone()];
        match self.vendor {
            CliVendor::Claude => {
                push_all(
                    &mut cmd,
                    &[
                        "-p",
                        "--output-format",
                        "stream-json",
                        "--verbose",
                        "--no-session-persistence",
                    ],
                );
                push_all(&mut cmd, &["--tools", ""]);
                self.push_model(&mut cmd, "--model");
            }
            CliVendor::Agy => {
                let settings = agy_settings_file.ok_or("agy 잠금 설정 파일이 필요합니다.")?;
                push_all(
                    &mut cmd,
                    &["--input-format", "text", "--output-format", "stream-json"],
                );
                cmd.push("--settings".into());
                cmd.push(settings.to_string_lossy().into_owned());
                self.push_model(&mut cmd, "--model");
                cmd.push("--print-timeout".into());
                cmd.push(format!("{}s", self.timeout.as_secs()));
            }
            CliVendor::Codex => {
                push_all(
                    &mut cmd,
                    &[
                        "exec",
                        "--json",
                        "--ephemeral",
                        "--skip-git-repo-check",
                        "--ignore-user-config",
                    ],
                );
                push_all(&mut cmd, &["--sandbox", "read-only"]);
                for feature in CODEX_DISABLED_FEATURES {
                    push_all(&mut cmd, &["--disable", feature]);
                }
                // 웹 검색은 기능 플래그가 아니라 설정값이라 따로 끈다 (gpt-5.6-terra가 스스로 검색함).
                push_all(&mut cmd, &["-c", "web_search=disabled"]);
                self.push_model(&mut cmd, "-m");
                cmd.push("-".into());
            }
        }
        Ok(cmd)
    }

    fn push_model(&self, cmd: &mut Vec<String>, flag: &str) {
        if let Some(model) = &self.model {
            cmd.push(flag.into());
            cmd.push(model.clone());
        }
    }

    fn run_process(&self, command: &[String], prompt: &str) -> Result<CliExecutionResult, String> {
        let vendor = self.vendor;
        let mut process = Command::new(&command[0]);
        process
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.working_dir {
            process.current_dir(dir);
        }
        let mut child = KillableChild::spawn(&mut process)
            .map_err(|e| format!("{vendor} CLI 프로세스 실행 실패: {e}"))?;
        let stdout = read_to_end(child.child_mut().stdout.take().expect("stdout piped"));
        let stderr = read_to_end(child.child_mut().stderr.take().expect("stderr piped"));
        if let Err(e) = write_prompt(child.child_mut().stdin.take(), prompt) {
            child.kill_tree();
            return Err(format!("{vendor} CLI 프로세스 실행 실패: {e}"));
        }
        let deadline = Instant::now() + self.timeout;
        let outcome = child.wait_until(deadline, &|| (self.cancel_requested)());
        let output = format!(
            "{}\n{}",
            stdout.join().unwrap_or_default(),
            stderr.join().unwrap_or_default()
        );
        match outcome.map_err(|e| format!("{vendor} CLI 프로세스 실행 실패: {e}"))? {
            WaitOutcome::Exited(status) => {
                let lines: Vec<&str> = output.lines().collect();
                Ok(parse(vendor, &lines, status.code().unwrap_or(-1)))
            }
            WaitOutcome::Cancelled => Err(format!(
                "{vendor} CLI 실행이 사용자 요청으로 취소되었습니다."
            )),
            WaitOutcome::TimedOut => Err(format!(
                "{vendor} CLI 실행이 제한 시간({}초)을 초과했습니다.",
                self.timeout.as_secs()
            )),
        }
    }
}

impl PromptExecutor for CliProcessRunner {
    fn execute_prompt(&self, prompt: &str) -> Result<CliExecutionResult, String> {
        // agy 잠금 설정 파일은 실행이 끝나면 (TempPath가 사라지며) 자동으로 지워진다.
        let agy_settings = match self.vendor {
            CliVendor::Agy => Some(
                write_agy_lockdown_settings()
                    .map_err(|e| format!("AGY CLI 실행 준비 실패: {e}"))?,
            ),
            _ => None,
        };
        let command = self.build_command(agy_settings.as_deref())?;
        self.run_process(&command, prompt)
    }
}

fn write_agy_lockdown_settings() -> io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("fit-agy-lockdown-")
        .suffix(".json")
        .tempfile()?;
    file.write_all(AGY_LOCKDOWN_SETTINGS.as_bytes())?;
    file.flush()?;
    Ok(file.into_temp_path())
}

fn write_prompt(stdin: Option<std::process::ChildStdin>, prompt: &str) -> io::Result<()> {
    let Some(mut stdin) = stdin else {
        return Ok(());
    };
    let mut bytes = prompt.as_bytes().to_vec();
    if !prompt.ends_with('\n') {
        bytes.push(b'\n');
    }
    match stdin.write_all(&bytes).and_then(|_| stdin.flush()) {
        // 프롬프트를 다 읽기 전에 CLI가 먼저 끝난 경우: 종료 코드와 출력으로 판단한다.
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

fn read_to_end(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

fn push_all(cmd: &mut Vec<String>, args: &[&str]) {
    cmd.extend(args.iter().map(|a| a.to_string()));
}
