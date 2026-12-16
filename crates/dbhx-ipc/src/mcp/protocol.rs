//! MCP 协议层（JSON-RPC 2.0 子集）：initialize / ping / tools/list / tools/call。
//!
//! 只实现 tools 能力；协议版本协商兼容 2024-11-05 / 2025-03-26 / 2025-06-18。
//! 行帧（一行一条 JSON）由 [`crate::mcp::server`] 负责，这里只处理单条消息。

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::mcp::tools;
use crate::mcp::{ClientIdentity, McpService};
use crate::state::Core;

pub const SUPPORTED_PROTOCOLS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
pub const LATEST_PROTOCOL: &str = "2025-06-18";
pub const SERVER_NAME: &str = "dbhx-shell";

/// 客户端请求的版本若在支持列表里就原样回；否则回最新版（由客户端决定是否断开）。
pub fn negotiate_version(requested: Option<&str>) -> String {
    match requested {
        Some(v) if SUPPORTED_PROTOCOLS.contains(&v) => v.to_string(),
        _ => LATEST_PROTOCOL.to_string(),
    }
}

pub fn error_response(id: Value, code: i64, message: &str) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    }))
    .unwrap_or_default()
}

pub fn result_response(id: Value, result: Value) -> String {
    serde_json::to_string(&json!({"jsonrpc": "2.0", "id": id, "result": result}))
        .unwrap_or_default()
}

/// 处理一条 JSON-RPC 消息。请求返回响应行，通知返回 `None`。
pub async fn handle_message(
    core: &Arc<Core>,
    svc: &Arc<McpService>,
    identity: &Arc<Mutex<ClientIdentity>>,
    msg: Value,
) -> Option<String> {
    let id = msg.get("id").cloned();
    let is_request = id.as_ref().map(|v| !v.is_null()).unwrap_or(false);
    // 通知（notifications/initialized、notifications/cancelled 等）没有响应
    if !is_request {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            if let Some(ci) = params.get("clientInfo") {
                let mut guard = identity.lock().unwrap_or_else(|p| p.into_inner());
                guard.name = ci
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("mcp-client")
                    .to_string();
                guard.version = ci
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
            }
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            let version = negotiate_version(requested);
            Some(result_response(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "dbhx shell MCP：先调用 dbhx_hosts_list 获取已开通主机与 host_id。所有操作受应用锁与主机权限档位约束；危险操作可能在 dbhx shell 窗口内弹窗请求确认，请提示用户查看该窗口。"
                }),
            ))
        }
        "ping" => Some(result_response(id, json!({}))),
        "tools/list" => Some(result_response(id, json!({"tools": tools::catalog_json()}))),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error_response(id, -32602, "tools/call 缺少 name"));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let client = identity.lock().unwrap_or_else(|p| p.into_inner()).clone();
            let call_id = svc.next_call();
            let result = tools::call_tool(core, svc, &client, call_id, name, args).await;
            Some(result_response(id, result))
        }
        other => Some(error_response(id, -32601, &format!("未知方法：{other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_negotiation_echoes_known_and_defaults_to_latest() {
        assert_eq!(negotiate_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_version(Some("1999-01-01")), LATEST_PROTOCOL);
        assert_eq!(negotiate_version(None), LATEST_PROTOCOL);
    }

    #[test]
    fn responses_are_single_line_json_rpc() {
        let line = result_response(json!(1), json!({"ok": true}));
        assert!(!line.contains('\n'));
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 1);
    }
}
