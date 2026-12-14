# Workflow V2 S5（#2221）replan 恢复路径证据

- 日期：2026-12-14
- 范围：`workflow` replan 诊断、跨图 supersede、`tools` create 输入、`context` 提醒
- 验收命令：
  - `cargo test -p workflow -p tools -p runtime`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`
  - `cargo run -p xtask -- sdk-wire-schema check`

## S5a 诊断与文案

- `WorkflowCannotContinue` 新增：
  - `pending_nodes`
  - `blocking_reason`
  - `suggested_actions`（supersede / cancel / fail）
- Executing 提醒明确：replan 无合法汇入点时，目标仍需继续→`workflow_create(supersedes_workflow_id=...)`；明确放弃→`workflow_update(fail)`。
- `workflow_create` / `workflow_replan` 工具描述同步该路径。

## S5b 原子取代与目标继承

- `workflow_create` 输入新增 `supersedes_workflow_id`。
- 同一提交临界区内：
  1. 校验旧图 `Active(Replanning)` 且存在 Failed 节点；
  2. 读取旧图当前 objective 与 revision；
  3. 创建新图，写 `supersedes` 与 `inherited_objective{from_workflow_id, revision}`；
  4. 旧图 `Cancelled + superseded_by`；
  5. 新图 Active(Executing)。
- 新图 `objective_revisions` 从空开始；旧图目标与修订历史不被修改。
- 失败时移除新图并恢复旧图内存快照；跨实体文件的极端中断仍受 S2 单文件世代回退约束，需按失败提示人工核对。
- `workflow_query` 返回 `supersedes`、`superseded_by`、`inherited_objective`。

## S5c 滥用防护

- 旧图无 Failed 节点：`SupersedeWithoutEvidence`。
- 取代链深度超过 3：`SupersedeChainTooLong`。
- 记录结构化日志 `workflow_superseded old_workflow_id=... new_workflow_id=... depth=...`。

## 用例

`application/supersede_tests.rs`：

- `supersede_atomically_cancels_old_and_inherits_current_objective`：revise 后继承当前目标 revision；旧图目标不变；新图版本线为空；无 Selecting 中间态；旧图 Cancelled 仍可 query。
- `supersede_requires_failed_evidence`
- `supersede_chain_over_three_is_rejected`
- `new_graph_can_reference_old_graph_evidence_locator`：新图节点证据指向旧图 locator，旧图状态仍可回查。

`replan_tests::d4_no_valid_rejoin_target` 追加诊断字段断言。

## 结果

- workflow 163、runtime 1254、context 564、tools 486、composition 2 passed。
- clippy、49 条架构守卫、wire schema 全绿。
- 真实模型 L4/L5 的“末尾失败选 supersede”尚未执行，保留为人工验收项。
