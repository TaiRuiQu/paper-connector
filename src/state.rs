use crate::config::Config;
use crate::protocol::{ConnectionStatus, LogLine, PendingApproval, Telemetry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use windows_sys::Win32::Foundation::{HWND, SYSTEMTIME};
#[cfg(windows)]
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_REFRESH: u32 = 0x8001;
pub const WM_APP_APPROVAL: u32 = 0x8002;

pub struct AppState {
    pub config: Config,
    pub status: ConnectionStatus,
    pub user_name: Option<String>,
    pub telemetry: Telemetry,
    pub pending: Vec<PendingApproval>,
    pub active_calls: HashMap<String, String>,
    pub logs: Vec<LogLine>,
    #[cfg(windows)]
    pub hwnd: isize,
    next_log_seq: u64,
}

pub type SharedState = Arc<Mutex<AppState>>;

#[cfg(windows)]
pub fn now_hms() -> String {
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!("{:02}:{:02}:{:02}", st.wHour, st.wMinute, st.wSecond)
}

#[cfg(not(windows))]
pub fn now_hms() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        % 86_400;
    format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
}

impl AppState {
    pub fn new(config: Config, has_token: bool) -> Self {
        Self {
            config,
            status: if has_token {
                ConnectionStatus::Connecting
            } else {
                ConnectionStatus::SignedOut
            },
            user_name: None,
            telemetry: Telemetry::default(),
            pending: Vec::new(),
            active_calls: HashMap::new(),
            logs: Vec::new(),
            #[cfg(windows)]
            hwnd: 0,
            next_log_seq: 0,
        }
    }

    pub fn push_log(&mut self, text: impl Into<String>) {
        self.next_log_seq = self.next_log_seq.wrapping_add(1);
        self.logs.insert(
            0,
            LogLine {
                seq: self.next_log_seq,
                time: now_hms(),
                text: text.into(),
            },
        );
        if self.logs.len() > 120 {
            self.logs.truncate(120);
        }
    }

    #[cfg(windows)]
    pub fn notify_ui(&self, msg: u32) {
        if self.hwnd != 0 {
            unsafe {
                PostMessageW(self.hwnd as HWND, msg, 0, 0);
            }
        }
    }

    #[cfg(not(windows))]
    pub fn notify_ui(&self, _msg: u32) {}
}

pub fn notify(state: &SharedState) {
    let guard = state.lock().unwrap();
    guard.notify_ui(WM_APP_REFRESH);
}
