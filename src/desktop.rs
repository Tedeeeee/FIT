//! 데스크톱 창: 관제실 화면을 브라우저 탭이 아니라 FIT 자기 창에 띄운다 ([ADR-0004](../docs/adr/0004-desktop-window.md)).
//! - 창은 `tao`, 화면은 `wry`(Windows는 WebView2)로 그린다. Tauri가 안에서 쓰는 것과 같은 라이브러리다.
//! - 창 안의 화면은 로컬 관제실 서버(`http://127.0.0.1:<포트>`)를 그대로 연다. 화면 코드는 브라우저 때와 같다.
//! - 창 이벤트 루프는 메인 스레드에서 돌아야 해서, 이 함수는 창이 닫힐 때까지 돌아오지 않는다.
//!   창을 닫으면 프로세스가 끝나고, 터미널 세션의 CLI 프로세스는 Job Object가 함께 정리한다.

use std::path::PathBuf;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
#[cfg(windows)]
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Icon, Theme, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

/// 화면 바탕색(`ui/index.html`의 `--bg`). 창이 뜰 때 흰 화면이 번쩍이지 않게 창과 WebView에도 칠한다.
const BACKGROUND: (u8, u8, u8, u8) = (15, 14, 13, 255);

pub fn run(url: &str) -> Result<(), String> {
    let event_loop = EventLoop::new();
    let builder = WindowBuilder::new()
        .with_title("FIT 관제실")
        .with_inner_size(LogicalSize::new(1440.0, 920.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        // 화면이 어두운 테마라 창 제목줄도 어둡게 맞춘다 (Windows는 시스템 다크 제목줄).
        .with_theme(Some(Theme::Dark))
        .with_background_color(BACKGROUND)
        // 제목줄의 작은 아이콘: FIT 마크
        .with_window_icon(mark_icon(32));
    // 작업 표시줄·Alt+Tab의 큰 아이콘은 Windows에서 따로 준다.
    #[cfg(windows)]
    let builder = builder.with_taskbar_icon(mark_icon(128));
    let window = builder
        .build(&event_loop)
        .map_err(|e| format!("창을 만들지 못했습니다: {e}"))?;

    let mut context = WebContext::new(webview_data_dir());
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(url)
        .with_background_color(BACKGROUND)
        .with_focused(true)
        .build(&window)
        .map_err(|e| {
            format!(
                "화면(WebView)을 만들지 못했습니다. Windows는 WebView2 런타임이 필요합니다: {e}"
            )
        })?;

    event_loop.run(move |event, _, control_flow| {
        // 창·화면·저장소 맥락이 루프와 함께 살아 있도록 붙잡아 둔다.
        let _ = (&window, &webview, &context);
        *control_flow = ControlFlow::Wait;
        if let Event::WindowEvent {
            event: WindowEvent::CloseRequested,
            ..
        } = event
        {
            *control_flow = ControlFlow::Exit;
        }
    })
}

/// FIT 마크 아이콘. 그리지 못하면(일어날 일은 없지만) 기본 아이콘으로 둔다.
fn mark_icon(size: u32) -> Option<Icon> {
    Icon::from_rgba(fit::brand::mark_rgba(size), size, size).ok()
}

/// 화면 저장소(쿠키·캐시) 폴더. 실행 파일 옆을 어지럽히지 않게 사용자 로컬 앱 데이터 아래에 둔다.
fn webview_data_dir() -> Option<PathBuf> {
    fit::control::config::fit_data_dir()
        .ok()
        .map(|dir| dir.join("webview"))
}
