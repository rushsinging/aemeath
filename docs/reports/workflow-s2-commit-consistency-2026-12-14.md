# Workflow V2 S2（#2223）统一提交与持久化一致性证据

- 日期：2026-12-14
- 范围：`agent/features/workflow` 持久化、提交路径与索引
- 验收命令：
  - `cargo test -p workflow -p composition`
  - `cargo clippy -p workflow --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`

## 1. 提交语义

- 每个 Workflow 增加单调 `revision`；生产写路径统一经 `snapshot_for_commit()` 递增后生成候选。
- `InMemoryWorkflowStore::persist_snapshot` 只接受 `previous + 1`；旧候选、重复 revision 返回 `PersistenceError::Conflict`，不会静默成功。
- 进程内一次变更由 `commit_guard()` 串行：读取 → 变更 → 校验 revision → 落盘 → 更新内存可见状态。
- 文件层再次校验 revision，并在 `locks/{workflow_id}.lock` 上持有跨进程排他锁；跨进程并发写明确为不支持，遇到 stale 候选显式拒绝，而不是静默覆盖。

## 2. 半提交防护

- 保存顺序：读取索引 → 保留上一代 `entities/{id}.prev.json` → 原子写实体 → 原子写索引。
- 索引写失败：实体恢复上一代；新实体则删除，随后查询与重试仍基于上一成功版本。
- 进程在实体 rename 后、索引 rename 前退出：索引 revision 仍指旧代，加载时发现实体领先索引，回退到 `prev` 代。
- 索引不可读时在写实体前失败，不产生需要回滚的中间状态。

## 3. 故障注入测试

`adapters/file_persistence_tests.rs`：

- `stale_candidate_cannot_overwrite_newer_revision`：rev2 后 rev1 晚到被拒，最终状态与新草稿保留。
- `index_failure_rolls_back_entity_and_is_retryable`：实体写成功、索引写失败后查询回到 rev1，重试写入 rev2 成功。
- `entity_ahead_of_index_falls_back_to_previous_generation`：模拟两次 rename 之间进程退出，重启加载回退上一代。
- `duplicate_revision_is_explicit_conflict`：同一 revision 重复提交显式冲突。

## 4. 结果

- workflow 154 passed / 0 failed。
- 进程内旧候选无法覆盖新状态；失败候选不对外可见。
- 跨进程并发定位为不支持，并以文件锁 + revision 冲突表达，不夸大跨进程事务能力。

## 5. 边界

- 不引入面向模型的通用 `expected_revision`。
- 不实现分布式事务；多个独立 Workflow root 的跨文件一致性不在本 Issue 范围。
- 崩溃恢复只保证单个 Workflow 不发布半提交状态，不自动修复损坏索引。
