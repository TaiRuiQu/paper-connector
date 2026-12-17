#![cfg_attr(windows, windows_subsystem = "windows")]

mod config;
mod oauth;
mod protocol;
#[cfg(any(target_os = "linux", test))]
mod procfs;
mod state;
mod sysinfo;
mod tools;
#[cfg(windows)]
#[path = "ui.rs"]
mod ui;
#[cfg(target_os = "linux")]
#[path = "ui_linux.rs"]
mod ui;
#[cfg(all(test, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "ui_linux.rs"]
mod ui_linux_compile_check;
mod ws;

use config::{load_config, load_token};
use protocol::Command;
use state::AppState;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};

fn main() {
    #[cfg(windows)]
    let mutex = {
        let mutex_name: Vec<u16> = OsStr::new("Local\\PaperLocalConnectorSingleInstance")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mutex = unsafe { CreateMutexW(ptr::null(), 1, mutex_name.as_ptr()) };
        if !mutex.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let msg: Vec<u16> = OsStr::new("Paper Local Connector 已在运行中，请在系统托盘中打开。")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let title: Vec<u16> = OsStr::new("Paper Local Connector")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                MessageBoxW(
                    ptr::null_mut(),
                    msg.as_ptr(),
                    title.as_ptr(),
                    MB_OK | MB_ICONINFORMATION,
                );
                CloseHandle(mutex);
            }
            return;
        }
        mutex
    };

    let cfg = load_config();
    let has_token = load_token(&cfg.server_url).is_some();
    let state = Arc::new(Mutex::new(AppState::new(cfg, has_token)));
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Command>();

    let bg_state = Arc::clone(&state);
    let worker = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(ws::run_service(bg_state, cmd_rx));
    });

    ui::run_ui(state, cmd_tx.clone());
    let _ = cmd_tx.send(Command::Shutdown);
    let _ = worker.join();

    #[cfg(windows)]
    if !mutex.is_null() {
        unsafe { CloseHandle(mutex) };
    }
}
