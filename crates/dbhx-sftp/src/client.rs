//! 目录列举与元数据操作。
//!
//! 边界：这里只接一条已经开好的 subsystem 裸流（`SubsystemStream`），
//! **不认识 lease、不认识 vault**。谁拿着 SSH 连接、什么时候回收，是上层的事——
//! 这条边界让本 crate 不依赖会话层，也让他处（未来的独立拨号路径）能复用同一个客户端。
//!
//! russh-sftp 的高层 `File` 内部就是流水线：`poll_write` 用 `write_nowait_from_slice`
//! 把 WRITE 报文发出去、把应答句柄排队，队列长度上限即 `max_concurrent_writes`。
//! 所以「一条通道内并行几十个读写」不需要自己实现，只要把并发度设够——
//! 参考实现的 64 路并行对应这里的 `SftpOptions::max_inflight_ops`。

use std::collections::HashMap;
use std::io::SeekFrom;
use std::sync::Arc;
use std::time::Duration;

use dbhx_model::{DirListing, FileEntry, FileKind};
use dbhx_ssh::SubsystemStream;
use russh_sftp::client::{Config, SftpSession};
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::OnceCell;

use crate::error::SftpError;
use crate::path;
use crate::transfer::remote_io;

/// 会话建连参数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SftpOptions {
    /// 单条通道上允许的并行 READ/WRITE 数。参考实现取 64；
    /// 太小（比如默认的 16）会让大文件跑不满带宽，太大则会在低配堡垒机上触发服务端限流。
    pub max_inflight_ops: usize,
    /// 单个 SFTP 请求的应答超时，秒。
    ///
    /// 比 russh-sftp 默认的 10 秒长：内网跳板机在批量传输时会把单个 WRITE 拖到十几秒，
    /// 那种情况下报错并中断整个下载，比多等一会儿更糟。
    pub request_timeout_secs: u64,
}

impl Default for SftpOptions {
    fn default() -> Self {
        Self {
            max_inflight_ops: 64,
            request_timeout_secs: 30,
        }
    }
}

/// `/etc/passwd` + `/etc/group` 一次性读回来的结果。
#[derive(Debug, Default, PartialEq, Eq)]
struct NameMaps {
    users: HashMap<u32, String>,
    groups: HashMap<u32, String>,
}

/// 首次列目录时等 `/etc/passwd` 的上限。读不到就回落数字，不能让一次目录浏览挂住。
const NAME_LOAD_TIMEOUT: Duration = Duration::from_secs(3);
/// passwd/group 是纯文本小文件；设上限防止某些环境把它做成管道或巨型文件。
const NAME_FILE_CAP: u64 = 2 * 1024 * 1024;

/// 一次有界读取的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRange {
    pub size: u64,
    pub data: Vec<u8>,
    pub eof: bool,
}

/// 一个文件面板对应一条 SFTP 会话。
///
/// 会话本身是引用计数式的（内部 `Arc<RawSftpSession>`），克隆这个客户端是廉价的共享，
/// 但**不要**为同一台主机开两条 SFTP 会话：每条都是一个 SSH channel，
/// 堡垒机往往在通道数上有限制。
#[derive(Clone)]
pub struct SftpClient {
    session: Arc<SftpSession>,
    /// 连接级的 uid/gid → 名字缓存。`None` = 这台服务器读不到，之后不再重试：
    /// 否则每次翻目录都要白等一次超时。
    names: Arc<OnceCell<Option<Arc<NameMaps>>>>,
}

impl SftpClient {
    /// 用默认参数建连。会走完协议握手（`INIT`/`VERSION` + 扩展协商），
    /// 因此这一步失败说明通道根本不可用，调用方应当直接丢弃 lease。
    pub async fn connect(stream: SubsystemStream) -> Result<Self, SftpError> {
        Self::with_options(stream, SftpOptions::default()).await
    }

    pub async fn with_options(
        stream: SubsystemStream,
        options: SftpOptions,
    ) -> Result<Self, SftpError> {
        let config = Config {
            max_concurrent_reads: options.max_inflight_ops,
            max_concurrent_writes: options.max_inflight_ops,
            ..Config::default()
        };
        let session = SftpSession::new_with_config(stream, config)
            .await
            .map_err(|e| SftpError::classify(e, "sftp"))?;
        session.set_timeout(options.request_timeout_secs);
        Ok(Self {
            session: Arc::new(session),
            names: Arc::new(OnceCell::new()),
        })
    }

    /// uid/gid 的用户名、组名表。首次成功或首次失败都会被缓存。
    async fn names(&self) -> Option<Arc<NameMaps>> {
        let session = Arc::clone(&self.session);
        self.names
            .get_or_init(|| async move { load_names(&session).await })
            .await
            .clone()
    }

    /// 交给传输引擎用。引擎只碰文件，不碰目录语义。
    pub fn session(&self) -> Arc<SftpSession> {
        Arc::clone(&self.session)
    }

    /// 让服务端给出路径的真实形态（解符号链接、展开相对写法）。
    ///
    /// 面板每次导航都先问一次：地址栏要显示服务端确认的路径，否则用户在面包屑上
    /// 点一下就会跳到符号链接的「字面位置」而不是真实位置。
    pub async fn canonicalize(&self, target: &str) -> Result<String, SftpError> {
        self.session
            .canonicalize(target)
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))
    }

    /// 进入一个目录：先确认路径，再列举并排序。
    ///
    /// 分两步是因为 `read_dir` 失败时无法区分「路径写错」和「目录不存在」，
    /// 而这两者对用户的提示完全不同。
    pub async fn browse(&self, target: &str) -> Result<DirListing, SftpError> {
        let canonical = self.canonicalize(target).await?;
        let mut entries = self.read_dir(&canonical).await?;
        sort_entries(&mut entries);
        Ok(DirListing {
            path: canonical,
            entries,
        })
    }

    /// 列举目录，不排序、不解析路径。给「按名字直接取一项」之类的调用方留的窄口子。
    pub async fn read_dir(&self, canonical: &str) -> Result<Vec<FileEntry>, SftpError> {
        let read = self
            .session
            .read_dir(canonical.to_string())
            .await
            .map_err(|e| SftpError::classify(e, canonical.to_string()))?;
        // 名字表只在本次连接第一次列目录时读一次；失败返回 None，不影响目录本身
        let names = self.names().await;
        // `ReadDir` 已经跳过 `.` 和 `..`，这里不重复过滤：
        // 它内部是把整个目录收进内存再返回迭代器，所以我们拿到的是一份完整快照。
        Ok(read
            .map(|entry| {
                to_entry(
                    entry.file_name(),
                    entry.path(),
                    &entry.metadata(),
                    names.as_deref(),
                )
            })
            .collect())
    }

    /// 取单个条目的元数据。跟随符号链接。
    pub async fn stat(&self, target: &str) -> Result<FileEntry, SftpError> {
        let attrs = self
            .session
            .metadata(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        let names = self.names().await;
        Ok(to_entry(
            path::basename(target).unwrap_or(target).to_string(),
            target.to_string(),
            &attrs,
            names.as_deref(),
        ))
    }

    /// 取符号链接本身的元数据（不解引用）。
    pub async fn lstat(&self, target: &str) -> Result<FileEntry, SftpError> {
        let attrs = self
            .session
            .symlink_metadata(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        let names = self.names().await;
        Ok(to_entry(
            path::basename(target).unwrap_or(target).to_string(),
            target.to_string(),
            &attrs,
            names.as_deref(),
        ))
    }

    /// 是否存在。服务端明确回答「没有」时返回 `false`，其它错误照常上抛——
    /// 把超时当成「不存在」会让覆盖逻辑删错文件。
    pub async fn exists(&self, target: &str) -> Result<bool, SftpError> {
        match self.session.try_exists(target).await {
            Ok(exists) => Ok(exists),
            Err(e) => match SftpError::classify(e, target.to_string()) {
                SftpError::NotFound(_) => Ok(false),
                other => Err(other),
            },
        }
    }

    pub async fn mkdir(&self, target: &str) -> Result<(), SftpError> {
        self.session
            .create_dir(target)
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))
    }

    /// 逐级建目录。用于上传目录树——SFTP 没有 `mkdir -p`，只能自己按段建。
    ///
    /// 已存在的段跳过：并发传输里两个任务同时建同一层是常态，
    /// 把「已存在」当错误会让整批传输莫名失败。
    pub async fn mkdir_all(&self, target: &str) -> Result<(), SftpError> {
        let canonical = path::normalize(target);
        if !path::is_absolute(&canonical) {
            return Err(SftpError::BadPath(target.to_string()));
        }
        // 根目录不需要建：breadcrumb 从第一段开始，逐段建到 target
        for (_, full) in path::breadcrumb(&canonical) {
            if !self.exists(&full).await? {
                self.mkdir(&full).await?;
            }
        }
        Ok(())
    }

    /// 建一个空文件。
    ///
    /// **已存在时报错，绝不截断**：`create` 的语义是 WRITE|CREATE|TRUNCATE，直接把名字
    /// 丢过去会把同名文件清成 0 字节，而用户在面板上敲错一个名字是常事。
    pub async fn create_file(&self, target: &str) -> Result<(), SftpError> {
        if self.exists(target).await? {
            return Err(SftpError::AlreadyExists(target.to_string()));
        }
        let file = self
            .session
            .create(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        // 显式 close 而不是靠 Drop：Drop 里的 CLOSE 是 nowait 投递，
        // 命令层紧接着就 browse，那条新文件可能还没在服务端落稳
        file.close().await.map_err(|e| remote_io(e, target))?;
        Ok(())
    }

    /// 读取远端文件的一段字节。`offset` 越界时返回空数据且 `eof=true`。
    pub async fn read_file_range(
        &self,
        target: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<FileRange, SftpError> {
        let meta = self
            .session
            .metadata(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        if meta.file_type() != russh_sftp::protocol::FileType::File {
            return Err(SftpError::BadPath(target.to_string()));
        }
        let size = meta.size.unwrap_or(0);
        if offset >= size {
            return Ok(FileRange {
                size,
                data: Vec::new(),
                eof: true,
            });
        }
        let want = (size - offset).min(max_bytes as u64) as usize;
        let mut file = self
            .session
            .open(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))
                .await
                .map_err(|e| remote_io(e, target))?;
        }
        let mut data = Vec::with_capacity(want.min(64 * 1024));
        let mut buf = vec![0u8; 32 * 1024];
        while data.len() < want {
            let take = (want - data.len()).min(buf.len());
            let n = file
                .read(&mut buf[..take])
                .await
                .map_err(|e| remote_io(e, target))?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
        }
        file.close().await.map_err(|e| remote_io(e, target))?;
        let eof = offset.saturating_add(data.len() as u64) >= size;
        Ok(FileRange { size, data, eof })
    }

    /// 原子写文件：先写同目录临时文件再 rename。
    ///
    /// `overwrite=false` 时目标已存在直接报错；覆盖时尽量沿用旧文件权限位（或显式 `mode`）。
    /// 任何一步失败都会清理临时文件，不会在远端留下半截内容或垃圾文件。
    pub async fn write_file_atomic(
        &self,
        target: &str,
        bytes: &[u8],
        overwrite: bool,
        mode: Option<u32>,
    ) -> Result<u64, SftpError> {
        let existing = match self.session.metadata(target.to_string()).await {
            Ok(attrs) => Some(attrs),
            Err(e) => match SftpError::classify(e, target.to_string()) {
                SftpError::NotFound(_) => None,
                other => return Err(other),
            },
        };
        if let Some(attrs) = &existing {
            if attrs.file_type() == russh_sftp::protocol::FileType::Dir {
                return Err(SftpError::AlreadyExists(target.to_string()));
            }
            if !overwrite {
                return Err(SftpError::AlreadyExists(target.to_string()));
            }
        }
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let temp = format!(
            "{}.dbhx-tmp-{}-{}",
            target.trim_end_matches('/'),
            std::process::id(),
            stamp
        );
        let written: Result<(), SftpError> = async {
            let mut file = self
                .session
                .open_with_flags(
                    temp.clone(),
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
                )
                .await
                .map_err(|e| SftpError::classify(e, temp.clone()))?;
            file.write_all(bytes)
                .await
                .map_err(|e| remote_io(e, &temp))?;
            file.flush().await.map_err(|e| remote_io(e, &temp))?;
            file.close().await.map_err(|e| remote_io(e, &temp))?;
            Ok(())
        }
        .await;
        if let Err(e) = written {
            let _ = self.session.remove_file(temp.clone()).await;
            return Err(e);
        }
        let desired = mode.or_else(|| {
            existing
                .as_ref()
                .and_then(|a| a.permissions.map(|p| p & 0o7777))
        });
        if let Some(m) = desired {
            if let Err(e) = self.set_mode(&temp, m).await {
                let _ = self.session.remove_file(temp.clone()).await;
                return Err(e);
            }
        }
        let moved = match self.session.rename(temp.clone(), target.to_string()).await {
            Ok(()) => Ok(()),
            Err(first) => {
                if existing.is_some() {
                    // 部分服务端 rename 不覆盖已有目标：删掉旧目标再移（两次调用之间有极短空窗）
                    let _ = self.session.remove_file(target.to_string()).await;
                    match self.session.rename(temp.clone(), target.to_string()).await {
                        Ok(()) => Ok(()),
                        Err(e) => Err(SftpError::classify(e, target.to_string())),
                    }
                } else {
                    Err(SftpError::classify(first, target.to_string()))
                }
            }
        };
        if let Err(e) = moved {
            let _ = self.session.remove_file(temp.clone()).await;
            return Err(e);
        }
        Ok(bytes.len() as u64)
    }

    /// 改权限位（SETATTRS），等价于 chmod。
    ///
    /// 先 `stat` 一次拿回现有属性，只替换低 12 位：`permissions` 里高位是类型位
    /// （目录/符号链接/普通文件），整段覆盖过去会让服务端把 `a.log` 变成「没有类型」的条目。
    pub async fn set_mode(&self, target: &str, mode: u32) -> Result<(), SftpError> {
        let current = self
            .session
            .metadata(target.to_string())
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))?;
        let kept = current.permissions.unwrap_or(0) & !0o7777;
        let attrs = FileAttributes {
            permissions: Some(kept | (mode & 0o7777)),
            ..Default::default()
        };
        self.session
            .set_metadata(target.to_string(), attrs)
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))
    }

    pub async fn remove_file(&self, target: &str) -> Result<(), SftpError> {
        self.session
            .remove_file(target)
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))
    }

    pub async fn remove_dir(&self, target: &str) -> Result<(), SftpError> {
        self.session
            .remove_dir(target)
            .await
            .map_err(|e| SftpError::classify(e, target.to_string()))
    }

    /// 移动/重命名。
    ///
    /// `overwrite` 是必须显式传的：SFTP v3 的 `SSH_FXP_RENAME` 在 OpenSSH 上**不会**覆盖
    /// 已有目标，而用户点「移到这里」时期待的是覆盖。做法是先删后移，代价是有极短的
    /// 空窗；目录目标一律拒绝，避免把同名目录整个删掉。
    pub async fn rename(&self, from: &str, to: &str, overwrite: bool) -> Result<(), SftpError> {
        if from == to {
            return Ok(());
        }
        if overwrite && self.exists(to).await? {
            let target = self.stat(to).await?;
            if target.kind == FileKind::Dir {
                return Err(SftpError::AlreadyExists(to.to_string()));
            }
            self.remove_file(to).await?;
        }
        self.session
            .rename(from, to)
            .await
            .map_err(|e| SftpError::classify(e, format!("{from} → {to}")))
    }

    /// 显式结束会话（发 `SSH_FXP_STATUS` 关闭）。面板软关闭时调用，
    /// 它不影响底层 SSH 连接——那是 lease 的事。
    pub async fn close(&self) -> Result<(), SftpError> {
        self.session
            .close()
            .await
            .map_err(|e| SftpError::classify(e, "close"))
    }
}

/// 目录内排序：目录在前，同类按名字（不区分大小写）。
///
/// 排序放在 Rust 侧而不是让前端做，是为了让「同名文件的兄弟目录」在所有面板里
/// 位置一致；前端只按这个顺序渲染，不再自己排。
pub fn sort_entries(entries: &mut [FileEntry]) {
    entries.sort_by(|a, b| {
        let dir_first = |kind: FileKind| match kind {
            FileKind::Dir => 0u8,
            FileKind::Symlink => 1,
            FileKind::File => 2,
            FileKind::Other => 3,
        };
        dir_first(a.kind)
            .cmp(&dir_first(b.kind))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            // 大小写不敏感会把 "log" 和 "LOG" 判成同一项，补一次按原名字比较，
            // 否则同一批文件每次刷新顺序都可能变
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// 把服务端的属性报文转成面板条目。
///
/// 所有字段都是 `Option`：协议里允许服务端什么都不说。缺的一律留 `None`，
/// 不要填 0——填 0 会让 UI 显示「1970 年、0 字节」，用户会当成文件真的如此。
fn to_entry(
    name: String,
    full_path: String,
    attrs: &FileAttributes,
    names: Option<&NameMaps>,
) -> FileEntry {
    // OpenSSH/dropbear 在 readdir 里一定带 mode 位；真的没带（某些代理型设备）就只能算 Other，
    // 此时面板不给「进入」，比猜错强。
    let kind = match attrs.permissions {
        Some(_) => match attrs.file_type() {
            russh_sftp::protocol::FileType::Dir => FileKind::Dir,
            russh_sftp::protocol::FileType::File => FileKind::File,
            russh_sftp::protocol::FileType::Symlink => FileKind::Symlink,
            russh_sftp::protocol::FileType::Other => FileKind::Other,
        },
        None => FileKind::Other,
    };
    FileEntry {
        name,
        path: full_path,
        kind,
        size: attrs.size.unwrap_or(0),
        mtime_ms: attrs.mtime.map(|secs| u64::from(secs) * 1000),
        mode: attrs.permissions.map(|perm| perm & 0o7777),
        uid: attrs.uid,
        gid: attrs.gid,
        // 优先级：服务器直接给的名字 → /etc 里查到的 → 留空（前端回落数字）
        owner: attrs
            .user
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| attrs.uid.and_then(|uid| names?.users.get(&uid).cloned())),
        group: attrs
            .group
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| attrs.gid.and_then(|gid| names?.groups.get(&gid).cloned())),
    }
}

/// 读远端的一个小文本文件。失败（不存在、无权限、超时）一律返回 `None`：
/// 名字解析是锦上添花，不能让它把列目录拖失败。
async fn read_name_file(session: &SftpSession, path: &str) -> Option<String> {
    let mut file = session
        .open(path.to_string())
        .await
        .ok()?
        .take(NAME_FILE_CAP);
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).await.ok()?;
    // 用户名不是 UTF-8 的服务器极少；有损转换总比整块丢掉好
    Some(String::from_utf8_lossy(&buf).into_owned())
}

async fn load_names(session: &SftpSession) -> Option<Arc<NameMaps>> {
    match tokio::time::timeout(NAME_LOAD_TIMEOUT, load_names_inner(session)).await {
        Ok(Some(maps)) => Some(Arc::new(maps)),
        Ok(None) => None,
        Err(_) => {
            tracing::debug!("/etc/passwd 读取超时，用户/组回落到数字");
            None
        }
    }
}

async fn load_names_inner(session: &SftpSession) -> Option<NameMaps> {
    // passwd 是主表：读不到它基本等于「这台服务器没有 POSIX 用户库」（Windows OpenSSH），
    // 连 /etc/group 也不用再试了。
    let passwd = read_name_file(session, "/etc/passwd").await?;
    let mut maps = NameMaps {
        users: parse_passwd(&passwd),
        groups: HashMap::new(),
    };
    if let Some(group) = read_name_file(session, "/etc/group").await {
        maps.groups = parse_group(&group);
    }
    if maps.users.is_empty() && maps.groups.is_empty() {
        return None;
    }
    Some(maps)
}

/// `/etc/passwd`：`name:passwd:uid:gid:...`，只取名字和 uid。
fn parse_passwd(text: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let Some(name) = fields.next().filter(|name| !name.is_empty()) else {
            continue;
        };
        // 跳过密码占位
        if fields.next().is_none() {
            continue;
        }
        let Some(uid) = fields.next().and_then(|raw| raw.parse::<u32>().ok()) else {
            continue;
        };
        map.insert(uid, name.to_string());
    }
    map
}

/// `/etc/group`：`name:passwd:gid:members`，只取名字和 gid。
fn parse_group(text: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let Some(name) = fields.next().filter(|name| !name.is_empty()) else {
            continue;
        };
        if fields.next().is_none() {
            continue;
        }
        let Some(gid) = fields.next().and_then(|raw| raw.parse::<u32>().ok()) else {
            continue;
        };
        map.insert(gid, name.to_string());
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attrs(permissions: Option<u32>, size: Option<u64>, mtime: Option<u32>) -> FileAttributes {
        FileAttributes {
            size,
            uid: Some(0),
            user: None,
            gid: Some(0),
            group: None,
            permissions,
            atime: mtime,
            mtime,
        }
    }

    fn entry(name: &str, kind: FileKind) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: format!("/{name}"),
            kind,
            size: 0,
            mtime_ms: None,
            mode: None,
            uid: None,
            gid: None,
            owner: None,
            group: None,
        }
    }

    #[test]
    fn mode_bits_map_to_the_four_kinds() {
        // 0o040000 DIR、0o010000 REG、0o012000 LNK，其余算 Other
        let dir = to_entry(
            "logs".into(),
            "/logs".into(),
            &attrs(Some(0o040755), Some(4096), None),
            None,
        );
        assert_eq!(dir.kind, FileKind::Dir);
        assert_eq!(dir.mode, Some(0o755), "setuid 之外的模式位不该进 UI 字段");

        let file = to_entry(
            "a.bin".into(),
            "/a.bin".into(),
            &attrs(Some(0o0100644), Some(7), None),
            None,
        );
        assert_eq!(file.kind, FileKind::File);
        assert_eq!(file.mode, Some(0o644));

        let link = to_entry(
            "current".into(),
            "/current".into(),
            &attrs(Some(0o0120777), Some(11), None),
            None,
        );
        assert_eq!(link.kind, FileKind::Symlink);

        let fifo = to_entry(
            "x".into(),
            "/x".into(),
            &attrs(Some(0o0010666), Some(0), None),
            None,
        );
        assert_eq!(fifo.kind, FileKind::Other);
    }

    #[test]
    fn missing_attributes_stay_missing() {
        let e = to_entry(
            "mystery".into(),
            "/mystery".into(),
            &attrs(None, None, None),
            None,
        );
        assert_eq!(e.kind, FileKind::Other, "没给 mode 就不能假装它是文件");
        assert_eq!(e.mode, None);
        assert_eq!(e.mtime_ms, None, "缺 mtime 绝不能变成 1970");
        assert_eq!(e.size, 0);
    }

    #[test]
    fn mtime_seconds_become_milliseconds() {
        let e = to_entry(
            "a".into(),
            "/a".into(),
            &attrs(Some(0o0100644), Some(1), Some(1_700_000_000)),
            None,
        );
        assert_eq!(e.mtime_ms, Some(1_700_000_000_000));
    }

    #[test]
    fn empty_owner_strings_are_treated_as_absent() {
        let mut a = attrs(Some(0o0100644), Some(1), None);
        a.user = Some(String::new());
        a.group = Some("deploy".into());
        let e = to_entry("a".into(), "/a".into(), &a, None);
        assert_eq!(e.owner, None, "空串会让表格显示一个空白列");
        assert_eq!(e.group.as_deref(), Some("deploy"));
    }

    #[test]
    fn passwd_and_group_lines_map_ids_to_names() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\n\
                      # 注释行要跳过\n\
                      deploy:x:1001:1001::/home/deploy:/bin/sh\n\
                      坏行没有uid\n\
                      :x:5:5::/:/bin/sh\n";
        let users = parse_passwd(passwd);
        assert_eq!(users.get(&0).map(String::as_str), Some("root"));
        assert_eq!(users.get(&1001).map(String::as_str), Some("deploy"));
        assert_eq!(users.len(), 2, "缺字段和空名字都不能进表");

        let group = "root:x:0:\n\
                     developers:x:1001:deploy,alice\n";
        let groups = parse_group(group);
        assert_eq!(groups.get(&0).map(String::as_str), Some("root"));
        assert_eq!(groups.get(&1001).map(String::as_str), Some("developers"));
    }

    #[test]
    fn server_supplied_names_win_over_the_local_maps() {
        let mut maps = NameMaps::default();
        maps.users.insert(1001, "from_passwd".into());
        maps.groups.insert(1001, "from_group".into());

        let mut a = attrs(Some(0o0100644), Some(1), None);
        a.uid = Some(1001);
        a.gid = Some(1001);
        a.user = Some("server_says".into());
        let e = to_entry("a".into(), "/a".into(), &a, Some(&maps));
        assert_eq!(e.owner.as_deref(), Some("server_says"));
        assert_eq!(e.group.as_deref(), Some("from_group"));

        a.user = None;
        let e = to_entry("a".into(), "/a".into(), &a, Some(&maps));
        assert_eq!(e.owner.as_deref(), Some("from_passwd"));
    }

    #[test]
    fn unresolved_ids_stay_numeric_for_the_ui() {
        let a = attrs(Some(0o0100644), Some(1), None);
        let e = to_entry("a".into(), "/a".into(), &a, None);
        assert_eq!(e.uid, Some(0));
        assert_eq!(e.owner, None, "解析不出来时留空，由前端显示 uid 数字");
    }

    #[test]
    fn directories_sort_first_then_case_insensitively() {
        let mut entries = vec![
            entry("zeta.log", FileKind::File),
            entry("Bin", FileKind::Dir),
            entry("apple", FileKind::File),
            entry("app", FileKind::Dir),
        ];
        sort_entries(&mut entries);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["app", "Bin", "apple", "zeta.log"]);
    }

    #[test]
    fn case_only_difference_is_still_stable() {
        let mut entries = vec![entry("LOG", FileKind::File), entry("log", FileKind::File)];
        sort_entries(&mut entries);
        assert_eq!(
            entries[0].name, "LOG",
            "大小写不敏感比较后必须再比一次原名，否则刷新会换序"
        );
    }

    #[test]
    fn symlinks_group_between_dirs_and_files() {
        let mut entries = vec![
            entry("readme", FileKind::File),
            entry("latest", FileKind::Symlink),
            entry("conf", FileKind::Dir),
            entry("core", FileKind::Other),
        ];
        sort_entries(&mut entries);
        let kinds: Vec<FileKind> = entries.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            [
                FileKind::Dir,
                FileKind::Symlink,
                FileKind::File,
                FileKind::Other
            ]
        );
    }
}
