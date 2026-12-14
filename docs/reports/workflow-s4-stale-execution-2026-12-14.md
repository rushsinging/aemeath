# Workflow V2 S4（#2225）stale execution 副作用隔离证据

- 日期：2026-12-14
- 范围：`workflow` 写准入端口、`runtime` 工具执行前资格校验
- 验收命令：
  - `cargo test -p runtime -p tools -p workflow`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`

## 实现

- `WorkflowStateProbe::validate_attempt` 新增写准入校验：只允许 Workflow Active/Executing、节点 Active、attempt 匹配且 `AttemptRecord` 仍为 `Running`。
- `InMemoryWorkflowStore` 实现该校验；重派或节点关闭后旧绑定立即失效。
- Sub Run 的 `Agent` 捕获 `ServingNodeHint` 与 Workflow 探针；main Run 不注入。
- 工具执行前按 Catalog 能力分流：
  - `Read` 等只读工具直接放行；
  - `Write / Execute / WorkspaceControl / Dispatch / TaskWrite` 先校验 attempt。
- 失效 attempt 返回 `ToolErrorKind::BlockedByState`，错误消息含 workflow/node/attempt 与失效原因；不会进入工具实现。
- 结构化日志：`workflow_stale_write_rejected workflow_id=... node_id=... attempt=... tool=... wait_ms=... outcome=blocked`。

## 边界

- 只拦截尚未发起的工具调用；已进入外部系统的写入无法撤回，需按 S3 恢复提示显式对账。
- 当前策略为显式拒绝而非阻塞等待：不引入写入租约/分布式锁，`wait_ms` 记录实际校验耗时。
- `Read/Grep/Glob` 等只读工具在重规划后不受影响；`Bash` 因声明 `Execute` 被保守视为写类。
- `Agent` 派发与任务写操作同属副作用，旧 attempt 同样拒绝。

## 用例

`runtime/application/tool/agent/runtime/stale_tests.rs`：

- `invalid_attempt_rejects_write_and_execute_tools`：Write/Bash/Agent/TaskWrite 全部 `BlockedByState`。
- `invalid_attempt_allows_read_only_tools`：Read 不被拦截。
- `stale_write_is_rejected_before_touching_workspace`：工作区已有内容不被旧执行覆盖。
- `valid_attempt_allows_writes`：正常 Running attempt 放行写。

`workflow/application/recovery_tests.rs`：

- `redispatch_after_recovery_clears_notice_and_opens_clean_attempt` 追加旧绑定失效、新 attempt Reserved 拒绝、begin 后放行断言。

## 结果

- workflow 159、runtime 1254、context 564、tools 486、composition 2 passed。
- clippy、49 条架构守卫、wire schema 全绿。
