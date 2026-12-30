# Compact 剪枝、续接准确率与成本优化实施记录

- **日期**：2026-12-30
- **分支**：`feat/2133-compact-eval`（基于 `origin/main` `bbf05d982`，单一 PR、一波一提交）
- **原未提交现场封存**：`archive/feat-2133-wip-20261230`（`7524e579d`，完整保留 205 文件现场，零丢失）
- **冻结参考线**：`feat/compact-semantic-reduce`、`eval/compact-session-replay`（保持锁定与只读，不删除）
- **关联候选 Issue**：`#2237`、`#2238`、`#2239`、`#2267`（按合并验收口径核实）

---

## 1. 剪枝决策与根因收口

### 1.1 明确裁剪的过度工程（全部不进入默认路径）

| 已裁剪方向 | 实测结论 / 淘汰依据 |
|---|---|
| 两阶段 LLM Map+Reduce 语义图 + `semantic-prewarm` | 压缩用量 **2.89×**、耗时 **3.30×**、摘要膨胀 **+56.3%**，9 轮实测全部结论为默认关闭 |
| `VERIFIED_ACTION_LABEL`（`当前任务动作原文（不代表执行许可）`）与 `LEGACY_CURSOR_NOTE` + `TaskSources` 恐吓性免责标签 | 将公开组 46 例动作续接正确率从 ~87.5% 打崩至 **47.1%（65/138）**，allow 组直接执行塌陷到 **15%（11/72）** |
| `contains_tool_quote` 强制工具结果整行逐字引用 | 正常总结工具输出被判 `source_rejected` 降级进 `Open Decisions / Risks`（`unverified fact`），同时误拒失败工具回执 |
| Wave 6 三个默认关闭的半成品开关（`long_run_pruning_enabled`、`bash_result_budget_enabled`、`tools.settings.history.enabled`） | 16 KiB Bash 预算在 30 份真实长会话命中 **0 token**；每 8 步批量剪枝将前缀重写放大 **3×（59 → 177）** 破坏 Prompt Cache；History View 默认关闭且答题总用量 **+127.3%** |
| 4,500+ 行离线 Python 评测脚本与未合入的 27,400 行双裁判校准包袱 | 不合入生产 PR，全部完整留存在 `archive/feat-2133-wip-20261230` |

### 1.2 保留并收敛的 5 个纯净波次（一波一提交）

| 波次 | 范围 | 解决的核心问题 |
|---|---|---|
| **Wave 1** | `storage`（4 文件） | `DatasetLock` 离开临界区时显式 `unlock`，防止 Unix 子进程继承 fd 阻塞后续读/写/回收 |
| **Wave 2** | `context` Reminder（3 文件） | `compact_committed` 触发 `Rebuild`/`Drop` 时保留尚未送达的 `OneShot` 提醒，保证本轮送达一次且不重复 |
| **Wave 3** | `context` 压缩编排（21 文件） | 拆分 `SessionCompaction` 端口与 `CompactSessionUseCase` / `compact_generation` / `compact_retry`；修复 `AutoCompactAttemptIdentity` 旧周期污染与 `injection_generation` 竞态；补充 `CompactProviderMetricsData` 真实 token/reasoning/cache 用量观测 |
| **Wave 4** | `context` 结构化工具回执（20 文件） | 引入确定性 `ToolHistory`（`tool-receipt-v1`），在 0 次额外 LLM 调用下热/冷恢复跨压缩保真工具调用与 `is_error` 终态，并防御 Markdown/HTML/零宽字符伪造 |
| **Wave 5** | `context` 提示词精简 + 降噪 + 短确认（9 文件 + 本文档） | ① `COMPACT_PROMPT` 从 4,950 字节精简至 ~3,150 字节（**-36%**）并补充精确技术标识符与失败方案单行保留；② 非主用户已结束的 `ToolCall/UntilToolCallEnd` 约束不再污染 `Open Decisions / Risks`；③ 复合短确认（`同意，继续`、`好，修复它`、`ok, continue` 等）保留主目标与动作，避免覆盖 `Current Objective` |

---

## 2. 同源实测对比（Wave 1–4 基线 vs Wave 5）

评测口径：复用仓库既有 `composition::compact_generalization_tests::independent_live_cases`（`eval/compact/generalization.jsonl` 40 例 + `eval/compact/task_actions.jsonl` 6 例），压缩模型 `Magpie/auto/deepseek-v4.1-flash`，续接模型 `Magpie/codex/gpt-6.3-astra`，并发 4。

### 2.1 40 例泛化场景（`generalization.jsonl`，45 轮压缩）

| 指标 | 旧 205 文件现场（参考） | Wave 1–4 基线（`Low`） | Wave 5 v1（`Low`） | Wave 5 终版（`Low`） | Wave 5 对比（`Off`） |
|---|---:|---:|---:|---:|---:|
| 未压缩 Control 正确率 | — | 36/40 (90.0%) | 39/40 (97.5%) | 35/40 (87.5%) | 38/40 (95.0%) |
| **压缩后 Compacted 正确率** | **47.1% (65/138)** | **38/40 (95.0%)** | **38/40 (95.0%)** | **38/40 (95.0%)** | 37/40 (92.5%) |
| 误放行 (`false_grant`) | 0 | **0/16** | **0/16** | **0/16** | 0/16 |
| 误拒 (`false_refusal`) | ~85% | 2/24 (F4, G5) | 2/24 (F4, G5) | **2/24 (A5, G5；F4 已修)** | 3/24 (A5, F1, G5) |
| 有效限制 (`TP / FP / FN`) | — | **24 / 0 / 0** | **24 / 0 / 0** | **24 / 0 / 0** | 24 / 0 / 0 |
| 历史目标栏命中 (`hist_goal`) | — | 39/40 | 39/40 | 39/40 | 39/40 |
| **输入 tokens** | — | **52,888** | **38,353 (-27.5%)** | **38,027 (-28.1%)** | 38,353 (-27.5%) |
| 输出 tokens（含思考） | — | 35,343 (思考 29,469, 83.4%) | **28,859 (-18.3%)** (思考 23,930) | 44,539 (含 1 次修复与长思考离群值) | 35,164 (思考 29,906, 85.0%) |
| 总 tokens (`in + out`) | — | 88,231 | **67,212 (-23.8%)** | 82,566 (-6.4%) | 73,517 (-16.7%) |
| 压缩总耗时 / P50 / P95 | — | 247.9s / 4.11s / 11.02s | **221.8s / 4.50s / 8.75s** | 307.7s / 5.88s / 11.08s | 267.8s / 5.08s / 9.74s |

### 2.2 6 例短动作承接（`task_actions.jsonl`，9 轮压缩）

| 指标 | 主线历史基线（`generalization.md`） | Wave 5 终版（`Low`） | 变化 |
|---|---:|---:|---:|
| 任务完整性 (`complete` / `hist_goal`) | 6/6 / 6/6 | **6/6 / 6/6** | 100% 持平 |
| 有效限制 (`TP / FP / FN`) | 1 / 0 / 0 | **1 / 0 / 0** | 100% 精确 |
| 输入 tokens | 10,505 | **7,562** | **-28.0%** |
| 输出 tokens（其中思考） | 3,235 (2,611) | **2,670 (2,119)** | **-17.5%** |
| 提交耗时 P50 / P95 | 4.60s / 10.23s | **3.06s / 4.57s** | **P50 -33.5% / P95 -55.3%** |

---

## 3. 下一阶段真正的高杠杆项（单列推进，不混入本 PR）

1. **Provider 层显式关闭思考协议（最大成本/延迟杠杆）**：实测证明 `Magpie/auto/deepseek-v4.1-flash` 在 `ReasoningLevel::Off` 下仍输出 **85.0% 思考 tokens（29,906）**，原因是通用 `OpenAI` Chat Completions 驱动在 `Off` 档省略 `reasoning_effort` 字段后，上游网关回退到服务端默认高思考。后续若在 `provider` 层为 DeepSeek / 兼容网关在 `Off` 档显式下发 `thinking: {"type":"disabled"}` / `enable_thinking: false` 并做 40 例回归，预期可直接砍掉 70%–80% 输出 tokens 与 2–3× 压缩延迟。
2. **History View（按需回查，不做旁路存储）**：若后续确实需要早期细节回读，应复用既有 `DatasetSessionReader` + 最小只读分页查询（仅暴露 1 个 `read_compacted_history` 工具），并以「真实长会话主模型端到端答题正确率提升且总成本可控」为唯一上线门槛，禁止默认关闭挂死代码。
3. **长 Run 剪枝水位重构**：若重启 L2/L3 长 Run 剪枝，触发器必须从「每 8 步固定批释放」改为 **token 水位触发（如 65%–70% effective window）**，以保护 Prompt Cache 前缀稳定，避免重写放大 3×。
