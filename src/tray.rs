//! System-tray icon (Windows notification area) with a small context menu.
//!
//! The tray icon lives on the UI thread for the whole app lifetime. Menu and
//! click events are delivered through global handlers installed once at
//! startup. Each handler performs the native window action immediately (a
//! hidden window may never receive another egui frame), then forwards a
//! [`TrayCommand`] so the UI can sync its own visibility state on the next
//! frame. `Context::request_repaint` is best-effort only and is not relied on
//! while the window is hidden.
//!
//! Left-click shows the window; right-click opens the menu with
//! show / hide / quit.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Graceful-quit window before the native fallback terminates the process.
///
/// The UI normally handles `WM_CLOSE` well before this; 750 ms keeps the
/// "Quit" action visibly immediate while still allowing eframe to save state.
const QUIT_FALLBACK: Duration = Duration::from_millis(750);

/// Menu item ids (kept stable — they are what `MenuEvent` reports back).
const MENU_SHOW: &str = "wslc-show";
const MENU_HIDE: &str = "wslc-hide";
const MENU_QUIT: &str = "wslc-quit";

/// A user intent coming from the tray icon or its menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    HideWindow,
    Quit,
}

/// Map a native menu id to an app command. Separated from the event handler so
/// the id table can be tested without a notification-area icon.
pub fn command_for_menu_id(id: &str) -> Option<TrayCommand> {
    match id {
        MENU_SHOW => Some(TrayCommand::ShowWindow),
        MENU_HIDE => Some(TrayCommand::HideWindow),
        MENU_QUIT => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// Owns the tray icon; dropping it removes the icon from the notification area.
pub struct Tray {
    _icon: TrayIcon,
    rx: mpsc::Receiver<TrayCommand>,
    hwnd: Arc<AtomicIsize>,
    quit_requested: Arc<AtomicBool>,
}

impl Tray {
    /// Install the notification-area icon and menu.
    ///
    /// Returns `None` when the platform refuses (rare) — the app then simply
    /// runs without a tray instead of failing to start.
    pub fn install(ctx: egui::Context) -> Option<Self> {
        let menu = Menu::new();
        let show = MenuItem::with_id(MENU_SHOW, "Show window", true, None);
        let hide = MenuItem::with_id(MENU_HIDE, "Hide window", true, None);
        let quit = MenuItem::with_id(MENU_QUIT, "Quit", true, None);
        let separator = PredefinedMenuItem::separator();
        menu.append_items(&[&show, &hide, &separator, &quit]).ok()?;

        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("wslc-desktop")
            // Left click is handled by us (show the window); the menu stays on
            // right click only.
            .with_menu_on_left_click(false);
        if let Some(icon) = tray_icon_data() {
            builder = builder.with_icon(icon);
        }
        let icon = builder.build().ok()?;

        let (tx, rx) = mpsc::channel();
        let hwnd = Arc::new(AtomicIsize::new(0));
        let quit_requested = Arc::new(AtomicBool::new(false));

        let menu_tx = tx.clone();
        let menu_ctx = ctx.clone();
        let menu_hwnd = hwnd.clone();
        let menu_quit = quit_requested.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let Some(command) = command_for_menu_id(event.id().0.as_str()) else {
                return;
            };
            match command {
                TrayCommand::ShowWindow => show_window_native(&menu_hwnd),
                TrayCommand::HideWindow => hide_window_native(&menu_hwnd),
                TrayCommand::Quit => {
                    // Set the flag before posting WM_CLOSE: the close handler
                    // in `App::update` must see an intentional quit, not the
                    // close-to-tray path. Posting the message directly also
                    // wakes a hidden window's message loop, so there is no need
                    // to show the window first (which would flash it on screen).
                    menu_quit.store(true, Ordering::SeqCst);
                    close_window_native(&menu_hwnd);
                    // Last-resort exit if the UI loop never wakes or never
                    // processes Close. Keep this short: a hidden window may
                    // never run another frame, and a multi-second delay looks
                    // like a stuck process in Task Manager.
                    std::thread::spawn(|| {
                        std::thread::sleep(QUIT_FALLBACK);
                        std::process::exit(0);
                    });
                }
            }
            let _ = menu_tx.send(command);
            menu_ctx.request_repaint();
        }));

        let icon_tx = tx;
        let icon_ctx = ctx.clone();
        let icon_hwnd = hwnd.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window_native(&icon_hwnd);
                let _ = icon_tx.send(TrayCommand::ShowWindow);
                icon_ctx.request_repaint();
            }
        }));

        Some(Self {
            _icon: icon,
            rx,
            hwnd,
            quit_requested,
        })
    }

    /// Remember the main window handle on the first frame, so menu callbacks
    /// can restore/close the native window even while egui is idle.
    pub fn set_window_handle(&self, hwnd: isize) {
        if hwnd != 0 {
            self.hwnd.store(hwnd, Ordering::SeqCst);
        }
    }

    /// Drain pending tray commands (never blocks). Callbacks already requested
    /// a repaint, so this is normally reached on the frame they woke.
    pub fn drain(&self) -> Vec<TrayCommand> {
        self.rx.try_iter().collect()
    }

    /// Consume a pending quit request raised by the native menu callback.
    pub fn take_quit_requested(&self) -> bool {
        self.quit_requested.swap(false, Ordering::SeqCst)
    }

    /// Restore the native window immediately (also used by the silent-start
    /// hide path so the window does not stay minimized).
    pub fn show_window(&self) {
        show_window_native(&self.hwnd);
    }

    /// Hide the native window immediately.
    pub fn hide_window(&self) {
        hide_window_native(&self.hwnd);
    }
}

#[cfg(windows)]
mod native {
    use std::sync::atomic::{AtomicIsize, Ordering};

    const SW_MINIMIZE: i32 = 6;
    const SW_RESTORE: i32 = 9;
    const WM_CLOSE: u32 = 0x0010;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;

    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(hwnd: isize, command: i32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn PostMessageW(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> i32;
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
        fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }

    /// Switch the native window between taskbar app and tray-only tool window.
    ///
    /// eframe's glow backend busy-loops at ~100% of one core when the window is
    /// hidden with `ShowWindow(SW_HIDE)` / `ViewportCommand::Visible(false)`.
    /// Minimizing keeps the event loop reactive at well under 1%, and
    /// `WS_EX_TOOLWINDOW` removes the taskbar entry so the user only sees the
    /// tray icon. `SWP_FRAMECHANGED` makes Windows apply the style immediately.
    fn set_tool_window(hwnd: isize, tool: bool) {
        let mut ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        ex = if tool {
            (ex | WS_EX_TOOLWINDOW) & !WS_EX_APPWINDOW
        } else {
            (ex & !WS_EX_TOOLWINDOW) | WS_EX_APPWINDOW
        };
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
            SetWindowPos(
                hwnd,
                0,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }

    pub fn show_window(hwnd: &AtomicIsize) {
        let hwnd = hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                set_tool_window(hwnd, false);
                // SW_RESTORE both shows a hidden window and un-minimizes it.
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
    }

    pub fn hide_window(hwnd: &AtomicIsize) {
        let hwnd = hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                set_tool_window(hwnd, true);
                ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }

    pub fn close_window(hwnd: &AtomicIsize) {
        let hwnd = hwnd.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }
}

#[cfg(not(windows))]
mod native {
    use std::sync::atomic::AtomicIsize;
    pub fn show_window(_hwnd: &AtomicIsize) {}
    pub fn hide_window(_hwnd: &AtomicIsize) {}
    pub fn close_window(_hwnd: &AtomicIsize) {}
}

fn show_window_native(hwnd: &AtomicIsize) {
    native::show_window(hwnd);
}

fn hide_window_native(hwnd: &AtomicIsize) {
    native::hide_window(hwnd);
}

fn close_window_native(hwnd: &AtomicIsize) {
    native::close_window(hwnd);
}

/// Downscale the bundled 256×256 window icon to a 32×32 tray icon by box
/// averaging (the tray wants a small bitmap; a 256px icon looks blurry when
/// the shell scales it).
fn tray_icon_data() -> Option<Icon> {
    const RGBA: &[u8] = include_bytes!("../assets/icon_rgba.bin");
    const SRC: usize = 256;
    const DST: usize = 32;
    const FACTOR: usize = SRC / DST;

    if RGBA.len() != SRC * SRC * 4 {
        return None;
    }
    let mut out = vec![0u8; DST * DST * 4];
    let samples_per_pixel = (FACTOR * FACTOR) as u32;
    for y in 0..DST {
        for x in 0..DST {
            let (mut r, mut g, mut b, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in 0..FACTOR {
                for sx in 0..FACTOR {
                    let source_index = ((y * FACTOR + sy) * SRC + x * FACTOR + sx) * 4;
                    r += RGBA[source_index] as u32;
                    g += RGBA[source_index + 1] as u32;
                    b += RGBA[source_index + 2] as u32;
                    a += RGBA[source_index + 3] as u32;
                }
            }
            let dst_index = (y * DST + x) * 4;
            out[dst_index] = (r / samples_per_pixel) as u8;
            out[dst_index + 1] = (g / samples_per_pixel) as u8;
            out[dst_index + 2] = (b / samples_per_pixel) as u8;
            out[dst_index + 3] = (a / samples_per_pixel) as u8;
        }
    }
    Icon::from_rgba(out, DST as u32, DST as u32).ok()
}

#[cfg(test)]
mod tests {
    use super::{command_for_menu_id, TrayCommand, QUIT_FALLBACK};
    use std::time::Duration;

    /// 托盘菜单 id 必须稳定映射到命令；未知 id 直接忽略。
    #[test]
    fn menu_ids_map_to_commands() {
        assert_eq!(
            command_for_menu_id("wslc-show"),
            Some(TrayCommand::ShowWindow)
        );
        assert_eq!(
            command_for_menu_id("wslc-hide"),
            Some(TrayCommand::HideWindow)
        );
        assert_eq!(command_for_menu_id("wslc-quit"), Some(TrayCommand::Quit));
        assert_eq!(command_for_menu_id("wslc-other"), None);
    }

    /// 托盘图标降采样：32×32 RGBA 且非全零（源图非空时不应产出空图标）。
    #[test]
    fn tray_icon_is_32px_rgba() {
        // `tray_icon_data` 返回 Icon 无法直接读回像素，这里只验证源图尺寸
        // 契约与降采样常量的一致性（长度不匹配时函数返回 None）。
        const RGBA: &[u8] = include_bytes!("../assets/icon_rgba.bin");
        assert_eq!(RGBA.len(), 256 * 256 * 4);
        assert!(super::tray_icon_data().is_some(), "tray icon build failed");
    }

    /// Quit must not leave a multi-second ghost process when the hidden window
    /// never processes `WM_CLOSE`; keep the native fallback under one second.
    #[test]
    fn quit_fallback_stays_short() {
        assert!(QUIT_FALLBACK <= Duration::from_secs(1));
        assert!(QUIT_FALLBACK >= Duration::from_millis(250));
    }
}
