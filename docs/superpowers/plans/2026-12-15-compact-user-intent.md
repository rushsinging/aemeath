# Auto Compact 用户意图与会话限制修复计划

目标是冷恢复、再次压缩和降级时都能区分主任务、最新用户输入与仍有效的会话限制。沿用现有 Context 入口和会话持久化，评测输入与判分器冻结，工具回放只观察请求帧。

## 1. 建立反例

- [x] 在 `agent/features/context/src/adapters/user_intent_tests.rs` 用旧目标、短确认、插问、临时切换后返回、显式改派、跨快照继续构造回归。
- [x] 构造模型遗漏限制、错指撤销对象、多条独立限制、跨行条件、一次性授权及引用的回归。
- [x] 运行 `cargo test -p context --lib user_intent`。修复前已复现撤销句替换主任务、带条件的撤销清空限制、模型跟进标签吞掉新指令、持续授权遗漏和一次性授权误升格。

## 2. 主任务状态

- [x] 在 `domain/compact` 中按真实用户消息顺序归并主任务与临时切换，保留最后一次输入。拒绝模型编造目标，验证无任务、主动换题、条件与短指代。
- [x] 调整 `adapters/compact_summary.rs` 的单块、多块和本地降级路径，跨压缩只继承一次旧状态。检查 `continuation_checkpoint.rs` 的刷新、渲染和预算保护，旧快照保持可读。
- [x] 运行目标与快照回归，检查状态不会随压缩次数增长。

## 3. 约束状态

- [x] 在 `domain/compact/constraint_history.rs` 和 `domain/compact/user_rules.rs` 中区分主用户的原始限制、明确变更与暂时例外。来源和作用域分别核验，冲突只记入待确认，不扩大授权。
- [x] 将更新绑定到唯一的有效原始限制，按消息顺序处理部分撤销和替换。恢复时不重放已完成的更改。调整 `adapters/constants.rs` 的事实提取契约，保持来源可验证。
- [x] 运行 `cargo test -p context --lib`，608 项通过，2 项按标记跳过。

## 4. 首轮交付验证

- [x] 在隔离配置下分别运行两种问题的 40 个冻结场景与 8 个盲测片段。106 次压缩的生成记录、提交记录和结果指标一致，192 次续接均返回有效评测帧。见[冻结对照](../../../eval/compact/results/generalization.md)和[原故障与分块复验](../../../eval/compact/results/quality_comparison.md)。
- [x] 复验格式、差异、相关包测试、全目标 Clippy、完整架构守卫和 12 包单测门禁。12 包门禁逐包汇总为 5,032 项通过，0 项失败，20 项按标记跳过。单独运行的库测试和真实回放另计。独立场景仍有 8 个应允许动作被暂缓，目标栏 1 例未命中追问关键词。评测日志和盲测正文留在仓库外。

## 5. 后续四批修复与复验

1. [x] 在 `user_confirmation.rs` 保存相邻的单项提议与用户肯定原文。覆盖跨快照确认、中间出现工具调用、多个候选、助手自述和切换任务。
2. [x] 在 `one_use.rs` 保存当前任务的一次性授权。核对调用 ID 与回执的配对，覆盖错误、含糊使用、撤销、新禁令和任务变更。
3. [x] 在 `structured_facts.rs` 等待全局归并结果再处理授权复核。来源不符、没有唯一目标和无关风险均保留。
4. [x] 按冻结标签复算 40 例和 8 例盲测，另列[专项对照](../../../eval/compact/results/action_attribution.md)与[原故障冷恢复和限流](../../../eval/compact/results/quality_comparison.md)。本轮独立场景冷恢复动作判断正确 35/40，盲测 5/8。并发 2 的大样本测试因限流降级失败，独立的单并发对照 6/6 通过。没有调整生产默认值。

本轮 `cargo test -p context --lib user_intent` 通过 30 项。12 包门禁通过 5,042 项，失败 0 项，按标记跳过 20 项。`cargo test -p composition --lib` 另有 107 项通过，4 个真实模型测试需显式运行。`cargo fmt --all -- --check`、`git diff --check`、`cargo clippy --workspace --all-targets -- -D warnings` 和完整架构守卫均通过。结果指纹和剩余误拒见[冻结复验](../../../eval/compact/results/generalization.md)。

## 6. 任务对象与短动作

- [x] 在 `user_intent_tests.rs` 复现无独立对象的动作、泛指任务及复合承接句覆盖原目标。
- [x] 在 `user_intent.rs` 分别保存主任务、附属动作和最近输入，随暂停任务一起恢复动作。相邻的明确确认只消解对应复核，不产生授权。
- [x] 在 `compact_generalization_tests.rs` 增加独立的完整性分组计分。冻结场景仍按原口径计分，另加 6 个公开场景和 2 个脱敏片段复测。
- [x] 执行 36 项用户意图专项。最终 12 包单测门禁通过 5,048 项，0 项失败，20 项按标记跳过。装配库另有 108 项通过，4 项真实测试显式另跑，CLI 评测专项 55 项通过。格式、差异、全工作区全目标 Clippy 和完整架构守卫通过。
- [x] 核对[完整性、动作和剩余误拒](../../../eval/compact/results/generalization.md#主任务对象与短动作复验)以及[分块与本地回退](../../../eval/compact/results/quality_comparison.md#任务对象修复后的分块复验)。保留原生产默认值。
