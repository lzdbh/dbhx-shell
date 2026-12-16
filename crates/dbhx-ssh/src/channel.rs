//! 通道：shell / exec / subsystem 的建、确认、收发。
//!
//! russh 在这里有个**反直觉的坑**：`request_pty` / `request_shell` / `exec` /
//! `request_subsystem` 只要消息发得出去就返回 `Ok(())`，服务器稍后拒绝也不会
//! 让这个返回值变红。所以每个 `want_reply: true` 的请求之后都必须自己
//! `wait()` 到 `ChannelMsg::Success`，否则拿到的是一个「看起来成功了」的死通道。
//!
//! 读写半区刻意拆开（`split`），这样终端层可以把读循环放进独立任务，
//! 写路径不再碰任何共享锁——键盘回显对延迟敏感，值得这个复杂度。

use std::collections::VecDeque;
use std::sync::Arc;

use dbhx_model::PtySize;
use russh::client::Msg;
use russh::{Channel, ChannelReadHalf, ChannelWriteHalf};
use russh::{ChannelId, ChannelMsg};
use tokio::time::{timeout, Duration};

use crate::error::SshError;

/// 等一个通道请求的 `Success` 的预算。10 秒比整个握手超时短，因为走到这一步
/// 链路已经通了，卡住的只会是服务器策略。
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub type WireChannel = Channel<Msg>;

/// 拆开的通道。字段公开是有意的：终端层需要把两半分别 move 进不同任务。
pub struct SplitChannel {
    pub id: ChannelId,
    pub read: ChannelReadHalf,
    pub write: ChannelWriteHalf<Msg>,
    /// 等到 `Success` 之前就已经到达的输出，按到达顺序排在这里。
    ///
    /// 见 [`confirm`]：登录横幅这类字节只在登录那一瞬间写进 pty，服务器不会重发，
    /// 「等确认」这一步必须把它们交还给读端，而不是记条日志就丢掉。
    pub early: VecDeque<Chunk>,
}

impl SplitChannel {
    pub(crate) fn with_early(channel: WireChannel, early: Vec<Chunk>) -> Self {
        let id = channel.id();
        let (read, write) = channel.split();
        Self {
            id,
            read,
            write,
            early: VecDeque::from(early),
        }
    }

    pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
        self.write.data_bytes(bytes.to_vec()).await?;
        Ok(())
    }

    /// 终端尺寸变化。russh 的方法名是 `window_change`（不是 `window_changed`）；
    /// 像素宽高传 0 合法，多数服务器只看行列。
    pub async fn resize(&self, pty: &PtySize) -> Result<(), SshError> {
        self.write
            .window_change(u32::from(pty.cols), u32::from(pty.rows), 0, 0)
            .await?;
        Ok(())
    }

    pub async fn send_signal(&self, sig: russh::Sig) -> Result<(), SshError> {
        self.write.signal(sig).await?;
        Ok(())
    }

    /// 发 EOF（告诉远端 stdin 结束），不关闭通道。
    pub async fn close_write(&self) -> Result<(), SshError> {
        self.write.eof().await?;
        Ok(())
    }

    pub async fn close(&self) -> Result<(), SshError> {
        self.write.close().await?;
        Ok(())
    }
}

/// 通道消息 ⇒ 终端层关心的 `Chunk`。[`confirm`] 与 `ShellReader` 共用这一份映射，
/// 避免两处对「哪些消息算数据」有不同答案。
///
/// 返回 `Option`：`None` 是「通道到此为止」的信号，所以 `Eof`/`Close` 只能在这里一次用完，
/// 调用方拿到 `None` 之后不该再期待任何东西。
fn chunk_of(id: ChannelId, msg: ChannelMsg) -> Option<Chunk> {
    match msg {
        ChannelMsg::Data { data } => Some(Chunk::Stdout(data.to_vec())),
        ChannelMsg::ExtendedData { ext, data } => Some(if ext == 1 {
            Chunk::Stderr(data.to_vec())
        } else {
            Chunk::Other {
                ext,
                data: data.to_vec(),
            }
        }),
        ChannelMsg::Eof | ChannelMsg::Close => None,
        ChannelMsg::WindowAdjusted { new_size } => Some(Chunk::WindowAdjusted { bytes: new_size }),
        ChannelMsg::ExitStatus { exit_status } => Some(Chunk::ExitStatus(exit_status)),
        ChannelMsg::ExitSignal { signal_name, .. } => {
            Some(Chunk::ExitSignal(format!("{signal_name:?}")))
        }
        other => {
            // 终端通道不该收到 Success/Open/XonXoff 之类；记下来但不吞掉字节流
            tracing::debug!(channel = %id, ?other, "忽略未预期的通道消息");
            Some(Chunk::Control(other))
        }
    }
}

#[derive(Debug)]
pub enum Chunk {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    /// sshd 极少用非 1 的 extended code；留着，但不当错误丢数据
    Other {
        ext: u32,
        data: Vec<u8>,
    },
    WindowAdjusted {
        bytes: u32,
    },
    ExitStatus(u32),
    ExitSignal(String),
    /// 未预期但无害的消息，交给调用方决定；不静默丢弃
    Control(ChannelMsg),
}

/// 一条已确认（pty + shell 都收到 Success）的交互通道。
///
/// 本身没有方法：它唯一的作用是把自己拆成读写两半（`into_split`）。
/// 之所以不给它 `write`/`read` 方法，是因为终端必须**同时**读和写，
/// 而一个所有者的 `select!` 里读分支要 `&mut`、写分支要 `&`，借用检查一定会拦住。
pub struct Shell(pub SplitChannel);

impl Shell {
    /// 拆成可共享的写端与独占的读端。
    ///
    /// `ChannelWriteHalf` 不是 `Clone`（`ChannelReadHalf` 也不是），所以写端套一层 `Arc`；
    /// 读端保持独占——它的 `wait` 要 `&mut self`，而且一个字节流不该有两个读者。
    pub fn into_split(self) -> (ShellWriter, ShellReader) {
        let Shell(SplitChannel {
            id,
            read,
            write,
            early,
        }) = self;
        (
            ShellWriter {
                inner: Arc::new(write),
            },
            ShellReader {
                id,
                inner: read,
                early,
            },
        )
    }
}

/// 终端输入侧：键盘字节、尺寸变化、关闭。可以多处共享。
#[derive(Clone)]
pub struct ShellWriter {
    inner: Arc<ChannelWriteHalf<Msg>>,
}

impl ShellWriter {
    pub fn id(&self) -> ChannelId {
        self.inner.id()
    }

    pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
        self.inner.data_bytes(bytes.to_vec()).await?;
        Ok(())
    }

    pub async fn resize(&self, pty: &PtySize) -> Result<(), SshError> {
        self.inner
            .window_change(u32::from(pty.cols), u32::from(pty.rows), 0, 0)
            .await
            .map_err(Into::into)
    }

    pub async fn send_signal(&self, sig: russh::Sig) -> Result<(), SshError> {
        self.inner.signal(sig).await.map_err(Into::into)
    }

    /// 告诉远端 stdin 结束，不关闭通道。
    pub async fn close_write(&self) -> Result<(), SshError> {
        self.inner.eof().await.map_err(Into::into)
    }

    pub async fn close(&self) -> Result<(), SshError> {
        self.inner.close().await.map_err(Into::into)
    }
}

/// 终端输出侧。独占，由会话层的读循环持有。
pub struct ShellReader {
    id: ChannelId,
    inner: ChannelReadHalf,
    early: VecDeque<Chunk>,
}

impl ShellReader {
    pub fn id(&self) -> ChannelId {
        self.id
    }

    /// 下一条通道消息。`None` 表示通道结束（EOF、close 或对端断开）。
    ///
    /// `early` 排在通道前面：那些是在等 `Success` 期间到达的输出，
    /// 它们只出现过一次，晚看一眼就等于永远看不到。
    pub async fn next_chunk(&mut self) -> Option<Chunk> {
        if let Some(chunk) = self.early.pop_front() {
            return Some(chunk);
        }
        chunk_of(self.id, self.inner.wait().await?)
    }
}

/// 一条已确认的 `exec` 通道。
pub struct Exec(pub SplitChannel);

impl Exec {
    pub async fn write(&self, bytes: &[u8]) -> Result<(), SshError> {
        self.0.write(bytes).await
    }

    pub async fn close(&self) -> Result<(), SshError> {
        self.0.close().await
    }

    /// 收完整输出。命令没有交互，直接读到通道结束。
    pub async fn run_to_end(mut self) -> Result<ExecOutput, SshError> {
        let mut out = ExecOutput::default();
        // 先吃掉等 Success 期间到达的那几块，否则短命令的输出会整个消失
        while let Some(chunk) = self.0.early.pop_front() {
            out.absorb(chunk);
        }
        while let Some(msg) = self.0.read.wait().await {
            match msg {
                ChannelMsg::Data { data } => out.stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { ext: 1, data } => out.stderr.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, .. } => out.stdout.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => out.exit_status = Some(exit_status),
                ChannelMsg::ExitSignal { signal_name, .. } => {
                    out.exit_signal = Some(format!("{signal_name:?}"))
                }
                ChannelMsg::OpenFailure(f) => {
                    return Err(SshError::Russh(russh::Error::ChannelOpenFailure(f)))
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(out)
    }

    /// 有界收集：最多 `max_bytes`（stdout/stderr 各自计）与 `limit` 时间。
    ///
    /// 给自动调用方（MCP 等）用：普通 `run_to_end` 无上限，恶意或失控的输出能打爆内存，
    /// 卡住的命令也永远不返回。到上限或超时后主动关通道并如实报告 `truncated` / `timed_out`。
    pub async fn run_bounded(
        mut self,
        max_bytes: usize,
        limit: Duration,
    ) -> Result<ExecOutcome, SshError> {
        let mut out = ExecOutput::default();
        let mut truncated = false;
        let mut timed_out = false;
        let deadline = tokio::time::Instant::now() + limit;
        while let Some(chunk) = self.0.early.pop_front() {
            if absorb_capped(&mut out, chunk, max_bytes) {
                truncated = true;
                break;
            }
        }
        if !truncated {
            loop {
                let msg = match tokio::time::timeout_at(deadline, self.0.read.wait()).await {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(_) => {
                        timed_out = true;
                        break;
                    }
                };
                match msg {
                    ChannelMsg::Data { data } => {
                        if append_capped(&mut out.stdout, &data, max_bytes) {
                            truncated = true;
                            break;
                        }
                    }
                    ChannelMsg::ExtendedData { ext: 1, data } => {
                        if append_capped(&mut out.stderr, &data, max_bytes) {
                            truncated = true;
                            break;
                        }
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        if append_capped(&mut out.stdout, &data, max_bytes) {
                            truncated = true;
                            break;
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status } => out.exit_status = Some(exit_status),
                    ChannelMsg::ExitSignal { signal_name, .. } => {
                        out.exit_signal = Some(format!("{signal_name:?}"))
                    }
                    ChannelMsg::OpenFailure(f) => {
                        return Err(SshError::Russh(russh::Error::ChannelOpenFailure(f)))
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => {}
                }
            }
        }
        if truncated || timed_out {
            let _ = self.0.close().await;
        }
        Ok(ExecOutcome {
            output: out,
            timed_out,
            truncated,
        })
    }

    /// 提权 exec 的有界收集：找到 `marker` 前收到的字节都当作 sudo/远端喊话（最多留 64KB），
    /// 标记之后才是命令输出。超时/截断语义与 [`run_bounded`](Self::run_bounded) 一致。
    ///
    /// 口令与 EOF 由调用方在调用本方法前写入通道；标记永远不该出现在命令输出之前，
    /// 如果通道在标记出现前关闭，`ready=false`，调用方用 `pre_marker` 翻译失败原因。
    pub async fn run_sudo_bounded(
        mut self,
        marker: &[u8],
        max_bytes: usize,
        limit: Duration,
    ) -> Result<ElevatedExecOutcome, SshError> {
        let deadline = tokio::time::Instant::now() + limit;
        let mut out = ExecOutput::default();
        let mut pre_stdout: Vec<u8> = Vec::new();
        let mut pre_stderr: Vec<u8> = Vec::new();
        let mut ready = false;
        let mut timed_out = false;
        let mut truncated = false;

        while let Some(chunk) = self.0.early.pop_front() {
            let stop = match chunk {
                Chunk::Stdout(bytes) => feed_sudo_stdout(
                    &bytes,
                    marker,
                    &mut pre_stdout,
                    &mut out,
                    &mut ready,
                    max_bytes,
                    &mut truncated,
                ),
                Chunk::Stderr(bytes) => feed_sudo_stderr(
                    &bytes,
                    &mut pre_stderr,
                    &mut out,
                    ready,
                    max_bytes,
                    &mut truncated,
                ),
                Chunk::Other { data, .. } => feed_sudo_stdout(
                    &data,
                    marker,
                    &mut pre_stdout,
                    &mut out,
                    &mut ready,
                    max_bytes,
                    &mut truncated,
                ),
                Chunk::ExitStatus(code) => {
                    out.exit_status = Some(code);
                    false
                }
                Chunk::ExitSignal(signal) => {
                    out.exit_signal = Some(signal);
                    false
                }
                Chunk::WindowAdjusted { .. } | Chunk::Control(_) => false,
            };
            if stop {
                break;
            }
        }

        if !truncated {
            loop {
                let msg = match tokio::time::timeout_at(deadline, self.0.read.wait()).await {
                    Ok(Some(msg)) => msg,
                    Ok(None) => break,
                    Err(_) => {
                        timed_out = true;
                        break;
                    }
                };
                let stop = match msg {
                    ChannelMsg::Data { data } => feed_sudo_stdout(
                        &data,
                        marker,
                        &mut pre_stdout,
                        &mut out,
                        &mut ready,
                        max_bytes,
                        &mut truncated,
                    ),
                    ChannelMsg::ExtendedData { ext: 1, data } => feed_sudo_stderr(
                        &data,
                        &mut pre_stderr,
                        &mut out,
                        ready,
                        max_bytes,
                        &mut truncated,
                    ),
                    ChannelMsg::ExtendedData { data, .. } => feed_sudo_stdout(
                        &data,
                        marker,
                        &mut pre_stdout,
                        &mut out,
                        &mut ready,
                        max_bytes,
                        &mut truncated,
                    ),
                    ChannelMsg::ExitStatus { exit_status } => {
                        out.exit_status = Some(exit_status);
                        false
                    }
                    ChannelMsg::ExitSignal { signal_name, .. } => {
                        out.exit_signal = Some(format!("{signal_name:?}"));
                        false
                    }
                    ChannelMsg::OpenFailure(f) => {
                        return Err(SshError::Russh(russh::Error::ChannelOpenFailure(f)))
                    }
                    ChannelMsg::Eof | ChannelMsg::Close => break,
                    _ => false,
                };
                if stop {
                    break;
                }
            }
        }
        if truncated || timed_out {
            let _ = self.0.close().await;
        }
        let mut pre_marker = String::from_utf8_lossy(&pre_stdout).into_owned();
        let err_text = String::from_utf8_lossy(&pre_stderr);
        if !err_text.trim().is_empty() {
            if !pre_marker.trim().is_empty() {
                pre_marker.push('\n');
            }
            pre_marker.push_str(&err_text);
        }
        Ok(ElevatedExecOutcome {
            output: out,
            timed_out,
            truncated,
            ready,
            pre_marker,
        })
    }
}

/// 提权 exec 的有界收集结果。
pub struct ElevatedExecOutcome {
    /// 标记之后收到的命令输出
    pub output: ExecOutput,
    pub timed_out: bool,
    pub truncated: bool,
    /// 是否见到了提权就绪标记
    pub ready: bool,
    /// 标记之前收到的文本（sudo 报错等），最多 64KB
    pub pre_marker: String,
}

fn find_line_marker(heard: &[u8], marker: &[u8]) -> Option<usize> {
    if marker.is_empty() || heard.len() < marker.len() {
        return None;
    }
    heard
        .windows(marker.len())
        .enumerate()
        .find(|(i, w)| **w == *marker && (*i == 0 || heard[*i - 1] == b'\n'))
        .map(|(i, _)| i)
}

/// 提权 exec 的 stdout 分片：标记前累积并查找行首标记，找到后把标记之后的字节记为输出。
fn feed_sudo_stdout(
    bytes: &[u8],
    marker: &[u8],
    pre_stdout: &mut Vec<u8>,
    out: &mut ExecOutput,
    ready: &mut bool,
    max: usize,
    truncated: &mut bool,
) -> bool {
    const PRE_CAP: usize = 64 * 1024;
    if *ready {
        if append_capped(&mut out.stdout, bytes, max) {
            *truncated = true;
            return true;
        }
        return false;
    }
    if pre_stdout.len() < PRE_CAP {
        let take = (PRE_CAP - pre_stdout.len()).min(bytes.len());
        pre_stdout.extend_from_slice(&bytes[..take]);
    }
    if let Some(pos) = find_line_marker(pre_stdout, marker) {
        let mut rest = pos + marker.len();
        if rest < pre_stdout.len() && pre_stdout[rest] == b'\r' {
            rest += 1;
        }
        if rest < pre_stdout.len() && pre_stdout[rest] == b'\n' {
            rest += 1;
        }
        let tail = pre_stdout[rest..].to_vec();
        pre_stdout.clear();
        *ready = true;
        if append_capped(&mut out.stdout, &tail, max) {
            *truncated = true;
            return true;
        }
    }
    false
}

fn feed_sudo_stderr(
    bytes: &[u8],
    pre_stderr: &mut Vec<u8>,
    out: &mut ExecOutput,
    ready: bool,
    max: usize,
    truncated: &mut bool,
) -> bool {
    const PRE_CAP: usize = 64 * 1024;
    if ready {
        if append_capped(&mut out.stderr, bytes, max) {
            *truncated = true;
            return true;
        }
        return false;
    }
    if pre_stderr.len() < PRE_CAP {
        let take = (PRE_CAP - pre_stderr.len()).min(bytes.len());
        pre_stderr.extend_from_slice(&bytes[..take]);
    }
    false
}

/// 把字节追加进目标，超过上限就截断，返回是否发生截断。
fn append_capped(dst: &mut Vec<u8>, bytes: &[u8], max: usize) -> bool {
    let remain = max.saturating_sub(dst.len());
    if bytes.len() > remain {
        dst.extend_from_slice(&bytes[..remain]);
        true
    } else {
        dst.extend_from_slice(bytes);
        false
    }
}

fn absorb_capped(out: &mut ExecOutput, chunk: Chunk, max: usize) -> bool {
    match chunk {
        Chunk::Stdout(bytes) => append_capped(&mut out.stdout, &bytes, max),
        Chunk::Stderr(bytes) => append_capped(&mut out.stderr, &bytes, max),
        Chunk::Other { data, .. } => append_capped(&mut out.stdout, &data, max),
        Chunk::ExitStatus(code) => {
            out.exit_status = Some(code);
            false
        }
        Chunk::ExitSignal(signal) => {
            out.exit_signal = Some(signal);
            false
        }
        Chunk::WindowAdjusted { .. } | Chunk::Control(_) => false,
    }
}

/// 有界收集的结果：输出 + 为什么提前停下。
pub struct ExecOutcome {
    pub output: ExecOutput,
    pub timed_out: bool,
    pub truncated: bool,
}

#[derive(Debug, Default)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// `None` = 服务器没回 exit-status（通常是通道被直接关掉）
    pub exit_status: Option<u32>,
    /// 被信号杀死时才有；与 `exit_status` 互斥
    pub exit_signal: Option<String>,
}

impl ExecOutput {
    /// 把一条已经解析过的消息并进来。`early` 走这条路，避免两处各写一份映射。
    fn absorb(&mut self, chunk: Chunk) {
        match chunk {
            Chunk::Stdout(bytes) => self.stdout.extend_from_slice(&bytes),
            Chunk::Stderr(bytes) => self.stderr.extend_from_slice(&bytes),
            Chunk::Other { data, .. } => self.stdout.extend_from_slice(&data),
            Chunk::ExitStatus(code) => self.exit_status = Some(code),
            Chunk::ExitSignal(signal) => self.exit_signal = Some(signal),
            Chunk::WindowAdjusted { .. } | Chunk::Control(_) => {}
        }
    }

    pub fn success(&self) -> bool {
        self.exit_status == Some(0) && self.exit_signal.is_none()
    }

    pub fn stdout_utf8(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

/// 等 `Success`，并带回在 `Success` 之前就已经到达的输出。
///
/// 必须**循环**而不是只看一条消息：sshd 常在 `want_reply` 的 `Success` 之前先把
/// `WINDOW_ADJUST`（它上调我们的发送窗口，属纯流控、不携带字节）塞进队列。
/// 若像最初那样「收到非 Success 就判定被拒」，就会把正常开着的 shell 误杀——
/// 症状是会话刚建立就 self-teardown、前端显示「连接已关闭」。
/// 因此这里对不携带数据的流控消息（[`ChannelMsg::WindowAdjusted`] 等）继续等，
/// 只有明确的拒绝/关闭/超时才收手；宁可让 [`REQUEST_TIMEOUT`] 兜底，
/// 也不主动掐断一条活的通道。
///
/// 返回值不是装饰：`shell` 请求的 `Success` 和数据之间**没有顺序保证**。sshd 发完
/// 确认就 fork 子进程，而子进程往 pty 里写登录横幅（`Welcome to Ubuntu …`）与父进程
/// 发 `Success` 是两条并行的路，谁先到取决于那一瞬间的调度。早先这里把抢在前面的
/// `Data` 记条日志就扔掉，结果是真机上横幅时有时无——那段字节服务器只在登录那一刻
/// 发一次，丢了就永远补不回来。所以带字节的消息一律交还调用方，由读端第一个消费。
pub(crate) async fn confirm(
    channel: &mut WireChannel,
    request: &'static str,
) -> Result<Vec<Chunk>, SshError> {
    let mut early = Vec::new();
    loop {
        match timeout(REQUEST_TIMEOUT, channel.wait()).await {
            Err(_elapsed) => return Err(SshError::Timeout),
            Ok(None) => return Err(SshError::Closed),
            Ok(Some(ChannelMsg::Success)) => return Ok(early),
            Ok(Some(ChannelMsg::Failure)) | Ok(Some(ChannelMsg::Close)) => {
                return Err(SshError::refused(request))
            }
            Ok(Some(ChannelMsg::OpenFailure(f))) => {
                return Err(SshError::Russh(russh::Error::ChannelOpenFailure(f)))
            }
            // 不携带字节的流控消息：跳过，继续等真正的 Success
            Ok(Some(other @ (ChannelMsg::WindowAdjusted { .. } | ChannelMsg::XonXoff { .. }))) => {
                tracing::debug!(?other, request, "通道确认前收到流控消息，继续等待 Success");
            }
            // 其余消息（Data / ExtendedData 为主）：先按数据收下，再回去等 Success。
            // `None` 只代表 EOF/Close，这两种上面已经判过，这里不会丢字节。
            Ok(Some(other)) => {
                tracing::debug!(
                    ?other,
                    request,
                    "等待通道确认时收到消息，暂存后继续等待 Success"
                );
                early.extend(chunk_of(channel.id(), other));
            }
        }
    }
}
