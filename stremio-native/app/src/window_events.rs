use crate::{AppModel, AppModelField, MainWindow};
use core_env::DesktopEnv;
use slint::winit_030::{EventResult, winit};
use std::{
    cell::Cell,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use stremio_core::runtime::{
    Runtime, RuntimeAction,
    msg::{Action, ActionCtx, ActionStreamingServer, CreateTorrentArgs},
};

const FOCUS_SYNC_DEBOUNCE: Duration = Duration::from_secs(2);

fn dispatch_focus_sync(runtime: &Runtime<DesktopEnv, AppModel>) {
    for action in [
        ActionCtx::PullAddonsFromAPI,
        ActionCtx::PullUserFromAPI { token: None },
        ActionCtx::SyncLibraryWithAPI,
        ActionCtx::PullNotifications,
    ] {
        runtime.dispatch(RuntimeAction {
            field: Some(AppModelField::Ctx),
            action: Action::Ctx(action),
        });
    }
}

fn is_torrent(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"))
}

fn import_torrent(runtime: Arc<Runtime<DesktopEnv, AppModel>>, path: PathBuf) {
    tokio::spawn(async move {
        let display_path = path.display().to_string();
        let read_result = tokio::task::spawn_blocking(move || std::fs::read(path)).await;
        match read_result {
            Ok(Ok(bytes)) => {
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::StreamingServer),
                    action: Action::StreamingServer(ActionStreamingServer::CreateTorrent(
                        CreateTorrentArgs::File(bytes),
                    )),
                });
                tracing::info!(path = %display_path, "torrent file imported from window drop");
            }
            Ok(Err(error)) => {
                tracing::warn!(path = %display_path, %error, "failed to read dropped torrent file");
            }
            Err(error) => {
                tracing::warn!(path = %display_path, %error, "torrent import task stopped");
            }
        }
    });
}

pub fn install(ui: &MainWindow, runtime: Arc<Runtime<DesktopEnv, AppModel>>) {
    #[cfg(target_os = "windows")]
    install_fullscreen_reflow(ui);

    let last_focus_sync = Cell::new(Instant::now());
    crate::window_hooks::register(ui, move |_window, event| {
        match event {
            winit::event::WindowEvent::Focused(true)
                if last_focus_sync.get().elapsed() >= FOCUS_SYNC_DEBOUNCE =>
            {
                last_focus_sync.set(Instant::now());
                dispatch_focus_sync(&runtime);
            }
            winit::event::WindowEvent::DroppedFile(path) if is_torrent(path) => {
                import_torrent(runtime.clone(), path.clone());
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

#[cfg(target_os = "windows")]
fn install_fullscreen_reflow(ui: &MainWindow) {
    use slint::{ComponentHandle, Timer, TimerMode, winit_030::WinitWindowAccessor};
    use winit::{
        event::{ElementState, WindowEvent},
        keyboard::{Key, ModifiersState, NamedKey},
        window::Fullscreen,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    };

    let weak = ui.as_weak();
    let reflow = Timer::default();
    let modifiers = Cell::new(ModifiersState::empty());
    crate::window_hooks::register(ui, move |window, event| {
        match event {
            WindowEvent::ModifiersChanged(update) => modifiers.set(update.state()),
            WindowEvent::Focused(false) => modifiers.set(ModifiersState::empty()),
            WindowEvent::KeyboardInput { event, .. } if window.is_fullscreen() => {
                let keys = modifiers.get();
                let app_shortcut = keys == (ModifiersState::CONTROL | ModifiersState::SHIFT)
                    && weak.upgrade().is_some_and(|ui| !ui.get_text_input_focused());
                if app_shortcut || keys == (ModifiersState::SUPER | ModifiersState::SHIFT)
                {
                    let forward = match &event.logical_key {
                        Key::Named(NamedKey::ArrowLeft) => Some(false),
                        Key::Named(NamedKey::ArrowRight) => Some(true),
                        _ => None,
                    };
                    if let Some(forward) = forward
                        && event.state == ElementState::Pressed
                    {
                        if !event.repeat {
                            let _ = window.with_winit_window(|native| move_fullscreen(native, forward));
                        }
                        return EventResult::PreventDefault;
                    }
                }
            }
            _ => {}
        }
        if window.is_fullscreen() && matches!(event, WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }) {
            let weak = weak.clone();
            // Windows can send move, DPI and size messages in different orders.
            reflow.start(TimerMode::SingleShot, Duration::from_millis(75), move || {
                let Some(ui) = weak.upgrade() else { return };
                let window = ui.window();
                let _ = window.with_winit_window(|native| {
                    if !matches!(native.fullscreen(), Some(Fullscreen::Borderless(_)))
                        || native.is_minimized() == Some(true)
                    {
                        return;
                    }
                    let Some(monitor) = native.current_monitor() else { return };
                    let target = monitor.size();
                    let origin = monitor.position();
                    if let Some(hwnd) = crate::window_style::window_hwnd(native)
                        && let (Ok(width), Ok(height)) = (i32::try_from(target.width), i32::try_from(target.height))
                        && width > 0 && height > 0
                        && (native.outer_position().ok() != Some(origin) || native.inner_size() != target)
                    {
                        // The live handle belongs to this window on the UI thread.
                        let moved = unsafe {
                            SetWindowPos(hwnd as _, std::ptr::null_mut(), origin.x, origin.y, width, height,
                                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER)
                        };
                        if moved == 0 {
                            tracing::warn!(x = origin.x, y = origin.y, width, height,
                                "Windows did not apply fullscreen monitor bounds");
                        }
                    }
                    let actual = native.inner_size();
                    if actual.width == 0 || actual.height == 0 { return; }
                    // A DPI-only change does not necessarily emit a native resize.
                    let size = slint::PhysicalSize::new(actual.width, actual.height).to_logical(window.scale_factor());
                    let _ = window.try_dispatch_event(slint::platform::WindowEvent::Resized { size });
                    window.request_redraw();
                    tracing::debug!(width = actual.width, height = actual.height,
                        scale = window.scale_factor(), "fullscreen display layout refreshed");
                });
            });
        }
        EventResult::Propagate
    });
}

#[cfg(target_os = "windows")]
fn move_fullscreen(window: &winit::window::Window, forward: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
    };
    use winit::window::Fullscreen;

    if !matches!(window.fullscreen(), Some(Fullscreen::Borderless(_)))
        || window.is_minimized() == Some(true)
    {
        return;
    }
    let Some(current) = window.current_monitor() else { return };
    let mut monitors = window.available_monitors().collect::<Vec<_>>();
    if monitors.len() < 2 { return; }
    monitors.sort_by_key(|monitor| {
        let origin = monitor.position();
        let size = monitor.size();
        (i64::from(origin.x) * 2 + i64::from(size.width), i64::from(origin.y) * 2 + i64::from(size.height))
    });
    let Some(index) = monitors.iter().position(|monitor| *monitor == current) else { return };
    let next = if forward { (index + 1) % monitors.len() } else { (index + monitors.len() - 1) % monitors.len() };
    let target = &monitors[next];
    let origin = target.position();
    let size = target.size();
    let Some(hwnd) = crate::window_style::window_hwnd(window) else { return };
    let (Ok(width), Ok(height)) = (i32::try_from(size.width), i32::try_from(size.height)) else { return };
    // Keep winit's fullscreen state and move the live window in physical pixels.
    // A monitor change feeds back through the normal move/DPI reflow handler.
    if unsafe {
        SetWindowPos(hwnd as _, std::ptr::null_mut(), origin.x, origin.y, width, height,
            SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER)
    } == 0 {
        tracing::warn!(x = origin.x, y = origin.y, "could not move fullscreen window to the next monitor");
    }
}

#[cfg(test)]
mod tests {
    use super::is_torrent;
    use std::path::Path;

    #[test]
    fn recognizes_torrent_extension_case_insensitively() {
        assert!(is_torrent(Path::new("movie.torrent")));
        assert!(is_torrent(Path::new("show.TORRENT")));
        assert!(!is_torrent(Path::new("video.mp4")));
    }
}
