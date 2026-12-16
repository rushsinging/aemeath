# Compact 链路评测（#2133）

对压缩（compact）链路做可量化评测：**压缩后上下文还够不够用、哪个 compact 模型性价比最好、改动是否回归**。

实现语言：**Rust**（生产 CLI 的隐藏子命令树 `aemeath eval compact`）。不使用 Python——压缩链路的输入/输出都在本仓库 Rust 侧，第二条解析路径只会带来漂移。

## 命令

```bash
# P0：真实日志画像（频率/耗时/分块/降级/模型分桶）
aemeath eval compact telemetry \
    --log ~/.agents/logs/context.log --since 2026-10-01 \
    --output eval/compact/results/telemetry_baseline_2026-10.json

# P1：从真实 session dataset 导出 case
aemeath eval compact export \
    --root ~/.agents/session --limit 8 --output-dir /tmp/compact-cases

# P1：按 case 计算确定性指标（需要压缩输出 <case_id>.summary.txt）
aemeath eval compact score \
    --cases /tmp/compact-cases --summaries /tmp/compact-summaries \
    --output eval/compact/results/run_eval.json

# P1 执行面：对导出的 case 跑一次真实压缩（走生产装配与管线）
aemeath eval compact run \
    --cases /tmp/compact-cases --output-dir /tmp/compact-run --limit 3

# 导出真实压缩大 session（生产数据：--only-compacted + early 规模门槛）
aemeath eval compact export --only-compacted --min-compacted-tokens 100000 \
    --limit 3 --output-dir /tmp/cases-big

# 续接问答（P3，两步式）：先出题落盘（题库固定），再多档/多摘要复用同一题库
aemeath eval compact quiz generate \
    --cases /tmp/compact-cases --model "Volcengine/deepseek-v4.1-flash" \
    --reasoning max --limit 1 --output /tmp/quiz-questions.json

aemeath eval compact quiz answer \
    --cases /tmp/compact-cases --questions /tmp/quiz-questions.json \
    --summaries /tmp/run-low \
    --model "Volcengine/deepseek-v4.1-flash" \
    --judge "OmniRoute/gpt-6.1-sol" --reasoning max \
    --limit 1 --output /tmp/answer-low.json

# 真实摘要质量（must_keep 召回 + 压缩率，用已落盘摘要，不重跑压缩）
aemeath eval compact recall \
    --root ~/.agents/session --limit 200 \
    --output eval/compact/results/recall_baseline.json

# 生产实际反馈指标（重问率/重复读取/错误率/中断/不满/成本）
aemeath eval compact feedback \
    --root ~/.agents/session --limit 200 \
    --output eval/compact/results/feedback_baseline.json
```

`telemetry` / `export` / `score` 都是只读 + 计算；省略 `--output` 时打印到 stdout。

## 评测边界（MUST 如实呈现）

- **确定性指标不是端到端质量**：`must_keep` 召回度量「typed id / 文件路径是否还在 summary 中」，是覆盖率代理，不判断语义等价、不判断模型能否续接任务。
- **P0 遥测只描述发生过什么**：频率、耗时、分块形状、降级；不评价摘要内容。日志未记录触发来源（自动/手动），因此不输出「自动压缩占比」。
- **历史日志字段缺口**：2026-10-28 之前的日志没有 `model=` / `quality=` / `elapsed_ms=`，分别归入 `unknown` 或按「开始→完成」时间戳推算，不与新日志混算。
- **判官不设默认**（P3）：语义判定由 `--judge <provider/model>` 在评测时显式指定；未指定时只跑确定性指标，不静默降级为某个默认判官。
- **跳过 case 不污染分母**：无压缩输出的 case 计 `skipped`；空 `must_keep` 不算 0 分。

## 实现位置

```
apps/cli/src/subcommand/eval/
  mod.rs          子命令分发与默认路径
  telemetry.rs    日志解析（新旧格式）+ 画像汇总
  dataset.rs      session dataset 读取（manifest → members），估算口径对齐 runtime
  cases.rs        case 导出、must_keep 抽取与限流、输入侧汇总
  score.rs        确定性指标（召回/压缩率/结构健康）
  feedback.rs     生产实际反馈指标（tail vs early 对比）
  recall.rs       真实摘要质量（must_keep 召回 + 压缩率）
  constants.rs    日志正则、阈值与噪声前缀
  *_tests.rs      单元测试（日志格式、dataset、抽取、分母规则）
eval/compact/
  results/        P0/P1 基线（真实数据）
  .gitignore      本地导出的 datasets/ 不入库
```

## 阶段状态

| 阶段 | 内容 | 状态 |
|---|---|---|
| P0 | 遥测基线 | ✅ Rust 实现，10 月真实数据已入库 |
| P1 | case 导出 + 确定性指标 + 单测 + 真实压缩执行面 | ✅ Rust 实现（metrics 待 #2136） |
| P2 | 多模型对照 | ✅ 由多次 `run --model X` 收集（无一次性矩阵命令：单模型失败不牵连其他） |
| P3 | 续接问答 e2e（判官 `--judge` 指定） | ✅ 已落地（判官校准集待做） |
| P4 | 回归门禁（确定性指标不劣于基线） | ⏳ |
| 生产反馈 | 重问率/重复读取/错误率/中断/不满/成本 | ✅ 已实现（趋势口径，不进 CI 门禁） |
| 摘要质量 | 真实摘要的 must_keep 召回 + 压缩率 | ✅ 已实现（不重跑压缩） |

### P1 执行面缺口

`score` 目前从 `--summaries` 目录读取压缩输出（`<case_id>.summary.txt`），**不会自己跑压缩**。生产路径应接 `aemeath eval compact run`：加载 case → 真实 runtime 装配 → 压缩 → 输出 summary 与 `CompactMetricsData`。该子命令未落地前 P2/P3 不出正式结论。

## 生产实际反馈指标（已实现：`eval compact feedback`）

数据来源：真实 session dataset。压缩点取 `session-state.compact.start_at`，
`early` = 被摘要覆盖的 committed steps，`tail` = 压缩后保留的 steps；
用户输入取自 `step.accepted_input.messages`（`outcome.messages` 只有模型输出与工具结果）。

| 指标 | 统计口径 | 数据来源 |
|---|---|---|
| 压缩后重问率 | 命中相似请求数 / 合格候选数；最近 5 个 ≥8 字符 user turn，与早期任一 ≥8 字符 user 消息 Jaccard ≥0.8；剔除注入；无早期请求/无候选/不完整样本为 `null` 并按原因排除 | steps + user messages |
| 压缩后重复读取率 | 分 Run 计算：`full_reads_total/full_first_reads/full_extra_reads/full_extra_reads_per_path`；tail 另计历史重读 `tail_history_reread_rate`、`tail_within_run_repeated`、`tail_extra_reads_per_path`，其去重路径与额外读取同样按 Run 分开；A/B/C 读 6/3/1 次 → 全程 7/10、每路径 7/3；跨 Run 首读不算重复；无 Run 归属时读取指标为 `null` 并标 `run attribution unavailable` | tool_use 路径 + step.run_id |
| 工具错误率 | early/tail 分别按 tool_result 计；零分母为 `null`；只汇总完整样本 | step outcome / tool_result |
| 中断/取消率 | tail interrupted steps 计数；无有效 Compact 样本为 `null` | step finalize_cause |
| 显式不满信号 | 「前面说过/不是说了」等弱信号，只做趋势；无有效 Compact 样本为 `null` | user messages |
| 总 Token | 按 Step outcome 的 `api_input_tokens` 汇总 early/tail，可能为 `null`（无记录）；同时输出 `*_observed_steps/*_expected_steps/*_coverage`，缺失记录不补零、部分缺失标 `partial usage records`。当前只汇总该 session committed steps（含已归属的子 Run Step，若存在）；跨审计的 main/sub 归属与 output token 需 usage 审计，未接入时不得宣称覆盖完整 | step outcome / usage 审计（部分未接入） |
| 延迟 | 每 Step `duration_ms` 的均值与最近秩（nearest-rank）p50/p95，分 early/tail，单位毫秒；输出 `sample_count/expected_steps/unmeasurable_reason`，无记录为 `null` | step outcome |
| 缓存命中率 | 本反馈命令不读取 usage 审计，不输出该字段（未观测不得报 0）；需按 provider usage 审计关联后单独计算 | usage 审计（未接入） |

数据加载器逐项核对引用、游标、步骤内容和终态。缺少步骤或终态、消息格式错误等情况记为 `incomplete sample`，不参与全程或压缩后指标的计算。缺少压缩游标对应的步骤时标记 `compact cursor step missing`。

未压缩的会话仍可计算按 Run 归属的全程读取指标，压缩后指标为 `null`。跨会话的加权比例使用同一组有效样本的分子和分母总和。报告单列有效数、排除数和原因。这些指标用于观察版本趋势。

实现细节：重问只比较 ≥8 字符的实质请求（短指令不参与），观察压缩后最近 5 个 user turn，字符 bigram Jaccard ≥0.8 记命中；`<system-reminder>` / `<hook-feedback>` 等注入块不计入用户输入。百分位采用最近秩：升序排序后取第 `ceil(q*n)` 个样本（1-based）。

`--limit` 按扫描到的数据集计数。缺少 `primary/manifest.json` 等加载失败项会计入 `sessions_load_failed`，详情见 `load_failures`。每个 `(run_id, step_id)` 只能出现一次，并且必须与成员游标和步骤内部标识一致。重复、空白或错配的引用计入 `malformed_references`。

可用 `aemeath eval compact feedback --root <会话副本目录> --limit 200` 生成报告。`apps/cli/src/subcommand/eval/` 中的 `dataset_tests.rs` 和 `feedback_tests.rs` 覆盖跨会话加权、跨 Run 读取、缺失数据、延迟分位及加载失败等情况。

## 基线（真实数据）

> 下列历史基线（含 `feedback_baseline.json`）保留当时口径与数值，不追溯改写；跨版本对照时必须标注字段/口径差异与不可比项，不能直接拿旧基线数额当当前通过证据。

### P0（2026-10，122 次压缩）

| 指标 | 值 |
|---|---|
| 单次耗时 | p50 20086ms / p95 77063ms / max 758318ms |
| early_tokens | p50 185789 / p95 542328 / max 1004355 |
| map 分块 | 112 次走 map；chunks p50 6 / p95 15 / max 26 |
| 降级块数累计 | 195 |
| 模型分桶 | 全部 `unknown`（历史日志无 `model=`；需 #2132 合入后新日志） |

### P1 输入侧（8 个真实 case，上限 300 万 token）

| 指标 | p50 | p95 | max |
|---|---|---|---|
| message_count | 648 | 8365 | 8365 |
| estimated_tokens | 479560 | 2296755 | 2296755 |
| must_keep（上限 200） | 200 | 200 | 200 |

### 多模型对照（1 case，#2148 修复后；由多次 `run --model` 收集）

| 模型 | quality | 耗时 | summary | must_keep 召回 |
|---|---|---|---|---|
| Bailian/deepseek-v4.1-flash | Llm | 223.8s | 12941 chars | 0.078 |
| Zhipu/glm-5.3-flash | Llm | 72.4s | 10918 chars | 0.102 |

对照首跑曾暴露 #2148（server_effort_map 抬升 Off 与 InvocationScope
「effective≤requested」校验冲突：Zhipu 系 compact LLM 调用必失败、五块全降级、
1.5s 假完成），本仓已顺手修复（放宽该校验，归并表为权威）。修复前 glm 行为
PartialMapFallback ×5、召回 0.349（虚高）——**degraded 行的召回不可比**。

### 已归档评测记录

`results/quiz_01a182e6_report.md`：真实会话 01a182e6（814K token）的三档 compact ×
60 题续接问答完整记录（含三轮题库反转的方法学教训与复现命令）；原始数据
`results/quiz_01a182e6_{questions,compact-low,compact-high,compact-max}_tier60.json`。

结论：**默认档保持 low**（low 83% / high 90% / max 88%，high 成本 1.45×、max 2.7×）。

### 出题标准决定结论（两次反转的教训，必读）

| 题库 | early 正确率（low/high/max） | 看起来的结论 |
|---|---|---|
| 19 题（含环境读取类：路径/函数签名/分支名） | 0.57 / 0.71 / 0.86 | "档位提升显著，默认应 max" |
| 60 题（只考语义决策类：decision/tradeoff/constraint/objective/root_cause） | 0.90 / 0.95 / 0.85 | "三档都够用，无差异，默认 low" |

**环境读取类事实（文件路径、行号、分支名、commit、函数签名、命令输出）本就该被
摘要抽象掉**，拿它出题等于测「摘要能否无损存盘」，会系统性放大档位差异。
当前出题 prompt 已明确禁止该类题目，只允许语义决策类。

### 二维矩阵（19 题旧题库，仅作方法学对照，结论已被 60 题推翻）

| compact 档 | 压缩耗时 | ms/1K | summary | 答题 low | 答题 max | early（两种答题档） |
|---|---|---|---|---|---|---|
| low | 150s | 184.8 | 130587 | 13/19 | 14/19 | **0.57 / 0.57** |
| high | 217s | 266.5 | 135876 | 15/19 | 16/19 | **0.71 / 0.71** |
| max | 405s | 496.7 | 150748 | 17/19 | 16/19 | **0.86 / 0.86** |

结论（与 6 题样本相反，样本量是关键）：

1. **档位提升显著提升质量**：low 68% → high 79% → max 89%（+21pp），代价 2.7× 耗时；
2. **early 段完全由 compact 档决定**（答题档 low/max 下 0.57/0.71/0.86 逐档一致）——
   早期信息保留差异来自摘要质量，不是答题能力；early 正确率可直接作档位质量核心指标；
3. mid 段恒 1.0；recent 段 ±1~2 题抖动属小样本噪声；
4. 该结论基于含环境读取类的题库，**已被 60 题语义题库推翻**：三档均 90%+、无显著差异，默认档定为 **low**。

### 续接问答（high 档思考，真实大 session，一步式历史记录）

run（--reasoning high）：`quality=Llm`、550s、summary 60865 chars。
quiz：6 题判对 3（rate 0.5）；**per_epoch：early 0.0 / mid 1.0 / recent 0.5**——
early（最老）最差，正是「多次压缩后早期决断记忆衰减」方向的首个信号（单 case，
多 case 收集后确认）。用量：出题 40.4 万 input/4232 thinking；答题 3.6 万 input；
判卷 10865 output/10338 thinking。

### 续接问答（off 档对照，44.5 万 token、真实压缩点 early≈28 万 token）

run：`quality=Llm`、3.6 分钟、summary 49706 chars。
quiz（出题预算 800K token、glm-5.3 出题答题、qwen3.8-max 判卷）：6 题（early/mid/recent
各 2 题，题目为真实工程决断：review 结论、gate 分类、must-fix、阶段划分）答 6、
判对 3、correct_rate **0.5**；per_epoch：early 0.5 / mid 0.5 / recent 0.5
（单 case 无衰减差异，多 case 收集后才有统计意义——机制已就位，
专门验证「多次压缩后早期决断的记忆衰减」）。

小 session 首跑（20 万 token）：5 题判对 2、rate 0.4；判错项为细粒度事实，
与 recall 0.078 信号一致。correct_rate 是续接可用性代理，只做版本间对比。

### 摘要质量（199 个 session，13 个有压缩；已落盘摘要）

| 指标 | 值 |
|---|---|
| must_keep 召回 | 均值 0.216 / p50 0.205 |
| 压缩率（摘要 token / early token） | 均值 0.021 / p50 0.022 |
| early_tokens p50 | 462718 |

**解读口径（MUST 如实呈现）**：召回 0.22 不代表压缩质量差——摘要是抽象归纳，
不可能保留早期历史里的全部 typed id / 文件路径。它是**保留率基线**：用于
版本对比（同一会话不同压缩策略/模型）与解释「压缩后重复读取 310 次」的关系，
不能单独作为质量结论；续接可用性需 P3 真模型问答。

### 生产反馈（199 个 session，13 个有压缩）

| 指标 | 值 |
|---|---|
| 重问率（压缩后 5 turn 内、≥8 字符） | 0.0（无命中） |
| 压缩后重复读取路径 | 310 |
| 工具错误率 early → tail | 7.13% → 5.94% |
| 压缩后中断 steps | 3 |
| 显式不满信号 | 1 |

## 判官口径（P3）

- `--judge <provider/model>`：评测时指定，代码与配置不写默认值。
- 必须**跨族**：不得与压缩候选模型重叠（避免自 preference bias）。
- `k=3` 多数投票，每次判定要求引用摘要原文片段作证据。
- 落地前用 20–30 条人工 gold 校准，一致率 **≥ 0.9** 才可用；与第二判官分歧 > 10% 时先改 rubric。
- 判官空响应/失败计为「judge 不可用」，不得计入「压缩失败」。
