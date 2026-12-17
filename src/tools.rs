use crate::protocol::ImagePayload;
use crate::sysinfo::{arch, collect_telemetry, hostname, os_version, username, CpuSampler};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};
use serde_json::Value;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
#[cfg(windows)]
use std::ptr;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::oneshot;
#[cfg(windows)]
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, RGBQUAD,
    SRCCOPY,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_EXEC_OUTPUT_BYTES: usize = 60_000;
const MAX_IMAGE_DIM: u32 = 1600;
const MAX_READ_BYTES: usize = 50_000;

pub struct ToolOutput {
    pub success: bool,
    pub text: String,
    pub exit_code: Option<i32>,
    pub image: Option<ImagePayload>,
}

impl ToolOutput {
    fn ok(text: String) -> Self {
        Self {
            success: true,
            text,
            exit_code: None,
            image: None,
        }
    }
    fn err(text: String) -> Self {
        Self {
            success: false,
            text,
            exit_code: None,
            image: None,
        }
    }
}

fn resolve_path(base_cwd: &str, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(base_cwd).join(p)
    }
}

pub async fn run_tool(
    action: &str,
    input: Value,
    base_cwd: &str,
    sampler: Arc<Mutex<CpuSampler>>,
    active_calls: usize,
    cancel_rx: oneshot::Receiver<()>,
) -> ToolOutput {
    match action {
        "sysinfo" => {
            let t = {
                let mut guard = sampler.lock().unwrap();
                collect_telemetry(&mut guard, base_cwd, active_calls)
            };
            ToolOutput::ok(
                serde_json::json!({
                    "hostname": hostname(),
                    "username": username(),
                    "os_version": os_version(),
                    "arch": arch(),
                    "cwd": base_cwd,
                    "telemetry": t,
                })
                .to_string(),
            )
        }
        "exec" => run_exec(input, base_cwd, cancel_rx).await,
        "read_file" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_read_file(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "write_file" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_write_file(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "edit_file" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_edit_file(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "list_dir" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_list_dir(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "search_files" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_search_files(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "read_image" => {
            let base = base_cwd.to_string();
            tokio::task::spawn_blocking(move || run_read_image(input, &base))
                .await
                .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}")))
        }
        "screenshot" => tokio::task::spawn_blocking(run_screenshot)
            .await
            .unwrap_or_else(|e| ToolOutput::err(format!("Task failed: {e}"))),
        _ => ToolOutput::err(format!("Unsupported action: {action}")),
    }
}

#[cfg(windows)]
async fn run_exec(
    input: Value,
    base_cwd: &str,
    mut cancel_rx: oneshot::Receiver<()>,
) -> ToolOutput {
    let Some(command) = input.get("command").and_then(Value::as_str) else {
        return ToolOutput::err("Missing command".to_string());
    };
    let shell = input
        .get("shell")
        .and_then(Value::as_str)
        .unwrap_or("powershell");
    let cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .map(|p| resolve_path(base_cwd, p))
        .unwrap_or_else(|| PathBuf::from(base_cwd));
    if !cwd.is_dir() {
        return ToolOutput::err(format!(
            "Working directory does not exist: {}",
            cwd.display()
        ));
    }
    let timeout_ms = input
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(60_000)
        .clamp(1_000, 300_000);

    if !matches!(
        cancel_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        return ToolOutput::err("Command canceled".into());
    }
    let mut cmd = if shell == "cmd" {
        let mut c = Command::new("cmd.exe");
        c.args(["/d", "/s", "/c", command]);
        c
    } else {
        let wrapped = format!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $OutputEncoding=[System.Text.Encoding]::UTF8; {command}"
        );
        let mut c = Command::new("powershell.exe");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &wrapped,
        ]);
        c
    };
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(CREATE_NO_WINDOW);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ToolOutput::err(format!("Failed to start command: {e}")),
    };
    let pid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_task =
        tokio::spawn(async move { read_limited(stdout_pipe, MAX_EXEC_OUTPUT_BYTES).await });
    let err_task =
        tokio::spawn(async move { read_limited(stderr_pipe, MAX_EXEC_OUTPUT_BYTES).await });

    let status_res = tokio::select! {
        res = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), child.wait()) => {
            match res {
                Ok(Ok(status)) => Ok(status),
                Ok(Err(e)) => Err(format!("Wait error: {e}")),
                Err(_) => {
                    kill_tree(pid, &mut child).await;
                    Err(format!("Command timed out after {timeout_ms} ms"))
                }
            }
        }
        _ = &mut cancel_rx => {
            kill_tree(pid, &mut child).await;
            Err("Command canceled by user".to_string())
        }
    };

    // A process started by the shell can inherit these handles and outlive it.
    async fn drain(mut task: tokio::task::JoinHandle<String>) -> String {
        match tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await {
            Ok(output) => output.unwrap_or_default(),
            Err(_) => {
                task.abort();
                "[output pipe still open]".into()
            }
        }
    }
    let (stdout, stderr) = tokio::join!(drain(out_task), drain(err_task));

    match status_res {
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            let mut combined = String::new();
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() {
                    combined.push_str("\n[stderr]\n");
                }
                combined.push_str(&stderr);
            }
            if combined.trim().is_empty() {
                combined = format!("(exit code {code}, no output)");
            }
            ToolOutput {
                success: status.success(),
                text: combined,
                exit_code: Some(code),
                image: None,
            }
        }
        Err(msg) => {
            let mut combined = msg;
            if !stdout.is_empty() {
                combined.push_str("\n[stdout]\n");
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                combined.push_str("\n[stderr]\n");
                combined.push_str(&stderr);
            }
            ToolOutput {
                success: false,
                text: combined,
                exit_code: None,
                image: None,
            }
        }
    }
}

#[cfg(windows)]
async fn kill_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    if let Some(p) = pid {
        let _ = Command::new("taskkill.exe")
            .args(["/F", "/T", "/PID", &p.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .await;
    }
    let _ = child.kill().await;
}

#[cfg(target_os = "linux")]
async fn run_exec(
    input: Value,
    base_cwd: &str,
    mut cancel_rx: oneshot::Receiver<()>,
) -> ToolOutput {
    let Some(command) = input.get("command").and_then(Value::as_str) else {
        return ToolOutput::err("Missing command".to_string());
    };
    let cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .map(|p| resolve_path(base_cwd, p))
        .unwrap_or_else(|| PathBuf::from(base_cwd));
    if !cwd.is_dir() {
        return ToolOutput::err(format!(
            "Working directory does not exist: {}",
            cwd.display()
        ));
    }
    let timeout_ms = input
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(60_000)
        .clamp(1_000, 300_000);

    if !matches!(
        cancel_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        return ToolOutput::err("Command canceled".into());
    }

    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return ToolOutput::err(format!("Failed to start command: {e}")),
    };
    let pid = child.id();

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_task =
        tokio::spawn(async move { read_limited(stdout_pipe, MAX_EXEC_OUTPUT_BYTES).await });
    let err_task =
        tokio::spawn(async move { read_limited(stderr_pipe, MAX_EXEC_OUTPUT_BYTES).await });

    let status_res = tokio::select! {
        res = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), child.wait()) => {
            match res {
                Ok(Ok(status)) => Ok(status),
                Ok(Err(e)) => Err(format!("Wait error: {e}")),
                Err(_) => {
                    kill_tree(pid, &mut child).await;
                    Err(format!("Command timed out after {timeout_ms} ms"))
                }
            }
        }
        _ = &mut cancel_rx => {
            kill_tree(pid, &mut child).await;
            Err("Command canceled by user".to_string())
        }
    };

    async fn drain(mut task: tokio::task::JoinHandle<String>) -> String {
        match tokio::time::timeout(std::time::Duration::from_secs(2), &mut task).await {
            Ok(output) => output.unwrap_or_default(),
            Err(_) => {
                task.abort();
                "[output pipe still open]".into()
            }
        }
    }
    let (stdout, stderr) = tokio::join!(drain(out_task), drain(err_task));

    match status_res {
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            let mut combined = String::new();
            if !stdout.is_empty() {
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                if !combined.is_empty() {
                    combined.push_str("\n[stderr]\n");
                }
                combined.push_str(&stderr);
            }
            if combined.trim().is_empty() {
                combined = format!("(exit code {code}, no output)");
            }
            ToolOutput {
                success: status.success(),
                text: combined,
                exit_code: Some(code),
                image: None,
            }
        }
        Err(msg) => {
            let mut combined = msg;
            if !stdout.is_empty() {
                combined.push_str("\n[stdout]\n");
                combined.push_str(&stdout);
            }
            if !stderr.is_empty() {
                combined.push_str("\n[stderr]\n");
                combined.push_str(&stderr);
            }
            ToolOutput {
                success: false,
                text: combined,
                exit_code: None,
                image: None,
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn kill_tree(pid: Option<u32>, child: &mut tokio::process::Child) {
    if let Some(p) = pid {
        unsafe {
            libc::kill(-(p as i32), libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
}

async fn read_limited(mut pipe: Option<impl tokio::io::AsyncRead + Unpin>, limit: usize) -> String {
    let Some(ref mut reader) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() < limit {
                    let take = n.min(limit - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        s.push_str("\n...[output truncated]");
    }
    s
}

fn read_bounded(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > max {
        return Err(std::io::Error::other(
            "Expected a regular file within the size limit",
        ));
    }
    let mut data = Vec::new();
    file.take(max + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max {
        return Err(std::io::Error::other("File too large"));
    }
    Ok(data)
}

const MAX_TEXT_FILE: u64 = 16 * 1024 * 1024;

fn run_read_file(input: Value, base_cwd: &str) -> ToolOutput {
    let Some(raw) = input.get("path").and_then(Value::as_str) else {
        return ToolOutput::err("Missing path".to_string());
    };
    let path = resolve_path(base_cwd, raw);
    let data = match read_bounded(&path, MAX_TEXT_FILE) {
        Ok(b) => b,
        Err(e) => return ToolOutput::err(format!("Cannot read {}: {e}", path.display())),
    };
    let text = match String::from_utf8(data) {
        Ok(s) => s,
        Err(_) => return ToolOutput::err("File is not valid UTF-8 text".to_string()),
    };
    let offset = input.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20_000)
        .clamp(1, MAX_READ_BYTES as u64) as usize;
    let total = text.chars().count();
    if offset >= total {
        return ToolOutput::ok(String::new());
    }
    let slice: String = text.chars().skip(offset).take(limit).collect();
    let next = offset + slice.chars().count();
    if next < total {
        ToolOutput::ok(format!(
            "{slice}\n[More available at offset {next} of {total} chars]"
        ))
    } else {
        ToolOutput::ok(slice)
    }
}

fn run_write_file(input: Value, base_cwd: &str) -> ToolOutput {
    let Some(raw) = input.get("path").and_then(Value::as_str) else {
        return ToolOutput::err("Missing path".to_string());
    };
    let Some(content) = input.get("content").and_then(Value::as_str) else {
        return ToolOutput::err("Missing content".to_string());
    };
    let path = resolve_path(base_cwd, raw);
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            return ToolOutput::err(format!("Cannot create parent directory: {e}"));
        }
    }
    match fs::write(&path, content.as_bytes()) {
        Ok(_) => ToolOutput::ok(format!(
            "Wrote {} bytes to {}",
            content.len(),
            path.display()
        )),
        Err(e) => ToolOutput::err(format!("Failed to write {}: {e}", path.display())),
    }
}

fn run_edit_file(input: Value, base_cwd: &str) -> ToolOutput {
    let Some(raw) = input.get("path").and_then(Value::as_str) else {
        return ToolOutput::err("Missing path".to_string());
    };
    let Some(old_text) = input.get("old_text").and_then(Value::as_str) else {
        return ToolOutput::err("Missing old_text".to_string());
    };
    let Some(new_text) = input.get("new_text").and_then(Value::as_str) else {
        return ToolOutput::err("Missing new_text".to_string());
    };
    let replace_all = input
        .get("replace_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let path = resolve_path(base_cwd, raw);
    let content = match read_bounded(&path, MAX_TEXT_FILE)
        .and_then(|data| String::from_utf8(data).map_err(std::io::Error::other))
    {
        Ok(s) => s,
        Err(e) => return ToolOutput::err(format!("Cannot read {}: {e}", path.display())),
    };
    if old_text.is_empty() {
        return ToolOutput::err("Missing old_text".into());
    }
    let matches = content.matches(old_text).count();
    if matches == 0 {
        return ToolOutput::err("old_text not found in file".to_string());
    }
    if !replace_all && matches > 1 {
        return ToolOutput::err(format!(
            "old_text matched {matches} times; pass replace_all: true or provide more context"
        ));
    }
    if content.len().saturating_add(
        new_text
            .len()
            .saturating_sub(old_text.len())
            .saturating_mul(matches),
    ) > MAX_TEXT_FILE as usize
    {
        return ToolOutput::err("Edited file would exceed 16 MiB".into());
    }
    let updated = if replace_all {
        content.replace(old_text, new_text)
    } else {
        content.replacen(old_text, new_text, 1)
    };
    match fs::write(&path, updated.as_bytes()) {
        Ok(_) => ToolOutput::ok(format!(
            "Updated {} ({} replacement(s))",
            path.display(),
            if replace_all { matches } else { 1 }
        )),
        Err(e) => ToolOutput::err(format!("Failed to write {}: {e}", path.display())),
    }
}

fn run_list_dir(input: Value, base_cwd: &str) -> ToolOutput {
    let target = input
        .get("path")
        .and_then(Value::as_str)
        .map(|p| resolve_path(base_cwd, p))
        .unwrap_or_else(|| PathBuf::from(base_cwd));
    let depth = input
        .get("depth")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 4) as usize;
    let mut lines = Vec::new();
    walk_dir(&target, 0, depth, &mut lines, 400);
    if lines.is_empty() {
        ToolOutput::ok(format!("(empty directory: {})", target.display()))
    } else {
        ToolOutput::ok(lines.join("\n"))
    }
}

fn walk_dir(dir: &Path, level: usize, max_depth: usize, out: &mut Vec<String>, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        if level == 0 {
            out.push(format!("Cannot read directory: {}", dir.display()));
        }
        return;
    };
    let mut items: Vec<_> = entries.filter_map(Result::ok).collect();
    items.sort_by_key(|e| e.file_name());
    let indent = "  ".repeat(level);
    for entry in items {
        if out.len() >= cap {
            out.push("... (truncated)".to_string());
            return;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            out.push(format!("{indent}[dir] {name}/"));
            if level + 1 < max_depth {
                walk_dir(&entry.path(), level + 1, max_depth, out, cap);
            }
        } else {
            out.push(format!("{indent}{name} ({} B)", meta.len()));
        }
    }
}

fn run_search_files(input: Value, base_cwd: &str) -> ToolOutput {
    let Some(pattern) = input.get("pattern").and_then(Value::as_str) else {
        return ToolOutput::err("Missing pattern".to_string());
    };
    let root = input
        .get("path")
        .and_then(Value::as_str)
        .map(|p| resolve_path(base_cwd, p))
        .unwrap_or_else(|| PathBuf::from(base_cwd));
    let glob = input.get("glob").and_then(Value::as_str).unwrap_or("");
    let max_results = input
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let mut hits = Vec::new();
    search_walk(&root, pattern, glob, max_results, &mut hits, 0);
    if hits.is_empty() {
        ToolOutput::ok("No matches found.".to_string())
    } else {
        ToolOutput::ok(hits.join("\n"))
    }
}

fn matches_glob(name: &str, glob: &str) -> bool {
    if glob.is_empty() {
        return true;
    }
    if let Some(ext) = glob.strip_prefix("*.") {
        return name.ends_with(&format!(".{ext}"));
    }
    name.contains(glob)
}

fn search_walk(
    path: &Path,
    pattern: &str,
    glob: &str,
    max_results: usize,
    hits: &mut Vec<String>,
    depth: usize,
) {
    if hits.len() >= max_results || depth > 8 {
        return;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if hits.len() >= max_results {
            return;
        }
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".git" || name == "node_modules" || name == "target" {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            search_walk(&p, pattern, glob, max_results, hits, depth + 1);
        } else if meta.is_file() && meta.len() <= 2 * 1024 * 1024 && matches_glob(&name, glob) {
            if let Ok(text) = fs::read_to_string(&p) {
                for (idx, line) in text.lines().enumerate() {
                    if line.contains(pattern) {
                        let clipped: String = line.chars().take(240).collect();
                        hits.push(format!("{}:{}: {}", p.display(), idx + 1, clipped));
                        if hits.len() >= max_results {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn encode_resized_image(img: DynamicImage, prefer_png: bool) -> Result<ImagePayload, String> {
    let w = img.width();
    let h = img.height();
    let resized = if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        img.resize(MAX_IMAGE_DIM, MAX_IMAGE_DIM, FilterType::Triangle)
    } else {
        img
    };
    let mut buf = Cursor::new(Vec::new());
    if prefer_png {
        resized
            .write_to(&mut buf, ImageFormat::Png)
            .map_err(|e| format!("PNG encode failed: {e}"))?;
        let raw = buf.into_inner();
        if raw.len() <= 4 * 1024 * 1024 {
            return Ok(ImagePayload {
                data: STANDARD.encode(raw),
                mime: "image/png".to_string(),
            });
        }
    }
    let mut jpg_buf = Cursor::new(Vec::new());
    resized
        .to_rgb8()
        .write_to(&mut jpg_buf, ImageFormat::Jpeg)
        .map_err(|e| format!("JPEG encode failed: {e}"))?;
    Ok(ImagePayload {
        data: STANDARD.encode(jpg_buf.into_inner()),
        mime: "image/jpeg".to_string(),
    })
}

fn run_read_image(input: Value, base_cwd: &str) -> ToolOutput {
    let Some(raw) = input.get("path").and_then(Value::as_str) else {
        return ToolOutput::err("Missing path".to_string());
    };
    let path = resolve_path(base_cwd, raw);
    let bytes = match read_bounded(&path, 25 * 1024 * 1024) {
        Ok(b) => b,
        Err(e) => return ToolOutput::err(format!("Cannot read {}: {e}", path.display())),
    };
    let img = match image::load_from_memory(&bytes) {
        Ok(i) => i,
        Err(e) => return ToolOutput::err(format!("Cannot decode image: {e}")),
    };
    let orig_w = img.width();
    let orig_h = img.height();
    let prefer_png = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| {
            s.eq_ignore_ascii_case("png")
                || s.eq_ignore_ascii_case("webp")
                || s.eq_ignore_ascii_case("gif")
        })
        .unwrap_or(false);
    match encode_resized_image(img, prefer_png) {
        Ok(payload) => ToolOutput {
            success: true,
            text: format!("Read image {} ({orig_w}x{orig_h}).", path.display()),
            exit_code: None,
            image: Some(payload),
        },
        Err(e) => ToolOutput::err(e),
    }
}

#[cfg(windows)]
fn run_screenshot() -> ToolOutput {
    unsafe {
        let width = GetSystemMetrics(SM_CXSCREEN);
        let height = GetSystemMetrics(SM_CYSCREEN);
        if width <= 0 || height <= 0 {
            return ToolOutput::err("Failed to query screen dimensions".to_string());
        }
        let hdc_screen = GetDC(ptr::null_mut());
        if hdc_screen.is_null() {
            return ToolOutput::err("Failed to get screen DC".to_string());
        }
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, width, height);
        if hdc_mem.is_null() || hbm.is_null() {
            if !hbm.is_null() {
                DeleteObject(hbm as _);
            }
            if !hdc_mem.is_null() {
                DeleteDC(hdc_mem);
            }
            ReleaseDC(ptr::null_mut(), hdc_screen);
            return ToolOutput::err("Failed to allocate screenshot bitmap".to_string());
        }
        let old = SelectObject(hdc_mem, hbm as _);
        let blt_ok = BitBlt(hdc_mem, 0, 0, width, height, hdc_screen, 0, 0, SRCCOPY);
        SelectObject(hdc_mem, old);
        if blt_ok == 0 {
            DeleteObject(hbm as _);
            DeleteDC(hdc_mem);
            ReleaseDC(ptr::null_mut(), hdc_screen);
            return ToolOutput::err("BitBlt failed".to_string());
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbReserved: 0,
            }],
        };
        let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
        let lines = GetDIBits(
            hdc_mem,
            hbm,
            0,
            height as u32,
            pixels.as_mut_ptr() as *mut _,
            &mut bmi,
            DIB_RGB_COLORS,
        );
        DeleteObject(hbm as _);
        DeleteDC(hdc_mem);
        ReleaseDC(ptr::null_mut(), hdc_screen);
        if lines == 0 {
            return ToolOutput::err("GetDIBits failed".to_string());
        }
        // BGRA -> RGBA
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
            px[3] = 255;
        }
        let Some(rgba) = image::RgbaImage::from_raw(width as u32, height as u32, pixels) else {
            return ToolOutput::err("Failed to construct RGBA image".to_string());
        };
        match encode_resized_image(DynamicImage::ImageRgba8(rgba), false) {
            Ok(payload) => ToolOutput {
                success: true,
                text: format!("Captured primary screen ({width}x{height})."),
                exit_code: None,
                image: Some(payload),
            },
            Err(e) => ToolOutput::err(e),
        }
    }
}

#[cfg(target_os = "linux")]
fn run_screenshot() -> ToolOutput {
    match capture_x11() {
        Ok((width, height, rgba)) => {
            let Some(img) = image::RgbaImage::from_raw(width, height, rgba) else {
                return ToolOutput::err("Failed to construct RGBA image".to_string());
            };
            match encode_resized_image(DynamicImage::ImageRgba8(img), false) {
                Ok(payload) => ToolOutput {
                    success: true,
                    text: format!("Captured primary screen ({width}x{height})."),
                    exit_code: None,
                    image: Some(payload),
                },
                Err(e) => ToolOutput::err(e),
            }
        }
        Err(e) => ToolOutput::err(e),
    }
}

#[cfg(target_os = "linux")]
fn capture_x11() -> Result<(u32, u32, Vec<u8>), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder};

    let (conn, screen_num) = x11rb::connect(None)
        .map_err(|e| format!("Cannot connect to X11 display: {e} (DISPLAY or XWayland is required)"))?;
    let screen = conn
        .setup()
        .roots
        .get(screen_num)
        .ok_or_else(|| "Invalid X11 screen".to_string())?;
    let root = screen.root;
    let depth = screen.root_depth;
    let geom = conn
        .get_geometry(root)
        .map_err(|e| format!("X11 get_geometry failed: {e}"))?
        .reply()
        .map_err(|e| format!("X11 get_geometry reply failed: {e}"))?;
    let width = geom.width as u32;
    let height = geom.height as u32;
    if width == 0 || height == 0 || width > u16::MAX as u32 || height > u16::MAX as u32 {
        return Err("Invalid screen dimensions".to_string());
    }
    let bpp = conn
        .setup()
        .pixmap_formats
        .iter()
        .find(|format| format.depth == depth)
        .map(|format| format.bits_per_pixel)
        .ok_or_else(|| format!("Unsupported X11 pixmap depth {depth}"))?;
    if bpp != 32 {
        return Err(format!("Unsupported X11 bits per pixel: {bpp}"));
    }
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            root,
            0,
            0,
            width as u16,
            height as u16,
            !0u32,
        )
        .map_err(|e| format!("X11 get_image failed: {e}"))?
        .reply()
        .map_err(|e| format!("X11 get_image reply failed: {e}"))?;
    let lsb = conn.setup().image_byte_order == ImageOrder::LSB_FIRST;
    let rgba = crate::procfs::bgrx_to_rgba(&reply.data, width, height, lsb)
        .ok_or_else(|| "Unexpected X11 image data size".to_string())?;
    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    #[tokio::test]
    async fn test_file_image_and_exec_tools() {
        let dir = std::env::temp_dir().join(format!("paper_conn_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let cwd = dir.to_string_lossy().into_owned();

        // write_file + read_file + edit_file + list_dir + search_files
        let w = run_write_file(
            serde_json::json!({"path": "sub/hello.txt", "content": "alpha\nbeta\n"}),
            &cwd,
        );
        assert!(w.success, "{}", w.text);

        let r = run_read_file(serde_json::json!({"path": "sub/hello.txt"}), &cwd);
        assert!(r.success);
        assert_eq!(r.text, "alpha\nbeta\n");

        let e = run_edit_file(
            serde_json::json!({"path": "sub/hello.txt", "old_text": "beta", "new_text": "gamma"}),
            &cwd,
        );
        assert!(e.success, "{}", e.text);
        assert_eq!(
            run_read_file(serde_json::json!({"path": "sub/hello.txt"}), &cwd).text,
            "alpha\ngamma\n"
        );

        let l = run_list_dir(serde_json::json!({"depth": 2}), &cwd);
        assert!(l.success);
        assert!(l.text.contains("hello.txt"));

        let s = run_search_files(serde_json::json!({"pattern": "gamma"}), &cwd);
        assert!(s.success);
        assert!(s.text.contains("hello.txt:2: gamma"));

        assert!(!run_edit_file(serde_json::json!({"path": "sub/hello.txt", "old_text":"a", "new_text": "x".repeat(6_000_000), "replace_all":true}), &cwd).success);
        assert!(read_bounded(&dir.join("sub/hello.txt"), 2).is_err());

        // read_image
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        let img_path = dir.join("dot.png");
        img.save(&img_path).unwrap();
        let ri = run_read_image(serde_json::json!({"path": "dot.png"}), &cwd);
        assert!(ri.success, "{}", ri.text);
        let payload = ri.image.expect("image payload");
        assert_eq!(payload.mime, "image/png");
        assert!(!payload.data.is_empty());

        // exec
        let (_tx, rx) = oneshot::channel();
        let ex = run_exec(
            serde_json::json!({"command": "echo connector_ok", "shell": "cmd"}),
            &cwd,
            rx,
        )
        .await;
        assert!(ex.success, "{}", ex.text);
        assert!(ex.text.contains("connector_ok"));

        let (tx, rx) = oneshot::channel();
        tx.send(()).unwrap();
        let canceled = run_exec(
            serde_json::json!({"command":"echo unexpected", "shell":"cmd"}),
            &cwd,
            rx,
        )
        .await;
        assert!(!canceled.success && canceled.text.contains("canceled"));

        let (_tx, rx) = oneshot::channel();
        let ps_command = if cfg!(windows) {
            "Write-Output '连接成功'"
        } else {
            "echo '连接成功'"
        };
        let ps = run_exec(
            serde_json::json!({ "command": ps_command }),
            &cwd,
            rx,
        )
        .await;
        assert!(ps.success && ps.text.contains("连接成功"), "{}", ps.text);
        let _ = fs::remove_dir_all(&dir);
    }
}
