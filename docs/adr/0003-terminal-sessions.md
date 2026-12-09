# ADR-0003: 관제실 세션을 진짜 터미널로 실행하고 로드맵을 Hide·Orca 기준으로 조정

- **날짜**: 2026-12-09
- **상태**: 확정 (Accepted) — [ADR-0001](0001-tech-stack.md)의 2번(구독 CLI 연동)을 구체화하고, README의 마일스톤 구성을 바꾼다. 구독 CLI만 쓰고 API 키 연동은 하지 않는다는 원칙은 그대로다.

## 배경
FIT의 위층 목표는 `with-hide/hide`·Orca 같은 멀티에이전트 관제실(ADE)이다.
Hide README를 다시 확인해 보니 두 제품의 바닥은 다음과 같다.

- 에이전트 CLI를 **진짜 터미널(대화형)**로 띄우고, CLI가 **자기 내장 도구로** 일한다.
- 작업마다 **worktree**를 열어 격리한다.
- 각 CLI에 **hook을 심어 세션을 읽고**, 사람이 필요한 것(Needs You)만 위로 올린다. 개입 최소화는 터미널을 숨겨서가 아니라 "대신 읽어 주기"로 얻는다.

M2까지의 FIT는 CLI를 보이지 않게 한 번 실행(`-p`, stream-json)하고 내장 도구를 모두 끈 채 텍스트 답변만 받는다.
이 방식으로는 에이전트가 실제 일을 할 수 없고, M3·M4(메모리 카드, mission)를 만들어도 Hide·Orca처럼 되지 않는다.

## 결정
1. **세션 = 진짜 터미널**: 관제실 세션은 worktree 안에서 CLI를 PTY(Windows ConPTY)로 띄운 대화형 터미널이다. 웹 UI에 터미널 화면을 그리고, 사람이 언제든 들어가 타이핑할 수 있다.
2. **CLI가 자기 도구로 일한다**: 격리(worktree) 안에서는 CLI 내장 도구를 허용한다. FIT는 세션·격리·상태 판정·가드레일만 맡는다.
3. **상태는 CLI hook으로 읽는다**: 세션마다 FIT hook을 심어(예: Claude Code `--settings`) 멈춤·질문·완료를 FIT로 보내고, 기존 상태 머신(`작업 중 / 확인 필요 / 안 읽음 / 완료`)에 연결한다. 상태 판정은 계속 결정론적 코드가 한다.
4. **로드맵 조정**

   | 마일스톤 | 내용 |
   | :-: | --- |
   | M3 | 터미널 세션 + 세션별 Git Worktree + CLI hook 상태 연동 |
   | M4 | 벤더 중립 Project Memory 카드 + SQLite FTS(BM25) 검색 (기존 M3 후반) |
   | M5 | Conductor(Supervisor)·워커·리뷰어, Mission DAG, `Gate 1`·`Gate 2` (기존 M4) |

5. **기존 자산 처리**
   - 그대로 쓴다: 세션 상태 머신, SessionManager, REST·WebSocket, 웹 UI 골격, 프로세스 트리 종료(Job Object), JSONL 로깅, `fit.toml`.
   - 학습 결과로 남긴다: M1 하네스(`src/harness` 루프·도구·훅)와 `fit-demo`. 하네스 원리를 직접 만들어 익힌 기록이며, 지우지 않는다.
   - 기존 headless CLI 어댑터(도구 잠금)는 터미널 세션이 자리 잡으면 정리 여부를 다시 정한다.

## 결과 및 트레이드오프
- **장점**: 에이전트가 실제로 코드를 고친다. Hide·Orca와 같은 바닥 위에 메모리 카드·mission을 쌓을 수 있다. 추가 과금 없음.
- **트레이드오프**
  - CLI 내장 도구는 FIT 보안 훅을 거치지 않는다. 방어선은 worktree 격리, CLI 자체 권한 설정, FIT가 심는 hook(PreToolUse 가드레일)으로 옮겨 간다. Windows에서 `claude` 셸 명령은 OS 샌드박스가 없어 worktree 밖도 건드릴 수 있으므로 가드레일 hook이 중요하다.
  - PTY·터미널 렌더링(xterm.js 등)을 새로 다뤄야 해서 M2보다 구현 범위가 크다.
  - CLI hook 형식은 벤더마다 달라, 어댑터마다 hook 설치 방식을 따로 둔다 (`claude` 먼저).
