//! 훅 실행기(HookRunner) 테스트: 시점 필터링, Block 단락(short-circuit), 안내 문구 결합, fail-closed 보안 정책.

#![allow(non_snake_case)]

mod harness_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use fit::harness::hook::{HookContext, HookDecision, HookPoint, HookRunner};
use harness_support::hook;

#[test]
fn 다른_시점의_훅은_무시하고_같은_시점의_Allow_안내_문구만_순서대로_합친다() {
    let runner = HookRunner::of(vec![
        hook("other-point", HookPoint::Stop, |_| {
            Ok(HookDecision::block("무시되어야 함"))
        }),
        hook("first", HookPoint::PreToolUse, |_| {
            Ok(HookDecision::allow_with_context("안내 1"))
        }),
        hook(
            "empty",
            HookPoint::PreToolUse,
            |_| Ok(HookDecision::allow()),
        ),
        hook("second", HookPoint::PreToolUse, |_| {
            Ok(HookDecision::allow_with_context("안내 2"))
        }),
    ]);

    let decision = runner.run(&HookContext::pre_tool_use("sess-1", None));

    assert_eq!(
        decision,
        HookDecision::Allow(Some("안내 1\n안내 2".to_string()))
    );
}

#[test]
fn 앞선_훅이_Block을_돌려주면_바로_멈추고_뒤_훅을_부르지_않는다() {
    let second_calls = Arc::new(AtomicU32::new(0));
    let counter = second_calls.clone();
    let runner = HookRunner::of(vec![
        hook("blocker", HookPoint::PreToolUse, |_| {
            Ok(HookDecision::block("차단 사유"))
        }),
        hook("after-blocker", HookPoint::PreToolUse, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(HookDecision::allow())
        }),
    ]);

    let decision = runner.run(&HookContext::pre_tool_use("sess-1", None));

    assert_eq!(decision, HookDecision::Block("차단 사유".to_string()));
    assert_eq!(second_calls.load(Ordering::SeqCst), 0);
}

/// Java 버전의 "훅이 null을 반환" 경우: Rust에서는 판정 대신 Err를 돌려주는 경우다.
#[test]
fn 훅이_판정_대신_오류를_돌려주면_fail_closed_원칙에_따라_Block으로_처리한다() {
    let runner = HookRunner::of(vec![hook("buggy-err-hook", HookPoint::PreToolUse, |_| {
        Err("판정을 만들지 못했습니다".to_string())
    })]);

    let decision = runner.run(&HookContext::pre_tool_use("sess-1", None));

    let HookDecision::Block(reason) = decision else {
        panic!("Block이어야 한다: {decision:?}")
    };
    assert!(reason.contains("buggy-err-hook"), "{reason}");
    assert!(reason.contains("판정을 만들지 못했습니다"), "{reason}");
}

/// Java 버전의 "훅이 예외를 던짐" 경우: Rust에서는 훅 안의 패닉이다.
#[test]
fn 훅_실행_중_패닉이_나면_fail_closed_원칙에_따라_Block으로_처리한다() {
    let runner = HookRunner::of(vec![hook("exploding-hook", HookPoint::PreToolUse, |_| {
        panic!("규칙 파일 파싱 실패")
    })]);

    let decision = runner.run(&HookContext::pre_tool_use("sess-1", None));

    let HookDecision::Block(reason) = decision else {
        panic!("Block이어야 한다: {decision:?}")
    };
    assert!(reason.contains("exploding-hook"), "{reason}");
    assert!(reason.contains("패닉"), "{reason}");
    assert!(reason.contains("규칙 파일 파싱 실패"), "{reason}");
}
