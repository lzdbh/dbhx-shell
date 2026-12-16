//! MCP 工具目录、权限判定与具体工具实现。
//!
//! 静态风险分三档：`Read`（只读）、`Write`（新建类写入）、`Dangerous`（任意命令执行、
//! 删除、覆盖类）。权限矩阵：
//! - 只读档：只放行 `Read`；
//! - 读写档：`Read`/`Write` 放行，`Dangerous` 发 `McpConfirmRequest` 在应用内询问；
//! - 完全控制：全部放行（锁屏与主机密钥/口令确认仍照常生效）。
//!
//! 覆盖类写入（`sftp_write` 覆盖已有文件、`rename` 覆盖、`upload/download` 的
//! `conflict=overwrite`）在进入 handler 后按目标是否存在再决定是否询问。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dbhx_model::{ConflictPolicy, FileKind, HostId, IpcError, Protocol};
use dbhx_session::LeaseKind;
use dbhx_sftp::{path, SftpClient};
use serde_json::{json, Value};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::commands::{session as session_cmd, sftp as sftp_cmd, transfer as transfer_cmd};
use crate::events::{BusEvent, McpActivity, McpActivityPhase, McpSudoRequest, TransferBatchEnded};
use crate::mcp::audit::truncate_summary;
use crate::mcp::config::McpMode;
use crate::mcp::{confirm_dangerous, ClientIdentity, McpService};
use crate::state::Core;

const EXEC_MAX_OUTPUT: usize = 256 * 1024;
const READ_DEFAULT: usize = 256 * 1024;
const READ_MAX: usize = 1024 * 1024;
const WRITE_MAX: usize = 4 * 1024 * 1024;
const TRANSFER_WAIT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl ToolError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            retryable: false,
        }
    }

    pub fn from_ipc(err: IpcError) -> Self {
        let code = serde_json::to_value(err.code)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "internal".into());
        Self {
            code,
            message: err.message,
            retryable: err.retryable,
        }
    }
}

impl From<IpcError> for ToolError {
    fn from(err: IpcError) -> Self {
        Self::from_ipc(err)
    }
}

impl From<dbhx_sftp::SftpError> for ToolError {
    fn from(err: dbhx_sftp::SftpError) -> Self {
        Self::from_ipc(IpcError::from(err))
    }
}

type ToolResult<T> = Result<T, ToolError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Risk {
    Read,
    Write,
    Dangerous,
}

pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub risk: Risk,
    pub host_scoped: bool,
}

fn host_prop() -> Value {
    json!({"type": "string", "description": "主机 ID（先调用 dbhx_hosts_list 获取）"})
}

fn sudo_prop() -> Value {
    json!({
        "type": "string",
        "description": "可选：以 sudo 提权到该用户（如 root）执行/访问。只读档不可用；需在应用内弹窗确认并输入当前 SSH 用户的 sudo 口令（一次一提权，不落 vault/日志）；SFTP 提权面板按空闲 TTL 复用"
    })
}

/// 工具目录：schema 与 handler 同处一个文件，测试保证每个工具都有 handler。
pub fn catalog() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "dbhx_status",
            description: "查看 dbhx shell 的 MCP 服务状态（版本、锁屏状态、当前全局权限档位）。",
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            risk: Risk::Read,
            host_scoped: false,
        },
        ToolSpec {
            name: "dbhx_hosts_list",
            description: "列出已开通 MCP 权限的主机（只返回已开通的主机，不含任何凭据）。",
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            risk: Risk::Read,
            host_scoped: false,
        },
        ToolSpec {
            name: "dbhx_sessions_list",
            description: "列出当前打开且属于已开通主机的终端会话。",
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
            risk: Risk::Read,
            host_scoped: false,
        },
        ToolSpec {
            name: "dbhx_exec",
            description: "在已开通的 SSH 主机上执行一条非交互命令，返回退出码、stdout、stderr。读写档位需要用户在应用内确认；只读档不可用。可选 sudo_user 以提权执行（合并确认与 sudo 口令弹窗）。默认超时 30 秒（最大 300），输出每流上限 256KB。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "command": {"type": "string", "description": "要执行的命令（由远端登录 shell 解释）"},
                    "cwd": {"type": "string", "description": "可选工作目录（POSIX 路径，会以 cd -- '<cwd>' && 前缀执行）"},
                    "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 300, "description": "超时秒数，默认 30"}
                },
                "required": ["host_id", "command"],
                "additionalProperties": false
            }),
            risk: Risk::Dangerous,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_list",
            description: "列出远端目录内容。path 省略时按面板当前目录（通常是登录目录）。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "path": {"type": "string", "description": "远端目录路径，可相对"}
                },
                "required": ["host_id"],
                "additionalProperties": false
            }),
            risk: Risk::Read,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_stat",
            description: "查看远端路径的元数据（类型、大小、权限位、修改时间、属主）。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "path": {"type": "string", "description": "远端路径，可相对"}
                },
                "required": ["host_id", "path"],
                "additionalProperties": false
            }),
            risk: Risk::Read,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_read",
            description: "读取远端文本文件的一段内容（UTF-8）。默认 256KB，上限 1MB；二进制文件只返回元数据并提示改用 dbhx_download。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "path": {"type": "string", "description": "远端文件路径，可相对"},
                    "offset_bytes": {"type": "integer", "minimum": 0, "description": "起始偏移，默认 0"},
                    "max_bytes": {"type": "integer", "minimum": 1, "maximum": 1048576, "description": "最多读取字节数，默认 262144"}
                },
                "required": ["host_id", "path"],
                "additionalProperties": false
            }),
            risk: Risk::Read,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_write",
            description: "写入远端文本文件（UTF-8，上限 4MB，临时文件 + 重命名原子写）。默认 overwrite=true；目标已存在时读写档需要应用内确认，只读档不可用。二进制文件请用 dbhx_upload。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "path": {"type": "string", "description": "远端文件路径，可相对"},
                    "content": {"type": "string", "description": "文件内容（UTF-8 文本）"},
                    "overwrite": {"type": "boolean", "description": "目标已存在时是否覆盖，默认 true"}
                },
                "required": ["host_id", "path", "content"],
                "additionalProperties": false
            }),
            risk: Risk::Write,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_mkdir",
            description: "在远端创建目录。recursive=true 时逐级创建。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "path": {"type": "string", "description": "远端目录路径，可相对"},
                    "recursive": {"type": "boolean", "description": "是否逐级创建，默认 false"}
                },
                "required": ["host_id", "path"],
                "additionalProperties": false
            }),
            risk: Risk::Write,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_rename",
            description: "重命名/移动远端文件。from 与 to 都相对面板当前目录解析；overwrite=true 且目标已存在时读写档需要应用内确认。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "from": {"type": "string", "description": "源路径"},
                    "to": {"type": "string", "description": "目标路径"},
                    "overwrite": {"type": "boolean", "description": "是否覆盖已存在的目标，默认 false"}
                },
                "required": ["host_id", "from", "to"],
                "additionalProperties": false
            }),
            risk: Risk::Write,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_remove",
            description: "删除远端文件或目录（危险操作，读写档需要应用内确认）。删除非空目录必须 recursive=true；拒绝删除根目录。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "paths": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "要删除的远端路径列表"},
                    "recursive": {"type": "boolean", "description": "目录是否递归删除，默认 false"}
                },
                "required": ["host_id", "paths"],
                "additionalProperties": false
            }),
            risk: Risk::Dangerous,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_sftp_close",
            description: "关闭由 MCP 打开且当前未被文件窗口使用的远端文件面板（释放连接引用）。带 sudo_user 时关闭对应提权面板。",
            input_schema: json!({
                "type": "object",
                "properties": {"host_id": host_prop(), "sudo_user": sudo_prop()},
                "required": ["host_id"],
                "additionalProperties": false
            }),
            risk: Risk::Read,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_upload",
            description: "把本机路径（绝对路径，可多个）上传到远端目录。conflict 默认 fail（有同名文件直接报错）；overwrite 在读写档需要应用内确认。返回批次结果。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "local_paths": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "本机绝对路径列表"},
                    "remote_dir": {"type": "string", "description": "远端目标目录（绝对路径；省略用面板当前目录）"},
                    "conflict": {"type": "string", "enum": ["fail", "overwrite", "skip", "rename"], "description": "同名文件策略，默认 fail"}
                },
                "required": ["host_id", "local_paths"],
                "additionalProperties": false
            }),
            risk: Risk::Write,
            host_scoped: true,
        },
        ToolSpec {
            name: "dbhx_download",
            description: "把远端路径（可多个）下载到本机目录（绝对路径）。conflict 默认 fail；overwrite 在读写档需要应用内确认。返回批次结果。",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "host_id": host_prop(),
                    "sudo_user": sudo_prop(),
                    "remote_paths": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "远端路径列表，可相对"},
                    "local_dir": {"type": "string", "description": "本机目标目录，必须是绝对路径"},
                    "conflict": {"type": "string", "enum": ["fail", "overwrite", "skip", "rename"], "description": "同名文件策略，默认 fail"}
                },
                "required": ["host_id", "remote_paths", "local_dir"],
                "additionalProperties": false
            }),
            risk: Risk::Write,
            host_scoped: true,
        },
    ]
}

/// MCP `tools/list` 的返回体。
pub fn catalog_json() -> Vec<Value> {
    catalog()
        .into_iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": t.input_schema,
                "annotations": {
                    "readOnlyHint": t.risk == Risk::Read,
                    "destructiveHint": t.risk == Risk::Dangerous,
                    "openWorldHint": false
                }
            })
        })
        .collect()
}

struct ToolCtx {
    core: Arc<Core>,
    svc: Arc<McpService>,
    client: ClientIdentity,
    tool: String,
    summary: String,
    host_id: Option<String>,
    host_label: String,
    mode: Option<McpMode>,
    sudo_user: Option<String>,
    confirmed: AtomicBool,
}

impl ToolCtx {
    /// 动态危险判定：仅读写下档需要询问，完全控制直接放行。
    ///
    /// 如果本次操作刚在合并的「sudo 确认+口令」窗口里得到过用户授权（`confirmed` 已置位），
    /// 就不再二次弹普通确认框。
    async fn require_dangerous(&self, tool: &str, summary: &str, reason: &str) -> ToolResult<()> {
        if self.confirmed.load(Ordering::Relaxed) {
            return Ok(());
        }
        match self.mode {
            Some(McpMode::Full) => Ok(()),
            Some(McpMode::Readwrite) => {
                confirm_dangerous(
                    &self.core,
                    &self.client,
                    self.host_id.as_deref().unwrap_or(""),
                    &self.host_label,
                    tool,
                    summary,
                    reason,
                )
                .await?;
                self.confirmed.store(true, Ordering::Relaxed);
                Ok(())
            }
            Some(McpMode::Readonly) => Err(ToolError::new(
                "permission_denied",
                "当前主机仅允许只读访问",
            )),
            None => Err(ToolError::new("host_not_enabled", "主机未开通 MCP")),
        }
    }

    /// 申请 sudo 口令：应用内弹合并的「确认 + 口令」窗口，60 秒超时或拒绝一律失败。
    /// 返回的口令包在 `Zeroizing` 里，只活到本次提权通道建立完成。
    async fn acquire_sudo_password(&self) -> ToolResult<Zeroizing<String>> {
        let Some(user) = self.sudo_user.as_deref() else {
            return Err(ToolError::new("internal", "缺少 sudo_user"));
        };
        match self.mode {
            Some(McpMode::Readonly) => {
                return Err(ToolError::new(
                    "permission_denied",
                    "只读权限档不提供 sudo 提权",
                ))
            }
            None => return Err(ToolError::new("host_not_enabled", "主机未开通 MCP")),
            Some(_) => {}
        }
        let reason = match self.mode {
            Some(McpMode::Readwrite) => {
                "读写权限档：提权操作需在应用内确认并输入当前 SSH 用户的 sudo 口令。口令仅用于本次提权，不写入 vault、日志或审计。"
            }
            _ => {
                "需要输入当前 SSH 用户的 sudo 口令才能完成本次提权；口令仅用于本次提权，不写入 vault、日志或审计。"
            }
        };
        let event = BusEvent::McpSudoRequest(McpSudoRequest {
            request: 0,
            client: self.client.display(),
            host_id: self.host_id.clone().unwrap_or_default(),
            host_label: self.host_label.clone(),
            tool: self.tool.clone(),
            summary: truncate_summary(&self.summary),
            sudo_user: user.to_string(),
            reason: reason.to_string(),
        });
        match crate::state::ask_timeout(
            &self.core.bus,
            &self.core.awaits,
            event,
            crate::mcp::CONFIRM_TIMEOUT,
        )
        .await
        {
            crate::state::UserAnswer::Secret(pw) if !pw.is_empty() => {
                if pw.len() > dbhx_ssh::sudo_sftp::MAX_PASSWORD_BYTES {
                    return Err(ToolError::new(
                        "invalid_input",
                        "sudo 口令过长（上限 1024 字节）",
                    ));
                }
                self.confirmed.store(true, Ordering::Relaxed);
                Ok(pw)
            }
            _ => Err(ToolError::new(
                "sudo_denied",
                "未获得 sudo 口令（用户拒绝或等待超时），提权未执行",
            )),
        }
    }
}

fn mode_str(mode: Option<McpMode>) -> Option<&'static str> {
    mode.map(|m| match m {
        McpMode::Readonly => "readonly",
        McpMode::Readwrite => "readwrite",
        McpMode::Full => "full",
    })
}

/// 工具调用总入口：权限判定 → 执行 → 活动事件 → 审计 → MCP CallToolResult。
pub async fn call_tool(
    core: &Arc<Core>,
    svc: &Arc<McpService>,
    client: &ClientIdentity,
    call_id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    let started_at = Instant::now();
    let args = if arguments.is_object() {
        arguments
    } else {
        json!({})
    };
    let Some(spec) = catalog().into_iter().find(|t| t.name == name) else {
        let err = ToolError::new("unknown_tool", format!("未知工具：{name}"));
        return error_result(&err);
    };

    let mut host_id = None;
    let mut host_label = String::new();
    let mut mode = None;
    let mut sudo_user = None;
    let mut gate_error: Option<ToolError> = None;

    if name != "dbhx_status" {
        if let Err(e) = core.require_unlocked() {
            gate_error = Some(e.into());
        }
    }
    if gate_error.is_none() && spec.host_scoped {
        let raw = args
            .get("host_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if raw.is_empty() {
            gate_error = Some(ToolError::new(
                "invalid_input",
                "缺少 host_id 参数（先调用 dbhx_hosts_list 获取）",
            ));
        } else {
            match args.get("sudo_user") {
                None | Some(Value::Null) => {}
                Some(Value::String(text)) => {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        gate_error = Some(ToolError::new(
                            "invalid_input",
                            "sudo_user 不能为空（省略即不提权）",
                        ));
                    } else if trimmed.len() > 64
                        || !trimmed
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                    {
                        gate_error = Some(ToolError::new(
                            "invalid_input",
                            "sudo_user 只接受用户名（字母/数字/_-.），不接受命令或选项",
                        ));
                    } else {
                        sudo_user = Some(trimmed.to_string());
                    }
                }
                Some(_) => {
                    gate_error = Some(ToolError::new("invalid_input", "sudo_user 必须是字符串"));
                }
            }
        }
        if gate_error.is_none() {
            let raw = args
                .get("host_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            match svc.effective_mode(raw) {
                None => {
                    gate_error = Some(ToolError::new(
                        "host_not_enabled",
                        format!("主机 {raw} 未开通 MCP 或不存在"),
                    ));
                }
                Some(m) => match core.host_of(&HostId(raw.to_string())) {
                    Ok(record) => {
                        host_label = record.label;
                        host_id = Some(raw.to_string());
                        mode = Some(m);
                    }
                    Err(e) => gate_error = Some(e.into()),
                },
            }
        }
    }

    let summary = summarise_args(name, &args);
    let ctx = ToolCtx {
        core: Arc::clone(core),
        svc: Arc::clone(svc),
        client: client.clone(),
        tool: name.to_string(),
        summary: summary.clone(),
        host_id: host_id.clone(),
        host_label: host_label.clone(),
        mode,
        sudo_user,
        confirmed: AtomicBool::new(false),
    };

    let mut activity_started = false;
    let result: ToolResult<Value> = if let Some(err) = gate_error {
        Err(err)
    } else {
        let static_check: ToolResult<()> = if spec.host_scoped {
            if ctx.sudo_user.is_some() {
                // 提权请求：只读档一律拒绝；确认与口令在 handler 真正提权时由
                // 「合并的确认+口令窗口」一次完成（复用已有提权面板时不需要再弹）。
                match mode {
                    Some(McpMode::Readonly) => Err(ToolError::new(
                        "permission_denied",
                        "只读权限档不提供 sudo 提权",
                    )),
                    Some(_) => Ok(()),
                    None => Err(ToolError::new("host_not_enabled", "主机未开通 MCP")),
                }
            } else {
                match (mode, spec.risk) {
                    (Some(McpMode::Readonly), Risk::Read) => Ok(()),
                    (Some(McpMode::Readonly), _) => Err(ToolError::new(
                        "permission_denied",
                        "当前主机仅允许只读访问",
                    )),
                    (Some(McpMode::Readwrite), Risk::Dangerous) => {
                        ctx.require_dangerous(name, &summary, "读写权限档：危险操作需在应用内确认")
                            .await
                    }
                    _ => Ok(()),
                }
            }
        } else {
            Ok(())
        };
        match static_check {
            Err(e) => Err(e),
            Ok(()) => {
                emit_activity(
                    &ctx,
                    call_id,
                    name,
                    &summary,
                    McpActivityPhase::Started,
                    None,
                    None,
                );
                activity_started = true;
                run_handler(&ctx, name, &args).await
            }
        }
    };

    let ok = result.is_ok();
    let message = result.as_ref().err().map(|e| e.message.clone());
    if activity_started {
        emit_activity(
            &ctx,
            call_id,
            name,
            &summary,
            McpActivityPhase::Finished,
            Some(ok),
            message.clone(),
        );
    }

    let decision = match (&result, ctx.confirmed.load(Ordering::Relaxed), spec.risk) {
        (Ok(_), true, _) => "confirmed",
        (Ok(_), false, Risk::Write) => "write",
        (Ok(_), false, _) => "allowed",
        (Err(e), _, _) => match e.code.as_str() {
            "user_denied" | "confirm_timeout" | "sudo_denied" => "denied_by_user",
            "permission_denied" | "host_not_enabled" | "locked" => "denied_by_policy",
            _ => "error",
        },
    };
    let err_code = result.as_ref().err().map(|e| e.code.clone());
    svc.record_audit(json!({
        "ts_ms": dbhx_model::now_ms(),
        "client": ctx.client.display(),
        "tool": name,
        "host_id": ctx.host_id,
        "mode": mode_str(ctx.mode),
        "sudo_user": ctx.sudo_user,
        "decision": decision,
        "args": truncate_summary(&summary),
        "duration_ms": started_at.elapsed().as_millis() as u64,
        "error_code": err_code,
    }));

    match result {
        Ok(payload) => ok_result(&payload),
        Err(err) => error_result(&err),
    }
}

fn ok_result(payload: &Value) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": payload,
        "isError": false
    })
}

fn error_result(err: &ToolError) -> Value {
    let payload = json!({
        "error": {
            "code": err.code,
            "message": err.message,
            "retryable": err.retryable
        }
    });
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": true
    })
}

fn emit_activity(
    ctx: &ToolCtx,
    call: u64,
    tool: &str,
    summary: &str,
    phase: McpActivityPhase,
    ok: Option<bool>,
    message: Option<String>,
) {
    ctx.core.emit(BusEvent::McpActivity(McpActivity {
        call,
        client: ctx.client.display(),
        tool: tool.to_string(),
        host_id: ctx.host_id.clone(),
        host_label: if ctx.host_label.is_empty() {
            None
        } else {
            Some(ctx.host_label.clone())
        },
        summary: truncate_summary(summary),
        phase,
        ok,
        message,
        at_ms: dbhx_model::now_ms(),
    }));
}

/// 审计/活动/确认框里用的参数摘要。**不含文件正文**，只记路径、命令与字节数。
pub fn summarise_args(_name: &str, args: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    let keys = [
        "host_id",
        "command",
        "cwd",
        "timeout_secs",
        "path",
        "from",
        "to",
        "overwrite",
        "recursive",
        "offset_bytes",
        "max_bytes",
        "local_dir",
        "remote_dir",
        "conflict",
        "sudo_user",
    ];
    for key in keys {
        if let Some(v) = args.get(key) {
            if v.is_null() {
                continue;
            }
            let text = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            parts.push(format!("{key}={text}"));
        }
    }
    for key in ["paths", "local_paths", "remote_paths"] {
        if let Some(arr) = args.get(key).and_then(Value::as_array) {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            parts.push(format!("{key}=[{}]", items.join(", ")));
        }
    }
    if let Some(content) = args.get("content").and_then(Value::as_str) {
        parts.push(format!("content={}字节", content.len()));
    }
    truncate_summary(&parts.join(" "))
}

fn str_arg<'a>(args: &'a Value, key: &str) -> ToolResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::new("invalid_input", format!("缺少参数 {key}")))
}

fn opt_str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn bool_arg(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn str_list_arg(args: &Value, key: &str) -> ToolResult<Vec<String>> {
    let items = args
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::new("invalid_input", format!("缺少参数 {key}（字符串数组）")))?;
    let out: Vec<String> = items
        .iter()
        .filter_map(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if out.is_empty() {
        return Err(ToolError::new("invalid_input", format!("{key} 不能为空")));
    }
    Ok(out)
}

async fn run_handler(ctx: &ToolCtx, name: &str, args: &Value) -> ToolResult<Value> {
    match name {
        "dbhx_status" => {
            let status = ctx.svc.status(&ctx.core);
            // 对外工具结果不带主机清单（未开通主机的存在与标签都不能暴露）；锁屏时只给最小状态
            let mut payload = json!({
                "app_version": env!("CARGO_PKG_VERSION"),
                "locked": status.locked,
                "enabled": status.enabled,
                "global_mode": status.global_mode,
                "connected_clients": status.connected_clients,
            });
            if !status.locked {
                payload["enabled_host_count"] =
                    json!(status.hosts.iter().filter(|h| h.enabled).count());
            }
            Ok(payload)
        }
        "dbhx_hosts_list" => hosts_list(ctx),
        "dbhx_sessions_list" => sessions_list(ctx),
        "dbhx_exec" => tool_exec(ctx, args).await,
        "dbhx_sftp_list" => sftp_list(ctx, args).await,
        "dbhx_sftp_stat" => sftp_stat(ctx, args).await,
        "dbhx_sftp_read" => sftp_read(ctx, args).await,
        "dbhx_sftp_write" => sftp_write(ctx, args).await,
        "dbhx_sftp_mkdir" => sftp_mkdir(ctx, args).await,
        "dbhx_sftp_rename" => sftp_rename(ctx, args).await,
        "dbhx_sftp_remove" => sftp_remove(ctx, args).await,
        "dbhx_sftp_close" => sftp_close(ctx, args).await,
        "dbhx_upload" => tool_upload(ctx, args).await,
        "dbhx_download" => tool_download(ctx, args).await,
        other => Err(ToolError::new("unknown_tool", format!("未知工具：{other}"))),
    }
}

fn hosts_list(ctx: &ToolCtx) -> ToolResult<Value> {
    let cfg = ctx.svc.config();
    let hosts = crate::commands::vault::hosts_impl(&ctx.core)?;
    let mut out = Vec::new();
    for host in hosts {
        let Some(mode) = cfg.effective_mode(&host.id.0) else {
            continue;
        };
        let port = host
            .endpoint
            .port
            .or_else(|| host.protocol.default_port())
            .unwrap_or(22);
        out.push(json!({
            "host_id": host.id.0,
            "label": host.label,
            "group": host.group,
            "tags": host.tags,
            "protocol": host.protocol,
            "host": host.endpoint.host,
            "port": port,
            "username": host.endpoint.username,
            "os": host.os,
            "has_credential": host.has_credential,
            "jump_count": host.jump.len(),
            "effective_mode": mode,
        }));
    }
    Ok(json!({"hosts": out}))
}

fn sessions_list(ctx: &ToolCtx) -> ToolResult<Value> {
    let cfg = ctx.svc.config();
    let mut out = Vec::new();
    for record in ctx.core.sessions.list() {
        let Some(host_id) = &record.host_id else {
            continue;
        };
        if cfg.effective_mode(&host_id.0).is_none() {
            continue;
        }
        out.push(json!({
            "session_id": record.id.0,
            "host_id": host_id.0,
            "label": record.label,
            "protocol": record.protocol,
            "endpoint": record.live_endpoint,
            "cwd": record.cwd,
        }));
    }
    Ok(json!({"sessions": out}))
}

fn shell_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "'\\''"))
}

async fn tool_exec(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let host_id = ctx
        .host_id
        .as_deref()
        .ok_or_else(|| ToolError::new("invalid_input", "缺少 host_id"))?;
    let command = str_arg(args, "command")?;
    let cwd = opt_str_arg(args, "cwd");
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .unwrap_or(30)
        .clamp(1, 300);
    let record = ctx.core.host_of(&HostId(host_id.to_string()))?;
    if record.protocol != Protocol::Ssh {
        return Err(ToolError::new("invalid_input", "只有 SSH 主机支持 exec"));
    }
    let jumps = {
        let guard = ctx.core.vault.lock().unwrap_or_else(|p| p.into_inner());
        session_cmd::jump_keys(&guard, &record)?
    };
    let key = session_cmd::key_of_record(&record, jumps);
    let lease = ctx
        .core
        .pool
        .acquire(key, LeaseKind::Mcp)
        .await
        .map_err(|e| ToolError::from(IpcError::from(e)))?;
    let full_cmd = match cwd {
        Some(dir) => format!("cd -- {} && {}", shell_quote(dir), command),
        None => command.to_string(),
    };

    if let Some(sudo_user) = ctx.sudo_user.as_deref() {
        let password = ctx.acquire_sudo_password().await?;
        let script = dbhx_ssh::sudo_sftp::build_sudo_exec_command(sudo_user, &full_cmd);
        let exec = lease
            .open_exec(script)
            .await
            .map_err(|e| ToolError::from(IpcError::from(e)))?;
        let line = Zeroizing::new(format!("{}\n", password.as_str()));
        exec.write(line.as_bytes())
            .await
            .map_err(|e| ToolError::from(IpcError::from(e)))?;
        // 口令行之后关闭写入端：非交互命令不需要 stdin，远端 `read` 也不会等第二行
        let _ = exec.0.close_write().await;
        let started = Instant::now();
        let outcome = exec
            .run_sudo_bounded(
                dbhx_ssh::sudo_sftp::READY_MARKER_TEXT.as_bytes(),
                EXEC_MAX_OUTPUT,
                Duration::from_secs(timeout_secs),
            )
            .await
            .map_err(|e| ToolError::from(IpcError::from(e)))?;
        if !outcome.ready {
            if outcome.timed_out {
                return Err(ToolError::new(
                    "sudo_timeout",
                    format!("sudo 提权在 {timeout_secs} 秒内未返回就绪标记，已中止"),
                ));
            }
            let message = dbhx_ssh::sudo_sftp::classify_elevate_failure(
                &outcome.pre_marker,
                password.as_str(),
            );
            return Err(ToolError::new("sudo_failed", message));
        }
        let out = outcome.output;
        return Ok(json!({
            "host_id": host_id,
            "sudo_user": sudo_user,
            "exit_code": out.exit_status,
            "exit_signal": out.exit_signal,
            "stdout": String::from_utf8_lossy(&out.stdout),
            "stderr": String::from_utf8_lossy(&out.stderr),
            "timed_out": outcome.timed_out,
            "truncated": outcome.truncated,
            "duration_ms": started.elapsed().as_millis() as u64,
        }));
    }

    let exec = lease
        .open_exec(full_cmd)
        .await
        .map_err(|e| ToolError::from(IpcError::from(e)))?;
    let started = Instant::now();
    let outcome = exec
        .run_bounded(EXEC_MAX_OUTPUT, Duration::from_secs(timeout_secs))
        .await
        .map_err(|e| ToolError::from(IpcError::from(e)))?;
    let out = outcome.output;
    Ok(json!({
        "host_id": host_id,
        "exit_code": out.exit_status,
        "exit_signal": out.exit_signal,
        "stdout": String::from_utf8_lossy(&out.stdout),
        "stderr": String::from_utf8_lossy(&out.stderr),
        "timed_out": outcome.timed_out,
        "truncated": outcome.truncated,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

/// 解析主机对应的 SFTP 面板；没有就按需打开并记入 MCP 归属。
async fn ensure_host_panel(ctx: &ToolCtx) -> ToolResult<(u32, SftpClient, String)> {
    let host_id = ctx
        .host_id
        .as_deref()
        .ok_or_else(|| ToolError::new("invalid_input", "缺少 host_id"))?;
    let hid = HostId(host_id.to_string());
    let record = ctx.core.host_of(&hid)?;
    if record.protocol != Protocol::Ssh {
        return Err(ToolError::new("invalid_input", "只有 SSH 主机支持文件操作"));
    }
    let jumps = {
        let guard = ctx.core.vault.lock().unwrap_or_else(|p| p.into_inner());
        session_cmd::jump_keys(&guard, &record)?
    };
    let key = session_cmd::key_of_record(&record, jumps);
    let pre_conn = ctx.core.conn_id_of(&key);
    let pre_existing = ctx
        .core
        .panels
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(pre_conn);
    let info = sftp_cmd::open_for_host_impl(&ctx.core, hid).await?;
    let base = info.connection;
    ctx.svc.touch_agent_panel(base, pre_existing);

    let Some(sudo_user) = ctx.sudo_user.as_deref() else {
        let (client, shown) = ctx.core.panel_at(base)?;
        return Ok((base, client, shown));
    };

    // 提权面板：已存在（TTL 内复用 / UI 打开过）就直接用；不存在才弹合并的确认+口令窗口。
    let target = ctx.core.elevated_conn_id_of(&key, sudo_user);
    let target_existing = ctx
        .core
        .panels
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(target);
    if target_existing {
        ctx.svc.touch_agent_panel(target, true);
    } else {
        let password = ctx.acquire_sudo_password().await?;
        let elevated =
            sftp_cmd::open_elevated_impl(&ctx.core, base, sudo_user.to_string(), password).await?;
        ctx.svc.touch_agent_panel(elevated.connection, false);
        let (client, shown) = ctx.core.panel_at(elevated.connection)?;
        return Ok((elevated.connection, client, shown));
    }
    let (client, shown) = ctx.core.panel_at(target)?;
    Ok((target, client, shown))
}

fn resolve_path(shown: &str, target: &str) -> String {
    path::join(shown, target)
}

async fn sftp_list(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let target = opt_str_arg(args, "path").unwrap_or(".");
    let dest = resolve_path(&shown, target);
    let listing = client.browse(&dest).await.map_err(ToolError::from)?;
    Ok(serde_json::to_value(listing).unwrap_or(Value::Null))
}

async fn sftp_stat(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let dest = resolve_path(&shown, str_arg(args, "path")?);
    let entry = client.stat(&dest).await.map_err(ToolError::from)?;
    Ok(serde_json::to_value(entry).unwrap_or(Value::Null))
}

async fn sftp_read(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let dest = resolve_path(&shown, str_arg(args, "path")?);
    let offset = args
        .get("offset_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let max_bytes = args
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or(READ_DEFAULT)
        .clamp(1, READ_MAX);
    let range = client
        .read_file_range(&dest, offset, max_bytes)
        .await
        .map_err(ToolError::from)?;
    // 二进制判定：含 NUL 或非「末尾截断」的非法 UTF-8。分块边界可能切断多字节字符，
    // 这种情况下保留合法前缀，而不是把文本误判成二进制。
    let content: Option<String> = if range.data.contains(&0) {
        None
    } else {
        match std::str::from_utf8(&range.data) {
            Ok(text) => Some(text.to_string()),
            Err(err) if err.error_len().is_none() && !range.eof => {
                Some(String::from_utf8_lossy(&range.data[..err.valid_up_to()]).into_owned())
            }
            Err(_) => None,
        }
    };
    let is_binary = content.is_none();
    let hint = if is_binary {
        Some("内容不是 UTF-8 文本，未返回；请用 dbhx_download 下载")
    } else {
        None
    };
    Ok(json!({
        "host_id": ctx.host_id,
        "path": dest,
        "size": range.size,
        "offset_bytes": offset,
        "returned_bytes": range.data.len(),
        "eof": range.eof,
        "is_binary": is_binary,
        "content": content,
        "hint": hint,
    }))
}

async fn sftp_write(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let raw_path = str_arg(args, "path")?;
    let dest = resolve_path(&shown, raw_path);
    let content = args
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new("invalid_input", "缺少参数 content（字符串）"))?;
    if content.len() > WRITE_MAX {
        return Err(ToolError::new(
            "invalid_input",
            format!("内容超过 {} 字节上限，请改用 dbhx_upload", WRITE_MAX),
        ));
    }
    let overwrite = bool_arg(args, "overwrite", true);
    let exists = client.exists(&dest).await.map_err(ToolError::from)?;
    if exists && !overwrite {
        return Err(ToolError::new(
            "already_exists",
            format!("目标文件已存在且 overwrite=false：{dest}"),
        ));
    }
    if exists && overwrite {
        let summary = format!("覆盖写入 {}（{} 字节）", dest, content.len());
        ctx.require_dangerous(
            "dbhx_sftp_write",
            &summary,
            "读写权限档：覆盖已存在文件需在应用内确认",
        )
        .await?;
    }
    let written = client
        .write_file_atomic(&dest, content.as_bytes(), overwrite, None)
        .await
        .map_err(ToolError::from)?;
    Ok(json!({"host_id": ctx.host_id, "path": dest, "bytes_written": written}))
}

async fn sftp_mkdir(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let dest = resolve_path(&shown, str_arg(args, "path")?);
    if bool_arg(args, "recursive", false) {
        client.mkdir_all(&dest).await.map_err(ToolError::from)?;
    } else {
        client.mkdir(&dest).await.map_err(ToolError::from)?;
    }
    Ok(json!({"host_id": ctx.host_id, "path": dest}))
}

async fn sftp_rename(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    let from = resolve_path(&shown, str_arg(args, "from")?);
    let to = resolve_path(&shown, str_arg(args, "to")?);
    let overwrite = bool_arg(args, "overwrite", false);
    if from == to {
        return Ok(json!({"from": from, "to": to}));
    }
    if overwrite && client.exists(&to).await.map_err(ToolError::from)? {
        let summary = format!("覆盖移动 {from} → {to}");
        ctx.require_dangerous(
            "dbhx_sftp_rename",
            &summary,
            "读写权限档：覆盖已存在目标需在应用内确认",
        )
        .await?;
    }
    client
        .rename(&from, &to, overwrite)
        .await
        .map_err(ToolError::from)?;
    Ok(json!({"from": from, "to": to}))
}

async fn sftp_remove(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let (_, client, shown) = ensure_host_panel(ctx).await?;
    // 非 sudo 时静态检查已确认过（confirmed=true 直接放行）；sudo 复用了已有提权面板时
    // 还没有经过任何确认，这里补一次危险确认；刚通过 sudo 合并窗口确认过则跳过。
    ctx.require_dangerous(
        "dbhx_sftp_remove",
        &ctx.summary,
        "读写权限档：删除操作需在应用内确认",
    )
    .await?;
    let raws = str_list_arg(args, "paths")?;
    let recursive = bool_arg(args, "recursive", false);
    let mut targets = Vec::with_capacity(raws.len());
    for raw in raws {
        let resolved = resolve_path(&shown, &raw);
        if resolved == path::ROOT || resolved.is_empty() {
            return Err(ToolError::new("invalid_input", "拒绝对根目录执行删除"));
        }
        targets.push(resolved);
    }
    for target in &targets {
        remove_tree(&client, target, recursive).await?;
    }
    Ok(json!({"host_id": ctx.host_id, "removed": targets}))
}

async fn remove_tree(client: &SftpClient, target: &str, recursive: bool) -> ToolResult<()> {
    let mut stack: Vec<(String, bool)> = vec![(target.to_string(), false)];
    while let Some((current, expanded)) = stack.pop() {
        let meta = client.lstat(&current).await.map_err(ToolError::from)?;
        if meta.kind == FileKind::Dir {
            if recursive {
                if expanded {
                    client.remove_dir(&current).await.map_err(ToolError::from)?;
                } else {
                    if stack.len() > 4096 {
                        return Err(ToolError::new("invalid_input", "目录项过多，请分批删除"));
                    }
                    stack.push((current.clone(), true));
                    let entries = client.read_dir(&current).await.map_err(ToolError::from)?;
                    for entry in entries {
                        stack.push((entry.path, false));
                    }
                }
            } else {
                client.remove_dir(&current).await.map_err(ToolError::from)?;
            }
        } else {
            client
                .remove_file(&current)
                .await
                .map_err(ToolError::from)?;
        }
    }
    Ok(())
}

async fn sftp_close(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let _ = args;
    let host_id = ctx
        .host_id
        .as_deref()
        .ok_or_else(|| ToolError::new("invalid_input", "缺少 host_id"))?;
    let hid = HostId(host_id.to_string());
    let record = ctx.core.host_of(&hid)?;
    if record.protocol != Protocol::Ssh {
        return Err(ToolError::new("invalid_input", "只有 SSH 主机有文件面板"));
    }
    let jumps = {
        let guard = ctx.core.vault.lock().unwrap_or_else(|p| p.into_inner());
        session_cmd::jump_keys(&guard, &record)?
    };
    let key = session_cmd::key_of_record(&record, jumps);
    let connection = match ctx.sudo_user.as_deref() {
        Some(user) => ctx.core.elevated_conn_id_of(&key, user),
        None => ctx.core.conn_id_of(&key),
    };
    if let Err(reason) = ctx.svc.close_agent_panel_guard(connection) {
        return Ok(json!({"closed": false, "reason": reason}));
    }
    let result = sftp_cmd::close_impl(&ctx.core, connection).await;
    match result {
        Ok(()) => Ok(json!({"closed": true})),
        Err(e) => Err(e.into()),
    }
}

fn conflict_from_args(args: &Value) -> ToolResult<ConflictPolicy> {
    match opt_str_arg(args, "conflict").unwrap_or("fail") {
        "fail" => Ok(ConflictPolicy::Fail),
        "overwrite" => Ok(ConflictPolicy::Overwrite),
        "skip" => Ok(ConflictPolicy::Skip),
        "rename" => Ok(ConflictPolicy::Rename),
        other => Err(ToolError::new(
            "invalid_input",
            format!("不支持的 conflict 策略：{other}（可选 fail / overwrite / skip / rename）"),
        )),
    }
}

async fn wait_transfer(
    core: &Arc<Core>,
    batch: u32,
    mut done: watch::Receiver<Option<TransferBatchEnded>>,
) -> ToolResult<Value> {
    let waited = tokio::time::timeout(TRANSFER_WAIT, async {
        loop {
            let current = done.borrow().clone();
            if let Some(ended) = current {
                return Some(ended);
            }
            if done.changed().await.is_err() {
                return None;
            }
        }
    })
    .await;
    match waited {
        Ok(Some(ended)) => Ok(json!({
            "batch": batch,
            "completed": ended.completed,
            "failed": ended.failed,
            "cancelled": ended.cancelled,
            "bytes": ended.bytes,
            "error": ended.error,
        })),
        Ok(None) => Err(ToolError::new("transfer_aborted", "传输任务在收尾前中断")),
        Err(_) => {
            let _ = core.cancel_batch(batch);
            Err(ToolError::new(
                "timeout",
                format!("传输超过 {} 秒仍未完成，已取消", TRANSFER_WAIT.as_secs()),
            ))
        }
    }
}

async fn tool_upload(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let local_paths = str_list_arg(args, "local_paths")?;
    let remote_dir = opt_str_arg(args, "remote_dir").map(str::to_string);
    let conflict = conflict_from_args(args)?;
    // 先解析面板/提权：新提权时合并的确认+口令窗口一次覆盖整次操作；
    // 复用了已有提权面板时若覆盖冲突，再走普通危险确认。
    let (connection, _client, _shown) = ensure_host_panel(ctx).await?;
    if conflict == ConflictPolicy::Overwrite {
        let summary = format!(
            "覆盖上传 {} 项 → {}",
            local_paths.len(),
            remote_dir.as_deref().unwrap_or("面板当前目录")
        );
        ctx.require_dangerous(
            "dbhx_upload",
            &summary,
            "读写权限档：覆盖冲突文件需在应用内确认",
        )
        .await?;
    }
    let started = transfer_cmd::upload_tracked_impl(
        &ctx.core,
        connection,
        local_paths,
        remote_dir,
        Some(conflict),
    )
    .await
    .map_err(ToolError::from)?;
    wait_transfer(&ctx.core, started.batch, started.done).await
}

async fn tool_download(ctx: &ToolCtx, args: &Value) -> ToolResult<Value> {
    let remote_paths = str_list_arg(args, "remote_paths")?;
    let local_dir = str_arg(args, "local_dir")?.to_string();
    let conflict = conflict_from_args(args)?;
    let (connection, _client, _shown) = ensure_host_panel(ctx).await?;
    if conflict == ConflictPolicy::Overwrite {
        let summary = format!("覆盖下载 {} 项 → {}", remote_paths.len(), local_dir);
        ctx.require_dangerous(
            "dbhx_download",
            &summary,
            "读写权限档：覆盖冲突文件需在应用内确认",
        )
        .await?;
    }
    let started = transfer_cmd::download_tracked_impl(
        &ctx.core,
        connection,
        remote_paths,
        local_dir,
        Some(conflict),
    )
    .await
    .map_err(ToolError::from)?;
    wait_transfer(&ctx.core, started.batch, started.done).await
}

/// 每个目录工具都必须能在 `run_handler` 里命中：漏一个就是「列出去了但点不动」。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_catalog_tool_has_a_handler_and_unique_name() {
        let names: Vec<&str> = catalog().iter().map(|t| t.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names.len(), sorted.len(), "工具名重复：{names:?}");
        // 与 run_handler 的 match 分支逐个对齐（新增工具时两边都要改）
        let handled = [
            "dbhx_status",
            "dbhx_hosts_list",
            "dbhx_sessions_list",
            "dbhx_exec",
            "dbhx_sftp_list",
            "dbhx_sftp_stat",
            "dbhx_sftp_read",
            "dbhx_sftp_write",
            "dbhx_sftp_mkdir",
            "dbhx_sftp_rename",
            "dbhx_sftp_remove",
            "dbhx_sftp_close",
            "dbhx_upload",
            "dbhx_download",
        ];
        for name in handled {
            assert!(names.contains(&name), "catalog 缺 {name}");
        }
        assert_eq!(names.len(), handled.len());
    }

    #[test]
    fn catalog_json_marks_annotations() {
        let tools = catalog_json();
        let exec = tools
            .iter()
            .find(|t| t["name"] == "dbhx_exec")
            .expect("dbhx_exec");
        assert_eq!(exec["annotations"]["readOnlyHint"], false);
        assert_eq!(exec["annotations"]["destructiveHint"], true);
        let list = tools
            .iter()
            .find(|t| t["name"] == "dbhx_sftp_list")
            .expect("list");
        assert_eq!(list["annotations"]["readOnlyHint"], true);
    }

    #[test]
    fn summary_never_contains_file_content() {
        let args = json!({
            "host_id": "h1",
            "path": "/tmp/a.txt",
            "content": "SECRET-BODY-CONTENT"
        });
        let summary = summarise_args("dbhx_sftp_write", &args);
        assert!(!summary.contains("SECRET-BODY-CONTENT"), "{summary}");
        assert!(summary.contains("/tmp/a.txt"), "{summary}");
        assert!(summary.contains("字节"), "{summary}");
    }

    #[test]
    fn shell_quote_escapes_single_quotes() {
        assert_eq!(shell_quote("/a b"), "'/a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn argument_helpers_reject_missing_values() {
        let args = json!({"path": "  ", "paths": [], "overwrite": false});
        assert!(str_arg(&args, "path").is_err());
        assert!(str_arg(&args, "missing").is_err());
        assert!(str_list_arg(&args, "paths").is_err());
        assert!(!bool_arg(&args, "overwrite", true));
    }

    #[test]
    fn every_host_scoped_tool_supports_sudo_user() {
        for spec in catalog().into_iter().filter(|t| t.host_scoped) {
            let props = spec
                .input_schema
                .get("properties")
                .and_then(Value::as_object)
                .expect("schema properties");
            assert!(
                props.contains_key("sudo_user"),
                "{} 缺 sudo_user schema",
                spec.name
            );
        }
    }

    fn sudo_ctx(
        core: &Arc<Core>,
        svc: &Arc<McpService>,
        mode: McpMode,
        user: Option<&str>,
    ) -> ToolCtx {
        ToolCtx {
            core: Arc::clone(core),
            svc: Arc::clone(svc),
            client: ClientIdentity {
                name: "test-client".into(),
                version: "1".into(),
            },
            tool: "dbhx_exec".into(),
            summary: "host_id=h1 command=id sudo_user=root".into(),
            host_id: Some("h1".into()),
            host_label: "测试机".into(),
            mode: Some(mode),
            sudo_user: user.map(str::to_string),
            confirmed: AtomicBool::new(false),
        }
    }

    #[tokio::test]
    async fn sudo_password_round_trips_through_the_in_app_prompt() {
        let (core, mut rx) =
            crate::state::tests_harness("mcp-sudo-ok", crate::state::fake_dialer());
        let dir = std::env::temp_dir().join(format!("dbhx-mcp-sudo-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = McpService::new(dir);
        let ctx = sudo_ctx(&core, &svc, McpMode::Readwrite, Some("root"));

        let awaits = Arc::clone(&core.awaits);
        let responder = tokio::spawn(async move {
            let event = rx.recv().await.expect("应当发出 sudo 询问");
            match event {
                BusEvent::McpSudoRequest(req) => {
                    assert_eq!(req.sudo_user, "root");
                    assert_eq!(req.tool, "dbhx_exec");
                    assert!(req.reason.contains("读写权限档"), "{}", req.reason);
                    assert_ne!(req.request, 0, "请求号必须填好");
                    awaits
                        .reply(
                            req.request,
                            crate::state::UserAnswer::Secret(Zeroizing::new("pw".into())),
                        )
                        .unwrap();
                }
                other => panic!("期望 McpSudoRequest，收到 {other:?}"),
            }
        });
        let pw = ctx.acquire_sudo_password().await.unwrap();
        responder.await.unwrap();
        assert_eq!(pw.as_str(), "pw");
        assert!(
            ctx.confirmed.load(Ordering::Relaxed),
            "通过合并窗口即视为已确认"
        );
        assert_eq!(core.awaits.pending(), 0);
    }

    #[tokio::test]
    async fn sudo_denied_and_readonly_rejection_are_fail_closed() {
        let (core, mut rx) =
            crate::state::tests_harness("mcp-sudo-deny", crate::state::fake_dialer());
        let dir = std::env::temp_dir().join(format!("dbhx-mcp-sudo-deny-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let svc = McpService::new(dir);

        // 只读档直接拒绝，连询问都不发
        let readonly = sudo_ctx(&core, &svc, McpMode::Readonly, Some("root"));
        let err = readonly.acquire_sudo_password().await.unwrap_err();
        assert_eq!(err.code, "permission_denied");
        assert!(rx.try_recv().is_err());

        // 用户拒绝 → sudo_denied
        let ctx = sudo_ctx(&core, &svc, McpMode::Full, Some("root"));
        let awaits = Arc::clone(&core.awaits);
        let responder = tokio::spawn(async move {
            let event = rx.recv().await.expect("应当发出 sudo 询问");
            if let BusEvent::McpSudoRequest(req) = event {
                assert!(
                    !req.reason.contains("读写权限档"),
                    "完全控制档不要求危险确认"
                );
                awaits
                    .reply(req.request, crate::state::UserAnswer::Cancelled)
                    .unwrap();
            }
        });
        let err = ctx.acquire_sudo_password().await.unwrap_err();
        responder.await.unwrap();
        assert_eq!(err.code, "sudo_denied");
        assert!(!err.message.contains("pw"));
        assert!(!ctx.confirmed.load(Ordering::Relaxed));
    }
}
