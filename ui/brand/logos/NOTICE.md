# 외부 로고

FIT 화면에서 "어떤 CLI·모델을 쓰는지" 알아보게 하려고 아래 로고를 쓴다.
화면(`ui/index.html`의 `LOGO_SVG`)에는 이 파일들의 SVG 모양을 그대로 넣었다 (제목만 빼고, 그라데이션·마스크 id만 겹치지 않게 바꿈. OpenAI 로고는 어두운 바탕에서 보이게 밝은 색으로 칠함).

| 파일 | 화면에서 쓰는 곳 |
| --- | --- |
| `claude-color.svg` | Claude Code 세션 아이콘, Claude 모델(claude·fable·opus·sonnet·haiku) 앞, 사용량 Claude 칸·agy "Claude/GPT" 묶음 |
| `openai.svg` | Codex 세션 아이콘, GPT 모델 앞, 사용량 Codex 칸·agy "Claude/GPT" 묶음 |
| `gemini-color.svg` | Gemini 모델 앞, 사용량 agy "Gemini" 묶음 |
| `antigravity-color.svg` | Antigravity 세션 아이콘, 사용량 Antigravity 칸 |

## 출처와 라이선스

- [Lobe Icons](https://github.com/lobehub/lobe-icons) — npm `@lobehub/icons-static-svg` 1.107.0의 `icons/` 폴더 (jsDelivr에서 받음, 2026-12-10)
- MIT 라이선스, Copyright (c) 2023 LobeHub — 전문은 [`LICENSE-lobe-icons.txt`](LICENSE-lobe-icons.txt)

## 상표

Claude·Anthropic, OpenAI·Codex, Gemini·Google·Antigravity의 이름과 로고는 각 회사의 상표다.
FIT는 "이 CLI·모델을 쓴다"는 것을 알아보게 하는 식별용으로만 쓰며, 각 회사와 관계가 없고 보증이나 후원을 받지 않는다.
