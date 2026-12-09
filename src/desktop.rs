//! 데스크톱 창: 관제실 화면을 브라우저 탭이 아니라 FIT 자기 창에 띄운다 ([ADR-0004](../docs/adr/0004-desktop-window.md)).
//! - 창은 `tao`, 화면은 `wry`(Windows는 WebView2)로 그린다. Tauri가 안에서 쓰는 것과 같은 라이브러리다.
//! - 창 안의 화면은 로컬 관제실 서버(`http://127.0.0.1:<포트>`)를 그대로 연다. 화면 코드는 브라우저 때와 같다.
//! - Windows 기본 제목줄은 끄고, 화면(`ui/index.html`)이 그린 제목줄을 쓴다.
//!   화면이 `window.ipc`로 보내는 정해진 말(`drag`·`minimize`·`maximize`·`close`·`pick-folder`)만 받아 창을 움직인다.
//! - `pick-folder`: Windows 폴더 고르기 창을 FIT 창 위에 띄우고, 고른 경로(취소면 null)를 `window.fitFolderPicked`로 돌려준다.
//! - 창 이벤트 루프는 메인 스레드에서 돌아야 해서, 이 함수는 창이 닫힐 때까지 돌아오지 않는다.
//!   창을 닫으면 프로세스가 끝나고, 터미널 세션의 CLI 프로세스는 Job Object가 함께 정리한다.

use std::path::PathBuf;

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
#[cfg(windows)]
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Icon, Theme, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

/// 화면 바탕색(`ui/index.html`의 `--bg`). 창이 뜰 때 흰 화면이 번쩍이지 않게 창과 WebView에도 칠한다.
const BACKGROUND: (u8, u8, u8, u8) = (15, 14, 13, 255);

/// 화면의 제목줄이 창에 요청하는 일
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowRequest {
    /// 제목줄을 눌러 끌면 창을 옮긴다
    Drag,
    Minimize,
    /// 최대화 ↔ 원래 크기
    ToggleMaximize,
    Close,
    /// 프로젝트로 추가할 폴더 고르기
    PickFolder,
}

impl WindowRequest {
    fn parse(message: &str) -> Option<Self> {
        match message {
            "drag" => Some(Self::Drag),
            "minimize" => Some(Self::Minimize),
            "maximize" => Some(Self::ToggleMaximize),
            "close" => Some(Self::Close),
            "pick-folder" => Some(Self::PickFolder),
            _ => None,
        }
    }
}

pub fn run(url: &str) -> Result<(), String> {
    let event_loop = EventLoopBuilder::<WindowRequest>::with_user_event().build();
    let builder = WindowBuilder::new()
        .with_title("FIT 관제실")
        .with_inner_size(LogicalSize::new(1440.0, 920.0))
        .with_min_inner_size(LogicalSize::new(900.0, 600.0))
        // 기본 제목줄 대신 화면이 그린 제목줄을 쓴다.
        .with_decorations(false)
        .with_theme(Some(Theme::Dark))
        .with_background_color(BACKGROUND)
        // Alt+Tab·작업 관리자 등에 보이는 작은 아이콘: FIT 마크
        .with_window_icon(mark_icon(32));
    // 작업 표시줄의 큰 아이콘은 따로 주고, 제목줄이 없어도 창 그림자·가장자리 크기 조절은 남긴다.
    #[cfg(windows)]
    let builder = builder
        .with_taskbar_icon(mark_icon(128))
        .with_undecorated_shadow(true);
    let window = builder
        .build(&event_loop)
        .map_err(|e| format!("창을 만들지 못했습니다: {e}"))?;

    let proxy = event_loop.create_proxy();
    let mut context = WebContext::new(webview_data_dir());
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_url(url)
        .with_background_color(BACKGROUND)
        .with_focused(true)
        .with_ipc_handler(move |request| {
            // 정해진 말이 아니면 무시한다.
            if let Some(message) = WindowRequest::parse(request.body()) {
                let _ = proxy.send_event(message);
            }
        })
        .build(&window)
        .map_err(|e| {
            format!(
                "화면(WebView)을 만들지 못했습니다. Windows는 WebView2 런타임이 필요합니다: {e}"
            )
        })?;

    event_loop.run(move |event, _, control_flow| {
        // 창·화면·저장소 맥락이 루프와 함께 살아 있도록 붙잡아 둔다.
        let _ = &context;
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(WindowRequest::Close) => *control_flow = ControlFlow::Exit,
            Event::UserEvent(WindowRequest::Drag) => {
                let _ = window.drag_window();
            }
            Event::UserEvent(WindowRequest::Minimize) => window.set_minimized(true),
            Event::UserEvent(WindowRequest::ToggleMaximize) => {
                window.set_maximized(!window.is_maximized())
            }
            Event::UserEvent(WindowRequest::PickFolder) => {
                // 창 위에 뜨는 모달 대화상자라 고를 때까지 이 루프는 기다린다.
                let picked = rfd::FileDialog::new()
                    .set_title("프로젝트로 추가할 폴더 고르기")
                    .set_parent(&window)
                    .pick_folder()
                    .map(|path| path.to_string_lossy().into_owned());
                let value = serde_json::to_string(&picked).unwrap_or_else(|_| "null".into());
                let _ = webview.evaluate_script(&format!(
                    "window.fitFolderPicked && window.fitFolderPicked({value})"
                ));
            }
            // 크기가 바뀌면 최대화 여부를 화면에 알려 제목줄 단추 그림을 맞춘다.
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => {
                let script = format!(
                    "window.fitWindowState && window.fitWindowState({})",
                    window.is_maximized()
                );
                let _ = webview.evaluate_script(&script);
            }
            _ => {}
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
