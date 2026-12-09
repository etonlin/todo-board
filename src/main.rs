#![cfg_attr(windows, windows_subsystem = "windows")]
mod claude;
mod codex;
#[cfg(windows)]
mod dialog;
mod dsh;
#[cfg(windows)]
mod input;
mod model;
#[cfg(windows)]
mod paint;
#[cfg(windows)]
mod sqlite;
mod transcript;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod worker;

#[cfg(windows)]
fn main() {
    if let Err(err) = ui::run() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
        let text = paint::wide(&err.to_string());
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                windows_sys::core::w!("桌面待办"),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("Todo Board is a native Windows app.");
}
