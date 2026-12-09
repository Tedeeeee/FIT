# FIT 진행 현황 (STATUS)

> 새 PC나 새 세션에서 작업을 이어받을 때 가장 먼저 읽는 인수인계 파일입니다.

## 현재 위치
- **현재 단계**: **마일스톤 1 (아래층 작은 하네스)** 1차 코어 구현 및 Mock 자동 테스트 완료 → 2차 단계(로컬 도구 + 전수 로깅 + 구독 CLI 연동) 준비
- **최종 갱신**: 2026-12-09

## 완료된 항목
- [x] `FIT` GitHub 저장소 연결 (`https://github.com/Tedeeeee/FIT.git`) 및 개인 git 작성자 설정
- [x] Part 1 ~ 6 이론·아키텍처 교차 검증 완료 (학습 저장소 `temp/harness` 반영)
- [x] 4단계 마일스톤 및 기술 스택 결정 ([ADR-0001](adr/0001-tech-stack.md))
- [x] 프로젝트 공통 지침(`AGENTS.md`, `CLAUDE.md`) 및 인수인계 문서(`docs/STATUS.md`) 구성
- [x] Spring Boot 4.2.0 + Java 25 LTS + Gradle 9.9.3 Wrapper 프로젝트 초기화 (`./gradlew test` 통과)
- [x] 아래층 하네스 코어 구현 (`AgentEvent`, `LlmClient`/`StopReason`, `ToolRegistry`, 4개 `HookPoint`/`HookRunner`, `AgentLoop` 비동기·에스컬레이션) 및 Claude 교차 리뷰 반영 완료 (`SpringBootTest` 1건 + 하네스 단위/Mock 테스트 22건 = 총 23건 통과)

## 마일스톤 체크리스트

### 마일스톤 1: 아래층 작은 하네스 (코어 엔진)
- [x] Spring Boot 4.2.0 + Gradle 9.9.3 (Java 25 LTS) 프로젝트 초기화 및 실행 확인
- [x] 비동기 이벤트 모델(`TurnStarted`, `TurnRetried`, `ToolRequested`, `ToolBlocked`, `ToolExecuted`, `NeedsUserInput`, `TurnCompleted`, `TurnFailed`) 정의
- [x] 모델/CLI 호출 추상화(`LlmClient` + `StopReason` 4분기 + `MockLlmClient` 테스트)
- [x] 공통 `Tool` 인터페이스 및 복원력 파이프라인(`ToolRegistry`) 구현
- [x] 최소 4개 훅 엔진(`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`) + 연속 N회 차단 시 `Needs You` 에스컬레이션
- [ ] 실제 로컬 도구(`read`, `edit`, `grep`, `bash`) + 워크스페이스 경계 검증
- [ ] 구독 CLI 연동 어댑터(`claude -p` / `agy -p` stream-json)
- [ ] 전수 로깅(JSONL/SQLite) + 통합 테스트

### 마일스톤 2: 위층 관제실 MVP (로컬 웹 UI + `Needs You`)
- [ ] `AgentAdapter` 공통 인터페이스 및 벤더 어댑터(FIT 하네스 · `claude` · `agy` · `codex`)
- [ ] 세션 상태 머신(`Working` / `Needs You` / `Unread` / `Done` / `Failed`)
- [ ] 자율성 수준 & 알림 수준 설정
- [ ] 로컬 웹 관제실 UI (사이드바, `Needs You` 필터, 실시간 스트림)

### 마일스톤 3: 격리와 공용 기억
- [ ] 세션별 Git Worktree 자동 생성·정리·롤백
- [ ] 벤더 중립 Project Memory 카드(마크다운, LLM Wiki) + UI 편집/삭제
- [ ] SQLite FTS5(BM25) 과거 세션·메모리 통합 검색

### 마일스톤 4: 멀티 오케스트레이션
- [ ] 역할별 전문화 (`중앙 관리자(Supervisor)` + `워커` + `리뷰어(Critic)`)
- [ ] SQLite Mission DAG 상태 머신(`nodes` + `dependencies`)
- [ ] `Gate 1` 계획 승인 · 실패 노드 단독 재실행 · `Gate 2` 최종 검수

## 다음 세션에서 바로 할 일
1. **마일스톤 1 — 2차 구현 (Gate 1 합의 후 진행)**:
   - 실제 로컬 도구(`read_file`, `write_file`, `list_files`, `bash`) + 워크스페이스 경로 탈출 차단 훅
   - 도구 호출·훅 차단 전수 로깅(JSONL)
   - 구독 CLI 연동 프로토타입 (`claude -p --output-format stream-json` / `agy -p --output-format stream-json` 실제 출력 포맷 확인 및 어댑터 연결)
