//! 안전장치(가드레일): CLI가 도구를 쓰기 직전(PreToolUse)에 규칙으로 막는다 (마일스톤 3, [ADR-0003](../../docs/adr/0003-terminal-sessions.md)).
//! - 판단은 LLM이 아니라 이 규칙 코드가 한다. `fit.exe guard`가 claude·codex의 PreToolUse hook으로 실행되어 FIT 서버 없이 바로 판단한다.
//! - codex는 파일을 `apply_patch`(패치 문자열 안에 경로)로, 셸 명령을 `Bash`로 다룬다.
//! - 막을 때는 이유를 stderr에 쓰고 종료 코드 2로 끝난다 (claude는 도구를 실행하지 않고 그 이유를 읽는다).
//! - 규칙
//!   1. 작업 폴더(worktree) 밖 파일 수정 금지. 단 claude 자기 설정 폴더(`~/.claude`), 세션 임시 폴더, 시스템 임시 폴더는 허용.
//!   2. 비밀 파일 접근 금지: `.env`·`.env.*`(예시 파일 `.env.example` 등 제외), `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`,
//!      `credentials.json`, `.netrc` — 파일 도구(읽기 포함)와 Bash 명령 모두.
//!   3. 위험한 git push 금지: `main`/`master`로 직접 push, 강제 push(`--force`, `-f`, `--force-with-lease`, `+refspec`).
//!   4. 그 밖의 셸 명령 중 읽기·테스트·빌드가 아닌 것(삭제·설치·`>` 내보내기 등)은 사람 확인([`decide`]):
//!      claude는 터미널에 허락 창을 띄우고(`permissionDecision: ask`), codex는 실행하지 않고 사람에게 물어보라고 돌려보낸다.
//! - 한계: 명령은 이름과 모양으로만 나눈다. 자동 허락 명령(테스트·빌드)이 실행하는 스크립트 안까지는 보지 않는다.

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

/// 파일을 고치는 도구와 그 경로 필드.
const WRITE_TOOLS: &[(&str, &str)] = &[
    ("Write", "file_path"),
    ("Edit", "file_path"),
    ("MultiEdit", "file_path"),
    ("NotebookEdit", "notebook_path"),
];

/// 경로를 받는 모든 파일 도구 (비밀 파일 검사용).
const PATH_FIELDS: &[&str] = &["file_path", "notebook_path", "path"];

const PROTECTED_BRANCHES: &[&str] = &["main", "master"];

/// 도구 호출이 규칙에 걸리면 막는 이유를 돌려준다.
/// - `worktree`: 이 세션의 작업 폴더. `payload`: claude PreToolUse hook JSON.
pub fn check(payload: &Value, worktree: &Path) -> Option<String> {
    let tool = payload["tool_name"].as_str().unwrap_or_default();
    let input = &payload["tool_input"];
    let cwd = payload["cwd"]
        .as_str()
        .map(PathBuf::from)
        .unwrap_or_else(|| worktree.to_path_buf());

    for field in PATH_FIELDS {
        if let Some(path) = input[*field].as_str()
            && let Some(name) = secret_name(path)
        {
            return Some(format!(
                "FIT 안전장치: 비밀 파일({name})은 읽거나 고칠 수 없습니다. 필요한 값은 사람에게 물어보세요."
            ));
        }
    }

    if let Some((_, field)) = WRITE_TOOLS.iter().find(|(name, _)| *name == tool)
        && let Some(path) = input[*field].as_str()
    {
        let target = resolve(&cwd, path);
        if !is_allowed_write(&target, worktree, payload) {
            return Some(format!(
                "FIT 안전장치: 이 세션이 일하는 폴더 밖 파일은 고칠 수 없습니다 ({}). 이 세션의 폴더는 {} 입니다.",
                target.display(),
                worktree.display()
            ));
        }
    }

    if tool == "apply_patch"
        && let Some(patch) = input["command"].as_str()
    {
        for path in patch_paths(patch) {
            if let Some(name) = secret_name(&path) {
                return Some(format!(
                    "FIT 안전장치: 비밀 파일({name})은 고칠 수 없습니다. 필요한 값은 사람에게 물어보세요."
                ));
            }
            let target = resolve(&cwd, &path);
            if !is_allowed_write(&target, worktree, payload) {
                return Some(format!(
                    "FIT 안전장치: 이 세션이 일하는 폴더 밖 파일은 고칠 수 없습니다 ({}). 이 세션의 폴더는 {} 입니다.",
                    target.display(),
                    worktree.display()
                ));
            }
        }
        return None;
    }

    if tool == "Bash"
        && let Some(command) = input["command"].as_str()
    {
        return check_command(command);
    }
    None
}

/// codex `apply_patch` 패치가 건드리는 파일 경로들 (`*** Add/Update/Delete File:`, `*** Move to:`).
pub fn patch_paths(patch: &str) -> Vec<String> {
    const MARKERS: &[&str] = &[
        "*** Add File:",
        "*** Update File:",
        "*** Delete File:",
        "*** Move to:",
    ];
    patch
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            MARKERS
                .iter()
                .find_map(|m| line.strip_prefix(m))
                .map(|path| path.trim().to_string())
        })
        .filter(|path| !path.is_empty())
        .collect()
}

/// `fit guard`가 도구 호출 하나에 내리는 판단.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// 끼어들지 않는다 (CLI 자체 권한 설정대로).
    Pass,
    /// 사람에게 확인받아야 한다 (이유).
    Ask(String),
    /// 막는다 (이유).
    Block(String),
}

/// 도구 호출 판단: 막을 것([`check`]) → Bash 명령은 [`classify_command`]로 사람 확인이 필요한지.
/// 자동 허락 대상이어도 `Pass`다 (CLI가 원래 묻던 것은 그대로 묻게 둔다).
pub fn decide(payload: &Value, worktree: &Path) -> GuardDecision {
    if let Some(reason) = check(payload, worktree) {
        return GuardDecision::Block(reason);
    }
    if payload["tool_name"] == "Bash"
        && let Some(command) = payload["tool_input"]["command"].as_str()
        && let CommandVerdict::Ask(why) = classify_command(command)
    {
        return GuardDecision::Ask(format!(
            "FIT 안전장치: 사람 확인이 필요한 명령입니다 — {why}"
        ));
    }
    GuardDecision::Pass
}

/// 명령을 사람 대신 허락해도 되는지 나눈 결과.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandVerdict {
    /// 읽기·테스트·빌드처럼 자동으로 허락해도 되는 명령.
    Allow,
    /// 사람이 확인해야 하는 명령 (이유).
    Ask(String),
    /// 규칙으로 막는 명령 (이유).
    Block(String),
}

/// 명령 3단계 구분: 막을 것([`check_command`]) → 자동 허락(읽기·테스트·빌드만) → 나머지는 사람 확인.
/// - 파일로 내보내기(`>`)나 명령 끼워 넣기(`$(…)`, 백틱)가 있으면 사람 확인.
/// - `&&`, `|` 등으로 이은 명령은 하나하나가 모두 자동 허락 대상이어야 자동 허락.
pub fn classify_command(command: &str) -> CommandVerdict {
    if let Some(reason) = check_command(command) {
        return CommandVerdict::Block(reason);
    }
    if command.trim().is_empty() {
        return CommandVerdict::Ask("빈 명령입니다".to_string());
    }
    if has_unquoted(command, &['>', '`']) || command.contains("$(") {
        return CommandVerdict::Ask(
            "파일로 내보내거나 다른 명령 결과를 끼워 넣는 명령입니다".to_string(),
        );
    }
    for segment in split_commands(command) {
        if !is_auto_allowed(&shell_words(&segment)) {
            return CommandVerdict::Ask(format!(
                "자동으로 허락하는 명령(읽기·테스트·빌드)이 아닙니다: {}",
                segment.trim()
            ));
        }
    }
    CommandVerdict::Allow
}

/// 따옴표 밖에 `chars` 중 하나가 있는지.
fn has_unquoted(command: &str, chars: &[char]) -> bool {
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if chars.contains(&c) => return true,
            None => {}
        }
    }
    false
}

/// 읽기만 하는 명령.
const READ_ONLY: &[&str] = &[
    "ls",
    "dir",
    "pwd",
    "cat",
    "type",
    "head",
    "tail",
    "grep",
    "rg",
    "findstr",
    "wc",
    "echo",
    "tree",
    "which",
    "where",
    "sort",
    "uniq",
    "diff",
    "stat",
    "get-childitem",
    "get-content",
    "select-string",
    "get-location",
];

/// git 하위 명령 중 읽기만 하는 것.
const GIT_READ_ONLY: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "ls-files",
    "blame",
    "grep",
    "describe",
    "shortlog",
];

fn is_auto_allowed(words: &[String]) -> bool {
    let Some(first) = words.first() else {
        return true;
    };
    let program = Path::new(first)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    let sub = args.first().copied().unwrap_or_default();
    let next = args.get(1).copied().unwrap_or_default();
    match program.as_str() {
        p if READ_ONLY.contains(&p) => true,
        // 작업 폴더 안으로만 이동 (`..`·절대 경로 제외)
        "cd" | "set-location" | "pushd" => args.iter().all(|a| {
            !a.contains("..") && !Path::new(a).is_absolute() && !a.starts_with(['/', '\\', '~'])
        }),
        "git" => {
            let mut i = 0;
            while i < args.len() && args[i].starts_with('-') {
                i += if matches!(args[i], "-C" | "-c") { 2 } else { 1 };
            }
            match args.get(i).copied() {
                Some(sub) if GIT_READ_ONLY.contains(&sub) => true,
                Some("branch") => args[i + 1..].iter().all(|a| {
                    matches!(
                        *a,
                        "-a" | "-r" | "-v" | "-vv" | "--all" | "--list" | "--show-current"
                    )
                }),
                _ => false,
            }
        }
        "cargo" => matches!(
            sub,
            "test" | "build" | "check" | "clippy" | "fmt" | "doc" | "tree" | "metadata"
        ),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "t" | "ls" | "list")
                || (program != "npm" && matches!(sub, "build" | "lint"))
                || (sub == "run"
                    && matches!(next, "test" | "build" | "lint" | "typecheck" | "check"))
        }
        "go" => matches!(sub, "test" | "build" | "vet"),
        "pytest" => true,
        "python" | "python3" | "py" => sub == "-m" && matches!(next, "pytest" | "unittest"),
        "dotnet" => matches!(sub, "build" | "test"),
        "mvn" | "mvnw" => matches!(sub, "test" | "compile" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "build" | "check"),
        _ => false,
    }
}

/// Bash 명령 검사: 비밀 파일 언급, 위험한 git push.
pub fn check_command(command: &str) -> Option<String> {
    for segment in split_commands(command) {
        let words = shell_words(&segment);
        if let Some(name) = words.iter().find_map(|w| secret_name(w)) {
            return Some(format!(
                "FIT 안전장치: 비밀 파일({name})을 다루는 명령은 실행할 수 없습니다. 필요한 값은 사람에게 물어보세요."
            ));
        }
        if let Some(reason) = check_git_push(&words) {
            return Some(reason);
        }
    }
    None
}

fn check_git_push(words: &[String]) -> Option<String> {
    let git = words.iter().position(|w| {
        let name = Path::new(w)
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase());
        name.as_deref() == Some("git")
    })?;
    // `git -C <폴더>`, `git -c 키=값` 같은 앞 옵션을 건너뛰고 하위 명령을 찾는다.
    let mut i = git + 1;
    while i < words.len() && words[i].starts_with('-') {
        i += if matches!(words[i].as_str(), "-C" | "-c") {
            2
        } else {
            1
        };
    }
    if words.get(i).map(String::as_str) != Some("push") {
        return None;
    }
    let args = &words[i + 1..];
    let forced = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--force" | "-f" | "--force-with-lease" | "--force-if-includes"
        ) || a.starts_with("--force-with-lease=")
            || (a.starts_with('+') && a.len() > 1)
            || (a.starts_with('-') && !a.starts_with("--") && a.contains('f'))
    });
    if forced {
        return Some(
            "FIT 안전장치: 강제 push는 할 수 없습니다. 브랜치 기록을 덮어쓰지 말고 사람에게 확인받으세요."
                .to_string(),
        );
    }
    let to_protected = args.iter().filter(|a| !a.starts_with('-')).any(|a| {
        let target = a.rsplit(':').next().unwrap_or(a);
        let target = target.strip_prefix("refs/heads/").unwrap_or(target);
        PROTECTED_BRANCHES.contains(&target)
    });
    if to_protected {
        return Some(
            "FIT 안전장치: main/master로 직접 push할 수 없습니다. 작업은 세션 브랜치(fit/…)에 남기고, 합치기는 사람이 합니다."
                .to_string(),
        );
    }
    None
}

/// 비밀 파일이면 그 파일 이름을 돌려준다.
pub fn secret_name(path: &str) -> Option<String> {
    let trimmed = path.trim_matches(|c| c == '"' || c == '\'');
    let name = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let env = name == ".env"
        || (name.starts_with(".env.")
            && !matches!(
                name[5..].split('.').next().unwrap_or_default(),
                "example" | "sample" | "template" | "dist" | "defaults"
            ));
    let key_file = name.ends_with(".pem")
        || name.ends_with(".key")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa");
    let credentials = matches!(name.as_str(), "credentials.json" | ".netrc" | "_netrc");
    (env || key_file || credentials).then(|| {
        trimmed
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(trimmed)
            .to_string()
    })
}

fn is_allowed_write(target: &Path, worktree: &Path, payload: &Value) -> bool {
    let mut allowed: Vec<PathBuf> = vec![worktree.to_path_buf(), std::env::temp_dir()];
    if let Some(scratch) = payload["scratchpad_dir"].as_str() {
        allowed.push(PathBuf::from(scratch));
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let home = PathBuf::from(home);
        allowed.push(home.join(".claude"));
        // agy가 계획·메모(artifact)를 쓰는 대화별 폴더. hook 설정(`~/.gemini/config`)은 허용하지 않는다.
        allowed.push(home.join(".gemini").join("antigravity-cli").join("brain"));
    }
    allowed.iter().any(|root| is_within(target, root))
}

/// 상대 경로는 `cwd` 기준으로 바꾸고 `.`·`..`을 정리한다.
pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    normalize(&joined)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// 대소문자·구분자 차이를 무시하고(Windows) `path`가 `root` 안인지 본다.
pub fn is_within(path: &Path, root: &Path) -> bool {
    let key = |p: &Path| -> Vec<String> {
        normalize(p)
            .components()
            .map(|c| {
                let s = c.as_os_str().to_string_lossy().replace('\\', "/");
                if cfg!(windows) { s.to_lowercase() } else { s }
            })
            .filter(|s| s != "/")
            .collect()
    };
    let (path, root) = (key(path), key(root));
    !root.is_empty() && path.len() >= root.len() && path[..root.len()] == root[..]
}

/// `&&`, `||`, `;`, `|`, 줄바꿈으로 명령을 나눈다 (따옴표 안은 나누지 않는다).
fn split_commands(command: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in command.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => {
                quote = None;
                current.push(c);
            }
            (Some(_), _) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                current.push(c);
            }
            (None, ';' | '|' | '&' | '\n') => {
                if !current.trim().is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
                current.clear();
            }
            (None, _) => current.push(c),
        }
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

/// 공백으로 단어를 나누고 따옴표를 벗긴다. `<`, `>`, `=`, `(`, `)`도 단어 경계로 본다 (`cat<.env`, `X=$(cat .env)`).
fn shell_words(segment: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in segment.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => current.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c)
                if c.is_whitespace() || matches!(c, '<' | '>' | '=' | '(' | ')' | '`' | '$') =>
            {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}
