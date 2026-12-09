# FIT

> 나만의 AI 에이전트 하네스 & 멀티에이전트 관제실 (ADE)

남이 만든 도구를 쓰는 데서 멈추지 않고, **아래층(작은 하네스 본체)**부터 **위층(`with-hide/hide` 스타일의 멀티에이전트 관제실)**까지 직접 설계·구현하며 원리를 체득하는 프로젝트입니다.

## 핵심 목표
- **개입은 최소화하고, 통제권은 놓지 않는다**: 사소한 확인·알림 소음은 걷어내고, 사람의 결정이 꼭 필요한 순간(`Gate 1` · `확인 필요` · `Gate 2`)만 집중해서 다룬다.
- **구독 기반 CLI 연동**: 추가 API 과금 없이 이미 로그인된 에이전트 CLI(`claude`, `agy`, `codex`)와 내가 만든 아래층 하네스를 공통 어댑터로 함께 운용한다.
- **이론 공부와 구현의 분리**: 이론·개념 노트는 별도 학습 저장소에서 관리하고, 이 저장소에는 **실제 구현과 구현에 직접 필요한 설계 문서**만 남긴다.

## 5단계 마일스톤

| 마일스톤 | 목표 | 핵심 부품 |
| :-: | --- | --- |
| **M1** | 아래층 작은 하네스 동작 (완료, 학습용으로 유지) | 비동기 이벤트 루프, 공통 `Tool`(복원력 파이프라인), `append-only` 지침/메모리 목차, 최소 4훅(`SessionStart`·`PreToolUse`·`PostToolUse`·`Stop`), 전수 로깅, 자체 자동 테스트 |
| **M2** | 위층 관제실 MVP (로컬 웹 UI) (완료) | `AgentAdapter`(내 하네스 · `claude` · `agy` · `codex`), `작업 중 / 확인 필요 / 안 읽음 / 완료` 상태 머신, 자율성·알림 수준, N회 막힘 시 `확인 필요` 에스컬레이션 |
| **M3** | 터미널 세션과 격리 ([ADR-0003](docs/adr/0003-terminal-sessions.md)) | 세션마다 Git Worktree + CLI를 진짜 터미널(PTY)로 실행하고 웹 UI에 표시, CLI가 자기 도구로 작업, CLI hook으로 상태(확인 필요·완료) 판정, 가드레일 hook |
| **M4** | 공용 기억 | 벤더 중립 Project Memory 카드(LLM Wiki), SQLite FTS(BM25) 통합 검색 |
| **M5** | 멀티 오케스트레이션 | `중앙 관리자(Supervisor) + 워커 + 리뷰어(Critic)`, SQLite Mission DAG 상태 머신(`Gate 1` 승인 → 의존성 실행 → 실패 노드만 재실행 → `Gate 2` 검수) |

## 기술 스택
- **Backend Core**: Rust (edition 2024) 단일 실행 파일 — `tokio` + `axum`(REST·WebSocket), `serde`, Windows Job Object 프로세스 트리 제어 ([ADR-0002](docs/adr/0002-rust-migration.md))
- **Storage**: SQLite (세션·로그·메모리 카드·Mission DAG 상태 저장, 추후 FTS5) — M3부터
- **Agent Runtime**: 구독 로그인된 로컬 CLI(`claude`, `agy`, `codex`) + 자체 하네스
- **UI**: 바이너리에 내장된 관제실 화면 (`ui/index.html`)을 FIT 자기 창(`tao` + `wry`, Windows는 WebView2)에 띄운다 ([ADR-0004](docs/adr/0004-desktop-window.md)). 터미널 화면은 xterm.js

## 실행
```bash
cargo run --release                     # FIT 창이 뜬다 (서버는 뒤에서 http://127.0.0.1:8080)
cargo run --release -- --server         # 창 없이 서버만 (브라우저로 접속, Ctrl+C로 종료)
cargo run --release -- --server --port 18080 # 포트 바꾸기
cargo test                          # 동작 명세 테스트
```
설정은 저장소 루트의 [`fit.toml`](fit.toml)에서 바꾼다 (파일이 없으면 내장 기본값).

## 문서 안내
- 동작 흐름 (코드를 읽지 않고 파악): [`docs/flow.md`](docs/flow.md)
- 에이전트 작업 규칙 및 프로젝트 지도: [`AGENTS.md`](AGENTS.md)
- 현재 진도 및 다음 작업 인수인계: [`docs/STATUS.md`](docs/STATUS.md)
- 주요 설계 결정 기록 (ADR): [`docs/adr/`](docs/adr/)
