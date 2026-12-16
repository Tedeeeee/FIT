//! 프로젝트별 기록 ("배우기", [ADR-0006](../../docs/adr/0006-learning-journal.md) — 사용자 결정: 기록하고 화면에만 보여 준다.
//! 에이전트에게는 아무것도 넣지 않는다).
//! - 세션에서 있었던 일 중 다음에 참고할 만한 것을 프로젝트마다 모은다:
//!   안전장치가 막은 일(`BLOCKED`), 사람이 멈춘 턴(Esc·허락 거절, `STOPPED`), 실패로 끝난 세션(`FAILED`),
//!   사람이 되돌린 지시(`ROLLED_BACK`).
//! - `<FIT 데이터>\journal\<프로젝트ID>.json`에 프로젝트마다 최근 [`MAX_ENTRIES`]개.
//! - 보기: 최근 것부터 + "자주 있었던 일"(같은 종류·같은 글이 2번 이상, 많은 순 [`MAX_OFTEN`]개).

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::hooks::{BLOCKED_PREFIX, ESCAPE_MESSAGE, INTERRUPTED_MESSAGE, INTERRUPTED_TOOL_MESSAGE};
use super::worktree::validate_session_id;
use crate::harness::event::{AgentEvent, Timestamp};

/// 프로젝트마다 남기는 기록 수 (오래된 것부터 버린다).
pub const MAX_ENTRIES: usize = 200;
/// "자주 있었던 일"로 보여 줄 수.
pub const MAX_OFTEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JournalKind {
    /// 안전장치가 막음
    Blocked,
    /// 사람이 턴을 멈춤 (Esc, 허락 창에서 거절)
    Stopped,
    /// 세션이 실패로 끝남
    Failed,
    /// 사람이 지시를 되돌림
    RolledBack,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalEntry {
    pub at: Timestamp,
    pub kind: JournalKind,
    pub summary: String,
    pub session_id: String,
    pub session_title: String,
}

/// 같은 종류·같은 글로 여러 번 있었던 일.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OftenEntry {
    pub kind: JournalKind,
    pub summary: String,
    pub count: u32,
    pub last_at: Timestamp,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalView {
    /// 최근 것부터
    pub entries: Vec<JournalEntry>,
    pub often: Vec<OftenEntry>,
}

pub struct ProjectJournal {
    dir: PathBuf,
    /// 기록 파일 읽고 쓰기를 한 번에 하나씩
    lock: Mutex<()>,
}

impl ProjectJournal {
    pub fn new(dir: impl Into<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            dir: dir.into(),
            lock: Mutex::new(()),
        })
    }

    /// 프로젝트 기록에 한 줄을 더한다. 쓰지 못하면 경고만 남긴다 (세션 일은 그대로).
    pub fn record(
        &self,
        project: &str,
        kind: JournalKind,
        summary: &str,
        session_id: &str,
        session_title: &str,
    ) {
        let Some(file) = self.file(project) else {
            return;
        };
        let _guard = lock(&self.lock);
        let mut entries = self.read(project);
        entries.push(JournalEntry {
            at: Utc::now(),
            kind,
            summary: summary.to_string(),
            session_id: session_id.to_string(),
            session_title: session_title.to_string(),
        });
        if entries.len() > MAX_ENTRIES {
            entries.drain(..entries.len() - MAX_ENTRIES);
        }
        let written = serde_json::to_string_pretty(&entries)
            .map_err(|e| e.to_string())
            .and_then(|text| {
                fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
                // 임시 파일에 다 쓴 뒤 이름을 바꿔, 쓰다가 꺼져도 반쯤 쓴 파일이 남지 않게 한다.
                let temp = file.with_extension("json.tmp");
                fs::write(&temp, text).map_err(|e| e.to_string())?;
                fs::rename(&temp, &file).map_err(|e| e.to_string())
            });
        if let Err(e) = written {
            tracing::warn!("프로젝트 {project}의 기록을 쓰지 못했습니다: {e}");
        }
    }

    /// 프로젝트 기록 (최근 것부터) + 자주 있었던 일.
    pub fn view(&self, project: &str) -> JournalView {
        let mut entries = {
            let _guard = lock(&self.lock);
            self.read(project)
        };
        entries.reverse();
        let mut groups: HashMap<(JournalKind, &str), OftenEntry> = HashMap::new();
        for entry in &entries {
            groups
                .entry((entry.kind, entry.summary.as_str()))
                .and_modify(|g| g.count += 1)
                .or_insert_with(|| OftenEntry {
                    kind: entry.kind,
                    summary: entry.summary.clone(),
                    count: 1,
                    last_at: entry.at,
                });
        }
        let mut often: Vec<OftenEntry> = groups.into_values().filter(|g| g.count >= 2).collect();
        often.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_at.cmp(&a.last_at)));
        often.truncate(MAX_OFTEN);
        JournalView { entries, often }
    }

    /// 프로젝트를 목록에서 뺄 때 기록도 지운다.
    pub fn remove(&self, project: &str) {
        let _guard = lock(&self.lock);
        if let Some(file) = self.file(project) {
            let _ = fs::remove_file(file);
        }
    }

    fn read(&self, project: &str) -> Vec<JournalEntry> {
        self.file(project)
            .and_then(|file| fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// 프로젝트 ID는 영문·숫자·`-`·`_`뿐이라(`projects::project_for`) 그대로 파일 이름으로 쓴다. 아니면 None.
    fn file(&self, project: &str) -> Option<PathBuf> {
        validate_session_id(project).ok()?;
        Some(self.dir.join(format!("{project}.json")))
    }
}

/// 하네스 이벤트 중 프로젝트 기록에 남길 것 → (종류, 글).
/// - 안전장치가 막은 도구 → 막은 이유
/// - 사람이 끊어 끝난 턴 → 멈춘 모습 (결과 글의 첫 문장, 예: "Esc로 멈췄어요")
pub fn notable(event: &AgentEvent) -> Option<(JournalKind, String)> {
    match event {
        AgentEvent::ToolExecuted {
            output,
            is_error: true,
            ..
        } => output
            .strip_prefix(BLOCKED_PREFIX)
            .map(|reason| (JournalKind::Blocked, reason.to_string())),
        AgentEvent::TurnCompleted { final_message, .. }
            if [
                ESCAPE_MESSAGE,
                INTERRUPTED_MESSAGE,
                INTERRUPTED_TOOL_MESSAGE,
            ]
            .contains(&final_message.as_str()) =>
        {
            let first = final_message.split(". ").next().unwrap_or(final_message);
            Some((JournalKind::Stopped, first.to_string()))
        }
        _ => None,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}
