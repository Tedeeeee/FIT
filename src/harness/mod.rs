//! 아래층 하네스: LLM 호출 → 도구 실행 → 훅 검사를 반복하는 에이전트 루프와 그 부품.

pub mod agent_loop;
pub mod cli;
pub mod event;
pub mod hook;
pub mod llm;
pub mod log;
pub mod process;
pub mod tool;
