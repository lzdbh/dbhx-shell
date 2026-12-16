//! MCP 审计日志：`logs/mcp-audit.jsonl`，追加写、5MB 轮转。
//!
//! 记录调用摘要（命令全文截断、路径、字节数），**不记文件正文、口令与令牌**。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::mcp::config::audit_path;

const MAX_BYTES: u64 = 5 * 1024 * 1024;
const SUMMARY_CHARS: usize = 300;

pub struct AuditLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl AuditLog {
    pub fn new(dir: &Path) -> Self {
        Self {
            path: audit_path(dir),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&self, entry: serde_json::Value) {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(meta) = std::fs::metadata(&self.path) {
            if meta.len() > MAX_BYTES {
                let rotated = self.path.with_extension("jsonl.1");
                let _ = std::fs::rename(&self.path, rotated);
            }
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{}", entry);
        }
    }
}

/// 摘要统一截断到 300 字符，避免日志被长命令撑爆。
pub fn truncate_summary(text: &str) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= SUMMARY_CHARS {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_is_char_safe() {
        let long = "中".repeat(400);
        let out = truncate_summary(&long);
        assert_eq!(out.chars().count(), SUMMARY_CHARS + 1);
        assert!(out.ends_with('…'));
        assert_eq!(truncate_summary("short"), "short");
    }
}
