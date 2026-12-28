//! MCP 本机配置与权限模型。
//!
//! 配置文件落在本机数据目录的 `mcp.json`，**不进 vault、不参与云同步**：授权是
//! 本机安全策略，把 A 机的开通状态带到 B 机不合适。适配器进程（`dbhx-mcp-adapter`）
//! 与主进程共用 [`data_dir`] 的路径规则，不依赖 Tauri 的路径解析。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dbhx_model::{ErrorCode, IpcError};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use specta::Type;

const APP_IDENT: &str = "com.dbhx.shell";

/// 全局权限档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum McpMode {
    /// 只读：发现 + 读文件
    #[default]
    Readonly,
    /// 读写：写入类允许；危险操作（exec、删除、覆盖、冲突覆盖传输）需在应用内确认
    Readwrite,
    /// 完全控制：全部放行（锁屏与主机密钥确认仍然生效）
    Full,
}

/// 单个主机的权限档位；`Inherit` 跟随全局。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum HostMcpMode {
    #[default]
    Inherit,
    Readonly,
    Readwrite,
    Full,
}

/// 一个主机的 MCP 策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostPolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: HostMcpMode,
}

/// `mcp.json` 的完整形状。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub global_mode: McpMode,
    #[serde(default = "default_auto_launch")]
    pub auto_launch: bool,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostPolicy>,
}

fn default_auto_launch() -> bool {
    true
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            global_mode: McpMode::Readonly,
            auto_launch: true,
            token: String::new(),
            hosts: BTreeMap::new(),
        }
    }
}

impl McpConfig {
    /// 某个主机当前生效的档位；`None` = 未开通。
    pub fn effective_mode(&self, host_id: &str) -> Option<McpMode> {
        let policy = self.hosts.get(host_id)?;
        if !policy.enabled {
            return None;
        }
        Some(match policy.mode {
            HostMcpMode::Inherit => self.global_mode,
            HostMcpMode::Readonly => McpMode::Readonly,
            HostMcpMode::Readwrite => McpMode::Readwrite,
            HostMcpMode::Full => McpMode::Full,
        })
    }

    pub fn set_host(&mut self, host_id: &str, enabled: bool, mode: HostMcpMode) {
        if !enabled && mode == HostMcpMode::Inherit {
            self.hosts.remove(host_id);
        } else {
            self.hosts
                .insert(host_id.to_string(), HostPolicy { enabled, mode });
        }
    }

    /// 开启服务前保证有令牌；返回当前令牌。
    pub fn ensure_token(&mut self) -> String {
        if self.token.trim().is_empty() {
            self.token = new_token();
        }
        self.token.clone()
    }

    pub fn load(dir: &Path) -> Self {
        match std::fs::read_to_string(config_path(dir)) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!(?e, "mcp.json 解析失败，回落到默认配置（未开启）");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// 原子写：先写临时文件再 rename；Unix 上 0600（含令牌）。
    pub fn save(&self, dir: &Path) -> Result<(), IpcError> {
        std::fs::create_dir_all(dir).map_err(|e| {
            IpcError::new(ErrorCode::Io, format!("无法创建 MCP 配置目录：{e}"), true)
        })?;
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| IpcError::internal(format!("MCP 配置序列化失败：{e}")))?;
        let tmp = dir.join("mcp.json.tmp");
        std::fs::write(&tmp, text)
            .map_err(|e| IpcError::new(ErrorCode::Io, format!("无法写入 MCP 配置：{e}"), true))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, config_path(dir))
            .map_err(|e| IpcError::new(ErrorCode::Io, format!("无法保存 MCP 配置：{e}"), true))?;
        Ok(())
    }
}

pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// 常量时间比较，避免令牌校验被计时侧信道利用。
pub fn token_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// MCP 配置文件、审计日志与 Unix socket 的根目录。
///
/// 与 README 的数据目录表一致；适配器进程无法使用 Tauri 的路径 API，必须在这里
/// 与主进程共用同一套规则。`DBHX_MCP_DATA_DIR` 供测试/隔离使用。
pub fn data_dir() -> PathBuf {
    if let Ok(over) = std::env::var("DBHX_MCP_DATA_DIR") {
        if !over.trim().is_empty() {
            return PathBuf::from(over);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata).join(APP_IDENT);
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.is_empty() {
                return PathBuf::from(profile)
                    .join("AppData")
                    .join("Roaming")
                    .join(APP_IDENT);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join(APP_IDENT);
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(cfg) = std::env::var("XDG_CONFIG_HOME") {
            if !cfg.is_empty() {
                return PathBuf::from(cfg).join(APP_IDENT);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join(".config").join(APP_IDENT);
            }
        }
    }
    PathBuf::from(".").join(APP_IDENT)
}

pub fn config_path(dir: &Path) -> PathBuf {
    dir.join("mcp.json")
}

pub fn audit_path(dir: &Path) -> PathBuf {
    dir.join("logs").join("mcp-audit.jsonl")
}

fn endpoint_override() -> Option<String> {
    std::env::var("DBHX_MCP_ENDPOINT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 跨进程本地端点：Windows 命名管道（固定名，可用 `DBHX_MCP_ENDPOINT` 覆盖供测试/隔离），
/// Unix 数据目录下的 socket 文件（目录 0700、文件 0600）。
#[cfg(windows)]
pub fn pipe_name() -> String {
    endpoint_override().unwrap_or_else(|| r"\\.\pipe\dbhx-shell-mcp".to_string())
}

#[cfg(unix)]
pub fn socket_path() -> PathBuf {
    endpoint_override()
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("mcp.sock"))
}

pub fn endpoint_label() -> String {
    #[cfg(windows)]
    {
        pipe_name()
    }
    #[cfg(unix)]
    {
        socket_path().display().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_mode_inherits_and_overrides() {
        let mut cfg = McpConfig {
            enabled: true,
            global_mode: McpMode::Readwrite,
            ..Default::default()
        };
        // 未开通 → None
        assert_eq!(cfg.effective_mode("h1"), None);
        cfg.set_host("h1", true, HostMcpMode::Inherit);
        assert_eq!(cfg.effective_mode("h1"), Some(McpMode::Readwrite));
        cfg.set_host("h1", true, HostMcpMode::Readonly);
        assert_eq!(cfg.effective_mode("h1"), Some(McpMode::Readonly));
        cfg.set_host("h1", false, HostMcpMode::Full);
        assert_eq!(cfg.effective_mode("h1"), None, "未开通时覆盖档位不生效");
    }

    #[test]
    fn disabled_host_inherit_entry_is_removed() {
        let mut cfg = McpConfig::default();
        cfg.set_host("h1", true, HostMcpMode::Inherit);
        assert!(cfg.hosts.contains_key("h1"));
        cfg.set_host("h1", false, HostMcpMode::Inherit);
        assert!(!cfg.hosts.contains_key("h1"));
    }

    #[test]
    fn config_round_trips_and_saves_privately() {
        let dir = std::env::temp_dir().join(format!("dbhx-mcp-cfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = McpConfig {
            enabled: true,
            global_mode: McpMode::Full,
            auto_launch: false,
            token: "abc".into(),
            ..Default::default()
        };
        cfg.set_host("h1", true, HostMcpMode::Readwrite);
        cfg.save(&dir).unwrap();
        let back = McpConfig::load(&dir);
        assert!(back.enabled);
        assert_eq!(back.global_mode, McpMode::Full);
        assert!(!back.auto_launch);
        assert_eq!(back.token, "abc");
        assert_eq!(back.effective_mode("h1"), Some(McpMode::Readwrite));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(config_path(&dir))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_fields_default_safely() {
        // 手改坏/旧版本的配置：没写 enabled 一律算关闭
        let cfg: McpConfig = serde_json::from_str("{}").unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.global_mode, McpMode::Readonly);
        assert!(cfg.auto_launch);
    }

    #[test]
    fn token_compare_is_exact() {
        assert!(token_eq("abcd", "abcd"));
        assert!(!token_eq("abcd", "abce"));
        assert!(!token_eq("abcd", "abc"));
    }

    #[test]
    fn token_is_32_random_bytes_hex() {
        let t = new_token();
        assert_eq!(t.len(), 64);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(t, new_token());
    }
}
