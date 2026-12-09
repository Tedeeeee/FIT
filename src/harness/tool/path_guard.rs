//! 모든 파일 도구가 워크스페이스 루트 밖으로 나가지 못하게 막는 경로 경계 검사.
//! 존재하는 조상까지 실제 경로(canonicalize)로 풀어서 심볼릭 링크와 Windows 8.3 짧은 이름(ENV~1, GIT~1) 우회를 막는다.

use std::fmt;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// 경로가 비어 있음
    Empty,
    /// 형식 오류 또는 워크스페이스 밖 접근
    Security(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("경로가 비어 있습니다."),
            Self::Security(message) => f.write_str(message),
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkspacePathGuard {
    root: PathBuf,
}

impl WorkspacePathGuard {
    pub fn new(workspace_root: &Path) -> Self {
        Self {
            root: real_or_same(&normalize(&absolute(workspace_root))),
        }
    }

    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    /// 입력 경로를 워크스페이스 기준 실제 경로로 풀고, 루트 밖이면 거절한다.
    pub fn resolve_inside_workspace(&self, raw_path: &str) -> Result<PathBuf, PathError> {
        if raw_path.trim().is_empty() {
            return Err(PathError::Empty);
        }
        if has_invalid_chars(raw_path) {
            return Err(PathError::Security(format!(
                "유효하지 않은 경로 형식입니다: {raw_path}"
            )));
        }
        let candidate = Path::new(raw_path);
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(candidate)
        };
        let normalized = normalize(&joined);
        if !normalized.starts_with(&self.root) {
            return Err(PathError::Security(format!(
                "워크스페이스 밖 경로 접근이 차단되었습니다: {raw_path}"
            )));
        }
        let canonical = canonicalize_existing_prefix(&normalized);
        if !canonical.starts_with(&self.root) {
            return Err(PathError::Security(format!(
                "심볼릭 링크 또는 별칭을 통한 워크스페이스 밖 접근이 차단되었습니다: {raw_path}"
            )));
        }
        Ok(canonical)
    }
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// `.`와 `..`를 글자 그대로 정리한다 (파일 시스템을 보지 않음).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 존재하는 가장 가까운 조상을 실제 경로로 풀고, 아직 없는 나머지 경로를 그 뒤에 붙인다.
fn canonicalize_existing_prefix(normalized: &Path) -> PathBuf {
    let mut existing = Some(normalized);
    while let Some(current) = existing {
        if current.exists() {
            break;
        }
        existing = current.parent();
    }
    let Some(existing) = existing else {
        return normalized.to_path_buf();
    };
    let real = real_or_same(existing);
    match normalized.strip_prefix(existing) {
        Ok(rest) if !rest.as_os_str().is_empty() => normalize(&real.join(rest)),
        _ => real,
    }
}

fn real_or_same(path: &Path) -> PathBuf {
    if path.exists() {
        dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    }
}

/// Windows 경로에서 쓸 수 없는 문자(드라이브 뒤가 아닌 ':' 포함)와 NUL을 거른다.
fn has_invalid_chars(raw: &str) -> bool {
    if raw.contains('\0') {
        return true;
    }
    if cfg!(windows) {
        let bad_char = raw
            .chars()
            .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*'));
        let bad_colon = raw.char_indices().any(|(i, c)| c == ':' && i != 1);
        return bad_char || bad_colon;
    }
    false
}
