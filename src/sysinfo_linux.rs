use crate::procfs;
use crate::protocol::Telemetry;
use std::ffi::CString;
use std::fs;

#[derive(Default)]
pub struct CpuSampler {
    prev: Option<(u64, u64)>,
}

impl CpuSampler {
    pub fn sample(&mut self) -> f64 {
        let Ok(text) = fs::read_to_string("/proc/stat") else {
            return 0.0;
        };
        let Some(cur) = procfs::parse_proc_stat(&text) else {
            return 0.0;
        };
        let prev = self.prev.replace(cur);
        prev.and_then(|previous| procfs::cpu_percent(previous, cur))
            .unwrap_or(0.0)
    }
}

fn statvfs_for(path: &str) -> Option<(u64, u64)> {
    let path = CString::new(path).ok()?;
    let mut buf: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut buf) } != 0 {
        return None;
    }
    let frsize: u64 = if buf.f_frsize > 0 {
        buf.f_frsize as u64
    } else {
        buf.f_bsize as u64
    };
    let total = (buf.f_blocks as u64).saturating_mul(frsize);
    let free = (buf.f_bavail as u64).saturating_mul(frsize);
    Some((free, total))
}

pub fn disk_space_for(path: &str) -> (u64, u64) {
    let target = if path.trim().is_empty() { "/" } else { path };
    statvfs_for(target)
        .or_else(|| statvfs_for("/"))
        .unwrap_or((0, 0))
}

pub fn collect_telemetry(sampler: &mut CpuSampler, cwd: &str, active_calls: usize) -> Telemetry {
    let cpu_percent = sampler.sample();
    let meminfo = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let (memory_used_bytes, memory_total_bytes) = procfs::parse_meminfo(&meminfo);
    let (disk_free_bytes, disk_total_bytes) = disk_space_for(cwd);
    let uptime_seconds = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|text| procfs::parse_uptime(&text))
        .unwrap_or(0);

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
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("HOSTNAME")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Linux-PC".to_string())
}

pub fn username() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "user".to_string())
}

pub fn arch() -> String {
    std::env::consts::ARCH.to_string()
}

pub fn os_version() -> String {
    let release = fs::read_to_string("/etc/os-release").unwrap_or_default();
    if let Some(name) = procfs::parse_os_release(&release) {
        return name;
    }
    match fs::read_to_string("/proc/sys/kernel/osrelease") {
        Ok(kernel) if !kernel.trim().is_empty() => format!("Linux {}", kernel.trim()),
        _ => "Linux".to_string(),
    }
}
