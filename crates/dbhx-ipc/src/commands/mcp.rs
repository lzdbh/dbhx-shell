//! MCP 设置命令：开关、全局/主机权限、令牌重置、危险操作确认、客户端配置片段。

use std::sync::Arc;

use dbhx_model::IpcError;

use crate::mcp::config::{HostMcpMode, McpMode};
use crate::mcp::{McpService, McpSnippet, McpStatus};
use crate::state::Core;

type CoreState<'a> = tauri::State<'a, Arc<Core>>;
type McpState<'a> = tauri::State<'a, Arc<McpService>>;

#[tauri::command]
#[specta::specta]
pub fn mcp_status(core: CoreState<'_>, svc: McpState<'_>) -> McpStatus {
    svc.status(&core)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_set_enabled(
    core: CoreState<'_>,
    svc: McpState<'_>,
    enabled: bool,
) -> Result<McpStatus, IpcError> {
    svc.set_enabled(&core, enabled)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_set_global_mode(
    core: CoreState<'_>,
    svc: McpState<'_>,
    mode: McpMode,
) -> Result<McpStatus, IpcError> {
    svc.set_global_mode(&core, mode)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_set_auto_launch(
    core: CoreState<'_>,
    svc: McpState<'_>,
    auto_launch: bool,
) -> Result<McpStatus, IpcError> {
    svc.set_auto_launch(&core, auto_launch)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_set_host_policy(
    core: CoreState<'_>,
    svc: McpState<'_>,
    host_id: String,
    enabled: bool,
    mode: HostMcpMode,
) -> Result<McpStatus, IpcError> {
    svc.set_host_policy(&core, &host_id, enabled, mode)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_reset_token(core: CoreState<'_>, svc: McpState<'_>) -> Result<McpStatus, IpcError> {
    svc.reset_token(&core)
}

/// 回答 MCP 危险操作的应用内确认。
#[tauri::command]
#[specta::specta]
pub fn mcp_confirm_reply(core: CoreState<'_>, request: u32, allow: bool) -> Result<(), IpcError> {
    core.awaits
        .reply(request, crate::state::UserAnswer::McpAllow(allow))
}

/// 回答 MCP 的 sudo 提权询问：`Some(口令)` 表示允许并提权，`None`/空串表示拒绝。
/// 口令在这里立刻封进 `Zeroizing`，只活到这次提权通道建立完成为止。
#[tauri::command]
#[specta::specta]
pub fn mcp_sudo_reply(
    core: CoreState<'_>,
    request: u32,
    password: Option<String>,
) -> Result<(), IpcError> {
    let answer = match password {
        Some(pw) if !pw.is_empty() => crate::state::UserAnswer::Secret(zeroize::Zeroizing::new(pw)),
        _ => crate::state::UserAnswer::Cancelled,
    };
    core.awaits.reply(request, answer)
}

#[tauri::command]
#[specta::specta]
pub fn mcp_config_snippet(svc: McpState<'_>, client: String) -> McpSnippet {
    svc.snippet(&client)
}
