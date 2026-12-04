mod bash_result;
mod constants;
mod cwd;

mod stream;

#[cfg(test)]
mod tests;
use self::constants::CWD_MARKER;
use self::constants::MAX_CAPTURE_BYTES;
use self::constants::READER_DRAIN_TIMEOUT_MS;
use crate::domain::shell_safety::{check_command_safety, check_shell_injection};
use crate::domain::types::bash::{BashInput, BashResult};
use crate::domain::{ToolExecutionContext, TypedTool, TypedToolResult};
use async_trait::async_trait;
use bash_result::{exit_status_description, preview};
use cwd::split_stdout_and_cwd;

use super::process_cleanup::terminate_process_tree;

use crate::domain::shell_safety::is_readonly_command;
use serde_json::Value;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::time::{Duration, Instant};
use tokio::process::Command;

use project::WorkspaceControl;
use std::sync::Arc;

type ReaderTask = tokio::task::JoinHandle<stream::CapturedOutput>;

/// 进程树被终止后管道写端关闭，reader 读到 EOF 自然返回——已读内容保留。
/// 带保护超时兜底：后台进程持有管道写端等极端场景下放弃等待并丢弃输出，
/// 避免取消路径挂死。
async fn drain_reader_tasks(
    stdout_handle: ReaderTask,
    stderr_handle: ReaderTask,
) -> (stream::CapturedOutput, stream::CapturedOutput) {
    let stdout_abort = stdout_handle.abort_handle();
    let stderr_abort = stderr_handle.abort_handle();
    match tokio::time::timeout(Duration::from_millis(READER_DRAIN_TIMEOUT_MS), async {
        let stdout = stdout_handle.await.unwrap_or_default();
        let stderr = stderr_handle.await.unwrap_or_default();
        (stdout, stderr)
    })
    .await
    {
        Ok(pair) => pair,
        Err(_elapsed) => {
            log::warn!(
                target: crate::LOG_TARGET,
                "bash reader drain timed out after {READER_DRAIN_TIMEOUT_MS}ms; partial pipe output dropped"
            );
            stdout_abort.abort();
            stderr_abort.abort();
            (
                stream::CapturedOutput::default(),
                stream::CapturedOutput::default(),
            )
        }
    }
}

/// 取消 / 超时时保留已读输出的结果文本：有输出则正文 + 末尾标注，无输出则纯提示。
fn partial_output_text(
    stdout: &str,
    stderr: &str,
    tail_marker: &str,
    no_output_text: &str,
) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !stdout.is_empty() {
        parts.push(stdout.strip_suffix('\n').unwrap_or(stdout));
    }
    if !stderr.is_empty() {
        parts.push(stderr.strip_suffix('\n').unwrap_or(stderr));
    }
    if parts.is_empty() {
        no_output_text.to_string()
    } else {
        format!("{}\n{tail_marker}", parts.join("\n"))
    }
}

/// 输出被源头窗口/硬顶裁剪时追加可见说明（**NEVER** 静默截断）。
///
/// - 直绑日志（#1890）：前台文本只回放日志尾部窗口，文件是全量真相，必须给出路径；
/// - 管道捕获：命中 [`MAX_CAPTURE_BYTES`] 时说明上限与规避方式。
fn append_capture_notice(
    text: String,
    capture_capped: bool,
    direct_log_path: &Option<std::path::PathBuf>,
) -> String {
    match capture_notice(capture_capped, direct_log_path) {
        Some(notice) => format!("{text}\n{notice}"),
        None => text,
    }
}

fn capture_notice(
    capture_capped: bool,
    direct_log_path: &Option<std::path::PathBuf>,
) -> Option<String> {
    let window = u64::try_from(MAX_CAPTURE_BYTES).unwrap_or(u64::MAX);
    if let Some(path) = direct_log_path {
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        if size > window {
            return Some(format!(
                "[output window] only the last {window} bytes of {size} are shown; full log file: {} (complete and not truncated — read that file directly)",
                path.display()
            ));
        }
        return None;
    }
    capture_capped.then(|| {
        format!(
            "[output truncated at {} MB by the aemeath capture limit — redirect to a file to keep the full output]",
            MAX_CAPTURE_BYTES / (1024 * 1024)
        )
    })
}

pub struct BashTool {
    pub control: Arc<dyn WorkspaceControl>,
}

#[async_trait]
impl TypedTool for BashTool {
    type Output = BashResult;
    fn name(&self) -> &str {
        "Bash"
    }
    fn description(&self) -> &str {
        share::i18n::tools::filesystem::bash("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::filesystem::bash(lang))
    }
    fn input_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        BashInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        use crate::domain::types::ToolSchema;
        BashResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn is_concurrency_safe(&self) -> bool {
        false
    }

    /// 输出直绑（#1890）：子进程 stdout/stderr 重定向到 per-task 任务
    /// 日志文件（路径经 ToolExecutionContext 注入；未注入时保持 piped）。
    fn background_log_direct(&self) -> bool {
        true
    }

    fn cancellation(&self) -> crate::domain::published_language::CancellationDeclaration {
        crate::domain::published_language::CancellationDeclaration::Cooperative
    }

    fn is_input_safe(&self, input: &Value) -> bool {
        input
            .get("command")
            .and_then(|v| v.as_str())
            .map(is_readonly_command)
            .unwrap_or(false)
    }

    async fn call(&self, input: Value, ctx: &ToolExecutionContext) -> TypedToolResult<BashResult> {
        let args: BashInput = match serde_json::from_value(input) {
            Ok(a) => a,
            Err(e) => return TypedToolResult::error(format!("invalid input: {e}")),
        };
        let command = args.command.as_str();
        if ctx.authorization().enforce_bash_safety {
            if let Some(reason) = check_command_safety(command) {
                return TypedToolResult::error(format!("Command blocked ({reason}): {command}\nUse the dedicated tool requested by the error message, or ask the user to execute it manually if this is intentional."));
            }
            if let Some(reason) = check_shell_injection(command) {
                return TypedToolResult::error(format!("Shell injection pattern blocked ({reason}): {command}\nUse separate Bash calls instead."));
            }
        }
        // Runtime 已按档位解析并下发；直接调用（单测）时回落到本工具默认档。
        // `timeout` 是框架级通用参数，执行前已被框架摘除，**NEVER** 读 `args.timeout`。
        let timeout_secs = ctx
            .scope()
            .effective_timeout_secs()
            .unwrap_or_else(|| self.get_timeout_secs(None, false));

        let path_base = ctx.workspace_read().current_path_base();
        log::debug!(
            target: crate::LOG_TARGET,
            "executing command: path_base={:?} timeout_secs={} command={:?}",
            path_base, timeout_secs, command
        );
        let script =
            format!("{command}\nstatus=$?\nprintf '\\n{CWD_MARKER}%s\\n' \"$PWD\"\nexit $status");
        let mut command_process = Command::new("bash");
        // #1890 输出直绑：ctx 注入任务日志路径时 stdout/stderr 都直接
        // 重定向该文件（同文件双 append handle，交错时间序即真实执行
        // 序；零跳字节、无捕获上限、OS 收尾）。stderr 分离语义退化为
        // 交错混排（前台结果 stderr 段为空；2>&1 用户重定向自然并入）。
        // 任一 handle 打开失败整体降级 piped 并 warn（可用性优先）。
        let (stdout_stdio, stderr_stdio, direct_bound) = match ctx.background_log_path() {
            Some(log_path) => {
                let open = || {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(log_path)
                };
                match (open(), open()) {
                    (Ok(stdout_file), Ok(stderr_file)) => (
                        std::process::Stdio::from(stdout_file),
                        std::process::Stdio::from(stderr_file),
                        true,
                    ),
                    (result_a, result_b) => {
                        let error = result_a.err().or_else(|| result_b.err());
                        log::warn!(
                            target: crate::LOG_TARGET,
                            "background log direct open failed, fallback to piped: path={log_path:?} error={error:?}"
                        );
                        (
                            std::process::Stdio::piped(),
                            std::process::Stdio::piped(),
                            false,
                        )
                    }
                }
            }
            None => (
                std::process::Stdio::piped(),
                std::process::Stdio::piped(),
                false,
            ),
        };
        // cwd-gone：不以「工作目录必须存在」为执行前提。绑定不存在的
        // current_dir 会让 spawn 直接 ENOENT，shell 无法启动、脚本内的 cd /
        // mkdir 也无法自救；此时不绑定工作目录（继承进程 cwd），让 shell 起
        // 来，由脚本自己决定 cd 到有效目录或恢复原目录。NEVER 自动创建目录。
        let cwd_missing = !path_base.is_dir();
        command_process
            .arg("-c")
            .arg(&script)
            .stdin(std::process::Stdio::null())
            .stdout(stdout_stdio)
            .stderr(stderr_stdio)
            .kill_on_drop(true);
        if !cwd_missing {
            command_process.current_dir(&path_base);
        }
        if let Err(error) = utils::configure_tokio_noninteractive(&mut command_process) {
            return TypedToolResult::error(format!("failed to isolate command process: {error}"));
        }
        let mut child = match command_process.spawn() {
            Ok(c) => c,
            Err(e) => {
                let message = utils::describe_cwd_gone_failure(&e, &path_base, "Bash 命令")
                    .unwrap_or_else(|| format!("failed to execute: {e}"));
                return TypedToolResult::error(message);
            }
        };
        // [DIAG] 记录耗时起点与子进程 PID，便于 #286 / 复现诊断
        let start = Instant::now();
        let child_pid = child.id();

        // Take stdout/stderr pipes before spawning readers
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        // #1890 直绑路径：直绑时 stdout_pipe 为 None（reader 空转），完成后
        // 从任务日志文件读尾部 MAX_CAPTURE_BYTES 作为前台结果文本（文件是
        // 全量真相，前台文本仅回放窗口）。
        let direct_log_path: Option<std::path::PathBuf> = ctx
            .background_log_path()
            .filter(|_| direct_bound)
            .map(std::path::Path::to_path_buf);

        let stdout_handle = tokio::spawn(stream::read_stdout(stdout_pipe, ctx.progress_sink()));
        let stderr_handle = tokio::spawn(stream::read_stderr(stderr_pipe));

        // Race: cancel signal vs timeout vs command completion
        let cancellation = ctx.cancellation();
        log::debug!(
            target: crate::LOG_TARGET,
            "bash cancellation boundary: command={:?} child_pid={:?} initial_cancelled={} timeout_secs={}",
            command,
            child_pid,
            cancellation.is_cancelled(),
            timeout_secs,
        );
        let wait_result: Result<std::process::ExitStatus, std::io::Error> = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                log::debug!(
                    target: crate::LOG_TARGET,
                    "bash observed cancellation: command={:?} pid={:?} path_base={:?} elapsed_ms={}",
                    command,
                    child_pid,
                    path_base,
                    start.elapsed().as_millis()
                );
                terminate_process_tree(&mut child).await;
                log::debug!(
                    target: crate::LOG_TARGET,
                    "bash cancellation cleanup completed: command={:?} pid={:?} path_base={:?} elapsed_ms={}",
                    command,
                    child_pid,
                    path_base,
                    start.elapsed().as_millis()
                );
                // 回收子进程拿到信号终止状态，并排干 reader 保留已读输出：
                // 取消前的部分输出对 LLM 判断进度有直接价值，不得丢弃。
                let status = child.wait().await.ok();
                let (stdout_bytes, stderr_bytes) =
                    drain_reader_tasks(stdout_handle, stderr_handle).await;
                let stdout =
                    split_stdout_and_cwd(&direct_or_pipe_stdout(&direct_log_path, &stdout_bytes.bytes).await)
                        .0;
                let stderr = String::from_utf8_lossy(&stderr_bytes.bytes);
                let result = partial_output_text(
                    &stdout,
                    &stderr,
                    "[Command cancelled by user — partial output above]",
                    "Command cancelled by user",
                );
                let result = append_capture_notice(
                    result,
                    stdout_bytes.capped || stderr_bytes.capped,
                    &direct_log_path,
                );
                let mut tool_result = TypedToolResult::error(result);
                tool_result.data = Some(BashResult {
                    stdout: stdout.to_string(),
                    stderr: stderr.to_string(),
                    exit_code: status
                        .and_then(|status| status.code())
                        .unwrap_or(-1),
                    #[cfg(unix)]
                    signal: status.as_ref().and_then(|status| status.signal()),
                    #[cfg(not(unix))]
                    signal: None,
                    path_base: None,
                });
                return tool_result;
            }
            result = tokio::time::timeout(
                Duration::from_secs(timeout_secs),
                child.wait(),
            ) => {
                match result {
                    Ok(inner) => inner,
                    // Timeout: kill the child immediately and drain the
                    // readers so the already-captured output survives — it is
                    // the primary evidence for diagnosing long-running
                    // commands. The drain has its own guard timeout for pipes
                    // that never reach EOF.
                    Err(_) => {
                        terminate_process_tree(&mut child).await;
                        let status = child.wait().await.ok();
                        let (stdout_bytes, stderr_bytes) =
                            drain_reader_tasks(stdout_handle, stderr_handle).await;
                        let stdout =
                            split_stdout_and_cwd(&direct_or_pipe_stdout(&direct_log_path, &stdout_bytes.bytes).await)
                                .0;
                        let stderr = String::from_utf8_lossy(&stderr_bytes.bytes);
                        let result = partial_output_text(
                            &stdout,
                            &stderr,
                            &format!(
                                "[Command timed out after {timeout_secs}s — partial output above]"
                            ),
                            &format!("command timed out after {timeout_secs}s"),
                        );
                        let result = append_capture_notice(
                            result,
                            stdout_bytes.capped || stderr_bytes.capped,
                            &direct_log_path,
                        );
                        let mut tool_result = TypedToolResult::error(result);
                        tool_result.data = Some(BashResult {
                            stdout: stdout.to_string(),
                            stderr: stderr.to_string(),
                            exit_code: status
                                .and_then(|status| status.code())
                                .unwrap_or(-1),
                            #[cfg(unix)]
                            signal: status.as_ref().and_then(|status| status.signal()),
                            #[cfg(not(unix))]
                            signal: None,
                            path_base: None,
                        });
                        return tool_result;
                    }
                }
            }
        };

        let stdout = stdout_handle.await.unwrap_or_default();
        let stderr = stderr_handle.await.unwrap_or_default();
        let capture_capped = stdout.capped || stderr.capped;

        match wait_result {
            Ok(status) => {
                let stdout = direct_or_pipe_stdout(&direct_log_path, &stdout.bytes).await;
                let (stdout, new_path_base) = split_stdout_and_cwd(&stdout);
                // `cd` 改变了 path_base 时通知 workspace 并记录新值，回传给 LLM（#414）。
                // 授权决议直贯：AllowAll 下 cd 出工作区时 path_base 跟随、workspace_root 不变。
                let cd_path_base: Option<std::path::PathBuf> = new_path_base.clone();
                if let Some(new_path_base) = new_path_base {
                    if let Err(e) = self
                        .control
                        .change_directory(new_path_base, ctx.authorization())
                    {
                        return TypedToolResult::error(e.to_string());
                    }
                }
                let stderr = String::from_utf8_lossy(&stderr.bytes);
                let (exit_code, failure_detail) = exit_status_description(&status);

                // 被信号终止时记 warn 日志，方便诊断 OOM kill / 外部 kill 等
                let elapsed_ms = start.elapsed().as_millis();
                if failure_detail.starts_with("signal") {
                    log::warn!(
                        target: crate::LOG_TARGET,
                        "command terminated by signal: {}, command: {:?}, pid={:?} path_base={:?} elapsed_ms={} stdout_len={} stderr_len={} stdout_preview={:?} stderr_preview={:?}",
                        failure_detail,
                        command,
                        child_pid,
                        path_base,
                        elapsed_ms,
                        stdout.len(),
                        stderr.len(),
                        preview(&stdout),
                        preview(&stderr),
                    );
                } else {
                    log::debug!(
                        target: crate::LOG_TARGET,
                        "command finished: exit_code={}, command: {:?}, pid={:?} path_base={:?} elapsed_ms={} stdout_len={} stderr_len={} stdout_preview={:?} stderr_preview={:?}",
                        exit_code,
                        command,
                        child_pid,
                        path_base,
                        elapsed_ms,
                        stdout.len(),
                        stderr.len(),
                        preview(&stdout),
                        preview(&stderr),
                    );
                }

                let bash_result = BashResult {
                    stdout: stdout.to_string(),
                    stderr: if stderr.is_empty() {
                        String::new()
                    } else {
                        stderr.to_string()
                    },
                    exit_code,
                    #[cfg(unix)]
                    signal: status.signal(),
                    #[cfg(not(unix))]
                    signal: None,
                    path_base: cd_path_base,
                };
                // 构造 TUI 显示文本：stdout + stderr（如有），让 TUI 显示实际命令输出
                // 而非 "Command executed successfully" 这类元信息（display > message 优先级）
                let cwd_notice = cwd_missing.then(|| {
                    format!(
                        "[aemeath] 工作目录 {} 已失效；本次未绑定工作目录（继承进程 cwd），命令仍已执行。\
                         请先 cd 到有效目录，或 mkdir -p 恢复原目录后再继续。",
                        path_base.display()
                    )
                });
                let display = {
                    let mut parts: Vec<&str> = Vec::new();
                    if let Some(notice) = cwd_notice.as_deref() {
                        parts.push(notice);
                    }
                    if !stdout.is_empty() {
                        parts.push(stdout.as_str());
                    }
                    if !stderr.is_empty() {
                        parts.push(stderr.as_ref());
                    }
                    parts.join("\n")
                };
                // #500: 从 workspace 读取当前 path_base（cd 后已更新），追加到 output 末尾
                let current_cwd = ctx.workspace_read().current_path_base();
                let output = if display.is_empty() {
                    if status.success() {
                        format!(
                            "Command executed successfully\n[cwd: {}]",
                            current_cwd.display()
                        )
                    } else {
                        format!(
                            "Command failed: {failure_detail}\n[cwd: {}]",
                            current_cwd.display()
                        )
                    }
                } else {
                    format!("{}\n[cwd: {}]", display, current_cwd.display())
                };
                let output = append_capture_notice(output, capture_capped, &direct_log_path);
                if status.success() {
                    TypedToolResult::success(output, bash_result)
                } else {
                    let mut result = TypedToolResult::error(output);
                    result.data = Some(bash_result);
                    result
                }
            }
            Err(e) => {
                // [DIAG] wait 失败时记 warn 日志，便于 #286 诊断
                // stdout/stderr 在此分支仍是字节，先用 lossy 转成字符串
                let stdout_lossy = String::from_utf8_lossy(&stdout.bytes);
                let stderr_lossy = String::from_utf8_lossy(&stderr.bytes);
                log::warn!(
                    target: crate::LOG_TARGET,
                    "wait_result failed: error={}, command: {:?}, pid={:?} path_base={:?} elapsed_ms={} stdout_len={} stderr_len={} stdout_preview={:?} stderr_preview={:?}",
                    e,
                    command,
                    child_pid,
                    path_base,
                    start.elapsed().as_millis(),
                    stdout.bytes.len(),
                    stderr.bytes.len(),
                    preview(&stdout_lossy),
                    preview(&stderr_lossy),
                );
                let attribution = utils::describe_cwd_gone_failure(&e, &path_base, "Bash 命令");
                let message = attribution.unwrap_or_else(|| format!("failed to execute: {e}"));
                TypedToolResult::error(message)
            }
        }
    }
}

/// #1890 输出直绑回读：直绑时从任务日志文件读尾部
/// [`MAX_CAPTURE_BYTES`]（前台结果文本回放窗口；文件是全量真相），
/// 否则回退 pipe 捕获 bytes。返回未剥离 cwd marker 的原文。
async fn direct_or_pipe_stdout(
    direct_log_path: &Option<std::path::PathBuf>,
    pipe_stdout_bytes: &[u8],
) -> String {
    match direct_log_path {
        Some(path) => {
            let path = path.clone();
            tokio::task::spawn_blocking(move || read_log_tail(&path))
                .await
                .unwrap_or_default()
        }
        None => String::from_utf8_lossy(pipe_stdout_bytes).into_owned(),
    }
}

/// 任务日志文件尾部读取（最多 [`MAX_CAPTURE_BYTES`]；读失败/文件缺失
/// 返回空串——降级可用性优先）。
fn read_log_tail(path: &std::path::Path) -> String {
    let Ok(meta) = std::fs::metadata(path) else {
        return String::new();
    };
    let size = meta.len();
    let window = u64::try_from(constants::MAX_CAPTURE_BYTES).unwrap_or(u64::MAX);
    let start = size.saturating_sub(window);
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return String::new(),
    };
    use std::io::{Read as _, Seek as _};
    let mut reader = std::io::BufReader::new(file);
    if reader.seek(std::io::SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    if reader.read_to_end(&mut bytes).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
