//! 안전장치(가드레일): CLI가 도구를 쓰기 직전(PreToolUse)에 규칙으로 막는다 (마일스톤 3, [ADR-0003](../../docs/adr/0003-terminal-sessions.md)).
//! - 판단은 LLM이 아니라 이 규칙 코드가 한다. `fit.exe guard`가 claude·codex의 PreToolUse hook으로 실행되어 FIT 서버 없이 바로 판단한다.
//! - codex는 파일을 `apply_patch`(패치 문자열 안에 경로)로, 셸 명령을 `Bash`로 다룬다.
//! - 막을 때는 이유를 stderr에 쓰고 종료 코드 2로 끝난다 (claude는 도구를 실행하지 않고 그 이유를 읽는다).
//! - 규칙
//!   1. 작업 폴더(worktree) 밖 파일 수정 금지. 단 claude 자기 설정 폴더(`~/.claude`), 세션 임시 폴더, 시스템 임시 폴더는 허용.
//!      파일 도구뿐 아니라 셸 명령도 본다: `>`·`>>` 내보내기, `rm`·`mkdir`·`cp`·`mv`·`tee`·`Remove-Item`·`Set-Content`·`Out-File`·`sed -i` 등.
//!   2. 비밀 파일 접근 금지: `.env`·`.env.*`(예시 파일 `.env.example` 등 제외), `*.pem`, `*.key`, `id_rsa*`, `id_ed25519*`,
//!      `credentials.json`, `.netrc` — 파일 도구(읽기 포함)와 Bash 명령 모두.
//!   3. 위험한 git push 금지: `main`/`master`로 직접 push, 강제 push(`--force`, `-f`, `--force-with-lease`, `+refspec`).
//! - 그 밖의 도구·명령은 FIT가 묻거나 대신 허락하지 않는다 ([`decide`], [ADR-0014](../../docs/adr/0014-guard-hard-rules-only.md)):
//!   물을지 말지는 CLI 자체 권한 모드(claude `auto`·Shift+Tab, codex 승인 정책)에 맡긴다.
//!   예외로 FIT 자신의 `memory read|search|propose`는 허락으로 답한다 ([`is_fit_memory_command`]).
//! - 한계: 셸 명령의 경로는 글자로만 푼다 — 모르는 변수(`$OUT`), 스크립트(`python x.py`)·다운로드(`curl -o`)가 쓰는 파일은 못 본다
//!   (그런 명령은 CLI 자체 권한 모드가 묻거나 허락한다).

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
        if let Some(reason) = check_command(command) {
            return Some(reason);
        }
        // agy는 명령마다 실행 폴더를 따로 줄 수 있다 (`Cwd` → `cwd`).
        let cwd = input["cwd"].as_str().map(PathBuf::from).unwrap_or(cwd);
        if let Some(target) =
            find_outside_write(command, &mut Some(cwd.clone()), worktree, payload, 0)
        {
            return Some(format!(
                "FIT 안전장치: 이 세션이 일하는 폴더 밖 파일을 바꾸는 명령은 실행할 수 없습니다 ({}). 이 세션의 폴더는 {} 입니다.",
                target.display(),
                worktree.display()
            ));
        }
        if let Some(reason) = find_protected_push(command, &mut Some(cwd), 0) {
            return Some(reason);
        }
    }
    None
}

/// 명령 안에서 다른 셸 명령을 부르는 깊이 한도 (`bash -c "powershell -Command …"`).
const NESTED_LIMIT: usize = 3;

/// Bash 명령이 만들거나 고치거나 지우는 파일 중 허용 폴더 밖인 첫 경로 (규칙 1의 명령판).
/// - 보는 것: `>`·`>>` 내보내기, 지우기·만들기·옮기기·복사·쓰기 명령([`written_paths`])과 `sed -i`.
/// - `cd`로 옮긴 폴더를 따라가고, `bash -c`·`powershell -Command`·`cmd /c` 안의 명령도 본다.
/// - 변수로 된 경로는 홈·임시 폴더만 풀고 나머지는 판단하지 않는다 (그런 명령은 CLI 자체 권한 모드에 맡긴다).
/// - heredoc 본문(`<<EOF` 다음 줄부터 `EOF`까지)은 파일에 쓸 글이라 명령으로 보지 않는다.
fn find_outside_write(
    command: &str,
    cwd: &mut Option<PathBuf>,
    worktree: &Path,
    payload: &Value,
    depth: usize,
) -> Option<PathBuf> {
    for segment in split_commands(&strip_heredoc_bodies(command)) {
        let (words, redirects) = command_words(&segment);
        let words = strip_command_prefix(words);
        let program = words
            .first()
            .and_then(|w| Path::new(w).file_stem())
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let args = words.get(1..).unwrap_or_default();
        if depth < NESTED_LIMIT
            && let Some(inner) = nested_command(&program, args)
            && let Some(found) =
                find_outside_write(&inner, &mut cwd.clone(), worktree, payload, depth + 1)
        {
            return Some(found);
        }
        let outside = redirects
            .iter()
            .chain(written_paths(&program, args).iter())
            .filter_map(|word| target_path(cwd.as_deref(), word))
            .find(|target| !is_allowed_write(target, worktree, payload));
        if outside.is_some() {
            return outside;
        }
        follow_cd(&program, args, cwd);
    }
    None
}

/// `cd`·`pushd`·`Set-Location`이면 따라가 실행 폴더를 바꾼다. 모르게 되면 None.
fn follow_cd(program: &str, args: &[String], cwd: &mut Option<PathBuf>) {
    match program {
        "cd" | "chdir" | "pushd" | "set-location" | "sl" => {
            *cwd = match args.iter().find(|a| !is_option(a, false)) {
                None => home_dir(),
                Some(dir) if dir == "-" => None,
                Some(dir) => target_path(cwd.as_deref(), dir),
            }
        }
        "popd" => *cwd = None,
        _ => {}
    }
}

/// 이름을 적지 않고 지금 브랜치를 보내는 push(`git push`, `git push origin`, `git push origin HEAD`)와
/// 모든 브랜치를 보내는 push(`--all`·`--mirror`)도 규칙 3으로 본다 (이름을 적은 대상은 [`check_command`]).
/// - 지금 브랜치는 그 폴더(`cd`·`git -C`를 따라감)의 git에게 묻는다. 모르면 판단하지 않는다.
/// - `bash -c "…"`처럼 다른 셸에 넘긴 명령도 본다.
fn find_protected_push(command: &str, cwd: &mut Option<PathBuf>, depth: usize) -> Option<String> {
    for segment in split_commands(&strip_heredoc_bodies(command)) {
        let (words, _) = command_words(&segment);
        let words = strip_command_prefix(words);
        let Some(first) = words.first() else {
            continue;
        };
        let program = program_name(first);
        let args = &words[1..];
        if depth < NESTED_LIMIT
            && let Some(inner) = nested_command(&program, args)
            && let Some(found) = find_protected_push(&inner, &mut cwd.clone(), depth + 1)
        {
            return Some(found);
        }
        if program == "git"
            && let Some(reason) = push_from_protected(args, cwd.as_deref())
        {
            return Some(reason);
        }
        follow_cd(&program, args, cwd);
    }
    None
}

/// `git` 다음 단어들이 main/master에서 이름 없이 보내거나 모든 브랜치를 보내는 push면 막는 이유.
fn push_from_protected(args: &[String], cwd: Option<&Path>) -> Option<String> {
    let mut dir = cwd.map(Path::to_path_buf);
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-C" => {
                dir = args.get(i + 1).and_then(|d| target_path(dir.as_deref(), d));
                i += 2;
            }
            "-c" | "--git-dir" | "--work-tree" => i += 2,
            _ => i += 1,
        }
    }
    if args.get(i).map(String::as_str) != Some("push") {
        return None;
    }
    let rest = &args[i + 1..];
    if rest
        .iter()
        .any(|a| matches!(a.as_str(), "--all" | "--mirror" | "--branches"))
    {
        return Some(
            "FIT 안전장치: 모든 브랜치를 보내는 push(--all·--mirror)는 main/master도 보내서 할 수 없습니다. 보낼 세션 브랜치 이름을 적으세요."
                .to_string(),
        );
    }
    let targets: Vec<&str> = rest
        .iter()
        .filter(|a| !a.starts_with('-'))
        .skip(1)
        .map(String::as_str)
        .collect();
    if !targets.is_empty() && !targets.iter().any(|t| matches!(*t, "HEAD" | "@")) {
        return None;
    }
    let branch = current_branch(dir.as_deref()?)?;
    PROTECTED_BRANCHES.contains(&branch.as_str()).then(|| {
        format!(
            "FIT 안전장치: 지금 브랜치가 {branch}라서 대상을 적지 않은 push도 {branch}로 갑니다. 작업은 세션 브랜치(fit/…)에 남기고, 합치기는 사람이 합니다."
        )
    })
}

/// 폴더의 지금 브랜치 이름 (분리된 HEAD거나 git 폴더가 아니면 None).
fn current_branch(dir: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|branch| !branch.is_empty())
}

/// 명령 한 토막을 단어와 내보내기(`>`, `>>`) 대상으로 나눈다. 따옴표는 벗기고 `$`·`%`는 그대로 둔다.
/// `2>`·`*>`의 앞 숫자(파일 번호), `>&2`, `<` 입력 파일·heredoc 구분자는 단어로 치지 않는다.
fn command_words(segment: &str) -> (Vec<String>, Vec<String>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Next {
        Word,
        Redirect,
        Input,
    }
    fn push(word: &mut String, next: &mut Next, words: &mut Vec<String>, out: &mut Vec<String>) {
        if word.is_empty() {
            return;
        }
        let word = std::mem::take(word);
        match *next {
            Next::Word => words.push(word),
            Next::Redirect => out.push(word),
            Next::Input => {}
        }
        *next = Next::Word;
    }
    let (mut words, mut redirects) = (Vec::new(), Vec::new());
    let mut current = String::new();
    let mut next = Next::Word;
    let mut quote: Option<char> = None;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None => match c {
                '"' | '\'' => quote = Some(c),
                '>' => {
                    if current.chars().all(|d| d.is_ascii_digit() || d == '*') {
                        current.clear();
                    }
                    push(&mut current, &mut next, &mut words, &mut redirects);
                    while matches!(chars.peek(), Some('>' | '|')) {
                        chars.next();
                    }
                    if chars.peek() == Some(&'&') {
                        chars.next();
                        while chars
                            .peek()
                            .is_some_and(|d| d.is_ascii_digit() || *d == '-')
                        {
                            chars.next();
                        }
                    } else {
                        next = Next::Redirect;
                    }
                }
                '<' => {
                    push(&mut current, &mut next, &mut words, &mut redirects);
                    while matches!(chars.peek(), Some('<' | '-')) {
                        chars.next();
                    }
                    next = Next::Input;
                }
                c if c.is_whitespace() || matches!(c, '(' | ')' | '`') => {
                    push(&mut current, &mut next, &mut words, &mut redirects)
                }
                c => current.push(c),
            },
        }
    }
    push(&mut current, &mut next, &mut words, &mut redirects);
    (words, redirects)
}

/// 명령 앞에 붙는 것(`sudo`, `env`, `VAR=값` …)을 떼어 낸다.
fn strip_command_prefix(words: Vec<String>) -> Vec<String> {
    let skip = words
        .iter()
        .take_while(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "sudo" | "env" | "command" | "builtin" | "exec" | "nohup" | "time" | "nice"
            ) || (!w.starts_with(['-', '=']) && w.contains('='))
        })
        .count();
    words.into_iter().skip(skip).collect()
}

/// `bash -c "…"`, `powershell -Command …`, `cmd /c …` 안에 든 명령.
fn nested_command(program: &str, args: &[String]) -> Option<String> {
    let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    match program {
        // `-c`, `-lc`처럼 붙여 쓴 것도. 명령은 바로 다음 단어 하나다.
        "bash" | "sh" | "zsh" | "dash" => {
            let at = lower
                .iter()
                .position(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'))?;
            args.get(at + 1).cloned()
        }
        // PowerShell·cmd는 뒤의 단어를 모두 이어 한 명령으로 본다.
        "powershell" | "pwsh" => {
            let at = lower
                .iter()
                .position(|a| a.len() >= 2 && "-command".starts_with(a.as_str()))?;
            Some(args[at + 1..].join(" ")).filter(|c| !c.is_empty())
        }
        "cmd" => {
            let at = lower.iter().position(|a| a == "/c" || a == "/k")?;
            Some(args[at + 1..].join(" ")).filter(|c| !c.is_empty())
        }
        _ => None,
    }
}

/// 파일을 만들거나 고치거나 지우는 명령이 경로 인자를 어떻게 받는지.
#[derive(Clone, Copy, PartialEq)]
enum Writes {
    /// 경로 인자 모두 (`rm a b`, `mkdir`, `mv`는 원래 파일도 지운다).
    All,
    /// 첫 경로 인자 (`Set-Content <파일> <내용>`).
    First,
    /// 복사해 넣을 곳: `-Destination` 또는 마지막 인자 (`cp <원본> <대상>`).
    Last,
    /// `sed -i`일 때만, 스크립트를 뺀 파일 인자.
    SedInPlace,
}

fn write_kind(program: &str) -> Option<Writes> {
    Some(match program {
        "rm" | "del" | "erase" | "rmdir" | "rd" | "unlink" | "shred" | "truncate"
        | "remove-item" | "ri" | "mkdir" | "md" | "touch" | "new-item" | "ni" | "mv" | "move"
        | "move-item" | "mi" | "tee" => Writes::All,
        "out-file" | "set-content" | "add-content" | "clear-content" | "tee-object"
        | "rename-item" | "rni" | "ren" | "rename" => Writes::First,
        "cp" | "copy" | "copy-item" | "cpi" | "xcopy" | "ln" => Writes::Last,
        "sed" => Writes::SedInPlace,
        _ => return None,
    })
}

/// cmd 명령은 `/s`, `/q:a`처럼 `/`로 옵션을 받는다.
fn is_cmd_program(program: &str) -> bool {
    matches!(
        program,
        "del"
            | "erase"
            | "rd"
            | "rmdir"
            | "md"
            | "mkdir"
            | "copy"
            | "xcopy"
            | "move"
            | "ren"
            | "rename"
    )
}

/// PowerShell 매개변수 중 경로를 받는 것과, 경로가 아닌 값을 받는 것 (값을 경로로 오해하지 않게).
const PATH_PARAMS: &[&str] = &[
    "-path",
    "-literalpath",
    "-lp",
    "-pspath",
    "-filepath",
    "-destination",
];
const VALUE_PARAMS: &[&str] = &[
    "-value",
    "-inputobject",
    "-itemtype",
    "-type",
    "-encoding",
    "-filter",
    "-include",
    "-exclude",
    "-name",
    "-newname",
    "-stream",
    "-target",
    "-erroraction",
    "-ea",
    "-width",
    "-delimiter",
    "-credential",
];

fn is_option(arg: &str, cmd_style: bool) -> bool {
    (arg.len() > 1 && arg.starts_with('-'))
        || (cmd_style && cfg!(windows) && {
            let rest = arg.strip_prefix('/').unwrap_or_default();
            let mut chars = rest.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '?')
                && matches!(chars.next(), None | Some(':'))
        })
}

/// 명령이 만들거나 고치거나 지우는 경로 인자들 (경로로 풀기 전 글자 그대로).
fn written_paths(program: &str, args: &[String]) -> Vec<String> {
    let Some(kind) = write_kind(program) else {
        return Vec::new();
    };
    let cmd_style = is_cmd_program(program);
    let (mut positional, mut named) = (Vec::new(), Vec::new());
    let mut destination = None;
    let (mut in_place, mut script_given) = (false, false);
    let mut options_done = false;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if options_done || !is_option(arg, cmd_style) {
            positional.push(arg.clone());
            continue;
        }
        if arg == "--" {
            options_done = true;
            continue;
        }
        let (name, inline) = match arg.split_once([':', '=']) {
            Some((name, value)) => (name.to_ascii_lowercase(), Some(value.to_string())),
            None => (arg.to_ascii_lowercase(), None),
        };
        let path_param = PATH_PARAMS.contains(&name.as_str());
        let sed_script = kind == Writes::SedInPlace
            && matches!(name.as_str(), "-e" | "--expression" | "-f" | "--file");
        if path_param || sed_script || VALUE_PARAMS.contains(&name.as_str()) {
            let value = inline.or_else(|| {
                i += 1;
                args.get(i - 1).cloned()
            });
            script_given |= sed_script;
            match value {
                Some(value) if name == "-destination" => destination = Some(value),
                Some(value) if path_param => named.push(value),
                _ => {}
            }
            continue;
        }
        if kind == Writes::SedInPlace && (name.starts_with("-i") || name == "--in-place") {
            in_place = true;
        }
    }
    match kind {
        Writes::All => named
            .into_iter()
            .chain(positional)
            .chain(destination)
            .collect(),
        Writes::First => named
            .into_iter()
            .chain(positional.into_iter().take(1))
            .collect(),
        // `-Path`는 원본이다. 원본을 이름으로 주면 첫 위치 인자가 대상이다 (PowerShell).
        Writes::Last => {
            let target = match destination {
                Some(destination) => Some(destination),
                None if !named.is_empty() => positional.into_iter().next(),
                None if positional.len() >= 2 => positional.pop(),
                None => None,
            };
            target.into_iter().collect()
        }
        Writes::SedInPlace if in_place => positional
            .into_iter()
            .skip(if script_given { 0 } else { 1 })
            .collect(),
        Writes::SedInPlace => Vec::new(),
    }
}

/// 명령 속 경로 글자를 실제 경로로. 판단할 수 없으면(모르는 변수, 지금 폴더를 모르는 상대 경로) None.
/// - 버리는 곳(`/dev/null`, `nul`, `$null`)은 None.
/// - `~`·`$HOME`·`$env:USERPROFILE`·`%USERPROFILE%` → 홈, `$TMPDIR`·`$env:TEMP`·`%TEMP%` 등 → 임시 폴더.
/// - 이름 패턴(`*`, `?`, `[`)은 그 앞까지만 본다: `../out/*.txt` → `../out/`.
/// - Windows: Git Bash 경로 `/c/…`(`/cygdrive/c/…`, `/mnt/c/…`) → `C:/…`, `/tmp` → 임시 폴더.
fn target_path(cwd: Option<&Path>, word: &str) -> Option<PathBuf> {
    let word = word.trim();
    let lower = word.to_ascii_lowercase();
    if word.is_empty()
        || matches!(
            lower.as_str(),
            "/dev/null" | "/dev/stdout" | "/dev/stderr" | "nul" | "nul:" | "con" | "$null"
        )
    {
        return None;
    }
    let expanded = expand_known_vars(word)?;
    let cut = expanded
        .find(['*', '?', '['])
        .map_or(expanded.as_str(), |at| &expanded[..at]);
    let mapped = unix_style_path(cut);
    let path = Path::new(&mapped);
    if path.has_root() || path.is_absolute() {
        return Some(resolve(cwd.unwrap_or(Path::new("/")), &mapped));
    }
    Some(resolve(cwd?, &mapped))
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// 홈·임시 폴더 변수만 풀고, 그 밖의 변수·명령 끼워 넣기가 남으면 None.
fn expand_known_vars(word: &str) -> Option<String> {
    let home = home_dir();
    let temp = Some(std::env::temp_dir());
    // 긴 이름을 먼저 (`$tmpdir`이 `$tmp`보다 앞).
    let table = [
        ("${home}", &home),
        ("$home", &home),
        ("$env:userprofile", &home),
        ("$env:home", &home),
        ("%userprofile%", &home),
        ("~", &home),
        ("${tmpdir}", &temp),
        ("$tmpdir", &temp),
        ("$temp", &temp),
        ("$tmp", &temp),
        ("$env:temp", &temp),
        ("$env:tmp", &temp),
        ("%temp%", &temp),
        ("%tmp%", &temp),
    ];
    let lower = word.to_ascii_lowercase();
    let mut expanded = word.to_string();
    for (var, base) in table {
        if lower.starts_with(var)
            && matches!(word[var.len()..].chars().next(), None | Some('/' | '\\'))
        {
            let base = base.as_ref()?;
            expanded = format!("{}{}", base.to_string_lossy(), &word[var.len()..]);
            break;
        }
    }
    (!expanded.contains(['$', '%', '`'])).then_some(expanded)
}

/// Windows에서 Git Bash 꼴 경로를 Windows 경로로. 다른 운영체제는 그대로.
fn unix_style_path(path: &str) -> String {
    if !cfg!(windows) {
        return path.to_string();
    }
    if path == "/tmp" || path.starts_with("/tmp/") {
        return format!("{}{}", std::env::temp_dir().to_string_lossy(), &path[4..]);
    }
    for prefix in ["/cygdrive/", "/mnt/", "/"] {
        if let Some(rest) = path.strip_prefix(prefix) {
            let mut chars = rest.chars();
            if let Some(drive) = chars.next().filter(char::is_ascii_alphabetic) {
                let after = chars.as_str();
                if after.is_empty() || after.starts_with('/') {
                    return format!(
                        "{}:/{}",
                        drive.to_ascii_uppercase(),
                        after.trim_start_matches('/')
                    );
                }
            }
        }
    }
    path.to_string()
}

/// heredoc 본문(`<<EOF` 다음 줄부터 `EOF` 줄까지)을 뺀 명령.
fn strip_heredoc_bodies(command: &str) -> String {
    let mut out = String::new();
    let mut waiting: Vec<String> = Vec::new();
    for line in command.lines() {
        if let Some(end) = waiting.first() {
            if line.trim() == end {
                waiting.remove(0);
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        waiting = heredoc_delimiters(line);
    }
    out
}

/// 한 줄에서 여는 heredoc들의 끝 표시 (`<<EOF`, `<<-'EOF'`, `<< "END"`). `<<<`(here-string)는 아니다.
fn heredoc_delimiters(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut found = Vec::new();
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '<' && chars.get(i) == Some(&'<') => {
                if chars.get(i + 1) == Some(&'<') {
                    i += 2;
                    continue;
                }
                i += 1;
                if chars.get(i) == Some(&'-') {
                    i += 1;
                }
                while chars.get(i).is_some_and(|c| c.is_whitespace()) {
                    i += 1;
                }
                let mut word = String::new();
                let mut inner: Option<char> = None;
                while let Some(&c) = chars.get(i) {
                    match inner {
                        Some(q) if c == q => inner = None,
                        Some(_) => word.push(c),
                        None if c == '"' || c == '\'' => inner = Some(c),
                        None if c.is_whitespace() || ";|&<>()".contains(c) => break,
                        None if c == '\\' => {}
                        None => word.push(c),
                    }
                    i += 1;
                }
                let identifier = word
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphabetic() || c == '_')
                    && word.chars().all(|c| c.is_alphanumeric() || c == '_');
                if identifier {
                    found.push(word);
                }
            }
            None => {}
        }
    }
    found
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

/// `fit guard`가 도구 호출 하나에 내리는 판단 ([ADR-0014](../../docs/adr/0014-guard-hard-rules-only.md)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// 끼어들지 않는다: 물을지 말지는 CLI 자체 권한 모드(claude `auto`·Shift+Tab, codex 승인 정책)가 정한다.
    Pass,
    /// FIT가 허락한다: FIT 자신의 기억 카드 명령([`is_fit_memory_command`])만.
    /// claude에는 허락으로 답해 다시 묻지 않게 한다 ([`ALLOW_REASON`]).
    Allow,
    /// 막는다 (이유): 규칙 1~3 ([`check`]).
    Block(String),
}

/// FIT가 허락한 것을 claude에 허락으로 답할 때 붙이는 이유.
pub const ALLOW_REASON: &str =
    "FIT 안전장치: FIT 기억 카드 명령(memory read·search·propose)이라 허락했어요.";

/// 도구 호출 판단: 규칙 1~3([`check`])에 걸리면 막고, 그 밖에는 끼어들지 않는다 ([`GuardDecision::Pass`]).
/// FIT는 일반 도구·명령을 묻거나 대신 허락하지 않는다 — 물을지는 CLI 자체 권한 모드에 맡긴다 (ADR-0014).
/// 예외: FIT 자신의 기억 카드 명령은 허락한다 (FIT가 세션 시작 때 쓰라고 알려 주는 명령이라).
pub fn decide(payload: &Value, worktree: &Path) -> GuardDecision {
    if let Some(reason) = check(payload, worktree) {
        return GuardDecision::Block(reason);
    }
    let fit_memory = payload["tool_name"] == "Bash"
        && payload["tool_input"]["command"]
            .as_str()
            .is_some_and(is_fit_memory_command);
    if fit_memory {
        GuardDecision::Allow
    } else {
        GuardDecision::Pass
    }
}

/// 사람을 기다리지 않는 세션(오케스트레이션 작업자·검토 담당)에서 CLI가 사람에게 허락을 물을 때 돌려보내며 하는 말.
/// FIT는 그 도구 호출을 "미룬 명령"으로 남기고, 사람이 합치기 전에(Gate 2) 본다.
pub fn no_wait_reply(reason: &str) -> String {
    format!(
        "{} — 오케스트레이션 작업자는 사람을 기다리지 않아서 FIT가 실행하지 않았어요. 이 명령 없이 할 수 있는 방법으로 계속하고, 꼭 필요하면 마지막 답에 그 명령과 이유를 적으세요 (사람이 합치기 전에 봐요).",
        reason.trim().trim_end_matches('.')
    )
}

/// 사람을 기다리지 않는 세션이 선택지 질문(`AskUserQuestion`)을 하려 할 때 돌려보내며 하는 말.
pub const NO_WAIT_QUESTION: &str = "FIT: 오케스트레이션 작업자는 사람에게 묻지 않아요. 가장 그럴듯한 쪽으로 정해서 계속하고, 무엇을 정했는지 마지막 답에 적으세요 (사람이 합치기 전에 봐요).";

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

/// 단어의 프로그램 이름 (경로·확장자를 떼고 소문자).
fn program_name(word: &str) -> String {
    Path::new(word)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 명령 전체가 진짜 FIT 실행 파일의 `memory …` 한 줄뿐이면(다른 명령을 잇거나 내보내기·끼워 넣기가 없으면) `memory` 뒤 인자.
fn fit_memory_args(command: &str) -> Option<Vec<String>> {
    let segments = split_commands(command);
    let [segment] = segments.as_slice() else {
        return None;
    };
    if has_unquoted(command, &['>', '`']) || command.contains("$(") {
        return None;
    }
    let words = shell_words(segment);
    (words.len() >= 3 && is_fit_exe(&words[0]) && words[1] == "memory").then(|| words[2..].to_vec())
}

/// FIT 자신의 기억 카드 명령(`memory read|search|propose`) 한 줄인지. 세션 시작 때 넣은 글에 이 경로로 적혀 있다.
/// 제안은 저장소를 바꾸지 않고, 사람이 남기기를 눌러야 카드가 된다 (ADR-0008).
pub fn is_fit_memory_command(command: &str) -> bool {
    fit_memory_args(command)
        .is_some_and(|args| matches!(args[0].as_str(), "read" | "search" | "propose"))
}

/// 명령 전체가 진짜 FIT 실행 파일의 `memory propose` 한 줄뿐이면 `propose` 뒤 인자.
/// agy 터미널 sandbox는 localhost를 막아서 `fit agy-hook`이 이 제안을 sandbox 밖에서 대신 보낸다.
pub fn fit_memory_propose_args(command: &str) -> Option<Vec<String>> {
    fit_memory_args(command)
        .filter(|args| args[0] == "propose")
        .map(|args| args[1..].to_vec())
}

/// 지금 실행 중인 FIT 실행 파일인지 (안전장치는 `fit.exe guard`·`agy-hook` 안에서 돈다).
/// 이름만 같은 다른 프로그램(에이전트가 만든 `fit.bat`, PATH의 다른 `fit`)은 아니다.
fn is_fit_exe(word: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let normalize = |path: &Path| {
        let text = dunce::simplified(path).to_string_lossy().replace('\\', "/");
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    let mut candidate = PathBuf::from(word);
    if !candidate.is_absolute() {
        return false;
    }
    if cfg!(windows) && candidate.extension().is_none() {
        candidate.set_extension("exe");
    }
    normalize(&candidate) == normalize(&exe)
}

/// 명령 전체의 종료 코드가 테스트의 종료 코드인지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestExit {
    /// 테스트가 마지막이거나 뒤에 `&&`로만 이어진다 (`cargo test`, `cd x && npm test`).
    Counts,
    /// 뒤의 명령이 종료 코드를 가린다 (`cargo test | tail`, `npm test; echo`, `pytest || true`).
    Hidden,
}

/// 테스트를 돌리는 명령이면 그 종료 코드를 믿을 수 있는지. 테스트가 아니면 None.
pub fn test_command(command: &str) -> Option<TestExit> {
    let parts = split_with_operators(command);
    let last_test = parts
        .iter()
        .rposition(|(segment, _)| is_test_segment(segment))?;
    let counts = parts[last_test..]
        .iter()
        .all(|(_, operator)| matches!(*operator, "&&" | ""));
    Some(if counts {
        TestExit::Counts
    } else {
        TestExit::Hidden
    })
}

/// 테스트를 돌리는 명령인지 (`&&`·`|`로 이은 명령 중 하나라도). 빌드·검사(`cargo build`, `clippy`)는 테스트가 아니다.
pub fn is_test_command(command: &str) -> bool {
    test_command(command).is_some()
}

fn is_test_segment(segment: &str) -> bool {
    let words = strip_command_prefix(command_words(segment).0);
    let Some(first) = words.first() else {
        return false;
    };
    let program = Path::new(first)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
    // 옵션(`-q`, `+nightly`)을 건너뛴 하위 명령
    let mut plain = args.iter().copied().filter(|a| !a.starts_with(['-', '+']));
    let (sub, next) = (
        plain.next().unwrap_or_default(),
        plain.next().unwrap_or_default(),
    );
    match program.as_str() {
        "cargo" => matches!(sub, "test" | "t" | "nextest"),
        "npm" | "pnpm" | "yarn" | "bun" => {
            matches!(sub, "test" | "t" | "jest" | "vitest" | "mocha")
                || (sub == "run" && next.starts_with("test"))
        }
        "npx" | "pnpx" | "bunx" => matches!(sub, "jest" | "vitest" | "mocha"),
        "jest" | "vitest" | "mocha" | "pytest" => true,
        // node 기본 테스트 실행기 (`node --test`, `node --test calc.test.js`)
        "node" => is_node_test(&args),
        "go" | "deno" => sub == "test",
        "python" | "python3" | "py" => args
            .windows(2)
            .any(|w| w[0] == "-m" && matches!(w[1], "pytest" | "unittest")),
        "dotnet" => sub == "test",
        "mvn" | "mvnw" => matches!(sub, "test" | "verify"),
        "gradle" | "gradlew" => matches!(sub, "test" | "check"),
        _ => false,
    }
}

/// `node --test …`: 스크립트 이름보다 앞에 `--test`가 있다 (`node app.js --test`는 앱에 넘기는 인자).
fn is_node_test(args: &[&str]) -> bool {
    args.iter()
        .take_while(|a| a.starts_with('-'))
        .any(|a| *a == "--test")
}

/// Bash 명령 검사: 비밀 파일 언급, 위험한 git push. `bash -c "…"`처럼 다른 셸에 넘긴 명령도 본다.
pub fn check_command(command: &str) -> Option<String> {
    check_command_at(command, 0)
}

fn check_command_at(command: &str, depth: usize) -> Option<String> {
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
        if depth < NESTED_LIMIT {
            let (plain, _) = command_words(&segment);
            let plain = strip_command_prefix(plain);
            if let Some(first) = plain.first()
                && let Some(inner) = nested_command(&program_name(first), &plain[1..])
                && let Some(reason) = check_command_at(&inner, depth + 1)
            {
                return Some(reason);
            }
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
    if let Some(home) = home_dir() {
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

/// `&&`, `||`, `;`, `|`, `&`, 줄바꿈으로 명령을 나눈다 (따옴표 안은 나누지 않는다).
fn split_commands(command: &str) -> Vec<String> {
    split_with_operators(command)
        .into_iter()
        .map(|(segment, _)| segment)
        .collect()
}

/// [`split_commands`]처럼 나누고, 토막마다 뒤에 온 이음 기호를 같이 돌려준다 (마지막은 `""`).
/// 내보내기의 `2>&1`·`>&2`·`&>`·`>|`는 이음 기호가 아니다.
fn split_with_operators(command: &str) -> Vec<(String, &'static str)> {
    let mut parts: Vec<(String, &'static str)> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    // 빈 토막(`a &&` 다음 줄바꿈)은 버리고 앞 토막의 기호를 그대로 둔다.
    let mut finish = |current: &mut String, operator: &'static str| {
        if !current.trim().is_empty() {
            parts.push((std::mem::take(current), operator));
        }
        current.clear();
    };
    while let Some(c) = chars.next() {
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
            (None, '&') if current.ends_with('>') || chars.peek() == Some(&'>') => current.push(c),
            (None, '|') if current.ends_with('>') => current.push(c),
            (None, '&' | '|') if chars.peek() == Some(&c) => {
                chars.next();
                finish(&mut current, if c == '&' { "&&" } else { "||" });
            }
            (None, '&') => finish(&mut current, "&"),
            (None, '|') => finish(&mut current, "|"),
            (None, ';') => finish(&mut current, ";"),
            (None, '\n') => finish(&mut current, "\n"),
            (None, _) => current.push(c),
        }
    }
    finish(&mut current, "");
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
