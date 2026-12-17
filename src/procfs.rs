//! Platform-neutral parsers and pixel conversion helpers shared by the Linux port.
//! Kept free of OS-specific APIs so they can be unit-tested on any host.

pub fn parse_proc_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|line| line.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    if values.len() < 5 {
        return None;
    }
    let total: u64 = values.iter().copied().sum();
    let idle = values[3].saturating_add(values[4]);
    Some((total, idle))
}

pub fn cpu_percent(prev: (u64, u64), cur: (u64, u64)) -> Option<f64> {
    let d_total = cur.0.checked_sub(prev.0)?;
    if d_total == 0 {
        return None;
    }
    let d_idle = cur.1.saturating_sub(prev.1).min(d_total);
    let busy = d_total.saturating_sub(d_idle);
    Some(((busy as f64 / d_total as f64) * 100.0).clamp(0.0, 100.0))
}

pub fn parse_meminfo(text: &str) -> (u64, u64) {
    let mut total_kb = 0u64;
    let mut available_kb = 0u64;
    let mut free_kb: Option<u64> = None;
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let value = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key.trim() {
            "MemTotal" => total_kb = value,
            "MemAvailable" => available_kb = value,
            "MemFree" => free_kb = Some(value),
            _ => {}
        }
    }
    if total_kb == 0 {
        return (0, 0);
    }
    let available_kb = if available_kb == 0 {
        free_kb.unwrap_or(0)
    } else {
        available_kb
    };
    let total = total_kb.saturating_mul(1024);
    let available = available_kb.saturating_mul(1024).min(total);
    (total.saturating_sub(available), total)
}

fn unquote_os_value(value: &str) -> &str {
    let value = value.trim();
    let unquoted = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
        })
        .unwrap_or(value);
    unquoted.trim()
}

pub fn parse_os_release(text: &str) -> Option<String> {
    let mut name: Option<String> = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = unquote_os_value(value);
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "PRETTY_NAME" => return Some(value.to_string()),
            "NAME" if name.is_none() => name = Some(value.to_string()),
            _ => {}
        }
    }
    name
}

pub fn parse_uptime(text: &str) -> Option<u64> {
    let first = text.split_whitespace().next()?;
    let seconds = first.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some(seconds as u64)
}

/// Convert 32-bit X11 ZPixmap data (BGRX on LSB-first servers, XRGB on MSB-first) to RGBA.
pub fn bgrx_to_rgba(data: &[u8], width: u32, height: u32, lsb: bool) -> Option<Vec<u8>> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    if pixels == 0 || data.len() < pixels.checked_mul(4)? {
        return None;
    }
    let mut out = Vec::with_capacity(pixels * 4);
    for chunk in data[..pixels * 4].chunks_exact(4) {
        let (r, g, b) = if lsb {
            (chunk[2], chunk[1], chunk[0])
        } else {
            (chunk[1], chunk[2], chunk[3])
        };
        out.extend_from_slice(&[r, g, b, 255]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_and_cpu_delta() {
        let text = "cpu  100 10 20 700 30 0 5 0 0 0\ncpu0 1 2 3 4\n";
        let parsed = parse_proc_stat(text).unwrap();
        assert_eq!(parsed, (865, 730));
        let pct = cpu_percent((100, 50), (200, 100)).unwrap();
        assert!((pct - 50.0).abs() < 0.001);
        assert!(cpu_percent((10, 5), (10, 5)).is_none());
    }

    #[test]
    fn parses_meminfo_bytes() {
        let text = "MemTotal:       1000 kB\nMemFree: 200 kB\nMemAvailable:       400 kB\n";
        assert_eq!(parse_meminfo(text), (600 * 1024, 1000 * 1024));
        let fallback = "MemTotal: 100 kB\nMemFree: 25 kB\n";
        assert_eq!(parse_meminfo(fallback), (75 * 1024, 100 * 1024));
        assert_eq!(parse_meminfo("garbage"), (0, 0));
    }

    #[test]
    fn parses_os_release_and_uptime() {
        let text = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        assert_eq!(parse_os_release(text).as_deref(), Some("Ubuntu 24.04.1 LTS"));
        assert_eq!(parse_uptime("12345.67 20000.00\n"), Some(12345));
    }

    #[test]
    fn converts_x11_pixels() {
        let data = [10u8, 20, 30, 0, 40, 50, 60, 255];
        assert_eq!(
            bgrx_to_rgba(&data, 2, 1, true).unwrap(),
            vec![30, 20, 10, 255, 60, 50, 40, 255]
        );
        let msb = [0u8, 10, 20, 30];
        assert_eq!(bgrx_to_rgba(&msb, 1, 1, false).unwrap(), vec![10, 20, 30, 255]);
        assert!(bgrx_to_rgba(&data, 3, 1, true).is_none());
    }
}
