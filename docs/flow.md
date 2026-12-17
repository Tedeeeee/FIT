# FIT 동작 흐름

> 코드를 읽지 않고도 FIT가 어떻게 움직이는지 기억하고, 하네스 구성을 고민할 때 보는 문서입니다.
> 세부 로직의 정답은 테스트(`tests/*.rs`, 한글 테스트 이름)가 명세 역할을 합니다.

## 1. 한 줄 요약

**LLM은 머리, FIT는 손발과 관제탑.**

- **아래층 하네스** (`src/harness`): 에이전트 한 명이 일하는 루프. LLM에게 묻고 → 도구를 실행하고 → 훅으로 막거나 통과시키고 → 모든 일을 이벤트로 남긴다.
- **위층 관제실** (`src/control`): 여러 에이전트 세션을 동시에 띄우고, 이벤트를 보고 상태를 규칙 코드로 정하고, 웹 UI에 실시간으로 보여 준다.
- **창** (`src/desktop.rs`): `fit.exe`를 실행하면 서버는 뒤에서 돌고, 그 화면을 FIT 자기 창(WebView2)에 띄운다. `--server`면 창 없이 서버만 ([ADR-0004](adr/0004-desktop-window.md)).
  - **트레이 상주** ([ADR-0013](adr/0013-tray-and-open-sessions.md), 사용자 결정 1-1·2-1, 2026-12-17): 창을 닫으면(× · Alt+F4 · 화면 제목줄) 창만 숨기고(작업 표시줄에서도 빠짐) 서버·세션·오케스트레이션은 계속 돈다. 트레이 아이콘(FIT 마크) 왼쪽 클릭·두 번 클릭 → 창 보이기, 오른쪽 클릭 메뉴 `FIT 열기` / `완전 종료`. `완전 종료`는 살아 있는 터미널이 있으면 "돌고 있는 터미널 N개도 같이 꺼져요. 완전 종료할까요?"로 한 번 묻고, 끝나면 Job Object가 CLI까지 정리한다. 트레이를 만들지 못하면 예전처럼 창을 닫을 때 끝난다. 트레이에 내 차례 표시는 없다(2-1).
  - **하나만 뜨기** (`fit::instance`): 같은 데이터 폴더(`LOCALAPPDATA\FIT`)로 FIT가 떠 있으면 새로 띄우지 않는다 — 이름 붙은 이벤트 `Local\FIT-instance-<데이터 폴더 해시>`를 켜서 먼저 뜬 FIT가 창을 보여 주게 하고 끝난다. `--server`는 "같은 데이터 폴더로 FIT가 이미 떠 있어요. 그 FIT를 완전 종료한 뒤에 다시 하세요."로 실패. 데이터 폴더가 다르면(테스트 서버) 따로 뜬다.
  - **콘솔 창 없이** (`relaunch_without_console`): fit.exe는 hook 명령 때문에 콘솔 프로그램이라 탐색기로 켜면 FIT 혼자 쓰는 콘솔 창이 함께 뜬다(트레이로 숨겨도 남고, 닫으면 FIT가 끝남). 창 모드에서 콘솔을 FIT 혼자 쓰면 `CREATE_NO_WINDOW`로 자신을 다시 띄우고(내부 인자 `--detached`) 처음 실행은 끝낸다. 터미널에서 켰으면(`cargo run`) 그대로 — 로그가 그 터미널에 보인다. 다시 띄운 FIT의 PID는 처음 켠 것과 다르다.
  - FIT를 스크립트로 끌 때: `CloseMainWindow`는 이제 숨기기만 한다 → `Stop-Process -Id <fit.exe PID>`(Job Object가 CLI까지 정리). FIT가 떠 있으면 fit.exe가 잠겨 `cargo build --release`가 실패한다.
  - Windows 기본 제목줄은 끄고 화면이 그린 제목줄을 쓴다. 화면은 `window.ipc`로 정해진 말(`drag`·`minimize`·`maximize`·`close`)만 보내고, 창은 그 말만 처리한다. 크기가 바뀌면 창이 최대화 여부를 화면에 알려 단추 그림을 맞춘다. 브라우저로 열면 창 단추는 숨는다.

```mermaid
flowchart LR
    UI["웹 UI<br/>(ui/index.html)"] -- "REST /api/*" --> WEB["web.rs<br/>(axum)"]
    WEB --> SM["SessionManager<br/>(세션 SSOT)"]
    SM -- "세션마다 스레드" --> AD["AgentAdapter<br/>fit-demo · claude · agy · codex"]
    AD --> LOOP["AgentLoop<br/>(하네스)"]
    LOOP -- "AgentEvent" --> SM
    LOOP -- "AgentEvent" --> LOG["JSONL 로그<br/>(logs/세션ID.jsonl)"]
    SM -- "스냅샷" --> WS["/ws/sessions<br/>(WebSocket)"] --> UI
```

## 2. 세션 하나의 일생

1. **UI에서 실행** → `POST /api/sessions` (어댑터, 모델, 프롬프트, 자율성, 알림 수준, 권한 모드)
2. **SessionManager가 검증** (규칙 코드, LLM 아님)
   - 프롬프트가 비었으면 400
   - 모르는 어댑터면 400
   - 모델을 비우면 어댑터 기본 모델, 목록에 없는 모델이면 400
3. **세션 등록 + 스레드 시작**: 상태 `WORKING`, ID는 `sess-xxxxxxxx`. 바로 201 응답을 돌려주고 실행은 뒤에서 계속된다.
4. **어댑터 실행**: 어댑터가 하네스 `AgentLoop`를 돌린다.
5. **이벤트가 올 때마다**: JSONL 파일에 기록 → 상태 머신으로 다음 상태 결정 → WebSocket으로 UI에 스냅샷 전송.
6. **끝나면**: 결과로 최종 상태를 확정한다. 이미 사용자가 취소한 세션은 늦게 온 결과로 덮어쓰지 않는다.

기록·브로드캐스트·어댑터에서 오류나 패닉이 나도 격리해서 서버 전체는 멈추지 않는다. 어댑터가 터지면 세션만 `FAILED` + `AdapterError` 로그가 남는다.

## 3. 세션 상태 머신

| 상태 | 뜻 | 들어오는 조건 |
| --- | --- | --- |
| `WORKING` | 작업 중 | 턴 시작·재시도·도구 요청/차단/실행 이벤트 |
| `NEEDS_REVIEW` | 확인 필요 | 완료 게이트(Stop 훅)가 연속 3회 또는 누적 6회 막음 |
| `UNREAD` | 안 읽음 (완료됨) | 턴 완료 이벤트 |
| `DONE` | 완료 | `UNREAD`에서 사용자가 읽음 처리 |
| `FAILED` | 실패 | 턴 실패 이벤트, 어댑터 오류 |
| `CANCELLED` | 취소 | 작업 중·확인 필요 상태에서 사용자가 취소 (이후 어떤 이벤트로도 안 바뀜) |

- 사이드바 순서: 확인 필요 → 작업 중 → 실패 → 안 읽음 → 완료 → 취소, 같은 상태끼리는 최근 갱신순.
- 알림 수준: `ALL`(확인 필요·실패·안 읽음), `ERRORS_AND_APPROVALS`(확인 필요·실패, 기본값), `NEEDS_REVIEW_ONLY`.

## 4. AgentLoop 한 턴 (하네스의 심장)

```mermaid
flowchart TD
    S["SessionStart 훅"] -->|차단| F1["FAILED"]
    S --> T["턴 시작: LLM 호출"]
    T --> R{"stop reason"}
    R -->|TOOL_USE| P["PreToolUse 훅<br/>(보안 훅)"]
    P -->|차단| B["ToolBlocked 이벤트<br/>모델에게 차단 사유 전달"] --> T
    P -->|통과| X["도구 실행<br/>(ToolRegistry)"] --> PO["PostToolUse 훅"] --> T
    R -->|END_TURN| G["Stop 훅<br/>(완료 게이트)"]
    G -->|통과| C["COMPLETED → UNREAD"]
    G -->|차단, 3회 연속/6회 누적 전| T
    G -->|차단 한도 초과| N["NEEDS_USER_INPUT → 확인 필요"]
    R -->|MAX_TOKENS| M["토큰 한도 2배로 재시도<br/>(4096 → 최대 32768, 2회)"] --> T
    R -->|REFUSAL| F2["FAILED"]
```

- 턴 한도 20회, 매 단계마다 취소 신호를 확인한다.
- 훅이 오류·패닉을 내면 안전을 위해 **차단**으로 처리한다 (fail-closed). 도구가 오류·패닉을 내면 오류 결과로 바꿔 모델에게 돌려준다.
- 훅의 안내 문구(`Allow` + context)는 `[Hook 안내]`로 모델에게 함께 전달된다.

## 5. 보안 경계 (사람이 아니라 코드가 막는 것)

| 장치 | 막는 것 |
| --- | --- |
| `WorkspacePathGuard` | 워크스페이스 밖 경로, `..` 탈출, 심볼릭 링크·Windows 8.3 짧은 이름 우회 |
| `WorkspaceSecurityHook` (PreToolUse) | `.env`·`.git/hooks` 접근, 위험 명령 패턴(`rm -rf`, `Remove-Item -Recurse -Force`, `git push --force`, `git reset --hard`, 명령 안의 `.env`) |
| 도구 자체 한도 | 출력 길이 자르기, `bash` 30초 타임아웃 |

## 6. 구독 CLI 어댑터 (claude · agy · codex)

추가 API 과금 없이, 이미 로그인된 CLI를 하위 프로세스로 띄워 **텍스트 답변만** 받아 온다.

```mermaid
sequenceDiagram
    participant L as AgentLoop
    participant C as CliLlmClient
    participant R as CliProcessRunner
    participant P as CLI 프로세스
    L->>C: 대화 기록
    C->>R: 대화를 텍스트 한 덩어리로 직렬화
    R->>P: 실행 (내장 도구 끄는 옵션 + 모델 인자) + stdin으로 프롬프트
    P-->>R: stream-json / JSONL 출력
    R->>R: 파서로 결과·토큰·세션 ID 추출
    R-->>L: END_TURN 응답 (또는 실패)
```

CLI 내장 도구는 FIT 보안 훅을 거치지 않으므로 **겹겹이 막는다.**

1. **실행 옵션으로 끄기**
   - `claude`: `--tools ""`
   - `agy`: 임시 설정 파일 `--settings` (`toolPermission: strict` + 도구 deny 규칙)
   - `codex`: `--sandbox read-only`, 셸·커넥터·플러그인 등 기능 끄기, `-c web_search=disabled`
2. **2차 방어**: 출력에서 내장 도구가 실제로 실행된 흔적이 보이면 세션을 `FAILED`로 처리한다.
3. **취소**: Windows Job Object(실패 시 `taskkill /T /F`)로 CLI와 그 자식·손자 프로세스까지 한 번에 종료한다.

## 6-0. 세션이 일하는 곳: 원본 / 작업 폴더

| | 원본 (`ORIGINAL`, 단일 세션 기본) | 작업 폴더 (`WORKTREE`) |
|---|---|---|
| 폴더 | 프로젝트 저장소 폴더 그대로, 지금 체크아웃된 브랜치 | `fit/<세션ID>` 브랜치의 git worktree (아래 6-1) |
| 누가 | 새 세션 요청에 `workspace`가 없고 `baseRef`도 없으면 | `workspace: "WORKTREE"`를 주거나, 시작점(`baseRef`)을 준 요청 — **오케스트레이션은 늘 이쪽** |
| 안전장치 경계 | 저장소 폴더 밖 금지 | 작업 폴더 밖 금지 |
| 바뀐 것 보기 | `/api/worktrees/{id}/diff`가 시작 커밋(`baseCommit`) 이후 그 폴더의 변경. 사람의 스테이징은 임시 index로 보호 (`worktree::changes_since`). 일을 마친 순간(작업 중·확인 필요 → 끝난 상태)의 변경을 `%LOCALAPPDATA%\FIT\diffs\<세션ID>.json`에 고정해 두고 끝난 세션은 그것을 보여 준다 (`control::diff_store`) — 끝난 뒤 다른 세션·사람의 커밋은 안 섞인다. 같은 폴더에서 동시에 한 변경은 섞인다 | 기준 커밋 이후 작업 폴더 변경 |
| 정리 | 없음 (작업 폴더 목록에 안 나옴 — 버리기 불가) | 남기기·버리기 |
| 같이 쓰기 | 같은 원본에서 이미 도는 세션이 있으면 새 세션 기록에 `SharedOriginal` 경고 | 세션마다 따로 |

- **git이 아닌 폴더**도 프로젝트로 추가된다 (`/api/projects`의 `git: false`). 그 폴더에서 바로 일하는 단일 세션만 되고 워크트리·오케스트레이션은 거절(400), 바뀐 것 보기는 없음(404), 브랜치는 null·시작 커밋은 빈 글. 프로젝트 목록의 `branch`는 지금 체크아웃된 브랜치(목록을 줄 때마다 읽음)라 화면은 "원본" 대신 브랜치 이름을 보여 준다.
- **이름 붙인 워크트리** (사용자가 만들고 세션 여러 개가 같이 씀): `POST /api/projects/{id}/worktrees {name, base?}` — 브랜치 이름은 적은 그대로(`fit/`을 붙이지 않음, 사용자 결정), 이미 있는 브랜치면 그 브랜치를 연다, `fit/`으로 시작하는 이름·이미 열린 브랜치·브랜치 규칙에 안 맞는 이름은 거절. 폴더는 `<워크트리 폴더>/<프로젝트>/<이름, / → ->`. 목록은 `/api/projects`의 `worktrees`(저장소 폴더와 `fit/…` 세션용은 뺌, `managed`는 FIT 폴더 안이라 FIT가 정리할 수 있는지). 새 세션에 `worktree: "<브랜치>"`를 주면 그 폴더에서 바로 돈다(원본과 같은 방식 — `workspace`는 `ORIGINAL`, 같은 폴더에서 이미 도는 세션이 있으면 `SharedOriginal` 경고). 정리: `POST /api/projects/{id}/worktrees/remove {branch, deleteBranch}` — 그 폴더에서 도는 세션이 있거나 커밋 안 한 변경이 있으면 409, 브랜치 지우기는 `git branch -d`라 합치지 않은 커밋이 있으면 브랜치는 남기고 그렇다고 알린다.
- 세션 정보: `workspace`, `workspacePath`, `branch`, `baseCommit`(터미널이 시작될 때 채움), `conversationId`(hook 입력의 `session_id`, agy는 `conversationId`).
- 이어 가기는 대화 ID를 알면 그 대화를 연다 — `claude --resume <ID>`, `codex resume <ID>`, `agy --conversation <ID>`. 모르면 그 폴더의 가장 최근 대화(`--continue`·`resume --last`). 원본 폴더는 여러 세션이 같이 쓰므로 ID가 중요하다.
- agy hook 파일(`.agents/hooks.json`)은 폴더마다 하나라 세션 정보를 **환경값**(`FIT_HOOK_URL`·`FIT_HOOK_TOKEN`·`FIT_WORKSPACE`, 사람을 기다리지 않는 세션이면 `FIT_NO_WAIT=1`)으로 넘긴다. FIT 자신이 물려받은 이 값들은 다른 세션에 넘기지 않는다. 환경값이 없으면(사람이 직접 띄운 agy) hook은 아무것도 안 한다. 파일은 저장소의 로컬 무시 목록(`.git/info/exclude`)에 넣어 git에 안 보인다.

## 6-1. 세션별 Worktree와 정리 (M3)

에이전트가 실제로 파일을 고치게 되면서, 세션마다 격리된 작업 폴더를 쓴다 ([ADR-0003](adr/0003-terminal-sessions.md)).

- **만들기**: 현재 HEAD에서 `fit/<세션ID>` 브랜치를 만들고 저장소 **밖** 폴더(기본: `%LOCALAPPDATA%\FIT\worktrees\<저장소 이름>\<세션ID>`)에 worktree를 연다. 원본 작업 폴더와 원래 브랜치는 그대로다.
- **변경 보기**: 만들 때의 HEAD(기준 커밋) 대비 바뀐 파일·diff. 커밋한 것, 안 한 것, 새 파일 모두 보인다.
- **남기기**: 커밋 안 된 변경을 커밋해 브랜치에 남기고 폴더만 지운다. 병합은 사람이 한다.
- **버리기**: 폴더와 브랜치를 모두 지운다 (즉시 롤백).
- 세션 ID는 영문·숫자·`-`·`_`만 허용해 경로·브랜치 탈출을 막는다.
- 기준 커밋·기준 브랜치(보통 `main`)는 브랜치 설정(`branch.fit/<ID>.fitbase`, `.fitbasebranch`)에 적어 둬서 FIT를 다시 켜도 다시 연다.

**프로젝트** (`control::projects`)
- 모든 프로젝트는 똑같다(특별한 기본 프로젝트 없음). 목록은 `%LOCALAPPDATA%\FIT\projects.json`(`{"projects":[{path}]}`)에 저장하고, 이 파일이 없을 때(처음 켤 때)만 `fit.toml`의 워크스페이스 폴더를 첫 프로젝트로 넣는다. 예전 모양(추가한 것만 적은 배열)이면 워크스페이스 폴더를 맨 앞에 넣어 읽는다.
- 프로젝트 ID는 저장소 폴더 이름(겹치면 `-2`). 같은 저장소를 하위 폴더로 다시 추가해도 하나만 남는다. git 저장소가 아니면 거절.
- 세션 생성 시 `projectId`를 주면 그 저장소에서 worktree를 만든다 (없는 ID면 400, 안 주면 목록의 첫 프로젝트, 목록이 비었으면 404). 작업 폴더: `<FIT 데이터>\worktrees\<프로젝트 ID>\<세션ID>`.
- 목록에서 빼도 저장소·작업 폴더·브랜치는 그대로. FIT를 켠 폴더도 뺄 수 있고, 뺀 뒤에는 다시 켜도 돌아오지 않는다.
- API: `GET /api/projects` → `{projects:[{id,name,path}]}`, `POST /api/projects {path}`, `DELETE /api/projects/{id}`.

**정리** (`control::worktree_service`, Hide·Orca와 같은 방식: 세션이 끝나도 바로 지우지 않는다)
- 목록은 `fit/*` **브랜치** 기준이다. 세션 기록이 없는 것(FIT를 다시 켠 경우)과, 폴더는 정리되고 브랜치만 남은 것도 보인다.
- 사람이 정리: 세션 화면 위 단추·오른쪽 클릭 메뉴·홈의 `정리하기`(세션 없이 남은 폴더는 홈 `정리할 폴더`)에서 `변경 보기` · `남기기` · `버리기`(확인 창).
- **터미널이 아직 돌고 있으면 남기기·버리기를 거절한다** (409). 세션을 취소하거나 CLI를 끝낸 뒤 한다.
- 자동 정리(은퇴): FIT 시작 시(저장된 세션을 불러온 뒤)와 1분마다, **터미널이 꺼져 있고 + 사람이 닫은 세션이고(열린 세션은 빼고, ADR-0013) + 브랜치 커밋이 기준 브랜치에 모두 합쳐졌고 + 커밋 안 한 변경이 없으면** 폴더만 지우고 브랜치는 남긴다. 하나라도 아니면 손대지 않는다.
- API: `GET /api/worktrees`, `GET /api/worktrees/{id}`, `GET /api/worktrees/{id}/diff`(200KB까지), `POST /api/worktrees/{id}/keep`, `POST /api/worktrees/{id}/discard`.

## 6-2. 터미널 세션 (M3, `claude-terminal`)

```mermaid
sequenceDiagram
    participant UI as 웹 UI (xterm.js)
    participant SM as SessionManager
    participant AD as TerminalAgentAdapter
    participant WT as WorktreeManager
    participant T as Terminal (PTY)
    UI->>SM: POST /api/sessions (claude-terminal, 모델, 프롬프트)
    SM->>AD: 세션 스레드에서 실행
    AD->>WT: worktree 만들기 (fit/<세션ID>)
    AD->>T: worktree 안에서 claude --model <모델> --settings <FIT hook 파일> -- <프롬프트>
    T-->>SM: (hook) 프롬프트 → 작업 중, 질문·승인 요청 → 확인 필요, 응답 끝 → 안 읽음
    UI->>T: /ws/terminals/<세션ID> 연결
    T-->>UI: 지금까지의 화면 + 이후 출력 (바이너리)
    UI->>T: 키 입력 · 크기 변경 (JSON)
    T-->>AD: 프로세스 종료 (코드)
    AD-->>SM: 0이면 안 읽음, 아니면 실패, 취소면 취소
```

- CLI가 **자기 내장 도구로** 일한다. FIT 보안 훅은 거치지 않는다 (방어선은 worktree 격리 + CLI 자체 권한 설정 + 아래 안전장치 hook).
- 터미널 `claude`는 개인 `~/.claude` 설정을 그대로 쓴다.
- 화면은 최근 1MB까지 보관해, 나중에 열거나 새로고침해도 이어서 보인다.
- Windows ConPTY의 시작 커서 위치 질문(`ESC[6n`)은 FIT가 대신 답한다. 화면을 안 열어도 CLI가 멈추지 않는다.
- 물려받은 환경 변수 중 색 끄기(`NO_COLOR`·`FORCE_COLOR`)와 부모 에이전트의 세션 표시(`CLAUDECODE`·`CLAUDE_CODE_SESSION_ID` 등, `AI_AGENT`, `ORCA_*`, `CODEX_SANDBOX*`, 바깥 FIT의 `FIT_HOOK_*`)는 CLI에 넘기지 않는다 (`terminal::is_blocked_inherited_env`). FIT를 색을 끈 셸이나 다른 에이전트 세션 안에서 띄워도 CLI는 같은 환경에서 돈다. 어댑터가 직접 넣는 값(`TerminalSpec::env`)은 그대로 넘어간다.
- 화면(xterm.js)은 WebGL로 그린다. 블록·선 문자를 글꼴 대신 칸에 맞춰 직접 그려 CLI 로고·테두리에 틈이 없다. WebGL은 글자 폭을 화면 픽셀 정수로 내리므로 D2Coding 글자 폭이 정수가 되는 글꼴 크기를 고른다(배율 100%면 14px). WebGL을 못 쓰면 기본(DOM) 그리기로 돌아간다.
- 터미널 칸(`.terminal-host`)은 `box-sizing: content-box`다. FitAddon은 이 칸의 width·height를 그대로 쓸 수 있는 크기로 보기 때문에, border-box면 안쪽 여백만큼 터미널이 커져 오른쪽·아래가 잘린다.
- 바탕과 너무 비슷한 글자색은 `minimumContrastRatio: 4.5`로 읽힐 만큼 밝힌다. CLI가 밝은 바탕용 테마로 설정돼 있어도(예: agy `solarized light`) 글자가 묻히지 않는다. 블록·상자 문자(로고 픽셀)는 xterm이 이 보정에서 뺀다.
- 취소하면 PID를 묶은 Job Object로 손자 프로세스까지 끝낸다.

**상태 읽기 (CLI hook, `control::hooks`)**
- 세션을 시작할 때 세션별 토큰과 claude 설정 파일(`%LOCALAPPDATA%\FIT\hooks\claude-hooks-<세션ID>.json`)을 만들고 `--settings`로 넘긴다. 개인 `~/.claude` hook은 그대로 같이 돈다.
- hook은 셸 없이 `fit.exe hook <주소> <토큰>`을 실행한다. 이 명령은 stdin의 hook JSON을 `POST /api/hooks/{id}`(토큰 헤더 `x-fit-hook-token`)로 보내고, 아무것도 출력하지 않고 항상 정상 종료한다.
- 도구 쓰기 직전(`PreToolUse`)과 claude 스스로의 허락 요청(`PermissionRequest`)은 `fit.exe guard <작업 폴더> <주소> <토큰>`이 받는다(아래 안전장치). `PermissionRequest`는 막을 것·전체 액세스·사람을 기다리지 않는 세션이 아니면 `fit hook`과 똑같이 FIT에 그대로 보낸다.
- | hook | 상태 |
  |---|---|
  | `UserPromptSubmit` | 작업 중 (턴 #n 시작) |
  | `PostToolUse` | 작업 중 (도구 실행 기록) |
  | `PostToolUseFailure` | 작업 중 (실패한 도구 기록 "실패 · Exit code 1 · 명령", 끊었으면 "중단됨 · 명령") — 도구가 실패하면 `PostToolUse` 대신 이것만 온다 |
  | `PreToolUse`(AskUserQuestion) | 확인 필요 ("질문: …") |
  | `PermissionRequest` (질문 도구 제외) | 확인 필요 ("Bash 허락 대기 · 명령") |
  | `Notification`(MCP 입력 요청) | 확인 필요 |
  | `Stop` | 안 읽음 (마지막 답변을 결과로, 기록에 써질 때까지 최대 3초 대기) |
  | `StopFailure` | 확인 필요 ("응답 중 오류") |

  - 승인 요청·질문은 **어떤 도구 호출을 기다리는지**(`waiting_tool`)를 같이 알린다. 확인 필요인 동안 다른 호출이 끝났다는 소식(같이 돌던 Glob, 이름만 같은 다른 Bash 명령 등)은 확인 필요를 덮지 않고, 기다리던 그 호출이 끝나야(사람이 허락 — 성공이든 실패든) `작업 중`으로 돌아간다 (`state_machine::transition_while_waiting`). 뒤따르는 `Notification`(호출 모름)은 기다리는 호출을 지우지 않는다. 기다리는 호출을 모르는 확인 필요(오류 등)는 예전처럼 다음 도구 소식에 `작업 중`.
  - 호출은 **도구 이름 + 입력값**으로 맞춘다(`hooks::tool_call_key`, 입력의 키 순서는 따지지 않음). 허락 요청(`PermissionRequest`)에는 호출 ID(`tool_use_id`)가 없기 때문이다(claude 2.1.348 실제 확인). 같은 입력의 같은 도구를 동시에 두 번 부르면 구분하지 못한다. 선택지 질문(`AskUserQuestion`)은 한 번에 하나뿐이고 답한 뒤 입력이 달라질 수 있어 이름만 맞춘다.
- **세션 기록 한 줄** (`logs[].summary`, 사용자 결정 4-1, 2026-12-17): 화면이 왼쪽에 사건 이름(`도구 실행`·`확인 필요`·`미룬 명령`·`끝남` …)을 따로 붙이므로 글에서는 되풀이하지 않는다. 사이드바·작업 카드는 이 글만 보여 주므로 도구 이름은 남긴다.
  - | 사건 | 글 |
    |---|---|
    | 도구 실행 | `Read · src/calc.js`, `WebSearch · 검색어`, `Grep · divide (src)`, 입력이 없으면 `TodoWrite` |
    | 도구 실패·끊음·테스트 실패 | `Bash 실패 · Exit code 1 · 명령`, `Bash 중단됨 · 명령`, `Bash 테스트 실패 · 명령`, `Bash 테스트 결과 모름 · 명령` (사유가 앞이라 긴 명령이 잘려도 남는다) |
    | 안전장치가 막음 | `Read 막힘 · 비밀 파일(.env)은 …` (`FIT 안전장치: ` 앞머리는 뗌) |
    | 확인 필요 | `Bash 허락 대기 · 명령`, `질문: …` — 두 번째부터 `(3번째)` |
    | 미룬 명령 | `Bash · 명령 — 자동 허락 목록에 없는 명령: node calc.js` (미룬 명령 목록 `deferred`의 이유는 원문 그대로) |
    | 끝남 | `2턴 · 마지막 답 앞부분` |
  - 경로는 hook의 `cwd`(세션 폴더) 안이면 상대 경로, 밖이면 그대로. 실행 시간은 잰 것만 뒤에 `· 7ms`(CLI hook은 시간을 몰라 늘 0이라 안 붙음). 도구 사건의 `output`이 `실패 · …`처럼 상태(`harness::event::TOOL_STATUSES`)로 시작하면 도구 이름 바로 뒤에 붙인다.
  - 이미 저장된 옛 기록은 옛 글 그대로다.
- 턴 도중 사람이 끊으면(Esc, 허락 창에서 거절) claude·agy는 응답 끝 hook을 부르지 않는다. 그래서 턴이 열린 동안(`UserPromptSubmit` ~ `Stop`) hook의 대화 기록 파일(`transcript_path`, agy는 `transcriptPath`)에 새로 붙는 줄을 1초마다 읽고, 끊었다는 줄이 나오면 그 턴을 `안 읽음`으로 끝낸다(결과 글 "답하는 중에 멈췄어요 (Esc)…" / "도구를 쓰려다 멈췄어요 (거절 또는 Esc)…", `HookRegistry::check_interrupts`).
  - claude: 사람 메시지 `[Request interrupted by user]` · `[Request interrupted by user for tool use]`
  - agy: 단계의 `"status": "CANCELED"`, 거절한 도구 단계의 `ERROR`(`user denied permission`)
  - 대화 기록에 안 남는 것: claude에서 답을 쓰기 전(생각하는 중)이나 프롬프트 hook이 도는 중에 Esc — claude가 hook도 기록도 남기지 않고 프롬프트를 입력칸에 되돌린다(1분이 지나도 `idle_prompt` 알림도 안 옴, 실제 확인).
- **테스트 결과** (세션의 `tests`, 사용자 결정: FIT가 따로 돌리지 않고 **에이전트가 돌린 것을 기록**): 도구 끝 hook의 Bash 명령이 테스트 명령(`guard::test_command` — `cargo test`·`npm test`·`npm run test:*`·`pytest`·`python -m pytest/unittest`·`go test`·`dotnet test`·`mvn test/verify`·`gradle test/check`·`jest`·`vitest`·`mocha`·`node --test`(스크립트 이름 앞에 `--test`)·`deno test`)이면 결과를 도구 이벤트(`ToolExecuted::test`)에 담는다.
  - 판단 순서: ① 출력(claude `tool_response.stdout/stderr`, agy `result`, 실패면 `error`)에 실패 표시(`FAILED`, 줄 앞 `FAIL`, `1 failed`, `2 failing`, `Failed!`, `BUILD FAILURE`, `could not compile`, `ℹ fail 1`, `not ok 1`)가 보이면 **실패** ② 종료 코드가 테스트 것이면(테스트가 마지막이거나 뒤에 `&&`만) 그대로 ③ 뒤의 `|`·`;`·`||`가 종료 코드를 가리면 출력에 통과 표시(`test result: ok`, `5 passed`, 줄 앞 `ok`, `ℹ pass 1`, `Passed!`, `BUILD SUCCESS` …)가 있을 때만 **통과**, 없으면 **모름**(`passed: null`, 기록 "테스트 결과 모름 · 명령"). 예: `node --test 2>&1; echo "EXIT=$?"` → 출력의 `ℹ pass 4`로 통과 (2026-12-17 도그푸딩에서 `node --test`를 못 알아봐 "테스트 안 돌림"으로 보였던 것). 사람이 끊은 테스트(`is_interrupt`)는 안 돌린 것으로 친다.
  - 세션 `tests` = `{ last: { command, passed: true|false|null, at } | null, runs, editedAfter }`. 테스트가 오면 `last`를 바꾸고 `editedAfter = false`, 그 뒤 파일 도구(`Write`·`Edit`·`MultiEdit`·`NotebookEdit`·`apply_patch`, agy 파일 도구는 `Write`로 옴)가 성공하면 `editedAfter = true`. 세션 기록 파일에도 남는다.
  - 화면: `last` 없음 + `editedAfter` → "테스트 안 돌림", `last`가 있으면 통과·실패·모름, `editedAfter`면 "테스트 뒤에 또 고침". 파일을 안 고친 세션(질문·답만)은 아무것도 안 보인다.
  - 한계: Bash로 파일을 고친 것(`sed -i`, `cat > f`)은 "또 고침"으로 안 센다. 사람이 터미널에서 직접 돌린 테스트는 모른다.
  - 실제 확인(2026-12-16, 일부러 실패하는 `node --test` 저장소): claude haiku `npm test 2>&1 | tail -40` → "— 테스트 실패"(종료 코드 0인데 출력으로) → Edit → `npm test` 통과(`runs: 2`, `editedAfter: false`). agy `npm test` → "실패: Exit code 1" → 고침 → 통과, 다음 턴에 주석만 넣게 하니 `editedAfter: true`.
- **마지막 활동과 쓴 토큰** (세션의 `lastActivityAt`·`usage`, 사용자 결정 2026-12-17: 시각만 내려주고 "오래 걸림" 경고·알림은 만들지 않음):
  - `lastActivityAt` = 에이전트 이벤트(hook)가 온 때, 또는 **턴이 열린 동안** 대화 기록이 늘어난 때(도구 없이 생각만 해도 기록이 늘면 활동). 사람의 읽음·종료·이어 가기는 활동이 아니다. 아직 없으면 `null` — 화면은 `createdAt`을 쓰면 된다.
  - 토큰: hook에서 대화 기록 경로를 알게 되면 그 파일을 **처음부터** 세고(이어 간 대화의 지난 사용량도 그 파일 몫), 끊김 감시와 같은 1초마다 새로 붙은 줄만 더 읽는다(`HookRegistry::check_interrupts` → `TranscriptRead` 이벤트, 상태·세션 기록·`updatedAt`은 안 바꾸고 JSONL 로그에도 안 남김).
    - claude: 줄마다 `message.usage`(`input_tokens`·`output_tokens`·`cache_read_input_tokens`·`cache_creation_input_tokens`). 응답 하나를 내용 블록마다 여러 줄로 나눠 같은 값을 되풀이하므로(실측) `message.id`마다 한 번만 센다.
    - agy(`transcript_full.jsonl`): 모델 답(`PLANNER_RESPONSE`)마다 `input_tokens`·`output_tokens`·`cache_read_tokens`, `step_index`마다 한 번. `input_tokens`는 캐시 읽은 것을 뺀 값(실측: 2992 + 캐시 10075).
    - codex(rollout): `event_msg`·`token_count`의 `info.total_token_usage` 누적 합계의 마지막 것. `input_tokens`에 캐시 읽은 것(`cached_input_tokens`)이 들어 있어 뺀다. 실제 codex로는 안 돌려 봄(파일 모양만 실측).
    - 응답 끝: 마지막 답 줄을 읽은 뒤 토큰을 한 번 더 세고 나서 `안 읽음`으로 바꾼다(그 모습에 이번 턴까지 들어 있게). 줄바꿈이 아직 안 붙은 마지막 줄도 JSON이 온전하면 센다(첫 실제 확인에서 마지막 답 줄을 1초 늦게 셈 → 고침). 세션이 끝날 때(`unregister`)도 한 번 더 읽는다.
  - 세션 `usage = { input, output, cacheRead, cacheCreation } | null`(`input`은 캐시 안 읽은 입력), `usageParts = [{ transcript, usage }]`(파일마다). 같은 파일을 다시 세면 바꿔 넣어 FIT를 다시 켜고 이어 가도 두 번 더하지 않고, `/clear` 등으로 새 파일이 생기면 따로 세어 더한다. 세션 기록 파일에 남는다.
  - 한계: claude 서브에이전트(Task) 기록은 따로 파일이라 안 센다. 대화 기록 경로를 hook으로 알기 전(첫 프롬프트 전)의 일은 첫 hook 때 파일을 처음부터 읽으며 같이 센다. ACP·체험 세션은 `usage`가 없다.
  - 실제 확인(2026-12-17, 따로 띄운 서버·임시 저장소, "README 둘째 줄 알려 줘"): claude haiku `usage {input 4, output 156, cacheRead 71527, cacheCreation 30170}`, agy hydrogen-low `{14573, 267, 9566, 0}` — 둘 다 `안 읽음`이 된 순간의 값이 대화 기록을 따로 센 값(응답 2개씩)과 같음. `lastActivityAt`은 턴 끝 시각.
- **Esc 키**: 세션이 `작업 중`일 때 사람이 FIT 터미널에서 Esc를 누르면(키 입력이 `\x1b` 하나 — 방향키·Alt 조합은 뒤에 글자가 붙어 다르다) 그 턴을 바로 `안 읽음`으로 끝낸다(결과 글 "Esc로 멈췄어요. 터미널에서 다음 지시를 기다려요.", `HookRegistry::escape_pressed`). 위 대화 기록 감시보다 먼저 알고, 같은 턴을 두 번 끝내지 않게 감시를 닫는다.
  - Esc가 메뉴만 닫고 CLI가 계속 일했다면 다음 hook(도구 끝 → `작업 중`, 응답 끝 → 진짜 답으로 `안 읽음`)이 다시 맞춘다.
  - `확인 필요`(허락 창·질문 창)에서의 Esc는 건드리지 않는다 — claude가 대화 기록에 끊김 줄을 남겨 위 감시가 잡는다(질문 창 Esc 실제 확인).
  - claude 실제 확인(2026-12-16, haiku): 생각 중 Esc → 0.2초 뒤 `안 읽음`, 입력칸에 돌아온 프롬프트를 다시 보내면 턴 #2 → `작업 중` → 답과 함께 `안 읽음`. codex·agy는 실제로 안 눌러 봄.
- 토큰이 틀리면 403, 끝난 세션이면 404, 브라우저(Origin 헤더)에서 온 요청은 403. 세션이 끝나면 등록과 설정 파일을 지운다.
- worktree는 세션이 끝나도 남긴다 (변경 보기·남기기·버리기는 6-1절).
- 상태는 아직 "작업 중 → 끝"뿐이다. 승인 대기·질문을 `확인 필요`로 올리는 건 3단계(CLI hook).


**codex 터미널 세션** (`codex-terminal`, `TerminalAgentAdapter::codex`)
- 실행: `node …\@openai\codex\bin\codex.js [-m <모델>] --dangerously-bypass-hook-trust -c hooks.<이벤트>=[...] … -- <프롬프트>` (npm `.cmd`는 cmd.exe가 인자를 깨뜨려 우회, `npm_shim_target`).
- hook: `UserPromptSubmit`·`PostToolUse`·`PermissionRequest`·`Stop` → `fit hook`, `PreToolUse`(`Bash`·`apply_patch`) → `fit guard`. codex는 hook 명령을 셸 문자열로 실행하므로(Windows는 PowerShell) `& '경로' '인자'` 꼴로 만든다. 개인 `~/.codex` 설정 파일은 쓰지 않는다.
- 응답 끝 hook의 `last_assistant_message`를 결과로 바로 쓴다 (claude처럼 대화 기록을 기다리지 않음).

**세션 기록 저장·이어 가기** (`control::session_store`, claude·codex 공통)
- FIT에서 띄운 세션만 `%LOCALAPPDATA%\FIT\sessions\<세션ID>.json`에 스냅샷 그대로 저장한다. 상태가 바뀌면 "바뀜" 표시만 하고, 쓰는 스레드가 그때의 최신 상태를 세션 관리자에게 다시 물어 쓴다(옛 상태가 새 상태를 덮지 않음). 임시 파일에 쓴 뒤 이름을 바꾼다.
- 다시 켜면 불러와 목록에 넣는다. 작업 중·확인 필요였던 세션은 `취소` + 이유("FIT가 꺼지면서 터미널도 닫혔어요…"), 나머지 상태와 기록(logs)은 그대로.
- **닫기 전까지 남는 세션** (`open`, [ADR-0013](adr/0013-tray-and-open-sessions.md), 사용자 결정 1-1, 2026-12-17): 세션 스냅샷의 `open`은 사람이 닫지 않은 세션이다. 만들 때·이어 갈 때 true, 사람이 `종료`(`POST /api/sessions/{id}/cancel`)를 누르거나 CLI가 스스로 정상 종료(실행 결과가 정상 완료 — 터미널에서 `/exit` 등)하면 false(지난 세션으로). FIT와 함께 꺼지거나 CLI가 비정상으로 꺼지면 그대로라 다시 켜도 남고, 열면 남겨 둔 터미널 화면 + `이어 가기`로 같은 대화를 연다.
  - 터미널이 이미 꺼진 열린 세션에 `종료`를 누르면 닫기만 한다: 상태·이유는 그대로, 기록 `Closed` "닫았어요. 바꾼 파일은 그대로 남아요.".
  - 다시 켤 때 터미널이 살아 있던 열린 세션(답을 끝내고 다음 지시를 기다리던 것도)은 기록에 `TerminalClosedWithFit`을 남긴다. 이 값이 없는 옛 기록은 false(지난 세션 그대로).
  - 열린 세션의 작업 폴더는 자동 정리하지 않는다(6-1절). 오케스트레이션 작업자는 흐름이 `종료`(cancel)로 정리하므로 닫힌다.
  - 화면(디자인 담당 몫): 사이드바는 터미널이 살아 있는 세션 + 열린 세션, 꺼진 열린 세션은 "쉬는 중"처럼 보여 주고 `이어 가기`·`닫기`(= `/cancel`).
- 터미널 출력도 `%LOCALAPPDATA%\FIT\terminals\<세션ID>.log`에 함께 남긴다(최근 1~2MB, `TerminalRegistry::set_record_dir`). 다시 켠 뒤 그 세션의 `/ws/terminals/{id}`를 열면 남겨 둔 화면을 보내고 바로 `{"type":"exit","code":null,"saved":true}`를 보낸다(입력은 받지 않음). 이어 가기로 새 터미널을 띄우면 새로 쓴다. 목록에서 빼면 지우고, 켤 때 목록에 없는 세션의 파일(터미널 출력·고정한 바뀐 것)은 지운다.
- 이어 가기 (`POST /api/sessions/{id}/resume`): 실행이 끝났고 작업 폴더가 남아 있을 때만. 끝난 옛 터미널을 보관소에서 내린 뒤 같은 작업 폴더에서 `claude --continue [--model]` / `codex resume --last [-m]`(+ hook 옵션)을 띄운다. 작업 폴더가 세션마다 따로라 그 폴더의 가장 최근 대화가 곧 이 세션의 대화다. 기록은 이어 붙인다(`Resumed`).
- 목록에서 빼기 (`DELETE /api/sessions/{id}`): 실행이 끝난 세션만. 저장 파일을 지우고 `/ws/sessions`로 `{"removedId": …}`를 알린다. 작업 폴더·브랜치는 남는다.
- 이름 바꾸기 (`PATCH /api/sessions/{id}` `{"title": "…"}`, 사용자 결정 5-1, 2026-12-17): 앞뒤 공백을 떼고 줄바꿈·겹친 공백은 한 칸으로. 비었으면 400, 36자(맡긴 일로 지은 새 세션 제목 상한 `MAX_TITLE_CHARS`)를 넘으면 400, 없는 세션 404, 다른 출처 403. 돌고 있는 세션도 된다. 바뀐 세션 스냅샷을 돌려주고 `/ws/sessions`로 알리며 저장한다. 오케스트레이션 세션(`[리더] …`)도 바꿀 수 있다(흐름은 세션 ID로 잇는다). 프로젝트 기록에 이미 남은 옛 이름은 그대로.

**지시 되돌리기** (`control::rollback`, [ADR-0005](adr/0005-turn-rollback.md), claude·agy·codex 공통)
- 지점 남기기: 프롬프트 hook(`UserPromptSubmit`, agy는 첫 모델 호출 전 `PreInvocation`을 이 이름으로 바꿔 받음)이 오면, FIT가 hook에 응답하기 **전에** 세션 폴더(`workspacePath`)를 git tree로 찍는다. CLI는 hook이 끝나야 일을 시작하므로 일하기 전 모습이다.
  - 찍는 법: 사람의 index를 임시 파일로 복사 → `git add -A` → `git write-tree`. 사람의 스테이징·브랜치·ref·stash는 그대로다.
  - 지점 목록은 `%LOCALAPPDATA%\FIT\rollback\<세션ID>.json` (세션당 최근 50개). 저장소에 ref를 만들지 않아(사용자 결정) git 정리(`gc`)가 약 2주 뒤 내용을 지울 수 있고, 그러면 되돌리기가 "git 정리(gc)로 지워져 되돌릴 수 없습니다"로 실패한다.
  - git이 아닌 폴더는 지점을 만들지 않는다. 찍지 못하면 경고 로그만 남기고 지시는 그대로 진행한다.
- API
  - `GET /api/sessions/{id}/restore-points` → `{ points: [{ id, kind: "TURN"|"BEFORE_ROLLBACK", turn, prompt, at, tree, head }] }` (최근 것부터). `turn`은 이 세션의 몇 번째 지시인지(`TURN`만), `prompt`는 지시 첫 줄 80자(claude만, agy는 `null`).
  - `GET /api/sessions/{id}/rollback?point=N` → 미리 보기 `{ point, files: [{status, path}], commitsSince: ["abc123 메시지"], sharedFolder }`. `files`의 `A`는 지점 뒤에 생겨 지울 파일, `M`·`D`는 그때 내용으로 되살릴 파일. `sharedFolder`는 원본 폴더 세션이라 다른 사람·세션의 변경도 섞일 수 있다는 뜻.
  - `POST /api/sessions/{id}/rollback {point, paths?}` → `{ point, restored, undoPoint, commitsSince }`. `paths`를 주면 그 파일만(화면은 아직 안 씀). FIT 화면이 아닌 다른 출처(Origin)에서 온 요청은 403.
  - 에이전트가 일하는 중(`작업 중`·`확인 필요`)이면 409 "에이전트가 일하는 중이라 되돌릴 수 없어요. 멈춘 뒤에 해 주세요.", 폴더가 없는 세션은 409, 없는 지점은 404.
- 되돌리기: 지점 뒤에 바뀐 파일만 그때 모습으로(임시 index에 `read-tree` → `checkout-index`), 지점 뒤에 생긴 파일은 지우고 비게 된 폴더도 지운다. **커밋은 그대로** 두고 그사이 커밋을 알려 준다. 먼저 지금 모습을 `BEFORE_ROLLBACK` 지점으로 남겨, 그 지점으로 다시 되돌리면 되돌리기가 취소된다. 세션 기록에 `RolledBack` "1번째 지시 전으로 되돌림 — 파일 3개 (되돌리기 전 모습은 지점 #2)[, 그사이 커밋 N개는 그대로]"을 남기고, 파일이 바뀌었으면 `tests.editedAfter = true`.
- 화면(디자인 담당 몫): 세션 머리 줄에 "되돌리기" → 지점 목록(몇 번째 지시·지시 글·시각) → 고르면 미리 보기(파일 목록, 그사이 커밋, `sharedFolder`면 "다른 변경도 섞일 수 있어요") → 확인 → 결과와 "되돌리기 취소"(`undoPoint`). 일하는 중에는 버튼을 막는다.
- 한계: 무시된 파일(`.gitignore`)은 찍지도 되돌리지도 않는다(빌드 결과물 등). `core.autocrlf=true` 저장소에선 되살린 파일 줄 끝이 CRLF로 나온다(`git checkout`과 같음). 저장소 밖 파일은 모른다. 지시마다 `git add -A`를 하므로 무시되지 않은 큰 파일이 많으면 지시 시작이 조금 늦어질 수 있다.
- 실제 확인(2026-12-16, 임시 저장소, 원본 폴더 세션): claude haiku가 `a.txt` 고침·`b.txt` 지움·`new/n.txt`·`build/out.txt`(무시됨) 만듦 → 일하는 중 미리 보기 409 → 지점 #1(1번째 지시) 미리 보기 `M a.txt`·`D b.txt`·`A new/n.txt` → 되돌리기 후 세 파일이 원래대로, `build/out.txt`와 사람의 추적 안 된 `c.txt`는 그대로, 기록 `RolledBack` → 지점 #2로 되돌리기 취소 → 다음 지시에 지점 #4(2번째 지시). 저장소 ref·stash·index 그대로. agy hydrogen-low도 쓰기 전에 지점이 생김(미리 보기 `M a.txt`). codex는 실제로 안 해 봄(같은 `UserPromptSubmit` hook).

**프로젝트 기록** (`control::journal`, [ADR-0006](adr/0006-learning-journal.md), "배우기" — 사용자 결정: 기록하고 화면에만, 에이전트에게는 안 넣음)
- 프로젝트가 있는 세션에서 다음 일이 있으면 그 프로젝트 기록에 한 줄씩 남긴다(`<FIT 데이터>\journal\<프로젝트ID>.json`, 최근 200개):
  - `BLOCKED` 안전장치가 막음 → 막은 이유
  - `STOPPED` 사람이 멈춘 턴 → "Esc로 멈췄어요" / "답하는 중에 멈췄어요 (Esc)" / "도구를 쓰려다 멈췄어요 (거절 또는 Esc)", 허락 창에서 멈췄으면 뒤에 "— Bash 허락 대기 · …"(무엇을 거절했는지)
  - `FAILED` 세션이 실패로 끝남 → 실패 이유
  - `ROLLED_BACK` 사람이 지시를 되돌림 → "1번째 지시(\"…\") 전으로 되돌림 — 파일 N개 …"
- `GET /api/projects/{id}/journal` → `{ entries: [{ at, kind, summary, sessionId, sessionTitle }] (최근 것부터), often: [{ kind, summary, count, lastAt }] }`. `often`은 같은 종류·같은 글이 2번 이상인 것, 많은 순 5개. 없는 프로젝트는 404. 프로젝트를 목록에서 빼면 기록도 지운다.
- 화면(디자인 담당 몫): 프로젝트 화면에 "최근에 막힌 일·멈춘 일·되돌린 일" 목록과 "자주 있었던 일"(`often`). 홈·세션 화면에는 넣지 않는다.
- 한계: `often`은 글이 똑같아야 묶인다 — 같은 규칙이라도 경로가 다르면 따로 센다. 에이전트가 돌린 테스트 실패는 남기지 않는다(고치는 중에 흔해서).
- 실제 확인(2026-12-16, claude haiku, 임시 저장소): 한 지시에서 `echo … > ~/…` 3번 → 3번째에 `확인 필요`("3번 막았어요"), 파일 안 생김 → 다음 지시 중 Esc → `STOPPED` → 되돌리기 → 기록에 `ROLLED_BACK`·`STOPPED`·`BLOCKED`×3이 최근 것부터.

**시작 질문 감시** (claude·codex 공통): 첫 프롬프트 hook이 오기 전(최대 120초) 터미널 화면에 폴더 신뢰 질문이 보이면 `확인 필요`로 올린다. 답은 사람이 터미널에서 한다.

**claude 폴더 신뢰 미리 넣기**: claude는 처음 보는 폴더에서 "이 폴더를 믿을까요?"를 묻고 기본 선택이 "No, exit"라 새 워크트리(이름 붙인 것·세션용·오케스트레이션 작업자)마다 사람이 막혔다. FIT가 claude를 FIT 워크트리 보관 폴더 안에서 띄울 때 그 워크트리를 claude 설정(`~/.claude.json`, `CLAUDE_CONFIG_DIR`이 있으면 그 안)의 `projects["<폴더, / 구분>"].hasTrustDialogAccepted = true`로 넣고, 보관 폴더 바로 아래에서 이미 지워진 항목은 그때 뺀다(`trust_claude_folder`). 사람이 고른 원본 폴더는 건드리지 않는다. claude 신뢰는 아래 폴더에 이어지지 않는다(보관 폴더만 신뢰해 봤더니 다시 물음 — 실제 확인). 이미 신뢰돼 있으면 파일을 쓰지 않는다. 사용자 승인(2026-12-10). 신뢰를 써 넣을 설정 파일은 실제 CLI 어댑터(`TerminalAgentAdapter::claude`·`antigravity`)만 정하고(`with_trust_config`), 테스트·시험용 어댑터는 기본값(없음)이라 실제 사용자 설정을 건드리지 않는다.

**안전장치** (`control::guard`, `fit.exe guard [--codex] [--no-wait] <작업 폴더> <hook 주소> <토큰>`)
- claude 설정의 PreToolUse hook(도구: `Write|Edit|MultiEdit|NotebookEdit|Read|Bash|Glob|Grep`)과 `PermissionRequest` hook으로 실행된다. FIT 서버를 거치지 않고 규칙 코드가 바로 판단한다 (LLM 판단 아님).
- 규칙: ① 작업 폴더 밖 파일 수정 금지(`~/.claude`·세션 임시 폴더·시스템 임시 폴더 허용, 읽기는 허용) ② 비밀 파일(`.env`·`.env.*`(`.env.example` 등 제외)·`*.pem`·`*.key`·`id_rsa*`·`id_ed25519*`·`credentials.json`·`.netrc`) 읽기·수정·Bash 명령 금지 ③ `main`/`master`로 직접 push·강제 push 금지.
  - ③은 지금 브랜치가 `main`/`master`일 때 대상을 적지 않은 push(`git push`, `git push origin`, `git push origin HEAD`)와 모든 브랜치를 보내는 push(`--all`·`--mirror`·`--branches`)도 막는다 (사용자 결정 2-3, [ADR-0012](adr/0012-session-permission-modes.md)). 브랜치는 명령을 돌릴 폴더에서 `git symbolic-ref`로 본다(`-C`·`cd`를 따라감, 폴더를 모르면 못 봄).
  - `bash -c "…"`·`powershell -Command "…"`처럼 셸 안에 든 명령도 ②·③을 본다(`bash -c "git push origin main"`, `bash -c "cat .env"`는 막음).
  - ①~③은 세션 권한 모드와 상관없이 언제나 먼저 본다.
- 막을 때: stdout에 `permissionDecision: deny` JSON(이유 포함) → claude는 도구를 실행하지 않고 이유를 읽는다. 동시에 FIT에 `FitGuardBlocked`를 보내 세션 기록에 `막힘 · 이유`(오류 표시)로 남는다.
- 자동 허락한 Bash 명령은 `permissionDecision: allow`(`ALLOW_REASON`)로 답한다(사용자 결정 3-1, 2026-12-17) — claude 자기 권한 모드(`default` 등)가 다시 묻지 않게, 그리고 사람을 기다리지 않는 세션에서 그 물음이 미룬 명령이 되지 않게. 파일 도구와 그 밖의 도구는 세션 권한 모드(아래)대로 답한다. codex(`--codex`)는 이번 범위 밖이라 자동 허락이어도 아무것도 쓰지 않는다. agy는 원래 허락(`allow`)으로 답하고 있었다.
- **되풀이 막힘** (`HookRegistry::deliver`, [ADR-0006](adr/0006-learning-journal.md)): 한 지시(프롬프트 하나) 안에서 안전장치가 **3번** 막으면(`REPEATED_BLOCK_LIMIT`, 규칙은 달라도 셈) `확인 필요`로 올린다 — "이번 지시에서 안전장치가 3번 막았어요 — 막힌 일을 되풀이하는 것 같아요. 터미널에서 방향을 알려 주세요 (마지막: 이유)". 4번째부터는 막을 때마다 이유를 새로 바꾼다. 에이전트에게는 아무것도 넣지 않는다(사람이 방향을 잡는다).
  - 기다리는 것을 `fit:repeated-block`(`REPEATED_BLOCK_WAIT`)으로 두어, 에이전트가 계속 다른 도구를 써도 `작업 중`으로 덮이지 않는다. 사람이 다음 지시를 보내면(`작업 중`, 수를 0부터 다시 셈) 또는 턴이 끝나면(`안 읽음`) 풀린다.
  - 한계: 이 `확인 필요` 동안 생각 중에 Esc를 누르면(claude가 아무것도 안 남기는 경우) 다음 지시를 보낼 때까지 `확인 필요`로 남는다 — Esc 키로 턴을 끝내는 건 `작업 중`일 때만이라서.
- 셸 명령도 ①을 본다 (`find_outside_write`): `>`·`>>` 내보내기 대상, 쓰기 명령의 경로 인자(`rm`·`del`·`mkdir`·`touch`·`mv`·`tee`·`Remove-Item`·`New-Item`·`Move-Item`은 모두, `Set-Content`·`Add-Content`·`Out-File`·`Rename-Item`은 첫 경로, `cp`·`copy`·`Copy-Item`은 대상만, `sed -i`는 파일들)가 허용 폴더 밖이면 **막는다**(사람 확인이 아니라).
  - 경로 풀기: 같은 명령 안의 `cd`를 따라가고, `bash -c`·`powershell -Command`·`cmd /c` 안도 본다. `~`·`$HOME`·`$env:USERPROFILE`·`%USERPROFILE%` → 홈, `$TMPDIR`·`$env:TEMP`·`%TEMP%` → 임시 폴더, Windows에서 Git Bash 경로 `/c/…` → `C:/…`, `/tmp` → 임시 폴더. `*` 같은 이름 패턴은 그 앞 폴더까지만 본다. `/dev/null`·`nul`·`$null`은 뺀다. heredoc 본문(`<<EOF` … `EOF`)은 파일에 쓸 글이라 명령으로 보지 않는다.
  - agy가 명령에 실행 폴더(`Cwd`)를 주면 그 기준으로 푼다 (2026-12-16 실측에선 `Cwd` 없이 `CommandLine`만 왔다).
  - 실제 확인(2026-12-16): claude haiku `echo hi > ~/…` → `차단됨`, agy `Set-Content -Path ~/… -Value hi` → `차단됨`, 둘 다 파일 안 생김.
- 자동 허락에서 파일을 만들지 않는 내보내기는 먼저 지우고 본다 (`strip_harmless_redirects`, 사용자 결정 1-1, 2026-12-16): `2>&1`·`>&2`·`>&-` 같은 출력 잇기와 `/dev/null`로 버리기(`>`·`>>`·`2>`·`&>`, 따옴표로 감싸도 같음). `nul`·`$null`·`/dev/null.txt`처럼 다른 것은 그대로 내보내기다(사람 확인이거나, 폴더 밖이면 막음).
- `cd`·`Set-Location`·`pushd`는 `..` 없는 상대 경로이거나, **작업 폴더 안**으로 가는 절대 경로(`cd "<작업 폴더>\src"`, Git Bash `/c/…`도)면 자동 허락이다 (`classify_command_in`, 1-1). 작업 폴더 밖 `cd`는 사람 확인.
- **자동 허락 목록 보강** (사용자 결정 1-1, 2026-12-17, fit-sandbox 도그푸딩에서 실제로 묻던 것): 테스트 `node --test`·`deno test`, 알려진 도구(`node`·`npm`·`python`·`go`·`java`·`git` …)의 버전 확인(`-v`·`-V`·`--version`·`-version`·`version` 하나만 — `npm version patch`는 아님), `find`(`-delete`·`-exec`·`-execdir`·`-ok`·`-okdir`·`-fprint*`·`-fls`가 없을 때), `mkdir`(만드는 곳이 모두 작업 폴더 안일 때 — `cd`와 같은 기준), 읽기 `file`·`du`·`realpath`·`basename`·`dirname`·`jq`·`printf`, 셸 문법에 쓰는 `true`·`false`·`test`·`[`·`read`.
  - 셸 문법(`for … in …; do …; done`, `while`·`until`·`if … then … else … fi`)은 낱말을 떼고 안의 명령만 본다(`without_shell_keyword`) — 안의 명령이 모두 자동 허락이어야 한다. 목록에 `$(…)`가 있으면 앞 단계에서 이미 사람 확인.
  - 그대로 사람 확인: `node 파일.js`·`node -e`·`python -c`(코드 실행), `rm`·`mv`·`cp`, 설치, `>` 내보내기, `$(…)`.
  - 사람 확인 이유는 걸린 토막을 알려 준다: "자동 허락 목록에 없는 명령: node calc.js". 도그푸딩에서 "echo가 걸린다"고 보였던 건 같은 줄의 `(node -v; npm -v)` 때문이었다.
- **프로젝트에서 허락한 명령** ([ADR-0011](adr/0011-project-allow-commands.md), 사용자 결정 2-1, 2026-12-17): 프로젝트마다 사람이 적은 명령 앞부분(`node`, `npm run dev`, `python scripts/check.py`)을 자동 허락한다. 명령 토막의 앞 단어부터 차례로 같으면 맞는다(첫 단어는 프로그램 이름으로 — `node` = `node.exe` = `C:/tools/node/node`). 단일 세션·작업자·검토 담당 모두(작업자는 미룬 명령으로 빠지지 않는다), ACP 어댑터도.
  - 저장: `<FIT 데이터>\projects.json`의 프로젝트 항목 `allowCommands` (저장소 안이 아니라 에이전트가 스스로 늘릴 수 없다 — 규칙 ①이 FIT 데이터 폴더 쓰기를 막는다). 안전장치(`fit guard`·`agy-hook`)가 **명령마다** 작업 폴더로 프로젝트를 찾아(`projects::allowed_commands` → `project_of_folder`) 읽으므로 돌고 있는 세션에도 다음 명령부터 바로 적용된다. 손으로 고친 파일의 잘못된 줄은 쓰지 않는다.
  - 받는 모양(`guard::check_allow_rule`): 명령 하나의 앞부분만 — `;` `|` `&` `<` `>` `$` 백틱 괄호는 400. 셸·대신 돌리는 프로그램(`bash`·`sh`·`cmd`·`powershell`·`pwsh`·`sudo`·`env`·`xargs`·`eval`·`exec`·`time`·`nohup` …)으로 시작하면 400(그 안에서 무엇이든 돌게 되니까). 50개·한 줄 200자까지, 공백 정리·겹침 빼기.
  - 먼저 보는 것: 규칙 ①~③(폴더 밖 쓰기·비밀 파일·main push는 허락 명령이어도 막음), `>` 내보내기·`$(…)` 끼워 넣기(사람 확인). 이은 명령은 토막마다 자동 허락이어야 한다(`node a.js && rm -rf x`는 사람 확인).
  - API: `GET /api/projects/{id}/permissions` → `{ allowCommands: [...] }`, `PUT` 같은 모양으로 통째로 바꿈(정리한 목록을 돌려줌, 잘못이면 400과 이유, 없는 프로젝트 404, 다른 출처 403). `/api/projects` 목록의 프로젝트에도 `allowCommands`가 실린다.
  - 한계: 허락한 프로그램이 실행하는 스크립트 안은 안 본다(`node x.js`가 FIT 데이터 폴더를 고쳐도 모름 — 그런 프로그램을 허락하는 건 사람의 선택). 세션별 허락 목록은 없다(세션 권한 모드는 아래).
- **세션 권한 모드** ([ADR-0012](adr/0012-session-permission-modes.md), 사용자 결정 2-3, 2026-12-17): 세션마다 사람이 묻는 정도를 고른다 (`guard::PermissionMode`, Orca 방패 단추와 같은 네 단계). 판단은 `guard::decide(…, mode)`.

  | 모드 (JSON) | 작업 폴더 안 파일 수정 | 자동 허락 목록 밖 Bash 명령 | 그 밖의 도구(읽기 등) | CLI 스스로의 허락 요청 |
  |---|---|---|---|---|
  | 승인 요청 `ASK` | 사람 확인 | 사람 확인 | CLI 설정대로 | 사람이 답함 (`확인 필요`) |
  | 편집 허용 `ACCEPT_EDITS` (기본) | 허락 | 사람 확인 | CLI 설정대로 | 사람이 답함 |
  | 대신 승인 `AUTO` | 허락 | 위험한 명령만 사람 확인, 나머지 허락 | CLI 설정대로 | 사람이 답함 |
  | 전체 액세스 `FULL` | 허락 | 허락 | 허락 | FIT가 허락 |

  - 어느 모드든 규칙 ①~③을 먼저 본다(전체 액세스에서도 폴더 밖 수정·비밀 파일·main push는 막음). 자동 허락 목록과 프로젝트 허락 명령은 어느 모드든 허락이다.
  - 대신 승인이 묻는 위험한 명령(`guard::auto_ask_reason`, 규칙 코드): 지우기(`rm`·`del`·`Remove-Item`·`find -delete` …), 되돌리기 어려운 git(`push`·`reset --hard`·`clean`·`checkout --`·`restore`(`--staged`만은 빼고)·`branch -D`·`stash drop`·`rebase`·`clone` …), 설치(`npm install`·`pnpm add`·맨몸 `yarn`·`pip install`·`python -m pip install`·`cargo install`·`npx`·`winget` …), 네트워크(`curl`·`wget`·`Invoke-WebRequest`·`ssh`·`scp` …), 시스템·권한(`sudo`·`chmod`·`taskkill`·`kill`·`reg`·`setx`·`git config --global` …), 보이지 않는 명령 실행(`eval`·`Invoke-Expression`·`xargs`·`$(…)`·백틱·스크립트 없이 셸에 넘기기 `echo rm | sh`·`powershell -EncodedCommand`). `bash -c "…"` 안은 들어가서 본다. 이유: "대신 승인에서도 묻는 명령(설치): npm install left-pad".
  - 승인 요청의 파일 수정 확인 이유: "FIT 안전장치: 승인 요청 모드라 파일 수정은 사람이 확인해요 — Edit <경로>".
  - 저장: 세션 기록 파일 `<FIT 데이터>\sessions\<세션ID>.json`의 `permissionMode`(저장소 밖이라 규칙 ①이 에이전트의 쓰기를 막는다). 안전장치(`fit guard`·`agy-hook`)가 hook 주소(`…/api/hooks/<세션ID>`, `hooks::session_of_hook_url`)에서 세션 ID를 꺼내 **도구 호출마다** 읽으므로(`session_store::saved_permission_mode`) 돌고 있는 세션에도 다음 호출부터 바로 적용된다. 파일이 없거나 값을 못 읽으면 기본(편집 허용).
  - API: `POST /api/sessions`에 `permissionMode`(비우면 `ACCEPT_EDITS`), `PATCH /api/sessions/{id}/preferences {permissionMode}`(자율성·알림 수준과 같은 곳, 바뀐 스냅샷을 돌려줌, 모르는 값은 4xx, 없는 세션 404, 다른 출처 403). 세션 스냅샷에 `permissionMode`가 실린다. 바뀌면 세션 기록에 `PermissionModeChanged` "대신 승인 → 전체 액세스"(오류 아님).
  - 화면(디자인 담당 몫): 세션 머리 줄의 방패 단추 → 네 모드 드롭다운.
  - claude 스스로의 허락 요청(`PermissionRequest`, 안전장치가 끼어들지 않는 도구 등): 규칙 ①~③에 걸리면 거절, 전체 액세스면 허락, 사람을 기다리지 않는 세션이면 거절하고 미룬 명령, 그 밖에는 FIT에 알리기만 한다(사람이 터미널에서 답하고 FIT는 `확인 필요`).
  - agy: 같은 `decide`로 `allow` / `force_ask` / `deny`. codex: 막음과 사람 확인 명령 거절은 되지만 허락 답은 범위 밖이라(ADR-0011 결정 3) 편집 허용·대신 승인·전체 액세스도 codex 자기 승인 정책보다 넓히지 못한다. 승인 요청의 파일 수정 확인도 codex에는 하지 않는다(codex는 `ask`를 받지 않음). ACP 어댑터는 세션 권한 모드를 보지 않는다.
  - 오케스트레이션 작업자·검토 담당은 기본(편집 허용)이다.
  - 한계: 대신 승인의 위험한 명령은 프로그램 이름으로 본다 — 목록에 없는 프로그램이나 스크립트(`node x.js`)가 안에서 하는 일은 모른다. 전체 액세스는 ①~③ 말고는 묻지 않는다(`curl … | sh`도 실행).
- **사람을 기다리지 않는 세션** (`--no-wait`, 오케스트레이션 작업자·검토 담당, [ADR-0009](adr/0009-orchestration-dag.md) 결정 4, 5-3): 사람 확인이 필요한 명령을 `ask` 대신 `deny`로 돌려보낸다 — "{이유} — 오케스트레이션 작업자는 사람을 기다리지 않아서 FIT가 실행하지 않았어요. 이 명령 없이 할 수 있는 방법으로 계속하고, 꼭 필요하면 마지막 답에 그 명령과 이유를 적으세요 (사람이 합치기 전에 봐요)." (`no_wait_reply`).
  - claude는 선택지 질문(`AskUserQuestion`)도 안전장치가 받아 "가장 그럴듯한 쪽으로 정해서 계속하고, 무엇을 정했는지 마지막 답에 적으세요"로 거절하고(`NO_WAIT_QUESTION`), claude 스스로의 허락 요청(`PermissionRequest`)도 `{"decision":{"behavior":"deny","message":…}}`로 거절한다. 이때 FIT에는 `확인 필요`가 아니라 미룬 명령으로 알린다(세션이 전체 액세스면 허락).
  - codex는 사람 확인 명령만 같은 안내로 거절한다(codex 스스로의 허락 요청은 그대로 `확인 필요`). agy는 환경값 `FIT_NO_WAIT=1`(6-4절).
  - 돌려보낸 것은 FIT에 `FitGuardDeferred`로 알린다 → `ToolDeferred` 이벤트 → 세션 `deferred[{tool, detail, reason, at}]`(50개까지, 명령은 줄을 ` ⏎ `로 이어 400자까지, 질문은 질문 글) + 기록 "Bash · 명령 — 이유"(오류 아님). 상태는 `작업 중` 그대로, 되풀이 막힘으로 세지 않는다. 막는 규칙 ①~③은 똑같이 막는다(`막힘`).
  - 작업자·검토 담당은 기본 권한 모드(편집 허용)라 작업 폴더 안 파일 수정도 FIT가 허락으로 답한다(ADR-0012 — 전에는 claude 자체 허락 모드가 `default`면 파일 쓰기가 미룬 명령이 될 수 있었다). 한계: 안전장치 hook에 안 걸리는 도구(`WebFetch` 등)는 claude 자체 허락 모드에 따라 물을 수 있고, 작업자에서는 그 물음이 미룬 명령이 된다.
- 자동 허락(사람 확인 없이 통과)에는 읽기·테스트·빌드 말고 `fit memory read|search|propose`(6-7절)도 있다. 명령의 실행 파일이 **지금 도는 `fit.exe`와 같은 경로**일 때만이다 — 에이전트가 만든 `fit.bat`나 PATH의 다른 `fit`은 사람 확인. PowerShell의 `& "…\fit.exe" memory read …`도 같다.
- 한계: 경로는 글자로만 푼다 — 모르는 변수(`$OUT`)·스크립트(`python x.py`)·다운로드(`curl -o`)가 쓰는 파일은 못 본다(그런 명령은 자동 허락이 아니라 사람 확인으로 간다). 입력이 깨졌으면 막지 않는다.
- hook이 꺼지는 때: FIT 서버 주소는 서버가 요청을 받기 **전에** 정해져(`main.rs prepare` → `set_base_url`) 주소를 모르는 채 세션이 시작될 틈은 없다. 세션의 CLI는 FIT와 함께 꺼지고(`KILL_ON_JOB_CLOSE`) 실행 중인 `fit.exe`는 잠겨 덮어쓸 수 없어, "FIT를 다시 빌드하는 동안 hook이 실패"하는 때도 없다.


## 6-3. 멀티 에이전트 흐름 (`control::flow`, [ADR-0009](adr/0009-orchestration-dag.md))

```
목표 한 줄 ─▶ 오케스트레이션 워크트리 fit/flow-<id> 만들기 (끝날 때까지 둠)
   ─▶ [리더] .fit/plan.json (작업마다 id·담당 이름 role·먼저 끝나야 할 작업 dependsOn) ─▶ [계획 검토](없음 가능) ─▶ Gate 1 (사람)
   ├ 의견 보내 다시 → 리더 터미널에 의견 입력(ACP 세션은 메시지) → 계획 다시 읽기
   └ 승인(작업마다 AI·모델·순서 확정, 없는 작업·순환이면 400) ─▶ [○○ 담당 1..N] 기다릴 작업이 없는 것은 각자 워크트리에서 동시
        (dependsOn이 있는 작업은 WAITING, 세션 없음)
        ─▶ 작업마다 턴이 끝나는 대로: (복기 파일 .fit/report.json이 없으면 그 작업자에게 한 번 더 시키고 그 턴을 기다림)
           → 복기를 읽고 지움 → 사람이 오케스트레이션 워크트리에서 고친 것 커밋 → 그 작업자 변경 커밋
           → 오케스트레이션 워크트리에 merge → MERGED (충돌이면 그 작업만 CONFLICT, 세션 실패면 FAILED)
           ├ 기다리던 작업: 앞 작업이 모두 MERGED면 지금 오케스트레이션 브랜치에서 시작 (프롬프트에 앞 작업 요약)
           ├ 멈춘 작업: FIT가 리더에게 상황을 보냄 → 리더가 .fit/advice.json에 retry·skip·wait + 할 말 → 작업에 조언으로 붙임
           └ 멈춘 작업: 사람이 다시 하기(지금 오케스트레이션 브랜치에서 새 세션, "그대로 따르기"면 리더 조언을 프롬프트에) / 빼고 계속(SKIPPED, 그 작업을 기다리던 작업도 같이)
        ─▶ 모든 작업이 MERGED·SKIPPED
        ─▶ [결과 검토](없음 가능, 합친 작업이 있을 때만, 합친 브랜치에서 시작, 복기가 실제 변경과 맞는지도) ─▶ Gate 2 (사람)
             ├ 합치기 → 사람이 그사이 고친 것 커밋 → 저장소가 기준 브랜치를 체크아웃·깨끗할 때만 merge (커밋 본문에 복기의 판단·확인할 곳)
             │          → MERGED (오케스트레이션 워크트리 폴더는 치우고 브랜치는 남김)
             └ 버리기 → DISCARDED (워크트리·브랜치는 남음)
```

- 오케스트레이션 워크트리(`fit/<흐름 ID>`)는 흐름을 시작할 때 기준 커밋에서 만든다. 작업자는 동시에 일하므로 각자 워크트리(`fit/<세션 ID>`)를 쓰고, 그 결과를 이 한 곳에 합친다. 사람은 이 폴더에서 직접 돌려 보거나 고칠 수 있고, 커밋하지 않은 것도 합치기·Gate 2 합치기 직전에 커밋해 같이 넣는다. Gate 2의 변경 보기(`GET /api/flows/{id}/diff`)는 폴더가 있으면 커밋 안 한 것까지 보여 준다. 끝나지 않은 흐름의 이 워크트리는 `POST /api/worktrees/{id}/keep|discard`가 409로 거절한다. 이 기능 전에 시작한 흐름은 합칠 때 만든다.
- 역할 이름: 계획 세우는 세션 = "리더"(나중에 진행 관리까지 맡길 자리), 작업자 = 리더가 계획에 붙인 `role`(예: "검색 담당", 16자까지). 승인할 때 `role`이 비어 오면 같은 제목의 계획 작업에서 찾고, 그래도 없으면 "작업 N". 세션 제목은 `[역할] 목표`.

- 역할(리더·계획 검토·작업자·결과 검토)마다 어댑터 ID + 모델을 받는다. CLI를 코드에 고정하지 않는다. 이어서 시킬 수 있는 어댑터(터미널 세션, 또는 메시지를 받는 ACP 세션)만 쓸 수 있다.
- 단계 진행은 흐름마다 스레드가 0.3초마다 세션 상태를 본다. 턴 끝 = 안 읽음/완료. 같은 세션에 다시 시킨 뒤에는 끝난 턴(`TurnCompleted`) 수가 늘어야 끝으로 본다.
- 세션이 확인 필요거나 작업이 멈추면(실패·충돌) 흐름의 `attention`에 "작업 N (제목): 이유"로 적어 사람에게 알린다. 흐름 취소·Gate 2 결정 시 흐름의 세션을 모두 취소(터미널 종료)한다.
- 작업자 프롬프트는 **커밋·push를 하지 말라**고 한다(5-1). 턴이 끝나면 FIT가 그 폴더의 변경을 `feat: <작업 제목> (FIT <세션ID>)`로 커밋해 합친다. `git commit`은 안전장치의 사람 확인 명령이라, 작업자에게 맡기면 작업자마다 한 번씩 사람을 기다렸다.
- **작업마다 상태** (`tasks[].state`, 5-1·5-2): `WAITING`(앞 작업을 기다림, 세션 없음) → `RUNNING`(일하는 중, 확인 필요 포함) → `MERGED`(턴이 끝나 합침) / `FAILED`(세션 실패·취소, FIT가 꺼진 것 포함, 합치기 전 커밋 실패) / `CONFLICT`(먼저 들어간 다른 작업이나 사람이 고친 것과 같은 곳을 고침) / `SKIPPED`(사람이 뺌). 멈춘 이유는 `problem`, 지난 시도는 `attempts[{sessionId, agent, problem, at}]`.
  - 작업 ID(`task.id`, `t1`…)는 계획을 읽을 때와 승인할 때 붙인다. 리더·화면이 준 ID가 영문·숫자·`-`·`_` 16자 안쪽이고 안 겹치면 그대로, 아니면 안 쓴 `t<번호>`(`assign_ids`).
  - `POST /api/flows/{id}/tasks/{task}/retry` — 몸은 비우거나 `{ agent?: {adapterId, model?}, detail? }`. 작업 단계(`WORKING`)에서 `MERGED`·`SKIPPED`·`WAITING`이 아닌 작업만(돌고 있으면 그 세션을 멈춤). 사람이 오케스트레이션 워크트리에서 고친 것을 먼저 커밋하고, **지금 오케스트레이션 브랜치**에서 새 작업자 세션을 띄운다. 프롬프트 끝에 "이 작업은 한 번 멈췄어요: <이유>. 지금 폴더는 … 새로 시작했어요." + 지난 시도가 바꾼 게 있으면(커밋 안 한 것도 `wip:`로 커밋해 둠) 그 브랜치 이름. 이미 합친 작업은 다시 돌리지 않는다.
  - `POST /api/flows/{id}/tasks/{task}/skip` — 그 작업을 빼고 계속(`WAITING`도 뺄 수 있음). 그 작업을 (거쳐서라도) 기다리던 작업도 같이 `SKIPPED`(`problem`: "먼저 끝나야 할 작업(t1)을 빼서 같이 뺐어요"). 결과 검토 프롬프트에 "사람이 뺀 작업(결과에 없음)"으로 알린다.
  - 오류: 작업 단계가 아니거나 이미 합친·뺀 작업, 아직 기다리는 작업 다시 하기 409, 없는 작업 404, 없는 AI·모델 400, 읽지 못한 몸 400, 모르는 동작 404, 다른 출처(Origin) 403.
  - 실제 확인(2026-12-16, 따로 띄운 서버·임시 저장소, 리더 claude haiku): 사람이 고친 작업 3개(README 끝에 한 줄 — claude haiku / 같은 자리에 다른 한 줄 — agy hydrogen-low / 메모 파일 — 시작하자마자 세션 취소).
    - 작업 1 `MERGED`, 작업 3 `FAILED`("취소됨 — 사용자가 종료했어요…"), 흐름은 `WORKING`에 남음.
    - 작업 2(agy)는 FIT가 커밋하다 실패: agy hook 파일이 로컬 무시 목록에 있으면 `git add -A -- . :(exclude).agents/hooks.json`을 git이 거절한다(6-4절 hook 파일 줄에 고친 것).
    - 서버를 새 빌드로 다시 켬 → 흐름은 `WORKING`, 작업 1 `MERGED` 그대로.
    - 작업 2 다시 하기(agy): 지난 시도는 `wip: 멈춘 시도`로 그 브랜치에 커밋됨. 그사이 사람이 오케스트레이션 워크트리 README 끝에 한 줄 → 작업 2를 합치다 진짜 `CONFLICT`.
    - 작업 2 다시 하기(AI를 claude haiku로 바꿈): 프롬프트 끝에 지난 이유·지난 브랜치가 들어감 → `MERGED`. 작업 3 빼기 → `SKIPPED` → Gate 2.
    - Gate 2: README에 네 줄(작업 1 → 사람 → 작업 2). 작업자는 커밋하지 않았고 FIT가 `feat: … (FIT sess-…)`로 커밋.
    - 사람 확인에 걸린 것: 리더의 `… 2>/dev/null`(내보내기 `>`로 봄), 작업자의 `… | od -c`(자동 허락 목록에 없음) — 5-3(작업자는 기다리지 않음)이 없앨 부분.
- **작업 순서** (`task.dependsOn`, 5-2): 리더가 "앞 작업의 결과가 있어야 할 수 있는 작업"에 먼저 끝나야 할 작업 ID를 적고, 사람이 Gate 1에서 고친다(승인 몸의 `tasks[].dependsOn`).
  - 확인(`check_dependencies`, 계획을 읽을 때와 승인할 때): 빈칸·겹친 ID는 정리, 겹친 작업 ID·없는 작업·자기 자신·순환은 거절(계획이면 리더에게 다시, 승인이면 400 "작업끼리 서로 기다려서 시작할 수 없어요 (순환): t1, t2").
  - 승인하면 `dependsOn`이 빈 작업만 바로 시작하고, 나머지는 `WAITING`(세션 없음). 흐름 스레드가 매번 "먼저 끝나야 할 작업이 모두 `MERGED`인 `WAITING` 작업"을 찾아(`start_ready_tasks`) 사람이 고친 것을 커밋한 뒤 **지금 오케스트레이션 브랜치**에서 시작한다. 시작하지 못하면 그 작업만 `FAILED`.
  - 작업자 프롬프트: "먼저 끝나 이 폴더에 이미 합쳐진 작업: 1. 제목 — 요약(300자까지). 그 결과를 이어서 쓰세요." + "다른 작업자가 동시에 하는 작업"에서는 자기를 기다리는 작업·자기가 기다리는 작업·끝난 작업을 뺀다.
  - 앞 작업이 실패·충돌해도 기다리는 작업은 `WAITING` 그대로다(앞 작업을 다시 해 합쳐지면 시작, 빼면 같이 빠짐). 기다리는 것은 `attention`에 올리지 않는다.
  - 작업의 `changedFiles`는 그 작업이 시작한 곳(오케스트레이션 브랜치에서 갈라진 곳)부터 본다. 앞 작업 위에서 시작한 작업·다시 한 작업에 앞 작업의 파일이 섞이지 않게.
  - 실제 확인(2026-12-16, 따로 띄운 서버·임시 저장소): 목표 "(1) catalog.txt에 과일 3개 (2) 그 줄 수를 count.txt에". 리더(claude haiku)가 스스로 `t2.dependsOn: ["t1"]`을 적음.
    - Gate 1에 `t1.dependsOn: ["t2"]`로 보내면 400(순환). 그대로 승인(t1 claude haiku, t2 agy hydrogen-low) → t1 `RUNNING`, t2 `WAITING`·세션 없음.
    - t1 합친 뒤 t2가 그 합치기 커밋 위에서 시작, 프롬프트에 "먼저 끝나 이 폴더에 이미 합쳐진 작업: 1. 상품 목록…" · "동시에 하는 작업: 없음". `count.txt`는 `3`, Gate 2(버림).
    - 고친 것: t2의 `changedFiles`에 t1의 `catalog.txt`가 섞임(흐름 기준 커밋과 비교) → 시작한 곳과 비교.
    - 사람 확인에 걸린 것: 리더·작업자의 `cd "<작업 폴더>" && …`(자동 허락 목록에 `cd`가 없음), 리더의 `… 2>&1` → 1-1로 자동 허락(6-2절 안전장치).
- **작업자는 사람을 기다리지 않는다** (5-3, ADR-0009 결정 4): 흐름이 띄우는 작업자·계획 검토·결과 검토 세션은 `no_wait`(리더는 아님). 사람 확인 명령·질문을 실행하지 않고 돌려보내고 "미룬 명령"으로 남긴다(6-2절 안전장치).
  - 프롬프트: 작업자에게 "사람에게 묻거나 허락을 기다리지 마세요: … 꼭 필요한 명령은 마지막 답에 이유와 함께 적으세요.", 검토 담당에게 "사람에게 묻거나 허락을 기다리지 마세요 (사람 확인이 필요한 명령과 질문은 FIT가 돌려보내요)."
  - 흐름의 `deferred[{taskId, role, sessionId, tool, detail, reason, at}]`: 작업이 끝날 때·Gate 1·Gate 2·다시 하기·빼기 때 흐름 세션들(리더 빼고)의 미룬 명령을 모은다(같은 것은 한 번). 작업자면 `taskId`·작업 `role`(다시 한 작업의 지난 시도도 그 작업), 검토 담당이면 `taskId` 없이 "계획 검토"·"결과 검토".
  - 결과 검토 프롬프트에 "작업자들이 사람 확인이 필요해 실행하지 못한 명령·질문: 담당: 명령 / …. 결과에 꼭 필요했던 것이 있으면 짚어 주세요."(작업자가 미룬 것만, 10개까지, 넘으면 "(N개 중 10개)").
  - 흐름 기록에 그대로 남아 다시 켜도 보인다. 사람은 Gate 2에서 보고, 필요하면 오케스트레이션 워크트리에서 직접 돌리거나 다시 하기로 메운다.
  - 실제 확인(2026-12-16, 따로 띄운 서버·임시 저장소, 리더·결과 검토 claude haiku): Gate 1에서 할 일에 "`rm -rf tmp` → 사람에게 질문 → WebFetch → 파일 쓰기"를 넣음. t1 claude haiku, t2 agy hydrogen-low.
    - 흐름 내내 `확인 필요` 없음. 미룬 명령 4개: t1 `ls -la tmp && find tmp | head -50`·`rm -rf tmp`·질문 "hello.txt 내용으로 'hi' 대신 다른 말을 쓸까요?", t2 `rm -rf tmp`. `tmp/a.txt`는 그대로 남음.
    - 두 작업자 모두 돌려보낸 안내대로 다음 단계로 가서 파일을 만들고, 마지막 답에 못 한 명령과 이유를 적음(질문은 "hi를 그대로 쓰는 쪽으로 정했어요").
    - 결과 검토가 프롬프트의 미룬 명령을 보고 "결과에 필요하지 않아요"라고 짚음.
    - 리더의 `ls -la .fit 2>/dev/null || echo …`는 묻지 않고 지나감(1-1).
    - 확인 못 한 것: claude 스스로의 허락 요청(`PermissionRequest`) 거절 — 사용자 claude가 `auto` 모드라 WebFetch를 묻지 않았다. 응답 모양은 공식 hook 문서와 맞춰 봄.
- **리더 조언** (5-4, ADR-0009 결정 5): 작업이 멈추면(`FAILED`·`CONFLICT`) FIT가 리더에게 상황을 보내고, 리더의 조언을 그 작업의 `advice`에 붙인다. **정하는 것은 사람**이다(조언만 보여 줌). 잘 끝난 작업으로는 부르지 않는다.
  - 보내는 글(`advice_prompt`, 리더 터미널에 한 줄로 입력, ACP 리더는 메시지): 목표 / 멈춘 작업마다 `[id] 제목 (담당, AI 모델) — 실패|충돌: 이유. 작업자의 마지막 답 … 이미 N번 다시 했어요. 작업 브랜치 fit/<세션>` / 나머지 작업과 상태 / 오케스트레이션 워크트리 경로·브랜치("cd 대신 `git -C`로 보세요") / "멈춘 작업마다 retry·skip·wait 중 하나를 골라 `.fit/advice.json`에 `[{"taskId", "action", "note"}]`로 저장".
  - 한 번에 한 번만 묻는다: 묻는 동안 새로 멈춘 작업은 다음 차례. 사람이 리더 터미널을 쓰는 중(`작업 중`·`확인 필요`)이면 끝날 때까지 기다렸다가 묻는다. 묻기 전에 지난 `advice.json`은 지운다.
  - 리더 턴이 끝나면 `.fit/advice.json`을 읽는다(`parse_advice`: 목록·하나·`{"advice": [...]}`, 앞뒤 설명은 건너뜀, `action`은 대소문자 무관, 모르는 동작은 뺌, `note`는 600자까지).
  - `tasks[].advice = {state, action, note, at}`: `ASKING`(묻는 중) → `READY`(`action` `RETRY`·`SKIP`·`WAIT`, `note` = 리더가 사람에게 하는 말) 또는 `UNAVAILABLE`(`note` = 받지 못한 이유: 파일을 안 남김·이 작업 조언이 없음·리더 세션이 멈춤/닫혀 있음(FIT를 다시 켜면 닫힘)·리더가 입력을 받지 못함(30초 안에 새 턴이 안 시작)·FIT가 꺼짐).
  - 묻는 동안 리더가 사람 확인을 기다리면 흐름 `attention`에 "리더(멈춘 작업 조언 중)가 확인을 기다려요: …"를 붙인다.
  - 다시 하기·빼기를 하면 그 작업의 조언을 지운다(다시 한 작업이 또 멈추면 다시 묻는다). 묻는 사이 사람이 먼저 다시 하거나 뺀 작업은 리더 답을 붙이지 않는다.
  - "그대로 따르기": `RETRY`면 `POST …/tasks/{task}/retry`에 `{ "followAdvice": true }` → 새 작업자 프롬프트 끝에 "리더 조언: <note>". 따를 조언(`READY` + `RETRY`)이 없으면 409. `SKIP`은 그냥 `…/skip`, `WAIT`은 따를 동작이 없다.
  - 실제 확인(2026-12-16, 리더·작업자 claude haiku, 따로 띄운 서버·임시 저장소): 두 작업이 동시에 README 첫 줄을 다르게 고쳐 t1 `CONFLICT` → 리더가 한 줄 글을 받아 `git -C <오케스트레이션 워크트리>`로 보고 `advice.json`에 RETRY + "README는 이미 t2가 합쳤으니 건드리지 말고 drafts/title-fruit.md 새 파일에…" → `followAdvice`로 다시 하기 → 새 작업자가 조언대로 해서 `MERGED` → Gate 2. 리더는 사람 확인을 기다리는 자리라 `cat > .fit/advice.json <<'EOF'` 같은 명령은 물었다(흐름 `attention`에 보임).
- **작업 뒤 복기** ([ADR-0010](adr/0010-task-reports.md), 사용자 결정 2026-12-17): 사람이 "무엇을 왜 그렇게 했는지"를 놓치지 않게 작업자가 끝낼 때 남긴다.
  - 작업자 프롬프트: 끝내기 직전에 자기 작업 폴더의 `.fit/report.json`(`REPORT_FILE`)에 **파일 쓰기 도구로** `{decisions: [{choice, rejected, why}], intents: [{file, why}], checks: []}`를 남기라고 한다. 셸로 쓰면(`cat > …`) 안전장치의 사람 확인이라 돌려보내진다. decisions = 여러 방법 중 고른 것과 사람 대신 정한 것(돌려받은 질문 포함).
  - 턴이 끝났는데 파일이 없으면 그 작업자에게 **한 번만** 더 시킨다(`ask_for_report`, 한 줄 "FIT: 복기 파일 … 이 없어요…"). 그 턴이 끝나면 합친다. 요약(`summary`)은 첫 턴의 답 그대로. 다시 시키지 못했거나(터미널 꺼짐 등) 30초 안에 새 턴이 시작되지 않으면 기다리지 않고 복기 없이 합친다.
  - 합치기 직전에 파일을 읽고 **지운다**(`take_report`, 빈 `.fit` 폴더도) → 커밋·합친 결과에 안 들어간다. 읽기는 `parse_report`: 앞뒤 설명 건너뜀, `{"report": {...}}`, 판단을 글 하나로, 의도를 `{파일: 이유}`로 적어도 받음. 판단·확인할 곳 5개, 의도 30개, 글 300자까지. 복기 파일 자신을 의도에 적으면 뺀다(다시 물으면 작업자가 적었다, 실제 확인).
  - 작업의 `report = {decisions, intents, checks, unexplained, missing, at}`. `unexplained` = 실제 바꾼 파일(`changedFiles`) 중 의도를 안 적은 것(규칙 코드: 경로가 같거나 그 경로로 끝나면 같은 파일, `\`·`./`·절대 경로 무관, `/`로 끝나면 폴더 전체). 못 받았으면 `missing`에 이유("작업자가 복기를 남기지 않았어요 (한 번 더 물었어요)", "(다시 묻지 못했어요: …)", "(다시 물었지만 작업자가 답하지 않았어요)", "복기 파일을 읽지 못했어요: JSON 오류…"). 다시 하면 지운다.
  - 결과 검토 프롬프트에 합친 작업의 복기(판단·의도·확인할 곳·의도를 안 적은 파일, 없으면 "복기 없음 (이유)")를 넣고, 복기가 실제 변경과 맞는지도 짚게 한다.
  - Gate 2 합치기 커밋 메시지(`merge_message`) 본문에 합친 작업의 판단("작업자가 정한 것 (FIT 복기)")과 확인할 곳을 `- [t1 담당] …` 줄로 남긴다 → `git log`로 되짚기.
  - 실제 확인(2026-12-17, 따로 띄운 서버·임시 저장소, 리더·결과 검토 claude haiku, 작업자 claude haiku·agy hydrogen-low, 서로 다른 파일): 두 작업자 모두 첫 턴에 파일 쓰기 도구로 복기를 남김(다시 안 물음, 미룬 명령 없음) → `report`에 판단·의도·확인할 곳, `unexplained` 없음, `changedFiles`·합친 브랜치·작업자 커밋에 `.fit` 없음 → 결과 검토 답에 "복기와 실제 변경 대조"(의도가 맞음, 적힌 부작용 평가, 빠진 판단) → Gate 2 합치기 커밋 본문에 판단 2개·확인할 곳 4개. 일부러 처음에 안 남기게 한 흐름에서는 FIT가 한 줄 리마인더를 터미널에 넣고 2턴째에 받음(요약은 1턴째 답 그대로). 작업자·결과 검토 모두 `python -c …` 검증이 사람 확인이라 돌려받아 "실행 검증 못 함"을 확인할 곳에 적음(안전장치 정책, 이번 변경과 무관).
- **쓴 토큰** (세션 `usage`를 더함, 위 6-2절): 작업마다 `tasks[].usage` = 지금 세션 + 지난 시도 세션, 흐름 `usage` = 흐름의 모든 세션(리더·계획 검토·작업자·지난 시도·결과 검토). 흐름이 도는 동안 0.3초마다, Gate 2 결정·취소 때 다시 더한다. 목록에서 빠진 세션이 있으면 그 합은 지난 값을 그대로 둔다. 걸린 시간은 따로 두지 않는다: 흐름은 `createdAt` → (끝났으면 `updatedAt`, 아니면 지금), 작업은 그 세션의 `createdAt` → (끝났으면 `lastActivityAt`, 아니면 지금).
- **통합 타임라인** (`GET /api/flows/{id}/timeline`, 도그푸딩 #17, 2026-12-17): 흐름 한 판에서 누가 언제 무엇을 했는지를 시간순 한 줄로 보여 준다. 프로젝트 전체 기록이 아니라 이 흐름(오케스트레이션 워크트리 하나)만이다.
  - 흐름 사건(`events[{at, kind, role, taskId?, sessionId?, summary, isError}]`): FIT가 단계·작업 상태를 바꿀 때 흐름 기록에 남긴다(규칙 코드, 다시 켜도 남음). 바로 앞 사건과 똑같으면 다시 남기지 않는다. 오류(`isError`)는 받지 못한 검토·계획 파일 문제·충돌·실패·Gate 2 충돌·계획 중 꺼짐이다.

    | `kind` | 누가(`role`) | 글 예 |
    |---|---|---|
    | `FLOW_STARTED` | 사람 | `흐름 시작 · <목표 100자>` |
    | `PLAN_READY` / `PLAN_INVALID` | 리더 | `계획 완료 · 작업 2개` / `계획 파일을 읽지 못해 다시 쓰게 함 (1/2) · …` |
    | `PLAN_REVIEWED` | 계획 검토 | `계획 검토 끝 · <답 140자>` / `계획 검토를 받지 못함 · …` |
    | `GATE1_APPROVED` / `GATE1_REVISED` | 사람 | `계획 승인 · 작업 3개 (먼저 끝나야 할 작업을 기다리는 작업 1개)` / `계획 다시 짜게 함 · <의견>` |
    | `TASK_STARTED` | 작업 `role` | `작업 1 시작 · claude claude-haiku-5-5` (기다리던 작업은 `(먼저 끝나야 할 작업이 합쳐짐)`) |
    | `REPORT_ASKED` | FIT | `작업 1 복기를 한 번 더 물음` |
    | `TASK_REPORTED` | 작업 `role` | `작업 1 복기 · 판단 2 · 의도 3 · 확인할 곳 1` / `작업 2 복기 없음 · <이유>` |
    | `TASK_MERGED` / `TASK_CONFLICT` / `TASK_FAILED` | 작업 `role` | `작업 1 합침 · 파일 3개` / `작업 2 충돌 · 합치다 충돌이 났어요: README.md…` / `작업 3 멈춤 · …`·`시작하지 못함 · …`·`합치지 못함 · …` |
    | `ADVICE_ASKED` / `ADVICE_READY` / `ADVICE_UNAVAILABLE` | FIT / 리더 / FIT | `멈춘 작업을 리더에게 물음 · 작업 2` / `작업 2 리더 조언 · 다시 하기 — <note>` / `작업 2 리더 조언 못 받음 · <이유>` |
    | `TASK_RETRIED` / `TASK_SKIPPED` | 사람 | `작업 2 다시 시킴 · agy · 리더 조언대로 · 할 일 고침` / `작업 1 뺌 · 같이 뺀 작업: 작업 3` |
    | `WORK_FINISHED` | FIT | `작업 끝 · 합침 2개 · 뺌 1개` |
    | `RESULT_REVIEWED` | 결과 검토 | `결과 검토 끝 · <답 140자>` / `결과 검토를 받지 못함 · …` |
    | `GATE2_MERGED` / `GATE2_CONFLICT` / `GATE2_DISCARDED` | 사람 | `main에 합침 · 파일 4개` / `main에 합치다 충돌 (되돌려 둠) · a.txt` / `결과를 버림` |
    | `FLOW_CANCELLED` | 사람 | `흐름 종료 · 작업 중에서` |
    | `FIT_RESTARTED` | FIT | `FIT를 다시 켬 · 결과 검토 중 → 합칠지 결정 차례`, 작업 중이면 `… 작업 중이던 흐름을 이어 감 …` |

    `sessionId`는 그 일을 한(또는 그 일로 띄운) 세션: 작업 사건은 그 작업의 그때 세션, `TASK_RETRIED`는 새로 띄운 세션, 조언은 리더 세션.
  - 타임라인 한 줄(`TimelineEntry`): `{at, source, kind, role, taskId, sessionId, summary, isError}`. `source`가 `FLOW`면 위 흐름 사건, `SESSION`이면 흐름에 참여한 세션(리더·계획 검토·작업자·지난 시도·결과 검토, 다시 짠 계획의 이전 검토 세션 포함)의 기록 중 핵심만: `ToolBlocked`·`ToolDeferred`·`NeedsUserInput`·`TurnCompleted`·`TurnFailed`·`AdapterError`, 그리고 잘 안 된 `ToolExecuted`(`isError`, 실패·테스트 실패·중단됨)(`TIMELINE_SESSION_EVENTS`). 세션 기록의 `kind`는 그 `eventType`, `summary`는 세션 기록 한 줄(6-2절) 그대로이고, 세션의 역할(`role`·`taskId`)을 붙인다 — 미룬 명령과 같은 규칙(`FlowSnapshot::role_of`, 지난 시도의 세션은 그 작업으로). 시각순으로 정렬하고, 같은 시각이면 흐름 사건이 먼저다.
  - 흐름 사건을 남기기 전에 시작한 옛 흐름은 시작 시각(`createdAt`)으로 `FLOW_STARTED`만 만들어 넣고, 나머지는 세션 기록으로 채운다. 목록에서 지운 세션의 기록은 빠진다. 없는 흐름 404.
  - 흐름 응답(`GET /api/flows`)에도 `events`가 그대로 들어 있지만 화면은 타임라인 API를 쓰면 된다(세션 기록까지 합친 것).
- 처음 시작하는 작업자·리더·계획 검토는 흐름 시작 때의 커밋(`baseRef`)에서, 기다리던 작업·다시 하는 작업·결과 검토는 지금 오케스트레이션 브랜치에서 작업 폴더를 만든다.
- 흐름 기록(`FlowSnapshot` 그대로)은 바뀔 때마다 `%LOCALAPPDATA%\FIT\flows\<흐름ID>.json`에 남긴다(임시 파일에 쓴 뒤 이름 바꾸기). 다시 켜면 읽어 들인다(`FlowManager::restore`): Gate 1·Gate 2·끝난 흐름은 그대로, 계획 검토 중 → Gate 1, 결과 검토 중 → Gate 2(검토는 "FIT가 꺼져서 받지 못했습니다"), 계획 중 → 종료(세션은 이미 꺼졌으니 건드리지 않음). **작업 중이던 흐름은 살린다**: 합친 작업은 그대로, 턴이 끝나 있던 작업은 다시 지켜보며 합치고, FIT와 함께 꺼진 작업자의 작업은 `FAILED`("취소됨 — FIT가 꺼지면서 …") → 사람이 다시 하기·빼기. `WAITING` 작업은 그대로 기다린다. 작업마다 상태·ID가 없던 옛 기록은 ID를 붙이고, 작업 단계를 지났으면 `MERGED`로 읽는다. 옛 `MERGING`(한꺼번에 합치던 단계)은 충돌로 멈춘 것만 그대로, 나머지는 종료. 다시 켠 뒤 Gate 1에서 의견 보내 다시는 리더 터미널이 닫혀 있어 거절한다(그 세션을 이어 가기로 연 뒤 다시).

## 6-4. Antigravity 터미널 세션 (`agy-terminal`)

```
세션 시작 ─▶ worktree 만들기 ─▶ <worktree>/.agents/hooks.json 에 FIT hook 묶음 "fit" 쓰기
          ─▶ 진짜 터미널에서 `agy --model <모델> -i <프롬프트>` (이어 가기: `agy --continue`)
agy hook (모두 `fit.exe agy-hook <작업 폴더> <주소> <토큰>`, stdin = agy hook 입력)
   SessionStart ─▶ 프로젝트 기억 카드 요약을 injectSteps로 (6-7절)
   PreToolUse(fit memory propose 한 줄) ─▶ hook이 제안을 대신 보내고 명령은 결과만 보여 주게 overwrite (6-7절, sandbox가 localhost를 막아서)
   PreInvocation(0번째) ─▶ 턴 시작
   PreToolUse ─▶ guard::decide(세션 권한 모드) ─▶ allow / deny(+FIT에 차단 기록) / force_ask(+FIT에 확인 필요)
                                   (FIT_NO_WAIT=1인 작업자·검토 담당: force_ask 대신 deny + FIT에 미룬 명령)
   PostToolUse ─▶ 도구 기록 (실패면 claude의 PostToolUseFailure 모양으로 바꿔 실패 기록)
   Stop(fullyIdle) ─▶ 턴 끝 (transcript_full.jsonl 마지막 PLANNER_RESPONSE = 최종 답)
```

- agy 도구 실패(실측): agy는 실패해도 `PostToolUse` 하나만 보낸다. `error`가 비어 있지 않거나, 명령이면 `result`가 `Command exited with code N.`(N≠0)로 시작하면 실패로 본다 → "명령 — 실패: Exit code 1".
- agy 실제 확인(2026-12-16, `gemini-4-hydrogen-low`, 사용자 agy 설정 = Auto mode): 안전장치 사람 확인 → `확인 필요` → 터미널 "1. Yes" → `작업 중` → `안 읽음` / FIT가 허락한 명령(`npm test`)은 agy도 따로 묻지 않음 / 생각 중 Esc → agy가 멈추고("Interrupted") 대화 기록엔 아무것도 안 남음 → FIT는 Esc 키로 0.1초 뒤 `안 읽음`. agy의 다른 권한 모드(매번 묻기 등)는 안 돌려 봄.

- agy 도구 → Claude 모양: `CommandLine`이 있으면 Bash(`Cwd`가 있으면 `tool_input.cwd`로), 경로 인자가 있으면 이름에 write/edit/replace/delete/move/create가 들어가면 Write, 아니면 Read.
- hook 파일은 `worktree::FIT_SESSION_FILES`로 변경 보기·커밋·작업 상태에서 뺀다. 이 파일이 로컬 무시 목록에 있으면 git이 `:(exclude)` 경로 조건을 "무시된 파일을 지정했다"며 거절해서, 그때는 조건 없이 다시 더한다(`worktree::add_all`, 무시된 파일은 어차피 안 더해짐). 전에는 agy 워크트리 세션의 커밋·변경 보기가 이것 때문에 실패했다(2026-12-16 오케스트레이션 합치기에서 발견).
- agy는 hook이 **실패하면 그냥 진행**한다 — 명령 줄 따옴표가 깨지지 않게 주의(바깥은 agy가 감싼다).
- 신뢰 안 한 폴더에서는 시작 때 작업 폴더 hook을 읽지 않는다(신뢰는 하위 폴더로 안 이어짐) → FIT가 띄우기 전에 작업 폴더를 agy `trustedWorkspaces`에 넣고, 지워진 FIT 작업 폴더 항목은 그때 뺀다(`trust_agy_workspace`).

## 6-5. ACP 세션 (`agy-acp`, `control::adapter::acp`) — 목록에서 뺌, 코드만 남김

```
세션 시작 ─▶ worktree 만들기 ─▶ `agy acp` 띄우기 (표준 입출력 = JSON-RPC, 한 줄에 메시지 하나)
   initialize → session/new {cwd: worktree} → session/set_config_option (model, thought_level)
   session/prompt ─▶ (에이전트) session/update: 답 조각·도구 사용 ─▶ 세션 기록
                  └▶ (에이전트) session/request_permission ─▶ FIT 안전장치가 답
                        명령: guard::classify_command_in(작업 폴더, 프로젝트 허락 명령) → 자동 허락 / 막음 / 사람 확인(확인 필요로 멈춤 → /permission)
                        파일: 작업 폴더 밖·비밀 파일이면 막음
   응답 stopReason=end_turn ─▶ TurnCompleted(안 읽음). 프로세스는 살아 있음 → /message로 다음 턴
취소 ─▶ session/cancel + 프로세스(하위 포함) 종료
```

- 묻지 않고 쓴 파일(agy 신뢰 폴더 안)이 작업 폴더·임시 폴더·`~/.gemini` 밖이거나 비밀 파일이면 `session/cancel`로 턴을 멈추고 `NeedsUserInput`(확인 필요)으로 알린다. 멈춘 턴은 안 읽음으로 바꾸지 않는다.
- 일하는 중이거나 허락을 기다리는 중에는 새 메시지를 받지 않는다(400).

## 6-6. 관제실 화면 구성 (`ui/index.html`)

원칙: **사람이 필요한 것만 눈에 띄게.** 주황색은 `내 차례`(확인 필요)에만 쓰고, 나머지는 회색 톤으로 둔다.

| 영역 | 보여 주는 것 | 쓰는 API |
| --- | --- | --- |
| 사이드바 | 맨 위 메뉴는 `홈` 하나(새 세션 단추는 없음 — 프로젝트를 누르면 맡기기 카드로), 프로젝트 나무 2단 — **프로젝트 › 브랜치 › 세션**: 프로젝트 폴더의 지금 브랜치(`main`, 원본 세션들. git이 아닌 폴더면 `이 폴더`) → **이름 붙인 워크트리**(세션이 없어도 보임, 그 안의 세션들) → 옛 세션 전용 워크트리(`fit/<세션ID>`) → 오케스트레이션(`fit/flow-… · 오케스트레이션`, 흐름 한 줄. 흐름이 띄운 세션은 흐름 화면에서) 순. 지금 브랜치·이름 붙인 워크트리 줄을 누르면 그 프로젝트를 고르고 맡기기 카드 위치가 그 브랜치로 바뀐다. 오른쪽 클릭: 여기서 새 세션 · 폴더 경로/브랜치 이름 복사 · (FIT가 만든 워크트리면) `정리하기 — 브랜치는 남김` / `정리하고 브랜치도 지우기`(확인 창, 거절되면 서버 문구를 알림으로). 프로젝트 줄 `+`(마우스를 올리면)와 프로젝트 메뉴의 `새 워크트리` = 만들기 창(브랜치 이름 필수, 시작점 = 비우면 지금 브랜치, 이미 있는 브랜치면 그 브랜치를 엶). 브랜치 줄 옆 글자는 오케스트레이션만, 프로젝트 줄에 `기본` 꼬리표는 없다(기본 프로젝트는 여전히 목록에서 뺄 수 없음). 끝난 세션과 끝난 흐름은 프로젝트 맨 아래 `지난 세션`으로 접힘(최근 것부터). **세션 줄은 한 줄**(약 26px): `[상태] [에이전트 아이콘] 제목 … 시간` — 상태 아이콘은 작업 중(돌아감)·내 차례(주황, 제목도 주황)·실패(빨강)·안 읽음(흰 점, 굵은 제목)·완료(체크)·종료(네모). 자세한 상태("답 완료 · 다음 지시 기다림" 등)는 마우스를 올리면 나온다. **프로젝트는 여기서만 고른다**: 프로젝트 줄을 누르면 그 프로젝트가 골라지고 바로 맡기기 카드로 간다. 접기·펼치기는 왼쪽 화살표(키보드 ←/→). 줄을 오른쪽 클릭하면 FIT 메뉴 — 세션: 열기·변경 사항·기록·읽음·이어 가기·폴더 경로/브랜치 복사·남기기·버리기(워크트리만)·종료·목록에서 빼기, 프로젝트: 새 세션·새 흐름·접기·경로 복사·목록에서 빼기. `홈` 숫자는 고른 프로젝트의 내 차례(맨 아래 상태 막대는 전체) | `/api/sessions`, `/ws/sessions`, `/api/flows` |
| 홈 | **고른 프로젝트의 공간**: 맨 위 `프로젝트 이름 · 경로`, 그 프로젝트의 세션·흐름·워크트리만 센다. "세션 N개 중 M건이 내 차례" 요약, 결정할 것(확인 필요 + 최근 실패) 카드. 그 아래 **세션 카드**(사이드바는 길 찾기, 홈은 상황 파악): 묶음 `내 차례 · 작업 중 · 답 완료 · 꺼짐·지난 것`(마지막 묶음은 접어 둠, 결정할 것에 올라간 세션은 뺌). 카드 한 장 = `[상태] 제목 · 프로젝트 · 브랜치(원본/워크트리)` / `에이전트 · 모델 · N턴 · 시간` / 마지막 답 앞 2줄(확인 필요·실패면 이유, 작업 중이면 마지막 기록) / 같은 원본 경고 / `바뀐 파일 N개 (+줄 −줄)`(답을 끝낸 세션만, 화면에 보일 때 한 번 읽고 세션 id + updatedAt로 기억, 동시에 둘까지, 못 읽으면 숨김) / 할 일 `이어서 시키기`·`결과 보기`·`정리하기`(원본 세션은 `목록에서 빼기`만). 오른쪽은 돌고 있는 오케스트레이션과 세션 기록 없이 워크트리만 남은 `정리할 워크트리`(둘 다 없으면 왼쪽을 넓게) | 위 + `/api/worktrees`, `/api/worktrees/{id}/diff` |
| 세션 화면 | **터미널 중심**: 헤더(에이전트·[로고] 모델·`⎇ 브랜치` — git이 아닌 폴더면 `이 폴더`, `변경 사항`·`기록` 옆 칸 단추, 이어 가기·남기기·버리기·읽음·종료·목록에서 빼기 — 원본 세션은 남기기·버리기 없음)와 확인 필요·실패·종료 이유 줄, 같은 원본 경고(`SharedOriginal`, 노란 줄) 아래는 전부 터미널. 원본 세션의 `변경 사항`은 시작 커밋 이후 그 폴더에서 바뀐 것이라 "사람이 고친 것도 섞여 있어요" 안내를 붙인다. `변경 사항`(파일 목록 위, diff 아래 — 옆 칸이 넓으면 나란히)·`기록`(맨 위 `마지막 답`)은 오른쪽 옆 칸에 열고 닫는다. 옆 칸 왼쪽 끝을 끌면 너비가 바뀌고(이 PC에 기억, 두 번 누르면 원래대로) 터미널은 남은 폭에 맞춘다. 터미널이 없는 세션은 가운데에 기록. FIT를 다시 켜서 터미널이 없으면 터미널에 "닫혔어요" 안내 | `/api/worktrees/{id}/diff`, `/ws/terminals/{id}`, `/api/sessions/{id}/read·cancel·resume·preferences`, `DELETE /api/sessions/{id}` |
| (워크트리) | 따로 화면 없음: 세션의 워크트리는 세션 화면 위 단추·오른쪽 클릭 메뉴·홈 세션 줄의 `정리하기`에서, 세션 기록 없이 남은 워크트리는 홈 `정리할 워크트리`(줄을 누르면 변경 보기, `정리하기` = 남기기·버리기)에서 정리. 화면에서는 "작업 폴더" 대신 "워크트리"로 부른다 | `/api/worktrees/*` |
| 맡기기 카드 (홈 위쪽) | 입력칸 + 아래 한 줄. 맨 앞 드롭다운 `단일 세션` / `오케스트레이션`(흐름을 쓸 수 있는 서버의 git 프로젝트에서만 — git이 아닌 폴더면 비활성, 마우스 설명 "git 저장소에서만 돼요"), 안내 문구에 프로젝트 이름("fit에 맡길 일을 적어 주세요"). 단일 세션: 에이전트·모델·위치 **지금 브랜치 이름(`main`, 기본) / 이름 붙인 워크트리들 / `+ 새 워크트리`(만들기 창)**(git 프로젝트의 터미널 세션만, 분리된 HEAD면 `지금 커밋`, git이 아니면 숨김. 워크트리를 고르면 새 세션 요청에 `worktree: <브랜치>`, 같은 워크트리에서 세션 여러 개가 같이 일한다. 세션 전용 `fit/sess-…` 워크트리를 고르는 칸은 뺐음 — 오케스트레이션은 서버가 계속 씀. 체험 하네스가 있으면 체험 예시). 세션 이름은 맡긴 일로, 자율성·알림은 서버 기본값(세부 설정 칸은 뺐음). 오케스트레이션: 역할을 한 줄로 요약("계획 Claude Code · 작업 Claude Code · 검토 없음"), 누르면 역할 4칸(계획 담당·계획 검토·작업자 기본값·결과 검토)이 펼쳐진다. 검토는 "없음"(건너뜀). 쓰던 글은 방식을 바꿔도 남는다. **`Enter` = 시작, `Shift+Enter` = 줄바꿈**(한글 조합 중 Enter는 시작 아님) | `POST /api/sessions`, `POST /api/flows`, `GET /api/flows/defaults` |
| (흐름 목록) | 따로 화면 없음 (화면 이름은 `오케스트레이션`): 돌고 있는 것은 프로젝트 맨 위 한 줄, 끝난 것은 `지난 세션` 안, 내 차례(계획 승인·합칠지 결정)는 홈 `결정할 것`과 프로젝트 줄 숫자 | `GET /api/flows` (3초마다) |
| 흐름 화면 | 단계 줄(원 = 에이전트, 네모 = 사람이 정하는 단계), 단계별 본문: 계획 중(역할 세션) · 계획 승인(작업 고치기·작업마다 AI·같은 파일 경고·검토 의견·의견 보내 다시 짜기) · 작업 중(작업자 카드) · 합칠지 결정(작업별 요약·결과 검토·합친 브랜치·전체 변경) · 끝남. 아래 결정 막대, 흐름 멈추기 | `POST /api/flows/{id}/gate1·gate2·cancel`, `GET /api/flows/{id}/diff` |

- 세션 화면은 터미널과 옆 칸을 따로, 다시 그릴 필요가 있을 때만 다시 그린다. 그래서 다른 세션 소식이 오거나 옆 칸을 여닫아도 터미널 연결이 그대로고, diff·기록의 스크롤 위치가 유지된다.
- 변경 사항 옆 칸은 열 때마다 diff를 다시 불러오고, 작업 폴더 상태(변경 여부·커밋 수·합쳐짐·실행 중)가 바뀌어도 다시 불러온다.
- 확인 창(종료·버리기)과 알림은 브라우저 기본 `confirm`/`alert` 대신 화면 안의 창을 쓴다. `Esc`는 "그만두기"다.
- 브라우저 기본 오른쪽 클릭 메뉴(뒤로·새로 고침·인쇄…)는 막는다. 입력칸·터미널·고른 글자 위에서는 복사·붙여넣기 때문에 그대로 둔다.
- **종료**(세션 화면·결정 카드)는 터미널(그 안의 CLI)만 끈다. 일하는 중이었으면 `종료됨`, 답을 끝내고 기다리던 중이면 상태는 그대로. 세션 줄·결과·작업 폴더·브랜치는 남고, 터미널 세션은 `이어 가기`로 다시 연다. 줄을 지우려면 `목록에서 빼기`, 작업 폴더까지 지우려면 `버리기`. 흐름은 `흐름 종료`

## 6-7. 공용 기억: 기억 카드 · 통합 검색 · 에이전트 제안 (M4, [ADR-0007](adr/0007-shared-memory.md), [ADR-0008](adr/0008-memory-proposals.md))

```
사람 ─▶ 기억 카드 쓰기 (화면·API) ─▶ <FIT 데이터>\memory\<프로젝트ID>\<카드ID>.md
세션 시작 ─▶ CLI의 SessionStart hook ─▶ fit memory context ─▶ 카드 요약 목록(3,000자 안) + 제안 방법을 한 번 넣음
에이전트 ─▶ 필요하면 "<fit.exe>" memory read <카드ID> / memory search <말> (안전장치 자동 허락)
에이전트 ─▶ "<fit.exe>" memory propose --title … ─▶ 세션 hook 주소 /memory ─▶ …\<프로젝트ID>\proposals\<제안ID>.md
사람 ─▶ 제안을 남기기(카드가 됨) · 거절(지움) · 나중에(보류)
사람 ─▶ 통합 검색 /api/search ─▶ 카드·FIT 세션 기록·프로젝트 기록 (BM25 관련도 순)
```

**기억 카드** (`control::memory`) — 카드는 사람만 쓴다. 에이전트는 제안만 하고, 사람이 남기기를 눌러야 카드가 된다 (아래 "에이전트 제안")
- 파일 하나 = 카드 하나. 머리말(`---` 사이)에 `title`·`summary`·`tags`·`updated`, 그 아래 본문. 값은 JSON 글자 모양(`"…"`, `[…]`)으로 쓰고, 사람이 따옴표 없이 고쳐 써도(`title: 배포 메모`, `tags: [a, b]`) 읽는다. 머리말 없는 `.md`도 첫 `# 제목` 줄을 제목으로 읽는다. 카드 ID = 파일 이름(영문·숫자·`-`·`_`), FIT가 만들면 `m-` + 16진수 8자리.
- 저장 전 규칙(`validate`, 400): 제목 필수·한 줄·100자, 요약 300자, 본문 8,000자, 태그 10개(각 30자, 쉼표·대괄호 안 됨). 비밀값 모양(`sk-…`, `ghp_…`·`github_pat_…`, `AKIA…`, `AIza…`, `xox?-…`, `-----BEGIN … PRIVATE KEY-----`)이 제목·요약·태그·본문 어디든 있으면 거절하고, 이유에는 종류만 적는다(값은 되풀이하지 않음).
- API (모두 없는 프로젝트는 404, 바꾸는 요청은 다른 출처(Origin)면 403)
  - `GET /api/projects/{id}/memory` → `{ cards: [{ id, title, summary, tags, updatedAt }] }` (최근에 고친 것부터, 본문 뺌)
  - `GET /api/projects/{id}/memory/{card}` → 위 + `body`. 없으면 404.
  - `POST /api/projects/{id}/memory` `{ title, summary?, tags?, body? }` → 201 + 카드. `PUT …/memory/{card}` 같은 본문으로 통째로 바꿈 → 200. `DELETE …/memory/{card}` → 204.
- 프로젝트를 목록에서 빼도 카드 파일은 남긴다(사람이 쓴 것). 검색에서만 빠진다.

**세션 시작 때 넣기** — 요약 목록만, 새 대화가 시작될 때 한 번 (매 지시마다 넣지 않아 프롬프트 캐시를 깨지 않는다)
- 글(`context_text`): `[FIT 프로젝트 기억 — 프로젝트 "fit", 카드 N개]` + 안내 한 줄 + `- <카드ID>: <제목> — <요약> [태그]`(최근에 고친 것부터) + 원문 읽기·찾기 명령(`"<fit.exe 경로, / 구분>" memory read <카드ID> --project <ID>`) + 제안 안내(다음 세션도 알아야 할 규칙·함정·결정만, 이번 작업에만 해당하는 것·비밀값은 빼고) + `memory propose` 명령 모양. 3,000자를 넘는 카드는 빼고 "카드 N개 더 있어요"만. 본문은 넣지 않는다. 카드가 없어도 "카드 0개" 머리줄과 제안 안내는 넣는다(약 300자, 읽기·찾기 명령은 뺌).
- 통로 (터미널 어댑터가 세션의 프로젝트 ID를 hook에 넘긴다. 프로젝트를 안 고른 세션은 목록의 첫 프로젝트)
  - claude: `--settings`의 `SessionStart`(matcher `startup|clear|compact` — 이어 가기는 이미 대화에 들어 있어 뺌) → `fit memory context --project <ID>` → `hookSpecificOutput.additionalContext`.
  - codex: `-c hooks.SessionStart=…` → 같은 명령·같은 답. **실제 codex로는 확인 안 함**(사용자가 안 씀).
  - agy: `.agents/hooks.json`의 `SessionStart` → `fit agy-hook`이 환경값 `FIT_PROJECT`로 → `{ injectSteps: [{ systemMessage: { systemMessage } }] }`.
  - hook 답 JSON은 한글을 `\uXXXX`로 적어 ASCII만 쓴다(읽는 쪽 글자 인코딩과 상관없게). 무엇이 잘못돼도 답 없이 정상 종료(CLI 시작을 막지 않음).

**`fit memory` 명령** (`read`·`search`는 읽기만, 에이전트·사람 둘 다. `propose`는 FIT 세션 안에서만)
- `fit memory read <카드ID> [--project <ID>]` → `# 제목` / 카드·프로젝트·고친 때 / 태그 / 요약 / 본문.
- `fit memory search <말…> [--project <ID>]` → 그 프로젝트 카드만, 관련도 순 10개(`- <ID>: <제목> — <글 조각>`).
- `--project`가 없으면 지금 폴더로 찾는다(`projects::project_of_folder`): FIT 작업 폴더(`<FIT 데이터>\worktrees\<프로젝트ID>\…`)면 그 프로젝트, 프로젝트 폴더 안이면 그 프로젝트(`projects.json`에 적힌 순서로 ID를 다시 붙여 찾음). 못 찾으면 `--project`를 붙이라고 한다(종료 코드 1).
- FIT 데이터 폴더는 `%LOCALAPPDATA%\FIT`(CLI가 FIT에서 물려받은 환경값).

**에이전트 제안** (4-3, [ADR-0008](adr/0008-memory-proposals.md))
- `fit memory propose --title <제목> [--summary <요약>] [--tags <a,b>] [--body <본문>]` — 글은 인자로만 받는다(Windows 명령줄은 UTF-16이라 한글이 그대로 온다. PowerShell 5.1 파이프는 한글이 깨져서 안 씀). 프로젝트는 고르지 않는다(`--project`는 무시).
- 보내는 곳: FIT가 터미널 세션마다 넣는 환경값 `FIT_HOOK_URL`(`http://127.0.0.1:<포트>/api/hooks/<세션ID>`)·`FIT_HOOK_TOKEN` → `POST <FIT_HOOK_URL>/memory`(헤더 `x-fit-hook-token`). 이 환경값은 원래 agy hook용이었고 이제 claude·codex 세션에도 넣는다. 환경값이 없으면(사람이 자기 셸에서 실행) "FIT가 띄운 세션 안에서만…" 안내 후 종료 코드 1.
- 서버(`propose_card`): 브라우저 출처가 붙은 요청 403, 등록 안 된 세션 404, 토큰이 틀리면 403. 프로젝트는 **그 세션의 프로젝트**로 정한다(몸에 다른 프로젝트를 적어도 무시). 받으면 201 `{ id, projectId, message }`, 세션 기록에 `MemoryProposed` 줄(`기억 카드 제안: <제목> (<제안ID>)`)을 남긴다 — 상태는 그대로, 화면은 이 세션 소식으로 제안이 생긴 걸 안다(WebSocket 모양은 그대로).
- 규칙(`MemoryStore::propose`, 400 + 에이전트가 읽는 이유): 카드와 같은 길이·비밀값 검사 + 같은 제목(빈칸·대소문자 무시)의 카드나 제안이 있으면 거절(그 ID를 알려 줌) + 세션 하나가 쌓아 둔 제안 5개, 프로젝트에 쌓인 제안(보류 포함) 20개까지.
- 저장: `<FIT 데이터>\memory\<프로젝트ID>\proposals\p-xxxxxxxx.md` — 카드와 같은 모양 + 머리말 `status`(`PENDING`/`DEFERRED`)·`session`·`agent`(어댑터 ID)·`proposed`. 카드 목록·검색·시작 요약은 이 폴더를 읽지 않는다 → **남기기 전에는 다른 세션에 퍼지지 않는다**.
- 사람 API (없는 프로젝트 404, 다른 출처 403)
  - `GET /api/projects/{id}/memory/proposals` → `{ proposals: [{ id, title, summary, tags, body, status, sessionId, agent, proposedAt }] }` (최근 것부터, 보류 포함)
  - `POST …/memory/proposals/{제안ID}/keep` (몸은 비우거나 `{ title, summary?, tags?, body? }` — 사람이 고친 내용) → 201 + 새 카드(`m-…`), 제안 파일은 지움. 고친 내용이 규칙에 걸리면 400이고 제안은 그대로.
  - `POST …/refuse` → 204, 지움(이력 안 남김). `POST …/defer` → 200 + 제안(`status: DEFERRED`). 그 밖의 동작은 404.
- 안전장치: 진짜 `fit.exe`의 `memory propose`도 자동 허락(저장소를 바꾸지 않고 사람이 카드에서 승인하므로). 인자 글에 비밀 파일 이름처럼 보이는 낱말(`server.key`, `config/.env.local` 등)이 따로 있으면 평소처럼 막힌다.
- **agy는 터미널 sandbox가 localhost를 막는다**(agy 문서: sandbox가 loopback HTTP를 막음. 실제로 `connection timed out`). `BypassSandbox`로 sandbox 밖에서 돌리면 agy가 자기 화면에서 사람에게 따로 묻고 FIT는 그걸 몰라 `작업 중`에 머문다(실제 확인) → 쓰지 않는다. 대신 sandbox 밖에서 도는 `fit agy-hook`(PreToolUse)이 명령 전체가 진짜 `fit.exe`의 `memory propose` 한 줄뿐일 때(`guard::fit_memory_propose_args`) 제안을 **대신 보내고**, `overwrite`로 명령을 `"<fit.exe>" memory propose --reply <16진수>`로 바꾼다. 바뀐 명령은 sandbox 안에서 FIT가 돌려준 결과(종료 코드·글, JSON→UTF-8→16진수)를 그대로 보여 주기만 한다. agy는 "hook이 인자를 바꿨다"는 알림과 함께 결과를 받는다.

**통합 검색** (`control::search`, `GET /api/search?q=…&project=…&kind=CARD,SESSION,JOURNAL&limit=20`)
- → `{ results: [{ kind, id, projectId, title, snippet, at, score }], terms: [검색어…] }`. `score`는 클수록 관련이 깊다. `terms`는 화면이 글 조각에서 검색어를 표시할 때 쓴다. 검색어가 없으면 400, 모르는 종류면 400.
- 찾는 대상: 카드(제목 / 요약·태그·본문), FIT 세션 기록(제목 / 지시·최종 답·확인 필요 사유·로그 요약 — 목록에 있는 세션 전부), 프로젝트 기록(`<종류>: <세션 제목>` / 글, `id`는 그 일이 있었던 세션). 터미널 출력·CLI 대화 원문은 찾지 않는다.
- SQLite FTS5(`trigram`), `bm25(제목 10 : 본문 1)`. 검색어는 공백으로 나눠 **모두** 들어 있어야 한다. 세 글자 이상은 FTS5로(조사가 붙어도: "로그인" → "로그인을"), 두 글자 이하는 `LIKE`로(`%`·`_`는 글자 그대로). 두 글자 이하만 있으면 제목(10)·본문(1)에 든 검색어 수로 줄 세운다. 같으면 최근 것부터. 대소문자는 가리지 않는다.
- **색인은 메모리에만** 두고, 검색할 때마다 고른 종류의 원본을 다시 읽어 **바뀐 것만** 다시 넣고 사라진 것은 뺀다(`SearchIndex::sync`, 내용 해시 비교). 색인 파일이 없어 원본과 어긋날 일이 없고, 사람이 카드 파일을 직접 고쳐도 다음 검색에 반영된다.
- 실제 확인 — 에이전트 제안(2026-12-16, 따로 띄운 서버·임시 저장소): claude haiku가 README 규칙을 `& "…/fit.exe" memory propose …`(claude의 PowerShell 도구)로 제안 → 사람 확인 없이 들어옴(한글 그대로, 세션 기록 `MemoryProposed`, `agent: claude-terminal`). API로 남기기 → 카드 `m-…`. 다음 agy hydrogen-low 세션이 시작 요약으로 그 카드 ID·제목을 답하고, 다른 규칙을 제안 → 처음엔 sandbox 때문에 `connection timed out` → hook이 대신 보내게 고친 뒤 사람 확인 없이 `제안했어요 (p-…)`를 답함.
- 실제 확인(2026-12-16, 따로 띄운 서버·임시 저장소, 카드 본문에만 "확인 단어"): claude haiku는 시작 때 넣은 요약으로 카드 제목·ID를 알고 `"…/fit.exe" memory read m-… --project memrepo`를 스스로 돌려 본문의 단어를 답함 — 안전장치 사람 확인 없음. agy hydrogen-low도 같음(PowerShell `& "…/fit.exe" memory read …`, 한글 안 깨짐). 원본 폴더에서 `fit memory search 마이그레이션`이 `--project` 없이 그 프로젝트 카드를 찾음. `/api/search?q=노을`(두 글자)이 세션 2개 + 카드 1개.

## 7. 설정 (`fit.toml`)

- `[server]` 주소·포트 (기본 `127.0.0.1:8080`, 외부 노출 없음)
- `[workspace]` 작업 폴더, 로그 폴더
- `[cli.claude|agy|codex]` 실행 파일, 모델 목록, 기본 모델, 타임아웃(초)
- `[terminal]` `worktree_dir`: 세션별 worktree를 만들 폴더 (저장소 밖). 비우면(기본) FIT 데이터 폴더 `%LOCALAPPDATA%\FIT\worktrees\<저장소 이름>`. 이 절을 지우면 터미널 세션 어댑터를 만들지 않는다. 워크스페이스가 git 저장소가 아니면 경고만 남기고 터미널 세션 없이 시작한다.
- 찾는 순서: `--config <경로>` → 현재 폴더의 `fit.toml` → 실행 파일 폴더부터 위로 올라가며 `fit.toml` (`target\release\fit.exe`를 바로 실행해도 저장소 루트 설정을 찾는다) → 바이너리에 내장된 기본값. `--port <포트>`로 포트만 바꿀 수 있다.
- 설정 안의 상대 경로(`root`, `log_dir`, `worktree_dir`)는 **설정 파일이 있는 폴더 기준**이다.

## 8. 하네스 구성을 바꾸고 싶을 때 손대는 곳

| 하고 싶은 것 | 확장 지점 |
| --- | --- |
| 에이전트가 쓸 도구 추가 | `Tool` 트레이트 구현 → `ToolRegistry`에 등록 |
| 정책(차단·안내·완료 조건) 추가 | `Hook` 트레이트 구현 → 4개 시점(`SessionStart`·`PreToolUse`·`PostToolUse`·`Stop`) 중 하나에 연결 |
| 새 에이전트·CLI 연결 | `AgentAdapter` 트레이트 구현 → `config.rs`의 어댑터 목록에 추가 |
| 모델 연결 방식 교체 (API 직접 호출 등) | `LlmClient` 트레이트 구현 |
| 이벤트를 다른 곳에도 남기기 | `AgentEventListener` 구현 |

## 9. 코드 지도

```
src/
  main.rs                 실행 파일 (설정 읽기 → 어댑터 조립 → 서버 시작 → 창 열기)
  desktop.rs              FIT 창 (tao + wry), 창·작업 표시줄 아이콘, 트레이 상주(닫으면 숨김·트레이 메뉴 완전 종료)
  brand.rs                FIT 마크(주황 동그라미 + ƒ)를 아이콘 픽셀로 그림
  instance.rs             데이터 폴더마다 FIT 하나만 (두 번째 실행은 먼저 뜬 FIT 창을 보여 주고 끝남)
  harness/                아래층 하네스
    agent_loop.rs         턴 루프 (4절)
    event.rs  llm.rs      이벤트 / LLM 요청·응답 모양
    tool/                 Tool, ToolRegistry, 경로 가드, 로컬 도구 4종
    hook/                 Hook, HookRunner, 보안 훅
    cli/                  CLI 실행기, stream-json 파서, CliLlmClient
    process.rs            프로세스 트리 종료 (Job Object)
    log.rs                JSONL 이벤트 로그
  control/                위층 관제실
    session_manager.rs    세션 SSOT (2절)
    session_store.rs      세션 기록 저장·불러오기, 안전장치가 읽는 세션 권한 모드 (6-2절)
    state_machine.rs      상태 규칙 (3절)
    adapter/              fit-demo, CLI 어댑터
    config.rs             fit.toml → 어댑터 목록
    web.rs                REST + WebSocket + 내장 UI
    worktree.rs           세션별 Git Worktree (6-1절)
    worktree_service.rs   작업 폴더 목록·남기기·버리기·자동 정리 (6-1절)
    hooks.rs              CLI hook으로 터미널 세션 상태 읽기, 대화 기록에서 토큰·마지막 활동 세기 (6-2절)
    guard.rs              안전장치: 도구 쓰기 직전 규칙 검사, 자동 허락·막음·사람 확인 나누기, 프로젝트 허락 명령 검사·맞추기, 세션 권한 모드와 대신 승인이 묻는 명령, 기다리지 않는 세션의 돌려보내기 글 (6-2절)
    rollback.rs           지시 되돌리기: 지시마다 폴더 모습을 git tree로 찍고 파일만 되돌림 (6-2절)
    journal.rs            프로젝트 기록: 막힘·멈춤·실패·되돌리기를 프로젝트마다 모음 (6-2절)
    memory.rs             기억 카드(마크다운 파일)·에이전트 제안·세션 시작 때 넣는 글·`fit memory` 명령 (6-7절)
    search.rs             통합 검색: SQLite FTS5 trigram + BM25, 메모리 색인을 원본과 맞춤 (6-7절)
    flow.rs               멀티 에이전트 흐름: 계획→검토→Gate 1→작업자(앞 작업 기다리기, 끝나는 대로 합치기, 멈춘 작업만 다시·빼기, 사람을 기다리지 않고 미룬 명령 모으기, 멈추면 리더 조언, 작업 뒤 복기)→검토→Gate 2, 흐름 사건·통합 타임라인 (6-3절)
    projects.rs           프로젝트(세션을 띄울 저장소) 목록, 프로젝트별 허락 명령 저장·찾기 (6-1절, 6-2절)
    terminal.rs           PTY 터미널 · 터미널 보관소 (6-2절)
    adapter/terminal.rs   터미널 세션 어댑터 (claude-terminal)
ui/index.html             웹 관제실 화면 (바이너리에 내장)
ui/vendor/                xterm.js 6.0.0 · addon-fit 0.11.0 · addon-webgl 0.19.0 (MIT) · Pretendard 가변 글꼴 (SIL OFL 1.1), 모두 바이너리에 내장
ui/brand/fit-mark.svg     FIT 마크 원본 (brand.rs와 같은 좌표)
build.rs                  Windows에서 fit.exe 파일 아이콘(.ico)을 brand.rs로 그려 넣음
tests/                    동작 명세 테스트 (한글 이름)
```
