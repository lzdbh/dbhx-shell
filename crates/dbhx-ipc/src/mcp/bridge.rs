//! `dbhx-shell.exe mcp`：给 AI 客户端拉起的 stdio 桥接模式。
//!
//! 本身不实现 MCP 协议，只把 stdin 的每一行原样中继到主进程的本地管道/socket，并把
//! 响应写回 stdout。主进程没在运行时按配置自动拉起 GUI 并等待端点就绪；连不上时
//! 用一个最小的「错误应答器」回 JSON-RPC error，让客户端 UI 能看到可读原因。

use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::mcp::config::{self, token_eq, McpConfig};

/// `main.rs` 用它判断是否进入桥接模式（`dbhx-shell mcp` / `dbhx-shell --mcp`）。
pub fn is_bridge_invocation() -> bool {
    matches!(
        std::env::args().nth(1).as_deref(),
        Some("mcp") | Some("--mcp")
    )
}

/// 桥接模式入口：自带 tokio 运行时，返回进程退出码。
pub fn run_cli() -> i32 {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build();
    match runtime {
        Ok(rt) => rt.block_on(async_main()),
        Err(e) => {
            eprintln!("dbhx-shell mcp: 无法启动异步运行时：{e}");
            1
        }
    }
}

async fn async_main() -> i32 {
    let dir = config::data_dir();
    let cfg = McpConfig::load(&dir);
    if !cfg.enabled {
        return error_relay(
            "dbhx shell 的 MCP 服务未开启：请在 dbhx shell 的 设置 → MCP 中开启服务并开通主机权限，然后重启此客户端。",
        )
        .await;
    }
    let token = cfg.token.trim().to_string();
    if token.is_empty() {
        return error_relay("dbhx shell 的 MCP 令牌缺失：请在设置 → MCP 中重置令牌。").await;
    }

    let stream = match connect().await {
        Some(stream) => stream,
        None => {
            if cfg.auto_launch && spawn_gui() {
                let mut connected = None;
                for _ in 0..100 {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    if let Some(stream) = connect().await {
                        connected = Some(stream);
                        break;
                    }
                }
                match connected {
                    Some(stream) => stream,
                    None => {
                        return error_relay(&format!(
                            "已尝试启动 dbhx shell，但等待本地端点超时（{}）。请确认应用已启动且 MCP 服务已开启。",
                            config::endpoint_label()
                        ))
                        .await
                    }
                }
            } else {
                return error_relay(&format!(
                    "无法连接 dbhx shell 的本地端点（{}）：请先启动应用并在 设置 → MCP 中开启服务。",
                    config::endpoint_label()
                ))
                .await;
            }
        }
    };

    match relay(stream, &token).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("dbhx-shell mcp: {e}");
            1
        }
    }
}

/// 拉起同目录的主程序（当前 exe 去掉 `mcp` 参数）。成功 spawn 返回 true。
fn spawn_gui() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(windows)]
type EndpointStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
type EndpointStream = tokio::net::UnixStream;

async fn connect() -> Option<EndpointStream> {
    #[cfg(windows)]
    {
        let path = config::pipe_name();
        tokio::net::windows::named_pipe::ClientOptions::new()
            .open(&path)
            .ok()
    }
    #[cfg(unix)]
    {
        let path = config::socket_path();
        match tokio::time::timeout(
            Duration::from_millis(800),
            tokio::net::UnixStream::connect(path),
        )
        .await
        {
            Ok(Ok(stream)) => Some(stream),
            _ => None,
        }
    }
}

async fn relay<S>(mut stream: S, token: &str) -> std::io::Result<i32>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    // hello 握手
    let hello = json!({"method": "hello", "params": {"token": token}});
    let mut hello_line = serde_json::to_string(&hello).unwrap_or_default();
    hello_line.push('\n');
    stream.write_all(hello_line.as_bytes()).await?;
    stream.flush().await?;

    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut server_reader = BufReader::new(read_half);
    let mut ack = String::new();
    match tokio::time::timeout(Duration::from_secs(5), server_reader.read_line(&mut ack)).await {
        Ok(Ok(n)) if n > 0 => {}
        _ => return error_relay_same("dbhx shell 本地端点未响应握手").await,
    }
    let parsed: Value = serde_json::from_str(ack.trim()).unwrap_or(Value::Null);
    if parsed.get("ok").and_then(Value::as_bool) != Some(true) {
        return error_relay_same(
            "MCP 令牌无效（可能已在应用内重置）：请重启此客户端以重试，或在 dbhx shell 设置 → MCP 中查看。",
        )
        .await;
    }

    // 服务器 → stdout
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
    let mut server_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        let mut line = String::new();
        loop {
            line.clear();
            match server_reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if stdout.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    if stdout.flush().await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = done_tx.send(());
    });

    // stdin → 服务器（stdout 只允许出现 MCP 协议帧，任何日志走 stderr）
    let mut stdin_lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            _ = &mut done_rx => break,
            line = stdin_lines.next_line() => {
                match line {
                    Ok(Some(text)) => {
                        if write_half.write_all(text.as_bytes()).await.is_err() { break; }
                        if write_half.write_all(b"\n").await.is_err() { break; }
                        if write_half.flush().await.is_err() { break; }
                    }
                    _ => break,
                }
            }
        }
    }
    let _ = write_half.shutdown().await;
    // stdin 关闭后不能立刻 abort 读端：客户端可能刚发完最后一条请求就关 stdin，
    // 服务器还在回响应。给它一段时间把余下响应写完；真挂住再中止。
    if tokio::time::timeout(Duration::from_secs(30), &mut server_task)
        .await
        .is_err()
    {
        server_task.abort();
    }
    Ok(0)
}

/// 读 stdin 上每一条 JSON-RPC 请求并回一条可读的错误（用于未开启/连不上的场景）。
async fn error_relay(message: &str) -> i32 {
    eprintln!("dbhx-shell mcp: {message}");
    error_relay_loop(message).await
}

/// 已在 relay 中（stdin 尚未被消费）时同样走错误应答器。
async fn error_relay_same(message: &str) -> std::io::Result<i32> {
    eprintln!("dbhx-shell mcp: {message}");
    Ok(error_relay_loop(message).await)
}

async fn error_relay_loop(message: &str) -> i32 {
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(id) = value.get("id") {
            if id.is_null() {
                continue;
            }
            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32000, "message": message}
            });
            let mut text = resp.to_string();
            text.push('\n');
            if stdout.write_all(text.as_bytes()).await.is_err() {
                break;
            }
            if stdout.flush().await.is_err() {
                break;
            }
        }
    }
    0
}

/// bridge 侧也能用到的令牌校验（仅测试/调试）。
#[allow(dead_code)]
pub fn check_token(presented: &str, expected: &str) -> bool {
    token_eq(presented, expected)
}
