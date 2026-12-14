# Workflow V2 S3（#2224）崩溃恢复矩阵证据

- 日期：2026-12-14
- 范围：`agent/features/workflow` 启动恢复、Attempt 中断标记、轨迹重建
- 验收命令：
  - `cargo test -p workflow -p runtime -p context`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`

## 恢复矩阵

| 中断点 | 可观察事实 | 恢复动作 | 自动恢复 | 禁止重放 | 用户可见 |
|---|---|---|---|---|---|
| 占位后未启动（`Reserved`） | attempt 仍为 Reserved，无外部执行 | 保持 Reserved，可正常 begin 或 redispatch | 是 | 无 | 无额外提示 |
| 已启动、进程退出（`Running`） | attempt Running，可能有 main spans/evidence | 标记 `Abandoned + Interrupted`，保留事实 | 只恢复状态，不重放 | 外部写入不得自动重复 | 收口提醒「上次执行中断」 |
| 外部写入可能完成但无 canonical/草稿 | Running 或残留 evidence，draft 为空 | 同上，不把证据当结论 | 否 | 禁止自动补写草稿 | 提示核对 canonical 与外部产物 |
| canonical 完成但草稿未写 | evidence 已存在，draft 为空 | 保留 evidence，节点仍 Active | 否 | 不得自动采用为完成 | 提示人工确认后提交或 redispatch |
| 草稿已写但 main 未回执 | `Running + draft=Some` | 标记 Interrupted，保留草稿 | 否 | 不得自动提交节点 | 提示核对后提交或 redispatch |
| 节点已提交但轨迹未写 | 节点 Completed，trace journal 缺失 | `rebuild_trace` 从快照重建 | 是，幂等 | 不重复产生事件 | 重建后查询可读到同一结论 |

## 实现

- `AttemptRecovery::{Clean, Interrupted}`；`AttemptRecord.recovery` 随快照持久化。
- `InMemoryWorkflowStore::with_persistence` 启动时把 `Running` 归一为 `Abandoned + Interrupted`，并写回快照；写回失败时保留内存恢复结果并退回 revision，重启幂等重试。
- `interrupted_attempts` 只报告当前节点、仍 Active 的当前 attempt；redispatch 或节点完成后提示自动消失。
- `finalization_advice` 在中断时明确要求先核对 canonical 与外部产物，禁止自动重放。
- 轨迹恢复沿用 `rebuild_trace`，重复重建结果一致。

## 用例

`application/recovery_tests.rs`：

- `running_attempt_recovers_as_interrupted_without_auto_replay`
- `reserved_attempt_is_not_treated_as_interrupted`
- `running_with_draft_preserves_draft_and_requires_review`
- `canonical_without_draft_is_not_auto_completed`
- `redispatch_after_recovery_clears_notice_and_opens_clean_attempt`

`trace_integration_tests`：

- `rebuild_trace_from_snapshot_restores_index` 追加二次重建幂等断言。

## 边界

- 不自动判定外部副作用是否发生；无法确认时一律 fail-closed，要求人工核对。
- 不自动重启 sub run，也不把 canonical 自动映射为节点结论。
- 不引入分布式协调；恢复只覆盖单 Workflow 的持久化事实。
