//! MCP 服务：把 dbhx shell 的会话 / SFTP / vault 能力以 MCP 工具形式提供给本机 AI 工具。
//!
//! 进程模型（方案 B）：
//! - 真正的 MCP 协议（initialize / 版本协商 / 通知）由随应用安装的 Node 适配器
//!   `dbhx-mcp-adapter`（官方 TypeScript SDK）承担，客户端通过 stdio 拉起它；
//! - 主进程只暴露最小内部 Tool RPC（本模块 + `server`/`rpc`/`tools`）：`ping` /
//!   `tools/list` / `tools/call`，工具目录、权限、审计、确认弹窗与 sudo 提权仍全部在 Rust；
//! - 本地端点只开命名管道（Windows）或 Unix socket（mac/Linux），**不监听 TCP 端口**，
//!   握手用 `mcp.json` 里的随机令牌校验；适配器连不上时按配置自动拉起主程序。
//!
//! 权限模型：全局三档（只读 / 读写·危险询问 / 完全控制）+ 主机级开通与覆盖，
//! 存在本机 `mcp.json`（不进 vault、不云同步）。未开通主机的一切工具调用直接拒绝，
//! `dbhx_hosts_list` 也只返回已开通主机。

pub mod audit;
pub mod config;
pub mod rpc;
pub mod server;
pub mod tools;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dbhx_model::{ErrorCode, HostInfo, IpcError, Protocol};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::events::BusEvent;
use crate::state::Core;
use audit::AuditLog;
use config::{HostMcpMode, McpConfig, McpMode};

/// 危险操作在应用内等待用户确认的上限。
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// MCP 客户端身份（来自适配器转发的 MCP `initialize` clientInfo，或默认值）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientIdentity {
    pub name: String,
    pub version: String,
}

impl ClientIdentity {
    pub fn display(&self) -> String {
        if self.version.trim().is_empty() {
            self.name.clone()
        } else {
            format!("{} {}", self.name, self.version)
        }
    }
}

/// 给设置页看的一份状态。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct McpStatus {
    pub enabled: bool,
    pub global_mode: McpMode,
    pub auto_launch: bool,
    pub token_set: bool,
    pub locked: bool,
    pub hosts: Vec<McpHostView>,
    pub connected_clients: u32,
    pub endpoint: String,
    pub audit_path: String,
}

/// 状态里单个主机的策略投影。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct McpHostView {
    pub host_id: String,
    pub label: String,
    pub protocol: Protocol,
    /// `user@host:port` 的展示串
    pub endpoint: String,
    pub enabled: bool,
    pub mode: HostMcpMode,
    pub effective_mode: Option<McpMode>,
}

/// 客户端配置片段。
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct McpSnippet {
    pub client: String,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub config_json: String,
    pub note: String,
}

struct Listener {
    stop: tokio::sync::watch::Sender<bool>,
    task: tauri::async_runtime::JoinHandle<()>,
}

pub struct McpService {
    dir: PathBuf,
    config: Mutex<McpConfig>,
    audit: AuditLog,
    listener: Mutex<Option<Listener>>,
    clients: Mutex<HashMap<u64, ()>>,
    next_client: AtomicU64,
    next_call: AtomicU64,
    /// MCP 开出来、且没有被文件窗口接管的 SFTP 面板（连接号 → 最近使用时间）。
    agent_panels: Mutex<HashMap<u32, Instant>>,
    /// 由文件窗口（UI）打开/持有的面板号，MCP 不得擅自关闭。
    ui_panels: Mutex<HashSet<u32>>,
}

impl McpService {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        let config = McpConfig::load(&dir);
        Arc::new(Self {
            audit: AuditLog::new(&dir),
            dir,
            config: Mutex::new(config),
            listener: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
            next_client: AtomicU64::new(1),
            next_call: AtomicU64::new(1),
            agent_panels: Mutex::new(HashMap::new()),
            ui_panels: Mutex::new(HashSet::new()),
        })
    }

    pub fn dir(&self) -> &PathBuf {
        &self.dir
    }

    pub fn config(&self) -> McpConfig {
        self.config
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn effective_mode(&self, host_id: &str) -> Option<McpMode> {
        let cfg = self.config.lock().unwrap_or_else(|p| p.into_inner());
        if !cfg.enabled {
            return None;
        }
        cfg.effective_mode(host_id)
    }

    fn update_config(&self, mutate: impl FnOnce(&mut McpConfig)) -> Result<(), IpcError> {
        let mut guard = self.config.lock().unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        mutate(&mut next);
        next.save(&self.dir)?;
        *guard = next;
        Ok(())
    }

    pub fn status(&self, core: &Core) -> McpStatus {
        let cfg = self.config();
        let hosts = crate::commands::vault::hosts_impl(core).unwrap_or_default();
        let views = hosts
            .into_iter()
            .map(|host| host_view(&cfg, host))
            .collect();
        McpStatus {
            enabled: cfg.enabled,
            global_mode: cfg.global_mode,
            auto_launch: cfg.auto_launch,
            token_set: !cfg.token.trim().is_empty(),
            locked: core.locked.load(Ordering::Relaxed),
            hosts: views,
            connected_clients: self.clients.lock().unwrap_or_else(|p| p.into_inner()).len() as u32,
            endpoint: config::endpoint_label(),
            audit_path: self.audit.path().display().to_string(),
        }
    }

    pub fn set_enabled(
        self: &Arc<Self>,
        core: &Arc<Core>,
        enabled: bool,
    ) -> Result<McpStatus, IpcError> {
        if enabled {
            core.require_unlocked()?;
        }
        self.update_config(|cfg| {
            cfg.enabled = enabled;
            if enabled {
                cfg.ensure_token();
            }
        })?;
        if enabled {
            self.start_listener(Arc::clone(core));
        } else {
            self.stop_listener();
        }
        Ok(self.status(core))
    }

    pub fn set_global_mode(&self, core: &Core, mode: McpMode) -> Result<McpStatus, IpcError> {
        self.update_config(|cfg| cfg.global_mode = mode)?;
        Ok(self.status(core))
    }

    pub fn set_auto_launch(&self, core: &Core, auto_launch: bool) -> Result<McpStatus, IpcError> {
        self.update_config(|cfg| cfg.auto_launch = auto_launch)?;
        Ok(self.status(core))
    }

    pub fn set_host_policy(
        &self,
        core: &Core,
        host_id: &str,
        enabled: bool,
        mode: HostMcpMode,
    ) -> Result<McpStatus, IpcError> {
        if core
            .host_of(&dbhx_model::HostId(host_id.to_string()))
            .is_err()
        {
            return Err(IpcError::new(ErrorCode::NotFound, "主机记录不存在", false));
        }
        self.update_config(|cfg| cfg.set_host(host_id, enabled, mode))?;
        Ok(self.status(core))
    }

    pub fn reset_token(self: &Arc<Self>, core: &Arc<Core>) -> Result<McpStatus, IpcError> {
        self.update_config(|cfg| cfg.token = config::new_token())?;
        let enabled = self.config().enabled;
        if enabled {
            // 重启监听，断开所有已连接客户端（它们手里的旧令牌不再有效）
            self.start_listener(Arc::clone(core));
        }
        Ok(self.status(core))
    }

    /// 应用启动时：配置里已开启就拉起监听（令牌缺失则补生成）。
    pub fn auto_start(self: &Arc<Self>, core: Arc<Core>) {
        let cfg = self.config();
        if !cfg.enabled {
            return;
        }
        if cfg.token.trim().is_empty() {
            if let Err(e) = self.update_config(|c| {
                c.ensure_token();
            }) {
                tracing::warn!(?e, "MCP 令牌补生成失败");
            }
        }
        self.start_listener(core);
    }

    pub fn start_listener(self: &Arc<Self>, core: Arc<Core>) {
        self.stop_listener();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let svc = Arc::clone(self);
        let task = tauri::async_runtime::spawn(async move {
            if let Err(e) = server::run_listener(core, svc, stop_rx).await {
                tracing::warn!(?e, "MCP 监听启动失败");
            }
        });
        *self.listener.lock().unwrap_or_else(|p| p.into_inner()) = Some(Listener {
            stop: stop_tx,
            task,
        });
    }

    pub fn stop_listener(&self) {
        if let Some(listener) = self
            .listener
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = listener.stop.send(true);
            listener.task.abort();
        }
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// 空闲回收：MCP 开出且未被文件窗口接管的面板，10 分钟不用就关掉，避免 lease 常挂。
    pub fn spawn_reaper(self: &Arc<Self>, core: &Arc<Core>) {
        let weak_svc = Arc::downgrade(self);
        let weak_core = Arc::downgrade(core);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                let (Some(svc), Some(core)) = (weak_svc.upgrade(), weak_core.upgrade()) else {
                    return;
                };
                let stale: Vec<u32> = {
                    let agent = svc.agent_panels.lock().unwrap_or_else(|p| p.into_inner());
                    let ui = svc.ui_panels.lock().unwrap_or_else(|p| p.into_inner());
                    agent
                        .iter()
                        .filter(|(conn, touched)| {
                            !ui.contains(*conn) && touched.elapsed() > Duration::from_secs(600)
                        })
                        .map(|(conn, _)| *conn)
                        .collect()
                };
                for conn in stale {
                    if !core.panels_with_batch().contains(&conn) {
                        let _ = crate::commands::sftp::close_impl(&core, conn).await;
                    }
                    svc.agent_panels
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&conn);
                }
            }
        });
    }

    pub fn add_client(&self) -> u64 {
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, ());
        id
    }

    pub fn remove_client(&self, id: u64) {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);
    }

    pub fn next_call(&self) -> u64 {
        self.next_call.fetch_add(1, Ordering::Relaxed)
    }

    pub fn record_audit(&self, entry: serde_json::Value) {
        self.audit.record(entry);
    }

    pub fn audit_path(&self) -> &std::path::Path {
        self.audit.path()
    }

    /* 面板归属 */

    pub fn mark_ui_panel(&self, connection: u32) {
        self.ui_panels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(connection);
    }

    pub fn unmark_ui_panel(&self, connection: u32) {
        self.ui_panels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&connection);
        self.agent_panels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&connection);
    }

    pub fn touch_agent_panel(&self, connection: u32, pre_existing: bool) {
        let mut agent = self.agent_panels.lock().unwrap_or_else(|p| p.into_inner());
        let ui = self.ui_panels.lock().unwrap_or_else(|p| p.into_inner());
        if ui.contains(&connection) {
            return;
        }
        if pre_existing && !agent.contains_key(&connection) {
            // 已存在但不是 MCP 开的（也不在 UI 表里）：保守起见不认领，留给空闲回收之外的人管
            return;
        }
        agent.insert(connection, Instant::now());
    }

    pub fn close_agent_panel_guard(&self, connection: u32) -> Result<(), String> {
        let ui = self.ui_panels.lock().unwrap_or_else(|p| p.into_inner());
        if ui.contains(&connection) {
            return Err("该面板正被文件窗口使用，未关闭".into());
        }
        let mut agent = self.agent_panels.lock().unwrap_or_else(|p| p.into_inner());
        if agent.remove(&connection).is_none() {
            return Err("该面板不是由 MCP 打开的，未关闭".into());
        }
        Ok(())
    }

    /// 生成某个客户端的 MCP 配置片段：命令指向随应用安装的 `dbhx-mcp-adapter` 适配器。
    pub fn snippet(&self, client: &str) -> McpSnippet {
        let adapter = adapter_path();
        let key = client.trim().to_lowercase();
        let (label, config_json) = match key.as_str() {
            "opencode" => {
                let value = serde_json::json!({
                    "mcp": {
                        "dbhx-shell": {
                            "type": "local",
                            "command": [adapter],
                            "enabled": true
                        }
                    }
                });
                (
                    "OpenCode（opencode.json）",
                    serde_json::to_string_pretty(&value).unwrap_or_default(),
                )
            }
            _ => {
                let value = serde_json::json!({
                    "mcpServers": {
                        "dbhx-shell": {
                            "command": adapter,
                            "args": []
                        }
                    }
                });
                let label = match key.as_str() {
                    "qoder" => "Qoder",
                    "workbuddy" => "WorkBuddy",
                    "trae" => "Trae",
                    _ => "通用（mcpServers）",
                };
                (
                    label,
                    serde_json::to_string_pretty(&value).unwrap_or_default(),
                )
            }
        };
        McpSnippet {
            client: key,
            label: label.to_string(),
            command: adapter,
            args: Vec::new(),
            config_json,
            note: "先在 dbhx shell 设置 → MCP 中开启服务并为目标主机开通权限；把配置加入对应客户端后重启该客户端。命令指向随应用安装的 dbhx-mcp-adapter 适配器；从 0.6.x 升级的用户需要重新复制一次配置。令牌由适配器从本机 mcp.json 读取，不写在配置里。".into(),
        }
    }
}

/// 适配器可执行文件路径：与主程序同目录（Tauri sidecar 打包时放在一起）；
/// dev 环境可用 `DBHX_MCP_ADAPTER` 覆盖为 `bun mcp/src/index.ts` 的启动命令不受支持，
/// 因此开发验收请先编译适配器到 target/debug 或直接运行适配器源码。
fn adapter_path() -> String {
    let name = if cfg!(windows) {
        "dbhx-mcp-adapter.exe"
    } else {
        "dbhx-mcp-adapter"
    };
    if let Ok(over) = std::env::var("DBHX_MCP_ADAPTER") {
        if !over.trim().is_empty() {
            return over;
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(name)))
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| name.to_string())
}

fn host_view(cfg: &McpConfig, host: HostInfo) -> McpHostView {
    let host_id = host.id.0.clone();
    let policy = cfg.hosts.get(&host_id);
    let enabled = policy.map(|p| p.enabled).unwrap_or(false);
    let mode = policy.map(|p| p.mode).unwrap_or(HostMcpMode::Inherit);
    let port = host
        .endpoint
        .port
        .or_else(|| host.protocol.default_port())
        .unwrap_or(22);
    McpHostView {
        host_id: host_id.clone(),
        label: host.label,
        protocol: host.protocol,
        endpoint: format!("{}@{}:{}", host.endpoint.username, host.endpoint.host, port),
        enabled,
        mode,
        effective_mode: if enabled {
            cfg.effective_mode(&host_id)
        } else {
            None
        },
    }
}

/// 危险操作在应用内确认。读写下档发 `McpConfirmRequest` 并等待用户回答（60s 超时按拒绝）。
pub async fn confirm_dangerous(
    core: &Core,
    client: &ClientIdentity,
    host_id: &str,
    host_label: &str,
    tool: &str,
    summary: &str,
    reason: &str,
) -> Result<(), tools::ToolError> {
    let event = BusEvent::McpConfirmRequest(crate::events::McpConfirmRequest {
        request: 0,
        client: client.display(),
        host_id: host_id.to_string(),
        host_label: host_label.to_string(),
        tool: tool.to_string(),
        summary: audit::truncate_summary(summary),
        reason: reason.to_string(),
    });
    match crate::state::ask_timeout(&core.bus, &core.awaits, event, CONFIRM_TIMEOUT).await {
        crate::state::UserAnswer::McpAllow(true) => Ok(()),
        crate::state::UserAnswer::McpAllow(false) => {
            Err(tools::ToolError::new("user_denied", "用户拒绝了该操作"))
        }
        other => {
            tracing::debug!(?other, "MCP 确认未获允许");
            Err(tools::ToolError::new(
                "confirm_timeout",
                "等待用户在应用内确认超时或已取消，操作未执行",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_view_projects_effective_mode() {
        let mut cfg = McpConfig {
            enabled: true,
            global_mode: McpMode::Readwrite,
            ..Default::default()
        };
        cfg.set_host("h1", true, HostMcpMode::Inherit);
        let host = HostInfo {
            id: dbhx_model::HostId("h1".into()),
            label: "生产".into(),
            group: None,
            tags: vec![],
            favorite: false,
            protocol: Protocol::Ssh,
            jump: vec![],
            tunnels: vec![],
            os: dbhx_model::OsType::Linux,
            endpoint: dbhx_model::Endpoint {
                host: "10.0.0.1".into(),
                port: Some(2222),
                username: "root".into(),
            },
            auth_mode: dbhx_model::AuthMode::Password,
            auth: dbhx_model::AuthRef::Host {
                host_id: "h1".into(),
            },
            has_credential: true,
            keepalive_secs: 30,
            encoding: dbhx_model::TerminalEncoding::Utf8,
        };
        let view = host_view(&cfg, host);
        assert_eq!(view.endpoint, "root@10.0.0.1:2222");
        assert!(view.enabled);
        assert_eq!(view.effective_mode, Some(McpMode::Readwrite));
    }
}
