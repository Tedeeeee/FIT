# FIT 진행 현황 (STATUS)

> 새 PC나 새 세션에서 작업을 이어받을 때 가장 먼저 읽는 인수인계 파일입니다.

## 현재 위치
- **현재 단계**: **마일스톤 2 (위층 관제실 MVP — 로컬 웹 UI + `Needs You` 상태 머신) 1차 구현 및 테스트 완료** → 교차 리뷰·실행 확인 후 커밋 예정
- **최종 갱신**: 2026-12-09

## 완료된 항목
- [x] `FIT` GitHub 저장소 연결 (`https://github.com/Tedeeeee/FIT.git`) 및 개인 git 작성자 설정
- [x] Part 1 ~ 6 이론·아키텍처 교차 검증 완료 (학습 저장소 `temp/harness` 반영)
- [x] 4단계 마일스톤 및 기술 스택 결정 ([ADR-0001](adr/0001-tech-stack.md))
- [x] 프로젝트 공통 지침(`AGENTS.md`, `CLAUDE.md`) 및 인수인계 문서(`docs/STATUS.md`) 구성
- [x] Spring Boot 4.2.0 + Java 25 LTS + Gradle 9.9.3 Wrapper 프로젝트 초기화 (`./gradlew test` 통과)
- [x] 아래층 하네스 코어 구현 (`AgentEvent`, `LlmClient`/`StopReason`, `ToolRegistry`, 4개 `HookPoint`/`HookRunner`, `AgentLoop`) 및 Claude 교차 리뷰 반영 완료
- [x] 실제 로컬 도구 4종(`read_file`, `write_file`, `list_files`, `bash`), `WorkspacePathGuard`(실경로·8.3 짧은 이름 방어), `WorkspaceSecurityHook`(`PreToolUse`), `JsonlEventLogger`, 구독 CLI(`claude` · `agy`) `stream-json` 텍스트 위임 어댑터 구현 및 Claude 2차 교차 리뷰 반영 완료 (마일스톤 1 총 36건 통과)
- [x] 위층 관제실 MVP 구현 (`AgentAdapter` + `DemoHarnessAdapter` + `CliAgentAdapter`, `SessionStateMachine`, `SessionManager` SSOT 코어, REST `/api/sessions` + WebSocket `/ws/sessions`, 다크 테마 로컬 웹 UI `index.html`) — **전체 53건 테스트 통과** (M1 36건 + M2 17건)

## 마일스톤 체크리스트

### 마일스톤 1: 아래층 작은 하네스 (코어 엔진) — 완료
- [x] Spring Boot 4.2.0 + Gradle 9.9.3 (Java 25 LTS) 프로젝트 초기화 및 실행 확인
- [x] 비동기 이벤트 모델(`TurnStarted`, `TurnRetried`, `ToolRequested`, `ToolBlocked`, `ToolExecuted`, `NeedsUserInput`, `TurnCompleted`, `TurnFailed`) 정의
- [x] 모델/CLI 호출 추상화(`LlmClient` + `StopReason` 4분기 + `MockLlmClient` 테스트)
- [x] 공통 `Tool` 인터페이스 및 복원력 파이프라인(`ToolRegistry`) 구현
- [x] 최소 4개 훅 엔진(`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`) + 연속/누적 차단 상한 시 `Needs You` 에스컬레이션
- [x] 실제 로컬 도구(`read_file`, `write_file`, `list_files`, `bash`) + 워크스페이스 경계 검증(`WorkspacePathGuard`, `WorkspaceSecurityHook`)
- [x] 구독 CLI 연동 어댑터(`CliStreamParser`, `CliProcessRunner`, `CliLlmClient` — `claude` / `agy` stdin + `stream-json` 텍스트 위임)
- [x] 전수 로깅(`JsonlEventLogger`) + 실제 파일·대용량 출력·한글·8.3 경로·타임아웃 통합 테스트 (총 36건 통과)

### 마일스톤 2: 위층 관제실 MVP (로컬 웹 UI + `Needs You`) — 1차 구현 완료 (교차 리뷰 대기)
- [x] `AgentAdapter` 공통 인터페이스 및 어댑터(`fit-demo` 체험 하네스 · `claude-cli` · `agy-cli`)
- [x] 결정론적 세션 상태 머신(`WORKING` / `NEEDS_YOU` / `UNREAD` / `DONE` / `FAILED` / `CANCELLED`) 및 `SIDEBAR_ORDER` 우선순위 정렬
- [x] 자율성 수준(`MANUAL`/`ASSISTED`/`AUTO`) & 알림 수준(`ALL`/`ERRORS_AND_APPROVALS`/`NEEDS_YOU_ONLY`) 설정
- [x] REST API(`/api/adapters`, `/api/sessions`) + WebSocket(`/ws/sessions`) + 로컬 웹 관제실 UI(`src/main/resources/static/index.html`)
- [x] 관제실 단위·통합 테스트 17건 추가 및 전체 53건 통과 (`.\gradlew.bat clean test`)

### 마일스톤 3: 격리와 공용 기억
- [ ] 세션별 Git Worktree 자동 생성·정리·롤백
- [ ] 벤더 중립 Project Memory 카드(마크다운, LLM Wiki) + UI 편집/삭제
- [ ] SQLite FTS5(BM25) 과거 세션·메모리 통합 검색

### 마일스톤 4: 멀티 오케스트레이션
- [ ] 역할별 전문화 (`중앙 관리자(Supervisor)` + `워커` + `리뷰어(Critic)`)
- [ ] SQLite Mission DAG 상태 머신(`nodes` + `dependencies`)
- [ ] `Gate 1` 계획 승인 · 실패 노드 단독 재실행 · `Gate 2` 최종 검수

## 다음 세션에서 바로 할 일
1. **마일스톤 2 마무리**:
   - Claude 교차 리뷰 진행 및 지적 사항 반영 (선택)
   - `.\gradlew.bat bootRun`으로 `http://localhost:8080` 로컬 웹 관제실 실동작 확인 후 커밋·푸시
2. **마일스톤 3 — 격리와 공용 기억 (Gate 1 설계 합의 후 진행)**:
   - 세션별 Git Worktree 자동 생성·정리·롤백
   - 벤더 중립 Project Memory 카드 + SQLite FTS5 검색
