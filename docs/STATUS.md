# FIT 진행 현황 (STATUS)

> 새 PC나 새 세션에서 작업을 이어받을 때 가장 먼저 읽는 인수인계 파일입니다.

## 현재 위치
- **현재 단계**: 초기 세팅 완료 → **마일스톤 1 (아래층 작은 하네스)** 설계(Gate 1) 진입 전
- **최종 갱신**: 2026-12-09

## 완료된 항목
- [x] `FIT` GitHub 저장소 연결 (`https://github.com/Tedeeeee/FIT.git`) 및 개인 git 작성자 설정
- [x] Part 1 ~ 6 이론·아키텍처 교차 검증 완료 (학습 저장소 `temp/harness` 반영)
- [x] 4단계 마일스톤 및 기술 스택 결정 ([ADR-0001](adr/0001-tech-stack.md))
- [x] 프로젝트 공통 지침(`AGENTS.md`, `CLAUDE.md`) 및 인수인계 문서(`docs/STATUS.md`) 구성

## 마일스톤 체크리스트

### 마일스톤 1: 아래층 작은 하네스 (코어 엔진)
- [ ] Spring Boot 4.x + Gradle 9.x (Java 25 LTS) 프로젝트 초기화 및 실행 확인
- [ ] 비동기 이벤트 모델(`TurnStarted`, `ToolRequested`, `ToolExecuted`, `NeedsUserInput`, `TurnCompleted`, `TurnFailed`) 정의
- [ ] 모델/CLI 호출 추상화(`LlmClient` — `MockLlmClient` + 구독 CLI 어댑터)
- [ ] 공통 `Tool` 인터페이스 및 기본 로컬 도구(`read`, `edit`, `grep`, `bash`) + 워크스페이스 경계 검증
- [ ] 최소 4개 훅 엔진(`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`) + 연속 N회 차단 시 `Needs You` 에스컬레이션
- [ ] 전수 로깅(JSONL/SQLite) + FIT 자체 Mock 자동 테스트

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
1. **마일스톤 1 Gate 1 상세 설계 확정**:
   - 구독 CLI 연동 범위 확인 (`claude -p --output-format stream-json` / `agy -p --output-format stream-json` 실제 출력 포맷 1회 테스트)
   - 마일스톤 1의 패키지 구조와 핵심 인터페이스 초안 합의
2. Spring Boot 4.x + Java 25 LTS + Gradle 9.x Wrapper 프로젝트 뼈대 생성 및 `./gradlew test` 통과 확인
