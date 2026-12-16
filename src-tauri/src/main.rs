#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // `dbhx-shell mcp`：作为 AI 客户端的 stdio 桥接进程运行，不启动 Tauri。
    if dbhx_ipc::mcp::bridge::is_bridge_invocation() {
        std::process::exit(dbhx_ipc::mcp::bridge::run_cli());
    }
    dbhx_shell_lib::run()
}
