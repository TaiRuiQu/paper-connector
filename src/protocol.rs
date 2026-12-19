use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROTOCOL_VERSION: u32 = 2;
pub const CLIENT_ID: &str = "paper-local-connector";
pub const OAUTH_SCOPE: &str = "connector";
pub const CONNECTOR_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Approve,
    Auto,
    FullAccess,
}

impl PermissionMode {
    pub fn label(self) -> &'static str {
        match self {
            PermissionMode::Approve => "Approve（逐步审批）",
            PermissionMode::Auto => "Auto Mode（模型审批）",
            PermissionMode::FullAccess => "Full Access（完全权限）",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Telemetry {
    pub cpu_percent: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
    pub uptime_seconds: u64,
    pub active_calls: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagePayload {
    pub data: String,
    pub mime: String,
}

#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub call_id: String,
    pub action: String,
    pub input: Value,
    pub summary: String,
    #[allow(dead_code)]
    pub received_at: String,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    #[allow(dead_code)]
    pub seq: u64,
    pub time: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    SignedOut,
    SigningIn,
    Connecting,
    Connected,
    Reconnecting(String),
    Error(String),
}

impl ConnectionStatus {
    pub fn label(&self) -> String {
        match self {
            ConnectionStatus::SignedOut => "未登录".to_string(),
            ConnectionStatus::SigningIn => "正在等待浏览器完成 OAuth 授权…".to_string(),
            ConnectionStatus::Connecting => "正在连接服务端…".to_string(),
            ConnectionStatus::Connected => "已连接".to_string(),
            ConnectionStatus::Reconnecting(reason) => format!("连接中断，准备重连：{reason}"),
            ConnectionStatus::Error(err) => format!("错误：{err}"),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage<'a> {
    Hello {
        supports_auto: bool,
        protocol: u32,
        device_id: &'a str,
        hostname: &'a str,
        username: &'a str,
        os_version: &'a str,
        arch: &'a str,
        cwd: &'a str,
        connector_version: &'a str,
        mode: PermissionMode,
        telemetry: &'a Telemetry,
    },
    Telemetry {
        telemetry: &'a Telemetry,
    },
    ModeChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        review_id: Option<&'a str>,
        mode: PermissionMode,
    },
    ApprovalDecision {
        call_id: &'a str,
        decision: &'a str,
    },
    ToolResult {
        call_id: &'a str,
        success: bool,
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        image: Option<ImagePayload>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Welcome {
        user: WelcomeUser,
        #[allow(dead_code)]
        server_time: u64,
    },
    Error {
        message: String,
    },
    SetMode {
        review_id: Option<String>,
        review_model: Option<String>,
        mode: PermissionMode,
    },
    ApprovalRequest {
        call_id: String,
        action: String,
        input: Value,
        summary: String,
    },
    ApprovalResolved {
        call_id: String,
        decision: String,
        #[allow(dead_code)]
        by: String,
    },
    ToolRequest {
        review_id: Option<String>,
        call_id: String,
        action: String,
        input: Value,
        #[allow(dead_code)]
        summary: String,
    },
    CancelCall {
        call_id: String,
    },
    Disconnect {
        reason: String,
    },
}

#[derive(Debug, Deserialize)]
pub struct WelcomeUser {
    #[allow(dead_code)]
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub enum Command {
    Login,
    Logout,
    Reconnect,
    SetMode(PermissionMode),
    DecideApproval { call_id: String, approve: bool },
    CancelActive,
    UpdateConfig { server_url: String, cwd: String },
    Shutdown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protocol_roundtrip() {
        let hello = ClientMessage::Hello {
            supports_auto: true,
            protocol: PROTOCOL_VERSION,
            device_id: "dev-1",
            hostname: "WIN-TEST",
            username: "alice",
            os_version: "Windows 11",
            arch: "x86_64",
            cwd: "C:\\work",
            connector_version: CONNECTOR_VERSION,
            mode: PermissionMode::Approve,
            telemetry: &Telemetry::default(),
        };
        let v = serde_json::to_value(&hello).unwrap();
        assert_eq!(v["type"], "hello");
        assert_eq!(v["mode"], "approve");

        let parsed: ServerMessage = serde_json::from_str(
            r#"{"type":"approval_request","call_id":"c1","action":"exec","input":{"command":"dir"},"summary":"PowerShell: dir"}"#,
        )
        .unwrap();
        match parsed {
            ServerMessage::ApprovalRequest {
                call_id, action, ..
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(action, "exec");
            }
            _ => panic!("unexpected variant"),
        }
    }
}
