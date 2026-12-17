#[cfg(windows)]
#[path = "sysinfo_windows.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "sysinfo_linux.rs"]
mod imp;

pub use imp::*;
