# Workflow P5（#2166）压缩与缓存基线证据

- 日期：2026-12-13
- 样本：24 个带 compact 标记的真实会话
- 数据源：
  - `~/.aemeath/state/session/*/*.dataset`（committed_steps、compact marker、canonical 消息）
  - `~/.aemeath/state/audit/usage/<session>.jsonl`（provider input/cache_read tokens）
- 分析脚本：`/tmp/workflow_p5_metrics.py`（一次性离线统计，方法已固化在本文）
- 口径版本：本文保留 2026-12-13 历史统计与当时定义；V2 指标规范统一以设计 §17.5 为准，本文数字不重新贴成新口径实验结果。

## 1. 指标定义

- **压缩后重问率**：compact 后用户文本与 compact 前任一用户文本的 CJK bigram Jaccard ≥ 0.8 的比例。
- **重复读取率**：compact 后 `Read.file_path` 在 compact 前已出现过的比例。
- **摘要回查率**：compact 后 `workflow_fetch_trace` / `workflow_locate_trace` 调用占全部工具调用比例。
- **token 基线**：step `api_input_tokens` 的压缩前/后均值。
- **延迟基线**：step `duration_ms` 的压缩前/后均值。
- **缓存命中率**：usage 审计 `sum(cache_read_tokens) / sum(input_tokens)`。
- **前缀重建点**：compact 后第一个 step（窗口刚重建）与后续 step 分开统计。

## 2. 汇总结果

| 指标 | 结果 |
|---|---:|
| 会话数 | 24 |
| 压缩后用户消息 | 511 |
| 压缩后重问 | 114 / 511 = **22.31%** |
| 压缩后 Read | 1,213 |
| 重复读取 | 508 / 1,213 = **41.88%** |
| 压缩后工具调用 | 11,054 |
| 摘要回查调用 | 0 / 11,054 = **0.00%**（样本均为 trace 工具上线前会话，见 §4） |
| 压缩前平均 input tokens | 279,754 |
| 压缩后平均 input tokens | 241,146（**-13.80%**） |
| 压缩前平均延迟 | 37,004 ms |
| 压缩后平均延迟 | 36,912 ms（**-0.25%**） |
| 压缩前缓存命中率 | 92.56% |
| 压缩后缓存命中率 | 92.77% |
| 压缩后首 step（重建点） | **89.52%** |
| 压缩后后续 step（append 期） | **92.78%** |

## 3. 解读

1. **token 收敛有效**：压缩后平均 input tokens 下降约 13.8%，说明摘要替换历史后上下文体量确实降低。
2. **缓存总体稳定**：压缩后 92.77% 略高于压缩前 92.56%。
3. **重建点有明确代价**：compact 后首个 step 命中率 89.52%，比后续 append 期低 3.26 个百分点；符合“summaries 区首次重建击穿前缀”的预期。
4. **重问与重复读取偏高**：重问 22.31%、重复读取 41.88%，说明摘要质量/回查引导仍有优化空间；这部分应作为 #2166 后续改进输入，而不是用 token 下降掩盖。
5. **延迟基本持平**：-0.25%，未观察到压缩后明显加速或劣化。

## 4. 未测项与原因

### 4.1 workflow 开启且 compact 的补充样本

Session `01a26e2c-ce91-722d-b642-6be213bd2611`（workflow enabled，已 compact）：

- compact 后新回合工具调用：6 次（`Glob` ×2、`ToolSearch` ×3、`workflow_query` ×1）
- `workflow_locate_trace` / `workflow_fetch_trace`：0 次
- 摘要回查率：**0 / 6 = 0.00%**

该样本表明：摘要足够时模型不会主动回查；本次任务因主节点为 planner、无 Agent/Bash 工具而转入澄清，但仍未使用 trace 回查。它提供了 workflow-enabled compact 会话的可测量基线，不等同于“摘要不足场景一定为 0”。

- **摘要回查率在 24 个历史样本中不可测**：这些 compact 会话均早于 trace 工具上线；补充样本已单独给出 0/6。
- **重问/重复读取为基线而非目标值**：本报告不设通过阈值，只提供可复核基线。
- **缓存分档**：已区分“首次重建点”和“后续 append”，但无法从历史日志中拆分 summaries 区本地合并导致的二次重建点。

## 5. 可复核命令

```bash
python3 /tmp/workflow_p5_metrics.py | grep -E '^(sessions|post_|dup_|repeat_|avg_|cache_)'
```

脚本逻辑：
1. 读取 `session-state.json` 的 `compact.start_at`；
2. 以 `committed_steps` 顺序切分 compact 前后；
3. 从 step member 提取用户文本、Read 路径、工具调用、token 与延迟；
4. 从 audit usage 提取 `cache_read_tokens` / `input_tokens`；
5. 对 CJK 文本使用字符 bigram 计算重问相似度。
