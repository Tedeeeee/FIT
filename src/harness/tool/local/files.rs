use std::fs;
use std::path::{Path, PathBuf};

use super::truncate_with_notice;
use crate::harness::event::ToolArgs;
use crate::harness::tool::path_guard::WorkspacePathGuard;
use crate::harness::tool::{Tool, ToolDefinition, ToolResult, arg_positive_int, arg_text};

/// 워크스페이스 안의 텍스트 파일을 읽는다. 컨텍스트가 넘치지 않게 최대 길이를 자른다.
pub struct ReadFileTool {
    guard: WorkspacePathGuard,
    max_chars: usize,
}

impl ReadFileTool {
    pub fn new(guard: WorkspacePathGuard) -> Self {
        Self::with_max_chars(guard, 12_000)
    }

    pub fn with_max_chars(guard: WorkspacePathGuard, max_chars: usize) -> Self {
        Self { guard, max_chars }
    }
}

impl Tool for ReadFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "read_file",
            "워크스페이스 내 텍스트 파일 내용을 읽는다. path는 워크스페이스 기준 상대 경로 또는 내부 절대 경로여야 한다.",
            &["path"],
        )
    }

    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String> {
        let target = resolve(&self.guard, arguments, "path")?;
        if !target.exists() {
            return Ok(ToolResult::error(format!(
                "파일을 찾을 수 없습니다: {}. list_files로 경로를 먼저 확인하세요.",
                target.display()
            )));
        }
        if target.is_dir() {
            return Ok(ToolResult::error(format!(
                "디렉터리는 read_file로 읽을 수 없습니다: {}. list_files를 사용하세요.",
                target.display()
            )));
        }
        Ok(match fs::read_to_string(&target) {
            Ok(content) => ToolResult::ok(truncate_with_notice(
                &content,
                content.chars().count(),
                self.max_chars,
            )),
            Err(e) => ToolResult::error(format!("파일 읽기 실패({}): {e}", target.display())),
        })
    }
}

/// 워크스페이스 안에 파일을 만들거나 덮어쓴다. 상위 폴더가 없으면 만든다.
pub struct WriteFileTool {
    guard: WorkspacePathGuard,
}

impl WriteFileTool {
    pub fn new(guard: WorkspacePathGuard) -> Self {
        Self { guard }
    }
}

impl Tool for WriteFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "write_file",
            "워크스페이스 내 파일에 텍스트를 저장한다. 상위 디렉터리가 없으면 자동 생성한다.",
            &["path", "content"],
        )
    }

    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String> {
        let target = resolve(&self.guard, arguments, "path")?;
        let content = arg_text(arguments, "content").unwrap_or_default();
        let written = target
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|_| fs::write(&target, &content));
        Ok(match written {
            Ok(()) => {
                let relative = target
                    .strip_prefix(self.guard.workspace_root())
                    .unwrap_or(&target);
                ToolResult::ok(format!(
                    "파일 저장 완료: {} ({}자)",
                    relative.display(),
                    content.chars().count()
                ))
            }
            Err(e) => ToolResult::error(format!("파일 저장 실패({}): {e}", target.display())),
        })
    }
}

/// 워크스페이스 안의 파일 목록을 최대 깊이까지 조회한다 (.git·build 등은 건너뜀).
pub struct ListFilesTool {
    guard: WorkspacePathGuard,
}

impl ListFilesTool {
    const DEFAULT_MAX_DEPTH: u64 = 3;
    const MAX_ENTRIES: usize = 200;
    const IGNORED: [&'static str; 6] = [
        ".git",
        ".gradle",
        "build",
        "node_modules",
        ".idea",
        "target",
    ];

    pub fn new(guard: WorkspacePathGuard) -> Self {
        Self { guard }
    }

    fn walk(dir: &Path, depth: u64, max_depth: u64, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if Self::IGNORED
                .iter()
                .any(|ignored| name.to_string_lossy() == *ignored)
            {
                continue;
            }
            out.push(entry.path());
            // 심볼릭 링크 폴더는 따라 들어가지 않는다 (워크스페이스 밖 탈출 방지).
            if entry.file_type()?.is_dir() && depth < max_depth {
                Self::walk(&entry.path(), depth + 1, max_depth, out)?;
            }
        }
        Ok(())
    }

    fn format_entry(&self, path: &Path) -> String {
        let relative = path
            .strip_prefix(self.guard.workspace_root())
            .unwrap_or(path);
        let text = relative.to_string_lossy().replace('\\', "/");
        if path.is_dir() {
            format!("{text}/")
        } else {
            text
        }
    }
}

impl Tool for ListFilesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            "list_files",
            "워크스페이스 내 파일 목록을 최대 깊이(기본 3)까지 조회한다. path를 생략하면 워크스페이스 루트를 조회한다.",
            &[],
        )
    }

    fn execute(&self, arguments: &ToolArgs) -> Result<ToolResult, String> {
        let raw = arg_text(arguments, "path")
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| ".".to_string());
        let max_depth = arg_positive_int(arguments, "maxDepth", Self::DEFAULT_MAX_DEPTH);
        let target = self
            .guard
            .resolve_inside_workspace(&raw)
            .map_err(|e| e.to_string())?;
        if !target.is_dir() {
            return Ok(ToolResult::error(format!(
                "유효한 디렉터리가 아닙니다: {raw}"
            )));
        }
        let mut paths = Vec::new();
        if let Err(e) = Self::walk(&target, 1, max_depth, &mut paths) {
            return Ok(ToolResult::error(format!("디렉터리 목록 조회 실패: {e}")));
        }
        paths.sort();
        let entries: Vec<String> = paths
            .iter()
            .take(Self::MAX_ENTRIES)
            .map(|p| self.format_entry(p))
            .collect();
        if entries.is_empty() {
            return Ok(ToolResult::ok("(비어 있는 디렉터리)"));
        }
        Ok(ToolResult::ok(entries.join("\n")))
    }
}

fn resolve(guard: &WorkspacePathGuard, arguments: &ToolArgs, key: &str) -> Result<PathBuf, String> {
    let raw = arg_text(arguments, key).unwrap_or_default();
    guard
        .resolve_inside_workspace(&raw)
        .map_err(|e| e.to_string())
}
