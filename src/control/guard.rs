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
//!   4. 그 밖의 셸 명령 중 자동 허락 목록에 없는 것(삭제·설치·`>` 내보내기 등)은 사람 확인([`decide`]):
//!      claude는 터미널에 허락 창을 띄우고(`permissionDecision: ask`), codex는 실행하지 않고 사람에게 물어보라고 돌려보낸다.
//!      사람을 기다리지 않는 세션(오케스트레이션 작업자·검토 담당)은 사람 확인 대신 돌려보낸다([`no_wait_reply`]).
//!      - 자동 허락 목록: 읽기·테스트·빌드·버전 확인, 작업 폴더 안으로 가는 `cd`·`mkdir`, 파일을 만들지 않는 내보내기
//!        (`2>&1`, `>/dev/null` 등), `for … do … done`처럼 안의 명령이 모두 자동 허락인 셸 문법,
//!        FIT 실행 파일의 `memory read|search|propose`(제안은 사람이 나중에 승인한다).
//!      - 프로젝트에서 사람이 허락한 명령([`check_allow_rule`], ADR-0011)도 자동 허락이다. 규칙 1~3과 `>`·`$(…)` 검사가 먼저다.
//!      - 자동 허락이면 claude에는 허락으로 답한다([`GuardDecision::Allow`]) — claude 자기 권한 모드가 다시 묻지 않게.
//! - 한계: 명령은 이름과 모양으로만 나눈다. 자동 허락 명령(테스트·빌드)이 실행하는 스크립트 안까지는 보지 않는다.
//!   셸 명령의 경로도 글자로만 푼다 — 모르는 변수(`$OUT`), 스크립트(`python x.py`)·다운로드(`curl -o`)가 쓰는 파일은 못 본다
//!   (그런 명령은 자동 허락이 아니라 사람 확인으로 간다).

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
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
/// - 변수로 된 경로는 홈·임시 폴더만 풀고 나머지는 판단하지 않는다 (그런 명령도 [`classify_command`]가 사람 확인으로 보낸다).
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

/// `fit guard`가 도구 호출 하나에 내리는 판단.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// 끼어들지 않는다 (CLI 자체 권한 설정대로).
    Pass,
    /// FIT가 허락한다: 자동 허락 목록·프로젝트 허락 명령, 또는 세션 권한 모드가 묻지 않는 것.
    /// claude에는 허락으로 답해 다시 묻지 않게 한다 ([`ALLOW_REASON`]).
    Allow,
    /// 사람에게 확인받아야 한다 (이유).
    Ask(String),
    /// 막는다 (이유).
    Block(String),
}

/// FIT가 허락한 것을 claude에 허락으로 답할 때 붙이는 이유.
pub const ALLOW_REASON: &str = "FIT 안전장치: 자동 허락 목록(읽기·테스트·빌드·프로젝트에서 허락한 명령)이나 세션 권한 모드로 허락했어요.";

/// 세션 권한 모드: 사람이 세션마다 고른다 ([ADR-0012](../../docs/adr/0012-session-permission-modes.md)).
/// 어느 모드든 규칙 1~3(작업 폴더 밖 수정·비밀 파일·main/강제 push)은 먼저 막는다 ([`check`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PermissionMode {
    /// 승인 요청: 파일 수정과 자동 허락 목록 밖 명령을 사람에게 묻는다.
    Ask,
    /// 편집 허용 (기본): 작업 폴더 안 파일 수정은 허락하고, 자동 허락 목록 밖 명령은 묻는다.
    #[default]
    AcceptEdits,
    /// 대신 승인: 위험한 명령([`auto_ask_reason`] — 지우기·되돌리기 어려운 git·설치·네트워크·시스템·
    /// 보이지 않는 명령 실행)만 묻고 나머지는 FIT가 규칙으로 대신 허락한다.
    Auto,
    /// 전체 액세스: 규칙 1~3 말고는 묻지 않는다. CLI 스스로의 허락 요청도 FIT가 허락한다.
    Full,
}

impl PermissionMode {
    /// 화면과 기록에 쓰는 이름.
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "승인 요청",
            Self::AcceptEdits => "편집 허용",
            Self::Auto => "대신 승인",
            Self::Full => "전체 액세스",
        }
    }
}

/// 파일을 고치는 도구인지 (claude 파일 도구, codex `apply_patch`. agy 파일 도구는 hook에서 `Write`로 바뀌어 온다).
pub fn is_edit_tool(tool: &str) -> bool {
    tool == "apply_patch" || WRITE_TOOLS.iter().any(|(name, _)| *name == tool)
}

/// 도구 호출 판단: 막을 것([`check`]) → 세션 권한 모드(`mode`)와 Bash 명령 구분([`classify_command_in`])으로
/// 허락·사람 확인·끼어들지 않음을 정한다.
/// - `allowed`: 이 세션 프로젝트에서 사람이 허락한 명령 ([`check_allow_rule`]로 걸러 둔 것).
/// - 파일 수정: 승인 요청이면 사람 확인, 나머지 모드는 허락 (작업 폴더 밖은 이미 막았다).
/// - Bash: 자동 허락이면 허락. 아니면 승인 요청·편집 허용은 사람 확인, 대신 승인은 위험한 명령만 사람 확인,
///   전체 액세스는 허락.
/// - 그 밖의 도구(읽기 등): 전체 액세스만 허락, 나머지는 CLI 설정대로.
pub fn decide(
    payload: &Value,
    worktree: &Path,
    allowed: &[String],
    mode: PermissionMode,
) -> GuardDecision {
    if let Some(reason) = check(payload, worktree) {
        return GuardDecision::Block(reason);
    }
    let tool = payload["tool_name"].as_str().unwrap_or_default();
    if is_edit_tool(tool) {
        return match mode {
            PermissionMode::Ask => GuardDecision::Ask(format!(
                "FIT 안전장치: 승인 요청 모드라 파일 수정은 사람이 확인해요 — {tool} {}",
                edit_target(&payload["tool_input"])
            )),
            _ => GuardDecision::Allow,
        };
    }
    let Some(command) = payload["tool_input"]["command"]
        .as_str()
        .filter(|_| tool == "Bash")
    else {
        return match mode {
            PermissionMode::Full => GuardDecision::Allow,
            _ => GuardDecision::Pass,
        };
    };
    match classify_command_in(command, Some(worktree), allowed) {
        CommandVerdict::Allow => GuardDecision::Allow,
        CommandVerdict::Block(reason) => GuardDecision::Block(reason),
        CommandVerdict::Ask(why) => match mode {
            PermissionMode::Ask | PermissionMode::AcceptEdits => {
                GuardDecision::Ask(format!("{ASK_PREFIX}{why}"))
            }
            PermissionMode::Auto => match auto_ask_reason(command) {
                Some(why) => GuardDecision::Ask(format!("{ASK_PREFIX}{why}")),
                None => GuardDecision::Allow,
            },
            PermissionMode::Full => GuardDecision::Allow,
        },
    }
}

/// 파일 도구가 고치려는 곳 (사람 확인 이유에 붙인다).
fn edit_target(input: &Value) -> String {
    ["file_path", "notebook_path", "path"]
        .iter()
        .find_map(|field| input[*field].as_str())
        .map(str::to_string)
        .or_else(|| {
            input["command"]
                .as_str()
                .map(|patch| patch_paths(patch).join(", "))
        })
        .unwrap_or_default()
}

/// 사람 확인 이유의 앞머리 (세션 기록은 이 부분을 떼고 보여 준다).
pub const ASK_PREFIX: &str = "FIT 안전장치: 사람 확인이 필요한 명령입니다 — ";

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

/// 명령 3단계 구분: 막을 것([`check_command`]) → 자동 허락 목록 → 나머지는 사람 확인.
/// - 파일로 내보내기(`>`)나 명령 끼워 넣기(`$(…)`, 백틱)가 있으면 사람 확인. 파일을 만들지 않는 내보내기는 뺀다
///   ([`strip_harmless_redirects`]).
/// - `&&`, `|`, `;` 등으로 이은 명령은 하나하나가 모두 자동 허락 대상이어야 자동 허락.
/// - 작업 폴더를 모르면 `cd`·`mkdir`는 상대 경로(`..` 없이)만 자동 허락이다. 알면 [`classify_command_in`].
pub fn classify_command(command: &str) -> CommandVerdict {
    classify_command_in(command, None, &[])
}

/// [`classify_command`]에 작업 폴더와 프로젝트에서 허락한 명령(`allowed`)을 알려 준 판단.
/// 작업 폴더 안으로 가는 `cd`·`mkdir`는 절대 경로여도 자동 허락.
pub fn classify_command_in(
    command: &str,
    worktree: Option<&Path>,
    allowed: &[String],
) -> CommandVerdict {
    if let Some(reason) = check_command(command) {
        return CommandVerdict::Block(reason);
    }
    if command.trim().is_empty() {
        return CommandVerdict::Ask("빈 명령입니다".to_string());
    }
    let command = strip_harmless_redirects(command);
    if has_unquoted(&command, &['>', '`']) || command.contains("$(") {
        return CommandVerdict::Ask(
            "파일로 내보내거나 다른 명령 결과를 끼워 넣는 명령입니다".to_string(),
        );
    }
    for segment in split_commands(&command) {
        let words = shell_words(&segment);
        let words = without_shell_keyword(&words);
        let allowed_by_rule = allowed.iter().any(|rule| rule_matches(rule, words));
        if !allowed_by_rule && !is_auto_allowed(words, worktree) {
            return CommandVerdict::Ask(format!("자동 허락 목록에 없는 명령: {}", segment.trim()));
        }
    }
    CommandVerdict::Allow
}

/// 셸 문법 낱말을 떼고 그 안의 명령만 (`do cat "$f"` → `cat "$f"`, `if [ -f x ]` → `[ -f x ]`).
/// `for 변수 in 목록`과 홀로 선 `done`·`fi`·`esac`·`{`·`}`는 명령이 없다 (목록 안 명령 끼워 넣기는 앞에서 이미 사람 확인).
fn without_shell_keyword(words: &[String]) -> &[String] {
    match words.first().map(String::as_str) {
        Some("for") => &[],
        Some("do" | "then" | "else" | "elif" | "if" | "while" | "until" | "!") => {
            without_shell_keyword(&words[1..])
        }
        Some("done" | "fi" | "esac" | "{" | "}") if words.len() == 1 => &[],
        _ => words,
    }
}

/// 프로젝트에서 허락한 명령 하나가 명령 토막에 맞는지: 앞 단어부터 차례로 같다.
/// 첫 단어는 프로그램 이름으로 비교한다 (`node` = `node.exe` = `C:/tools/node`). 나머지는 글자 그대로.
fn rule_matches(rule: &str, words: &[String]) -> bool {
    let rule = shell_words(rule);
    match (rule.first(), words.first()) {
        (Some(first), Some(word)) => {
            words.len() >= rule.len()
                && program_name(first) == program_name(word)
                && rule[1..] == words[1..rule.len()]
        }
        _ => false,
    }
}

/// 단어의 프로그램 이름 (경로·확장자를 떼고 소문자).
fn program_name(word: &str) -> String {
    Path::new(word)
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 프로젝트 허락 명령 개수·길이 상한.
pub const ALLOW_RULES_MAX: usize = 50;
pub const ALLOW_RULE_CHARS: usize = 200;

/// 허락 명령으로 쓸 수 없는 프로그램: 셸과 다른 명령을 대신 돌리는 것 (허락하면 그 안에서 무엇이든 돈다).
const RULE_FORBIDDEN_PROGRAMS: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "dash",
    "fish",
    "cmd",
    "powershell",
    "pwsh",
    "sudo",
    "env",
    "command",
    "builtin",
    "exec",
    "eval",
    "source",
    "nohup",
    "time",
    "nice",
    "xargs",
];

/// 프로젝트 허락 명령 하나를 검사하고 공백을 정리한다 (ADR-0011).
/// - 명령 하나의 앞부분만: `;` `|` `&` `<` `>` `$` 백틱 괄호는 안 된다 (이은 명령·끼워 넣기를 통째로 허락하지 않게).
/// - 셸·대신 돌리는 프로그램([`RULE_FORBIDDEN_PROGRAMS`])으로 시작하면 안 된다.
pub fn check_allow_rule(rule: &str) -> Result<String, String> {
    let rule = rule.split_whitespace().collect::<Vec<_>>().join(" ");
    if rule.is_empty() {
        return Err("빈 허락 명령이에요.".to_string());
    }
    if rule.chars().count() > ALLOW_RULE_CHARS {
        return Err(format!("허락 명령은 {ALLOW_RULE_CHARS}자까지예요."));
    }
    if let Some(c) = rule.chars().find(|c| ";|&<>$`(){}".contains(*c)) {
        return Err(format!(
            "허락 명령에는 `{c}`를 쓸 수 없어요. 명령 하나의 앞부분만 적어 주세요: {rule}"
        ));
    }
    let program = shell_words(&rule)
        .first()
        .map(|w| program_name(w))
        .unwrap_or_default();
    if program.is_empty() {
        return Err(format!("허락 명령에 프로그램 이름이 없어요: {rule}"));
    }
    if RULE_FORBIDDEN_PROGRAMS.contains(&program.as_str()) {
        return Err(format!(
            "`{program}`는 허락할 수 없어요. 그 안에서 어떤 명령이든 돌 수 있거든요: {rule}"
        ));
    }
    Ok(rule)
}

/// 허락 명령 목록 전체를 검사한다: 빈 줄·겹치는 것은 빼고, 하나라도 잘못이면 그 이유로 거절.
pub fn check_allow_rules(rules: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for rule in rules.iter().filter(|r| !r.trim().is_empty()) {
        let rule = check_allow_rule(rule)?;
        if !out.contains(&rule) {
            out.push(rule);
        }
    }
    if out.len() > ALLOW_RULES_MAX {
        return Err(format!("허락 명령은 {ALLOW_RULES_MAX}개까지예요."));
    }
    Ok(out)
}

/// 파일을 만들지 않는 내보내기를 뺀 명령: 출력 합치기·닫기(`2>&1`, `>&2`, `1>&-`)와
/// 버리기(`>/dev/null`, `2>/dev/null`, `&>/dev/null`, `>>/dev/null`). 따옴표 안은 그대로 둔다.
/// Windows의 `nul`·`$null`로 버리기는 넣지 않았다 (사람 확인).
fn strip_harmless_redirects(command: &str) -> String {
    let chars: Vec<char> = command.chars().collect();
    let mut out: Vec<char> = Vec::with_capacity(chars.len());
    let mut quote: Option<char> = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
        } else if c == '>'
            && let Some(end) = harmless_redirect_end(&chars, i)
        {
            // 앞에 붙은 파일 번호(`2>`)나 `&`(`&>`)는 단어 경계에서 시작할 때만 내보내기의 일부다 (`a2>…`의 `a2`는 인자).
            let mut start = out.len();
            while start > 0 && out[start - 1].is_ascii_digit() {
                start -= 1;
            }
            if start == out.len() && start > 0 && out[start - 1] == '&' {
                start -= 1;
            }
            if start == 0 || out[start - 1].is_whitespace() || ";|&(".contains(out[start - 1]) {
                out.truncate(start);
            }
            out.push(' ');
            i = end;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

/// `chars[i]`(`>`)에서 시작하는 내보내기가 파일을 만들지 않으면 그 끝 위치.
fn harmless_redirect_end(chars: &[char], i: usize) -> Option<usize> {
    let boundary =
        |k: usize| k >= chars.len() || chars[k].is_whitespace() || ";|&)".contains(chars[k]);
    let mut j = i + 1;
    let append = chars.get(j) == Some(&'>');
    if append {
        j += 1;
    }
    // 출력 합치기·닫기: `>&2`, `2>&1`, `>&-` (`>&파일`은 파일에 쓴다)
    if !append && chars.get(j) == Some(&'&') {
        let mut k = j + 1;
        if chars.get(k) == Some(&'-') {
            k += 1;
        } else {
            while chars.get(k).is_some_and(char::is_ascii_digit) {
                k += 1;
            }
        }
        return (k > j + 1 && boundary(k)).then_some(k);
    }
    while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
        j += 1;
    }
    let (target, end) = match chars.get(j) {
        Some(&q) if q == '"' || q == '\'' => {
            let close = chars[j + 1..].iter().position(|&c| c == q)? + j + 1;
            (chars[j + 1..close].iter().collect::<String>(), close + 1)
        }
        _ => {
            let mut k = j;
            while !boundary(k) && !"<>".contains(chars[k]) {
                k += 1;
            }
            (chars[j..k].iter().collect::<String>(), k)
        }
    };
    (target == "/dev/null" && boundary(end)).then_some(end)
}

/// 사람을 기다리지 않는 세션(오케스트레이션 작업자·검토 담당)이 사람 확인 명령을 쓰려 할 때 돌려보내며 하는 말.
/// FIT는 그 명령을 "미룬 명령"으로 남기고, 사람이 합치기 전에(Gate 2) 본다.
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

/// 읽기만 하는 명령 (셸 문법에 쓰는 `true`·`false`·`test`·`[`·`read` 포함).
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
    "printf",
    "tree",
    "which",
    "where",
    "sort",
    "uniq",
    "diff",
    "stat",
    "file",
    "du",
    "realpath",
    "basename",
    "dirname",
    "jq",
    "true",
    "false",
    "test",
    "[",
    "read",
    "get-childitem",
    "get-content",
    "select-string",
    "get-location",
];

/// 버전만 묻는 명령(`node -v`, `python --version`, `go version`)을 자동 허락하는 도구.
const VERSION_TOOLS: &[&str] = &[
    "node", "npm", "npx", "pnpm", "yarn", "bun", "deno", "python", "python3", "py", "pip", "pip3",
    "uv", "cargo", "rustc", "rustup", "go", "java", "javac", "dotnet", "git", "gradle", "gradlew",
    "mvn", "mvnw", "tsc", "ruby", "php",
];

/// `find`가 파일을 지우거나 다른 명령을 돌리거나 파일에 쓰는 동작.
const FIND_ACTIONS: &[&str] = &[
    "-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls",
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

/// 대신 승인([`PermissionMode::Auto`])에서도 사람에게 묻는 프로그램: (분류, 프로그램 이름들).
/// 이름은 경로·확장자를 뗀 소문자다 (`C:/bin/curl.exe` = `curl`).
const AUTO_ASK_PROGRAMS: &[(&str, &[&str])] = &[
    (
        "지우기",
        &[
            "rm",
            "rmdir",
            "rd",
            "del",
            "erase",
            "unlink",
            "shred",
            "rimraf",
            "remove-item",
            "ri",
        ],
    ),
    (
        "네트워크",
        &[
            "curl",
            "wget",
            "invoke-webrequest",
            "iwr",
            "invoke-restmethod",
            "irm",
            "start-bitstransfer",
            "scp",
            "sftp",
            "ssh",
            "rsync",
            "ftp",
            "nc",
            "ncat",
            "netcat",
            "telnet",
        ],
    ),
    (
        "설치",
        &[
            "npx", "bunx", "uvx", "pipx", "winget", "choco", "scoop", "apt", "apt-get", "yum",
            "dnf", "pacman", "brew", "snap",
        ],
    ),
    (
        "시스템·권한",
        &[
            "sudo",
            "su",
            "doas",
            "runas",
            "chmod",
            "chown",
            "chgrp",
            "icacls",
            "takeown",
            "reg",
            "regedit",
            "sc",
            "schtasks",
            "setx",
            "shutdown",
            "reboot",
            "kill",
            "taskkill",
            "pkill",
            "killall",
            "stop-process",
            "set-executionpolicy",
            "netsh",
            "diskpart",
            "format",
            "mkfs",
            "dd",
            "crontab",
            "launchctl",
            "systemctl",
            "service",
        ],
    ),
    (
        "보이지 않는 명령 실행",
        &[
            "eval",
            "invoke-expression",
            "iex",
            "xargs",
            "start-process",
            "saps",
            "start",
        ],
    ),
];

/// 패키지 관리자 중 하위 명령에 따라 묻는 것: (프로그램, 설치·지우기·배포 하위 명령).
const AUTO_ASK_PACKAGES: &[(&str, &[&str])] = &[
    (
        "npm",
        &[
            "install",
            "i",
            "ci",
            "add",
            "uninstall",
            "remove",
            "rm",
            "un",
            "update",
            "up",
            "upgrade",
            "publish",
            "unpublish",
            "link",
            "exec",
            "x",
        ],
    ),
    (
        "pnpm",
        &[
            "install",
            "i",
            "add",
            "remove",
            "rm",
            "uninstall",
            "un",
            "update",
            "up",
            "upgrade",
            "publish",
            "link",
            "dlx",
        ],
    ),
    (
        "yarn",
        &[
            "install", "add", "remove", "upgrade", "up", "publish", "link", "dlx", "global",
        ],
    ),
    (
        "bun",
        &[
            "install", "i", "add", "remove", "rm", "update", "upgrade", "publish", "link", "x",
        ],
    ),
    ("pip", &["install", "uninstall", "download"]),
    ("pip3", &["install", "uninstall", "download"]),
    ("uv", &["add", "remove", "sync", "pip", "tool"]),
    ("poetry", &["add", "remove", "install", "update", "publish"]),
    (
        "cargo",
        &[
            "install",
            "uninstall",
            "publish",
            "add",
            "remove",
            "yank",
            "login",
            "owner",
        ],
    ),
    ("go", &["install", "get"]),
    ("gem", &["install", "uninstall", "update", "push"]),
    ("composer", &["require", "remove", "install", "update"]),
    ("dotnet", &["add", "remove", "tool", "workload", "nuget"]),
    (
        "deno",
        &["install", "uninstall", "add", "remove", "publish"],
    ),
];

/// git 하위 명령 중 대신 승인에서도 묻는 것 (기록을 바꾸거나 지우거나 밖으로 보내는 것). 옵션에 따라 묻는 것은 [`auto_git_reason`].
const AUTO_ASK_GIT: &[&str] = &[
    "push",
    "rebase",
    "clean",
    "rm",
    "filter-branch",
    "filter-repo",
    "update-ref",
    "replace",
    "prune",
    "clone",
];

/// 대신 승인([`PermissionMode::Auto`])에서도 사람에게 물을 명령이면 그 이유. 규칙 코드로만 정한다:
/// - 지우기·네트워크·설치·시스템·보이지 않는 명령 실행 프로그램([`AUTO_ASK_PROGRAMS`]), 패키지 설치·배포([`AUTO_ASK_PACKAGES`]),
///   되돌리기 어려운 git([`auto_git_reason`]), 지우거나 다른 명령을 돌리는 `find`.
/// - 다른 명령 결과를 끼워 넣는 것(`$(…)`, 백틱, `<(…)`)은 안을 다 볼 수 없어 묻는다.
/// - `bash -c "…"`·`powershell -Command …`·`cmd /c …`은 안의 명령을 같은 규칙으로 본다.
///   스크립트 파일 없이 셸을 띄우거나(입력으로 명령을 받음) PowerShell `-EncodedCommand`는 묻는다.
/// - 그 밖(스크립트 실행 `node x.js`, `mv`·`cp`, 작업 폴더 안 `>` 내보내기 등)은 묻지 않는다.
///   작업 폴더 밖 쓰기·비밀 파일·main push는 이 판단 전에 막는다 ([`check`]).
pub fn auto_ask_reason(command: &str) -> Option<String> {
    auto_ask_at(command, 0)
}

fn auto_ask_at(command: &str, depth: usize) -> Option<String> {
    let command = strip_heredoc_bodies(command);
    if command.contains("$(") || command.contains("<(") || has_unquoted(&command, &['`']) {
        return Some(format!(
            "대신 승인에서도 묻는 명령(다른 명령 결과 끼워 넣기): {}",
            one_line(&command)
        ));
    }
    for segment in split_commands(&command) {
        let (words, _) = command_words(&segment);
        let words: Vec<String> = without_shell_keyword(&words).to_vec();
        let Some(first) = words.first() else {
            continue;
        };
        let asks = |kind: &str| {
            Some(format!(
                "대신 승인에서도 묻는 명령({kind}): {}",
                one_line(&segment)
            ))
        };
        // `sudo`·`doas`는 떼어 내기 전에 본다 (떼면 안의 명령만 남는다).
        if matches!(program_name(first).as_str(), "sudo" | "doas") {
            return asks("시스템·권한");
        }
        let words = strip_command_prefix(words);
        let Some(first) = words.first() else {
            continue;
        };
        let program = program_name(first);
        let args = &words[1..];
        let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
        let sub = lower.first().map(String::as_str).unwrap_or_default();
        if let Some((kind, _)) = AUTO_ASK_PROGRAMS
            .iter()
            .find(|(_, programs)| programs.contains(&program.as_str()))
        {
            return asks(kind);
        }
        if matches!(
            program.as_str(),
            "bash" | "sh" | "zsh" | "dash" | "fish" | "cmd" | "powershell" | "pwsh"
        ) {
            let encoded = matches!(program.as_str(), "powershell" | "pwsh")
                && lower
                    .iter()
                    .any(|a| a.len() >= 2 && "-encodedcommand".starts_with(a.as_str()));
            if encoded {
                return asks("보이지 않는 명령 실행");
            }
            match nested_command(&program, args) {
                Some(inner) if depth < NESTED_LIMIT => {
                    if let Some(reason) = auto_ask_at(&inner, depth + 1) {
                        return Some(reason);
                    }
                }
                Some(_) => return asks("보이지 않는 명령 실행"),
                // 스크립트 파일을 주면 스크립트 실행 (`bash build.sh`), 없으면 입력으로 명령을 받는다.
                None if !args.iter().any(|a| !is_option(a, program == "cmd")) => {
                    return asks("보이지 않는 명령 실행");
                }
                None => {}
            }
            continue;
        }
        // `python -m pip install …`
        let (program, sub) = if matches!(program.as_str(), "python" | "python3" | "py")
            && lower.first().map(String::as_str) == Some("-m")
        {
            (
                lower.get(1).cloned().unwrap_or_default(),
                lower.get(2).map(String::as_str).unwrap_or_default(),
            )
        } else {
            (program, sub)
        };
        if AUTO_ASK_PACKAGES
            .iter()
            .any(|(name, subs)| *name == program && subs.contains(&sub))
            || (program == "yarn" && sub.is_empty())
        {
            return asks("설치");
        }
        if program == "find" && lower.iter().any(|a| FIND_ACTIONS.contains(&a.as_str())) {
            return asks("지우기");
        }
        if program == "git"
            && let Some(kind) = auto_git_reason(&lower)
        {
            return asks(kind);
        }
    }
    None
}

/// git 명령(`git` 다음 단어들, 소문자)이 대신 승인에서도 물을 것이면 그 분류.
fn auto_git_reason(args: &[String]) -> Option<&'static str> {
    // `-C <폴더>`, `-c 키=값` 같은 앞 옵션을 건너뛴다 (소문자라 `-C`도 `-c`다).
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        i += if matches!(args[i].as_str(), "-c" | "--git-dir" | "--work-tree") {
            2
        } else {
            1
        };
    }
    let sub = args.get(i)?.as_str();
    let rest = &args[i + 1..];
    let has = |flags: &[&str]| rest.iter().any(|a| flags.contains(&a.as_str()));
    let kind = match sub {
        "push" | "clone" => "git 밖으로 보내기·받기",
        s if AUTO_ASK_GIT.contains(&s) => "되돌리기 어려운 git",
        "reset" if has(&["--hard", "--merge", "--keep"]) => "되돌리기 어려운 git",
        "checkout" if has(&["--", ".", "-f", "--force"]) => "되돌리기 어려운 git",
        "restore" if !has(&["--staged", "-s"]) || has(&["--worktree", "-w"]) => {
            "되돌리기 어려운 git"
        }
        "switch" if has(&["-f", "--force", "--discard-changes"]) => "되돌리기 어려운 git",
        "branch" | "tag" if has(&["-d", "--delete", "-m", "--move", "-f", "--force"]) => {
            "되돌리기 어려운 git"
        }
        "stash" if has(&["drop", "clear"]) => "되돌리기 어려운 git",
        "reflog" if has(&["expire", "delete"]) => "되돌리기 어려운 git",
        "worktree" if has(&["remove", "prune"]) => "되돌리기 어려운 git",
        "config" if has(&["--global", "--system"]) => "시스템·권한",
        _ => return None,
    };
    Some(kind)
}

/// 사람 확인 이유에 넣는 한 줄 (공백 정리, 200자까지).
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= 200 {
        line
    } else {
        format!("{}…", line.chars().take(200).collect::<String>())
    }
}

fn is_auto_allowed(words: &[String], worktree: Option<&Path>) -> bool {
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
    // 프로젝트 기억 카드 읽기·제안 (`fit memory read|search|propose`). 세션 시작 때 넣은 글에 이 경로로 적혀 있다.
    // 제안은 저장소를 바꾸지 않고, 사람이 남기기를 눌러야 카드가 된다 (ADR-0008).
    if is_fit_exe(first) {
        return sub == "memory" && matches!(next, "read" | "search" | "propose");
    }
    if VERSION_TOOLS.contains(&program.as_str())
        && matches!(
            args.as_slice(),
            ["-v" | "-V" | "--version" | "-version" | "version"]
        )
    {
        return true;
    }
    // 작업 폴더 안: `..` 없는 상대 경로, 또는 작업 폴더를 알면 그 안을 가리키는 경로(절대 경로 포함)
    let stays_inside = |a: &&str| {
        (!a.contains("..") && !Path::new(a).is_absolute() && !a.starts_with(['/', '\\', '~']))
            || worktree.is_some_and(|root| {
                target_path(None, a).is_some_and(|target| is_within(&target, root))
            })
    };
    match program.as_str() {
        p if READ_ONLY.contains(&p) => true,
        "cd" | "set-location" | "pushd" => args.iter().all(stays_inside),
        // 폴더 만들기는 잃을 것이 없다. 작업 폴더 안일 때만 (`mkdir -p .fit`)
        "mkdir" | "md" => {
            let targets: Vec<&&str> = args.iter().filter(|a| !a.starts_with('-')).collect();
            !targets.is_empty() && targets.into_iter().all(stays_inside)
        }
        "find" => !args.iter().any(|a| FIND_ACTIONS.contains(a)),
        "node" => is_node_test(&args),
        "deno" => sub == "test",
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

/// 명령 전체가 진짜 FIT 실행 파일의 `memory propose` 한 줄뿐이면(다른 명령을 잇지 않았으면) `propose` 뒤 인자.
/// agy 터미널 sandbox는 localhost를 막아서 `fit agy-hook`이 이 제안을 sandbox 밖에서 대신 보낸다.
pub fn fit_memory_propose_args(command: &str) -> Option<Vec<String>> {
    let segments = split_commands(command);
    let [segment] = segments.as_slice() else {
        return None;
    };
    if has_unquoted(command, &['>', '`']) || command.contains("$(") {
        return None;
    }
    let words = shell_words(segment);
    let is_propose =
        words.len() >= 3 && is_fit_exe(&words[0]) && words[1] == "memory" && words[2] == "propose";
    is_propose.then(|| words[3..].to_vec())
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
