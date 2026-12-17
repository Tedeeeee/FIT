//! FIT: 나만의 AI 에이전트 하네스 & 멀티에이전트 관제실.
//!
//! - `harness`: 아래층 작은 하네스. LLM 호출 → 도구 실행 → 훅 검사를 도는 에이전트 루프.
//! - `control`: 위층 관제실. 여러 에이전트 세션을 띄우고 상태를 관리하며 웹 UI로 보여 준다.
//! - `brand`: FIT 마크(주황 동그라미 + ƒ)를 창 아이콘용 픽셀로 그린다.
//! - `instance`: 데이터 폴더마다 FIT를 하나만 띄운다 (두 번째 실행은 먼저 뜬 FIT의 창을 보여 준다).
//!
//! 전체 흐름은 `docs/flow.md`에 정리되어 있다.

pub mod brand;
pub mod control;
pub mod harness;
pub mod instance;
mod util;
