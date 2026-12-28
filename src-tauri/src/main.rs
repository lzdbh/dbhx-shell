#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 0.7.0 起旧同-exe `mcp` 桥接已移除（MCP 协议改由 dbhx-mcp-adapter 承担）。
    // 明确报错退出，避免旧客户端配置把应用当 GUI 又拉起一个实例。
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("mcp") | Some("--mcp")
    ) {
        eprintln!(
            "dbhx-shell: `mcp` 桥接模式已移除，请在 dbhx shell 设置 → MCP 中重新复制客户端配置（命令改为 dbhx-mcp-adapter 适配器）并重启 AI 客户端。"
        );
        std::process::exit(2);
    }
    dbhx_shell_lib::run()
}
