use crate::config::normalize_server_url;
use crate::protocol::{Command, PendingApproval, PermissionMode, Telemetry};
use crate::state::SharedState;
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

struct Snapshot {
    status_label: String,
    user_name: Option<String>,
    mode: PermissionMode,
    telemetry: Telemetry,
    pending: Vec<PendingApproval>,
    logs: Vec<crate::protocol::LogLine>,
}

fn print_help() {
    println!(
        "可用命令：\n  \
         login                       浏览器 OAuth 登录（PKCE）\n  \
         logout                      退出登录并撤销本地令牌\n  \
         reconnect                   立即重连\n  \
         mode approve                切换为逐步审批模式\n  \
         mode full                   切换为完全权限模式（full_access）\n  \
         y <call_id> / n <call_id>   允许 / 拒绝本地操作审批（仅一个待审批时可省略 call_id）\n  \
         cancel                      中止正在运行的本地操作\n  \
         cwd <path>                  修改工作目录\n  \
         server <url>                修改服务器地址（需先 logout）\n  \
         status                      显示当前状态、遥测与待审批请求\n  \
         help                        显示本帮助\n  \
         quit                        退出程序"
    );
}

fn format_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1024.0 / 1024.0 / 1024.0)
}

fn print_status(state: &SharedState) {
    let g = state.lock().unwrap();
    println!("状态：{}", g.status.label());
    println!("账号：{}", g.user_name.as_deref().unwrap_or("未登录"));
    println!("服务器：{}", g.config.server_url);
    println!("工作目录：{}", g.config.cwd);
    println!("权限模式：{}（Auto Mode 请在网页端选择审批模型）", g.config.mode.label());
    let t = &g.telemetry;
    println!(
        "遥测：CPU {:.1}% | 内存 {} / {} | 磁盘 {} / {} | 运行 {} 秒 | 活动调用 {}",
        t.cpu_percent,
        format_gb(t.memory_used_bytes),
        format_gb(t.memory_total_bytes),
        format_gb(t.disk_free_bytes),
        format_gb(t.disk_total_bytes),
        t.uptime_seconds,
        t.active_calls
    );
    if g.pending.is_empty() {
        println!("待审批：无");
    } else {
        for p in &g.pending {
            println!(
                "待审批：{} | action={} | {} | input={}",
                p.call_id, p.action, p.summary, p.input
            );
        }
    }
    println!("本地文件目录：{}", crate::config::app_dir().display());
}

fn handle_command(line: &str, state: &SharedState, tx: &UnboundedSender<Command>) -> bool {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next();
    match cmd {
        "help" => print_help(),
        "login" => {
            let _ = tx.send(Command::Login);
        }
        "logout" => {
            let _ = tx.send(Command::Logout);
        }
        "reconnect" => {
            let _ = tx.send(Command::Reconnect);
        }
        "mode" => match arg {
            Some("approve") => {
                let _ = tx.send(Command::SetMode(PermissionMode::Approve));
            }
            Some("full") | Some("full_access") => {
                let _ = tx.send(Command::SetMode(PermissionMode::FullAccess));
            }
            _ => println!("用法：mode approve | mode full"),
        },
        "y" | "yes" | "n" | "no" => {
            let approve = matches!(cmd, "y" | "yes");
            let call_id = match arg {
                Some(id) => id.to_string(),
                None => {
                    let g = state.lock().unwrap();
                    match g.pending.len() {
                        1 => g.pending[0].call_id.clone(),
                        0 => {
                            println!("当前没有待审批请求。");
                            return true;
                        }
                        _ => {
                            println!(
                                "有多个待审批请求，请使用 `{} <call_id>`。",
                                if approve { "y" } else { "n" }
                            );
                            return true;
                        }
                    }
                }
            };
            let _ = tx.send(Command::DecideApproval { call_id, approve });
        }
        "cancel" => {
            let _ = tx.send(Command::CancelActive);
        }
        "cwd" => {
            let path = line[cmd.len()..].trim();
            if path.is_empty() {
                println!("用法：cwd <path>");
            } else {
                let server_url = state.lock().unwrap().config.server_url.clone();
                let _ = tx.send(Command::UpdateConfig {
                    server_url,
                    cwd: path.to_string(),
                });
            }
        }
        "server" => {
            let raw = line[cmd.len()..].trim();
            if raw.is_empty() {
                println!("用法：server <url>");
            } else {
                match normalize_server_url(raw) {
                    Ok(server_url) => {
                        let cwd = state.lock().unwrap().config.cwd.clone();
                        let _ = tx.send(Command::UpdateConfig { server_url, cwd });
                    }
                    Err(e) => println!("{e}"),
                }
            }
        }
        "status" => print_status(state),
        "quit" | "exit" => return false,
        _ => println!("未知命令：{cmd}（输入 help 查看帮助）"),
    }
    true
}

pub fn run_ui(state: SharedState, cmd_tx: UnboundedSender<Command>) {
    {
        let g = state.lock().unwrap();
        println!("Paper Local Connector（Linux）");
        println!("服务器：{}  工作目录：{}", g.config.server_url, g.config.cwd);
        println!("输入 help 查看命令。\n");
    }

    let quit = Arc::new(AtomicBool::new(false));
    let reader_state = Arc::clone(&state);
    let reader_tx = cmd_tx.clone();
    let reader_quit = Arc::clone(&quit);

    std::thread::spawn(move || {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break; };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if !handle_command(line, &reader_state, &reader_tx) {
                reader_quit.store(true, Ordering::SeqCst);
                let _ = reader_tx.send(Command::Shutdown);
                break;
            }
        }
        // stdin closed (e.g. running as a service): keep the process alive until terminated.
        while !reader_quit.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_secs(3600));
        }
    });

    let mut last_status: Option<String> = None;
    let mut last_user: Option<Option<String>> = None;
    let mut last_mode: Option<PermissionMode> = None;
    let mut last_seq = 0u64;
    let mut seen_pending: Vec<String> = Vec::new();

    loop {
        if quit.load(Ordering::SeqCst) {
            break;
        }
        let snap = {
            let g = state.lock().unwrap();
            Snapshot {
                status_label: g.status.label(),
                user_name: g.user_name.clone(),
                mode: g.config.mode,
                telemetry: g.telemetry.clone(),
                pending: g.pending.clone(),
                logs: g.logs.iter().filter(|line| line.seq > last_seq).cloned().collect(),
            }
        };

        if last_status.as_deref() != Some(snap.status_label.as_str()) {
            println!("[状态] {}", snap.status_label);
            last_status = Some(snap.status_label.clone());
        }
        if last_user.as_ref() != Some(&snap.user_name) {
            println!(
                "[账号] {}",
                snap.user_name.as_deref().unwrap_or("未登录")
            );
            last_user = Some(snap.user_name.clone());
        }
        if last_mode != Some(snap.mode) {
            println!("[权限模式] {}", snap.mode.label());
            last_mode = Some(snap.mode);
        }
        let _ = &snap.telemetry;

        for log in snap.logs.iter().rev() {
            println!("[{}] {}", log.time, log.text);
            if log.seq > last_seq {
                last_seq = log.seq;
            }
        }
        for pending in &snap.pending {
            if !seen_pending.contains(&pending.call_id) {
                println!(
                    "\n[审批请求] call_id={} | action={} | {}",
                    pending.call_id, pending.action, pending.summary
                );
                println!("  input: {}", pending.input);
                println!(
                    "  输入 `y {}` 允许，或 `n {}` 拒绝。",
                    pending.call_id, pending.call_id
                );
            }
        }
        seen_pending = snap.pending.iter().map(|p| p.call_id.clone()).collect();

        std::thread::sleep(Duration::from_millis(200));
    }
}
