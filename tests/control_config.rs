//! 관제실 설정(fit.toml) 테스트: 모델 목록 정리 규칙, 내장 기본 설정, 형식 오류 거절, 파일 불러오기.

use std::path::Path;

use fit::control::config::{FitConfig, normalize_models};

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| v.to_string()).collect()
}

const MINIMAL: &str = r#"
[server]
address = "127.0.0.1"
port = 18080

[workspace]
root = "."
log_dir = "logs"

[cli.claude]
executable = "claude"
models = [" opus ", "opus", "", "haiku"]
default_model = "  "
timeout_secs = 30

[cli.agy]
executable = "agy"
models = []
default_model = " low "
timeout_secs = 30

[cli.codex]
executable = "codex.cmd"
models = ["luna"]
default_model = ""
timeout_secs = 30
"#;

#[test]
fn 모델_목록은_앞뒤_공백_빈_값_중복을_정리해_원래_순서대로_남긴다() {
    assert_eq!(
        normalize_models(&strings(&[" opus", " sonnet ", "", "haiku", " opus ", ""])),
        ["opus", "sonnet", "haiku"]
    );
}

#[test]
fn 모델_목록이_비어_있으면_빈_목록을_돌려줘_모델_선택을_끈다() {
    assert!(normalize_models(&[]).is_empty());
    assert!(normalize_models(&strings(&["  ", ""])).is_empty());
}

#[test]
fn 내장_기본_설정은_로컬_주소와_cli별_모델_목록_기본_모델을_담고_있다() {
    let config = FitConfig::embedded();
    assert_eq!(config.server.address, "127.0.0.1");
    assert_eq!(config.server.port, 8080);
    assert_eq!(config.workspace.root, Path::new("."));
    assert_eq!(config.workspace.log_dir, Path::new("logs"));
    assert_eq!(config.cli.claude.executable, "claude");
    assert_eq!(config.cli.agy.executable, "agy");
    assert_eq!(config.cli.codex.executable, "codex.cmd");
    for cli in [&config.cli.claude, &config.cli.agy, &config.cli.codex] {
        assert_eq!(cli.timeout_secs, 90);
    }
    assert_eq!(config.cli.agy.models.len(), 17);
    assert!(config.workspace_root().is_absolute());
    assert!(config.log_dir().is_absolute());

    let adapters = config.build_adapters();
    let summary: Vec<(&str, Vec<String>, Option<&str>)> = adapters
        .iter()
        .map(|a| (a.id(), a.models().to_vec(), a.default_model()))
        .collect();
    assert_eq!(summary[0], ("fit-demo", vec![], None));
    assert_eq!(
        summary[1],
        (
            "claude-cli",
            strings(&[
                "claude-opus-5-5",
                "claude-fable-5-2",
                "claude-sonnet-5-5",
                "claude-haiku-5-5"
            ]),
            Some("claude-opus-5-5")
        )
    );
    assert_eq!(summary[2].0, "agy-cli");
    assert_eq!(summary[2].2, Some("gemini-4-hydrogen-low"));
    assert_eq!(
        summary[3],
        (
            "codex-cli",
            strings(&["gpt-5.6-luna", "gpt-5.6-terra"]),
            None
        )
    );
    assert_eq!(adapters[2].display_name(), "Antigravity (구독 CLI)");
    assert_eq!(
        adapters[2].description(),
        "로컬에 로그인된 agy CLI로 실행 (추가 API 과금 없음)"
    );
}

#[test]
fn 설정_파일의_모델_목록과_기본_모델은_어댑터를_만들_때_정리된다() {
    let config = FitConfig::parse(MINIMAL).unwrap();
    let adapters = config.build_adapters();
    assert_eq!(adapters[1].models(), strings(&["opus", "haiku"]));
    assert_eq!(
        adapters[1].default_model(),
        None,
        "공백뿐인 기본 모델은 CLI 기본값(None)으로 본다"
    );
    assert_eq!(adapters[2].models(), Vec::<String>::new());
    assert_eq!(adapters[2].default_model(), Some("low"));
    assert_eq!(adapters[3].default_model(), None);
}

#[test]
fn 모르는_항목이나_빠진_항목이_있는_설정은_형식_오류로_거절한다() {
    let unknown_field = MINIMAL.replace("port = 18080", "port = 18080\ntimeout = 5");
    let error = FitConfig::parse(&unknown_field).unwrap_err();
    assert!(
        error.starts_with("설정 파일 형식이 올바르지 않습니다"),
        "{error}"
    );
    assert!(error.contains("timeout"), "{error}");

    let missing_field = MINIMAL.replace("log_dir = \"logs\"\n", "");
    let error = FitConfig::parse(&missing_field).unwrap_err();
    assert!(error.contains("log_dir"), "{error}");

    let wrong_type = MINIMAL.replace("port = 18080", "port = \"8080\"");
    assert!(FitConfig::parse(&wrong_type).is_err());
}

#[test]
fn 경로를_주면_그_설정_파일을_읽고_없는_파일이면_오류를_돌려준다() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("custom.toml");
    std::fs::write(&path, MINIMAL).unwrap();

    let (config, source) = FitConfig::load(Some(&path)).unwrap();
    assert_eq!(config.server.port, 18080);
    assert_eq!(source, path.display().to_string());

    let missing = dir.path().join("missing.toml");
    let error = FitConfig::load(Some(&missing)).unwrap_err();
    assert!(error.starts_with("설정 파일을 읽지 못했습니다"), "{error}");
}

#[test]
fn 경로를_주지_않으면_현재_폴더의_fit_toml을_읽는다() {
    // cargo test는 저장소 루트에서 통합 테스트를 실행하고, 루트에는 fit.toml이 있다.
    let (config, source) = FitConfig::load(None).unwrap();
    assert_eq!(source, "fit.toml");
    assert_eq!(config.server.port, FitConfig::embedded().server.port);
}

#[test]
fn 현재_폴더에_없으면_실행_파일_폴더부터_위로_올라가며_fit_toml을_찾는다() {
    let root = tempfile::tempdir().unwrap();
    let exe_dir = root.path().join("target").join("release");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::write(root.path().join("fit.toml"), MINIMAL).unwrap();
    let elsewhere = tempfile::tempdir().unwrap();

    let found = fit::control::config::find_config(elsewhere.path(), Some(&exe_dir));

    assert_eq!(found, Some(root.path().join("fit.toml")));
    assert_eq!(
        fit::control::config::find_config(elsewhere.path(), None),
        None
    );
}

#[test]
fn 설정_안의_상대_경로는_설정_파일_폴더_기준이다() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fit.toml");
    std::fs::write(&path, MINIMAL).unwrap();

    let (config, _) = FitConfig::load(Some(&path)).unwrap();

    let expected = std::path::absolute(dir.path().join(&config.workspace.root)).unwrap();
    assert_eq!(config.workspace_root(), expected);
}
