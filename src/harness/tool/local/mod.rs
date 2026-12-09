//! 워크스페이스 안에서만 동작하는 로컬 도구 4종 (read_file · write_file · list_files · bash).

mod bash;
mod files;

pub use bash::BashTool;
pub use files::{ListFilesTool, ReadFileTool, WriteFileTool};

/// 앞에서 `max_chars`자만 남기고, 잘렸으면 전체 길이를 안내한다.
pub(crate) fn truncate_with_notice(text: &str, total_chars: usize, max_chars: usize) -> String {
    if total_chars <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}\n... [출력 생략됨: 전체 {total_chars}자 중 앞 {max_chars}자만 표시]")
}
