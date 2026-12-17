//! 세션 상태 머신 규칙 테스트: 이벤트별 상태 전이, 취소 고정, 읽음·취소 처리, 사이드바 정렬, 알림 수준별 판정.

use chrono::{DateTime, Utc};
use fit::control::model::{AutonomyLevel, NotificationLevel, SessionSnapshot, SessionStatus};
use fit::control::state_machine::{
    mark_cancelled, mark_read, should_notify, sidebar_order, transition_on_event,
};
use fit::harness::event::{AgentEvent, ToolArgs};
use serde_json::json;

fn now() -> DateTime<Utc> {
    Utc::now()
}

fn s1() -> String {
    "s1".to_string()
}

#[test]
fn 하네스_이벤트_종류에_따라_결정론적으로_세션_상태가_전이된다() {
    let working = SessionStatus::Working;
    let mut args = ToolArgs::new();
    args.insert("path".into(), json!("a.txt"));
    let cases = [
        (
            AgentEvent::TurnStarted {
                session_id: s1(),
                turn_index: 1,
                timestamp: now(),
            },
            SessionStatus::Working,
        ),
        (
            AgentEvent::TurnRetried {
                session_id: s1(),
                turn_index: 1,
                next_max_tokens: 2048,
                reason: "max_tokens".into(),
                timestamp: now(),
            },
            SessionStatus::Working,
        ),
        (
            AgentEvent::ToolRequested {
                session_id: s1(),
                tool_call_id: "tc1".into(),
                tool_name: "read_file".into(),
                arguments: args,
                timestamp: now(),
            },
            SessionStatus::Working,
        ),
        (
            AgentEvent::ToolBlocked {
                session_id: s1(),
                tool_call_id: "tc1".into(),
                tool_name: "read_file".into(),
                reason: "차단".into(),
                timestamp: now(),
            },
            SessionStatus::Working,
        ),
        (
            AgentEvent::ToolExecuted {
                session_id: s1(),
                tool_call_id: "tc1".into(),
                tool_name: "read_file".into(),
                output: "ok".into(),
                is_error: false,
                duration_ms: 5,
                call_key: None,
                test: None,
                timestamp: now(),
            },
            SessionStatus::Working,
        ),
        (
            AgentEvent::NeedsUserInput {
                session_id: s1(),
                reason: "승인 필요".into(),
                attempt_count: 3,
                waiting_tool: None,
                timestamp: now(),
            },
            SessionStatus::NeedsReview,
        ),
        (
            AgentEvent::TurnCompleted {
                session_id: s1(),
                final_message: "완료".into(),
                turn_count: 2,
                timestamp: now(),
            },
            SessionStatus::Unread,
        ),
        (
            AgentEvent::TurnFailed {
                session_id: s1(),
                reason: "오류".into(),
                timestamp: now(),
            },
            SessionStatus::Failed,
        ),
    ];
    for (event, expected) in cases {
        assert_eq!(
            transition_on_event(working, &event),
            expected,
            "{}",
            event.type_name()
        );
    }
}

#[test]
fn 이미_취소된_세션은_뒤늦은_완료_실패_이벤트가_와도_취소_상태를_유지한다() {
    let cancelled = SessionStatus::Cancelled;
    let late_events = [
        AgentEvent::TurnCompleted {
            session_id: s1(),
            final_message: "완료".into(),
            turn_count: 1,
            timestamp: now(),
        },
        AgentEvent::NeedsUserInput {
            session_id: s1(),
            reason: "승인".into(),
            attempt_count: 1,
            waiting_tool: None,
            timestamp: now(),
        },
        AgentEvent::TurnFailed {
            session_id: s1(),
            reason: "실패".into(),
            timestamp: now(),
        },
    ];
    for event in late_events {
        assert_eq!(
            transition_on_event(cancelled, &event),
            SessionStatus::Cancelled,
            "{}",
            event.type_name()
        );
    }
}

#[test]
fn 읽음_처리는_unread_상태만_done으로_전이하고_나머지는_그대로_유지한다() {
    assert_eq!(mark_read(SessionStatus::Unread), SessionStatus::Done);
    for status in [
        SessionStatus::Working,
        SessionStatus::NeedsReview,
        SessionStatus::Failed,
        SessionStatus::Done,
        SessionStatus::Cancelled,
    ] {
        assert_eq!(mark_read(status), status);
    }
}

#[test]
fn 취소_처리는_진행_중_확인_필요_세션만_cancelled로_바꾸고_종료_상태는_보존한다() {
    assert_eq!(
        mark_cancelled(SessionStatus::Working),
        SessionStatus::Cancelled
    );
    assert_eq!(
        mark_cancelled(SessionStatus::NeedsReview),
        SessionStatus::Cancelled
    );
    for status in [
        SessionStatus::Unread,
        SessionStatus::Done,
        SessionStatus::Failed,
        SessionStatus::Cancelled,
    ] {
        assert_eq!(mark_cancelled(status), status);
    }
}

#[test]
fn 사이드바_정렬은_확인_필요를_최상단에_두고_같은_상태_안에서는_최근_갱신순으로_정렬한다() {
    let t = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
    let t1 = t("2026-01-01T00:00:01Z");
    let t2 = t("2026-01-01T00:00:02Z");
    let t3 = t("2026-01-01T00:00:03Z");

    let mut sessions = [
        snapshot("done", SessionStatus::Done, t3),
        snapshot("cancelled", SessionStatus::Cancelled, t3),
        snapshot("unread", SessionStatus::Unread, t3),
        snapshot("working", SessionStatus::Working, t2),
        snapshot("needs-old", SessionStatus::NeedsReview, t1),
        snapshot("failed", SessionStatus::Failed, t1),
        snapshot("needs-new", SessionStatus::NeedsReview, t2),
    ];
    sessions.sort_by(sidebar_order);

    let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "needs-new",
            "needs-old",
            "working",
            "failed",
            "unread",
            "done",
            "cancelled"
        ]
    );
}

#[test]
fn 알림_수준별로_정확하게_알림_대상을_판정한다() {
    use NotificationLevel::{All, ErrorsAndApprovals, NeedsReviewOnly};
    use SessionStatus::{Done, Failed, NeedsReview, Unread, Working};

    // ALL: 확인 필요, 실패, 안 읽음 모두 알림
    assert!(should_notify(NeedsReview, Some(All)));
    assert!(should_notify(Failed, Some(All)));
    assert!(should_notify(Unread, Some(All)));
    assert!(!should_notify(Working, Some(All)));
    assert!(!should_notify(Done, Some(All)));

    // ERRORS_AND_APPROVALS (및 미지정 기본값): 확인 필요, 실패만 알림
    assert!(should_notify(NeedsReview, Some(ErrorsAndApprovals)));
    assert!(should_notify(Failed, Some(ErrorsAndApprovals)));
    assert!(!should_notify(Unread, Some(ErrorsAndApprovals)));
    assert!(should_notify(NeedsReview, None));
    assert!(!should_notify(Unread, None));

    // NEEDS_REVIEW_ONLY: 확인 필요만 알림
    assert!(should_notify(NeedsReview, Some(NeedsReviewOnly)));
    assert!(!should_notify(Failed, Some(NeedsReviewOnly)));
    assert!(!should_notify(Unread, Some(NeedsReviewOnly)));
}

fn snapshot(id: &str, status: SessionStatus, updated_at: DateTime<Utc>) -> SessionSnapshot {
    SessionSnapshot {
        id: id.into(),
        title: id.into(),
        adapter_id: "fit-demo".into(),
        project_id: None,
        model: None,
        prompt: "prompt".into(),
        status,
        autonomy_level: AutonomyLevel::Assisted,
        notification_level: NotificationLevel::ErrorsAndApprovals,
        permission_mode: Default::default(),
        attention_reason: None,
        final_message: None,
        should_notify: false,
        created_at: updated_at,
        updated_at,
        logs: Vec::new(),
        workspace: Default::default(),
        workspace_path: None,
        branch: None,
        base_commit: None,
        conversation_id: None,
        running: false,
        tests: Default::default(),
        deferred: Vec::new(),
        last_activity_at: None,
        usage: None,
        usage_parts: Vec::new(),
        open: false,
    }
}
