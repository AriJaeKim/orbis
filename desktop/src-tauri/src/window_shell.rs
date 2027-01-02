//! Window lifetime: the tray icon, hide-on-close, later launches and deep links.
//!
//! Closing hides to the tray on Windows and macOS. The webview is hidden with the window so the page reports
//! `document.hidden` and stops polling. The WebView2 memory level is not lowered: the locked `wry` has a setter,
//! but Tauri 2.13 hands out only the raw COM handles, and calling those needs code this crate forbids.
//! Linux has no tray here (a missing appindicator library aborts the process), so closing still quits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Manager, RunEvent, Window, WindowEvent};

use crate::single_instance::Instance;

use crate::origin::MAIN_WINDOW;
/// The page asks for the pending view when it hears this; the event carries no data.
const DEEP_LINK_SCRIPT: &str = "window.dispatchEvent(new Event('orbis:deep-link'))";
/// How often the first process looks for a later launch.
const REQUEST_POLL: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct ShellState {
    pending_view: Mutex<Option<&'static str>>,
    tray_ready: AtomicBool,
}

impl ShellState {
    pub fn new(startup_view: Option<&'static str>) -> Self {
        Self { pending_view: Mutex::new(startup_view), tray_ready: AtomicBool::new(false) }
    }

    fn set_view(&self, view: &'static str) {
        *self.pending_view.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(view);
    }

    fn take_view(&self) -> Option<&'static str> {
        self.pending_view.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take()
    }
}

/// The view a deep link asked for, once.
#[tauri::command]
pub fn take_deep_link(state: tauri::State<'_, ShellState>) -> Option<&'static str> {
    state.take_view()
}

pub fn setup(app: &tauri::App, instance: Instance) {
    #[cfg(any(windows, target_os = "macos"))]
    if build_tray(app).is_ok() {
        app.state::<ShellState>().tray_ready.store(true, Ordering::Relaxed);
    }
    if instance.guards() {
        let handle = app.handle().clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(REQUEST_POLL);
            let Some(request) = instance.take_request() else { continue };
            show_main(&handle);
            if let Some(view) = request.view {
                open_view(&handle, view);
            }
        });
    }
}

// The ESTOP entry opens the local confirmation controls. A tray click never resumes work.
#[cfg(any(windows, target_os = "macos", test))]
const TRAY: [(&str, &str); 6] = [
    ("home", "Now"),
    ("chats", "Chat"),
    ("work", "Work"),
    ("system", "System"),
    ("estop", "ESTOP?"),
    ("quit", "Quit"),
];

#[cfg(any(windows, target_os = "macos"))]
fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    // Without an icon the tray entry is invisible, so closing must not hide the window.
    let icon = app.default_window_icon().cloned().ok_or(tauri::Error::InvalidWindowHandle)?;
    let menu = Menu::new(app)?;
    for (id, label) in TRAY {
        menu.append(&MenuItem::with_id(app, id, label, true, None::<&str>)?)?;
    }
    TrayIconBuilder::new()
        .icon(icon)
        .tooltip("Orbis")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            if let Some((view, _)) = TRAY.into_iter().find(|(id, _)| *id == event.id().as_ref()) {
                if view == "quit" {
                    app.exit(0);
                } else {
                    show_main(app);
                    open_view(app, view);
                }
            }
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

pub fn show_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else { return };
    let _ = window.as_ref().show();
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

fn open_view(app: &AppHandle, view: &'static str) {
    app.state::<ShellState>().set_view(view);
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.eval(DEEP_LINK_SCRIPT);
    }
}

pub fn on_window_event(window: &Window, event: &WindowEvent) {
    let WindowEvent::CloseRequested { api, .. } = event else { return };
    let app = window.app_handle();
    if window.label() != MAIN_WINDOW || !app.state::<ShellState>().tray_ready.load(Ordering::Relaxed) {
        return;
    }
    let Some(main) = app.get_webview_window(MAIN_WINDOW) else { return };
    // If the window cannot be hidden, let the close go through.
    if main.hide().is_ok() {
        api.prevent_close();
        let _ = main.as_ref().hide();
    }
}

pub fn on_run_event(app: &AppHandle, event: RunEvent) {
    // Runs after tray Quit's `app.exit`. Blocks briefly while the owner session is revoked.
    if matches!(event, RunEvent::Exit) {
        crate::human_ipc::on_exit(app);
    }
    // Clicking the Dock icon brings back a hidden window.
    #[cfg(target_os = "macos")]
    if let RunEvent::Reopen { .. } = event {
        show_main(app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_routes_are_fixed_and_estop_is_not_an_external_link() {
        assert_eq!(TRAY.map(|entry| entry.0), ["home", "chats", "work", "system", "estop", "quit"]);
        assert_eq!(crate::deep_link::parse("orbis://view/estop"), None);
    }

    #[test]
    fn a_pending_view_is_delivered_once() {
        let state = ShellState::new(Some("graph"));
        assert_eq!(state.take_view(), Some("graph"));
        assert_eq!(state.take_view(), None);
        state.set_view("panels");
        assert_eq!(state.take_view(), Some("panels"));
    }
}
