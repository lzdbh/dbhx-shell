//! 在线更新：检查、下载、安装。
//!
//! 全程只在 Rust 侧发起。WebView 不授 `updater:*` 权限，HTTP 请求、签名校验和
//! 安装器拉起都在进程内完成；前端能看到的是两条命令加一条进度事件。
//!
//! 两条边界：
//! 1. 英文错误只进 tracing。跨 IPC 的是按失败阶段归好的中文，不夹 URL/路径。
//! 2. 同一时刻只允许一个安装流程：安装会把当前程序换掉，并发调用会互相覆盖。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dbhx_model::{ErrorCode, IpcError};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::AppHandle;
use tauri_plugin_updater::{Update, UpdaterExt};
use tauri_specta::Event;

use crate::events::UpdateProgress;

/// 下载回调按块触发，原样转发会把 IPC 打满；按字节数和时间双重节流。
const PROGRESS_STEP_BYTES: u64 = 64 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

/// 与 `tauri.conf.json` 里的占位值一致。没配公钥时检查更新会明确报错，
/// 而不是等到下载完才在签名校验上失败。
const PUBKEY_PLACEHOLDER: &str = "REPLACE_WITH_TAURI_SIGNER_PUBKEY";

static INSTALLING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UpdateCheck {
    pub current: String,
    pub available: Option<UpdateInfo>,
}

#[tauri::command]
#[specta::specta]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[tauri::command]
#[specta::specta]
pub async fn update_check(app: AppHandle) -> Result<UpdateCheck, IpcError> {
    let current = app.package_info().version.to_string();
    let available = check(&app).await?.map(|u| UpdateInfo {
        version: u.version,
        notes: u.body,
        date: u.date.map(|d| d.to_string()),
    });
    Ok(UpdateCheck { current, available })
}

/// 下载并安装。成功时不会返回：Windows 上安装器会直接结束进程，
/// macOS/Linux 在换完包后立即重启。
#[tauri::command]
#[specta::specta]
pub async fn update_install(app: AppHandle) -> Result<(), IpcError> {
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return Err(IpcError::new(ErrorCode::Internal, "已经在安装更新", false));
    }
    let result = install(&app).await;
    // 成功时进程要么已退出、要么马上重启；只有失败才需要把闸门放回去。
    if result.is_err() {
        INSTALLING.store(false, Ordering::SeqCst);
    }
    result
}

async fn install(app: &AppHandle) -> Result<(), IpcError> {
    let update = check(app)
        .await?
        .ok_or_else(|| IpcError::new(ErrorCode::NotFound, "已经是最新版本", false))?;

    let done = std::sync::Arc::new(AtomicU64::new(0));
    let total = std::sync::Arc::new(AtomicU64::new(0));
    let app_chunk = app.clone();
    let app_done = app.clone();
    let done_chunk = done.clone();
    let total_chunk = total.clone();
    let done_finish = done.clone();
    let total_finish = total.clone();

    let mut downloaded: u64 = 0;
    let mut last_bytes: u64 = 0;
    let mut last_at = Instant::now();

    update
        .download_and_install(
            move |chunk, content_length| {
                downloaded += chunk as u64;
                done_chunk.store(downloaded, Ordering::Relaxed);
                if let Some(len) = content_length {
                    total_chunk.store(len, Ordering::Relaxed);
                }
                let now = Instant::now();
                if downloaded.saturating_sub(last_bytes) < PROGRESS_STEP_BYTES
                    && now.duration_since(last_at) < PROGRESS_INTERVAL
                {
                    return;
                }
                last_bytes = downloaded;
                last_at = now;
                let known = total_chunk.load(Ordering::Relaxed);
                emit_progress(&app_chunk, downloaded, (known > 0).then_some(known), false);
            },
            move || {
                let known = total_finish.load(Ordering::Relaxed);
                emit_progress(
                    &app_done,
                    done_finish.load(Ordering::Relaxed),
                    (known > 0).then_some(known),
                    true,
                );
            },
        )
        .await
        .map_err(|e| fail("下载或安装更新", e))?;

    app.restart()
}

async fn check(app: &AppHandle) -> Result<Option<Update>, IpcError> {
    ensure_configured(app)?;
    app.updater()
        .map_err(|e| fail("初始化更新器", e))?
        .check()
        .await
        .map_err(|e| fail("检查更新", e))
}

/// 公钥没配时直接给出可操作的提示；否则要等下载完签名校验失败，
/// 用户只会看到「更新包校验失败」，根本不知道是构建时漏了配置。
fn ensure_configured(app: &AppHandle) -> Result<(), IpcError> {
    let pubkey = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if pubkey.is_empty() || pubkey == PUBKEY_PLACEHOLDER {
        return Err(IpcError::new(
            ErrorCode::NotFound,
            "在线更新尚未配置：缺少签名公钥",
            false,
        ));
    }
    Ok(())
}

fn emit_progress(app: &AppHandle, downloaded: u64, total: Option<u64>, finished: bool) {
    if let Err(e) = (UpdateProgress {
        downloaded,
        total,
        finished,
    })
    .emit(app)
    {
        tracing::debug!(%e, "更新进度事件投递失败");
    }
}

/// 英文错误只进日志；给用户的按阶段归类，避免把 reqwest/IO 的原文漏出去。
fn fail(context: &str, e: tauri_plugin_updater::Error) -> IpcError {
    tracing::warn!(context, error = %e, "更新失败");
    let (code, message) = match &e {
        tauri_plugin_updater::Error::Reqwest(_) | tauri_plugin_updater::Error::Network(_) => {
            (ErrorCode::Unreachable, "连不上更新服务器，请检查网络或代理")
        }
        tauri_plugin_updater::Error::Minisign(_)
        | tauri_plugin_updater::Error::Base64(_)
        | tauri_plugin_updater::Error::SignatureUtf8(_)
        | tauri_plugin_updater::Error::SignedVersionMismatch { .. }
        | tauri_plugin_updater::Error::MissingSignedVersion => {
            (ErrorCode::Internal, "更新包签名校验失败，已放弃安装")
        }
        tauri_plugin_updater::Error::Io(_) => (ErrorCode::Io, "更新包写入失败"),
        tauri_plugin_updater::Error::EmptyEndpoints
        | tauri_plugin_updater::Error::ReleaseNotFound
        | tauri_plugin_updater::Error::TargetNotFound(_)
        | tauri_plugin_updater::Error::TargetsNotFound(_) => {
            (ErrorCode::NotFound, "更新服务器没有返回适用于本机的版本")
        }
        tauri_plugin_updater::Error::UnsupportedArch
        | tauri_plugin_updater::Error::UnsupportedOs => {
            (ErrorCode::InvalidInput, "当前平台不支持自动更新")
        }
        tauri_plugin_updater::Error::InsecureTransportProtocol => {
            (ErrorCode::Internal, "更新地址未使用 HTTPS")
        }
        _ => (ErrorCode::Internal, "安装更新失败"),
    };
    IpcError::new(code, message, false)
}
