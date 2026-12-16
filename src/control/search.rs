//! 통합 검색 (M4 공용 기억, [ADR-0007](../../docs/adr/0007-shared-memory.md)): 기억 카드·FIT 세션 기록·프로젝트 기록을 한 번에 찾는다.
//! - SQLite FTS5(`trigram` 토크나이저) + BM25 관련도. 제목은 본문보다 10배 무게.
//! - 색인은 메모리에만 둔다. 검색할 때마다 원본(카드 파일·세션 기록·프로젝트 기록)과 맞춘다 ([`SearchIndex::sync`]):
//!   바뀐 것만 다시 넣고, 원본에서 사라진 것은 뺀다. 그래서 색인 파일이 따로 없고 원본과 어긋나지 않는다.
//! - 검색어는 공백으로 나누고 모두 들어 있어야 찾는다. trigram은 세 글자부터 색인하므로
//!   세 글자 이상은 FTS5로, 두 글자 이하는 `LIKE`로 찾는다 (한글 조사가 붙어도 찾는다: "로그인" → "로그인을").
//! - 결과는 관련도 순, 같으면 최근 것부터. 검색어 둘레의 글을 조금 잘라 `snippet`으로 준다.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, params, params_from_iter};
use serde::{Deserialize, Serialize};

use super::journal::{JournalEntry, JournalKind};
use super::memory::MemoryCard;
use super::model::SessionSnapshot;
use crate::harness::event::Timestamp;

/// 검색어 개수 상한.
pub const MAX_TERMS: usize = 8;
pub const DEFAULT_LIMIT: usize = 20;
pub const MAX_LIMIT: usize = 100;
/// 한 문서에서 색인하는 본문 길이 상한 (글자). 세션 로그가 아주 길어도 메모리를 넘치게 쓰지 않게.
const MAX_DOC_BODY: usize = 50_000;
/// 결과 글 조각 길이 (검색어 앞·뒤 글자 수).
const SNIPPET_BEFORE: usize = 30;
const SNIPPET_AFTER: usize = 90;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DocKind {
    Card,
    Session,
    Journal,
}

impl DocKind {
    pub const ALL: [DocKind; 3] = [DocKind::Card, DocKind::Session, DocKind::Journal];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Card => "CARD",
            Self::Session => "SESSION",
            Self::Journal => "JOURNAL",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str().eq_ignore_ascii_case(text.trim()))
    }
}

/// 색인에 넣는 문서 하나.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchDoc {
    /// 같은 종류 안에서 겹치지 않는 열쇠 (바뀐 것만 다시 넣을 때 쓴다)
    pub key: String,
    pub kind: DocKind,
    /// 결과에 보이는 ID (카드 ID, 세션 ID — 프로젝트 기록은 그 일이 있었던 세션 ID)
    pub id: String,
    pub project: Option<String>,
    pub title: String,
    pub body: String,
    pub at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub kind: DocKind,
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub snippet: String,
    pub at: Timestamp,
    /// 클수록 관련이 깊다 (BM25를 뒤집은 값. 두 글자 이하 검색어만 있으면 제목·본문에 든 검색어 수)
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct SearchQuery<'a> {
    pub text: &'a str,
    pub project: Option<&'a str>,
    /// 비우면 모든 종류
    pub kinds: &'a [DocKind],
    pub limit: usize,
}

pub struct SearchIndex {
    inner: Mutex<Inner>,
}

struct Inner {
    conn: Connection,
    /// 종류별로 색인에 넣은 문서: 열쇠 → (행 번호, 내용 해시)
    known: HashMap<DocKind, HashMap<String, (i64, u64)>>,
}

impl SearchIndex {
    /// 메모리에 빈 색인을 만든다.
    pub fn new() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("검색 색인을 만들지 못했어요: {e}"))?;
        conn.execute_batch(
            "CREATE VIRTUAL TABLE docs USING fts5(
                title, body,
                kind UNINDEXED, id UNINDEXED, project UNINDEXED, at UNINDEXED,
                tokenize = 'trigram'
            );",
        )
        .map_err(|e| format!("검색 색인을 만들지 못했어요 (FTS5 trigram): {e}"))?;
        Ok(Self {
            inner: Mutex::new(Inner {
                conn,
                known: HashMap::new(),
            }),
        })
    }

    /// 한 종류의 문서 전부를 원본과 맞춘다: 바뀐 것만 다시 넣고, `docs`에 없는 것은 뺀다.
    /// 실패하면 경고만 남긴다 (검색은 있는 색인으로 한다).
    pub fn sync(&self, kind: DocKind, docs: Vec<SearchDoc>) {
        let mut inner = lock(&self.inner);
        let Inner { conn, known } = &mut *inner;
        let known = known.entry(kind).or_default();
        if let Err(e) = sync_kind(conn, known, docs) {
            tracing::warn!("검색 색인을 맞추지 못했어요 ({}): {e}", kind.as_str());
        }
    }

    pub fn search(&self, query: &SearchQuery) -> Vec<SearchHit> {
        let terms = terms(query.text);
        if terms.is_empty() {
            return Vec::new();
        }
        let inner = lock(&self.inner);
        match run_search(&inner.conn, query, &terms) {
            Ok(hits) => hits,
            Err(e) => {
                tracing::warn!("검색하지 못했어요: {e}");
                Vec::new()
            }
        }
    }
}

fn sync_kind(
    conn: &mut Connection,
    known: &mut HashMap<String, (i64, u64)>,
    docs: Vec<SearchDoc>,
) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let mut seen: HashSet<String> = HashSet::new();
    for doc in docs {
        if !seen.insert(doc.key.clone()) {
            continue;
        }
        let hash = doc_hash(&doc);
        match known.get(&doc.key) {
            Some((_, old)) if *old == hash => continue,
            Some((rowid, _)) => {
                tx.execute("DELETE FROM docs WHERE rowid = ?1", params![rowid])?;
            }
            None => {}
        }
        let body: String = doc.body.chars().take(MAX_DOC_BODY).collect();
        tx.execute(
            "INSERT INTO docs (title, body, kind, id, project, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                doc.title,
                body,
                doc.kind.as_str(),
                doc.id,
                doc.project.as_deref().unwrap_or(""),
                doc.at.to_rfc3339_opts(SecondsFormat::Nanos, true),
            ],
        )?;
        known.insert(doc.key, (tx.last_insert_rowid(), hash));
    }
    let gone: Vec<String> = known
        .keys()
        .filter(|key| !seen.contains(*key))
        .cloned()
        .collect();
    for key in gone {
        if let Some((rowid, _)) = known.remove(&key) {
            tx.execute("DELETE FROM docs WHERE rowid = ?1", params![rowid])?;
        }
    }
    tx.commit()
}

fn doc_hash(doc: &SearchDoc) -> u64 {
    let mut hasher = DefaultHasher::new();
    (
        &doc.id,
        &doc.project,
        &doc.title,
        &doc.body,
        doc.at.timestamp_nanos_opt(),
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// 검색어: 공백으로 나누고 둘레 따옴표를 벗긴다. 겹치는 것은 하나로, 최대 [`MAX_TERMS`]개.
pub fn terms(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let word = word.trim_matches(['"', '\'']);
        if word.is_empty() || out.iter().any(|t| t.to_lowercase() == word.to_lowercase()) {
            continue;
        }
        out.push(word.to_string());
        if out.len() == MAX_TERMS {
            break;
        }
    }
    out
}

fn run_search(
    conn: &Connection,
    query: &SearchQuery,
    terms: &[String],
) -> rusqlite::Result<Vec<SearchHit>> {
    let (long, short): (Vec<&String>, Vec<&String>) =
        terms.iter().partition(|t| t.chars().count() >= 3);
    let mut conditions: Vec<String> = Vec::new();
    let mut values: Vec<String> = Vec::new();
    let score = if long.is_empty() {
        // BM25는 FTS5 MATCH에서만 된다. 짧은 검색어만 있으면 제목(10배)·본문에 든 검색어 수로 줄 세운다.
        let parts: Vec<String> = short
            .iter()
            .map(|t| {
                let slot = bind(&mut values, like_pattern(t));
                format!("10.0 * (title LIKE {slot} ESCAPE '\\') + (body LIKE {slot} ESCAPE '\\')")
            })
            .collect();
        format!("-({})", parts.join(" + "))
    } else {
        "bm25(docs, 10.0, 1.0)".to_string()
    };
    if !long.is_empty() {
        let expression = long
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        let slot = bind(&mut values, expression);
        conditions.push(format!("docs MATCH {slot}"));
    }
    for term in &short {
        let slot = bind(&mut values, like_pattern(term));
        conditions.push(format!(
            "(title LIKE {slot} ESCAPE '\\' OR body LIKE {slot} ESCAPE '\\')"
        ));
    }
    if let Some(project) = query.project {
        let slot = bind(&mut values, project.to_string());
        conditions.push(format!("project = {slot}"));
    }
    if !query.kinds.is_empty() {
        let slots: Vec<String> = query
            .kinds
            .iter()
            .map(|k| bind(&mut values, k.as_str().to_string()))
            .collect();
        conditions.push(format!("kind IN ({})", slots.join(", ")));
    }
    let limit = query.limit.clamp(1, MAX_LIMIT);
    let sql = format!(
        "SELECT kind, id, project, title, body, at, {score} AS score FROM docs \
         WHERE {} ORDER BY score ASC, at DESC LIMIT {limit}",
        conditions.join(" AND ")
    );
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map(params_from_iter(values.iter()), |row| {
        let kind: String = row.get(0)?;
        let project: String = row.get(2)?;
        let body: String = row.get(4)?;
        let at: String = row.get(5)?;
        let score: f64 = row.get(6)?;
        Ok(SearchHit {
            kind: DocKind::parse(&kind).unwrap_or(DocKind::Card),
            id: row.get(1)?,
            project_id: Some(project).filter(|p| !p.is_empty()),
            title: row.get(3)?,
            snippet: snippet(&body, terms),
            at: DateTime::parse_from_rfc3339(&at)
                .map(|t| t.with_timezone(&Utc))
                .unwrap_or_default(),
            score: -score,
        })
    })?;
    rows.collect()
}

/// 값을 더하고 그 자리 표시(`?1`, `?2`…)를 돌려준다.
fn bind(values: &mut Vec<String>, value: String) -> String {
    values.push(value);
    format!("?{}", values.len())
}

/// `LIKE` 무늬: 앞뒤 `%`, 검색어 안의 `%`·`_`·`\`는 글자 그대로.
fn like_pattern(term: &str) -> String {
    let escaped = term
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// 본문에서 처음 나오는 검색어 둘레를 잘라 준다 (줄바꿈·공백은 하나로). 본문에 없으면 본문 앞부분.
pub fn snippet(body: &str, terms: &[String]) -> String {
    let flat: Vec<char> = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    let lower: Vec<char> = flat.iter().map(|c| fold(*c)).collect();
    let first = terms
        .iter()
        .filter_map(|term| {
            let needle: Vec<char> = term.chars().map(fold).collect();
            (!needle.is_empty())
                .then(|| {
                    lower
                        .windows(needle.len())
                        .position(|w| w == needle.as_slice())
                })
                .flatten()
        })
        .min();
    let (start, end) = match first {
        Some(at) => (
            at.saturating_sub(SNIPPET_BEFORE),
            (at + SNIPPET_AFTER).min(flat.len()),
        ),
        None => (0, (SNIPPET_BEFORE + SNIPPET_AFTER).min(flat.len())),
    };
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&flat[start..end]);
    if end < flat.len() {
        out.push('…');
    }
    out
}

/// 대소문자 구별 없이 비교하려고 한 글자를 한 글자로 낮춘다 (글자 수가 바뀌지 않게 첫 글자만).
fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// 기억 카드 → 문서 (제목 / 요약·태그·본문).
pub fn card_docs(project: &str, cards: &[MemoryCard]) -> Vec<SearchDoc> {
    cards
        .iter()
        .map(|card| SearchDoc {
            key: format!("{project}/{}", card.id),
            kind: DocKind::Card,
            id: card.id.clone(),
            project: Some(project.to_string()),
            title: card.title.clone(),
            body: [
                card.summary.as_str(),
                &card.tags.join(" "),
                card.body.as_str(),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
            at: card.updated_at,
        })
        .collect()
}

/// FIT 세션 기록 → 문서 (제목 / 지시·최종 답·확인 필요 사유·로그 요약).
pub fn session_docs(sessions: &[SessionSnapshot]) -> Vec<SearchDoc> {
    sessions
        .iter()
        .map(|s| {
            let mut parts: Vec<&str> = vec![s.prompt.as_str()];
            parts.extend(s.final_message.as_deref());
            parts.extend(s.attention_reason.as_deref());
            parts.extend(s.logs.iter().map(|l| l.summary.as_str()));
            SearchDoc {
                key: s.id.clone(),
                kind: DocKind::Session,
                id: s.id.clone(),
                project: s.project_id.clone(),
                title: s.title.clone(),
                body: parts
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
                at: s.updated_at,
            }
        })
        .collect()
}

/// 프로젝트 기록 → 문서 (`<종류>: <세션 제목>` / 글).
pub fn journal_docs(project: &str, entries: &[JournalEntry]) -> Vec<SearchDoc> {
    entries
        .iter()
        .map(|entry| SearchDoc {
            key: format!(
                "{project}/{}/{}/{:?}",
                entry.session_id,
                entry.at.timestamp_nanos_opt().unwrap_or_default(),
                entry.kind
            ),
            kind: DocKind::Journal,
            id: entry.session_id.clone(),
            project: Some(project.to_string()),
            title: format!("{}: {}", journal_label(entry.kind), entry.session_title),
            body: entry.summary.clone(),
            at: entry.at,
        })
        .collect()
}

fn journal_label(kind: JournalKind) -> &'static str {
    match kind {
        JournalKind::Blocked => "안전장치가 막음",
        JournalKind::Stopped => "사람이 멈춤",
        JournalKind::Failed => "실패",
        JournalKind::RolledBack => "되돌림",
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
