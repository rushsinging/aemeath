# Workflow · 模块总览

> 层级：02-modules / workflow（模块战术设计）
> 状态：Target（MVP 已实现，开关默认关闭；#2160 底层化定稿，P0–P5 分期实施中）｜Milestone：v0.2.0｜对应 Issue：[#555](https://github.com/rushsinging/aemeath/issues/555) / [#2160](https://github.com/rushsinging/aemeath/issues/2160)
> 本目录描述 Workflow Graph 的目标设计：Workflow 是独立 Bounded Context，承担 Session 级 Graph orchestration。[01-workflow-design.md](01-workflow-design.md) 是**唯一设计真相源**；旧 Reasoning Graph 设计仅以退役历史说明保留。

## 文档索引

| 编号 | 文档 | 内容 |
|---|---|---|
| 01 | [01-workflow-design.md](01-workflow-design.md) | **唯一设计真相源**：Workflow / Runtime / LLM 边界，Graph 创建与 Kernel 不变量，八个 `workflow_*` Tool 协议（含执行轨迹检索），五状态生命周期与 ActiveMode，Node 五状态含 Stopped，Replanning continuation，持久化与 `/clear`，不变量与 POST-MVP 清单；§15 底层化定稿（D1–D6：全程激活 / Selecting / main 禁写 / agent 结论管道 / 两级上下文 / sub 落盘，跨 workflow 检索与失真框架，P0–P5 分期；§15.9 节点工作索引：过程必留、索引可重建、locator 四元组、跨 dataset 只读回查）；§17 V2 唯一规范定义（写入口/trace 边界、持久化分层、节点完成规则表、轨迹检索、指标判定） |
| — | [01-reasoning-graph.md](01-reasoning-graph.md) | **退役历史说明**：旧 Reasoning Graph（五节点固定 effort 状态机、ReasoningPort、Reasoning Node）设计，仅供追溯，不再是 Target |

## 定位

Workflow 是**支撑域 BC**，Session 级 Graph orchestration 的拥有者：

- Workflow 拥有 **Graph Definition / Node / Edge / State**；只允许 DAG，**禁止**回边、自环与 Failure Routing。
- Graph 有且只有一个普通 root 与一个显式 CompleteNode；CompleteNode 身份在 Workflow 生命周期内稳定，不承担用户确认，也不执行可能失败的业务工作。
- **八个 `workflow_*` Tool**：`workflow_create` / `workflow_list` / `workflow_query` / `workflow_update` / `workflow_update_node` / `workflow_replan` / `workflow_locate_trace` / `workflow_fetch_trace`。命名规则 `workflow_<动作>` 或 `workflow_<动作>_<对象>`（原 `workflow_node_update` 已改名，不保留 alias）。它们始终出现在 Tool Schema，仍受全局开关、Policy、Hook、用户审批与执行期复验约束。
- **WorkflowStatus 五状态**：Active / Inactive / Completed / Cancelled / Failed；Active 内区分 Executing / Replanning 两种模式。Inactive 携带 `pending_mode`，从 Replanning 挂起后恢复仍回 Replanning。
- **NodeStatus 五状态**：Pending / Active / Completed / Failed / Stopped。Failed 与 Stopped 是互不相同的不可逆终态；任一 Active Node 失败即让整个 Workflow 进入 Replanning，其他并行分支原子转 Stopped。
- **Replan 使用 continuation subgraph**：`ReplanBoundary` 表达历史来源（不是 Node、不是 Edge），`entry_node_ids` 声明新入口，`rejoin_edges` 必须汇入既有 Pending 非 CompleteNode；不得直接连接或替换 CompleteNode。
- **Node Role 是语义标签**：Role 级 Tool 裁剪仍为 POST-MVP；但 #2160 D3 提前落地 main run 全局固定 Profile（永久禁写，白名单见真相源 §11.1 / §15.3）。
- **Loop 不是 Runtime 类型，也不是特殊 Graph 节点**：重复工作通过 Replanning 提交新的 continuation subgraph 表达，不通过回边或自环。

## 与 Runtime 的边界

```text
Runtime
├─ 构造 Context Window 与 Prompt
├─ 调用 LLM
├─ 路由八个 workflow_* Tool（Policy / Hook / 审批 / 复验）
└─ 装配稳定规则（system prompt）与状态提示（Reminder）

Workflow
├─ 校验 Graph 结构不变量（Kernel）
├─ 维护 Node 状态机与聚合生命周期状态机
├─ 校验并提交 continuation subgraph
└─ 持久化 Session 索引与实体快照
```

Workflow **不**创建、调度、暂停或终止 Run；**不**调用 LLM；**不**执行 Tool；**不**解释执行事实的业务含义。

## 相关文档

- [01-workflow-design.md](01-workflow-design.md) —— 设计真相源
- [docs/design/02-modules/README.md](../README.md) —— 模块文档索引
- [specs/3.10-storage.md](../../../../specs/3.10-storage.md) §3.10.2.1 —— Workflow 落盘与统一清理契约

## 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-10-26 | 目录级说明同步六 Tool、五状态生命周期与 Replanning continuation 口径 | [#2090](https://github.com/rushsinging/aemeath/issues/2090) |
| 2026-10-29 | 按已落地实现（#2082–#2089）重写：DAG 禁回边自环、六 Tool、五状态、Stopped、continuation、Node Role MVP 不启用 | [#2091](https://github.com/rushsinging/aemeath/issues/2091) |
| 2026-11-02 | #2160 底层化定稿：真相源新增 §15 与 §4.4 等配套修订，索引同步 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2161](https://github.com/rushsinging/aemeath/issues/2161) |
| 2026-12-14 | E5 定向查询与证据收口：目标损坏 Unavailable、无关损坏隔离、写权限不变（#2245 F8） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E4 样本归属与完整性：tail 能力归属、loader 完整性、无 Compact 专项隔离（#2245 F5–F7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E3 初始化与索引安全：加载失败传播、空 context 保护、project_dir 合并更新（#2245 F3） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E2 候选状态与发布边界：失败不发布、恢复阻塞写入、trace 单次发布（#2245 F2） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E1 事务身份与锁内校验：并发取代单胜者、旧 intent 不回退索引（#2245 F1/F4） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | D5 证据收口：预算迁移表唯一状态、边界用例与第四轮证据（#2243 RRR8） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D4b replan 诊断：有候选时 InvalidReplanInput，无候选才 WorkflowCannotContinue（#2243 RRR7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D4a 全程成本：无 Compact 纳入、Run 缺失排除与全程合计（#2243 RRR6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D3 轨迹可见性：项目级只读可见性、真实创建/索引缺失贯通（#2243 RRR4/RRR5） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D2 评测样本偏差：有效样本加权、RunStep 能力标记与真实 loader 贯通（#2243 RRR2/RRR3） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D1 跨图提交恢复：supersede intent 事务与幂等恢复（#2243 RRR1） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | C5 文档证据：预算迁移表、§5.9 去重、第三轮 RR1–RR9 分层证据（#2242 RR8/RR9） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C4 跨图准入：有合法 rejoin target 时禁止 supersede（#2242 RR7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C3 概览可见性：空图/未知/索引缺失/存储不可用分层（#2242 RR6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C2 评测统计：tool_use 分母、加权重问率、按 Run 读取统计、null 不可测原因（#2242 RR2–RR5） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C1 节点并发：本节点 Running attempt 隔离、workflow 级全局在途检查（#2242 RR1） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | B5 证据收口：修正 tools 入站锚点、重写 S7 报告 R1–R12 证据表（#2233 R11/R12） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B4 评测：六项指标口径、分母、不可测条件、±5% 判定与复算样例（#2233 R3/R4/R10） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B3 身份和恢复：跨图接续状态表、supersedes 输入、逐工具身份推断契约（#2233 R5/R6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B2 轨迹与节点：节点概览、统一续读游标、完成矩阵回归（#2233 R2/R7/R8） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B1 规范归位：删除旧并发断言、§9 收敛为动机、新增 §17.6 规范归属表（#2233 R1/R9） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | S7 真相源收敛：新增 §17 唯一规范定义，旧章节改为引用；索引同步 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2222](https://github.com/rushsinging/aemeath/issues/2222) |
