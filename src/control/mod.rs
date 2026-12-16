//! 위층 관제실: 여러 에이전트 세션을 띄우고, 상태를 규칙 코드로 관리하고, REST·WebSocket으로 웹 UI에 보여 준다.

pub mod adapter;
pub mod config;
pub mod diff_store;
pub mod flow;
pub mod guard;
pub mod hooks;
pub mod journal;
pub mod memory;
pub mod model;
pub mod projects;
pub mod rollback;
pub mod search;
pub mod session_manager;
pub mod session_store;
pub mod state_machine;
pub mod terminal;
pub mod usage;
pub mod web;
pub mod worktree;
pub mod worktree_service;
