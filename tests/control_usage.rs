//! CLI 사용량 응답 해석 테스트: Claude 사용량 API, Codex app-server, Antigravity `/usage` 응답을 상태 막대 모양으로 바꾸는지 본다.
//! 실제 네트워크·프로세스는 부르지 않고, Orca가 쓰는 것과 같은 응답 모양을 넣어 본다.

use fit::control::usage::{
    claude_token, parse_agy_usage, parse_claude_usage, parse_codex_rate_limits, parse_reset_time,
    parse_version,
};
use serde_json::json;

#[test]
fn 리셋_시각은_초_밀리초_rfc3339를_모두_읽고_0은_없음으로_본다() {
    let seconds = parse_reset_time(&json!(1_765_300_000)).unwrap();
    let millis = parse_reset_time(&json!(1_765_300_000_000i64)).unwrap();
    assert_eq!(seconds, millis);
    let text = parse_reset_time(&json!("2026-12-09T12:00:00Z")).unwrap();
    assert_eq!(text.to_rfc3339(), "2026-12-09T12:00:00+00:00");
    assert!(parse_reset_time(&json!(0)).is_none());
    assert!(parse_reset_time(&json!("1970-01-01T00:00:00Z")).is_none());
    assert!(parse_reset_time(&json!("")).is_none());
}

#[test]
fn claude_사용량은_5시간_주간_fable_주간_순으로_읽는다() {
    let data = json!({
        "five_hour": { "utilization": 22.4, "resets_at": "2026-12-09T15:00:00Z" },
        "seven_day": { "utilization": 13, "resets_at": "2026-12-15T00:00:00Z" },
        "limits": [
            { "kind": "weekly_scoped", "percent": 1, "resets_at": "2026-12-15T00:00:00Z",
              "scope": { "model": { "display_name": " Fable " } } }
        ]
    });
    let group = parse_claude_usage(&data).unwrap();
    assert_eq!(group.name, "Claude");
    let labels: Vec<_> = group.windows.iter().map(|w| w.label.as_str()).collect();
    assert_eq!(labels, ["5h", "주간", "Fable 주간"]);
    assert_eq!(group.windows[0].used_percent, 22.4);
    assert_eq!(group.windows[2].used_percent, 1.0);
}

#[test]
fn claude_사용률이_100을_넘거나_used_percentage로_와도_0에서_100_사이로_읽는다() {
    let data =
        json!({ "five_hour": { "used_percentage": 130 }, "seven_day": { "utilization": -5 } });
    let group = parse_claude_usage(&data).unwrap();
    assert_eq!(group.windows[0].used_percent, 100.0);
    assert_eq!(group.windows[1].used_percent, 0.0);
    assert!(parse_claude_usage(&json!({ "spend": {} })).is_none());
}

#[test]
fn claude_로그인_파일에서_토큰과_만료_시각만_꺼낸다() {
    let creds = json!({ "claudeAiOauth": { "accessToken": "tok", "expiresAt": 1_765_300_000_000i64, "refreshToken": "r" } });
    assert_eq!(
        claude_token(&creds),
        Some(("tok".to_string(), Some(1_765_300_000_000)))
    );
    assert_eq!(
        claude_token(&json!({ "claudeAiOauth": { "accessToken": " " } })),
        None
    );
    assert_eq!(claude_token(&json!({})), None);
}

#[test]
fn codex_사용량은_창_길이로_5시간과_주간을_가르고_길이를_모르면_primary가_5시간이다() {
    let swapped = json!({ "rateLimits": {
        "primary": { "usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 1_765_900_000 },
        "secondary": { "usedPercent": 5, "windowDurationMins": 299, "resetsAt": 1_765_310_000 }
    }});
    let group = parse_codex_rate_limits(&swapped).unwrap();
    assert_eq!(group.name, "Codex");
    assert_eq!(group.windows[0].label, "5h");
    assert_eq!(group.windows[0].used_percent, 5.0);
    assert_eq!(group.windows[1].label, "주간");
    assert_eq!(group.windows[1].used_percent, 40.0);

    let unknown = json!({ "rateLimits": { "primary": { "usedPercent": 7 }, "secondary": { "usedPercent": 9 } } });
    let group = parse_codex_rate_limits(&unknown).unwrap();
    assert_eq!(group.windows[0].used_percent, 7.0);
    assert_eq!(group.windows[1].used_percent, 9.0);

    assert!(parse_codex_rate_limits(&json!({ "rateLimits": null })).is_none());
}

#[test]
fn codex_무료_요금제의_30일_창_하나는_월간으로_읽는다() {
    let free = json!({ "rateLimits": {
        "primary": { "usedPercent": 41, "windowDurationMins": 43200, "resetsAt": 1_797_687_871 },
        "secondary": null,
        "planType": "free"
    }});
    let group = parse_codex_rate_limits(&free).unwrap();
    assert_eq!(group.windows.len(), 1);
    assert_eq!(group.windows[0].label, "월간");
    assert_eq!(group.windows[0].used_percent, 41.0);
}

#[test]
fn antigravity_사용량은_묶음마다_5시간과_주간을_가장_많이_쓴_칸으로_읽고_꺼진_칸은_뺀다() {
    let stdout = r#"agy: checking usage...
{"status":"SUCCESS","command":{"name":"usage","data":{"description":"x","groups":[
 {"name":"Gemini","buckets":[
   {"id":"gemini-5h","name":"Pro","window":"5h","remaining_fraction":1.0,"reset_time":"1970-01-01T00:00:00Z"},
   {"id":"gemini-flash-5h","name":"Flash","window":"5h","remaining_fraction":0.9,"reset_time":"2026-12-09T15:00:00Z"},
   {"id":"gemini-weekly","name":"Pro","window":"weekly","remaining_fraction":0.35,"reset_time":"2026-12-15T00:00:00Z"}]},
 {"name":"Claude/GPT","buckets":[
   {"id":"3p-5h","name":"All","window":"5h","remaining_fraction":0.99,"reset_time":"2026-12-09T15:00:00Z"},
   {"id":"3p-weekly","name":"All","window":"weekly","remaining_fraction":0.0,"disabled":true}]}
]}}}"#
        .replace('\n', "")
        .replacen("...{", "...\n{", 1);
    let groups = parse_agy_usage(&stdout).unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].name, "Gemini");
    assert_eq!(groups[0].windows[0].label, "5h");
    assert_eq!(groups[0].windows[0].used_percent, 10.0);
    assert_eq!(groups[0].windows[1].label, "주간");
    assert_eq!(groups[0].windows[1].used_percent, 65.0);
    assert_eq!(groups[1].name, "Claude/GPT");
    assert_eq!(groups[1].windows.len(), 1, "꺼진 주간 칸은 빠진다");
    assert_eq!(groups[1].windows[0].used_percent, 1.0);
}

#[test]
fn antigravity_사용량_응답이_아니면_읽지_않는다() {
    assert!(parse_agy_usage("로그인이 필요합니다").is_none());
    assert!(parse_agy_usage(r#"{"status":"ERROR","command":{"name":"usage"}}"#).is_none());
    assert!(
        parse_agy_usage(r#"{"status":"SUCCESS","command":{"name":"chat","data":{"groups":[]}}}"#)
            .is_none()
    );
}

#[test]
fn 버전_글자에서_세_자리_버전을_찾는다() {
    assert_eq!(parse_version("agy 1.5.14"), Some((1, 5, 14)));
    assert_eq!(parse_version("v1.1.11\n"), Some((1, 1, 11)));
    assert_eq!(parse_version("unknown"), None);
}
