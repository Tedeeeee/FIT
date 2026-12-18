# ADR-0014: 안전장치는 세 가지만 막고, 묻는 건 CLI 권한 모드에 맡긴다

- **날짜**: 2026-12-18
- **상태**: 확정 (Accepted) — 사용자 결정 안 A (Gate 1). [ADR-0012](0012-session-permission-modes.md)(세션 권한 모드)와 [ADR-0011](0011-project-allow-commands.md)(프로젝트 허락 명령·자동 허락 목록 보강)을 대체한다
- **관련**: [ADR-0003](0003-terminal-sessions.md)(안전장치), [ADR-0009](0009-orchestration-dag.md) 결정 4·5-3(작업자는 기다리지 않음), `docs/flow.md` 6-2 안전장치

## 배경
- 도그푸딩에서 claude 터미널은 자체 권한 모드가 `auto mode on`이었다.
  - 그런데 FIT 세션 머리의 `편집 허용`(ADR-0012 기본)이 `mkdir`, `cat … && echo …` 같은 일반 Bash 명령을 다시 사람 확인으로 돌렸다.
  - FIT의 `permissionDecision: ask`는 claude가 자동 모드여도 허락 창을 띄운다. 같은 명령을 CLI와 FIT가 따로 판단해 이중 권한 충돌이 났다.
- FIT의 자동 허락 목록, 프로젝트 허락 명령, 네 가지 권한 모드는 모두 "FIT가 CLI 대신 물을지 정한다"는 전제였다.
  - CLI마다 이미 자기 권한 모드가 있다(claude `auto`·Shift+Tab, codex 승인 정책, agy 설정). 사람은 거기서 고른다.

## 결정
1. **FIT 안전장치는 하드 규칙 세 가지만 막는다** (`guard::check`, 바꾸지 않음).
   - 작업 폴더 밖 수정, 비밀 파일(`.env` 등), `main`/`master` push·강제 push.
   - ADR-0012에서 보강한 막음(지금 브랜치가 main일 때 대상 없는 push, `--all`·`--mirror`, `bash -c "…"` 안의 명령)도 그대로다.
2. **그 밖의 도구·명령은 FIT가 묻지도, 대신 허락하지도 않는다** (`guard::decide` → `Block` 또는 `Pass`).
   - claude·codex에는 아무것도 쓰지 않는다. CLI 자체 권한 모드대로 간다.
   - 예외: FIT 자신의 기억 카드 명령(`<fit.exe> memory read|search|propose` 한 줄)은 claude에 허락으로 답한다(`Allow`).
     - FIT가 세션 시작 때 쓰라고 알려 주는 명령이고 저장소를 바꾸지 않는다. 작업자에서 이 명령이 미룬 명령으로 빠지지 않게 남겼다.
3. **CLI가 스스로 사람에게 물으면 지금처럼 알린다.**
   - claude `PermissionRequest`: 규칙 1~3에 걸리면 거절, 아니면 FIT에 알려 `확인 필요`가 된다. 사람이 터미널에서 답한다.
   - 사람을 기다리지 않는 세션(작업자·검토 담당)은 그 물음을 거절하고 미룬 명령으로 남긴다. 선택지 질문 거절도 그대로다(ADR-0009 5-3).
4. **agy는 막을 것 말고는 허락으로 답한다** (`fit agy-hook`).
   - agy hook 답에는 "CLI 설정대로"가 없다. agy 문서상 `decision`을 비우면 `allow`다.
   - agy가 스스로 물을 때 FIT가 알 hook이 없다. 맡기면 FIT는 `작업 중`인 채로 모르고, 작업자는 사람을 기다리며 멈춘다.
   - 그래서 규칙 1~3이면 `deny`, 그 밖에는 `allow`다. `force_ask`는 쓰지 않고, 작업자 표시 환경값 `FIT_NO_WAIT`도 없앴다.
5. **없앤 것**
   - 세션 권한 모드(ADR-0012): `PermissionMode`, 세션 응답·`POST /api/sessions`·`PATCH /api/sessions/{id}/preferences`의 `permissionMode`, `PermissionModeChanged` 기록, 대신 승인의 위험 명령 목록, 화면의 방패 단추.
     - `PATCH …/preferences`는 그 전부터 있던 `autonomyLevel`·`notificationLevel` 때문에 남긴다. 다른 출처 403도 그대로다.
   - 자동 허락 목록과 명령 3단계 구분(`classify_command`).
   - 프로젝트 허락 명령(ADR-0011): `allowCommands`, `GET/PUT /api/projects/{id}/permissions`, 화면의 `허락 명령` 창.
     - FIT가 묻지 않으니 "FIT가 묻지 않게 허락해 두는 목록"은 쓸 데가 없다. 같은 일은 CLI 쪽 허락 목록(claude `permissions.allow` 등)으로 한다.
6. **옛 기록은 그대로 읽는다.**
   - 세션 기록의 `permissionMode`, `projects.json`의 `allowCommands`가 남아 있어도 읽을 때 무시하고, 다시 쓸 때 빠진다.
   - 옛 세션 기록의 `PermissionModeChanged` 줄은 화면에 "권한 모드"로 그대로 보인다.
7. **ACP 어댑터**(목록에서 뺌, 코드만 남김): agy의 허락 요청은 CLI가 사람에게 묻는 것이다.
   - 규칙에 걸리면 거절하고, 기억 카드 명령은 허락하고, 나머지는 사람에게 넘긴다(`확인 필요`). 자동 허락 목록으로 FIT가 대신 답하지 않는다.

## 하지 않은 것
- **codex 허락 답**: 이번에도 범위 밖이다. codex 스스로의 승인 요청은 지금처럼 `확인 필요`다.
- **agy를 agy 자체 권한 모드에 맡기기**: 위 4번 이유로 못 한다. agy가 스스로 묻는 것을 FIT가 알 방법이 생기면 다시 본다.

## 결과와 한계
- 테스트로 확인한 것: 하드 세 가지만 `Block`이고 나머지(지우기·설치·`curl | sh`·폴더 안 수정·읽기)는 `Pass`인 표, `fit guard`가 `ask`·`allow`를 쓰지 않는 것(기억 카드 명령만 `allow`), 작업자의 `PermissionRequest` 거절, 옛 `permissionMode`·`allowCommands` 무시.
- 작업자의 일이 CLI 권한 모드에 따라 달라진다.
  - claude `auto`면 대부분 스스로 허락한다. 예전에 FIT가 미룬 명령으로 돌려보내던 지우기·설치·네트워크 명령도 claude가 허락하면 돈다. 합치기 전 Gate 2에서 사람이 본다.
  - claude `default`면 파일 수정과 대부분의 명령을 묻는다. 작업자에서는 그 물음이 미룬 명령으로 빠진다(ADR-0012 이전의 한계가 돌아온다).
  - codex 작업자는 codex 스스로의 승인 요청에서 사람을 기다린다(지금과 같다).
- agy 세션은 규칙 1~3 말고는 FIT가 묻지 않는다. hook의 `allow` 뒤에도 agy 자체 권한 모드가 적용되는지는 실제로 돌려 보지 않았다.
- 경로를 글자로만 푸는 기존 한계(모르는 변수, 스크립트가 쓰는 파일)는 그대로다. 그런 명령은 CLI 자체 권한 모드가 묻거나 허락한다.
