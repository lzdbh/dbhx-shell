//! 本地 MCP 服务端：Windows 命名管道 / Unix socket，按行 JSON 帧。
//!
//! 握手：连接后第一条必须是 `{"method":"hello","params":{"token":"..."}}`，令牌与
//! `mcp.json` 不符直接断开；此后同一连接上的每一行都是 MCP JSON-RPC 消息。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

use crate::mcp::config;
use crate::mcp::protocol;
use crate::mcp::{config::token_eq, ClientIdentity, McpService};
use crate::state::Core;

const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

/// 等 stop 信号：已置位立即返回，否则等它变化。
async fn stop_requested(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    let _ = rx.changed().await;
}

/// 启动监听直到收到停止信号。由 [`McpService::start_listener`] 在 tauri 运行时里拉起。
pub async fn run_listener(
    core: Arc<Core>,
    svc: Arc<McpService>,
    mut stop: watch::Receiver<bool>,
) -> std::io::Result<()> {
    let token = svc.config().token;
    if token.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "MCP 令牌未生成",
        ));
    }

    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ServerOptions;
        let pipe = config::pipe_name();
        loop {
            let server = ServerOptions::new()
                .first_pipe_instance(false)
                .create(&pipe)?;
            tokio::select! {
                _ = stop_requested(&mut stop) => break,
                res = server.connect() => {
                    if res.is_err() {
                        continue;
                    }
                }
            }
            let core = Arc::clone(&core);
            let svc = Arc::clone(&svc);
            let token = token.clone();
            tokio::spawn(async move {
                if let Err(e) = handle_connection(server, core, svc, token).await {
                    tracing::debug!(?e, "MCP 连接结束");
                }
            });
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = config::socket_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        loop {
            tokio::select! {
                _ = stop_requested(&mut stop) => break,
                res = listener.accept() => {
                    let Ok((stream, _)) = res else { continue; };
                    let core = Arc::clone(&core);
                    let svc = Arc::clone(&svc);
                    let token = token.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_connection(stream, core, svc, token).await {
                            tracing::debug!(?e, "MCP 连接结束");
                        }
                    });
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    Ok(())
}

struct ClientGuard {
    svc: Arc<McpService>,
    id: u64,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.svc.remove_client(self.id);
    }
}

async fn handle_connection<S>(
    stream: S,
    core: Arc<Core>,
    svc: Arc<McpService>,
    token: String,
) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    // 1. hello 握手（10 秒内必须到达）
    let mut first = String::new();
    let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut first)).await;
    match read {
        Ok(Ok(n)) if n > 0 => {}
        _ => return Ok(()),
    }
    let hello: Value = serde_json::from_str(first.trim()).unwrap_or(Value::Null);
    let token_ok = hello.get("method").and_then(Value::as_str) == Some("hello")
        && hello
            .pointer("/params/token")
            .and_then(Value::as_str)
            .map(|presented| token_eq(presented, &token))
            .unwrap_or(false);
    if !token_ok {
        let _ = write_half
            .write_all(b"{\"ok\":false,\"error\":\"unauthorized\"}\n")
            .await;
        let _ = write_half.flush().await;
        return Ok(());
    }
    write_half.write_all(b"{\"ok\":true}\n").await?;
    write_half.flush().await?;

    let client_id = svc.add_client();
    let _guard = ClientGuard {
        svc: Arc::clone(&svc),
        id: client_id,
    };
    let identity = Arc::new(Mutex::new(ClientIdentity {
        name: "mcp-client".into(),
        version: String::new(),
    }));

    // 2. 写任务：所有响应经无界队列串行发出，避免并发响应交错
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            if write_half.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if write_half.write_all(b"\n").await.is_err() {
                break;
            }
            if write_half.flush().await.is_err() {
                break;
            }
        }
    });

    // 3. 读循环：tools/call 并发执行，其余请求（initialize 等）顺序处理
    let mut line = String::new();
    loop {
        line.clear();
        let n = match reader.read_line(&mut line).await {
            Ok(n) => n,
            Err(_) => break,
        };
        if n == 0 {
            break;
        }
        if line.len() > MAX_LINE_BYTES {
            let _ = tx.send(protocol::error_response(
                Value::Null,
                -32700,
                "消息超过大小上限",
            ));
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let _ = tx.send(protocol::error_response(
                    Value::Null,
                    -32700,
                    "JSON 解析失败",
                ));
                continue;
            }
        };
        let is_concurrent_call = msg.get("method").and_then(Value::as_str) == Some("tools/call")
            && msg.get("id").map(|v| !v.is_null()).unwrap_or(false);
        if is_concurrent_call {
            let tx = tx.clone();
            let core = Arc::clone(&core);
            let svc = Arc::clone(&svc);
            let identity = Arc::clone(&identity);
            tokio::spawn(async move {
                if let Some(resp) = protocol::handle_message(&core, &svc, &identity, msg).await {
                    let _ = tx.send(resp);
                }
            });
        } else if let Some(resp) = protocol::handle_message(&core, &svc, &identity, msg).await {
            if tx.send(resp).is_err() {
                break;
            }
        }
    }
    drop(tx);
    let _ = writer_task.await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::config::{McpConfig, McpMode};
    use serde_json::json;

    async fn setup() -> (Arc<Core>, Arc<McpService>, std::path::PathBuf) {
        let (core, _rx) = crate::state::tests_harness("mcp-srv", crate::state::fake_dialer());
        let dir = std::env::temp_dir().join(format!(
            "dbhx-mcp-srv-{}-{}",
            std::process::id(),
            format!("{:?}", std::thread::current().id())
                .replace(|c: char| !c.is_ascii_alphanumeric(), "")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cfg = McpConfig {
            enabled: true,
            global_mode: McpMode::Readonly,
            auto_launch: false,
            token: "test-token".into(),
            ..Default::default()
        };
        cfg.save(&dir).unwrap();
        let svc = McpService::new(dir.clone());
        (core, svc, dir)
    }

    async fn send<W: AsyncWrite + Unpin>(w: &mut W, line: &str) {
        w.write_all(line.as_bytes()).await.unwrap();
        w.write_all(b"\n").await.unwrap();
        w.flush().await.unwrap();
    }

    async fn recv<R: AsyncRead + Unpin>(r: &mut BufReader<R>) -> Value {
        let mut line = String::new();
        let n = r.read_line(&mut line).await.unwrap();
        assert!(n > 0, "服务器意外断开");
        serde_json::from_str(line.trim()).unwrap()
    }

    #[cfg(windows)]
    type TestStream = tokio::net::windows::named_pipe::NamedPipeClient;
    #[cfg(unix)]
    type TestStream = tokio::net::UnixStream;

    async fn connect_endpoint() -> Option<TestStream> {
        #[cfg(windows)]
        {
            tokio::net::windows::named_pipe::ClientOptions::new()
                .open(config::pipe_name())
                .ok()
        }
        #[cfg(unix)]
        {
            tokio::net::UnixStream::connect(config::socket_path())
                .await
                .ok()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_local_endpoint_round_trip() {
        let dir = std::env::temp_dir().join(format!("dbhx-mcp-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("DBHX_MCP_DATA_DIR", &dir);
        let (core, _rx) = crate::state::tests_harness("mcp-pipe", crate::state::fake_dialer());
        let cfg = McpConfig {
            enabled: true,
            global_mode: McpMode::Readonly,
            auto_launch: false,
            token: "pipe-token".into(),
            ..Default::default()
        };
        cfg.save(&dir).unwrap();
        let svc = McpService::new(dir.clone());
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let listener = tokio::spawn(run_listener(core, svc, stop_rx));

        let mut connected = None;
        for _ in 0..100 {
            if let Some(stream) = connect_endpoint().await {
                connected = Some(stream);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let stream = connected.expect("本地端点应当能连上");
        let (rh, mut wh) = tokio::io::split(stream);
        let mut r = BufReader::new(rh);
        send(
            &mut wh,
            r#"{"method":"hello","params":{"token":"pipe-token"}}"#,
        )
        .await;
        assert_eq!(recv(&mut r).await["ok"], true);
        send(
            &mut wh,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"dbhx_status","arguments":{}}}"#,
        )
        .await;
        let resp = recv(&mut r).await;
        assert_eq!(resp["id"], 7);
        assert_eq!(resp["result"]["isError"], false);

        drop(r);
        drop(wh);
        let _ = stop_tx.send(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), listener).await;
        std::env::remove_var("DBHX_MCP_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn handshake_rejects_a_wrong_token() {
        let (core, svc, dir) = setup().await;
        let (client, server) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(handle_connection(server, core, svc, "test-token".into()));
        let (r, mut w) = tokio::io::split(client);
        let mut r = BufReader::new(r);
        send(&mut w, r#"{"method":"hello","params":{"token":"wrong"}}"#).await;
        let ack = recv(&mut r).await;
        assert_eq!(ack["ok"], false);
        task.await.unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn initialize_list_and_status_over_duplex() {
        let (core, svc, dir) = setup().await;
        let (client, server) = tokio::io::duplex(256 * 1024);
        let task = tokio::spawn(handle_connection(server, core, svc, "test-token".into()));
        let (rh, mut w) = tokio::io::split(client);
        let mut r = BufReader::new(rh);

        send(
            &mut w,
            r#"{"method":"hello","params":{"token":"test-token"}}"#,
        )
        .await;
        assert_eq!(recv(&mut r).await["ok"], true);

        send(
            &mut w,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": {"name": "qoder-test", "version": "1.0"}
                }
            })
            .to_string(),
        )
        .await;
        let init = recv(&mut r).await;
        assert_eq!(init["id"], 1);
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "dbhx-shell");

        send(
            &mut w,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        send(
            &mut w,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        )
        .await;
        let listed = recv(&mut r).await;
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "dbhx_exec"));
        assert!(tools.iter().any(|t| t["name"] == "dbhx_sftp_read"));

        send(
            &mut w,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"dbhx_status","arguments":{}}}"#,
        )
        .await;
        let status = recv(&mut r).await;
        assert_eq!(status["id"], 3);
        assert_eq!(status["result"]["isError"], false);
        let text = status["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["enabled"], true);
        assert_eq!(payload["global_mode"], "readonly");

        // 未开通主机：host_not_enabled（只读档也先过主机门禁）
        send(
            &mut w,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"dbhx_sftp_list","arguments":{"host_id":"nope"}}}"#,
        )
        .await;
        let denied = recv(&mut r).await;
        assert_eq!(denied["result"]["isError"], true);
        let text = denied["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["error"]["code"], "host_not_enabled");

        drop(r);
        drop(w);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
