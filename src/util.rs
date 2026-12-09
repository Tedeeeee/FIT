//! 여러 모듈이 함께 쓰는 작은 도우미.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// 패닉을 잡아 오류 문자열로 바꾼다. 훅·도구·리스너처럼 외부 코드가 루프 전체를 멈추지 못하게 할 때 쓴다.
pub(crate) fn catch_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|payload| format!("패닉: {}", panic_message(payload.as_ref())))
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "알 수 없는 패닉".to_string()
    }
}

pub(crate) fn has_text(text: Option<&str>) -> bool {
    text.is_some_and(|t| !t.trim().is_empty())
}

/// 공백을 하나로 접고 `max_chars`자를 넘으면 잘라 "..."을 붙인다.
pub(crate) fn abbreviate(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max_chars {
        single
    } else {
        format!("{}...", single.chars().take(max_chars).collect::<String>())
    }
}
