//! 도구 실행 파이프라인(ToolRegistry)과 로컬 도구 4종·워크스페이스 경로 가드·보안 훅의 실제 파일 테스트.
//! - 미등록 도구·중복 등록 방어, 필수 파라미터 누락(없음·null·공백) 피드백, 도구 오류·패닉 격리
//! - 임시 폴더에서 read_file · write_file · list_files · bash 실제 동작
//! - 200KB 대용량 출력 파이프 교착 회귀, Windows PowerShell 한글 UTF-8 출력, bash 제한 시간 중단
//! - Windows 8.3 짧은 이름(ENV~1, GIT~1)을 통한 .env · .git/hooks 우회 차단

#![allow(non_snake_case)]

mod harness_support;

use std::fs;

use fit::harness::hook::security::WorkspaceSecurityHook;
use fit::harness::hook::{Hook, HookContext, HookDecision};
use fit::harness::llm::ToolCall;
use fit::harness::tool::local::{BashTool, ListFilesTool, ReadFileTool, WriteFileTool};
use fit::harness::tool::path_guard::{PathError, WorkspacePathGuard};
use fit::harness::tool::{Tool, ToolRegistry, ToolResult};
use harness_support::{SimpleTool, args};
use serde_json::{Value, json};

fn read_file_registry() -> ToolRegistry {
    ToolRegistry::new()
        .register(SimpleTool::new("read_file", &["path"], |_| {
            Ok(ToolResult::ok("ok"))
        }))
        .unwrap()
}

#[test]
fn 필수_파라미터가_없거나_null이거나_공백이면_고치는_방법을_담은_오류_결과를_돌려준다() {
    let registry = read_file_registry();

    for arguments in [json!({}), json!({ "path": null }), json!({ "path": "   " })] {
        let result = registry.execute("read_file", &args(arguments.clone()));
        assert!(result.is_error, "{arguments}");
        assert!(
            result
                .output
                .contains("필수 파라미터가 누락되었습니다: path"),
            "{}",
            result.output
        );
    }
}

#[test]
fn 등록되지_않은_도구를_부르면_사용_가능한_도구_목록과_함께_오류를_돌려준다() {
    let registry = read_file_registry();

    let result = registry.execute("delete_all", &args(json!({})));

    assert!(result.is_error);
    assert!(
        result
            .output
            .contains("등록되지 않은 도구입니다: 'delete_all'"),
        "{}",
        result.output
    );
    assert!(result.output.contains("read_file"));
}

#[test]
fn 같은_이름의_도구를_다시_등록하면_조용히_덮어쓰지_않고_거절한다() {
    let registry = read_file_registry();

    let duplicate = registry.register(SimpleTool::new("read_file", &[], |_| {
        Ok(ToolResult::ok("dup"))
    }));

    let Err(message) = duplicate else {
        panic!("중복 등록은 거절되어야 한다")
    };
    assert!(message.contains("이미 등록된 도구 이름입니다"), "{message}");
}

/// Java 버전의 예외(메시지 없는 예외 포함): Rust에서는 도구의 Err와 패닉(문자열이 아닌 값 포함)이다.
#[test]
fn 도구가_오류를_내거나_메시지_없이_패닉해도_루프를_멈추지_않고_오류_결과로_감싼다() {
    let registry = ToolRegistry::new()
        .register(SimpleTool::new("boom", &[], |_| {
            Err("디스크 접근 불가".to_string())
        }))
        .unwrap()
        .register(SimpleTool::new("panic", &[], |_| {
            panic!("인덱스 범위 초과")
        }))
        .unwrap()
        .register(SimpleTool::new("silent", &[], |_| {
            std::panic::panic_any(42_u8)
        }))
        .unwrap();

    let boom = registry.execute("boom", &args(json!({})));
    assert!(boom.is_error);
    assert!(
        boom.output
            .contains("도구 'boom' 실행 중 오류가 발생했습니다"),
        "{}",
        boom.output
    );
    assert!(boom.output.contains("디스크 접근 불가"));

    let panicked = registry.execute("panic", &args(json!({})));
    assert!(panicked.is_error);
    assert!(panicked.output.contains("패닉"), "{}", panicked.output);
    assert!(panicked.output.contains("인덱스 범위 초과"));

    let silent = registry.execute("silent", &args(json!({})));
    assert!(silent.is_error);
    assert!(
        silent
            .output
            .contains("도구 'silent' 실행 중 오류가 발생했습니다"),
        "{}",
        silent.output
    );
    assert!(
        silent.output.contains("알 수 없는 패닉"),
        "{}",
        silent.output
    );
}

/// Java 버전의 "ToolResult에 null 출력" 정규화: Rust 문자열은 null이 없으므로 빈 오류 메시지 정규화로 대신한다.
#[test]
fn 오류_메시지가_비어_있으면_알_수_없는_도구_오류로_채운다() {
    for message in ["", "   "] {
        let result = ToolResult::error(message);
        assert!(result.is_error);
        assert_eq!(result.output, "Unknown tool error");
    }
    let empty_ok = ToolResult::ok("");
    assert_eq!(empty_ok.output, "");
    assert!(!empty_ok.is_error);
}

#[test]
fn write_file로_중첩_폴더에_파일을_쓰고_read_file과_list_files로_조회한다() {
    let temp = tempfile::tempdir().unwrap();
    let guard = WorkspacePathGuard::new(temp.path());
    let write_tool = WriteFileTool::new(guard.clone());
    let read_tool = ReadFileTool::with_max_chars(guard.clone(), 20);
    let list_tool = ListFilesTool::new(guard);
    fs::create_dir_all(temp.path().join(".git")).unwrap();
    fs::write(temp.path().join(".git/HEAD"), "ref: refs/heads/main").unwrap();

    let written = write_tool
        .execute(&args(
            json!({ "path": "src/hello.txt", "content": "0123456789abcdefghijEXTRA" }),
        ))
        .unwrap();
    assert!(!written.is_error, "{}", written.output);
    assert!(temp.path().join("src/hello.txt").exists());

    let read = read_tool
        .execute(&args(json!({ "path": "src/hello.txt" })))
        .unwrap();
    assert!(!read.is_error, "{}", read.output);
    assert!(
        read.output.starts_with("0123456789abcdefghij"),
        "{}",
        read.output
    );
    assert!(read.output.contains("출력 생략됨"));

    let listed = list_tool.execute(&args(json!({}))).unwrap();
    assert!(!listed.is_error, "{}", listed.output);
    assert!(listed.output.contains("src/hello.txt"), "{}", listed.output);
    assert!(!listed.output.contains(".git"), "{}", listed.output);
}

#[test]
fn 경로_가드는_상위_폴더_탈출과_워크스페이스_밖_절대_경로를_막는다() {
    let temp = tempfile::tempdir().unwrap();
    let guard = WorkspacePathGuard::new(temp.path());
    let outside = temp.path().parent().unwrap().join("outside-secret.txt");

    for raw in [
        "../outside-secret.txt".to_string(),
        outside.display().to_string(),
    ] {
        match guard.resolve_inside_workspace(&raw) {
            Err(PathError::Security(message)) => {
                assert!(message.contains("워크스페이스 밖"), "{message}")
            }
            other => panic!("{raw}는 차단되어야 한다: {other:?}"),
        }
    }
}

fn evaluate(hook: &WorkspaceSecurityHook, id: &str, tool: &str, arguments: Value) -> HookDecision {
    hook.evaluate(&HookContext::pre_tool_use(
        "s1",
        Some(&ToolCall::new(id, tool, args(arguments))),
    ))
    .unwrap()
}

fn is_block(decision: &HookDecision) -> bool {
    matches!(decision, HookDecision::Block(_))
}

#[test]
fn 보안_훅은_env와_git_hooks와_Windows_짧은_이름_우회와_위험_명령을_막는다() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join(".env"), "SECRET=1").unwrap();
    fs::create_dir_all(temp.path().join(".git/hooks")).unwrap();
    let hook = WorkspaceSecurityHook::new(WorkspacePathGuard::new(temp.path()));

    assert!(is_block(&evaluate(
        &hook,
        "c1",
        "read_file",
        json!({ "path": ".env" })
    )));
    assert!(is_block(&evaluate(
        &hook,
        "c2",
        "write_file",
        json!({ "path": ".git/hooks/pre-commit", "content": "x" })
    )));

    // Windows에서 8.3 짧은 이름(ENV~1, GIT~1)이 실제로 만들어졌다면, 실제 경로로 풀어서 막아야 한다
    if cfg!(windows) && temp.path().join("ENV~1").exists() {
        assert!(is_block(&evaluate(
            &hook,
            "c-short-env",
            "read_file",
            json!({ "path": "ENV~1" })
        )));
    }
    if cfg!(windows) && temp.path().join("GIT~1").exists() {
        assert!(is_block(&evaluate(
            &hook,
            "c-short-git",
            "write_file",
            json!({ "path": "GIT~1/hooks/pre-commit", "content": "x" })
        )));
    }

    assert!(is_block(&evaluate(
        &hook,
        "c3",
        "read_file",
        json!({ "path": "../../etc/passwd" })
    )));
    assert!(is_block(&evaluate(
        &hook,
        "c4",
        "bash",
        json!({ "command": "git push --force origin main" })
    )));
    assert!(is_block(&evaluate(
        &hook,
        "c5",
        "bash",
        json!({ "command": "Remove-Item -Force -Recurse ./src" })
    )));
    assert_eq!(
        evaluate(&hook, "c6", "read_file", json!({ "path": "README.md" })),
        HookDecision::allow()
    );
}

#[test]
fn bash_도구는_한글_출력을_깨뜨리지_않고_0이_아닌_종료_코드를_오류로_돌려준다() {
    let temp = tempfile::tempdir().unwrap();
    let bash = BashTool::new(WorkspacePathGuard::new(temp.path()));
    let print_korean = if cfg!(windows) {
        "Write-Output '한글출력_FIT_OK'"
    } else {
        "echo '한글출력_FIT_OK'"
    };

    let ok = bash
        .execute(&args(json!({ "command": print_korean })))
        .unwrap();
    assert!(!ok.is_error, "{}", ok.output);
    assert!(ok.output.contains("한글출력_FIT_OK"), "{}", ok.output);

    let failed = bash.execute(&args(json!({ "command": "exit 7" }))).unwrap();
    assert!(failed.is_error);
    assert!(failed.output.contains("exitCode=7"), "{}", failed.output);
}

#[test]
fn bash_도구는_200KB_대용량_출력에서도_파이프_교착_없이_끝나고_최대_길이로_생략을_표시한다() {
    let temp = tempfile::tempdir().unwrap();
    let bash = BashTool::with_limits(WorkspacePathGuard::new(temp.path()), 10, 500);
    let big = if cfg!(windows) {
        "'x' * 200000"
    } else {
        "python3 -c \"print('x'*200000)\""
    };

    let result = bash.execute(&args(json!({ "command": big }))).unwrap();

    assert!(!result.is_error, "{}", result.output);
    assert!(
        result.output.starts_with("xxxxx"),
        "{}",
        &result.output[..50.min(result.output.len())]
    );
    assert!(result.output.contains("출력 생략됨"));
}

#[test]
fn bash_도구는_제한_시간을_넘긴_명령을_강제로_끝내고_시간_초과_오류를_돌려준다() {
    let temp = tempfile::tempdir().unwrap();
    let bash = BashTool::with_limits(WorkspacePathGuard::new(temp.path()), 5, 1000);
    let sleep = if cfg!(windows) {
        "Start-Sleep -Seconds 10"
    } else {
        "sleep 10"
    };

    let result = bash
        .execute(&args(json!({ "command": sleep, "timeoutSeconds": 1 })))
        .unwrap();

    assert!(result.is_error);
    assert!(
        result.output.contains("제한 시간(1초)을 초과"),
        "{}",
        result.output
    );
}
