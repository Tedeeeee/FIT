//! 프로젝트 기억 카드 (M4 공용 기억, [ADR-0007](../../docs/adr/0007-shared-memory.md)).
//! - 카드는 CLI와 상관없는 마크다운 파일이다: `<FIT 데이터>\memory\<프로젝트ID>\<카드ID>.md`.
//!   머리말(`---` 사이)에 `title`·`summary`·`tags`·`updated`, 그 아래가 본문.
//! - 지금은 사람만 쓴다 (화면·API). 에이전트는 세션 시작 때 요약 목록([`context_text`])만 받고,
//!   원문은 `fit memory read`·`search`로 꺼내 읽는다.
//! - 저장 전에 규칙으로 거른다: 길이 상한, 비밀값 모양 ([`validate`]).
//! - 사람이 파일을 직접 고치거나 넣어도 읽는다 (따옴표 없는 값, 머리말 없는 파일도).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::projects::project_of_folder;
use super::search::{DocKind, SearchIndex, SearchQuery, card_docs};
use super::worktree::validate_session_id;
use crate::harness::event::Timestamp;

pub const MAX_TITLE: usize = 100;
/// 요약 (세션 시작 때 에이전트에게 넣는 글)
pub const MAX_SUMMARY: usize = 300;
/// 본문 (에이전트가 필요할 때 꺼내 읽는 글)
pub const MAX_BODY: usize = 8_000;
pub const MAX_TAGS: usize = 10;
pub const MAX_TAG: usize = 30;
/// 세션 시작 때 넣는 글 전체의 상한 (글자 수).
pub const CONTEXT_BUDGET: usize = 3_000;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryCard {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub updated_at: Timestamp,
    pub body: String,
}

/// 목록에 보이는 카드 (본문 뺌).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CardSummary {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub updated_at: Timestamp,
}

impl From<&MemoryCard> for CardSummary {
    fn from(card: &MemoryCard) -> Self {
        Self {
            id: card.id.clone(),
            title: card.title.clone(),
            summary: card.summary.clone(),
            tags: card.tags.clone(),
            updated_at: card.updated_at,
        }
    }
}

/// 카드 만들기·고치기 요청.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardInput {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    NotFound(String),
    BadRequest(String),
    Failed(String),
}

impl MemoryError {
    pub fn message(&self) -> &str {
        match self {
            Self::NotFound(m) | Self::BadRequest(m) | Self::Failed(m) => m,
        }
    }
}

pub struct MemoryStore {
    dir: PathBuf,
    /// 카드 파일 쓰기를 한 번에 하나씩
    lock: Mutex<()>,
}

impl MemoryStore {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        })
    }

    /// 프로젝트의 카드 전부, 최근에 고친 것부터. 읽지 못하는 파일은 건너뛴다. 폴더가 없으면 빈 목록.
    pub fn list(&self, project: &str) -> Vec<MemoryCard> {
        let Ok(dir) = self.project_dir(project) else {
            return Vec::new();
        };
        let Ok(entries) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut cards: Vec<MemoryCard> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let id = card_id_of(&path)?;
                read_card(&path, &id)
            })
            .collect();
        cards.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        cards
    }

    pub fn get(&self, project: &str, id: &str) -> Result<MemoryCard, MemoryError> {
        let path = self.card_path(project, id)?;
        read_card(&path, id).ok_or_else(|| not_found(id))
    }

    /// 새 카드. ID는 FIT가 정한다 (`m-` + 16진수 8자리).
    pub fn create(&self, project: &str, input: CardInput) -> Result<MemoryCard, MemoryError> {
        let input = validate(input)?;
        let dir = self.project_dir(project)?;
        let _guard = lock(&self.lock);
        let id = loop {
            let id = format!("m-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            if !dir.join(format!("{id}.md")).exists() {
                break id;
            }
        };
        let card = card_from(id, input);
        write_card(&dir, &card)?;
        Ok(card)
    }

    /// 카드를 통째로 바꾼다 (있는 카드만).
    pub fn update(
        &self,
        project: &str,
        id: &str,
        input: CardInput,
    ) -> Result<MemoryCard, MemoryError> {
        let input = validate(input)?;
        let path = self.card_path(project, id)?;
        let _guard = lock(&self.lock);
        if !path.is_file() {
            return Err(not_found(id));
        }
        let card = card_from(id.to_string(), input);
        write_card(&self.project_dir(project)?, &card)?;
        Ok(card)
    }

    pub fn delete(&self, project: &str, id: &str) -> Result<(), MemoryError> {
        let path = self.card_path(project, id)?;
        let _guard = lock(&self.lock);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_found(id)),
            Err(e) => Err(MemoryError::Failed(format!(
                "카드를 지우지 못했어요 ({id}): {e}"
            ))),
        }
    }

    /// 프로젝트 ID는 영문·숫자·`-`·`_`뿐이라 그대로 폴더 이름으로 쓴다.
    fn project_dir(&self, project: &str) -> Result<PathBuf, MemoryError> {
        validate_session_id(project).map_err(|_| {
            MemoryError::BadRequest(format!("프로젝트 ID가 올바르지 않아요: {project}"))
        })?;
        Ok(self.dir.join(project))
    }

    fn card_path(&self, project: &str, id: &str) -> Result<PathBuf, MemoryError> {
        let dir = self.project_dir(project)?;
        validate_session_id(id).map_err(|_| not_found(id))?;
        Ok(dir.join(format!("{id}.md")))
    }
}

fn not_found(id: &str) -> MemoryError {
    MemoryError::NotFound(format!("기억 카드를 찾을 수 없어요: {id}"))
}

fn card_from(id: String, input: CardInput) -> MemoryCard {
    MemoryCard {
        id,
        title: input.title,
        summary: input.summary,
        tags: input.tags,
        updated_at: Utc::now(),
        body: input.body,
    }
}

/// 저장 전 규칙: 앞뒤 공백을 다듬고 길이·모양·비밀값을 본다. 통과하면 다듬은 값.
pub fn validate(input: CardInput) -> Result<CardInput, MemoryError> {
    let bad = |m: String| Err(MemoryError::BadRequest(m));
    let title = input.title.trim().to_string();
    let summary = input.summary.trim().to_string();
    let body = input.body.trim_end().to_string();
    if title.is_empty() {
        return bad("제목을 적어 주세요.".into());
    }
    if title.contains(['\n', '\r']) {
        return bad("제목은 한 줄로 적어 주세요.".into());
    }
    for (name, text, max) in [
        ("제목", &title, MAX_TITLE),
        ("요약", &summary, MAX_SUMMARY),
        ("본문", &body, MAX_BODY),
    ] {
        let count = text.chars().count();
        if count > max {
            return bad(format!(
                "{name}이 너무 길어요 ({count}자). {max}자까지 저장할 수 있어요."
            ));
        }
    }
    let mut tags: Vec<String> = Vec::new();
    for tag in input
        .tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
    {
        if tag.contains([',', '\n', '\r', '[', ']']) {
            return bad(format!("태그에는 쉼표·대괄호·줄바꿈을 쓸 수 없어요: {tag}"));
        }
        if tag.chars().count() > MAX_TAG {
            return bad(format!("태그가 너무 길어요. {MAX_TAG}자까지예요: {tag}"));
        }
        if !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_string());
        }
    }
    if tags.len() > MAX_TAGS {
        return bad(format!("태그는 {MAX_TAGS}개까지예요."));
    }
    let all = [title.as_str(), summary.as_str(), body.as_str()]
        .into_iter()
        .chain(tags.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(kind) = secret_kind(&all) {
        return bad(format!(
            "비밀값처럼 보이는 글({kind})이 있어 저장하지 않았어요. 비밀값은 카드에 적지 말고 따로 보관해 주세요."
        ));
    }
    Ok(CardInput {
        title,
        summary,
        tags,
        body,
    })
}

/// 비밀값 모양 (키·토큰). 찾으면 종류 이름 (값 자체는 돌려주지 않는다).
static SECRET_PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (r"\bsk-[A-Za-z0-9_\-]{20,}", "API 키 sk-…"),
        (r"\bgh[pousr]_[A-Za-z0-9]{30,}", "GitHub 토큰 gh…_"),
        (
            r"\bgithub_pat_[A-Za-z0-9_]{30,}",
            "GitHub 토큰 github_pat_…",
        ),
        (r"\bAKIA[0-9A-Z]{16}\b", "AWS 액세스 키 AKIA…"),
        (r"\bAIza[0-9A-Za-z_\-]{35}", "Google API 키 AIza…"),
        (r"\bxox[abprs]-[A-Za-z0-9\-]{10,}", "Slack 토큰 xox…"),
        (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", "개인 키 PRIVATE KEY"),
    ]
    .into_iter()
    .filter_map(|(pattern, kind)| Regex::new(pattern).ok().map(|re| (re, kind)))
    .collect()
});

pub fn secret_kind(text: &str) -> Option<&'static str> {
    SECRET_PATTERNS
        .iter()
        .find(|(re, _)| re.is_match(text))
        .map(|(_, kind)| *kind)
}

/// `<카드ID>.md` 이름이면 카드 ID.
fn card_id_of(path: &Path) -> Option<String> {
    if path.extension()? != "md" {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    validate_session_id(id).ok()?;
    Some(id.to_string())
}

fn read_card(path: &Path, id: &str) -> Option<MemoryCard> {
    let text = fs::read_to_string(path).ok()?;
    let modified = fs::metadata(path)
        .and_then(|m| m.modified())
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(|_| Utc::now());
    Some(parse_card(id, &text, modified))
}

/// 카드 파일을 읽는다. 머리말이 없으면 첫 `# 제목` 줄(없으면 ID)을 제목으로, 전체를 본문으로 본다.
/// 고친 시각이 없거나 읽지 못하면 `fallback`(파일을 고친 시각).
pub fn parse_card(id: &str, text: &str, fallback: Timestamp) -> MemoryCard {
    let text = text.replace("\r\n", "\n");
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut card = MemoryCard {
        id: id.to_string(),
        title: String::new(),
        summary: String::new(),
        tags: Vec::new(),
        updated_at: fallback,
        body: String::new(),
    };
    let front = text.strip_prefix("---\n").and_then(|rest| {
        rest.find("\n---")
            .map(|end| (&rest[..end], &rest[end + 4..]))
    });
    match front {
        Some((head, body)) => {
            for line in head.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.trim();
                match key.trim() {
                    "title" => card.title = text_value(value),
                    "summary" => card.summary = text_value(value),
                    "tags" => card.tags = list_value(value),
                    "updated" => {
                        if let Ok(at) = DateTime::parse_from_rfc3339(&text_value(value)) {
                            card.updated_at = at.with_timezone(&Utc);
                        }
                    }
                    _ => {}
                }
            }
            // 닫는 `---` 줄의 나머지와 바로 뒤 빈 줄은 본문이 아니다.
            let body = body.split_once('\n').map_or("", |(_, rest)| rest);
            card.body = body.trim_start_matches('\n').trim_end().to_string();
        }
        None => card.body = text.trim_end().to_string(),
    }
    if card.title.is_empty() {
        card.title = card
            .body
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .map(|t| t.trim().to_string())
            .unwrap_or_else(|| id.to_string());
    }
    card
}

/// `"..."`(JSON 글자)이면 풀고, 아니면 그대로 (사람이 따옴표 없이 쓴 값).
fn text_value(value: &str) -> String {
    if value.starts_with('"')
        && let Ok(text) = serde_json::from_str::<String>(value)
    {
        return text;
    }
    value.trim_matches(['"', '\'']).to_string()
}

/// `["a","b"]`(JSON) 또는 `[a, b]`·`a, b`.
fn list_value(value: &str) -> Vec<String> {
    if let Ok(list) = serde_json::from_str::<Vec<String>>(value) {
        return list;
    }
    value
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|t| t.trim().trim_matches(['"', '\'']).trim().to_string())
        .filter(|t| !t.is_empty())
        .collect()
}

/// 카드 파일 글. 값은 JSON 글자 모양으로 써서 YAML로도 맞고 따옴표·줄바꿈이 안전하다.
pub fn render_card(card: &MemoryCard) -> String {
    let json = |text: &str| serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    let tags = serde_json::to_string(&card.tags).unwrap_or_else(|_| "[]".to_string());
    let mut out = format!(
        "---\ntitle: {}\nsummary: {}\ntags: {tags}\nupdated: {}\n---\n",
        json(&card.title),
        json(&card.summary),
        card.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    );
    if !card.body.is_empty() {
        out.push('\n');
        out.push_str(&card.body);
        out.push('\n');
    }
    out
}

fn write_card(dir: &Path, card: &MemoryCard) -> Result<(), MemoryError> {
    let failed = |e: std::io::Error| {
        MemoryError::Failed(format!("카드를 저장하지 못했어요 ({}): {e}", card.id))
    };
    fs::create_dir_all(dir).map_err(failed)?;
    // 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다가 꺼져도 반쯤 쓴 파일이 남지 않게 한다.
    let temp = dir.join(format!("{}.md.tmp", card.id));
    fs::write(&temp, render_card(card)).map_err(failed)?;
    fs::rename(&temp, dir.join(format!("{}.md", card.id))).map_err(failed)
}

/// 세션 시작 때 에이전트에게 넣는 글: 카드 요약 목록 + 원문 읽는 명령. 카드가 없으면 None.
/// - 최근에 고친 카드부터 [`CONTEXT_BUDGET`]자 안에서 넣고, 넘치는 카드는 개수만 알린다.
/// - `fit_exe`: 원문을 꺼내 읽을 `fit.exe` 경로 (따옴표로 감싸 명령에 넣는다).
pub fn context_text(project: &str, cards: &[MemoryCard], fit_exe: &Path) -> Option<String> {
    if cards.is_empty() {
        return None;
    }
    let exe = fit_exe.to_string_lossy().replace('\\', "/");
    let header = format!(
        "[FIT 프로젝트 기억 — 프로젝트 \"{project}\", 카드 {}개]\n\
         사람이 이 프로젝트에 대해 적어 둔 기억 카드의 요약이에요. 하려는 일과 관련 있으면 원문을 읽어 보세요.\n",
        cards.len()
    );
    let footer = format!(
        "원문 읽기: \"{exe}\" memory read <카드ID> --project {project}\n\
         찾기: \"{exe}\" memory search \"<찾을 말>\" --project {project}"
    );
    let more_room = 40;
    let mut used = header.chars().count() + footer.chars().count() + more_room;
    let mut lines = String::new();
    let mut shown = 0;
    for card in cards {
        let mut line = format!("- {}: {}", card.id, card.title);
        if !card.summary.is_empty() {
            line.push_str(" — ");
            line.push_str(&card.summary.replace(['\n', '\r'], " "));
        }
        if !card.tags.is_empty() {
            line.push_str(&format!(" [{}]", card.tags.join(", ")));
        }
        line.push('\n');
        let size = line.chars().count();
        if used + size > CONTEXT_BUDGET {
            break;
        }
        used += size;
        lines.push_str(&line);
        shown += 1;
    }
    let more = cards.len() - shown;
    if more > 0 {
        lines.push_str(&format!(
            "(카드 {more}개 더 있어요. 찾기 명령으로 찾아보세요.)\n"
        ));
    }
    Some(format!("{header}{lines}{footer}"))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// 세션 시작 hook 답 (JSON 한 줄). 카드가 없으면 None.
/// - claude·codex: `hookSpecificOutput.additionalContext`. agy: `injectSteps`의 `systemMessage`.
/// - 한글을 `\uXXXX`로 적어 ASCII만 쓴다 (hook 출력을 읽는 쪽의 글자 인코딩과 상관없게).
pub fn session_start_reply(
    store: &MemoryStore,
    project: &str,
    fit_exe: &Path,
    agy: bool,
) -> Option<String> {
    let text = context_text(project, &store.list(project), fit_exe)?;
    let reply = if agy {
        serde_json::json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
    } else {
        serde_json::json!({
            "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": text }
        })
    };
    Some(ascii_json(&reply))
}

/// JSON 글에서 ASCII가 아닌 글자를 `\uXXXX`로 바꾼다 (그런 글자는 JSON 글자 값 안에만 있다).
pub fn ascii_json(value: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in value.to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// `fit memory …` 명령의 결과. 프로세스를 띄우지 않고 시험할 수 있게 출력을 글로 돌려준다.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CliOutput {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

pub const CLI_USAGE: &str = "사용법: fit memory read <카드ID> [--project <프로젝트ID>]
       fit memory search <찾을 말> [--project <프로젝트ID>]
       fit memory context [--project <프로젝트ID>]   (세션 시작 hook이 부른다)";

/// `fit memory <read|search|context> … [--project <프로젝트ID>]`. 읽기만 한다.
/// - 프로젝트는 `--project`로 주거나, 없으면 지금 폴더로 찾는다 ([`project_of_folder`]).
/// - `context`: 세션 시작 hook 답. 카드가 없거나 무엇이 잘못돼도 아무것도 쓰지 않고 정상 종료한다 (CLI 시작을 막지 않게).
pub fn memory_command(args: &[String], data_dir: &Path, cwd: &Path, fit_exe: &Path) -> CliOutput {
    let mut project: Option<String> = None;
    let mut words: Vec<&str> = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--project" => project = iter.next().cloned(),
            other => words.push(other),
        }
    }
    let Some((&command, rest)) = words.split_first() else {
        return fail(CLI_USAGE);
    };
    let store = MemoryStore::new(data_dir.join("memory"));
    let project = project
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .or_else(|| project_of_folder(data_dir, cwd));
    match command {
        "context" => CliOutput {
            stdout: project
                .and_then(|p| session_start_reply(&store, &p, fit_exe, false))
                .unwrap_or_default(),
            ..CliOutput::default()
        },
        "read" | "search" => {
            let Some(project) = project else {
                return fail(
                    "지금 폴더가 어느 FIT 프로젝트인지 모르겠어요. --project <프로젝트ID>를 붙여 주세요.",
                );
            };
            if command == "read" {
                read_command(&store, &project, rest)
            } else {
                search_command(&store, &project, rest, fit_exe)
            }
        }
        _ => fail(CLI_USAGE),
    }
}

fn read_command(store: &MemoryStore, project: &str, rest: &[&str]) -> CliOutput {
    let [id] = rest else {
        return fail(CLI_USAGE);
    };
    match store.get(project, id) {
        Ok(card) => {
            let mut out = format!(
                "# {}\n카드 {} · 프로젝트 {project} · 고친 때 {}\n",
                card.title,
                card.id,
                card.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true)
            );
            if !card.tags.is_empty() {
                out.push_str(&format!("태그: {}\n", card.tags.join(", ")));
            }
            if !card.summary.is_empty() {
                out.push_str(&format!("요약: {}\n", card.summary));
            }
            if !card.body.is_empty() {
                out.push('\n');
                out.push_str(&card.body);
                out.push('\n');
            }
            CliOutput {
                stdout: out,
                ..CliOutput::default()
            }
        }
        Err(e) => fail(&format!("{} (프로젝트 {project})", e.message())),
    }
}

fn search_command(store: &MemoryStore, project: &str, rest: &[&str], fit_exe: &Path) -> CliOutput {
    let text = rest.join(" ");
    if text.trim().is_empty() {
        return fail(CLI_USAGE);
    }
    let index = match SearchIndex::new() {
        Ok(index) => index,
        Err(e) => return fail(&e),
    };
    index.sync(DocKind::Card, card_docs(project, &store.list(project)));
    let hits = index.search(&SearchQuery {
        text: &text,
        project: Some(project),
        kinds: &[DocKind::Card],
        limit: 10,
    });
    let stdout = if hits.is_empty() {
        format!("프로젝트 \"{project}\"에서 맞는 기억 카드가 없어요 (검색어: {text}).\n")
    } else {
        let exe = fit_exe.to_string_lossy().replace('\\', "/");
        let mut out = format!(
            "프로젝트 \"{project}\"에서 찾은 기억 카드 {}개 (검색어: {text}):\n",
            hits.len()
        );
        for hit in &hits {
            out.push_str(&format!("- {}: {} — {}\n", hit.id, hit.title, hit.snippet));
        }
        out.push_str(&format!(
            "원문 읽기: \"{exe}\" memory read <카드ID> --project {project}\n"
        ));
        out
    };
    CliOutput {
        stdout,
        ..CliOutput::default()
    }
}

fn fail(message: &str) -> CliOutput {
    CliOutput {
        code: 1,
        stdout: String::new(),
        stderr: format!("{message}\n"),
    }
}
