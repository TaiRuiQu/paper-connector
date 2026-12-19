use crate::config::{clear_token, load_token, normalize_server_url, save_token};
use crate::oauth::{login_with_oauth, revoke_token};
use crate::protocol::{
    ClientMessage, Command, ConnectionStatus, PendingApproval, ServerMessage, CONNECTOR_VERSION,
    PROTOCOL_VERSION,
};
use crate::state::{notify, now_hms, SharedState, WM_APP_APPROVAL, WM_APP_REFRESH};
use crate::sysinfo::{arch, collect_telemetry, hostname, os_version, username, CpuSampler};
use crate::tools::run_tool;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

#[cfg(not(test))]
use crate::config::save_config;

// WebSocket tests switch modes without overwriting the user's actual config.
#[cfg(test)]
fn save_config(_: &crate::config::Config) -> Result<(), String> {
    Ok(())
}

struct PendingEntry {
    action: String,
    input: Value,
    summary: String,
}

pub async fn run_service(state: SharedState, cmd_rx: mpsc::UnboundedReceiver<Command>) {
    let token = load_token(&state.lock().unwrap().config.server_url);
    serve(state, cmd_rx, token).await
}

async fn serve(
    state: SharedState,
    mut cmd_rx: mpsc::UnboundedReceiver<Command>,
    mut current_token: Option<String>,
) {
    let sampler = Arc::new(Mutex::new(CpuSampler::default()));
    // Prime CPU sampler
    {
        let mut s = sampler.lock().unwrap();
        let _ = s.sample();
    }

    let pending_map: Arc<Mutex<HashMap<String, PendingEntry>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let cancel_map: Arc<Mutex<HashMap<String, oneshot::Sender<()>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let mut attempt: u32 = 0;
    let mut should_connect = current_token.is_some();

    loop {
        if !should_connect || current_token.is_none() {
            match cmd_rx.recv().await {
                Some(cmd) => {
                    if handle_offline_cmd(
                        cmd,
                        &state,
                        &mut current_token,
                        &mut should_connect,
                        &mut attempt,
                    )
                    .await
                    {
                        return;
                    }
                    continue;
                }
                None => return,
            }
        }

        let token = current_token.clone().unwrap();
        let server_url = state.lock().unwrap().config.server_url.clone();
        let ws_url = format!(
            "{}/chat/api/connectors/local/ws",
            server_url
                .replacen("https://", "wss://", 1)
                .replacen("http://", "ws://", 1)
        );

        {
            let mut s = state.lock().unwrap();
            s.status = ConnectionStatus::Connecting;
            s.notify_ui(WM_APP_REFRESH);
        }

        let mut req = match ws_url.into_client_request() {
            Ok(r) => r,
            Err(e) => {
                let mut s = state.lock().unwrap();
                s.status = ConnectionStatus::Error(format!("无效的服务端地址：{e}"));
                s.notify_ui(WM_APP_REFRESH);
                should_connect = false;
                continue;
            }
        };
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
            req.headers_mut().insert("Authorization", val);
        }

        let connect_res = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            tokio_tungstenite::connect_async(req),
        )
        .await
        .unwrap_or_else(|_| {
            Err(tokio_tungstenite::tungstenite::Error::Io(
                std::io::ErrorKind::TimedOut.into(),
            ))
        });
        let (ws_stream, _) = match connect_res {
            Ok(pair) => pair,
            Err(err) => {
                let err_str = err.to_string();
                let auth_rejected = err_str.contains("401") || err_str.contains("403");
                {
                    let mut s = state.lock().unwrap();
                    if auth_rejected {
                        s.status = ConnectionStatus::Error(
                            "登录已失效或当前账号无权使用本地连接器，请在网页端确认账号状态后重新登录".to_string(),
                        );
                        s.push_log("连接被拒绝（401/403），已停止重连");
                        should_connect = false;
                        if err_str.contains("401") {
                            clear_token();
                            current_token = None;
                        }
                    } else {
                        s.status = ConnectionStatus::Reconnecting(err_str.clone());
                        s.push_log(format!("连接失败：{err_str}"));
                    }
                    s.notify_ui(WM_APP_REFRESH);
                }
                if !should_connect {
                    continue;
                }
                let wait_secs = (2u64.pow(attempt.min(4))).min(30);
                attempt = attempt.saturating_add(1);
                if wait_or_command(
                    wait_secs,
                    &mut cmd_rx,
                    &state,
                    &mut current_token,
                    &mut should_connect,
                    &mut attempt,
                )
                .await
                {
                    return;
                }
                continue;
            }
        };

        // Old tasks must never send their output through a later login.
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        pending_map.lock().unwrap().clear();

        let (mut write, mut read) = ws_stream.split();

        // Send Hello
        {
            let (cfg, t) = {
                let s = state.lock().unwrap();
                let mut g = sampler.lock().unwrap();
                let t = collect_telemetry(&mut g, &s.config.cwd, s.active_calls.len());
                (s.config.clone(), t)
            };
            let hello = ClientMessage::Hello {
                supports_auto: true,
                protocol: PROTOCOL_VERSION,
                device_id: &cfg.device_id,
                hostname: &hostname(),
                username: &username(),
                os_version: &os_version(),
                arch: &arch(),
                cwd: &cfg.cwd,
                connector_version: CONNECTOR_VERSION,
                mode: crate::protocol::PermissionMode::Approve,
                telemetry: &t,
            };
            if let Ok(json) = serde_json::to_string(&hello) {
                if write.send(Message::Text(json)).await.is_err() {
                    continue;
                }
            }
        }

        let mut telemetry_tick = tokio::time::interval(std::time::Duration::from_secs(5));
        telemetry_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut review_id: Option<String> = None;
        let mut welcomed = false;
        let mut heard = tokio::time::Instant::now();
        let mut reconnect_now = false;
        let mut disconnect_reason: Option<String> = None;

        loop {
            tokio::select! {
                _ = telemetry_tick.tick() => {
                    if heard.elapsed().as_secs() > 45 { break; }
                    let t = {
                        let s = state.lock().unwrap();
                        let mut g = sampler.lock().unwrap();
                        collect_telemetry(&mut g, &s.config.cwd, s.active_calls.len())
                    };
                    {
                        let mut s = state.lock().unwrap();
                        s.telemetry = t.clone();
                        s.notify_ui(WM_APP_REFRESH);
                    }
                    if let Ok(json) = serde_json::to_string(&ClientMessage::Telemetry { telemetry: &t }) {
                        if write.send(Message::Text(json)).await.is_err() {
                            break;
                        }
                    }
                }
                Some(outgoing) = out_rx.recv() => {
                    if write.send(Message::Text(outgoing)).await.is_err() {
                        break;
                    }
                }
                incoming = read.next() => {
                    heard = tokio::time::Instant::now();
                    match incoming {
                        Some(Ok(Message::Text(txt))) => {
                            if let Ok(msg) = serde_json::from_str::<ServerMessage>(&txt) {
                                if !welcomed && !matches!(msg, ServerMessage::Welcome { .. } | ServerMessage::Disconnect { .. } | ServerMessage::Error { .. }) {
                                    break;
                                }
                                match msg {
                                    ServerMessage::Welcome { user, .. } => {
                                        attempt = 0;
                                        let mut s = state.lock().unwrap();
                                        if welcomed { break; }
                                        welcomed = true;
                                        s.config.select_account(&user.id);
                                        if s.config.mode == crate::protocol::PermissionMode::FullAccess {
                                            if let Ok(json) = serde_json::to_string(&ClientMessage::ModeChanged { mode: s.config.mode, review_id: None }) {
                                                let _ = out_tx.send(json);
                                            }
                                        }
                                        s.status = ConnectionStatus::Connected;
                                        s.user_name = Some(user.name.clone());
                                        s.push_log(format!("已连接服务端（账号：{}）", user.name));
                                        s.notify_ui(WM_APP_REFRESH);
                                    }
                                    ServerMessage::Error { message } => {
                                        let mut s = state.lock().unwrap();
                                        s.status = ConnectionStatus::Error(message.clone());
                                        s.push_log(format!("服务端错误：{message}"));
                                        s.notify_ui(WM_APP_REFRESH);
                                        should_connect = false;
                                        break;
                                    }
                                    ServerMessage::Disconnect { reason } => {
                                        disconnect_reason = Some(reason);
                                        should_connect = false;
                                        break;
                                    }
                                    ServerMessage::SetMode { mode, review_id: next, review_model } => {
                                        let auto = mode == crate::protocol::PermissionMode::Auto;
                                        if auto && (next.as_deref().unwrap_or_default().is_empty() || review_model.as_deref().unwrap_or_default().is_empty()) {
                                            continue;
                                        }
                                        review_id = if auto { next } else { None };
                                        let mut s = state.lock().unwrap();
                                        s.config.mode = mode;
                                        let _ = save_config(&s.config);
                                        if let Ok(json) = serde_json::to_string(&ClientMessage::ModeChanged { mode, review_id: review_id.as_deref() }) {
                                            let _ = out_tx.send(json);
                                        }
                                        s.push_log(format!("网页端切换权限模式为：{}", mode.label()));
                                        if auto {
                                            s.push_log(format!("本次连接的审批模型：{}", review_model.unwrap_or_default()));
                                        }
                                        s.notify_ui(WM_APP_REFRESH);
                                    }
                                    ServerMessage::ApprovalRequest { call_id, action, input, summary } => {
                                        pending_map.lock().unwrap().insert(
                                            call_id.clone(),
                                            PendingEntry {
                                                action: action.clone(),
                                                input: input.clone(),
                                                summary: summary.clone(),
                                            },
                                        );
                                        let mut s = state.lock().unwrap();
                                        s.pending.push(PendingApproval {
                                            call_id,
                                            action,
                                            input,
                                            summary: summary.clone(),
                                            received_at: now_hms(),
                                        });
                                        s.push_log(format!("等待审批：{summary}"));
                                        s.notify_ui(WM_APP_APPROVAL);
                                    }
                                    ServerMessage::ApprovalResolved { call_id, decision, .. } => {
                                        let entry = pending_map.lock().unwrap().remove(&call_id);
                                        {
                                            let mut s = state.lock().unwrap();
                                            s.pending.retain(|p| p.call_id != call_id);
                                            s.notify_ui(WM_APP_REFRESH);
                                        }
                                        if let Some(item) = entry {
                                            if decision == "approve" {
                                                spawn_tool_call(
                                                    call_id,
                                                    item.action,
                                                    item.input,
                                                    item.summary,
                                                    &state,
                                                    &sampler,
                                                    &out_tx,
                                                    &cancel_map,
                                                );
                                            } else {
                                                let mut s = state.lock().unwrap();
                                                s.push_log(format!("操作已拒绝：{}", item.summary));
                                                s.notify_ui(WM_APP_REFRESH);
                                            }
                                        }
                                    }
                                    ServerMessage::ToolRequest { call_id, action, input, summary, review_id: reviewed } => {
                                        let local_mode = state.lock().unwrap().config.mode;
                                        let allowed = match local_mode {
                                            crate::protocol::PermissionMode::Approve => false,
                                            crate::protocol::PermissionMode::Auto => review_id.is_some() && reviewed == review_id,
                                            crate::protocol::PermissionMode::FullAccess => reviewed.is_none(),
                                        };
                                        if !allowed {
                                            // Stale server mode: reject the unapproved request.
                                            let result = ClientMessage::ToolResult {
                                                call_id: &call_id, success: false,
                                                text: "Approval required. Retry in approve mode.".into(),
                                                exit_code: None, image: None,
                                            };
                                            if let Ok(json) = serde_json::to_string(&result) {
                                                let _ = out_tx.send(json);
                                            }
                                        } else {
                                            spawn_tool_call(
                                                call_id,
                                                action,
                                                input,
                                                summary,
                                                &state,
                                                &sampler,
                                                &out_tx,
                                                &cancel_map,
                                            );
                                        }
                                    }
                                    ServerMessage::CancelCall { call_id } => {
                                        if let Some(tx) = cancel_map.lock().unwrap().remove(&call_id) {
                                            let _ = tx.send(());
                                        }
                                    }
                                }
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            let _ = write.send(Message::Pong(payload)).await;
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        Command::Shutdown => {
                            cancel_all(&cancel_map);
                            let _ = write.close().await;
                            return;
                        }
                        Command::Logout => {
                            cancel_all(&cancel_map);
                            let _ = write.close().await;
                            if let Some(tok) = current_token.take() {
                                let url = state.lock().unwrap().config.server_url.clone();
                                revoke_token(&url, &tok).await;
                            }
                            clear_token();
                            should_connect = false;
                            let mut s = state.lock().unwrap();
                            s.user_name = None;
                            s.pending.clear();
                            s.active_calls.clear();
                            s.status = ConnectionStatus::SignedOut;
                            s.push_log("已退出登录并清除本地令牌");
                            s.notify_ui(WM_APP_REFRESH);
                            break;
                        }
                        Command::Reconnect => {
                            cancel_all(&cancel_map);
                            let _ = write.close().await;
                            reconnect_now = true;
                            attempt = 0;
                            break;
                        }
                        Command::Login => {
                            // Already connected; trigger fresh login
                            cancel_all(&cancel_map);
                            let _ = write.close().await;
                            let _ = handle_offline_cmd(
                                Command::Login,
                                &state,
                                &mut current_token,
                                &mut should_connect,
                                &mut attempt,
                            ).await;
                            reconnect_now = true;
                            break;
                        }
                        Command::SetMode(mode) => {
                            review_id = None;
                            {
                                let mut s = state.lock().unwrap();
                                s.config.mode = mode;
                                let _ = save_config(&s.config);
                                s.push_log(format!("切换权限模式为：{}", mode.label()));
                                s.notify_ui(WM_APP_REFRESH);
                            }
                            if welcomed { if let Ok(json) = serde_json::to_string(&ClientMessage::ModeChanged { mode, review_id: review_id.as_deref() }) {
                                let _ = out_tx.send(json);
                            } }
                        }
                        Command::DecideApproval { call_id, approve } => {
                            // Only the hub can resolve the race with web denial, cancellation or expiry.
                            if !pending_map.lock().unwrap().contains_key(&call_id) { continue; }
                            {
                                let mut s = state.lock().unwrap();
                                if !s.pending.iter().any(|p| p.call_id == call_id) { continue; }
                                s.pending.retain(|p| p.call_id != call_id);
                                s.notify_ui(WM_APP_REFRESH);
                            }

                            let decision = if approve { "approve" } else { "deny" };
                            if let Ok(json) = serde_json::to_string(&ClientMessage::ApprovalDecision {
                                call_id: &call_id, decision,
                            }) {
                                let _ = out_tx.send(json);
                            }
                        }
                        Command::CancelActive => {
                            cancel_all(&cancel_map);
                            let mut s = state.lock().unwrap();
                            s.push_log("已请求中止当前运行中的本地操作");
                            s.notify_ui(WM_APP_REFRESH);
                        }
                        Command::UpdateConfig { server_url, cwd } => {
                            if let Ok(normalized) = normalize_server_url(&server_url) {
                                let changed;
                                {
                                    let mut s = state.lock().unwrap();
                                    if s.config.server_url != normalized {
                                        s.push_log("切换服务器前，请先退出登录。");
                                        s.notify_ui(WM_APP_REFRESH);
                                        continue;
                                    }
                                    let next_cwd = cwd.trim();
                                    let cwd_changed = !next_cwd.is_empty() && s.config.cwd != next_cwd;
                                    changed = cwd_changed;
                                    s.config.server_url = normalized;
                                    if !next_cwd.is_empty() {
                                        s.config.cwd = next_cwd.to_string();
                                    }
                                    let _ = save_config(&s.config);
                                    s.push_log("已保存服务端与工作目录配置");
                                    s.notify_ui(WM_APP_REFRESH);
                                }
                                if changed {
                                    let _ = write.close().await;
                                    reconnect_now = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Cleanup after disconnect
        pending_map.lock().unwrap().clear();
        cancel_all(&cancel_map);
        {
            let mut s = state.lock().unwrap();
            if s.config.mode == crate::protocol::PermissionMode::Auto {
                s.config.mode = crate::protocol::PermissionMode::Approve;
            }
            s.pending.clear();
            s.active_calls.clear();
            if let Some(reason) = disconnect_reason {
                s.status = ConnectionStatus::Error(reason.clone());
                s.push_log(format!("连接已断开：{reason}"));
            } else if should_connect && !reconnect_now {
                s.status = ConnectionStatus::Reconnecting("连接已断开".to_string());
                s.push_log("连接已断开，准备重连");
            }
            s.notify_ui(WM_APP_REFRESH);
        }

        if should_connect && !reconnect_now {
            let wait_secs = (2u64.pow(attempt.min(4))).min(30);
            attempt = attempt.saturating_add(1);
            if wait_or_command(
                wait_secs,
                &mut cmd_rx,
                &state,
                &mut current_token,
                &mut should_connect,
                &mut attempt,
            )
            .await
            {
                return;
            }
        }
    }
}

fn spawn_tool_call(
    call_id: String,
    action: String,
    input: Value,
    summary: String,
    state: &SharedState,
    sampler: &Arc<Mutex<CpuSampler>>,
    out_tx: &mpsc::UnboundedSender<String>,
    cancel_map: &Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>,
) {
    let (cancel_tx, cancel_rx) = oneshot::channel();
    cancel_map
        .lock()
        .unwrap()
        .insert(call_id.clone(), cancel_tx);

    let (base_cwd, active_count) = {
        let mut s = state.lock().unwrap();
        s.active_calls.insert(call_id.clone(), summary.clone());
        s.push_log(format!("开始执行：{summary}"));
        s.notify_ui(WM_APP_REFRESH);
        (s.config.cwd.clone(), s.active_calls.len())
    };

    let state = Arc::clone(state);
    let sampler = Arc::clone(sampler);
    let out_tx = out_tx.clone();
    let cancel_map = Arc::clone(cancel_map);

    tokio::spawn(async move {
        let result = run_tool(&action, input, &base_cwd, sampler, active_count, cancel_rx).await;
        cancel_map.lock().unwrap().remove(&call_id);
        {
            let mut s = state.lock().unwrap();
            s.active_calls.remove(&call_id);
            let status = if result.success { "完成" } else { "失败" };
            s.push_log(format!("{status}：{summary}"));
            s.notify_ui(WM_APP_REFRESH);
        }
        let msg = ClientMessage::ToolResult {
            call_id: &call_id,
            success: result.success,
            text: result.text,
            exit_code: result.exit_code,
            image: result.image,
        };
        if let Ok(json) = serde_json::to_string(&msg) {
            let _ = out_tx.send(json);
        }
    });
}

fn cancel_all(cancel_map: &Arc<Mutex<HashMap<String, oneshot::Sender<()>>>>) {
    let mut guard = cancel_map.lock().unwrap();
    for (_, tx) in guard.drain() {
        let _ = tx.send(());
    }
}

async fn handle_offline_cmd(
    cmd: Command,
    state: &SharedState,
    current_token: &mut Option<String>,
    should_connect: &mut bool,
    attempt: &mut u32,
) -> bool {
    match cmd {
        Command::Shutdown => return true,
        Command::Login => {
            let server_url = state.lock().unwrap().config.server_url.clone();
            {
                let mut s = state.lock().unwrap();
                s.status = ConnectionStatus::SigningIn;
                s.push_log("打开浏览器进行 OAuth 登录…");
                s.notify_ui(WM_APP_REFRESH);
            }
            match login_with_oauth(&server_url).await {
                Ok(tok) => {
                    if let Err(e) = save_token(&server_url, &tok) {
                        let mut s = state.lock().unwrap();
                        s.status = ConnectionStatus::Error(e);
                        s.notify_ui(WM_APP_REFRESH);
                        return false;
                    }
                    if let Some(old) = current_token.replace(tok) {
                        revoke_token(&server_url, &old).await;
                    }
                    *should_connect = true;
                    *attempt = 0;
                    let mut s = state.lock().unwrap();
                    s.push_log("OAuth 授权成功，正在连接服务端…");
                    s.notify_ui(WM_APP_REFRESH);
                }
                Err(e) => {
                    let mut s = state.lock().unwrap();
                    s.status = ConnectionStatus::Error(e.clone());
                    s.push_log(format!("登录失败：{e}"));
                    s.notify_ui(WM_APP_REFRESH);
                }
            }
        }
        Command::Reconnect => {
            if current_token.is_some() {
                *should_connect = true;
                *attempt = 0;
            }
        }
        Command::Logout => {
            if let Some(tok) = current_token.take() {
                let url = state.lock().unwrap().config.server_url.clone();
                revoke_token(&url, &tok).await;
            }
            clear_token();
            *should_connect = false;
            let mut s = state.lock().unwrap();
            s.user_name = None;
            s.status = ConnectionStatus::SignedOut;
            s.push_log("已退出登录");
            s.notify_ui(WM_APP_REFRESH);
        }
        Command::SetMode(mode) => {
            let mut s = state.lock().unwrap();
            s.config.mode = mode;
            let _ = save_config(&s.config);
            s.push_log(format!("切换权限模式为：{}", mode.label()));
            s.notify_ui(WM_APP_REFRESH);
        }
        Command::UpdateConfig { server_url, cwd } => match normalize_server_url(&server_url) {
            Ok(normalized) => {
                let mut s = state.lock().unwrap();
                if current_token.is_some() && s.config.server_url != normalized {
                    s.status = ConnectionStatus::Error("切换服务器前，请先退出登录。".into());
                    s.notify_ui(WM_APP_REFRESH);
                    return false;
                }
                s.config.server_url = normalized;
                if !cwd.trim().is_empty() {
                    s.config.cwd = cwd.trim().to_string();
                }
                let _ = save_config(&s.config);
                s.push_log("已保存配置");
                s.notify_ui(WM_APP_REFRESH);
            }
            Err(e) => {
                let mut s = state.lock().unwrap();
                s.status = ConnectionStatus::Error(e);
                s.notify_ui(WM_APP_REFRESH);
            }
        },
        Command::DecideApproval { .. } | Command::CancelActive => {
            notify(state);
        }
    }
    false
}

async fn wait_or_command(
    secs: u64,
    cmd_rx: &mut mpsc::UnboundedReceiver<Command>,
    state: &SharedState,
    current_token: &mut Option<String>,
    should_connect: &mut bool,
    attempt: &mut u32,
) -> bool {
    let sleep = tokio::time::sleep(std::time::Duration::from_secs(secs));
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return false,
            maybe = cmd_rx.recv() => {
                match maybe {
                    Some(cmd) => {
                        let exit = handle_offline_cmd(cmd, state, current_token, should_connect, attempt).await;
                        if exit {
                            return true;
                        }
                        if !*should_connect || *attempt == 0 {
                            return false;
                        }
                    }
                    None => return true,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::state::AppState;
    use serde_json::json;
    use tokio::time::{timeout, Duration};

    async fn next_control(
        hub: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    ) -> Value {
        loop {
            let msg = hub.next().await.unwrap().unwrap().into_text().unwrap();
            let msg: Value = serde_json::from_str(&msg).unwrap();
            if msg["type"] != "telemetry" {
                return msg;
            }
        }
    }

    #[tokio::test]
    async fn desktop_checks_auto_grants_and_waits_for_manual_decisions() {
        timeout(Duration::from_secs(8), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let cfg = Config {
                server_url: format!("http://{}", listener.local_addr().unwrap()),
                ..Config::default()
            };
            let state = Arc::new(Mutex::new(AppState::new(cfg, true)));
            let (tx, rx) = mpsc::unbounded_channel();
            let client = tokio::spawn(serve(state.clone(), rx, Some("test".into())));
            let (socket, _) = listener.accept().await.unwrap();
            let mut hub = tokio_tungstenite::accept_async(socket).await.unwrap();
            let hello = hub.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(serde_json::from_str::<Value>(&hello).unwrap()["type"], "hello");
            hub.send(Message::Text(json!({"type":"welcome", "user":{"id":"1","name":"test"}, "server_time":1}).to_string())).await.unwrap();
            // Each web selection gets a fresh grant. Missing and stale grants must
            // fail without dispatch, including after leaving Auto Mode locally.
            assert_eq!(serde_json::from_str::<Value>(&hello).unwrap()["supports_auto"], true);
            for (id, grant, expected) in [
                ("missing", None, false),
                ("current", Some("r1"), true),
                ("stale", Some("r1"), false),
                ("disabled", Some("r2"), false),
            ] {
                if id == "missing" || id == "stale" {
                    let next = if id == "missing" { "r1" } else { "r2" };
                    hub.send(Message::Text(json!({"type":"set_mode","mode":"auto","review_id":next,"review_model":"sdk:test:model"}).to_string())).await.unwrap();
                    let ack = next_control(&mut hub).await;
                    assert_eq!(ack, json!({"type":"mode_changed","mode":"auto","review_id":next}));
                    let saved = serde_json::to_value(&state.lock().unwrap().config).unwrap();
                    assert_eq!(saved["mode"], "approve");
                }
                if id == "disabled" {
                    tx.send(Command::SetMode(crate::protocol::PermissionMode::Approve)).unwrap();
                    assert_eq!(next_control(&mut hub).await["mode"], "approve");
                }
                hub.send(Message::Text(json!({"type":"tool_request","action":"sysinfo","input":{},"summary":"info","call_id":id,"review_id":grant}).to_string())).await.unwrap();
                let result=next_control(&mut hub).await;
                assert_eq!(result["call_id"], id);
                assert_eq!(result["success"], expected);
            }
            for (id, decision) in [("first", "deny"), ("second", "approve")] {
                hub.send(Message::Text(json!({"type":"approval_request", "action":"exec", "input":{"command":"echo ok","shell":"cmd"}, "summary":"echo", "call_id":id}).to_string())).await.unwrap();
                while state.lock().unwrap().pending.is_empty() { tokio::task::yield_now().await; }
                tx.send(Command::DecideApproval {call_id:id.into(), approve:true}).unwrap();
                let msg = next_control(&mut hub).await;
                assert_eq!(msg["type"], "approval_decision");
                assert_eq!(msg["call_id"], id);
                hub.send(Message::Text(json!({"type":"approval_resolved","by":"web","decision":decision, "call_id":id}).to_string())).await.unwrap();
            }
            let msg = next_control(&mut hub).await;
            assert_eq!(msg["type"], "tool_result");
            assert_eq!(msg["call_id"], "second");
            assert_eq!(msg["success"], true);
            tx.send(Command::Shutdown).unwrap();
            client.await.unwrap();
        }).await.unwrap();
    }
}
