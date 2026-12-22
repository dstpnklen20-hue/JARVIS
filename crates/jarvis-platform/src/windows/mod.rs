//! Реализация для Windows через `windows-sys`.

mod actions;
mod answer_window;
mod app_window;
mod autostart;
mod browser;
mod child;
mod dialog;
mod event_loop;
mod hotkey;
mod instance;
mod keep;
mod keys;
mod media_session;
mod mic;
mod paths;
mod power;
mod presence;
mod process;
mod protect;
mod stop;
mod system;
mod toast;

pub use actions::{MediaKey, media_key, open_url};
pub use answer_window::{AnswerStatus, AnswerView, AnswerWindow, LogoPainter, show_answer_window};
pub use app_window::{AppWindow, AppWindowSpec, open_app_window, use_per_monitor_dpi};
pub use autostart::{autostart_command, set_autostart};
pub use browser::{
    ForegroundWindow, activate_browser_tab, close_app, focus_app, focus_browser, foreground_window,
    process_running,
};
pub use child::{LineWait, PipedChild, spawn_in_console, spawn_piped};
pub use dialog::{DialogButton, DialogHandle, DialogSpec, show_dialog};
pub use event_loop::{
    LoopEvent, Waker, current_waker, install_ctrl_handler, notify_shutdown_complete,
    run_message_loop,
};
pub use hotkey::{HotkeyGuard, parse_hotkey, register_hotkey};
pub use instance::acquire_single_instance;
pub use keep::{keep_append_line, keep_open_note};
pub use keys::{press_keys, release_all_keys};
pub use media_session::{MediaDone, MediaFail, media_session, media_sessions};
pub use mic::{MicFailed, MicSink, RawMic};
pub use paths::short_path;
pub use power::{Power, power, set_volume};
pub use presence::{can_disturb, mic_busy_elsewhere, user_idle};
pub use process::{RunEnd, run_and_wait, spawn_detached};
pub use protect::{protect, unprotect};
pub use stop::{
    StopSignal, create_show_signal, create_stop_signal, send_show_signal, send_stop_signal,
};
pub use system::{ProcessUsage, is_elevated, os_info, process_usage};
pub use toast::{Toast, ToastApp, show_toast};

fn last_error(call: &'static str) -> crate::PlatformError {
    crate::PlatformError::Win32 {
        call,
        code: std::io::Error::last_os_error()
            .raw_os_error()
            .map_or(0, |c| c as u32),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Дескриптор, который закрывается при выходе из области видимости.
struct OwnedHandle(windows_sys::Win32::Foundation::HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: дескриптор получен от WinAPI, принадлежит только этой
        // структуре и закрывается ровно один раз.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

// SAFETY: дескрипторы ядра Windows (токен, мьютекс) можно использовать и
// закрывать из любого потока процесса.
unsafe impl Send for OwnedHandle {}
