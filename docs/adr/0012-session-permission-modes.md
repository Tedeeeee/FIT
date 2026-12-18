# ADR-0012: 세션 권한 모드 — 사람이 세션마다 묻는 정도를 고른다

- **날짜**: 2026-12-17
- **상태**: 폐기 (Superseded) — [ADR-0014](0014-guard-hard-rules-only.md)로 대체 (2026-12-18, 사용자 결정 안 A). CLI 자체 권한 모드(claude `auto`)와 이 모드가 같은 명령을 따로 판단해 이중 권한 충돌이 났다. 결정 2의 규칙 1~3 보강(main에서 대상 없는 push, `--all`·`--mirror`, 셸 안 명령)만 남고 나머지는 없앴다. 원래 상태: 확정 — 사용자 결정 2-3 (ADR-0011 결정 2-1을 넓힘)
- **관련**: [ADR-0011](0011-project-allow-commands.md)(프로젝트 허락 명령), [ADR-0003](0003-terminal-sessions.md)(안전장치), [ADR-0009](0009-orchestration-dag.md) 결정 4(작업자는 기다리지 않음), `docs/flow.md` 6-2 안전장치

## 배경
- ADR-0011에서 프로젝트마다 허락할 명령을 적게 했다(2-1). 세션별 모드(2-2)는 그때 너무 거칠다고 뺐다.
  - "느슨"을 고르면 `rm -rf`나 `npm install`까지 묻지 않게 되기 때문이었다.
- 사용자가 Orca의 방패 단추처럼 세션마다 권한 모드를 고르고 싶다고 했다(승인 요청 / 편집 허용 / 대신 승인 / 전체 액세스).
  - 그래서 결정 2를 2-3으로 넓혔다. 프로젝트 허락 명령과 세션 권한 모드를 둘 다 둔다.
  - 조건: 가장 느슨한 모드에서도 핵심 세 가지 막음(작업 폴더 밖 수정, 비밀 파일, main push)은 그대로다.
- 파일 도구는 지금까지 claude 자기 권한 모드에 맡겼다. 그래서 claude가 `default`면 파일 쓰기마다 물었다.
  - 작업자에서는 그 물음이 미룬 명령이 될 수 있었다(flow.md 6-2 한계).

## 결정
1. **네 가지 모드** (`guard::PermissionMode`, JSON `ASK`·`ACCEPT_EDITS`·`AUTO`·`FULL`).

   | 모드 | 작업 폴더 안 파일 수정 | 자동 허락 목록 밖 Bash 명령 | 그 밖의 도구(읽기 등) | CLI 스스로의 허락 요청 |
   |---|---|---|---|---|
   | 승인 요청 `ASK` | 사람 확인 | 사람 확인 | CLI 설정대로 | 사람이 답한다 |
   | 편집 허용 `ACCEPT_EDITS` (기본) | 허락 | 사람 확인 | CLI 설정대로 | 사람이 답한다 |
   | 대신 승인 `AUTO` | 허락 | 위험한 명령만 사람 확인, 나머지 허락 | CLI 설정대로 | 사람이 답한다 |
   | 전체 액세스 `FULL` | 허락 | 허락 | 허락 | FIT가 허락 |

   - 자동 허락 목록(읽기·테스트·빌드)과 프로젝트 허락 명령은 어느 모드든 허락이다.
   - 기본은 편집 허용이다. 작업 폴더 밖은 이미 막으니 폴더 안 수정은 묻지 않는다.
     - 작업자에서 파일 쓰기가 미룬 명령이 되던 일도 같이 풀린다.
2. **어느 모드든 규칙 1~3을 먼저 본다** (`guard::check` → `decide`).
   - 작업 폴더 밖 수정, 비밀 파일, main/master push·강제 push는 전체 액세스에서도 막는다.
   - CLI 스스로의 허락 요청도 전체 액세스에서 먼저 이 규칙을 본다. 걸리면 거절한다.
   - 느슨한 모드가 생기면서 지금까지 사람 확인 뒤에 숨어 있던 빈틈을 막았다.
     - 지금 브랜치가 main/master일 때 대상을 적지 않은 push(`git push`, `git push origin`, `git push origin HEAD`)를 막는다.
     - `--all`·`--mirror`·`--branches` push를 막는다.
     - `bash -c "git push origin main"`, `bash -c "cat .env"`처럼 셸 안에 든 명령도 본다.
3. **대신 승인이 묻는 "위험한 명령"은 규칙 코드로 정한다** (`guard::auto_ask_reason`, LLM 판단 아님).
   - 지우기: `rm`, `rmdir`, `del`, `Remove-Item`, `find -delete` …
   - 되돌리기 어려운 git: `push`, `reset --hard`, `clean`, `checkout --`, `restore`(`--staged`만은 제외), `branch -D`, `stash drop`, `rebase`, `config --global` …
   - 설치: `npm install`·`pnpm add`·`yarn`(맨몸)·`pip install`·`python -m pip install`·`cargo install`, `npx`·`winget` …
   - 네트워크: `curl`, `wget`, `Invoke-WebRequest`, `ssh`, `scp`, `git clone` …
   - 시스템·권한: `sudo`, `chmod`, `taskkill`, `kill`, `reg`, `setx` …
   - 보이지 않는 명령 실행: `eval`, `Invoke-Expression`, `xargs`, `$(…)`, 백틱, 스크립트 파일 없이 셸에 넘기기(`echo rm | sh`), `powershell -EncodedCommand`.
   - `bash -c "…"` 안은 들어가서 본다. 이유는 "대신 승인에서도 묻는 명령(설치): npm install left-pad"처럼 알려 준다.
4. **모드는 세션 기록 파일에 두고, 안전장치가 도구 호출마다 읽는다.**
   - 저장: `<FIT 데이터>\sessions\<세션ID>.json`의 `permissionMode`. 저장소 밖이라 규칙 1이 에이전트의 쓰기를 막는다.
   - 안전장치(`fit guard`, `agy-hook`)는 별도 프로세스다. hook 주소(`…/api/hooks/<세션ID>`)에서 세션 ID를 꺼내 이 파일을 읽는다.
     - 그래서 돌고 있는 세션에도 다음 도구 호출부터 바로 적용된다.
     - 파일이 없거나 값을 읽을 수 없으면 기본(편집 허용)이다.
5. **claude 스스로의 허락 요청(`PermissionRequest`)은 언제나 안전장치가 먼저 받는다.**
   - 전체 액세스면 규칙 1~3에 걸리지 않는 한 허락으로 답한다.
   - 그 밖의 모드면 지금처럼 FIT에 알리기만 한다. 사람이 터미널에서 답하고 FIT는 `확인 필요`다.
   - 사람을 기다리지 않는 세션은 지금처럼 거절한다.
6. **API와 기록.**
   - 만들 때: `POST /api/sessions`에 `permissionMode`를 넣는다. 비우면 편집 허용이다.
   - 바꿀 때: `PATCH /api/sessions/{id}/preferences {permissionMode}`. 다른 출처(Origin)는 403이다.
   - 세션 응답(`SessionSnapshot`)에 `permissionMode`가 실린다.
   - 바뀌면 세션 기록에 `PermissionModeChanged` "대신 승인 → 전체 액세스"를 남긴다.
   - 화면(방패 단추와 드롭다운)은 디자인 담당 몫이다.

## 하지 않은 것
- **codex**: 허락 답은 이번에도 범위 밖이다. 막음과 사람 확인 명령 거절은 지금처럼 된다.
  - 편집 허용·대신 승인·전체 액세스도 codex 자기 승인 정책보다 넓히지 못한다.
  - 승인 요청의 파일 수정 확인도 codex에는 하지 않는다. codex는 "ask"를 받지 않고, 거절하면 사람이 허락해도 다시 거절되기 때문이다.
- **ACP 어댑터**(`agy-acp`, 목록에서 뺌): 세션 권한 모드를 보지 않는다.
- **오케스트레이션에서 작업자마다 모드 고르기**: 작업자·검토 담당은 기본(편집 허용)이다. 필요해지면 흐름 시작 요청에 넣는다.
- **확인 창의 "이 명령 앞으로 자동 허락" 단추**: ADR-0011과 같이 다음에 한다.
- 모델에만 있는 `AutonomyLevel`은 이번에도 쓰지 않는다.

## 결과와 한계
- 모드별 판단표, 대신 승인이 묻는 명령과 묻지 않는 명령, main에서 대상 없는 push 막기를 테스트로 확인했다.
  - 실제 `fit.exe guard`가 세션 파일의 모드를 호출마다 새로 읽는 것도 테스트로 확인했다.
- 대신 승인의 위험한 명령 목록은 프로그램 이름으로 본다.
  - 목록에 없는 프로그램이나 스크립트(`node x.js`, `python x.py`)가 안에서 무엇을 하는지는 모른다.
  - 그런 명령까지 맡기는 건 사람이 대신 승인을 고른 선택이다.
- 전체 액세스는 규칙 1~3 말고는 묻지 않는다. `curl … | sh` 같은 것도 실행된다.
- 경로를 글자로만 푸는 기존 한계(모르는 변수, 스크립트가 쓰는 파일)는 그대로다.
- 지금 브랜치를 보는 push 막기는 명령을 돌릴 폴더를 알 때만 된다. 모르는 변수로 간 폴더는 모른다.
