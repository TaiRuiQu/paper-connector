use crate::protocol::Telemetry;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};
use windows_sys::Win32::System::SystemInformation::{
    ComputerNameDnsHostname, GetComputerNameExW, GetTickCount64, GlobalMemoryStatusEx,
    MEMORYSTATUSEX,
};
use windows_sys::Win32::System::Threading::GetSystemTimes;

#[derive(Default)]
pub struct CpuSampler {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    initialized: bool,
}

fn filetime_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

impl CpuSampler {
    pub fn sample(&mut self) -> f64 {
        let mut idle = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
        if ok == 0 {
            return 0.0;
        }
        let idle = filetime_u64(idle);
        let kernel = filetime_u64(kernel);
        let user = filetime_u64(user);
        if !self.initialized {
            self.prev_idle = idle;
            self.prev_kernel = kernel;
            self.prev_user = user;
            self.initialized = true;
            return 0.0;
        }
        let d_idle = idle.saturating_sub(self.prev_idle);
        let d_kernel = kernel.saturating_sub(self.prev_kernel);
        let d_user = user.saturating_sub(self.prev_user);
        self.prev_idle = idle;
        self.prev_kernel = kernel;
        self.prev_user = user;
        let total = d_kernel.saturating_add(d_user);
        if total == 0 {
            return 0.0;
        }
        let busy = total.saturating_sub(d_idle);
        ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    }
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn disk_space_for(path: &str) -> (u64, u64) {
    let target = if path.trim().is_empty() { "C:\\" } else { path };
    let w = wide(target);
    let mut free = 0u64;
    let mut total = 0u64;
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, ptr::null_mut()) };
    if ok != 0 {
        (free, total)
    } else {
        let fallback = wide("C:\\");
        let ok2 = unsafe {
            GetDiskFreeSpaceExW(fallback.as_ptr(), &mut free, &mut total, ptr::null_mut())
        };
        if ok2 != 0 {
            (free, total)
        } else {
            (0, 0)
        }
    }
}

pub fn collect_telemetry(sampler: &mut CpuSampler, cwd: &str, active_calls: usize) -> Telemetry {
    let cpu_percent = sampler.sample();

    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: 0,
        ullTotalPhys: 0,
        ullAvailPhys: 0,
        ullTotalPageFile: 0,
        ullAvailPageFile: 0,
        ullTotalVirtual: 0,
        ullAvailVirtual: 0,
        ullAvailExtendedVirtual: 0,
    };
    let (memory_used_bytes, memory_total_bytes) = unsafe {
        if GlobalMemoryStatusEx(&mut mem) != 0 {
            (
                mem.ullTotalPhys.saturating_sub(mem.ullAvailPhys),
                mem.ullTotalPhys,
            )
        } else {
            (0, 0)
        }
    };

    let (disk_free_bytes, disk_total_bytes) = disk_space_for(cwd);
    let uptime_seconds = unsafe { GetTickCount64() / 1000 };

    Telemetry {
        cpu_percent: (cpu_percent * 10.0).round() / 10.0,
        memory_used_bytes,
        memory_total_bytes,
        disk_free_bytes,
        disk_total_bytes,
        uptime_seconds,
        active_calls,
    }
}

pub fn hostname() -> String {
    let mut size = 0u32;
    unsafe {
        GetComputerNameExW(ComputerNameDnsHostname, ptr::null_mut(), &mut size);
    }
    if size > 0 {
        let mut buf = vec![0u16; size as usize];
        if unsafe { GetComputerNameExW(ComputerNameDnsHostname, buf.as_mut_ptr(), &mut size) } != 0
        {
            return String::from_utf16_lossy(&buf[..size as usize]);
        }
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".to_string())
}

pub fn username() -> String {
    std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string())
}

pub fn arch() -> String {
    std::env::consts::ARCH.to_string()
}

fn reg_string(hkey: HKEY, name: &str) -> Option<String> {
    let wname = wide(name);
    let mut kind = 0u32;
    let mut size = 0u32;
    let st = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            ptr::null_mut(),
            &mut kind,
            ptr::null_mut(),
            &mut size,
        )
    };
    if st != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let st2 = unsafe {
        RegQueryValueExW(
            hkey,
            wname.as_ptr(),
            ptr::null_mut(),
            &mut kind,
            buf.as_mut_ptr() as *mut u8,
            &mut size,
        )
    };
    if st2 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

pub fn os_version() -> String {
    let subkey = wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let mut hkey: HKEY = ptr::null_mut();
    let st = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if st == 0 && !hkey.is_null() {
        let product = reg_string(hkey, "ProductName");
        let display = reg_string(hkey, "DisplayVersion");
        let build = reg_string(hkey, "CurrentBuildNumber");
        unsafe { RegCloseKey(hkey) };
        let base = match (product, build.as_deref()) {
            (Some(p), Some(b)) if b.parse::<u32>().unwrap_or(0) >= 22000 => {
                p.replace("Windows 10", "Windows 11")
            }
            (Some(p), _) => p,
            _ => "Windows".to_string(),
        };
        return match (display, build) {
            (Some(d), Some(b)) => format!("{base} {d} (Build {b})"),
            (None, Some(b)) => format!("{base} (Build {b})"),
            _ => base,
        };
    }
    "Windows".to_string()
}
