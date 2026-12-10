# FIT 진행 현황 (STATUS)

> 새 PC나 새 세션에서 작업을 이어받을 때 가장 먼저 읽는 인수인계 파일입니다.

## 현재 위치
- **현재 단계**: 마일스톤 3(터미널 세션과 격리) 거의 마무리 + 마일스톤 5(오케스트레이션) 작은 판 동작. 지금은 **매일 쓰기 좋게 다듬는 중**(dogfooding) — 단일 세션은 원본 폴더에서 바로, 이름 붙인 워크트리, 화면 정리.
- **흐름 문서**: 코드를 읽지 않고 동작을 파악하려면 [`docs/flow.md`](flow.md)부터 본다 (6-0절 = 세션이 일하는 곳).
- **빌드·실행**: `cargo test` (**248건 통과**, 2026-12-10) · `cargo run --release` (FIT 창이 뜸, `--server`면 창 없이 `http://127.0.0.1:8080`, 설정은 `fit.toml`). Java 마지막 상태는 태그 `java-final`.
- **최종 갱신**: 2026-12-10

## 완료된 항목
- [x] `FIT` GitHub 저장소 연결 (`https://github.com/Tedeeeee/FIT.git`) 및 개인 git 작성자 설정
- [x] Part 1 ~ 6 이론·아키텍처 교차 검증 완료 (학습 저장소 `temp/harness` 반영)
- [x] 4단계 마일스톤 및 기술 스택 결정 ([ADR-0001](adr/0001-tech-stack.md))
- [x] 프로젝트 공통 지침(`AGENTS.md`, `CLAUDE.md`) 및 인수인계 문서(`docs/STATUS.md`) 구성
- [x] Spring Boot 4.2.0 + Java 25 LTS + Gradle 9.9.3 Wrapper 프로젝트 초기화 (`./gradlew test` 통과)
- [x] 아래층 하네스 코어 구현 (`AgentEvent`, `LlmClient`/`StopReason`, `ToolRegistry`, 4개 `HookPoint`/`HookRunner`, `AgentLoop`) 및 Claude 교차 리뷰 반영 완료
- [x] 실제 로컬 도구 4종(`read_file`, `write_file`, `list_files`, `bash`), `WorkspacePathGuard`(실경로·8.3 짧은 이름 방어), `WorkspaceSecurityHook`(`PreToolUse`), `JsonlEventLogger`, 구독 CLI(`claude` · `agy`) `stream-json` 텍스트 위임 어댑터 구현 및 Claude 2차 교차 리뷰 반영 완료 (마일스톤 1 총 36건 통과)
- [x] 위층 관제실 MVP 구현 (`AgentAdapter` + `DemoHarnessAdapter` + `CliAgentAdapter`, `SessionStateMachine`, `SessionManager` SSOT 코어, REST `/api/sessions` + WebSocket `/ws/sessions`, 다크 테마 로컬 웹 UI `index.html`) — **전체 53건 테스트 통과** (M1 36건 + M2 17건)
- [x] 마일스톤 2 Claude 리뷰 반영: CLI 내장 도구 자율성 무관 상시 차단(`--tools ""`), 취소 시 CLI 프로세스 트리 즉시 종료, 취소 후 늦은 `FAILED` 결과·예외가 `CANCELLED`를 덮어쓰지 않게 수정, 서버 `127.0.0.1` 바인딩 — **전체 56건 통과**, 실제 `claude-cli` 세션 취소 시 `claude.exe` 281ms 내 종료 확인
- [x] `agy` 내장 도구 잠금: 기본 실행 시 `write_file`·`run_command`가 승인 없이 실행되는 것을 실측 → `--settings` 임시 파일(`toolPermission: strict` + `permissions.deny` 5종)로 차단, stream-json에서 도구 실행(`DONE`)이 보이면 세션을 실패 처리하는 2차 방어 추가 — **전체 58건 통과**, FIT 경유 `agy-cli` 세션에서 쓰기·셸·`.env` 읽기 모두 거부 확인
- [x] `codex` 구독 CLI 어댑터(`codex-cli`) 추가: `codex exec --json --ephemeral --ignore-user-config --sandbox read-only` + 셸 도구·커넥터·플러그인·브라우저 등 기능 플래그 비활성화, JSONL 파서와 도구 실행 감지 2차 방어 — **전체 62건 통과**, FIT 경유 세션에서 인사 정상 완료·쓰기/셸/읽기 모두 차단·취소 시 cmd→node→`codex.exe` 131ms 내 종료 확인
- [x] `Needs You` 상태 이름을 `확인 필요`(`NEEDS_REVIEW`)로 변경 (UI 표기 한국어 통일)
- [x] 세션별 모델 선택: `/api/adapters`가 어댑터별 `models`·`defaultModel`을 내려주고, 세션 생성 시 `model`을 받아 목록 밖 값은 400으로 거절, 스냅샷·UI에 모델 표시. 목록은 `application.properties`(`fit.cli.*-models`, `fit.cli.*-model`)에서 관리 — **전체 68건 통과**, 실제 `claude`(`haiku`)·`agy`(`gemini-4-neon-low`)·`codex`(`gpt-5.6-terra`) 세션이 지정 모델로 실행되는 것을 프로세스 명령줄로 확인
- [x] `codex` 웹 검색 잠금: `gpt-5.6-terra`가 스스로 `web_search`를 실행하는 것을 실측 → `-c web_search=disabled` 추가 (웹 검색을 직접 시켜도 실행되지 않음 확인)
- [x] **백엔드 Java → Rust 전환** ([ADR-0002](adr/0002-rust-migration.md)): 같은 동작·메시지·REST/WebSocket API를 유지하고 UI(`ui/index.html`)는 그대로 바이너리에 내장. 설정은 `application.properties` → `fit.toml`, CLI 프로세스 트리 종료는 Windows Job Object. Java 테스트 68건을 한글 이름 Rust 테스트로 옮기고 보강해 **전체 77건 통과**, `cargo clippy` 경고 0
  - 실서버(18080) 동등성 확인: 체험 하네스 3종(정상·확인 필요·`.env` 차단), 400/404 응답, `claude`(`haiku`)·`agy`(`gemini-4-neon-low`)·`codex`(`gpt-5.6-terra`) 정상 완료, 3개 CLI 동시 취소 후 1초 뒤 확인 시 손자 프로세스까지 7개 모두 종료·`CANCELLED` 유지, 파일 쓰기·셸·읽기·웹 검색 공격 모두 차단(파일 미생성), WebSocket 스냅샷 전송·출처 검사(localhost 101 / 외부 403)·UI 화면 확인
  - 전환 중 고친 점: WebSocket 종료 시 Close 응답을 보내 정상 종료(1000)되게 함, Origin 헤더가 UTF-8이 아니면 거부, JSONL 시각을 `Z` 형식으로 통일
  - 재검증 (push된 상태 기준): GitHub에서 새로 clone해 `cargo fmt --check`·`clippy`(경고 0)·`cargo test`(77건) 통과, Java 테스트 68건이 Rust 테스트와 1:1 대응함을 이름으로 대조, release 바이너리를 실제 Edge로 조작한 UI E2E 9개 시나리오 통과(읽음 처리·확인 필요 필터·설정 변경·CLI 3종 실행·취소 버튼), `fit.toml` 없는 폴더에서 내장 기본값으로 실행, Ctrl+C 종료가 WebSocket 연결 중·CLI 실행 중에도 1초 안에 되고 자식 CLI까지 정리됨
  - 미검증: macOS/Linux 프로세스 그룹 종료 경로(Windows에서만 실행해 봄), 동시 세션 다수·장시간 실행
- [x] 새 PC(Windows 11) 준비 확인: rustup + VS Build Tools C++ 워크로드·Windows SDK 설치 후 `cargo test` 77건 통과, release 서버에서 `fit-demo` 3종 시나리오와 실제 `claude-cli`(`haiku`) 세션 완료 확인
- [x] **로드맵 조정** ([ADR-0003](adr/0003-terminal-sessions.md)): 목표인 Hide·Orca는 CLI를 진짜 터미널로 띄우고 자기 도구로 일하게 한 뒤 hook으로 세션을 읽는 구조임을 확인 → M3를 "터미널 세션 + Worktree + CLI hook 상태 연동"으로 바꾸고, 기존 M3 후반(메모리)·M4(오케스트레이션)를 M4·M5로 미룸. API 키 연동은 하지 않고 구독 CLI만 쓴다

## 마일스톤 체크리스트

### 마일스톤 1: 아래층 작은 하네스 (코어 엔진) — 완료
- [x] Spring Boot 4.2.0 + Gradle 9.9.3 (Java 25 LTS) 프로젝트 초기화 및 실행 확인 (이후 Rust로 전환)
- [x] 비동기 이벤트 모델(`TurnStarted`, `TurnRetried`, `ToolRequested`, `ToolBlocked`, `ToolExecuted`, `NeedsUserInput`, `TurnCompleted`, `TurnFailed`) 정의
- [x] 모델/CLI 호출 추상화(`LlmClient` + `StopReason` 4분기 + `MockLlmClient` 테스트)
- [x] 공통 `Tool` 인터페이스 및 복원력 파이프라인(`ToolRegistry`) 구현
- [x] 최소 4개 훅 엔진(`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`) + 연속/누적 차단 상한 시 `확인 필요` 에스컬레이션
- [x] 실제 로컬 도구(`read_file`, `write_file`, `list_files`, `bash`) + 워크스페이스 경계 검증(`WorkspacePathGuard`, `WorkspaceSecurityHook`)
- [x] 구독 CLI 연동 어댑터(`CliStreamParser`, `CliProcessRunner`, `CliLlmClient` — `claude` / `agy` stdin + `stream-json` 텍스트 위임)
- [x] 전수 로깅(`JsonlEventLogger`) + 실제 파일·대용량 출력·한글·8.3 경로·타임아웃 통합 테스트 (총 36건 통과)

### 마일스톤 2: 위층 관제실 MVP (로컬 웹 UI + `확인 필요` 상태) — 완료
- [x] `AgentAdapter` 공통 인터페이스 및 어댑터(`fit-demo` 체험 하네스 · `claude-cli` · `agy-cli` · `codex-cli`)
- [x] 결정론적 세션 상태 머신(`WORKING` / `NEEDS_REVIEW`(확인 필요) / `UNREAD` / `DONE` / `FAILED` / `CANCELLED`) 및 `SIDEBAR_ORDER` 우선순위 정렬
- [x] 자율성 수준(`MANUAL`/`ASSISTED`/`AUTO`) & 알림 수준(`ALL`/`ERRORS_AND_APPROVALS`/`NEEDS_REVIEW_ONLY`) 설정
- [x] REST API(`/api/adapters`, `/api/sessions`) + WebSocket(`/ws/sessions`) + 로컬 웹 관제실 UI(`ui/index.html`)
- [x] 관제실 단위·통합 테스트 17건 추가 및 전체 53건 통과 (Java 시절)
- [x] 리뷰 반영(내장 도구 상시 차단·취소 즉시 종료·`CANCELLED` 유지·localhost 바인딩) 및 회귀 테스트 3건 추가 (전체 56건 통과)
- [x] `agy` 내장 도구 잠금(`--settings` strict + deny 규칙) 및 도구 실행 감지 2차 방어, 테스트 2건 추가 (전체 58건 통과)
- [x] `codex-cli` 어댑터 추가(read-only 샌드박스 + 셸 도구 비활성화 + JSONL 파서·도구 실행 감지), 테스트 4건 추가 (전체 62건 통과)
- [x] 세션별 모델 선택(어댑터별 목록·기본값, 목록 밖 거절) 및 `codex` 웹 검색 잠금, 테스트 6건 추가 (전체 68건 통과)

> **알려진 한계 (M2 범위 밖)**
> - CLI 어댑터(`claude-cli`, `agy-cli`, `codex-cli`)는 내장 도구 없이 텍스트 응답만 위임하므로 파일 수정 등 실제 작업은 못 한다. AUTO와 ASSISTED가 CLI 어댑터에서는 동일하게 동작한다.
> - `agy`는 Claude의 `--tools ""` 같은 끄기 옵션이 없어 `--settings` 잠금(`strict` + deny `command(*)`·`read_file(*)`·`write_file(*)`·`mcp(*)`·`read_url(*)`)으로 막는다. 설정 키는 공식 문서가 아니라 `agy` 바이너리와 실측으로 확인한 것이라 `agy` 업데이트 시 다시 확인해야 한다.
> - `agy`의 `search_web`, 서브에이전트(`invoke_subagent` 등), `schedule`, `run_workflow`, `swarm`은 deny 규칙 문법을 몰라 막혔는지 확인하지 않았다. 실제로 실행되면 2차 방어(도구 실행 감지)로 세션이 실패 처리된다.
> - `agy`는 대화 기록 저장을 끄는 옵션을 찾지 못해 FIT 세션이 `agy` 대화 기록에 남는다.
> - `codex`는 개인 `~/.codex/config.toml`을 무시한다(개인 설정의 `gpt-6.1-sol`은 ChatGPT 계정에서 400 오류). 실행 파일은 npm 설치본이라 기본값이 `codex.cmd`(`fit.toml`의 `[cli.codex] executable`)다.
> - 모델 목록은 고정 목록이다(2026-12-09 기준 실측: `claude` 별칭 4종, `agy models` 결과 중 Orchestrator 3종 제외 17종, `codex` `gpt-5.6-luna`·`gpt-5.6-terra`). CLI 쪽 모델 이름이 바뀌면 `fit.toml`을 고쳐야 하며, 없는 모델로 실행하면 CLI 오류로 세션이 `FAILED` 처리된다.
> - `codex`가 막힌 도구 시도는 `--json`이 아니라 stderr에만 남아서, 2차 방어는 실제로 실행된 도구(`command_execution`·`file_change`·`mcp_tool_call`·`web_search`)만 잡는다. 호출 1회 입력이 약 3~4만 토큰으로 무겁다.
> - 세션 로그 무제한 누적, 실행 중 자율성 변경 미반영은 남아 있다.

### 마일스톤 3: 터미널 세션과 격리 ([ADR-0003](adr/0003-terminal-sessions.md))
- [x] 세션별 Git Worktree 생성·변경 보기·남기기·버리기(롤백) 모듈 (`control::worktree::WorktreeManager`) — 임시 git 저장소 통합 테스트 14건 추가, **전체 91건 통과** (세션 실행과의 연결은 다음 단계)
- [x] CLI를 PTY(ConPTY) 대화형 터미널로 실행하고 웹 UI에 터미널 화면 표시·입력 — `claude-terminal` 어댑터(세션 시작 시 worktree 생성 → 그 안에서 `claude` 실행), `/ws/terminals/{id}`, xterm.js 6.0.0 내장, 테스트 17건 추가 (**전체 108건 통과**)
  - 실제 확인 (2026-12-09, Windows 11): 웹 UI에서 `claude`(`haiku`) 터미널 세션 시작 → `hello.txt`가 worktree에만 생성(원본 `main`·작업 폴더 무변경), 웹 터미널에서 한글 추가 질문 입력·응답, 새로고침 후 다시 열어도 화면 이어짐, `/exit` 후 세션 `UNREAD` + 작업 폴더·브랜치 안내
  - 고친 점: Windows ConPTY가 시작 시 커서 위치를 묻고(`ESC[6n`) 답을 기다려 화면을 열기 전엔 CLI가 멈추던 문제 → FIT가 첫 질문에 대신 답하고 기록에서 뺌
  - 데스크톱 창 확인 (2026-12-09): `fit.exe` 실행 시 `FIT 관제실` 창에 화면 정상 표시, 터미널 세션 실행 중 창을 닫으면 FIT와 그 세션의 `claude`가 함께 종료, `--server`는 창 없이 HTTP 200
  - 알아 둘 점: 터미널 `claude`는 개인 `~/.claude` 설정을 그대로 쓴다. 개인 설정이 auto mode면 승인 없이 파일을 고친다 (이번 확인에서도 auto mode로 바로 씀) → 4단계 가드레일 hook이 중요
  - **진짜 터미널처럼 보이게** (2026-12-10, 사용자 지적 "여기서 띄운 cli는 가짜 cli 같다"): ① 색이 다 빠진 원인은 FIT를 띄운 셸의 `NO_COLOR=1`이 CLI까지 넘어간 것 → 물려받은 환경 변수 중 색 끄기(`NO_COLOR`·`FORCE_COLOR`)와 부모 에이전트의 세션 표시(`CLAUDECODE`·`CLAUDE_CODE_SESSION_ID` 등·`AI_AGENT`·`ORCA_*`·`CODEX_SANDBOX*`·`FIT_HOOK_*`)는 넘기지 않음(`terminal::is_blocked_inherited_env`, 어댑터가 직접 넣는 값은 그대로) ② 로고 줄무늬: xterm.js 기본(DOM) 그리기가 블록 문자를 D2Coding 글꼴로 그려 칸 사이에 틈 → WebGL addon(`@xterm/addon-webgl` 0.19.0, MIT)으로 칸에 맞춰 직접 그림. WebGL은 글자 폭을 정수 픽셀로 내리므로 글꼴 크기를 화면 배율에 맞춰 고름(100%면 14px) ③ 오른쪽 두어 칸·맨 아래 줄 잘림: 화면 전체 `border-box` 때문에 FitAddon이 안쪽 여백까지 넣어 계산 → 터미널 칸만 `content-box` ④ 스크롤 영역 테두리(흰 세로줄)를 바탕색으로 — 테스트 2건 추가 (**전체 248건 통과**)
    - 실제 확인: `NO_COLOR=1`로 띄운 시험 서버에서 사용자 화면(흰 로고·회색 글자 없음)이 그대로 재현됨. 고친 뒤 headless Edge와 실제 FIT 창(WebView2, WebGL2)에서 claude(`claude-haiku-5-5`)·agy(`gemini-4-hydrogen-low`) 로고·색이 Windows Terminal과 같게 나오고, 창 폭 1440·1100에서 오른쪽·아래 잘림 없음
- [x] 작업 폴더 정리 (원래 5단계를 앞당김): `작업 폴더` 탭 + 터미널 세션 상단 줄에서 변경 보기·남기기·버리기, 터미널이 돌면 거절, 기준 브랜치에 합쳐지고 깨끗하면 폴더 자동 정리(브랜치는 남김), 기본 위치를 `%LOCALAPPDATA%\FIT\worktrees\<저장소 이름>`으로 옮김 — 테스트 15건 추가 (**전체 123건 통과**)
  - 실제 확인 (2026-12-09): `claude`(`haiku`) 세션이 `hello.txt` 생성 → 상단 줄에 `터미널 실행 중`·`커밋 안 한 변경 있음`, 실행 중 버리기 409 거절, 변경 보기에 `+안녕`, 취소 후 남기기 → 브랜치에 커밋 1개·폴더 정리, `작업 폴더` 탭에 `폴더 정리됨 · 브랜치만 남음`, 버리기(확인 창) → 브랜치까지 삭제
- [x] 관제실 화면 새 디자인 (`ui/index.html`만 변경, API·서버 그대로): 따뜻한 짙은 회색 + 주황 하나(주황은 `내 차례`에만). 사이드바는 `내 차례 / 작업 중 / 안 읽음 / 실패 / 지난 세션` 묶음, **홈**은 "세션 N개 중 M건이 내 차례" 요약·숫자 카드·결정할 것 카드·돌고 있는/끝난 세션, **세션 화면**은 헤더(에이전트·모델·브랜치) + `변경 사항 · 터미널 · 기록` 탭(파일별 +/− 목록과 diff), **새 세션**은 `Ctrl N` 작성 창(자율성·알림·체험 예시는 세부 설정), 확인 창·알림은 브라우저 기본 창 대신 자체 창. 레퍼런스: Dribbble Helm(홈)·Guildhall(세션)·Minimal Desktop UI(색) — 전체 125건 통과
  - 실제 확인 (2026-12-09, `--server` debug 빌드 + 브라우저): 체험 세션 3종으로 홈·사이드바·기록 탭·멈추기 확인 창(Esc 취소 포함)·지난 세션 묶음, 실제 `claude`(`haiku`) 터미널 세션으로 터미널 탭 입력·`/exit` 후 안 읽음·결과 줄, 변경 사항 탭에 `hello.txt +1`, 작업 폴더 화면에서 변경 보기 창·버리기(브랜치 삭제 확인), 창 폭 1024px 배치
  - 아직: 홈 결정 카드의 허락·거절·답장 버튼은 3단계 hook이 있어야 해서 지금은 `터미널에서 답하기`·`세션 열기`로 대신함. 아이콘은 직접 그린 SVG
  - 이어서 고친 점: 세션이 없을 때도 홈을 시안 구조(맡길 일 칸·숫자 카드·"FIT는 이렇게 일해요" 안내·오른쪽 목록)로 채움, 창 제목줄을 다크 테마로, 화면 글꼴 Pretendard 가변 글꼴(2.0MB, SIL OFL 1.1, `ui/vendor/LICENSE-pretendard.txt`)을 바이너리에 내장해 `/vendor/pretendard-variable.woff2`로 제공 — 테스트 1건 추가 (**전체 126건 통과**), release `fit.exe` 약 8.0MB
  - 자체 드롭다운: 브라우저·OS 기본 select 목록(파란 강조) 대신 화면 색에 맞춘 목록. 숨긴 `<select>`가 값·`change`를 그대로 가져 기존 코드는 그대로, 키보드(↑↓·Home·End·Enter·Esc) 지원, Esc는 목록만 닫음
  - **FIT 마크**: 주황 동그라미 가운데에 검정 ƒ (`ui/brand/fit-mark.svg`). 사이드바 로고·브라우저 탭 아이콘은 같은 SVG, 창 제목줄(32px)·작업 표시줄(128px) 아이콘은 `fit::brand::mark_rgba`가 같은 좌표로 직접 그림(이미지 파일·라이브러리 없음) — 테스트 3건 추가 (**전체 129건 통과**)
    - 2026-12-09 새 마크로 바꿈: 주황 동그라미 + **손글씨 `fit`**(f와 t를 한 번에 긋는 가로선, i 점). 사용자 스케치를 바탕으로 Antigravity가 그린 그림에서 글자 경계를 따 SVG 경로로 만들었다(원본과 차이 0.6%). 경로는 `ui/brand/fit-mark.path` 하나를 화면(`index.html`의 `MARK_PATH`, `fit-mark.svg`)과 창·`fit.exe` 아이콘(`src/brand.rs`)이 같이 쓰고, 테스트가 셋이 같은지 본다. 작은 아이콘(72px 미만)은 획이 흐려지지 않게 크기가 작을수록 글자를 조금 두껍게 칠한다
  - 창 위아래 정리: Windows 기본 제목줄을 끄고 FIT 제목줄(마크·저장소·창 단추, 빈 곳 끌기·두 번 눌러 최대화)을 직접 그림, 사이드바 로고 줄은 없앰. 맨 아래 상태 막대(연결 상태·세션 요약, 오른쪽은 CLI 사용량 자리). 실제 확인: 창에 시스템 제목줄 없음, 최대화해도 작업 표시줄을 안 가림, 최대화 단추 그림이 상태에 맞게 바뀜
  - 하단 상태 막대 오른쪽에 **CLI 구독 사용량**(Claude·Codex·Antigravity의 5h·주간·월간 %, 리셋 시각): `control::usage`, `GET /api/usage` (Codex는 app-server, agy는 `/usage`, Claude는 로그인 토큰으로 사용량 API — 토큰은 저장·기록·갱신 안 함)
  - **프로젝트 화면**: 제목줄 저장소 칩 → 프로젝트 고르기·빼기·경로로 추가, 새 세션 입력칸의 프로젝트 칸, 세션 헤더·목록에 프로젝트 이름. 답을 끝내 안 읽음이어도 터미널이 살아 있으면 "터미널 끄기"(터미널만 닫히고 상태·결과는 그대로). 에이전트 표시는 직접 그린 아이콘(Claude 불꽃·Codex 꽃·Antigravity 아치)
    - 프로젝트 고르는 곳을 사이드바 하나로: 프로젝트 줄을 누르면 그 프로젝트에서 바로 시작(입력칸으로, 새 흐름 화면이면 프로젝트만 바뀜), 접기·펼치기는 왼쪽 화살표. 입력칸·새 흐름의 프로젝트 드롭다운은 빼고 `○○에서` 표시만 남김 (고르는 곳이 셋이라 어색하다는 의견)
    - 오른쪽 화면은 고른 프로젝트의 공간 (사용자 의견: 모두가 같이 쓰는 곳이 아니라 프로젝트 개인 공간): 홈(인사·숫자 카드·결정할 것·세션·작업 폴더)·흐름 목록·작업 폴더 화면은 그 프로젝트 것만, 맨 위에 `프로젝트 이름 · 경로`. 사이드바 홈·흐름·작업 폴더 숫자도 그 프로젝트 기준, 다른 프로젝트의 내 차례는 프로젝트 줄 숫자로, 맨 아래 상태 막대는 전체 합계
    - 알아 둘 점: 새로 추가한 저장소에서 claude를 처음 띄우면 "이 폴더를 믿을까요?" 확인이 hook보다 먼저 떠서 세션이 "작업 중"에 머문다 (터미널 탭에서 직접 답해야 함)
  - 새 세션은 따로 뜨는 창 없이 **홈 위쪽 입력칸에서 바로** 쓰고 `Ctrl Enter`로 시작 (`새 세션`·`Ctrl N`은 홈으로 와서 커서를 둠). 긴 안내 문구는 빼고, 모델을 고를 수 없는 에이전트는 모델 칸을 숨김. 홈을 다시 그려도 입력칸은 옮기지 않아 쓰던 글·커서가 남음
  - **세션 화면은 터미널 중심** (사용자 의견: 기본은 터미널, 변경 사항·기록은 옆으로 열어 보기): 제목·단추 아래는 전부 터미널. `변경 사항`·`기록`은 위 단추로 오른쪽 옆 칸에 열고 닫는다(왼쪽 끝을 끌어 너비 조절, 이 PC에 기억). 터미널이 없는 세션은 가운데에 기록
  - 세션·프로젝트 줄 **오른쪽 클릭 메뉴** (세션: 열기·변경 사항·기록·읽음·이어 가기·경로/브랜치 복사·남기기·버리기·종료·목록에서 빼기 / 프로젝트: 새 세션·새 흐름·접기·경로 복사·목록에서 빼기). 그 밖의 곳은 브라우저 기본 메뉴(뒤로·새로 고침·인쇄)를 막고, 입력칸·터미널·고른 글자 위는 그대로. 기록의 영어 종류 이름(`TerminalClosedWithFit`)이 옆 글과 겹치던 것도 고침(`터미널 닫힘`·`이어 감`, 긴 이름은 …로 자름)
  - 화면 덜어내기 (사용자 결정): 새 세션 입력칸의 `세부 설정`(이름·자율성·알림 — 터미널 세션에는 효과가 없었음)과 세션 화면의 자율성·알림 칸, 홈 숫자 카드 4개(아래 목록·상태 막대와 같은 숫자)를 뺌. 체험 예시는 체험 하네스가 있을 때만 입력칸 아래에
  - 홈 오른쪽 목록 다시 짬 (사용자 결정): 끝난 세션과 남아 있는 작업 폴더에 같은 세션이 두 번 나오던 것을 **세션 한 목록**으로 — 한 줄에 상태와 할 일(`이어서 시키기`·`결과 보기`·`정리하기`=남기기/버리기/목록에서 빼기). 세션 기록 없는 폴더는 맨 아래 `정리할 폴더`. 상태 문구 다듬음: `답 완료 · 다음 지시 기다림`, `FIT를 다시 켜서 꺼짐`, `바뀐 파일 없음` 등
  - 화면 이름 `흐름` → **`오케스트레이션`** (사용자가 고름, 코드·API 이름 `flow`는 그대로). 새 오케스트레이션 화면에 닫기(X)·`취소`·`Esc`(들어오기 전 화면으로), 본문 가운데 정렬
  - 맡기기 카드 (사용자 결정): 카드 위 탭 `새 세션 · AI 하나` / `오케스트레이션 · AI 여럿`, 오른쪽 위 프로젝트 이름, 안내 문구에 프로젝트 이름. 오케스트레이션 탭은 역할을 한 줄로 요약하고 누르면 펼침. 따로 있던 새 오케스트레이션 화면과 사이드바 `새 세션` 단추는 뺌
  - 단축키 정리 (사용자 결정): `Ctrl N`·새 오케스트레이션 `Esc`와 화면의 단축키 표시를 뺌. 입력칸은 `Enter` = 시작, `Shift+Enter` = 줄바꿈(한글 조합 중 Enter는 시작 아님). 남긴 것: 터미널 복사·붙여넣기, `Esc`로 확인 창·메뉴 닫기, 프로젝트 추가 칸 `Enter`, 드롭다운 화살표, 목록 줄 `Enter`/`Space`
  - 사이드바 2단 (사용자 결정): **프로젝트 › 브랜치 › 세션** — 지금 브랜치(`main`) → 워크트리(`fit/<세션ID>`) → 오케스트레이션(`fit/flow-…`, 흐름 한 줄) 순, 끝난 것은 프로젝트 맨 아래 `지난 세션`. 세션 줄은 한 줄(26px): 상태 아이콘(작업 중·내 차례 주황·실패·안 읽음·완료·종료) + 에이전트 아이콘 + 제목 + 시간, 자세한 상태는 마우스를 올리면. 에이전트 이름은 폭이 좁아 아이콘과 마우스 설명으로만 보여 줌
  - 원본 세션 화면 (사용자 결정, 서버는 다른 세션 8733702·e35cd5f): 맡기기 카드에 위치 `main`(지금 브랜치, 기본) / `새 워크트리`. 원본 세션은 남기기·버리기 없음(정리하기 = 목록에서 빼기), 변경 사항에 "사람이 고친 것도 섞여 있어요" 안내와 시작 커밋 기준, 같은 원본 경고(`SharedOriginal`)는 세션 화면 위 노란 줄·기록에 `같은 원본 주의`. 터미널이 살아 있는지는 서버의 `running`으로 판단(없으면 워크트리 상태)
  - 홈 세션 카드 (사용자 결정: 사이드바는 얇게 길 찾기, 홈은 자세히 상황 파악): 결정할 것 아래 묶음 `내 차례 · 작업 중 · 답 완료 · 꺼짐·지난 것(접기)`, 카드마다 상태·제목·프로젝트 · 브랜치(원본/워크트리) / 에이전트·모델·턴·시간 / 마지막 답 앞 2줄 / 같은 원본 경고 / 바뀐 파일 수·줄 수(답을 끝낸 세션만, 보일 때 한 번, id+updatedAt로 기억, 동시에 둘까지) / 할 일 단추. 홈 세션 목록은 고른 프로젝트 것만(오른쪽 화면은 프로젝트 공간이라는 앞선 결정 유지)
  - CLI·모델 로고를 공식 로고로 (사용자 결정): 직접 그린 비슷한 모양 대신 Lobe Icons(MIT, `@lobehub/icons-static-svg` 1.107.0)의 SVG. 세션 아이콘은 CLI 제품 로고(Claude Code → Claude 별, Codex → OpenAI(어두운 바탕용 밝은 색), Antigravity → Antigravity 아치), 모델 이름 앞에는 모델 회사 로고(claude·fable·opus·sonnet·haiku → Claude, gpt → OpenAI, gemini → Gemini), 하단 사용량은 칸·agy 묶음(Gemini / Claude·GPT) 로고. 원본 파일·라이선스·상표 안내는 `ui/brand/logos/`(NOTICE.md). 체험 하네스는 FIT 마크 그대로
  - 이름 붙인 워크트리 화면 (사용자 요청, 서버 ba793ee): 프로젝트 줄 `+`·프로젝트 메뉴 → 새 워크트리 창(이름 필수, 시작점 = 비우면 지금 브랜치). 사이드바 묶음 main → 이름 붙인 워크트리(세션 0개여도) → `fit/…` → 오케스트레이션, 지금 브랜치·이름 붙인 워크트리 줄을 누르면 맡기기 위치가 그 브랜치로. 위치 드롭다운 `main / 워크트리들 / ─ / + 새 워크트리`(세션 전용 "새 워크트리"는 뺌, 고르면 `worktree: <브랜치>`로 시작). 워크트리 줄 오른쪽 클릭 `정리하기`(브랜치 남김) / `정리하고 브랜치도 지우기`(FIT가 만든 것만, 확인 창, 거절 문구는 알림). 같은 폴더 경고 문구도 "같은 폴더"로
    - 실제 확인 (다른 세션, 따로 띄운 서버·임시 저장소): 프로젝트 + → 만들기 → 묶음·위치·알림, 시작 요청에 `worktree`, agy 세션이 그 폴더·브랜치에서 돌아 안 읽음, 도는 세션이 있을 때 정리 거절(409) 알림. 이어서 처음 화면 안내를 이 방식으로 고치고, 막 시작·이어 간 세션의 터미널에 너무 일찍 붙어 콘솔에 404가 남던 것을 줄임(작업 폴더가 채워지고 1.5초 뒤에 붙음, 최대 15초 기다림)
    - 다듬기 (사용자 의견 "너무 별로", "왜 이렇게 멀어"): 새 워크트리 창을 제목 줄(브랜치 아이콘 · 새 워크트리 · 프로젝트) / 이름 붙은 입력칸(`브랜치 이름`, `시작점 선택`) / 안내 / `취소 · 만들기`로 다시 짬. 안내 문구가 코드 글꼴 + 글자 단위 줄바꿈이라 한글 자간이 벌어지고 단어 중간에서 끊기던 것 고침, 브랜치 이름을 적어야 만들기가 켜짐. 위치 드롭다운의 구분선은 항목 한 줄(30px) 대신 얇은 선, `새 워크트리`는 + 아이콘, 화살표 키는 구분선을 건너뜀
  - 화면 다듬기 (사용자 결정, 서버 eaac506): 맡기기 카드 위 탭 줄 대신 아래 줄 맨 앞 `단일 세션 / 오케스트레이션` 드롭다운. 위치는 "원본에서" 대신 지금 브랜치 이름(`main`), 사이드바·카드·세션 화면에서 "(원본)" 표시와 브랜치 옆 "워크트리"·프로젝트 옆 "기본" 글자를 뺌. git이 아닌 폴더 프로젝트는 위치 드롭다운 숨김·오케스트레이션 비활성·묶음 이름 `이 폴더`·변경 사항과 바뀐 파일 수 숨김. 홈 카드의 바뀐 파일 수가 안 나오던 것(다시 그릴 때 IntersectionObserver가 알림 전에 끊김)은 카드 위치를 직접 재서 부르게 고침
  - 화면 말 통일 (사용자 결정): "작업 폴더" → "워크트리" (`정리할 워크트리`, `새 워크트리`), 원본 세션에도 나오는 안내는 "바꾼 파일"·"폴더"로
  - 사이드바 맨 위 메뉴는 `홈`만 (사용자 결정): 대신할 곳을 먼저 둔 뒤 `작업 폴더`·`오케스트레이션` 메뉴와 두 목록 화면을 뺌. 작업 폴더는 홈 세션 줄의 `정리하기`와 `정리할 폴더`(세션 기록 없이 남은 폴더 전부, 줄을 누르면 변경 보기)에서, 끝난 오케스트레이션은 프로젝트의 `지난 세션` 접힘 안(최근 것부터), 내 차례 오케스트레이션은 홈 `결정할 것`·프로젝트 줄 숫자에
  - `fit.exe` 파일 아이콘(탐색기·바로가기·고정한 작업 표시줄)도 마크로: `build.rs`가 `src/brand.rs`로 16~256px 7가지 크기 .ico를 그려 `winresource`(Windows 빌드 전용 build-dependency)로 실행 파일 리소스에 넣음. 리소스 컴파일러(rc.exe, Windows SDK)를 못 찾으면 경고만 남기고 기본 아이콘으로 빌드. 실제 확인: release `fit.exe`에서 꺼낸 아이콘이 마크, 파일 정보 `ProductName: FIT`. 탐색기가 예전 아이콘을 보여 주면 아이콘 캐시 때문이다
- [x] CLI hook으로 상태 읽기 (`control::hooks`): FIT가 `claude --settings <파일>`로 hook을 넣고, hook은 셸 없이 `fit.exe hook <주소> <토큰>`을 실행해 hook JSON을 `POST /api/hooks/{id}`로 보낸다. 프롬프트 → 작업 중, 선택지 질문·승인 요청·MCP 입력 요청 → 확인 필요(질문 내용을 이유로), 응답 끝 → 안 읽음(대화 기록의 마지막 답변을 결과로). 세션별 토큰, 브라우저 요청 거절 — 테스트 16건 추가 (**전체 145건 통과**)
  - 실제 확인 (2026-12-09, Claude Code 2.1.340 · haiku): 선택지 질문 → 3초 만에 `확인 필요`("질문: 좋아하는 색은 어떤 색인가요?") → 터미널에서 답 → `안 읽음` + 마지막 답변, 같은 터미널에서 두 번째 프롬프트 → `작업 중` → `안 읽음`("14예요.")
  - 실측으로 알게 된 점: ① claude는 응답 끝 hook을 부른 **뒤에** 마지막 답변을 대화 기록에 쓴다 → FIT가 최대 3초 기다렸다 읽고, 마지막 프롬프트 뒤 답변만 인정 ② 선택지 질문에도 승인 요청 hook이 따라온다 → 질문 도구의 승인 요청은 무시 ③ `permission_prompt` 알림은 승인 요청 hook보다 약 6초 늦게 같은 일을 또 알려 → 구독하지 않음
  - 알려진 한계: 응답 도중 Esc로 끊으면 응답 끝 hook이 오지 않아 다음 프롬프트까지 `작업 중`으로 남는다
- [x] 프로젝트 선택 — 서버·API (`control::projects`): 기본 프로젝트(워크스페이스 저장소) + 화면에서 추가한 저장소 목록을 `%LOCALAPPDATA%\FIT\projects.json`에 저장, 세션은 고른 프로젝트 저장소에서 worktree를 만든다(`<FIT 데이터>\worktrees\<프로젝트 ID>\<세션ID>`), 작업 폴더 목록·남기기·버리기·자동 정리는 모든 프로젝트를 함께 다룬다. API: `GET/POST /api/projects`, `DELETE /api/projects/{id}`, 세션 생성 `projectId` — 테스트 9건 추가 (**전체 163건 통과**)
- [x] 프로젝트 선택 — 화면: 프로젝트 고르기·추가·빼기, 세션·작업 폴더에 프로젝트 이름 표시 (위 관제실 화면 항목의 "프로젝트 화면"에서 완료)
- [x] 안전장치 hook (`control::guard`, `fit.exe guard`): claude가 도구를 쓰기 직전(PreToolUse)에 규칙으로 막는다 — ① 작업 폴더 밖 파일 수정(Write/Edit/MultiEdit/NotebookEdit, `~/.claude`·임시 폴더는 허용) ② 비밀 파일(`.env`·`.env.*`(예시 파일 제외)·`*.pem`·`*.key`·`id_rsa*`·`credentials.json`·`.netrc`) 읽기·수정·Bash 명령 ③ `main`/`master`로 직접 push·강제 push. 거절 이유는 claude에게 전달되고 FIT 기록에 `차단됨`으로 남는다. FIT 서버를 거치지 않고 `fit.exe`가 바로 판단 — 테스트 12건 추가 (**전체 175건 통과**)
  - 실제 확인 (claude haiku, `bypassPermissions`): `.env` 읽기 차단, 작업 폴더 밖 Write 차단(파일 그대로), `git push origin main` 차단 — claude는 우회하지 않고 이유를 사람에게 전함
  - 알려진 한계: Bash 명령이 작업 폴더 밖에 파일을 쓰는 것(`echo > ../x`)은 아직 못 막는다(명령 해석 필요). hook 입력을 읽지 못하면 막지 않는다. FIT 서버 주소를 모르면(시작 직후 등) hook 전체와 함께 꺼진다
- [x] `codex` 터미널 세션 (`codex-terminal`): claude와 같은 방식(작업 폴더 + 진짜 터미널 + hook 상태 읽기 + 안전장치). hook은 개인 `~/.codex` 설정을 건드리지 않고 실행 옵션 `-c hooks.<이벤트>=[...]`로 넣고, FIT가 만든 hook이라 `--dangerously-bypass-hook-trust`(이번 실행만)로 신뢰 확인을 건너뛴다. 응답 끝 hook에 담겨 오는 `last_assistant_message`를 결과로 바로 쓴다. 안전장치는 codex의 파일 수정 도구 `apply_patch`(패치 안 경로)도 검사. 모델을 안 고르면 목록 첫 모델(개인 설정 모델 `gpt-6.1-sol`은 Pro 계정 전용이라 현재 계정에서는 오류 — Pro로 바꾸면 `fit.toml` `[cli.codex] models`에 추가)
  - npm 설치본 `codex.cmd`는 cmd.exe를 거치며 인자의 `&`·`"`를 깨뜨려(실측: 종료 코드 255) `node <npm>\node_modules\@openai\codex\bin\codex.js`로 바로 실행 — 프롬프트의 `&`·`"`도 그대로 전달됨
  - 첫 실행 시 CLI가 묻는 **폴더 신뢰 확인**(claude·codex 공통, hook 전에 나옴)은 터미널 화면을 감시해 `확인 필요: 폴더 신뢰 확인 — 터미널에서 답해 주세요`로 올린다 (사람이 터미널에서 답함, codex는 저장소 단위로 한 번)
  - 실제 확인 (codex `gpt-5.6-luna`, FIT 서버 경유): 신뢰 확인 3초 안에 확인 필요 → 답한 뒤 작업 중 → 도구 사용 기록 → 안 읽음(결과 `ok & done "quoted"` 그대로). 안전장치: 작업 폴더 안 `hello.txt` 생성, `../outside.txt` 차단(파일 없음), `git push nowhere main` 차단 — 기록에 `차단됨`으로 남음. 테스트 11건 추가 (**전체 186건 통과**)
- [x] 멀티 에이전트 흐름(작게) — 엔진·API (`control::flow`): 계획 → 계획 검토 → **Gate 1**(사람: 승인·의견 보내 다시·취소) → 작업자 여럿(동시) → 합치기(`fit/flow-…` 브랜치) → 결과 검토 → **Gate 2**(사람: 기준 브랜치에 합치기·버리기). 역할마다·작업마다 **AI와 모델을 사람이 고르고**(고정 없음, 같은 AI 여러 역할 가능), 검토는 "없음"도 가능. 마지막 선택은 `%LOCALAPPDATA%\FIT\flow-defaults.json`에 기억해 미리 채움. 계획은 계획 담당이 `.fit/plan.json`에 쓰고(못 읽으면 2번 다시 요청), 모든 단계는 보통 터미널 세션이라 격리·안전장치·끼어들기가 그대로. 작업자끼리 같은 파일을 고쳐 충돌하면 멈추고 알림. API: `GET/POST /api/flows`, `GET /api/flows/defaults`, `GET /api/flows/{id}`, `POST /api/flows/{id}/gate1|gate2|cancel` — 가짜 AI로 한 바퀴·충돌·실패·검증·API 테스트 11건 (**전체 203건 통과**)
  - 세션에 `baseRef`(작업 폴더 시작점) 추가: 흐름의 모든 세션은 같은 기준 커밋에서, 결과 검토는 합친 브랜치에서 시작
  - 실제 확인 (모든 역할 claude `haiku`, `C:\fit`에서 문서 2개 만들기): 계획 13초 → 계획 검토 → Gate 1(41초) → 의견 보내 다시 → 새 계획·새 검토 → 승인 → 작업자 2명 동시 14초 → 합치기 1초 → 결과 검토 25초 → Gate 2 버리기(`main` 그대로). 계획 담당·검토 담당 모두 실제로 저장소를 읽고 판단함
  - 실제 확인에서 찾아 고침: ① 턴이 끝난 뒤 Claude Code가 스스로 "자동 모드 설정" 안내 창을 띄워, FIT가 터미널에 친 의견이 그 창에 먹힘 → 다시 시킨 뒤 30초 안에 새 턴이 안 시작되면 `attention`으로 "터미널을 열어 창을 닫고 직접 입력" 안내 (사람이 직접 치면 그대로 이어짐 확인) ② 의견 보내 다시 할 때 이전 계획 검토 세션이 안 닫힘 → 흐름이 띄운 모든 세션을 `sessions`에 모아 닫음 — 테스트 1건 추가 (전체 204건)
  - Codex는 결제 전이라 이번엔 claude만 사용. Antigravity(`agy`)는 `--settings`에 hook을 받지 않아(`unknown setting "hooks"`) 터미널 방식으로는 상태 읽기·안전장치가 안 걸림 → 아래 ACP 연결로 해결
  - 화면 완료 (`ui/index.html`): 사이드바 "흐름" 메뉴(내 차례 수) · 흐름 목록(내 차례/진행 중/끝난 흐름, 7단계 작은 막대) · 새 흐름(목표·프로젝트·역할마다 AI·모델, 검토는 "없음", 홈 입력칸의 "흐름으로 나눠 맡기기") · 흐름 화면(단계 줄: 원=에이전트, 네모=사람) · 계획 승인(작업 고치기·추가·빼기, 작업마다 AI, 같은 파일을 고치는 작업 경고, 검토 의견, 의견 보내 다시 짜기) · 작업 중(작업자 카드, 질문은 주황) · 합칠지 결정(작업별 요약·파일, 결과 검토 의견, 합친 브랜치, 기준 브랜치에 합치기/버리기) · 흐름 멈추기. 홈 "결정할 것" 맨 위에 계획 승인·합칠지 결정, 흐름이 띄운 세션은 사이드바·홈에서 흐름 한 줄로 묶음. 흐름 소식은 WebSocket이 없어 3초마다 다시 읽음(돌고 있는 흐름이 있거나 흐름 화면일 때)
    - 실제 확인 (가짜 에이전트 스크립트, 임시 저장소): 입력칸 → 흐름으로 나눠 맡기기 → 흐름 시작 → 계획 승인 화면(작업 2개) → 승인 → 작업자 2명 → 합칠지 결정 → main에 합치기 → 저장소 main에 `feat: … (FIT flow-…)` 커밋. 흐름 멈추기도 확인
    - 합친 결과 전체 diff: `GET /api/flows/{id}/diff` → `{files:[{status,path}], diff, truncated}` (흐름 기준 커밋 → `fit/flow-…`, 저장소 폴더에서 읽어 작업 폴더가 정리돼도 됨, 200KB 넘으면 자름). 합치기 전이면 409
  - 알려진 한계: 흐름 기록은 메모리에만(FIT 재시작 시 사라짐, 브랜치는 남음), 작업 순서(의존성)·실패한 작업만 다시 돌리기는 본격 버전에서
- [x] 세션 기록 저장·이어 가기 (`control::session_store`): **FIT에서 띄운 세션만**(Orca·Claude 앱 등 다른 프로그램의 세션은 읽지 않음) `%LOCALAPPDATA%\FIT\sessions\<세션ID>.json`에 저장하고, FIT를 다시 켜면 기록(logs)과 함께 목록에 다시 넣는다. 꺼질 때 작업 중·확인 필요였던 세션은 터미널도 같이 꺼졌으므로 `취소`로 바꾸고 이유를 남긴다. 끝난 터미널 세션은 **이어 가기**로 같은 작업 폴더에서 CLI의 "이전 대화 이어 가기"(`claude --continue`, `codex resume --last` — 둘 다 지금 폴더의 대화만 고름)를 띄우고, **목록에서 빼기**로 세션 줄만 지운다(작업 폴더·브랜치는 남음). API: `POST /api/sessions/{id}/resume`, `DELETE /api/sessions/{id}` — 테스트 11건 추가 (**전체 215건 통과**)
  - 실제 확인 (가짜 claude 스크립트, 임시 데이터 폴더): 시작 → 서버 재시작 → 목록에 돌아옴 → 터미널 탭에 "닫혔어요" 안내 → 이어 가기 → 같은 작업 폴더에서 `--continue --settings …`로 실행 → 목록에서 빼기 → 저장 파일 삭제, 작업 폴더는 남음. **진짜 claude·codex로 이어 가기는 아직 확인 안 함**
  - 알려진 한계: 터미널 화면 기록은 저장하지 않는다(다시 켜면 빈 화면, 대화 내용은 이어 가기를 하면 CLI가 다시 보여 줌)
- [x] Antigravity ACP 연결 (`agy-acp`, `control::adapter::acp`): 터미널 화면 없이 `agy acp`와 JSON-RPC 메시지로 주고받는다. 세션마다 작업 폴더를 따로 만들고, 고른 모델로 설정(`gemini-4-hydrogen-low` → 모델 `gemini-4-hydrogen` + 생각 수준 `low`), 답이 끝나면 안 읽음, 도구 사용은 기록에 쌓임. 턴이 끝나도 프로세스가 살아 있어 **메시지로 이어서 시킬 수 있고**, 그래서 흐름의 모든 역할에 쓸 수 있다(의견 보내 다시도 메시지로 — 터미널 안내 창 문제 없음). API: `POST /api/sessions/{id}/message`(`{text}`), `POST /api/sessions/{id}/permission`(`{allow}`), `/api/adapters`에 `messages` 추가 — 테스트 8건 추가 (**전체 223건 통과**)
  - 안전장치 (사용자 결정: 감시하다가 멈추기): agy가 허락을 구하면 FIT가 답한다 — 명령은 새 3단계 구분(`guard::classify_command`): **자동 허락**(읽기 `git status/diff/log`·`ls`·`cat`… / 테스트·빌드 `cargo test`·`npm test`·`npm run build`…), **막음**(`main` push·강제 push·비밀 파일), **사람 확인**(나머지 전부 — 삭제·설치·`>` 내보내기·`$(…)`·`curl | sh`·`cd ..` 등). 파일은 작업 폴더 밖·비밀 파일이면 막음. 사람 확인이면 "확인 필요"로 멈추고 허락·거절을 기다림
  - agy는 CLI 설정의 신뢰 폴더(지금 홈 폴더 전체) 안에서는 **묻지 않고 파일을 쓴다** → 쓰기 보고에 작업 폴더 밖·비밀 파일이 보이면 그 자리에서 턴을 멈추고 "확인 필요"로 알림(그 한 번은 이미 써진 뒤). 사람이 확인한 뒤 메시지로 이어 갈 수 있음
  - 실제 확인 (`gemini-4-hydrogen-low`, 따로 띄운 서버·임시 데이터 폴더): 파일 만들기·`git status` 자동 허락 → `git log … > log.txt`에서 확인 필요로 멈춤 → API로 거절 → `log.txt` 안 생김 → 메시지로 이어서 `b.txt` 만들기(같은 세션 2턴째), 일하는 중 또 보내면 400 → 취소하면 `agy.exe`도 종료 → 작업 폴더·브랜치 정리
  - 알려진 한계: 이어 가기(FIT 재시작 뒤)는 아직 지원 안 함. 실행 중인 세션의 작업 폴더를 버리기로 지워도 막지 않음. 화면에는 아직 허락·거절 버튼과 메시지 입력칸이 없다(화면 담당 몫) — 그전까지 API로. Claude·Codex 터미널 세션도 같은 3단계 구분 적용(아래)
- [x] Claude·Codex 터미널 세션에도 명령 3단계 안전장치 (`guard::decide`): 막음은 그대로 거절, **사람 확인** 명령이면 claude에는 `permissionDecision: "ask"`(사람이 Claude **자동 모드여도** 터미널에 FIT 이유가 적힌 허락 창이 뜨고 → `PermissionRequest` hook으로 "확인 필요"), codex는 hook의 ask를 받지 않아 거절 + "사람에게 직접 실행해 달라고 답하라" 안내(`fit guard --codex`). 자동 허락 대상은 끼어들지 않음(CLI 자체 설정대로) — 테스트 1건 추가
  - 실제 확인 (claude `haiku`, 자동 모드): `rm -f …` → 터미널에 "Hook PreToolUse:Bash requires confirmation … FIT 안전장치: 사람 확인이 필요한 명령입니다" 창 → FIT `확인 필요: 승인 대기: Bash rm -f …` → No 선택 → 다음 지시 입력 → 안 읽음, 명령은 실행 안 됨
  - 알려진 한계: Claude 허락 창에서 **No**를 고르면 Claude가 턴 끝 신호(Stop hook) 없이 멈춰, 다음 지시를 칠 때까지 FIT에는 "확인 필요"로 남는다. codex는 결제 전이라 실제 확인 안 함(테스트만)
- [x] 작업 폴더를 동시에 여러 개 만들 때 `.git/config` 잠금 충돌로 가끔 실패하던 버그 수정 (흐름 작업자 동시 시작에서 발견, `could not lock config file`): 이 프로세스 안에서는 한 번에 하나씩 만들고, 브랜치 설정 저장은 잠금이면 몇 번 다시 시도 — 흐름 테스트 15번 연속 통과 (**전체 224건 통과**)
- [x] **Antigravity도 터미널 + hook 방식으로 전환** (`agy-terminal`, 사용자 결정 — Orca가 하는 방식): `agy --model <모델> -i <프롬프트>`를 진짜 터미널로 띄우고, 작업 폴더의 `.agents/hooks.json`(agy가 작업 폴더에서 읽는 hook 파일)에 FIT hook 묶음 `fit`을 써 넣는다. **사용자 전체 설정(`~/.gemini/config/hooks.json`)은 건드리지 않음**. 저장소에 원래 그 파일이 있으면 FIT 묶음만 더한다. 이 파일은 변경 보기·커밋·작업 상태에서 뺀다(`worktree::FIT_SESSION_FILES`). 이어 가기는 `agy --continue`. ACP 방식(`agy-acp`)은 목록에서 빼고 코드만 남김 — 테스트 6건 추가 (`tests/control_agy.rs`, **전체 233건 통과**)
  - hook은 모두 `fit.exe agy-hook <작업 폴더> <주소> <토큰>` 하나: 도구 쓰기 직전(`PreToolUse`)이면 Claude와 같은 안전장치로 판단해 agy 말로 답한다 — 막음 `deny`, 사람 확인 `force_ask`(agy가 터미널에 FIT 이유를 띄워 묻고, FIT는 "확인 필요"), 그 밖 `allow`. 첫 모델 호출(`PreInvocation` 0번) → 턴 시작, 도구 실행 뒤 → 기록, 멈춤(`Stop`) → 턴 끝(대화 기록 `transcript_full.jsonl`의 마지막 `PLANNER_RESPONSE`가 최종 답). agy 도구(`run_command`·`write_file`·`view_file`…)는 Claude 모양(Bash·Write·Read)으로 바꿔 같은 규칙을 쓴다. 안전장치가 허용하는 곳에 agy 계획 폴더(`~/.gemini/antigravity-cli/brain`)를 더함
  - 같이 고친 것: 터미널로 실행할 프로그램을 FIT가 직접 PATH에서 찾는다(`terminal::resolve_program`) — PTY 라이브러리가 PATH의 같은 이름 **폴더**(`AppData\Local\agy`)를 실행 파일로 잡아 `agy`를 못 띄웠음
  - 실제 확인 (`gemini-4-hydrogen-low`, 따로 띄운 서버·임시 데이터 폴더): 폴더 신뢰 질문 → FIT "확인 필요" → 답함 → 턴 시작·`Write` 기록 → `git log … > log3.txt`에서 터미널에 "FIT 안전장치: 사람 확인이 필요한 명령" 허락 창 + FIT 확인 필요 → No → 파일 안 생김 → 다음 지시 `.env` 만들기 → **차단됨**(파일 없음) → 턴 끝(안 읽음, 최종 답 "FIT 안전장치 훅에 의해 `.env` 파일 생성이 차단…")
  - 실제 확인에서 찾아 고침: hook 명령을 바깥 따옴표로 한 번 더 감쌌더니 agy가 또 감싸 경로가 깨짐 → **hook이 실패하면 agy는 도구를 그냥 실행**(작업 폴더 밖 파일이 실제로 써짐) → 인자만 따옴표로 감싸게 고치고 다시 확인
  - [x] **작업 폴더 자동 신뢰** (사용자 결정): 실제 FIT에서 확인해 보니 agy 신뢰는 하위 폴더로 이어지지 않아(홈을 신뢰해도) 세션마다 신뢰 질문이 뜨고, 답하기 전 시작한 **첫 턴이 hook 없이** 돌았다(작업 폴더 밖 쓰기를 agy 자체 확인만 막음). → FIT가 agy를 띄우기 전에 작업 폴더를 `~/.gemini/antigravity-cli/settings.json`의 `trustedWorkspaces`에 넣는다(`trust_agy_workspace`, "Yes"를 누를 때 agy가 하는 일과 같음). 같은 프로젝트의 FIT 작업 폴더 중 이미 지워진 것은 이때 목록에서 뺀다. 다른 설정·순서는 그대로, JSON이 아니면 건드리지 않음 — 테스트 2건 추가 (**전체 235건 통과**)
    - 실제 확인 (`gemini-4-hydrogen-low`): 신뢰 질문 없이 시작 → 첫 턴부터 턴 시작·`Write` 기록·`.env` **차단됨**·`git log … > log.txt` 확인 필요, 예전 테스트 폴더 항목은 자동으로 빠짐
  - 알려진 한계: ① (해결됨 — 위 자동 신뢰) ② hook이 실패하면(FIT 실행 파일이 없어짐 등) agy는 막지 않고 진행한다 ③ 허락 창에서 No를 고르면 Claude처럼 턴 끝 신호 없이 멈춰 다음 지시까지 "확인 필요"로 남음 ④ agy 명령 실행은 작업 폴더 밖을 못 읽는 경우가 있어 `git status`가 실패했다(첫 턴, hook 없는 상태에서 관찰 — 다시 확인 필요) ⑤ 이번 실제 확인은 임시 폴더라 "작업 폴더 밖 쓰기 막기"는 확인 못 함(임시 폴더는 원래 허용) — 테스트로만 확인
- [x] **단일 세션은 원본 폴더에서 바로** (사용자 결정 — Orca처럼, 1단계): 새 세션 요청에 `workspace`(`ORIGINAL`/`WORKTREE`)가 생겼고 기본은 원본. 오케스트레이션은 늘 작업 폴더. 원본 세션은 작업 폴더를 안 만들고 저장소 폴더·지금 브랜치에서 돌며, 안전장치 경계는 저장소 폴더. 세션 정보에 `workspace`·`workspacePath`·`branch`·`baseCommit`·`conversationId` 추가(화면이 프로젝트 › 브랜치 › 세션으로 묶을 수 있게) — 테스트 7건 추가 (`tests/control_original.rs`, **전체 242건 통과**)
  - 이어 가기는 hook으로 알게 된 **CLI 대화 ID**로 그 대화를 연다(`claude --resume`·`codex resume <ID>`·`agy --conversation`) — 원본 폴더를 여러 세션이 같이 써서 "가장 최근 대화"가 다른 세션 것일 수 있음
  - agy hook은 세션 정보를 환경값으로 받게 바꿈(`fit.exe agy-hook`, Orca의 `ORCA_PANE_KEY` 방식) → 폴더 하나에 hook 파일 하나로 여러 세션. 실험으로 agy가 hook 명령에 환경값을 물려주는 것 확인. hook 파일은 `.git/info/exclude`로 git에서 숨김
  - 원본 세션의 "바뀐 것"은 시작 커밋 이후 그 폴더 변경 전부(사람 수정도 섞임). 새 파일 표시는 임시 index에서 해서 사람의 스테이징을 건드리지 않음. 원본 세션은 작업 폴더 목록에 안 나와 버리기 불가
  - 같은 원본에서 이미 도는 세션이 있으면 새 세션 기록에 `SharedOriginal` 경고(막지는 않음)
  - 실제 확인 (agy `gemini-4-hydrogen-low`, 따로 띄운 서버·임시 저장소): 원본 폴더 `main`에서 실행, 작업 폴더 안 생김, 턴 시작·도구 기록·턴 끝, 대화 ID 저장 → 취소 뒤 이어 가기가 `agy --conversation <같은 ID>`로 같은 대화를 엶, `git status`에 hook 파일 안 보임. **claude·codex의 원본 모드·대화 ID 이어 가기는 실제 확인 안 함**(테스트만)
  - **git이 아닌 폴더도 프로젝트로** (사용자 지적: "폴더에 꼭 깃이 연결되어 있을거라는 보장이 없거든"): 전에는 추가 자체를 거절했음. 이제 추가되고 그 폴더에서 바로 일하는 단일 세션만 됨. 워크트리 세션·오케스트레이션은 이유를 말하고 거절, 변경 사항 보기 없음. 프로젝트 목록에 `git`·`branch`(지금 브랜치) 추가 — 화면은 "원본에서" 대신 브랜치 이름(`main`)을 보여 줌. 테스트 243건 통과, 따로 띄운 서버에서 API로 확인(추가·워크트리 거절·오케스트레이션 거절). 실제 CLI로 git 없는 폴더 세션은 아직 안 돌려 봄
  - **2단계: 이름 붙인 워크트리** (사용자: "그걸 만드는 방법을 하나 만들어야 할거 같은데", 브랜치에 `fit/` 안 붙이기로 결정): 워크트리를 먼저 만들고 그 안에서 세션 여러 개를 돌린다(Orca 방식). 만들기·목록·정리 API와 새 세션의 `worktree` 추가. 오케스트레이션은 지금처럼 작업자마다 자동 워크트리. 테스트 3건 추가(**전체 246건 통과**). 실제 확인(agy `gemini-4-hydrogen-low`, 따로 띄운 서버·임시 저장소): `login-기능` 워크트리를 만들고 세션이 그 폴더·브랜치에서 돌아 파일을 만듦, 바뀐 것 보기 1건, 정리는 변경이 있을 때 거절 → 커밋 뒤 폴더만 지우고 합치지 않은 브랜치는 남김
  - 고친 것: 원본·워크트리 세션의 "바뀐 것"이 hook 파일이 로컬 무시 목록에 있으면 실패하던 것("paths are ignored") — 실제 확인 중에 발견
  - 화면(프로젝트 줄의 "새 워크트리" 만들기, 위치 드롭다운에 워크트리 목록, 워크트리 줄 메뉴의 정리)은 화면 담당
- [x] AI 목록 정리 (사용자 결정): 새 세션·흐름의 AI 목록에는 실제로 작업 폴더에서 일하는 **Claude Code · Codex · Antigravity** 3개만 보인다(이름도 `(터미널)` 없이 통일). 답만 하고 파일을 못 고치는 초기 어댑터(`claude-cli`·`agy-cli`·`codex-cli`)와 체험 하네스(`fit-demo`)는 목록에서 뺐다 — 작업 폴더 세션을 못 쓸 때(워크스페이스가 git 저장소가 아님 등)만 대신 나온다. 코드는 남겨 둠
- [x] Claude 모델 목록을 버전 ID로 (사용자 결정: "기본은 Opus 5.5", 다른 앱처럼 버전 이름으로): `fit.toml` `[cli.claude]`를 별칭 4개(`fable·opus·sonnet·haiku`) 대신 `claude-opus-5-5`·`claude-fable-5-2`·`claude-sonnet-5-5`·`claude-haiku-5-5`, 기본 `claude-opus-5-5`. `claude` CLI에는 모델 목록 명령이 없어 손으로 적은 목록이고 새 버전이 나오면 여기에 더한다. 화면은 `modelName()`으로 `Opus 5.5`처럼 보여 줌(버전 붙은 `claude-…` ID만, agy의 `claude-…-high`·gemini·gpt·옛 세션의 별칭은 그대로). 화면이 기억한 모델(`fit.models`)이 목록에 없으면 기본 모델로 돌아감

### 마일스톤 4: 공용 기억
- [ ] 벤더 중립 Project Memory 카드(마크다운, LLM Wiki) + UI 편집/삭제
- [ ] SQLite FTS5(BM25) 과거 세션·메모리 통합 검색

### 마일스톤 5: 멀티 오케스트레이션
- [ ] 역할별 전문화 (`중앙 관리자(Supervisor)` + `워커` + `리뷰어(Critic)`)
- [ ] SQLite Mission DAG 상태 머신(`nodes` + `dependencies`)
- [ ] `Gate 1` 계획 승인 · 실패 노드 단독 재실행 · `Gate 2` 최종 검수

## 다음 세션에서 바로 할 일
0. **새 PC 준비**: Rust 설치(`rustup` → `stable-x86_64-pc-windows-msvc`, Visual Studio C++ Build Tools 필요) 후 저장소 루트에서 `cargo test`(248건) → `cargo run --release`. `cargo`를 못 찾으면 `%USERPROFILE%\.cargo\bin`을 PATH에 추가. 실제 CLI를 쓰려면 그 PC에 `claude`·`agy`·`codex`(npm 설치본, `codex.cmd`)가 설치·로그인돼 있어야 한다. 작업 방식·테스트 규칙은 [`AGENTS.md`](../AGENTS.md) 5절.
1. **지금 상태 (2026-12-10 끝)**: 아래는 모두 커밋됨, 화면까지 실제 서버로 확인.
   - 단일 세션 = 프로젝트 원본 폴더·지금 브랜치에서 바로 / 이름 붙인 워크트리(프로젝트 줄 `+`, 브랜치 이름은 적은 그대로)에서 세션 여러 개 / 오케스트레이션 = 작업자마다 자동 워크트리
   - git이 아닌 폴더도 프로젝트로(단일 세션만)
   - 이어 가기는 CLI 대화 ID로 그 대화를 연다
   - 화면: 사이드바 = 프로젝트 › 브랜치 › 세션(한 줄), 홈 = 입력 카드(단일 세션/오케스트레이션 · AI · 모델 · 위치) + 결정할 것 + 세션 카드(마지막 답·바뀐 파일 수) + 정리할 워크트리, 공식 로고(Lobe Icons, `ui/brand/logos/`)
2. **다음 후보** (사용자와 정할 것):
   - FIT를 매일 쓰면서 나오는 불편 고치기 (사용자가 화면을 보며 하나씩 지적하는 방식으로 진행 중)
   - 옛 방식으로 만든 세션 전용 워크트리(`fit/sess-…`)는 사이드바·"정리할 워크트리"에 남아 있다 — 정리하고 나면 사라짐
   - 마일스톤 4(공용 기억), 오케스트레이션 본격판(의존성 그래프·실패 작업만 재실행)
3. **알려진 한계**:
   - Claude 허락 창에서 "No"를 고르면 세션이 `확인 필요`에 머문다
   - agy hook은 실패하면 도구를 그냥 실행한다(fail open)
   - codex는 실제로 거의 안 돌려 봄. claude·codex의 원본 폴더 실행·대화 ID 이어 가기는 테스트만(실제 확인은 agy만)
   - git이 아닌 폴더 세션은 실제 CLI로 안 돌려 봄(API·테스트만)
   - 터미널 기록은 FIT를 끄면 사라진다(이어 가기로 대화는 다시 열 수 있음)
