//! FIT 관제실 실행 파일: 설정을 읽고 어댑터를 조립해 로컬 웹 관제실을 띄운다.
//! 사용법: fit [--config <fit.toml 경로>] [--port <포트>]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use fit::control::config::FitConfig;
use fit::control::terminal::TerminalRegistry;
use fit::control::web;
use fit::harness::log::JsonlEventLogger;
use tracing_subscriber::EnvFilter;

struct Args {
    config: Option<PathBuf>,
    port: Option<u16>,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        config: None,
        port: None,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--config" => {
                args.config = Some(
                    iter.next()
                        .ok_or("--config 뒤에 경로가 필요합니다.")?
                        .into(),
                )
            }
            "--port" => {
                let value = iter.next().ok_or("--port 뒤에 포트 번호가 필요합니다.")?;
                args.port = Some(
                    value
                        .parse()
                        .map_err(|_| format!("올바른 포트 번호가 아닙니다: {value}"))?,
                );
            }
            "-h" | "--help" => {
                return Err("사용법: fit [--config <fit.toml 경로>] [--port <포트>]".to_string());
            }
            other => return Err(format!("알 수 없는 인자입니다: {other}")),
        }
    }
    Ok(args)
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let args = parse_args()?;
    let (config, source) = FitConfig::load(args.config.as_deref())?;
    let port = args.port.unwrap_or(config.server.port);
    let address: SocketAddr = format!("{}:{port}", config.server.address)
        .parse()
        .map_err(|e| {
            format!(
                "서버 주소가 올바르지 않습니다 ({}:{port}): {e}",
                config.server.address
            )
        })?;

    let logger = Arc::new(JsonlEventLogger::new(&config.log_dir()));
    let terminals = TerminalRegistry::new();
    let mut adapters = config.build_adapters();
    match config.build_terminal_adapters(terminals.clone()) {
        Ok(extra) => adapters.extend(extra),
        Err(e) => tracing::warn!("터미널 세션을 끄고 시작합니다: {e}"),
    }
    let app = web::build_app_with_terminals(adapters, logger, terminals);
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|e| format!("{address}에서 서버를 열지 못했습니다: {e}"))?;

    tracing::info!("설정: {source}");
    tracing::info!("워크스페이스: {}", config.workspace_root().display());
    tracing::info!("FIT 관제실: http://{address}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| format!("서버 실행 중 오류: {e}"))
}
