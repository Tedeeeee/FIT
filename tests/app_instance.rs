//! FIT 중복 실행 막기 (`fit::instance`, ADR-0013): 같은 데이터 폴더로는 하나만 뜨고, 두 번째는 먼저 뜬 FIT에 창을 보여 달라고 한다.
#![cfg(windows)]

use std::time::Duration;

use fit::instance::{Instance, acquire};
use tempfile::TempDir;

#[test]
fn 같은_데이터_폴더로_또_켜면_이미_떠_있다고_알고_먼저_뜬_fit에_창을_보여_달라고_한다() {
    let data = TempDir::new().unwrap();
    let Instance::First(first) = acquire(data.path()) else {
        panic!("처음 켠 FIT는 첫 실행");
    };
    assert!(
        !first.wait_show(Some(Duration::from_millis(50))),
        "신호가 없으면 기다리다 만다"
    );

    let Instance::Running(second) = acquire(data.path()) else {
        panic!("같은 데이터 폴더로 또 켜면 이미 떠 있다");
    };
    // 먼저 뜬 FIT는 다른 스레드에서 신호를 기다린다 (desktop::run과 같은 모양)
    let waiter = first.clone();
    let waiting = std::thread::spawn(move || waiter.wait_show(Some(Duration::from_secs(5))));
    second.ask_to_show();
    assert!(waiting.join().unwrap(), "창을 보여 달라는 신호를 받는다");
    assert!(
        !first.wait_show(Some(Duration::from_millis(50))),
        "한 번 받은 신호는 다시 오지 않는다"
    );
}

#[test]
fn 데이터_폴더가_다르면_따로_뜨고_먼저_뜬_fit이_끝나면_다시_첫_실행이_된다() {
    let a = TempDir::new().unwrap();
    let b = TempDir::new().unwrap();
    let first = acquire(a.path());
    assert!(matches!(first, Instance::First(_)));
    assert!(
        matches!(acquire(b.path()), Instance::First(_)),
        "다른 데이터 폴더(테스트 서버 등)는 따로"
    );
    drop(first);
    assert!(
        matches!(acquire(a.path()), Instance::First(_)),
        "먼저 뜬 FIT가 끝나면 다음 실행이 첫 실행"
    );
}
