//! 데스크톱 창: 관제실 화면을 브라우저 탭이 아니라 FIT 자기 창에 띄운다 ([ADR-0004](../docs/adr/0004-desktop-window.md)).
//! - 창은 `tao`, 화면은 `wry`(Windows는 WebView2)로 그린다. Tauri가 안에서 쓰는 것과 같은 라이브러리다.
//! - 창 안의 화면은 로컬 관제실 서버(`http://127.0.0.1:<포트>`)를 그대로 연다. 화면 코드는 브라우저 때와 같다.
//! - Windows 기본 제목줄은 끄고, 화면(`ui/index.html`)이 그린 제목줄을 쓴다.
//!   화면이 `window.ipc`로 보내는 정해진 말(`drag`·`minimize`·`maximize`·`close`·`pick-folder`)만 받아 창을 움직인다.
//! - `pick-folder`: Windows 폴더 고르기 창을 FIT 창 위에 띄우고, 고른 경로(취소면 null)를 `window.fitFolderPicked`로 돌려준다.
//! - 창 이벤트 루프는 메인 스레드에서 돌아야 해서, 이 함수는 FIT가 끝날 때까지 돌아오지 않는다.
//! - 트레이 상주 ([ADR-0013](../docs/adr/0013-tray-and-open-sessions.md), Windows): 창을 닫으면(× · Alt+F4 · 화면 제목줄)
//!   창만 숨기고 서버·세션·오케스트레이션은 뒤에서 계속 돈다. 트레이 아이콘(FIT 마크)을 누르면 창이 다시 뜨고,
//!   트레이 메뉴의 `완전 종료`를 골라야 프로세스가 끝난다 (터미널 세션의 CLI는 Job Object가 함께 정리한다).
//!   트레이를 만들지 못하면 예전처럼 창을 닫을 때 끝난다.
//! - 같은 데이터 폴더로 FIT를 또 켜면 그 실행이 신호를 보내고(`instance`), 이 창이 다시 뜬다.

use std::path::PathBuf;

use fit::instance::InstanceGuard;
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
    /// 숨긴 창을 다시 보여 준다 (트레이 아이콘·메뉴, 또는 FIT를 또 켰을 때). 화면은 보내지 않는다.
    Show,
    /// 완전 종료 (트레이 메뉴). 화면은 보내지 않는다.
    Quit,
}

/// 창을 닫으려 할 때 할 일.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseAction {
    /// 트레이로 숨긴다 (뒤에서 계속 돈다).
    Hide,
    /// 끝낸다 (트레이가 없을 때만 — 숨기면 다시 열 길이 없다).
    Exit,
}

fn close_action(has_tray: bool) -> CloseAction {
    if has_tray {
        CloseAction::Hide
    } else {
        CloseAction::Exit
    }
}

/// 완전 종료 전에 물을 말. 살아 있는 터미널이 없으면 묻지 않는다.
fn quit_question(alive_terminals: usize) -> Option<String> {
    (alive_terminals > 0).then(|| {
        format!(
            "돌고 있는 터미널 {alive_terminals}개도 같이 꺼져요. 완전 종료할까요?\n\n닫지 않은 세션은 다시 켜면 사이드바에 남아 있어 이어 갈 수 있어요."
        )
    })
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

/// - `instance`: 먼저 뜬 FIT의 자리. FIT를 또 켰을 때 창을 보여 달라는 신호를 여기서 기다린다.
/// - `alive_terminals`: 지금 살아 있는 터미널 수 (완전 종료 확인에 쓴다).
pub fn run(
    url: &str,
    instance: Option<InstanceGuard>,
    alive_terminals: impl Fn() -> usize + 'static,
) -> Result<(), String> {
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
    #[cfg(windows)]
    let tray = build_tray(proxy.clone())
        .inspect_err(|e| {
            tracing::warn!("트레이 아이콘을 만들지 못해 창을 닫으면 FIT가 끝나요: {e}")
        })
        .ok();
    #[cfg(not(windows))]
    let tray: Option<()> = None;
    let has_tray = tray.is_some();
    if let Some(instance) = instance {
        let show = proxy.clone();
        std::thread::spawn(move || {
            while instance.wait_show(None) {
                let _ = show.send_event(WindowRequest::Show);
            }
        });
    }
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
        // 창·화면·저장소 맥락과 트레이 아이콘이 루프와 함께 살아 있도록 붙잡아 둔다.
        let _ = (&context, &tray);
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            }
            | Event::UserEvent(WindowRequest::Close) => match close_action(has_tray) {
                CloseAction::Hide => window.set_visible(false),
                CloseAction::Exit => *control_flow = ControlFlow::Exit,
            },
            Event::UserEvent(WindowRequest::Show) => {
                window.set_visible(true);
                window.set_minimized(false);
                window.set_focus();
            }
            Event::UserEvent(WindowRequest::Quit) => {
                let confirmed = quit_question(alive_terminals()).is_none_or(|question| {
                    let dialog = rfd::MessageDialog::new()
                        .set_level(rfd::MessageLevel::Warning)
                        .set_title("FIT 완전 종료")
                        .set_description(question)
                        .set_buttons(rfd::MessageButtons::YesNo);
                    // 창이 숨어 있으면 부모 없이 띄운다 (숨은 창 뒤로 가지 않게).
                    let dialog = if window.is_visible() {
                        dialog.set_parent(&window)
                    } else {
                        dialog
                    };
                    dialog.show() == rfd::MessageDialogResult::Yes
                });
                if confirmed {
                    *control_flow = ControlFlow::Exit;
                }
            }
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

/// 트레이 아이콘(FIT 마크)과 메뉴(`FIT 열기` / `완전 종료`). 왼쪽 클릭·두 번 클릭은 창 보이기, 오른쪽 클릭은 메뉴.
#[cfg(windows)]
fn build_tray(
    proxy: tao::event_loop::EventLoopProxy<WindowRequest>,
) -> Result<tray_icon::TrayIcon, String> {
    use std::sync::Mutex;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let open = MenuItem::new("FIT 열기", true, None);
    let quit = MenuItem::new("완전 종료", true, None);
    let menu = Menu::new();
    menu.append_items(&[&open, &PredefinedMenuItem::separator(), &quit])
        .map_err(|e| e.to_string())?;
    let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
    let menu_proxy = Mutex::new(proxy.clone());
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let request = if event.id == open_id {
            WindowRequest::Show
        } else if event.id == quit_id {
            WindowRequest::Quit
        } else {
            return;
        };
        let proxy = menu_proxy.lock().unwrap_or_else(|e| e.into_inner());
        let _ = proxy.send_event(request);
    })));
    let click_proxy = Mutex::new(proxy);
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let show = matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            }
        );
        if show {
            let proxy = click_proxy.lock().unwrap_or_else(|e| e.into_inner());
            let _ = proxy.send_event(WindowRequest::Show);
        }
    }));
    let icon =
        tray_icon::Icon::from_rgba(fit::brand::mark_rgba(32), 32, 32).map_err(|e| e.to_string())?;
    TrayIconBuilder::new()
        .with_tooltip("FIT 관제실")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())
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

#[cfg(test)]
mod tests {
    use super::{CloseAction, WindowRequest, close_action, quit_question};

    #[test]
    fn 창을_닫으면_트레이가_있을_때는_숨기고_없으면_예전처럼_끝낸다() {
        assert_eq!(close_action(true), CloseAction::Hide);
        assert_eq!(close_action(false), CloseAction::Exit);
    }

    #[test]
    fn 완전_종료는_살아_있는_터미널이_있을_때만_몇_개가_꺼지는지_묻는다() {
        assert_eq!(quit_question(0), None);
        let question = quit_question(3).unwrap();
        assert!(question.contains("터미널 3개"), "{question}");
        assert!(question.contains("이어 갈 수 있어요"), "{question}");
    }

    #[test]
    fn 화면은_창_보이기와_완전_종료를_보낼_수_없다() {
        assert_eq!(WindowRequest::parse("close"), Some(WindowRequest::Close));
        assert_eq!(WindowRequest::parse("show"), None);
        assert_eq!(WindowRequest::parse("quit"), None);
    }
}
