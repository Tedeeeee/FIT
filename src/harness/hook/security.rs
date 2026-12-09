//! 실행 직전(PreToolUse)에 워크스페이스 탈출, 시크릿(.env)·Git 훅 접근, 위험한 셸 명령을 막는 보안 훅.
//! 경로는 WorkspacePathGuard의 실제 경로로 검사해 Windows 8.3 짧은 이름(ENV~1, GIT~1) 우회를 막는다.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::{Hook, HookContext, HookDecision, HookPoint};
use crate::harness::tool::arg_text;
use crate::harness::tool::path_guard::WorkspacePathGuard;

const FILE_TOOLS: [&str; 3] = ["read_file", "write_file", "list_files"];

static DANGEROUS_COMMANDS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\brm\s+-[a-z]*r[a-z]*f\b",
        r"(?i)\brm\s+-[a-z]*f[a-z]*r\b",
        r"(?i)remove-item\b.*(-recurse.*-force|-force.*-recurse)",
        r"(?i)git\s+push\b.*(--force|-f\b)",
        r"(?i)git\s+reset\s+--hard",
        r#"(?i)(^|[\s/\\'"])(\.env(\.|\b)|env~\d+)"#,
    ]
    .iter()
    .map(|pattern| Regex::new(pattern).expect("보안 정규식은 항상 유효해야 한다"))
    .collect()
});

pub struct WorkspaceSecurityHook {
    guard: WorkspacePathGuard,
}

impl WorkspaceSecurityHook {
    pub fn new(guard: WorkspacePathGuard) -> Self {
        Self { guard }
    }

    fn check_file_path(&self, raw_path: Option<String>) -> HookDecision {
        let Some(raw) = raw_path.filter(|p| !p.trim().is_empty()) else {
            return HookDecision::allow();
        };
        match self.guard.resolve_inside_workspace(&raw) {
            Ok(resolved) => {
                let relative = resolved
                    .strip_prefix(self.guard.workspace_root())
                    .unwrap_or(&resolved);
                if is_sensitive(relative) {
                    HookDecision::block(&format!(
                        "민감 파일(.env, .git/hooks, 하네스 보안 설정) 접근은 금지됩니다: {raw}"
                    ))
                } else {
                    HookDecision::allow()
                }
            }
            Err(e) => HookDecision::block(&e.to_string()),
        }
    }

    fn check_command(command: Option<String>) -> HookDecision {
        match command {
            Some(cmd) if DANGEROUS_COMMANDS.iter().any(|re| re.is_match(&cmd)) => {
                HookDecision::block(&format!(
                    "보안 정책상 금지된 명령 패턴이 포함되어 있습니다: {cmd}"
                ))
            }
            _ => HookDecision::allow(),
        }
    }
}

impl Hook for WorkspaceSecurityHook {
    fn name(&self) -> &str {
        "workspace-security-hook"
    }

    fn point(&self) -> HookPoint {
        HookPoint::PreToolUse
    }

    fn evaluate(&self, context: &HookContext) -> Result<HookDecision, String> {
        let Some(call) = &context.tool_call else {
            return Ok(HookDecision::allow());
        };
        Ok(if FILE_TOOLS.contains(&call.name.as_str()) {
            self.check_file_path(arg_text(&call.arguments, "path"))
        } else if call.name == "bash" {
            Self::check_command(arg_text(&call.arguments, "command"))
        } else {
            HookDecision::allow()
        })
    }
}

fn is_sensitive(relative: &Path) -> bool {
    let normalized = relative.to_string_lossy().replace('\\', "/").to_lowercase();
    let file_name = relative
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    file_name == ".env" || file_name.starts_with(".env.") || normalized.starts_with(".git/hooks")
}
