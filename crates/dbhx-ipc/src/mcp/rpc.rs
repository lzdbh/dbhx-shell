//! 内部 Tool RPC：Node 适配器 ↔ 主进程。
//!
//! MCP 协议（initialize / 版本协商 / 通知 / 取消）由 `dbhx-mcp-adapter` 里的官方
//! TypeScript SDK 负责；本模块只暴露最小工具面：
//! - `ping`：连通性
//! - `tools/list`：返回工具目录（schema/说明/annotations 仍由 `tools.rs` 单一维护）
//! - `tools/call`：`{name, arguments, clientInfo?}` → 现有 `tools::call_tool`
//!
//! 行帧（一行一条 JSON）与 hello/token 握手由 [`crate::mcp::server`] 负责。

use std::sync::Arc;

use serde_json::{json, Value};

use crate::mcp::tools;
use crate::mcp::{ClientIdentity, McpService};
use crate::state::Core;

pub const SERVER_NAME: &str = "dbhx-shell";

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

/// 处理一条内部 RPC 消息。请求返回响应行，通知返回 `None`。
pub async fn handle_message(core: &Arc<Core>, svc: &Arc<McpService>, msg: Value) -> Option<String> {
    let id = msg.get("id").cloned();
    let is_request = id.as_ref().map(|v| !v.is_null()).unwrap_or(false);
    if !is_request {
        // 适配器可能转发 notifications/initialized、cancelled 等通知
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match method {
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
            let client = ClientIdentity {
                name: params
                    .pointer("/clientInfo/name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("mcp-client")
                    .to_string(),
                version: params
                    .pointer("/clientInfo/version")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            };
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
    fn responses_are_single_line_json_rpc() {
        let line = result_response(json!(1), json!({"ok": true}));
        assert!(!line.contains('\n'));
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 1);
        let err = error_response(json!("x"), -32601, "nope");
        let parsed: Value = serde_json::from_str(&err).unwrap();
        assert_eq!(parsed["error"]["code"], -32601);
    }
}
