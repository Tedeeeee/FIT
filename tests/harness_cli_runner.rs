//! 구독 CLI 프로세스 실행기(CliProcessRunner)가 실제 자식 프로세스를 실행하는 도중 취소 신호를 받았을 때의 정리 동작 테스트.
//! - 제한 시간(60초)을 기다리지 않고 바로 취소 오류로 끝나는지
//! - CLI가 띄운 손자 프로세스까지 함께 끝나는지

#![cfg(windows)]

use std::fs;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use fit::harness::cli::{CliProcessRunner, CliVendor, PromptExecutor};

/// 이름이 `name`이고 명령줄에 `marker`가 들어간 프로세스 ID 목록 (PowerShell 조회 자신은 이름으로 걸러진다).
fn find_processes(name: &str, marker: &str) -> Vec<u32> {
    let script = format!(
        "Get-CimInstance Win32_Process | Where-Object {{ $_.Name -eq '{name}' -and $_.CommandLine -like '*{marker}*' }} | ForEach-Object {{ $_.ProcessId }}"
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .expect("PowerShell 실행");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

fn await_processes(name: &str, marker: &str, timeout: Duration) -> Vec<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        let found = find_processes(name, marker);
        if !found.is_empty() || Instant::now() >= deadline {
            return found;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn await_gone(name: &str, marker: &str, timeout: Duration) -> Vec<u32> {
    let deadline = Instant::now() + timeout;
    loop {
        let found = find_processes(name, marker);
        if found.is_empty() || Instant::now() >= deadline {
            return found;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[test]
fn 실행_중_취소_신호가_오면_제한_시간을_기다리지_않고_cli_프로세스와_손자_프로세스를_바로_정리한다()
{
    let temp = tempfile::tempdir().expect("임시 폴더");
    // ping 패킷 크기(-l)를 이 테스트만의 표식으로 써서 다른 ping 프로세스와 구분한다.
    let marker = format!("-l {} ", 1000 + std::process::id() % 60000);
    let slow_cli = temp.path().join("slow-cli.cmd");
    fs::write(&slow_cli, format!("@ping -n 60 {marker}127.0.0.1 >nul\r\n")).expect("가짜 CLI 작성");
    let cli_marker = temp
        .path()
        .file_name()
        .and_then(|n| n.to_str())
        .expect("임시 폴더 이름")
        .to_string();

    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let runner = CliProcessRunner::new(
        CliVendor::Agy,
        slow_cli.to_str().expect("UTF-8 경로"),
        None,
        Some(temp.path()),
        Duration::from_secs(60),
        Arc::new(move || flag.load(Ordering::SeqCst)),
    );
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(runner.execute_prompt("오래 걸리는 작업"));
    });

    let grandchildren = await_processes("PING.EXE", &marker, Duration::from_secs(15));
    assert!(
        !grandchildren.is_empty(),
        "'ping' 손자 프로세스가 15초 안에 시작되지 않았습니다."
    );
    assert!(
        !find_processes("cmd.exe", &cli_marker).is_empty(),
        "CLI 프로세스(cmd.exe)를 찾지 못했습니다."
    );

    let cancelled_at = Instant::now();
    cancel.store(true, Ordering::SeqCst);
    let outcome = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("10초 안에 실행이 끝나야 합니다");
    let elapsed = cancelled_at.elapsed();

    let error = outcome.expect_err("취소된 실행은 오류여야 합니다");
    assert!(error.contains("취소"), "{error}");
    assert!(
        elapsed < Duration::from_secs(3),
        "취소 후 {elapsed:?} 걸렸습니다"
    );
    assert_eq!(
        await_gone("PING.EXE", &marker, Duration::from_secs(5)),
        Vec::<u32>::new(),
        "손자 프로세스가 남았습니다"
    );
    assert_eq!(
        await_gone("cmd.exe", &cli_marker, Duration::from_secs(5)),
        Vec::<u32>::new(),
        "CLI 프로세스가 남았습니다"
    );
}
