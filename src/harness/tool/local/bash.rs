use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::truncate_with_notice;
use crate::harness::event::ToolArgs;
use crate::harness::process::{KillableChild, WaitOutcome, drain_capped};
use crate::harness::tool::path_guard::WorkspacePathGuard;
use crate::harness::tool::{Tool, ToolDefinition, ToolResult, arg_positive_int, arg_text};

/// Windows PowerShell 출력을 UTF-8로 강제해 한글이 깨지지 않게 한다.
const POWERSHELL_UTF8_PREFIX: &str = "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; ";

/// 워크스페이스 폴더에서 셸 명령을 실행하는 도구 (Windows는 PowerShell, 그 밖은 bash).
/// 출력은 별도 스레드에서 비워 교착을 막고, 제한 시간을 넘기면 손자 프로세스까지 끝낸다.
pub struct BashTool {
    guard: WorkspacePathGuard,
    default_timeout_secs: u64,
    max_output_chars: usize,
}

impl BashTool {
    pub fn new(guard: WorkspacePathGuard) -> Self {
        Self::with_limits(guard, 30, 10_000)
    }

    pub fn with_limits(
        guard: WorkspacePathGuard,
        default_timeout_secs: u64,
        max_output_chars: usize,
    ) -> Self {
        Self {
            guard,
            default_timeout_secs,
            max_output_chars,
        }
    }

    fn shell_command(command: &str) -> Command {
        if cfg!(windows) {
            let mut cmd = Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-Command",
                &format!("{POWERSHELL_UTF8_PREFIX}{command}"),
            ]);
            cmd
        } else {
            let mut cmd = Command::new("bash");
            cmd.args(["-lc", command]);
            cmd
        }
    }
}

impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "bash",
            "워크스페이스 디렉터리에서 셸 명령을 실행하고 종료 코드와 출력을 반환한다.",
            &["command"],
        )
    }

    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String> {
        let command = arg_text(arguments, "command").unwrap_or_default();
        let timeout_secs = arg_positive_int(arguments, "timeoutSeconds", self.default_timeout_secs);
        let mut cmd = Self::shell_command(&command);
        cmd.current_dir(self.guard.workspace_root())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child =
            KillableChild::spawn(&mut cmd).map_err(|e| format!("명령 실행 실패: {e}"))?;
        let stdout = drain_capped(
            child.child_mut().stdout.take().expect("stdout piped"),
            self.max_output_chars,
        );
        let stderr = drain_capped(
            child.child_mut().stderr.take().expect("stderr piped"),
            self.max_output_chars,
        );
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        let outcome = child
            .wait_until(deadline, &|| false)
            .map_err(|e| format!("명령 실행 실패: {e}"))?;
        let (out_text, out_total) = stdout.join().unwrap_or_default();
        let (err_text, err_total) = stderr.join().unwrap_or_default();
        let output = truncate_with_notice(
            &format!("{out_text}{err_text}"),
            out_total + err_total,
            self.max_output_chars,
        );
        Ok(match outcome {
            WaitOutcome::Exited(status) if status.success() => ToolResult::ok(output),
            WaitOutcome::Exited(status) => {
                let code = status
                    .code()
                    .map_or_else(|| "알 수 없음".to_string(), |c| c.to_string());
                ToolResult::error(format!("명령 실패 (exitCode={code})\n{output}"))
            }
            WaitOutcome::Cancelled | WaitOutcome::TimedOut => ToolResult::error(format!(
                "명령 실행이 제한 시간({timeout_secs}초)을 초과해 중단되었습니다."
            )),
        })
    }
}
