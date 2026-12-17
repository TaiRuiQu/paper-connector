use crate::protocol::{CLIENT_ID, OAUTH_SCOPE};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use rand::RngCore;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
#[cfg(not(windows))]
use std::process::{Command as ProcessCommand, Stdio};
#[cfg(windows)]
use std::ffi::OsStr;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::ptr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct ErrorResponse {
    message: Option<String>,
    error: Option<String>,
}

fn random_base64url() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(windows)]
pub fn open_browser(url: &str) {
    let wurl: Vec<u16> = OsStr::new(url)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let open: Vec<u16> = OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            open.as_ptr(),
            wurl.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(windows))]
pub fn open_browser(url: &str) {
    eprintln!("请在浏览器中打开以下地址完成授权（若未自动弹出）：\n{url}");
    if ProcessCommand::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
    {
        return;
    }
    let _ = ProcessCommand::new("gio")
        .args(["open", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn html_page(title: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
         <!doctype html><html><head><meta charset='utf-8'><title>{title}</title>\
         <style>body{{font-family:-apple-system,'Microsoft YaHei UI',sans-serif;display:grid;place-items:center;min-height:90vh;margin:0;background:#f7f7f8;color:#18181b}}\
         .card{{background:#fff;border:1px solid #e4e4e7;border-radius:12px;padding:24px 28px;max-width:420px;text-align:center;box-shadow:0 4px 20px rgba(0,0,0,.05)}}\
         h1{{font-size:18px;margin:0 0 8px}}p{{font-size:14px;color:#52525b;margin:0}}</style></head>\
         <body><div class='card'><h1>{title}</h1><p>{body}</p></div></body></html>"
    )
}

pub async fn login_with_oauth(server_url: &str) -> Result<String, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("无法监听本地回调端口：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("获取本地端口失败：{e}"))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let verifier = random_base64url();
    let state = random_base64url();
    let challenge = s256_challenge(&verifier);

    let auth_url = format!(
        "{server_url}/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&code_challenge={}&code_challenge_method=S256&scope={}&state={}",
        percent_encode(CLIENT_ID),
        percent_encode(&redirect_uri),
        percent_encode(&challenge),
        percent_encode(OAUTH_SCOPE),
        percent_encode(&state),
    );
    open_browser(&auth_url);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(180);
    let code = loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("OAuth 登录超时（3 分钟未完成授权）".to_string());
        }
        let accepted = tokio::time::timeout(remaining, listener.accept())
            .await
            .map_err(|_| "OAuth 登录超时（3 分钟未完成授权）".to_string())?
            .map_err(|e| format!("接收回调失败：{e}"))?;
        let (mut stream, _) = accepted;
        let mut buf = vec![0u8; 8192];
        let n = tokio::time::timeout_at(deadline, stream.read(&mut buf))
            .await
            .map_err(|_| "OAuth 登录超时")?
            .unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let first_line = req.lines().next().unwrap_or("");
        let target = first_line.split_whitespace().nth(1).unwrap_or("/");
        if !target.starts_with("/callback?") {
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        }
        let query = target.splitn(2, '?').nth(1).unwrap_or("");
        let params = parse_query(query);
        if params.get("state").map(String::as_str) != Some(state.as_str()) {
            let resp = html_page("授权校验失败", "State 参数不匹配，请回到客户端重试。");
            let _ = stream.write_all(resp.as_bytes()).await;
            return Err("OAuth state 校验失败".to_string());
        }
        if let Some(err) = params.get("error") {
            let resp = html_page("未完成授权", "你取消了本次授权，可关闭此页面。");
            let _ = stream.write_all(resp.as_bytes()).await;
            return Err(format!("用户拒绝授权 ({err})"));
        }
        if let Some(code) = params.get("code").filter(|c| !c.is_empty()) {
            let resp = html_page(
                "Paper Local Connector 登录成功",
                "授权已完成，你可以关闭此标签页并回到客户端。",
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            break code.clone();
        }
        let resp = html_page("授权失败", "回调缺少授权码，请重试。");
        let _ = stream.write_all(resp.as_bytes()).await;
        return Err("OAuth 回调缺少授权码".to_string());
    };

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败：{e}"))?;

    let res = client
        .post(format!("{server_url}/api/v1/oauth-provider/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", &redirect_uri),
            ("code", &code),
            ("code_verifier", &verifier),
        ])
        .send()
        .await
        .map_err(|e| format!("兑换访问令牌失败：{e}"))?;

    if !res.status().is_success() {
        let err: ErrorResponse = res.json().await.unwrap_or(ErrorResponse {
            message: None,
            error: None,
        });
        return Err(err
            .message
            .or(err.error)
            .unwrap_or_else(|| "兑换访问令牌被服务端拒绝".to_string()));
    }

    let token: TokenResponse = res
        .json()
        .await
        .map_err(|e| format!("解析令牌响应失败：{e}"))?;
    Ok(token.access_token)
}

pub async fn revoke_token(server_url: &str, token: &str) {
    let Ok(client) = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
    else {
        return;
    };
    let _ = client
        .post(format!("{server_url}/api/v1/oauth-provider/revoke"))
        .json(&serde_json::json!({
            "token": token,
            "client_id": CLIENT_ID,
        }))
        .send()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pkce_and_url_helpers() {
        assert_eq!(
            s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(
            percent_encode("http://127.0.0.1:8080/callback?a=1 2"),
            "http%3A%2F%2F127.0.0.1%3A8080%2Fcallback%3Fa%3D1%202"
        );
        assert_eq!(
            percent_decode("hello%20world%2Btest+ok"),
            "hello world+test ok"
        );
        let params = parse_query("code=abc%3D1&state=xyz+1");
        assert_eq!(params.get("code").map(String::as_str), Some("abc=1"));
        assert_eq!(params.get("state").map(String::as_str), Some("xyz 1"));
    }
}
