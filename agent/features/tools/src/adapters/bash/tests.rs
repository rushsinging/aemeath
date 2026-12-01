use super::bash_result::{exit_status_description, preview, signal_name, PREVIEW_MAX};
use super::*;

fn bash_tool(ctx: &ToolExecutionContext) -> BashTool {
    BashTool {
        control: crate::domain::fakes::workspace_control(ctx),
    }
}
use crate::domain::ToolProgressEvent;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test(start_paused = true)]
async fn drain_reader_tasks_times_out_and_aborts_stuck_readers() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct DropMarker(Arc<AtomicBool>);
    impl Drop for DropMarker {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let stdout_dropped = Arc::new(AtomicBool::new(false));
    let stderr_dropped = Arc::new(AtomicBool::new(false));
    let stdout_marker = DropMarker(stdout_dropped.clone());
    let stderr_marker = DropMarker(stderr_dropped.clone());
    // 模拟管道永不 EOF（后台进程持有写端）：reader 永远 pending。
    let stdout_handle = tokio::spawn(async move {
        let _marker = stdout_marker;
        std::future::pending::<stream::CapturedOutput>().await
    });
    let stderr_handle = tokio::spawn(async move {
        let _marker = stderr_marker;
        std::future::pending::<stream::CapturedOutput>().await
    });
    tokio::task::yield_now().await;

    let (stdout_bytes, stderr_bytes) = drain_reader_tasks(stdout_handle, stderr_handle).await;
    // abort 是协作式的：让出执行权使被终止任务实际运行到 drop。
    tokio::task::yield_now().await;

    assert!(stdout_bytes.bytes.is_empty());
    assert!(stderr_bytes.bytes.is_empty());
    assert!(!stdout_bytes.capped && !stderr_bytes.capped);
    assert!(stdout_dropped.load(Ordering::SeqCst));
    assert!(stderr_dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn bash_allow_all_bypasses_shell_injection_guard() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(
            json!({ "command": "printf allowed >/dev/null & wait" }),
            &ctx,
        )
        .await;

    assert!(
        !result.is_error,
        "allow-all bash should execute: {}",
        result.text
    );
}

#[tokio::test]
async fn test_bash_persists_cd_for_subsequent_write_path_base() {
    let workspace = tempdir().unwrap();
    let worktree = workspace.path().join(".worktrees/bug35");
    std::fs::create_dir_all(&worktree).unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(
            json!({ "command": format!("cd {}", worktree.display()) }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert_eq!(
        ctx.workspace_read().current_path_base(),
        worktree.canonicalize().unwrap()
    );
    // workspace_root 应该保持为原来的 git 仓库根目录，不会因为 cd 到非 git 目录而改变
    assert_eq!(
        ctx.workspace_read().current_workspace_root(),
        workspace.path().canonicalize().unwrap()
    );
}

#[tokio::test]
async fn test_bash_display_field_contains_stdout_not_message() {
    // 回归：Bash result 的 output 应包含 stdout（通过 display 字段），
    // 而非 "Command executed successfully" 元信息。
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "echo hello_world_12345" }), &ctx)
        .await;

    assert!(!result.is_error);
    // output 应包含 stdout 内容，而非 "Command executed successfully"
    assert!(
        result.text.contains("hello_world_12345"),
        "output 应包含 stdout，实际: {}",
        result.text
    );
    assert!(
        !result.text.contains("Command executed successfully"),
        "output 不应是元信息 'Command executed successfully'，实际: {}",
        result.text
    );
    // data 中应有 stdout 字段
    let data = result.data.expect("应有 data");
    assert_eq!(data.stdout, "hello_world_12345", "data.stdout 应为命令输出");
    // #500: result text 末尾应附带 [cwd: {path}]
    assert!(
        result.text.contains("[cwd: "),
        "output 应包含 [cwd: ...]，实际: {}",
        result.text
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bash_child_starts_new_session_without_controlling_terminal() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(
            json!({ "command": "python3 - <<'PY'\nimport os\ntry:\n    tty = open('/dev/tty', 'rb')\nexcept OSError:\n    tty_open = 0\nelse:\n    tty.close()\n    tty_open = 1\nprint(f'{os.getpgid(0)} {os.getsid(0)} {tty_open}')\nPY" }),
            &ctx,
        )
        .await;

    assert!(
        !result.is_error,
        "session probe should run: {}",
        result.text
    );
    let output = result.data.expect("session probe data").stdout;
    let fields: Vec<&str> = output.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "unexpected probe output: {output:?}");
    assert_eq!(
        fields[0], fields[1],
        "bash process group must own its session"
    );
    assert_eq!(fields[2], "0", "bash child must not have a controlling tty");
}

#[tokio::test]
async fn bash_reads_eof_from_isolated_stdin() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "IFS= read -r value; printf 'read_status=%s value=%s' \"$?\" \"$value\"" }), &ctx)
        .await;

    assert!(
        !result.is_error,
        "stdin 隔离后 read 收到 EOF 仍应正常返回: {}",
        result.text
    );
    assert!(
        result.text.contains("read_status=1 value="),
        "Bash 子进程必须从 null stdin 收到 EOF，实际: {}",
        result.text
    );
}

#[tokio::test]
async fn test_bash_result_cwd_reflects_cd() {
    // AC2: cd 后 result 中的 cwd 应反映新目录
    let workspace = tempdir().unwrap();
    let subdir = workspace.path().join("subdir");
    std::fs::create_dir_all(&subdir).unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(
            json!({ "command": format!("cd {}", subdir.display()) }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);
    assert!(
        result.text.contains(&subdir.display().to_string()),
        "cd 后 result 应包含新目录路径，实际: {}",
        result.text
    );
}

#[tokio::test]
async fn test_bash_result_cwd_on_failed_command() {
    // AC6: 命令失败（非零 exit code）时 result 也带 cwd
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "false" }), &ctx)
        .await;

    assert!(result.is_error);
    assert!(
        result.text.contains("[cwd: "),
        "失败命令 result 也应包含 [cwd: ...]，实际: {}",
        result.text
    );
}

#[tokio::test]
async fn test_bash_result_cwd_on_empty_output() {
    // AC5: stdout + stderr 均为空时的 "Command executed successfully" 也带 cwd
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "true" }), &ctx)
        .await;

    assert!(!result.is_error);
    assert!(
        result.text.contains("Command executed successfully"),
        "空输出应有 success 消息，实际: {}",
        result.text
    );
    assert!(
        result.text.contains("[cwd: "),
        "空输出 result 也应包含 [cwd: ...]，实际: {}",
        result.text
    );
}

#[tokio::test]
async fn test_bash_streams_stdout_via_progress_tx() {
    use tokio::sync::mpsc;

    struct ChannelProgressSink(mpsc::Sender<ToolProgressEvent>);
    impl crate::domain::ProgressSink for ChannelProgressSink {
        fn emit(&self, _event: crate::domain::AgentProgressEvent) {}
        fn emit_tool_stream(&self, event: ToolProgressEvent) {
            let _ = self.0.try_send(event);
        }
    }

    let workspace = tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel::<ToolProgressEvent>(256);
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .progress_sink(std::sync::Arc::new(ChannelProgressSink(tx)))
            .build();

    let result = bash_tool(&ctx)
        .call(
            json!({ "command": "echo progress_stream_test_marker" }),
            &ctx,
        )
        .await;

    assert!(!result.is_error);

    // Drop ctx (which owns the original Sender) so that once the spawned
    // stdout reader finishes and drops its clone, the channel is fully closed
    // and rx.recv() will return None.
    drop(ctx);

    // Collect all progress events
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }

    assert!(
        !events.is_empty(),
        "progress_tx should have received at least one event"
    );

    // All collected text fragments concatenated should contain the echoed marker
    let all_text: String = events.iter().map(|ev| ev.text.as_str()).collect();

    assert!(
        all_text.contains("progress_stream_test_marker"),
        "progress events should contain echoed output, got: {:?}",
        events
    );

    // No event should contain the internal CWD marker
    for ev in &events {
        assert!(
            !ev.text.contains("__AEMEATH_CWD__"),
            "progress event must not contain __AEMEATH_CWD__ marker: {}",
            ev.text
        );
    }

    // 拼接后的输出应恰好出现一次 marker 文本（无重复行/空行注入）。
    // 回归：suffix_carry 重复处理曾导致短输出产生重复行与空行事件。
    assert_eq!(
        all_text.matches("progress_stream_test_marker").count(),
        1,
        "marker 文本应恰好出现一次（无重复行），got: {:?}",
        events
    );
    assert!(
        !events.iter().any(|ev| ev.text.trim().is_empty()),
        "不应产生空行事件（marker 前缀 \\n 已被剥离），got: {:?}",
        events
    );
}

#[tokio::test]
#[ignore = "spawn 真实 bash（sleep 60）+ 进程组清理与 CI runner 进程管理交互，触发 job 取消（见 #1508）"]
async fn bash_cancellation_returns_visible_command_cancelled_result() {
    struct Cancelled;

    #[async_trait::async_trait]
    impl crate::domain::CancellationSignal for Cancelled {
        fn is_cancelled(&self) -> bool {
            true
        }

        async fn cancelled(&self) {}

        fn child_signal(&self) -> std::sync::Arc<dyn crate::domain::CancellationSignal> {
            std::sync::Arc::new(Self)
        }
    }

    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_cancellation(std::sync::Arc::new(Cancelled));

    let result = bash_tool(&ctx)
        .call(json!({ "command": "sleep 60" }), &ctx)
        .await;

    assert!(result.is_error);
    assert_eq!(result.text, "Command cancelled by user");
}

#[tokio::test]
#[ignore = "spawn 真实 bash（sleep 60）+ 进程组清理与 CI runner 进程管理交互，触发 job 取消（见 #1508）"]
async fn bash_cancellation_interrupts_running_process_before_command_timeout() {
    struct SharedCancellation {
        cancelled: std::sync::atomic::AtomicBool,
        notify: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl crate::domain::CancellationSignal for SharedCancellation {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn cancelled(&self) {
            if self.is_cancelled() {
                return;
            }
            self.notify.notified().await;
        }

        fn child_signal(&self) -> std::sync::Arc<dyn crate::domain::CancellationSignal> {
            std::sync::Arc::new(Self {
                cancelled: std::sync::atomic::AtomicBool::new(self.is_cancelled()),
                notify: tokio::sync::Notify::new(),
            })
        }
    }

    let workspace = tempdir().unwrap();
    let cancellation = std::sync::Arc::new(SharedCancellation {
        cancelled: std::sync::atomic::AtomicBool::new(false),
        notify: tokio::sync::Notify::new(),
    });
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_cancellation(cancellation.clone());
    let tool = bash_tool(&ctx);

    let execution = tokio::time::timeout(std::time::Duration::from_secs(2), async move {
        let call = tool.call(json!({ "command": "sleep 60", "timeout": 600 }), &ctx);
        tokio::pin!(call);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancellation
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        cancellation.notify.notify_waiters();
        call.await
    })
    .await
    .expect("running Bash must observe the Step cancellation before its command timeout");

    assert!(execution.is_error);
    assert_eq!(execution.text, "Command cancelled by user");
}

/// 取消 / 超时结果文本拼装（纯函数，CI 覆盖 spawn 场景的行为核心）。
#[test]
fn partial_output_text_appends_marker_over_existing_output() {
    let text = partial_output_text(
        "line-1\n",
        "",
        "[Command cancelled by user — partial output above]",
        "Command cancelled by user",
    );
    assert_eq!(
        text,
        "line-1\n[Command cancelled by user — partial output above]"
    );

    let text_with_stderr = partial_output_text("out\n", "err", "[marker]", "fallback");
    assert_eq!(text_with_stderr, "out\nerr\n[marker]");
}

#[test]
fn partial_output_text_without_output_falls_back_to_plain_text() {
    let text = partial_output_text("", "", "[marker]", "Command cancelled by user");
    assert_eq!(text, "Command cancelled by user");
}

/// 运行中取消：已读到的 stdout 必须保留在结果里，末尾附加取消标注，
/// 而不是被 "Command cancelled by user" 整体替换。
/// 本地验证：`cargo test -p tools -- --ignored bash_cancellation_preserves`。
#[ignore = "spawn 真实 bash + 进程组清理与 CI runner 进程管理交互，触发 job 取消（见 #1508）"]
#[tokio::test]
async fn bash_cancellation_preserves_partial_stdout() {
    struct DelayedCancellation {
        cancelled: std::sync::atomic::AtomicBool,
        notify: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl crate::domain::CancellationSignal for DelayedCancellation {
        fn is_cancelled(&self) -> bool {
            self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn cancelled(&self) {
            if self.is_cancelled() {
                return;
            }
            self.notify.notified().await;
        }

        fn child_signal(&self) -> std::sync::Arc<dyn crate::domain::CancellationSignal> {
            std::sync::Arc::new(Self {
                cancelled: std::sync::atomic::AtomicBool::new(self.is_cancelled()),
                notify: tokio::sync::Notify::new(),
            })
        }
    }

    let workspace = tempdir().unwrap();
    let cancellation = std::sync::Arc::new(DelayedCancellation {
        cancelled: std::sync::atomic::AtomicBool::new(false),
        notify: tokio::sync::Notify::new(),
    });
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_cancellation(cancellation.clone());
    let tool = bash_tool(&ctx);

    let execution = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        // call 必须并发驱动：主流程先等 echo 输出被 reader 读到，再触发取消。
        let call = tokio::spawn(async move {
            tool.call(
                json!({ "command": "echo partial-stdout-marker-1; sleep 30", "timeout": 600 }),
                &ctx,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        cancellation
            .cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        cancellation.notify.notify_waiters();
        call.await.expect("call task must not panic")
    })
    .await
    .expect("running Bash must observe the cancellation promptly");

    assert!(
        execution.is_error,
        "cancelled run must stay an error result"
    );
    assert!(
        execution.text.contains("partial-stdout-marker-1"),
        "partial stdout must be preserved instead of being replaced, got: {:?}",
        execution.text
    );
    assert!(
        execution.text.contains("cancelled"),
        "the cancellation marker must be appended, got: {:?}",
        execution.text
    );
}

/// 超时与取消同构：已读输出保留 + 末尾超时标注，而非整体替换。
/// 本地验证：`cargo test -p tools -- --ignored bash_timeout_preserves`。
#[ignore = "spawn 真实 bash + 进程组清理与 CI runner 进程管理交互，触发 job 取消（见 #1508）"]
#[tokio::test]
async fn bash_timeout_preserves_partial_stdout() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let execution = bash_tool(&ctx)
        .call(
            json!({ "command": "echo partial-stdout-marker-2; sleep 30", "timeout": 1 }),
            &ctx,
        )
        .await;

    assert!(
        execution.is_error,
        "timed-out run must stay an error result"
    );
    assert!(
        execution.text.contains("partial-stdout-marker-2"),
        "partial stdout must be preserved on timeout, got: {:?}",
        execution.text
    );
    assert!(
        execution.text.contains("timed out after 1s"),
        "the timeout marker must be appended, got: {:?}",
        execution.text
    );
}

#[tokio::test]
async fn test_bash_no_progress_tx_still_works() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "echo no_channel_test_98765" }), &ctx)
        .await;

    assert!(!result.is_error);
    assert!(
        result.text.contains("no_channel_test_98765"),
        "output should contain echoed text even without progress_tx, got: {}",
        result.text
    );
}

// ---- Issue #286: exit code 映射 + 信号终止诊断 ----

#[test]
fn test_exit_status_description_normal_exit() {
    // 正常退出码 → 返回实际码 + "exit code N"
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg("exit 42")
        .status()
        .unwrap();
    let (code, detail) = exit_status_description(&status);
    assert_eq!(code, 42);
    assert_eq!(detail, "exit code 42");
}

#[test]
fn test_exit_status_description_success() {
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg("true")
        .status()
        .unwrap();
    let (code, detail) = exit_status_description(&status);
    assert_eq!(code, 0);
    assert_eq!(detail, "exit code 0");
}

#[cfg(unix)]
#[test]
fn test_exit_status_description_signal_termination() {
    // 信号终止 → exit_code=-1, detail 包含 signal 信息
    let status = std::process::Command::new("bash")
        .arg("-c")
        .arg("kill -9 $$")
        .status()
        .unwrap();
    assert!(
        status.code().is_none(),
        "signal termination should have no exit code"
    );
    let (code, detail) = exit_status_description(&status);
    assert_eq!(code, -1);
    assert!(
        detail.starts_with("signal 9"),
        "detail should indicate SIGKILL, got: {detail}"
    );
    assert!(
        detail.contains("SIGKILL"),
        "detail should include signal name, got: {detail}"
    );
}

#[test]
fn test_signal_name_known_signals() {
    assert_eq!(signal_name(9), "SIGKILL");
    assert_eq!(signal_name(15), "SIGTERM");
    assert_eq!(signal_name(2), "SIGINT");
}

#[test]
fn test_signal_name_unknown_signal() {
    assert_eq!(signal_name(255), "UNKNOWN");
    assert_eq!(signal_name(0), "UNKNOWN");
}

#[test]
fn test_preview_no_truncation() {
    // 短字符串（< PREVIEW_MAX）原样返回
    let s = "short stdout";
    assert_eq!(preview(s), "short stdout");
}

#[test]
fn test_preview_truncation_with_marker() {
    // 长字符串（>= PREVIEW_MAX）按 char boundary 截断，附加截断标记
    let s: String = "a".repeat(PREVIEW_MAX + 100);
    let result = preview(&s);
    assert!(
        result.starts_with(&"a".repeat(PREVIEW_MAX)),
        "should keep first PREVIEW_MAX bytes"
    );
    assert!(
        result.contains("...[truncated"),
        "should include truncation marker"
    );
    assert!(
        result.contains("100 bytes"),
        "should report truncated byte count, got: {result}"
    );
}

#[test]
fn test_preview_respects_utf8_char_boundary() {
    // UTF-8 多字节字符：PREVIEW_MAX 落在多字节字符中间时，必须按 char boundary 截断
    // 汉字 "中" 占 3 字节；构造一个 PREVIEW_MAX = 512 全部由汉字组成的字符串
    let s: String = "中".repeat(PREVIEW_MAX);
    // 中占 3 字节，总长 PREVIEW_MAX * 3 > PREVIEW_MAX，必然触发截断
    // 但 PREVIEW_MAX = 512 不是 3 的倍数，可能在某个字符中间；切到最近的 char boundary
    let result = preview(&s);
    // 不应该 panic
    assert!(
        result.contains("...[truncated"),
        "should include truncation marker"
    );
}

// ---- BashInput goal 字段：反序列化兼容 + schema required ----

#[test]
fn bash_input_goal_required_and_deserialization() {
    use crate::domain::types::ToolSchema;

    // 1. 老 session 缺 goal 字段时反序列化仍成功（serde default 兼容）
    let old_json = json!({"command": "ls -la", "timeout": 5000});
    let input: BashInput = serde_json::from_value(old_json).unwrap();
    assert_eq!(input.command, "ls -la");
    assert!(input.goal.is_empty(), "老 session 缺 goal 应反序列化为空串");

    // 2. goal 字段正常解析
    let new_json = json!({"goal": "列出文件", "command": "ls -la"});
    let input: BashInput = serde_json::from_value(new_json).unwrap();
    assert_eq!(input.goal, "列出文件");
    assert_eq!(input.command, "ls -la");

    // 3. schema 中 goal 和 command 均在 required 列表
    let schema = BashInput::data_schema();
    let required = schema.get("required").expect("schema 应有 required 字段");
    let required_str = required.to_string();
    assert!(
        required_str.contains("\"goal\""),
        "goal 应在 required 中，实际: {required_str}"
    );
    assert!(
        required_str.contains("\"command\""),
        "command 应在 required 中，实际: {required_str}"
    );
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "spawn 真实 bash（process_group + kill -9）与 CI runner 进程管理交互，触发 job 取消（见 #1508）"]
async fn test_bash_command_killed_by_signal_reports_signal_in_message() {
    // 回归 #286：被信号杀死的命令不应只报 "exit code -1"，
    // 而应包含 signal 信息。
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "kill -9 $$" }), &ctx)
        .await;

    assert!(result.is_error);
    // 消息应包含 "signal" 而非无信息的 "exit code -1"
    assert!(
        result.text.contains("signal"),
        "error message should contain signal info, got: {}",
        result.text
    );
    assert!(
        result.text.contains("SIGKILL"),
        "error message should contain signal name, got: {}",
        result.text
    );
}

#[test]
fn bash_tool_timeout_defaults_to_30m_and_background_budget_to_24h() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();
    let tool = bash_tool(&ctx);
    assert_eq!(tool.get_timeout_secs(None, false), 1800);
    assert_eq!(tool.get_timeout_secs(None, true), 86400);
    assert_eq!(tool.get_timeout_secs(Some(3600), false), 3600);
}

/// timeout 默认值/上限属框架参数契约，唯一真相源是 `Tool::get_timeout_secs`
/// 与 Catalog 注入的发布 schema；工具自身 schema MUST NOT 声明 `timeout`。
/// description 只答 when-to-use，两条 description 通道必须同口径，
/// 且都不得出现已被 schema 取代的 600s 过时上限。
#[test]
fn bash_tool_timeout_max_lives_in_schema_and_both_description_channels_agree() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();
    let tool = bash_tool(&ctx);
    let own_schema = tool.input_schema().to_string();
    assert!(
        !own_schema.contains("timeout"),
        "工具 schema MUST NOT 声明 timeout（由 catalog 注入）: {own_schema}"
    );

    let published = crate::domain::timeout_policy::inject_timeout_into_input_schema(
        tool.input_schema(),
        tool.get_timeout_secs(None, false),
        tool.get_timeout_secs(Some(u64::MAX), false),
    );
    let timeout_desc = published["properties"]["timeout"]["description"]
        .as_str()
        .expect("catalog 注入后必须有 timeout description");
    assert!(
        timeout_desc.contains("Timeout in seconds") && timeout_desc.contains("max"),
        "发布 schema 必须声明单位为秒与上限，got: {timeout_desc}"
    );
    assert_eq!(
        tool.description_for("en"),
        tool.description(),
        "ToolSearch channel and i18n channel must carry the same en text"
    );
    let en_desc = tool.description_for("en");
    for text in [tool.description(), en_desc.as_ref()] {
        assert!(
            !text.contains("600s") && !text.contains("600 秒"),
            "description must not advertise the stale 600s cap: {text}"
        );
    }
}

#[tokio::test]
async fn bash_when_workspace_deleted_still_executes_with_recovery_guidance() {
    let workspace = tempdir().unwrap();
    let root = workspace.path().to_path_buf();
    let ctx = crate::domain::fakes::TestToolExecutionContextBuilder::new(root.clone())
        .allow_all(true)
        .build();
    let tool = bash_tool(&ctx);

    // 模拟事故：会话运行中工作目录（worktree）被清理后仍执行命令。
    drop(workspace);

    let result = tool.call(json!({ "command": "true" }), &ctx).await;

    // 目录失效不再是 Bash 的执行前提：解绑 cwd 启动 shell，让 cd/mkdir 可自愈。
    assert!(
        !result.is_error,
        "工作目录缺失不得阻断 Bash 执行：{}",
        result.text
    );
    assert!(
        result.text.contains("已失效"),
        "结果必须标注原工作目录失效：{}",
        result.text
    );
    assert!(
        result.text.contains(&root.display().to_string()),
        "结果必须包含失效路径：{}",
        result.text
    );
    assert!(
        result.text.contains("mkdir -p") && result.text.contains("cd "),
        "结果必须给出可执行恢复指引：{}",
        result.text
    );
}

#[tokio::test]
async fn bash_after_workspace_deleted_cd_recovers_path_base() {
    let workspace = tempdir().unwrap();
    let elsewhere = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();
    let tool = bash_tool(&ctx);

    drop(workspace);

    let result = tool
        .call(
            json!({ "command": format!("cd {}", elsewhere.path().display()) }),
            &ctx,
        )
        .await;

    assert!(!result.is_error, "cd 自救必须可用：{}", result.text);
    assert_eq!(
        ctx.workspace_read().current_path_base(),
        elsewhere.path().canonicalize().unwrap(),
        "cd 后 path_base 必须恢复到有效目录"
    );
}

// ── #1890 输出直绑：stdout 重定向任务日志文件 ────────────────────────

#[tokio::test]
async fn bash_direct_log_writes_stdout_to_log_file_and_result_keeps_text() {
    let workspace = tempdir().unwrap();
    let log_path = workspace.path().join("bgp_direct1.log");
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_background_log_path(log_path.clone());

    let result = bash_tool(&ctx)
        .call(json!({ "command": "echo direct-bound-output" }), &ctx)
        .await;

    assert!(!result.is_error, "直绑不应影响执行：{}", result.text);
    let file_content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        file_content.contains("direct-bound-output"),
        "stdout 必须直写日志文件（零跳字节）：{file_content:?}"
    );
    assert!(
        result.text.contains("direct-bound-output"),
        "前台结果文本保留输出（文件尾部回读）：{}",
        result.text
    );
}

#[tokio::test]
async fn bash_direct_log_keeps_full_output_beyond_capture_limit() {
    let workspace = tempdir().unwrap();
    let log_path = workspace.path().join("bgp_direct2.log");
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_background_log_path(log_path.clone());

    // 11MB：超过 MAX_CAPTURE_BYTES（10MB）——pipe 形态会丢弃超限部分。
    let result = bash_tool(&ctx)
        .call(
            json!({ "command": "for i in $(seq 1 11); do dd if=/dev/zero bs=1048576 count=1 2>/dev/null | tr '\\0' 'x'; done" }),
            &ctx,
        )
        .await;

    assert!(!result.is_error, "大输出直绑执行：{}", result.text);
    let file_content = std::fs::read(&log_path).unwrap();
    // 11MB 输出 + 尾部 cwd marker（脚本注入的 PWD 标记）。
    assert!(
        file_content.len() >= 11 * 1024 * 1024,
        "文件是全量真相：超捕获上限的输出零丢失（实际 {} 字节）",
        file_content.len()
    );
}

#[tokio::test]
async fn bash_without_log_path_behaves_unchanged() {
    let workspace = tempdir().unwrap();
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build();

    let result = bash_tool(&ctx)
        .call(json!({ "command": "echo piped-unchanged" }), &ctx)
        .await;

    assert!(!result.is_error);
    assert!(
        result.text.contains("piped-unchanged"),
        "未注入路径时保持 piped 行为：{}",
        result.text
    );
}

#[tokio::test]
async fn bash_direct_log_writes_stderr_to_same_file_interleaved() {
    let workspace = tempdir().unwrap();
    let log_path = workspace.path().join("bgp_stderr_direct.log");
    let ctx =
        crate::domain::fakes::TestToolExecutionContextBuilder::new(workspace.path().to_path_buf())
            .allow_all(true)
            .build()
            .with_background_log_path(log_path.clone());

    // stdout 与 stderr 各出一行（1>&2 走 stderr 通道）。
    let result = bash_tool(&ctx)
        .call(json!({ "command": "echo out-line; seq 1 1>&2" }), &ctx)
        .await;

    assert!(!result.is_error, "直绑执行：{}", result.text);
    let file_content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        file_content.contains("out-line"),
        "stdout 直写文件：{file_content:?}"
    );
    assert!(
        file_content.contains("1\n"),
        "stderr（1>&2）同文件直写（交错混排）：{file_content:?}"
    );
}

/// 裁剪必须可见：管道硬顶与直绑日志尾窗都要在文本里说明。
#[test]
fn capture_notice_marks_pipe_cap_and_direct_log_window() {
    let notice = capture_notice(true, &None).expect("命中硬顶必须有提示");
    assert!(notice.contains("capture limit"), "{notice}");
    assert!(capture_notice(false, &None).is_none());

    let base = std::env::temp_dir().join(format!("aemeath-bash-notice-{}", std::process::id()));
    std::fs::create_dir_all(&base).unwrap();
    let log = base.join("bg.log");
    let file = std::fs::File::create(&log).unwrap();
    file.set_len(u64::try_from(MAX_CAPTURE_BYTES).unwrap() + 1)
        .unwrap();
    drop(file);

    let notice = capture_notice(false, &Some(log.clone())).expect("直绑超窗必须有提示");
    assert!(notice.contains("full log file"), "{notice}");
    assert!(notice.contains(&log.display().to_string()), "{notice}");

    let _ = std::fs::remove_dir_all(&base);
}
