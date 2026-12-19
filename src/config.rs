use crate::protocol::PermissionMode;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
#[cfg(windows)]
use std::ptr;
#[cfg(windows)]
use windows_sys::Win32::Foundation::LocalFree;
#[cfg(windows)]
use windows_sys::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

pub const DEFAULT_SERVER_URL: &str = "https://paperagent.work";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub server_url: String,
    #[serde(serialize_with = "persist_mode")]
    pub mode: PermissionMode,
    #[serde(default)]
    pub mode_owner: Option<(String, String)>,
    pub cwd: String,
    pub device_id: String,
}

// Auto requires a live, web-selected reviewer. Never restore it or a previous Full Access.
fn persist_mode<S: serde::Serializer>(
    mode: &PermissionMode,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match mode {
        PermissionMode::Auto => PermissionMode::Approve.serialize(serializer),
        other => other.serialize(serializer),
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_url: DEFAULT_SERVER_URL.to_string(),
            mode: PermissionMode::Approve,
            mode_owner: None,
            cwd: default_cwd(),
            device_id: random_hex_id(),
        }
    }
}

impl Config {
    pub fn select_account(&mut self, user_id: &str) {
        let owner = (self.server_url.clone(), user_id.to_owned());
        if self.mode_owner.as_ref() != Some(&owner) {
            self.mode = PermissionMode::Approve;
            self.mode_owner = Some(owner);
        }
    }
}

#[cfg(windows)]
fn default_cwd() -> String {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::current_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|_| "C:\\".to_string())
}

#[cfg(not(windows))]
fn default_cwd() -> String {
    std::env::var("HOME")
        .or_else(|_| std::env::current_dir().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|_| "/".to_string())
}

fn random_hex_id() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(windows)]
pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("PaperConnector")
}

#[cfg(not(windows))]
pub fn app_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("paper-connector");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".config").join("paper-connector");
    }
    std::env::temp_dir().join("paper-connector")
}

fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

fn token_path() -> PathBuf {
    app_dir().join("token.bin")
}

pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("请填写服务端地址".to_string());
    }
    let url = reqwest::Url::parse(trimmed).map_err(|_| "服务端地址无效")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || (local && url.scheme() == "http"))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("请使用 HTTPS 站点地址（本机测试可用 HTTP），不含路径、账号或参数".into());
    }
    Ok(url.origin().ascii_serialization())
}

pub fn load_config() -> Config {
    let path = config_path();
    if let Ok(text) = fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<Config>(&text) {
            if cfg.device_id.trim().is_empty() {
                cfg.device_id = random_hex_id();
            }
            if cfg.cwd.trim().is_empty() {
                cfg.cwd = default_cwd();
            }
            cfg.server_url =
                normalize_server_url(&cfg.server_url).unwrap_or_else(|_| DEFAULT_SERVER_URL.into());
            return cfg;
        }
    }
    let cfg = Config::default();
    let _ = save_config(&cfg);
    cfg
}

pub fn save_config(cfg: &Config) -> Result<(), String> {
    let dir = app_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(config_path(), json).map_err(|e| format!("无法保存配置：{e}"))
}

pub fn save_token(server: &str, token: &str) -> Result<(), String> {
    let dir = app_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("无法创建配置目录：{e}"))?;
    let data = serde_json::to_vec(&(server, token)).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    {
        let encrypted = dpapi_protect(&data)?;
        fs::write(token_path(), encrypted).map_err(|e| format!("无法保存令牌：{e}"))
    }
    #[cfg(not(windows))]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let path = token_path();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("无法保存令牌：{e}"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("无法设置令牌文件权限：{e}"))?;
        file.write_all(&data)
            .map_err(|e| format!("无法保存令牌：{e}"))
    }
}

pub fn load_token(server: &str) -> Option<String> {
    let bytes = fs::read(token_path()).ok()?;
    #[cfg(windows)]
    let plain = dpapi_unprotect(&bytes).ok()?;
    #[cfg(not(windows))]
    let plain = bytes;
    bound_token(&plain, server)
}

fn bound_token(data: &[u8], server: &str) -> Option<String> {
    let (origin, token): (String, String) = serde_json::from_slice(data).ok()?;
    (origin == server && !token.is_empty()).then_some(token)
}

pub fn clear_token() {
    let _ = fs::remove_file(token_path());
}

#[cfg(windows)]
fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &mut in_blob,
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI 加密失败".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let result = slice.to_vec();
    unsafe { LocalFree(out_blob.pbData as _) };
    Ok(result)
}

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut in_blob = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &mut in_blob,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
    };
    if ok == 0 {
        return Err("Windows DPAPI 解密失败".to_string());
    }
    let slice = unsafe { std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize) };
    let result = slice.to_vec();
    unsafe { LocalFree(out_blob.pbData as _) };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_server_url() {
        assert_eq!(
            normalize_server_url(" https://paperagent.work/ ").unwrap(),
            "https://paperagent.work"
        );
        assert_eq!(
            normalize_server_url("http://127.0.0.1:40000").unwrap(),
            "http://127.0.0.1:40000"
        );
        assert!(normalize_server_url("http://example.com").is_err());
        assert!(normalize_server_url("").is_err());
        for bad in [
            "http://localhost.example.org",
            "http://127.0.0.1@example.org",
            "https://example.org/?x",
        ] {
            assert!(normalize_server_url(bad).is_err());
        }
        let data = serde_json::to_vec(&(DEFAULT_SERVER_URL, "test")).unwrap();
        assert_eq!(
            bound_token(&data, DEFAULT_SERVER_URL).as_deref(),
            Some("test")
        );
        assert!(bound_token(&data, "https://other.example").is_none());
        assert!(bound_token(b"legacy", DEFAULT_SERVER_URL).is_none());
    }

    #[test]
    fn mode_persists_only_for_the_same_account_and_server() {
        let mut cfg = Config::default();
        cfg.select_account("first");
        cfg.mode = PermissionMode::FullAccess;
        let mut restored: Config =
            serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        restored.select_account("first");
        assert_eq!(restored.mode, PermissionMode::FullAccess);
        restored.select_account("second");
        assert_eq!(restored.mode, PermissionMode::Approve);
        restored.mode = PermissionMode::FullAccess;
        restored.server_url = "https://another.example".into();
        restored.select_account("second");
        assert_eq!(restored.mode, PermissionMode::Approve);
    }

    #[cfg(windows)]
    #[test]
    fn test_dpapi_roundtrip() {
        let secret = b"connector_token_1234567890";
        let protected = dpapi_protect(secret).expect("protect");
        assert_ne!(protected.as_slice(), secret);
        let recovered = dpapi_unprotect(&protected).expect("unprotect");
        assert_eq!(recovered.as_slice(), secret);
    }
}
