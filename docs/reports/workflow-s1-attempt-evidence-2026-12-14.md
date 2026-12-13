# Workflow V2 S1（#2220）Attempt 一等领域模型证据

- 日期：2026-12-14
- 范围：`agent/features/workflow`、`agent/features/runtime` 派发终态接线
- 验收命令：
  - `cargo test -p workflow -p runtime -p composition -p tools -p context`
  - `cargo clippy -p workflow -p runtime -p composition -p tools -p context --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`
  - `cargo run -p xtask -- sdk-wire-schema check`

## 1. 结构

新增 `domain/attempt.rs`：

- `AttemptExecutionState = Reserved | Running | Returned | Failed | Cancelled | Abandoned`
- `AttemptRecord { attempt, state, draft, main_spans, evidence_refs }`
- 快照 `NodeSnapshotEntry.attempts: BTreeMap<u32, AttemptRecord>`

节点状态与最终 conclusion 仍归节点；草稿、spans、evidence、执行终态归 attempt。

## 2. 五个契约答案

| 问题 | 结论 |
|---|---|
| 空草稿是在途还是空结果？ | 状态区分：`Running + draft=None` 是在途；`Returned + draft=Some("")` 是空结果 |
| 启动失败是否消耗 attempt？ | 不消耗。`begin_dispatch` 只在启动准备成功后调用；未 begin 时无执行记录 |
| 崩溃后何时允许重派？ | `Running` 禁止重派；`Reserved / Returned / Failed / Cancelled / Abandoned` 可转 `Abandoned` 并开新 attempt |
| 旧执行晚到证据归属？ | `finish_dispatch` 先校验捕获的 `(node, attempt)`；旧 attempt 已 Abandoned 时拒绝写新身份 |
| 重建如何证明旧历史未被覆盖？ | 每个 attempt 的 spans/evidence 独立存于 `AttemptRecord`；trace 重建按记录逐 attempt 回放 |

## 3. 单测证据

`application/attempt_tests.rs`：

- `reserved_is_not_consumed_until_begin_dispatch`
- `empty_result_is_distinct_from_running`
- `concurrent_begin_only_one_wins`
- `redispatch_abandons_returned_attempt_and_rejects_running`
- `snapshot_roundtrip_preserves_attempt_records`
- `legacy_snapshot_without_attempts_is_synthesized`

历史/派发回归：

- `dispatch_binding_is_atomic_and_evidence_is_kept`
- `rebuild_preserves_abandoned_and_current_attempt_history`
- `rebuild_trace_from_snapshot_restores_index`
- `replan_entry_writes_segment_opened`

## 4. 结果

- workflow 151 passed / 0 failed。
- runtime 1250 passed / 0 failed。
- context 564、tools 486、composition 2 passed。
- clippy、架构守卫、wire schema 全部通过。

## 5. 兼容与边界

- 旧快照无 `attempts` 时从 legacy `draft/evidence/main_spans/abandoned_attempts` 合成记录。
- 节点完成语义不变：仍由 `workflow_update_node(complete)` 显式提交。
- 不包含崩溃自动恢复（S3）与跨文件统一提交（S2）。
