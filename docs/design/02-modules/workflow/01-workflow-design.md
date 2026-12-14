# Workflow · 模块设计

> 状态：Target（MVP 已实现，开关默认关闭）｜Milestone：v0.2.0｜对应 Issue：[#555](https://github.com/rushsinging/aemeath/issues/555)
> 层级：02-modules / workflow（模块战术设计）
>
> 本文是 Workflow Graph 的**唯一设计真相源**。实现见 `agent/features/workflow/**` 与
> `agent/features/tools/src/adapters/workflow_tool.rs`。尚未拍板的目标机制集中列于
> 《11. POST-MVP 移出清单》，正文不假装其已定。

## 1. 核心定位

### 1.1 Runtime

Runtime 负责一次 Run 的执行生命周期：

```text
Run
  ├─ 接收用户或后台运行时触发的输入
  ├─ 构造 Context Window 与 Prompt
  ├─ 通过 Prompt 调用 LLM
  ├─ 处理 LLM 返回的 Tool Call
  ├─ 执行 Tool / Policy / Hook / Interaction
  ├─ 将 Tool Result 放回下一次 Prompt
  ├─ 管理 RunStep、取消、暂停、失败和终态
  └─ 发布 Run / Step finalized facts
```

Runtime **只能通过 Prompt 调动 LLM**。Runtime 不直接调用 Workflow 内部的 LLM，也不把
Workflow 聚合对象直接传给 LLM。

Runtime 不负责：

- 理解完整 Workflow 业务语义；
- 判断用户整体目标是否完成；
- 自动替用户决定 Run 与 Run 之间是否继续。

Runtime 原则上不直接修改 Workflow Definition、Node State 或 Workflow State；#2160 Q1
职责线重写后仅开放两个固定写入口，其余维持禁止：

1. **默认建图**——`workflow.enabled=true` 且符合 D1 条件时，由 Runtime 创建
   `plan→done` 最小图（§15.2）；
2. **agent 结论草稿写入**——agent 完成时把结论写入服务节点的草稿位（§15.4）。

节点完成 / 失败 / Replan / 终态提交等业务语义仍只能由 LLM 经八个 Tool 提交。

Runtime 为组织上下文而读取当前 Active Workflow 的 `workflow_id` 与 `ActiveMode`，这是内部
装配职责，不等于执行 Workflow 语义操作。执行轨迹事件由 Workflow backend 写入 trace store，
是派生索引而非业务写入；写入口与 trace 的唯一边界定义见 §17.1。

### 1.2 LLM

LLM 是 Runtime 通过 Prompt 调用的模型能力。LLM 不拥有 Workflow 状态，也不直接修改
Workflow。

LLM 可以：

- 通过普通 Tool 执行实际工作；
- 通过八个 `workflow_*` Tool 创建、查询、推进、重规划、结束 Workflow。

LLM 不负责：

- 直接写 Workflow 存储；
- 绕过 Runtime 的 ToolOrchestration；
- 实现 Runtime 的 Tool Policy、Hook 或用户审批。

### 1.3 Workflow

Workflow 是**支撑域 BC**，Session 级 Graph orchestration 的拥有者：

- 拥有 Graph Definition / Node / Edge / State；
- 拥有 Node 状态机、聚合生命周期状态机与结构不变量校验（Kernel）；
- 拥有 continuation subgraph 的校验与提交；
- **不**创建、调度、暂停或终止 Run；
- **不**调用 LLM、不执行 Tool；
- **不**负责计时、后台唤醒或通知路由。

Workflow 与 Runtime 只通过两条缝协作：八个 `workflow_*` Tool（LLM 经 Runtime 调用）与
只读状态查询（Runtime 装配提示用）。

## 2. 创建与生命周期

### 2.1 创建

```text
LLM 调用 workflow_create
  ↓
Runtime ToolOrchestration（Policy / Hook / 审批 / 复验）
  ↓
Workflow Application → Kernel 校验完整 DAG
  ↓
创建为 Active(Executing)，root 成为唯一初始 Active Node
  ↓
Tool Result 回到下一次 Prompt
```

`workflow_create` 一次提交完整 Graph 提案，不是先创建空容器。核心语义：

```text
CreateWorkflowSpec
  ├─ name
  ├─ objective
  ├─ root_node_id
  ├─ nodes: [NodeDefinition]
  └─ edges: [EdgeDefinition]
```

创建成功时：

- root 是唯一无前驱节点，且必须是普通业务 Node；
- root 成为唯一初始 Active Node，其余 Node 初始 Pending；
- Workflow 进入 `Active(Executing)`；
- 若 Session 已存在 Active Workflow，创建被拒绝并返回 `ActiveWorkflowAlreadyExists`；
  LLM 必须先显式 `workflow_update(deactivate)`；
- 创建失败不留下半成品。

**Runtime 默认建图（D1，#2160）**：`workflow.enabled=true` 时，session 开始 / resume /
clear 后若无 Active Workflow 且无 Inactive 候选，Runtime 经上述固定入口直接创建
`plan→done` 最小图（root 为 Planner 角色的 WorkNode，唯一后继为 CompleteNode），不经
LLM 提交。存在 Inactive 候选时不默认建图，进入 Selecting（§2.2）。非对话 Run（sub run、
后台 wakeup、RSI 等）不触发默认建图。

MVP 不在领域层设置固定节点数、Edge 数或描述长度上限；通用请求体大小、解析、内存与
系统资源保护仍然生效。

### 2.2 WorkflowStatus 与 ActiveMode

WorkflowStatus 是五个并列状态，不使用 Open / Closed 两层包装：

```text
WorkflowStatus
  ├─ Active
  ├─ Inactive
  ├─ Completed
  ├─ Cancelled
  └─ Failed
```

`Replanning` 不是 Node，也不是第六个 WorkflowStatus；它与 `Executing` 一起构成 Active
Workflow 的模式：

```text
ActiveMode
  ├─ Executing
  └─ Replanning
```

合法迁移：

```text
Active(Executing)    ──node fail────▶ Active(Replanning)
Active(Replanning)   ──replan ok────▶ Active(Executing)
Active(Executing)    ──deactivate───▶ Inactive(pending_mode=None)
Active(Replanning)   ──deactivate───▶ Inactive(pending_mode=Replanning)
Inactive(None)       ──activate────▶ Active(Executing)
Inactive(Replanning) ──activate────▶ Active(Replanning)
Active(Executing)    ──complete────▶ Completed
Active(Executing)    ──cancel──────▶ Cancelled
Active(Replanning)   ──cancel──────▶ Cancelled
Inactive             ──cancel──────▶ Cancelled
Active(Replanning)   ──fail────────▶ Failed
```

`Active(Replanning)` 允许 `deactivate` 与 `cancel`，拒绝 `complete`。

`deactivate` 是通用生命周期操作，不专属于任何模式：用户临时挂起 Workflow（例如被其他
事务打断）时使用。它**不清除** ActiveMode——从 `Active(Replanning)` 进入 Inactive 时保留
待恢复模式 `Replanning`，再次 `activate` 回到 `Active(Replanning)`，而不是
`Active(Executing)`。理由是 Graph 中存在 Failed Node 且尚未提交 continuation 时，直接回到
Executing 会让旧 DAG 带着失败路径继续推进，违反已冻结不变量。

因此 Inactive 携带一个 `pending_mode`：

```text
Inactive(pending_mode = None | Replanning)
```

状态与模式语义：

- `Active(Executing)`：Session 同一时刻最多一个；按 Active Node 推进当前 DAG；
- `Active(Replanning)`：任一 Active Node 被 LLM 显式标记 Failed 后立即进入；其他并行
  Active Node 原子转为 Stopped，旧 Graph 不再推进；Runtime 执行可以跨零到多个 Node 或
  服务整个 Workflow，不要求在 Replan 前全部停止；
- `Inactive`：执行屏障，不改变领域状态；不注入任何提示；activate 后按 `pending_mode` 恢复；
- `Completed` / `Cancelled` / `Failed`：不可逆终态，不能重新激活，不再接受节点更新或 Replan。

create / activate 不自动替换当前 Active Workflow。deactivate 不结束当前 Run，也不自动创建
新 Run。Workflow 不自动进入 Completed 或 Failed：CompleteNode 完成后仍须 LLM 显式
`workflow_update(complete)`（最小图未分裂时例外，见下方 D2 原子收口）；Replanning 判定
无法继续时仍须 LLM 显式 `workflow_update(fail)`。

`Suspended`、`Sleeping`、`AwaitingUser` 不是 WorkflowStatus 或 ActiveMode，分别属于 Runtime
Run、Runtime Goal 或后台任务能力。

**Selecting（D1 配套，#2160 Q3）**：全程激活要求任何时刻存在 Active Workflow。无 Active
且存在 Inactive 候选时，系统进入 **Session 级协调状态** `SessionWorkflowMode = Executing |
Selecting`（存 session 元数据，不是第六个 WorkflowStatus）：Selecting 下工具分发层只放行
`workflow_create / workflow_update(activate) / workflow_list / workflow_query` 以及只读历史
检索 `workflow_locate_trace / workflow_fetch_trace`（已完成 workflow 的结论与过程仍须可
回查），其余工具一律 typed error（错误文本带候选列表）。activate / create 成功后回到
Executing。这是与 Replanning 同构的状态硬约束，不是提示约束。无退出通道：用户说「先不做
计划」也只能建最小图走 D2 简单出口。`SessionWorkflowMode` 由独立
`SessionWorkflowContext` 持有并经 `WorkflowPersistence::save_context` 持久化：resume 时按
索引恢复 active 指针与 mode，`/clear` 时随 session 上下文重置，不写入 WorkflowStatus。
sub run 有独立 SessionState，不受该模式约束。

**简单出口（D2，#2160）**：允许条件、参数与拒绝语义的唯一规范表见 §17.3。设计动机是让
一问一答场景的固定开销收敛为一次工具调用；图一旦分裂过则回到常规显式提交流程。

### 2.3 Session reset（`/clear`）

`/clear` 是 Session reset，**只处理 Session 可见性，不删除 Workflow 实体**：

- Session 内只保存 Workflow 索引引用（`workflow_id` 集合）与 active 指针，Workflow 实体
  独立存储；
- `/clear` 清空对话上下文，并同步移除该 Session 的全部 Workflow 引用与 active 指针；
- 之后 `workflow_list` 返回空，不再显示 `/clear` 之前的 Workflow；
- Workflow 实体仍然留在磁盘，成为无引用数据，不由 `/clear` 负责擦除；
- 已失去引用的 Workflow 拒绝任何按 `workflow_id` 的直接查询与操作，返回
  `WorkflowNotVisible`，不提供隐式复活路径。**例外（#2160 跨 workflow 检索）**：
  Completed / Cancelled 终态实体放开只读检索——`workflow_list` 可按 status 过滤列出、
  `workflow_query` 可按 id 读取结论与证据引用（§15.6），供后续 workflow 回查历史；
  终态不可写、不可复活的状态机约束不变；
- 落盘内容的物理清理由统一的清理能力负责（见 §2.4），不新增 `workflow_clear` Tool，也不
  把清理做成用户直接操作 Workflow 的语义。

### 2.4 落盘与统一清理

```text
~/.aemeath/state/workflows/
├── index/{session_id}.json      workflow_id 集合 + active 指针 + 每个 workflow 的已提交 revision
├── entities/{workflow_id}.json  聚合快照
└── trace/{workflow_id}.jsonl    执行轨迹索引（§15.9；append-only，可重建）
```

- 单文件实体快照使用 temp + rename 原子替换；实体与索引的统一提交、revision 校验与
  `prev` 代回退见 §17.2；trace journal 是派生索引，写入 fail-open 且可重建；
- 索引引用缺失实体、实体 JSON 损坏 → fail-closed（`PersistenceError::Corrupt`），**NEVER**
  静默重置；
- resume 按索引加载全部实体，恢复 `WorkflowStatus`、`ActiveMode`、`pending_mode` 与全部
  Node 状态 / 结论 / 证据 / 出口。

统一清理（`aemeath cleanup`）回收无引用实体：

- 汇总全部 Session 索引引用（含 active 指针），只删除无引用实体；
- `--dry-run` 只列出、`--yes` 跳过确认；默认先预览再交互确认，不可恢复；
- **MUST** 幂等：重复执行不再删除；
- 索引损坏时 **MUST** 拒绝清理任何实体（fail-closed）；
- 清理是用户显式运维动作，**NEVER** 暴露为 `workflow_*` Tool。

## 3. Graph 领域模型

### 3.1 Node 类型与状态

MVP 有三类 Node：

```text
NodeKind
  ├─ WorkNode       // 普通业务工作节点，root 也属于此类
  ├─ ConfirmNode    // 通用确认语义节点
  └─ CompleteNode   // 唯一正常拓扑出口
```

所有 Node 使用统一状态：

```text
NodeStatus
  ├─ Pending
  ├─ Active
  ├─ Completed
  ├─ Failed
  └─ Stopped
```

约束：

- root 是普通业务 Node，不是虚拟结构节点；
- CompleteNode 是显式特殊 Node 类型，不通过「唯一无后继普通节点」隐式识别；它在 Workflow
  创建时确定，生命周期内保持唯一且身份稳定；
- CompleteNode 只汇总最终结论、关键证据和交付结果，不承担用户确认，也不执行可能失败的
  业务工作；所有可能失败的验收、测试或交付工作必须位于它的前驱 Node；
- Replan 不创建、替换或修改 CompleteNode，也不能让 continuation subgraph 直接连接
  CompleteNode；
- ConfirmNode 可出现在 Graph 任意合法位置，是否影响最终完成只由拓扑关系表达；
- `Completed` / `Failed` / `Stopped` 是 Node 终态，禁止恢复为 Active 或改成另一终态；
- 只有 LLM 可通过 `workflow_update_node(fail)` 将 Active Node 显式标记为 Failed；
  Runtime、Tool 或后台任务失败只形成事实，不自动映射为 Node Failed；
- 任一 Active Node 进入 Failed 后，Workflow 立即从 `Active(Executing)` 切换为
  `Active(Replanning)`，所有其他并行 Active Node 在同一领域提交中进入 Stopped；Stopped
  表示旧计划下的执行资格已撤销，不是成功或业务失败，不满足 AND-join，也不自动激活旧后继；
- Workflow 只提交 Node 状态变化，不直接停止 Run。Runtime Run、Sub-agent、Tool Call 或后台
  任务可以跨零到多个 Node，也可以服务整个 Workflow；Node 进入 Stopped 不构成机械取消这些
  执行的命令；
- 旧执行在 Replan 前后返回的结果、错误和副作用信息只形成 facts。它们不能让 Stopped Node
  自动转为 Completed / Failed，不能触发旧出口，不能激活旧后继，也不能自动改写已提交的
  新 Graph。

### 3.2 Kernel 结构不变量

确定性 Kernel 在创建与 Replan 时校验。错误统一为
`GraphInvariantViolation { reason, subject }`，`reason` 取值：

```text
MissingNode               引用指向未定义 Node
MultipleRoots             无前驱 Node 不唯一，或与 root_node_id 不一致
RootIsSpecialKind         root 不是 WorkNode
MissingCompleteNode       没有 CompleteNode
MultipleCompleteNodes     多于一个 CompleteNode
CompleteNodeHasSuccessor  CompleteNode 有出边
NodeWithoutSuccessor      非 CompleteNode 无出边
UnreachableNode           从 root 不可达
NoPathToCompleteNode      不存在到 CompleteNode 的有向路径
CycleDetected             存在环
SelfLoop                  自环
RoleOnSpecialKind         Confirm / Complete 携带 role
WorkNodeMissingRole       WorkNode 缺 role
```

创建时全量校验（固定优先级，测试依赖该顺序断言具体 reason）：

1. Edge 端点与 root 引用存在；
2. 无自环；
3. 无环（三色 DFS）；
4. 唯一 CompleteNode；
5. CompleteNode 无后继；
6. 唯一 root；
7. root 是 WorkNode；
8. Role 约束（WorkNode 必须有 Role，Confirm / Complete 禁止 Role）；
9. 从 root 可达全部 Node（BFS）；
10. 非 CompleteNode 至少一个后继；
11. 非 CompleteNode 存在到 CompleteNode 的路径（逆向 BFS）。

### 3.3 Edge、出口决定与节点激活

Graph 只保存静态 Edge；Edge 不包含由 Kernel 解释的业务条件。LLM 完成 Active Node 时，通过
`workflow_update_node` 同时提交结果、证据引用和一个或多个出口决定：

```text
SuccessorDecision = discriminated union
  ├─ Select { node_id, reason }
  └─ Create { node: NodeDefinition, next_node_id, reason }
```

规则：

- `Select.node_id` 必须是扩展前的静态**直接后继**，不是「可达后继」；`reason` 必填；
- `Create.node` 只允许 Work / Confirm，真实 `wnd_` id 由协议层生成；禁止创建第二个
  CompleteNode；`completion_criteria` 必填；
- `Create.next_node_id` 必须是扩展前已存在节点，同批 create 不能互相引用；扩展后整图过
  Kernel，失败整次原子拒绝；
- `successors` 是本次执行的**完整出口集合**：未列出的当前 outgoing edge 本次标记 skipped，
  不参与激活与 join；静态边与 skipped 事实保留供审计；
- 多个 successor 表示并行路径；新节点链必须逐节点增量创建；
- 每个新节点经 `next_node_id` 继承「可达唯一 CompleteNode」不变量：原有节点按归纳假设可达
  done，因此新节点也必可达 done；禁止回指当前节点或其祖先形成环；
- 即使只有一个后继，也必须显式提交；同一目标重复提交被拒绝；
- LLM 提交的 `wnd_` 形态非法时直接返回输入错误并提示重新 query，**禁止**静默映射。

**服务节点与等待确认（#2160）**：

- 唯一 Active WorkNode 自动成为服务节点；多个 Active WorkNode 时必须由 main 显式
  `workflow_update_node(action=serve, node_id=...)` 选择，选择进入快照并可 resume；
- `serve` 不接受 conclusion / successors、不改变节点状态；被选节点关闭后选择自动失效；
- ConfirmNode Active 表示等待用户输入，**不提供服务节点且禁止业务 Agent**；收到答复后
  main 显式 complete Confirm 并选择后继；
- 只有 CompleteNode Active 时禁止匿名 Agent：旧目标已交付则先完成 done、收口 Workflow，
  再 `workflow_create` 新图；不得从 done 旁裸派。

**取代关系（#2160）**：`complete` 可选 `supersedes`，只允许引用同图已完成节点；它不修改
immutable 历史，只标记旧 summary 被新结论取代。窗口按 `completion_seq` 排序，较新的已验证
结论优先，并保留被取代节点的 evidence 指针供回查。

**main 区段归属（#2160）**：每个 main RunStep 在 Context 请求边界绑定当前服务节点并持久化；
节点完成时这些 step id 随 summary 退休，窗口只移除对应**已 finalized outcome**，用户输入、
未 finalized step 与 tool call/result 配对保持完整，canonical 永不修改。

### 3.4 隐式 AND-join

多前驱 Node（含 WorkNode、ConfirmNode、CompleteNode）使用隐式 AND-join：

- Completed 前驱的出边只有两种终态：显式选择了目标，或该边 skipped；两者都不再等待；
- Pending / Active 前驱仍可能到达目标，必须等待；
- Failed / Stopped / Skipped 前驱不消耗 join，也不阻塞激活；
- Pending 节点的全部入边都已 skipped 时，传播为 Skipped；其下游继续按相同规则传播；
- 目标的所有活动入边满足后只激活一次；活动入边为空时不激活；
- 若一次出口集合使唯一 CompleteNode 变为 Skipped，说明图已无活动路径，整次提交原子拒绝。

### 3.5 Node Role

Node Role 是 Workflow-owned 的系统预定义封闭集合，恰好包含：

```text
Planner / Explorer / Architect / Implementer / Verifier / Reviewer
```

Confirm / Complete 由 NodeKind 表达，不设置 Confirmer / Completer。Node 只引用 Role，不直接
声明 `allowed_tools`，也不支持在 Role 之上按 Node 增删 Tool。

> **Node Role 不裁剪普通 Tool，但约束 Agent 派发类别（#2160）。**
>
> 普通 Tool 可见性仍由 Run 级 Tool Profile、Policy、Hook 与用户审批决定；八个
> `workflow_*` Tool 始终可用。Role 也不发布 capability Profile。
>
> Sub-agent Role 是可配置的运行实例类别（`agents.names.<instance>.role`），与 Node Role
> 保持两套独立概念。Node Role 唯一映射一个 Sub-agent Role；同 role 的多个实例只代表
> 不同模型，不扩展能力语义。Agent schema 不变；派发入口在解析实例后按下表校验：
>
> | Node Role | 唯一 Sub-agent role_name |
> |---|---|
> | Planner | 无（plan 禁止派发业务 Agent） |
> | Explorer | `explorer` |
> | Architect | `planner` |
> | Implementer | `coder` |
> | Verifier | `tester` |
> | Reviewer | `reviewer` |
>
> 校验先于任何 workflow attempt / 草稿写入，被拒绝的派发不占当前 attempt。Node Role
> 不增加 `required_capabilities`；角色策略缺能力属于内部装配错误，不得转成用户问题。
>
> 具体普通 Tool 映射与装配契约见 §11 POST-MVP 清单。

### 3.6 Replanning、Replan 与不可变历史

Replanning 是 Active Workflow 的模式，不是 Node，也不是并列 WorkflowStatus。

触发与全局停止：

```text
任一 Active Node 提交 fail
  ↓
该 Node → Failed（结论与证据冻结）
  ↓
Workflow 立即 Active(Executing) → Active(Replanning)
  ↓
其他并行 Active Node 原子转为 Stopped
  ↓
旧 DAG 不再推进；Runtime 执行可继续存活
```

`workflow_update_node(fail)` 的 Tool Result 必须即时返回：已进入 Replanning、Failed Node 已
冻结、其他并行 Active Node 已转为 Stopped，以及合法下一步（query / replan / workflow fail）。

Replan 提交的领域结构：

```text
ReplanBoundary（历史来源，不是 Node 或执行 Edge）
├── trigger_node_id
├── stopped_node_ids
└── frozen_fact_refs

ContinuationSubgraph
├── boundary
├── new_nodes
├── new_edges
├── entry_node_ids
├── rejoin_edges
│   ├── from_node_id    continuation 出口
│   └── target_node_id  原 Graph 既有 Pending 非 CompleteNode
└── pending_rewrites
    ├── update
    └── remove
```

- ReplanBoundary 承接触发失败、冻结事实与 Stopped Node，仅表达 provenance；它不是 Node，
  不参与激活、完成或 AND-join，也不把 Failed / Stopped Node 伪装成成功前驱；
- continuation 用 `entry_node_ids` 声明新执行入口，必须通过一个或多个普通 rejoin Edge 汇入
  原 Graph 尚未发生的部分；
- 每个 rejoin target 必须是 Replan 前已存在、当前仍为 Pending 的非 CompleteNode；不得指向
  Active / Completed / Failed / Stopped Node，也不得指向本次新建 Node；
- 禁止创建、替换或修改 CompleteNode，也禁止 continuation 直接连接 CompleteNode；
- `pending_rewrites` 可修改、删除尚未生效的 Pending Node 与未发生 Edge；作用于非 Pending
  节点即返回 `NodeHistoryFrozen`；
- 若不存在合法 rejoin target，返回 `WorkflowCannotContinue`；不得通过新建普通「收口节点」
  再直连 CompleteNode 绕过。此时两条业务路径**互斥**，不能写成必然成功的连续步骤：

| 场景 | 原图状态要求 | 动作 | 结果 |
|---|---|---|---|
| 图内仍有合法汇入点 | Active(Replanning) | `workflow_replan` | 新 Plan Graph 生效，原模式回 Executing |
| 无合法汇入点且目标继续（提交经 intent 事务） | 旧图仍 Active(Replanning)，含 Failed 节点，且领域实时判定 `legal_rejoin_targets()` 为空 | `workflow_create(supersedes_workflow_id=旧图)` | 同一提交内旧图 Cancelled + superseded_by，新图 Active 并继承当前目标；若仍存在合法 rejoin target → `SupersedeBlockedByRejoin`，必须先 replan |
| 无合法汇入点且决定放弃 | Active(Replanning) | `workflow_update(fail)` | 原图进入终态 Failed；之后不能再 supersede |
| 旧图已终态（Completed/Failed/Cancelled） | 非 Active | 传入 `supersedes_workflow_id` | 拒绝，不创建新图 |
| 重复取代同一旧图 | 已 Cancelled | 再次传入 | 拒绝 |
| 越权修改冻结历史/CompleteNode | 任意 | replan 改写冻结节点 | `NodeHistoryFrozen` / Kernel 拒绝 |

replan 输入错误与“无合法汇入点”分开：空边、空入口、非法来源、错误/非法目标在有合法候选时返回 `InvalidReplanInput`（附 `legal_rejoin_targets` 与修正建议，明确不得 supersede），只有 `legal_rejoin_targets()` 为空才返回 `WorkflowCannotContinue`。诊断与跨图准入复用同一领域候选判定。

跨图取代只解除“旧图无法继续”的死路，不修改旧图目标、不复制旧图结论，也不放宽 CompleteNode
唯一性与图不变量；节点级 `supersedes`（替代同图已完成节点结论）与跨图 `supersedes_workflow_id`
是两套独立字段，不可互相替代。
- Runtime 执行可以跨多个 Node 或服务整个 Workflow；Replan 不要求逐项给 Stopped Node 或旧
  执行指定处置，也不等待它们 settled；
- 旧执行晚到的结果、错误与副作用信息保留为 facts，可供后续 LLM 引用，但不得自动推进旧
  Graph、改变 Failed / Stopped Node 或改写新 Graph。

合并后的**新 Plan Graph** 必须满足：

1. 结构仍满足全部 DAG 不变量；
2. 不依赖 Failed / Stopped Node 才能继续；
3. 至少存在一个可立即激活的入口 Node；
4. 每个新入口都存在经 rejoin Edge 与原 Graph 未发生部分到达原 CompleteNode 的有向路径；
5. 无自环、无环；CompleteNode 唯一无后继；有效图内非 CompleteNode 均有后继。

满足即提交：入口激活、remove 退役、update 生效、`ActiveMode` 回到 `Executing`、冻结历史逐
字段不变。

`workflow_replan` 的提交门禁是「新 Plan Graph 合法且可推进」，**不**包含旧执行是否存活或
副作用是否收敛——运行时冲突由通用 Policy、Hook、用户审批与执行安全机制处理。

## 4. 上下文生效边界

Workflow 相关上下文分两类，各有独立渠道，不混用。

### 4.1 稳定规则（system prompt）

Replanning 的行为约束与会话无关，随其他稳定内容一起组装进 `STATIC_SYSTEM_PROMPT_EN/_ZH`：

```text
当 Workflow 因节点失败进入 Replanning 模式时：不得继续推进旧 Graph，不得恢复或
原地改写 Failed / Stopped 节点。先用 workflow_query 读取当前状态，再选择
workflow_replan 继续，或用 workflow_update 的 fail / cancel / deactivate 终止或
挂起 Workflow。continuation 必须汇入已存在的 Pending 非 Complete 节点；不得直连
Complete 节点，也不得新建 Complete 节点。
```

system prompt 在会话启动 / resume / compact 时组装一次并冻结，Run 边界不重组，模式切换不
触发重建（前缀缓存不失效）。

### 4.2 当前状态（状态变化驱动的系统提示）

模式本身是会变化的事实，不能靠冻结的 system prompt 承载，也不能只依赖 Tool Result 历史。
使用状态变化驱动的系统提示注入，复用既有 Reminder 机制：

| 状态 | 注入 |
|---|---|
| 出现 Active(Executing) | 一条最小存在提示，含 `workflow_id` |
| 进入 Active(Replanning) | 一条模式提示，含 `workflow_id` |
| 状态未变 | 不重复注入（同 kind fingerprint 相同即跳过） |
| Inactive / 终态 | 不注入 |

Reminder source 契约：

- kind：`workflow_state`；优先级 180（高于环境、低于任务状态）；
- 触发：`OnStepInterval(1)`（每 step 边界检查一次）；
- 位置：`TailUserMessage`；
- 去重：`SkipIfUnchanged`；
- compact：`Rebuild`。

两条提示都不自动注入 Workflow 名称、目标、Active Node 详情、前驱结论、证据或完整 Graph；
LLM 必须调用 `workflow_query` 按需取得详情。

`/clear` 之后不重放；`Inactive(pending_mode=Replanning)` 重新 activate 时按状态变化再注入
一次。

### 4.3 其它边界

`workflow_update_node(fail)` 的 Tool Result 仍即时返回模式与合法下一步。Tool Result 与状态
提示互补，但都不构成 Kernel 可观测的前置条件；`workflow_query` 的顺序只是 guidance。

向 Provider 发起调用前，Runtime 已将提示组织进通用 messages；Provider 不接收 Workflow
专用字段，也不理解 Graph。Workflow、ActiveMode 或 Node Role 在一次 Model Invocation 发出后
发生变化，只在下一次 Model Invocation / continuation Step 重新组织上下文时生效。

### 4.4 两级上下文（D5，#2160）

全程激活后 Workflow 参与上下文组装，结构自上而下：

```text
system prompt（冻结，缓存命中）
├─ node summaries 区：每节点完成时【窗口追加一条】summary 消息，只 append
├─ 当前节点段：该节点激活后的 main runsteps（编排、回查、Web 结果等）
└─ 当前输入与 per-turn 变化内容（recall、Reminder，尾部）
```

- **前缀缓存约束只有一条「稳定在前、变化在尾」**：summaries 区位于 system prompt 之后、
  所有 per-turn 变化内容之前，只 append，不引入新保障机制；
- **过程隔离是省 token 的主收益**：sub run 的详细过程全量落盘（§15.5）但永不进入 main
  窗口；历史节点 main 侧过程消息在窗口中撤离、只留 summary，canonical append-only 不动；
- **合并最旧摘要只发生在窗口视图**：超阈值时本地结构化拼接（节点 id + 一行结论 +
  evidence 指针），不走 LLM，与不可变历史不冲突（同 compact 只压窗口的口径）；
- **区段感知 compact**：compact 仍为单一入口、触发逻辑不变，按区段分流——summaries 区
  只走本地合并；当前节点段走现有 LLM compact；节点完成时该节点段整体坍缩为一条
  summary，是天然压缩点。不做分段状态机 / 独立阈值；
- **summary 承载归属指针**：窗口内每条节点 summary 必须携带
  `(workflow_id, node_id, attempt)`。不带指针的 summary 只是文本，不能充当索引，因此
  **NEVER** 写入窗口；summary 是 canonical 过程的投影，canonical 中的原始 runsteps 不迁移、
  不删除（§15.9）；
- **summary 前缀必须逐字节稳定**：完成顺序（`completion_seq`）与完成时间
  （`completed_at`）在节点完成时持久化，窗口每次重建只读取该值，**NEVER** 取
  `now()`；否则每个 RunStep 都会击穿 prompt cache；
- **被取代摘要不注入**：新 summary 的 `supersedes` 使用稳定指针 `node_id#attempt`，
  窗口组装时被引用者整体过滤，旧结论仍可在 canonical / trace 回查；
- **退休 step 不进入 compact 输入**：compact LLM 源排除已完成节点的 finalized
  outcome，只保留用户已接受输入与未退休（当前节点）段，从源头避免与 summaries 区
  重复总结同一段历史；canonical 不变；
- **summaries 区有独立预算**：单条 conclusion / evidence / retired 指针各有上限，
  区域总字符预算超限时先合并、仍超则丢弃最旧整条并记 warn，**NEVER** 静默超预算注入；
- **active summary 与节点摘要去重**：compact marker 记录覆盖的 step id；当其与节点
  summary 的退休集合相交时，窗口丢弃 active summary，由节点摘要作为权威投影；
- **超限与跳过必须可观测**：自动 compact 在超阈值、skipped_while_needed、committed
  与 summaries 预算裁剪四处输出结构化日志，禁止只表现为"请求越来越大"；
- **合并最旧摘要即前缀缓存重建点**：summaries 区「只 append」与「超阈值本地合并最旧 N 条」
  并存时，合并会改写前缀、导致该段 prompt cache 失效。合并操作**MUST**显式登记为前缀缓存
  重建点，Q14 的缓存命中率指标**MUST**区分 append 期与重建后，禁止把两者混算。

## 5. Workflow Tool 协议

八个 Tool 始终出现在 LLM 的 Tool Schema 中。「始终」仅表示不受 Node Role 裁剪，仍受全局
工具开关、Runtime Policy、Hook、用户审批与执行期复验约束。

Tool Call 不等于状态已修改：只有 Runtime 通用链路和 Workflow Application / Kernel 校验均
通过后，修改才提交。并发一致性按四层分开定义（§17.2）：调用协议不要求模型回填通用
`expected_revision`；业务目标版本由 `resolved_revision` 显式校验；内部提交使用单调 revision、
前代加一、旧候选 Conflict 与串行化；恢复依赖 `prev` 代与派生索引边界。

字段风格与现有 Tool schema 保持一致：`snake_case`、结构体级默认值、参数说明由字段注释
生成，不引入 Workflow 私有包装或错误描述约定。所有 Tool 除 `workflow_create` 外都要求
`workflow_id`。

命名规则统一为 `workflow_<动作>` 或 `workflow_<动作>_<对象>`（动作在前、对象在后）：
`workflow_update_node` 取代原 `workflow_node_update`（破坏性改名，不保留旧名 alias，无外部
消费者）；`workflow_locate_trace` / `workflow_fetch_trace` 是执行轨迹检索的两个动作，对象
同为 trace（§5.9）。

八个 Tool：

| # | Tool | 职责 |
|---|---|---|
| 1 | `workflow_create` | 一次提交 Graph |
| 2 | `workflow_list` | 列出可见 Workflow |
| 3 | `workflow_query` | 读图、节点、结论与证据引用 |
| 4 | `workflow_update` | 生命周期与模式变更 |
| 5 | `workflow_update_node` | 节点完成 / 失败提交 |
| 6 | `workflow_replan` | Replanning continuation |
| 7 | `workflow_locate_trace` | 定位节点执行轨迹（元数据与 locator，不含正文） |
| 8 | `workflow_fetch_trace` | 按 locator 取回轨迹中的原文（单条 / 整 step） |

### 5.1 `workflow_create`

一次提交完整 Graph；成功即 `Active(Executing)`；失败不留下半成品；已有 Active 时返回
`ActiveWorkflowAlreadyExists`（显式 `supersedes_workflow_id` 的原子取代例外，见 §3.6）；
不承担后续 Replan。

```text
Input
├─ name: string                       必填，简短名称
├─ objective: string                  必填，完成目标
├─ root_index: int                    必填，root 在 nodes 中的下标
├─ nodes: [NodeInput]                 必填，≥1；LLM 不填节点 id
├─ edges: [{ from_index, to_index }]  必填；下标引用 nodes；单 Node Graph 允许空数组
└─ supersedes_workflow_id?: string    可选；仅用于原子取代旧图（状态前提见 §3.6）

node id 由系统自动生成（`wnd_<下标+1>`，图内唯一）；create 结果返回真实
id，后续 node_update / rejoin 引用真实 id。replan 新节点同理用 `wrn_<序号>`。

Output
├─ workflow_id
├─ status: active
├─ active_mode: executing
├─ root_node_id
├─ complete_node_id
└─ node_count
```

### 5.2 `workflow_list`

只读列举当前 Session 可见的 Workflow 摘要，支持按状态过滤与分页。

```text
Input
├─ status: optional  active | inactive | completed | cancelled | failed
├─ limit:  optional int，默认 20，上限 100
└─ offset: optional int，默认 0

Output
├─ workflows: [
│    workflow_id, name, status, active_mode, pending_mode,
│    node_summary { pending, active, completed, failed, stopped },
│    updated_at
│  ]
├─ total: int        满足过滤条件的总数，不受分页影响
├─ limit, offset
```

`/clear` 之后该 Session 的引用集合为空，返回空列表与 `total = 0`；不提供跨 Session 检索。

### 5.3 `workflow_query`

只读查询指定 Workflow 的详情。它是 LLM 获取 Graph 结构的唯一入口：Context 只注入
`workflow_id` 级别的提示，不注入 Graph 内容。

```text
Input
├─ workflow_id: string          必填
└─ include_facts: bool          选填，默认 false

Output
├─ workflow_id, name, objective
├─ status, active_mode, pending_mode
├─ root_node_id, complete_node_id
├─ nodes: [
│    node_id, kind, role, status, description, completion_criteria,
│    conclusion?, evidence_refs[], successors[]?
│  ]
├─ edges: [{ from_node_id, to_node_id }]
├─ facts?: [{ locator, kind, source, related_node_ids, at }]
└─ allowed_actions: [allowed_action]
```

`evidence_refs` 与 `facts` 都只返回引用与摘要，不内联 Tool 输出正文；需要核对原始输出时，
LLM 以 `locator` 调用 `workflow_fetch_trace` 取回原文（§5.9）；需要先定位过程范围时用
`workflow_locate_trace`。Workflow 侧不做存在性校验。

`allowed_actions` 是 Kernel 依据当前状态计算的**提示**，用于减少无效调用，不构成授权；真正
校验仍在提交时执行：

| 状态 | allowed_actions |
|---|---|
| `Active(Executing)` | `deactivate`、`complete`、`cancel`、`node_complete`、`node_fail` |
| `Active(Replanning)` | `replan`、`fail`、`cancel`、`deactivate` |
| `Inactive` | `activate`、`cancel` |
| `Completed` / `Cancelled` / `Failed` | 空数组 |

`workflow_list`、`workflow_query` 为只读操作，不列入 `allowed_actions`；`workflow_create`
不是针对单个 Workflow 的操作，也不列入。

### 5.4 `workflow_update`

仅负责 Workflow 聚合生命周期，用单一 `action` 枚举承载六个动作，不拆成多个 Tool。

```text
Input
├─ workflow_id: string
├─ action: activate | deactivate | complete | cancel | fail | revise
├─ summary: optional string
│    complete / fail / cancel / revise：必填
├─ objective: optional string          revise 必填
├─ resolved_revision: optional u64     complete 必填
├─ superseded_by: optional wfl_ id    cancel 可选
└─ evidence_refs: optional [EvidenceRef]  revise 必须含 user_message

Output
├─ workflow_id
├─ status
├─ objective_revision
├─ active_mode
└─ pending_mode         Inactive 时返回
```

动作语义：

- `activate`：Inactive → Active，按 `pending_mode` 恢复到 Executing 或 Replanning；已有其他
  Active 时返回 `WorkflowNotActive`；
- `deactivate`：`Active(Executing)` / `Active(Replanning)` → Inactive；当前 Run 不结束；保留
  `pending_mode`；
- `complete`：只允许 `Active(Executing)`；`Active(Replanning)` 一律返回
  `WorkflowReplanning`；
  - 完成条件：CompleteNode 已 Completed，且当前有效 DAG 中不存在 Active Node；
  - `summary` 与 `resolved_revision` 必填；revision 必须等于当前目标版本，否则拒绝旧目标收口；
  - 成功后在 `resolution` 记录 `{ revision, summary }`；
- `revise`：追加目标修订，要求新 objective、理由和至少一条 `user_message` evidence；原始
  objective 不覆盖，`objective_revisions` 追加版本并更新当前 objective；
- `cancel`：`Active(Executing)` / `Active(Replanning)` / `Inactive` → Cancelled；要求理由；
  被新任务取代时记录 `superseded_by`，禁止用 completed 掩盖目标偏离；
- `fail`：只允许 `Active(Replanning)` → Failed；要求失败原因；
- `Completed` / `Cancelled` / `Failed` 不可再次更新（`WorkflowAlreadyTerminal`）。

`workflow_update` 不接受 Node 结果、出口决定或 Graph 结构修改。

### 5.5 `workflow_update_node`

只负责 `Active(Executing)` Workflow 中的 Active Node。

```text
Input
├─ workflow_id: string
├─ node_id: string
├─ action: complete | serve | redispatch | fail
├─ completion_scope: node | workflow     缺省 node；workflow 仅 D2 最小图显式收口
├─ conclusion: string                    complete / fail 必填；serve/redispatch 留空
├─ evidence_refs: optional [EvidenceRef]
├─ resolved_revision: optional u64       completion_scope=workflow 必填
└─ successors: required [SuccessorDecision]（node-scope complete）
     ├─ target.action=select { node_id }
     └─ target.action=create { node, next_node_id }
     └─ reason: string                    每个 successor 必填

Output
├─ workflow_id, node_id, node_status
├─ status, active_mode
├─ activated_node_ids: []
├─ stopped_node_ids: []          仅 fail 时非空
└─ replan_boundary?: { trigger_node_id, stopped_node_ids, frozen_fact_refs[] }
```

参数允许/禁止组合的唯一判定表见 §17.3。以下只规定出口集合的语义：

`successors` 提交规则：

- 哪些动作必须/禁止提交 successors 见 §17.3；
- 数组是本次执行的完整出口集合；未列出的旧 outgoing edge 标记 skipped；
- 多个 successor 形成并行 Active Node；同批 create 不能互相引用，链式节点逐个创建；
- 同一目标重复提交被拒绝；create 的真实 id、next_node_id 与 skipped 事实由回执返回。

其它行为：

- `complete`：提交节点结果、证据引用和出口决定；触发隐式 AND-join 激活判定。节点级与
  Workflow 级完成的允许条件、参数与例外统一见 §17.3（D2 最小图例外不再在此复述）；
- `fail`：提交失败结论和证据引用，不激活后继；整个 Workflow 立即进入 `Active(Replanning)`，
  其他并行 Active Node 在同一领域提交中进入 Stopped；Tool Result 返回 Replanning 模式、
  冻结事实与合法下一步；
- 校验顺序（固定，测试依赖）：Replanning 拒 → 节点状态（Pending / Stopped →
  `NodeNotActive`，Completed / Failed → `NodeHistoryFrozen`）→ successors 形状 → 状态迁移 →
  激活判定；
- `Active(Replanning)` / `Inactive` / 终态 Workflow 不接受该操作。

### 5.6 `workflow_replan`

只负责 `Active(Replanning)` Workflow 的 continuation subgraph。

```text
Input
├─ workflow_id: string
├─ boundary: {
│    trigger_node_id: string
│    stopped_node_ids: [string]
│    frozen_fact_refs: [EvidenceRef]
│  }
├─ new_nodes: [NodeInput]                    可为空（仅重组 Pending）
├─ new_edges: [{ from_node_id, to_node_id }]
├─ entry_node_ids: [string]                  必填，≥1
├─ rejoin_edges: [{
│    from_node_id: string                    continuation 出口
│    target_node_id: string                  既有 Pending 非 CompleteNode
│  }]                                        必填，≥1
└─ pending_rewrites: optional {
     update: [{ node_id, description?, role?, completion_criteria? }]
     remove: [node_id]
   }

Output
├─ workflow_id
├─ status: active
├─ active_mode: executing
├─ activated_node_ids: []
├─ applied_node_ids: []
└─ retired_pending_node_ids: []
```

行为约束与提交门禁见 §3.6。失败时保持 Replanning 并返回对应 typed error。

### 5.7 共享结构类型

```text
NodeInput
├─ kind (work | confirm | complete), description
├─ role                  kind = work 必填；confirm / complete 禁止
└─ completion_criteria   选填

EvidenceRef
├─ locator: EvidenceLocator  必填；取代原 `fact_id`
└─ kind: tool_result | sub_agent_output | background_task | user_message

EvidenceLocator（全部使用 shared typed id，物理落盘仍为字符串）
├─ session_id: SessionId        前缀 `ses_`
├─ run_id: RunId                前缀 `run_`（sub run 复用同一类型）
├─ step_id: RunStepId           前缀 `stp_`
└─ message_index: u32           该 RunStep 成员内的消息序号（canonical 无 message id）

SuccessorDecision
 ├─ Select { node_id, reason }
 └─ Create { node, next_node_id, reason }
```

### 5.8 Typed business errors

```text
ActiveWorkflowAlreadyExists
WorkflowNotActive
WorkflowAlreadyTerminal
WorkflowReplanning
WorkflowNotReplanning
WorkflowCannotContinue
NodeNotActive
NodeHistoryFrozen
InvalidSuccessor
InvalidEvidenceReference
GraphInvariantViolation
CompletionConditionsUnsatisfied
WorkflowNotVisible
LocatorMalformed
LocatorNotFound
SourceCleaned
TraceUnavailable
```

- `InvalidEvidenceReference` 只表示引用结构非法（缺 id、类型不符、字段形状错误），**不**表示
  被引用实体不存在；
- `WorkflowNotVisible` 表示该 `workflow_id` 已不在当前 Session 的引用集合中（例如 `/clear`
  之后），拒绝任何直接查询或操作；
- **不存在** `EvidenceNotFound`：Kernel 不校验证据实体是否存在。

错误附带可读说明与修复所需上下文。`Internal` 只用于非业务故障。

### 5.9 执行轨迹检索（`workflow_locate_trace` / `workflow_fetch_trace`）

两个 Tool 只读，不修改任何 Workflow 状态；索引属派生数据（§15.9）。

```text
workflow_locate_trace Input
├─ workflow_id?: string
├─ node_id?: string
├─ attempt?: u32
├─ keyword?: string
├─ limit?: u32
└─ offset?: u32                 仅 overview 使用

workflow_fetch_trace Input
├─ locator: { session_id, run_id, step_id, message_index }
├─ index?: u32                  单条消息（与 page/cursor 互斥）
├─ page?: u32                   起始消息下标（与 index/cursor 互斥）
└─ cursor?: string              统一续读游标（与 index/page 互斥）
```

模式优先级、overview 可见性/分页、单条 8KB 与整页 16KB 预算、`page/next_page`、`cursor/next_cursor`、错误分层与响应形状的唯一规范定义见 §17.4；本节不再复述阈值与分支。

使用判据（写入 main 侧 guidance，不复述 schema）：

```text
要图 / 节点 / 结论        → workflow_query
要「这块活怎么做的」      → workflow_locate_trace
要某个事实的原始内容      → workflow_fetch_trace（locator 必填）
要通读整段过程            → workflow_fetch_trace（无 message_index，按 page 续读）
要重做一整块活            → Agent 重派同节点（attempt + 1，不 replan）
图本身错了                → workflow_replan
```

反向链（用户输入 → 节点）**不暴露为 Tool**：LLM 拿不到 `step_id`，无法可靠构造。它由
Runtime 写入 trace 并可在 Reminder 中提示归属，供 TUI 与诊断使用（§15.9）。

### 5.10 身份字段与推断契约（R6）

参数可省略只在系统能唯一确定身份时成立；显式值始终优先。无法唯一确定时返回可操作错误，
不得猜测。

| 工具 | 字段 | schema 必填 | 业务必需 | 省略时推断 |
|---|---|---|---|---|
| `workflow_query` / `workflow_update` / `workflow_replan` | `workflow_id` | 否 | 是 | 当前 Session 唯一 Active Workflow；历史/Inactive 图必须显式传 id |
| `workflow_update_node` | `workflow_id` | 否 | 是 | 同上 |
| `workflow_update_node` | `node_id` | 否 | 是 | 该图当前唯一 Active work 服务节点；多 Active 时必须先 `serve` 或显式传 id |
| `workflow_create` | name/objective/root_index/nodes/edges | 是（按输入） | 是 | 不推断；`supersedes_workflow_id` 可选 |
| `workflow_locate_trace` | `workflow_id`/`node_id`/`keyword` | 否 | 按模式 | keyword 优先；仅 workflow_id 走概览；node 定位需双 ID；全空报错 |
| `workflow_fetch_trace` | `locator` | 是 | 是 | 不推断；cursor 必须与显式 locator 匹配 |

歧义错误文案必须包含失败字段与修复动作（如“要求当前 Session 恰有一个 Active Workflow”“多
Active 时先 serve”），不得静默回退到任意候选。

## 6. Runtime 与 Workflow 的交互边界

### 6.1 Runtime 路由 Workflow Tool

```text
Runtime ToolOrchestration
  ├─ 普通 Tool（MVP：仅受 Run 级 Tool Profile、Policy、Hook 与用户审批约束，
  │            不按 Active Node Role 裁剪）
  └─ Workflow Tool（八个，始终加入模型 Catalog）
```

Runtime 负责 Tool 解析、Catalog、Policy、Hook、Authorization、Interaction、执行和 Tool
Result 回传；Workflow 负责业务校验与状态提交。「始终可见」不意味着绕过 Runtime 通用链路，
也不意味着忽略全局禁用或权限拒绝。

### 6.2 Runtime 按 Session 最新状态组织上下文

- 提示由两部分组成：system prompt 承载稳定规则，状态变化驱动的 Reminder 承载当前
  ActiveMode；
- Workflow 详情由 LLM 通过 `workflow_query` 按需读取；
- 八个 Workflow Tool 始终出现在 Tool Schema，且不参与 Role 裁剪；
- 已发出的 Model Invocation 不被中途改写；
- Provider 完全不知道 Graph；
- Workflow 不创建、调度或终止 Run。

### 6.3 Node 结论、Evidence 与 Runtime facts

三类信息必须分开：

```text
Node 结论（conclusion）
  └─ LLM 的业务判断，属于 Workflow 聚合，随 Node 持久化

Evidence 引用（evidence_refs）
  └─ 指向客观执行产物的引用，随 Node 持久化

执行事实（facts）
  └─ Tool 调用结果、Sub-agent 输出、后台任务结果
     由既有 Tool result / 落盘机制保存，Workflow 不复制正文
```

已冻结的边界：

- Runtime 事实属于 Session 级执行事实，不依赖 Run → Workflow 绑定；
- Runtime、Tool、后台任务失败不自动等于 Node Failed；
- Runtime 事实不自动等于 Workflow 节点结论；
- LLM 必须在 `workflow_update_node` / `workflow_replan` 中显式提交结论与 evidence 引用；
- Workflow Kernel 不解释执行事实的业务含义。

evidence 引用的目的**不是让 Kernel 校验存在性**，而是让后续 LLM 能再次核对结论依据。因此
Kernel 只校验引用的**结构形态**（id 存在、类型字段合法），不校验实体是否存在。
`workflow_query` 只返回引用与可选的事实摘要，不内联事实正文。

### 6.4 用户不直接操作 Workflow

```text
用户输入 / TUI / slash
  ↓
Runtime 构造 Prompt（表达作为 LLM 语义输入或证据）
  ↓
LLM 决策并调用 workflow_* Tool
  ↓
Runtime ToolOrchestration → Workflow Application → Kernel
```

例如用户说「取消这个流程」，由 LLM 调用 `workflow_update(cancel)`；说「先不管这个计划」，
由 LLM 调用 `workflow_update(deactivate)`。TUI、slash、用户输入与 Runtime 均不直接执行这些
Workflow 语义操作。

## 7. 关键场景链路

### 7.1 创建并执行

```text
LLM 调用 workflow_create 提交完整 DAG
  ↓
Kernel 校验结构不变量
  ↓
Active(Executing)，root 成为唯一 Active Node
  ↓
LLM 调 workflow_query 读取 Graph 详情
  ↓
LLM 执行工作后调 workflow_update_node(complete) + successors
  ↓
Kernel 提交结果并激活合法后继（AND-join 判定）
```

### 7.2 节点失败与 Replanning

```text
任一 Active Node 无法继续
  ↓
LLM 调 workflow_update_node(fail)
  ↓
Node → Failed；结论与证据冻结
  ↓
Workflow 立即进入 Active(Replanning)
  ↓
其他并行 Active Node 原子转为 Stopped；旧 Graph 不再推进
  ↓
跨零到多个 Node 的旧 Runtime 执行可以继续存活
  ↓
其晚到结果、错误与副作用只记录为 facts
  ↓
Tool Result 即时告知模式与合法下一步
  ↓
system prompt 规则 + 状态 Reminder 携带 Replanning 约束
  ↓
LLM 判断能否提交可推进的新 Plan Graph
  ├─ 否：workflow_update(fail) → Failed
  └─ 是：workflow_replan 提交 continuation
            ↓
          continuation 严格汇入原 Graph 既有 Pending 非 CompleteNode
            ├─ 无合法 rejoin target：WorkflowCannotContinue，保持 Replanning
            └─ 有合法 target：Kernel 校验结构合法且可推进
                  ├─ 失败：保持 Replanning，返回 typed error
                  └─ 成功：至少一个入口可立即激活，回到 Active(Executing)
```

### 7.3 并行分支与 AND-join

```text
非 CompleteNode 提交多个 successors
  ↓
多个后继同时进入 Active（并行）
  ↓
各分支独立推进；汇聚 Node 在部分前驱完成时保持 Pending
  ↓
全部有效前驱 Completed 且均选择它 → 汇聚 Node 激活一次
```

### 7.4 Inactive 挂起与恢复

```text
用户被其他事务打断
  ↓
LLM 调 workflow_update(deactivate)
  ↓
Inactive(pending_mode = 当前模式)
  ↓
用户要求恢复
  ↓
LLM 调 workflow_list 找目标
  ↓
LLM 调 workflow_query 核对
  ↓
若已有其他 Active，先 workflow_update(deactivate)
  ↓
LLM 调 workflow_update(activate)
  ↓
按 pending_mode 恢复：None → Active(Executing)，Replanning → Active(Replanning)
  ↓
状态变化触发一次 Reminder（含 workflow_id）
```

## 8. Runtime Goal、Loop 与后台通知

Runtime Goal 是跨 Run 的长任务聚合根；Workflow 是 Session 级独立 Graph 聚合。两者互不拥有：

```text
Session
├── Workflows（0..n，至多一个 Active）
│   └── Workflow 聚合（Graph + 冻结历史）
├── Runtime Goals（0..n，可选）
│   └── 多次 Runtime Run + 继续授权
└── Standalone Runtime Run（可无 Goal）
```

Workflow 可以跨多个 Goal 和 Run 持续存在；Goal 可以不存在，Run 也可以不依附 Goal。Run 与
Workflow 没有结构绑定，只通过 Session 上下文组织和 LLM 的 Tool 调用发生关系。

Loop 不是 Runtime 类型，也不是特殊 Node。由于当前 Graph 仅允许 DAG，重复工作不通过回边或
自环表达。需要下一次迭代时，LLM 通过 `workflow_replan` 提交新的 continuation subgraph，并
保留既有 Node 历史；该操作只在 `Active(Replanning)` 中合法。周期计时、是否自动继续、是否
创建后台 Run 属于 Runtime Goal / Background Policy，而不是 Workflow Graph 的职责。

后台任务完成后的事实处理边界：

- 不自动完成或失败任何 Workflow Node；
- 不自动触发 Replan；
- 不自动修改 WorkflowStatus；
- 不自动创建 Run；
- 只能由 LLM 取得后，在 `Active(Executing)` 中经 `workflow_update_node` 形成节点结论；如果
  节点被显式标记 Failed，则 Workflow 进入 Replanning，之后才能经 `workflow_replan` 提交
  continuation subgraph。

Runtime facts 以引用形式进入 Node 的 `evidence_refs`；Workflow 只校验引用结构，不校验实体
是否存在，也不复制事实正文。

**agent 结论草稿管道（D4，#2160）**：§6.3 的「Runtime facts 不自动等于节点结论」在终态
层面保留，但开放一条草稿自动管道（§15.4）：节点 = 单次 agent 派发；agent 完成时 Runtime
把结论写入服务节点的草稿位（含 Failed / Cancelled 状态，但不自动 fail 节点）；main 显式
提交节点 Completed 时可采纳或改写草稿为最终 conclusion。plan 节点禁止派发业务 Agent，
复杂任务在 complete 的 successors 中用 `target.action=create` 创建 work/confirm 后继并显式
指定 `next_node_id`；这是正常增量拆图，不经过 fail/replan。已有未提交草稿时再次派发被
工具执行入口拒绝；确需重做同一工作必须显式 redispatch，推进 attempt、清除旧草稿并保留
旧 attempt 轨迹，不触发 Replanning。新工作一律创建新节点。

## 9. 一致性与并发边界

本节只说明设计动机：调用协议不给模型增加通用并发协调成本，但内部提交不能因此丢失并发
回写。调用协议、业务目标版本、内部提交与恢复的唯一规则见 §17.2；模型侧不填
`expected_revision`，业务目标变化由 `resolved_revision` 拒绝旧收口，内部旧候选由 revision
冲突拒绝。每个请求仍必须基于提交时的当前状态通过状态机、冻结历史与 DAG 不变量校验。

## 10. MVP 范围

MVP 的判定标准：只覆盖 Workflow Graph 领域自身闭环所必需的能力——

```text
LLM 创建 Graph → 推进 Node → 失败 → Replanning
→ continuation 续接 → 汇聚完成 → 持久化与恢复
```

不影响这条主链能否跑通的细节一律暂缓。**Node 对 Tool 的使用（Node Role 能力裁剪）整体不在
MVP 范围内**，见 §11。

### 10.1 MVP 内已确认

| 决策 | 结论 | 实现位置 |
|---|---|---|
| 八 Tool 协议 | Input / Output schema、共享结构、17 个 typed error | `tools/domain/types/workflow.rs`、`workflow/domain/tool_error.rs` |
| 生命周期状态机 | 五状态 + `pending_mode` 挂起恢复 + `allowed_actions` | `workflow/application/aggregate.rs` |
| 节点推进 | SuccessorDecision 校验 + 出口记录 + 隐式 AND-join | `workflow/application/aggregate.rs` |
| Replanning | 全局停止 + ReplanBoundary + 严格 rejoin 校验 | `workflow/application/aggregate.rs` |
| 持久化 | `~/.aemeath/state/workflows/{index,entities}` + temp+rename 原子写 + resume | `workflow/adapters/file_persistence.rs` |
| 执行轨迹索引（§15.9） | `~/.aemeath/state/workflows/trace/{workflow_id}.jsonl`，append-only + flock + 可重建；写入 fail-open | `workflow/domain/trace.rs`、`workflow/adapters/trace_store.rs` |
| 轨迹检索 Tool | `workflow_locate_trace`（定位，不含正文）/ `workflow_fetch_trace`（按 locator 取原文） | `tools/adapters/workflow_tool.rs` + `workflow/ports.rs` |
| `/clear` | 只清 Session 索引与 active 指针，实体保留 | `workflow/application/store.rs` + `runtime` ResetRequested 分支 |
| 统一清理 | `aemeath cleanup`，只删无引用实体，幂等，fail-closed | `workflow/adapters/file_persistence.rs` + `composition/workflow_cleanup.rs` |
| Context 提示 | 稳定规则进 system prompt；模式用 Reminder | `share/i18n/prompt/constants.rs` + `runtime/reminder_sources.rs` |
| 总开关 | `workflow.enabled` / `AEMEATH_WORKFLOW_ENABLED`，**默认关闭** | `share/config/domain/workflow.rs` + `composition/runtime.rs` |

## 11. POST-MVP 移出清单

以下内容整体不属于 MVP，保留在此便于后续单独推进。实施时 **不得**因实现便利而隐式引入。

### 11.1 Node Role 与 Tool Policy

MVP 期间 Node Role 只是语义标签，不产生任何 Tool 裁剪；普通 Tool 可见性完全由现有 Run 级
Profile、Policy、Hook 与用户审批决定；八个 `workflow_*` 工具始终可见且不参与裁剪。

**#2160 D3 提前落地（覆盖本段 MVP 口径）**：全程激活后 main run 采用**全局固定 Profile**
（非 Node Role 驱动）：白名单 = 读 / WebSearch / WebFetch / Task / workflow_* / Agent /
AskUserQuestion / Memory 只读（MemorySearch、MemoryList）/ ToolSearch；永久禁写、无退出通道，
一切写操作经 agent 派发（§15.3）。Memory 新增/修改/删除需要独立 `MemoryWrite` 能力位，
不在 main 固定 Profile 内。

| 编号 | 暂缓内容 |
|---|---|
| P1 | Node Role → 普通 `ToolCapability` 的精确映射（Agent 派发角色映射已落地） |
| P2 | Workflow Role Profile 发布 / 读取契约 |
| P4 | Catalog 可见性与执行期授权同源（schema 投影与执行复验使用同一 Profile） |
| P5 | 并行 Active Node 的 Profile 装配（标识、缓存与失效策略） |
| P6 | 八个 Workflow Tool 的 capability 表达（如何在不做名字特判的前提下不被 Role 裁剪） |
| P7 | Replanning Profile 装配（失败恢复窗口内的普通 Tool 权限边界） |

### 11.2 其他暂缓项

| 编号 | 暂缓内容 | 暂缓理由 |
|---|---|---|
| P8 | `workflow_create` / `workflow_replan` 产品级资源保护 | 先由 Tool 超时与上下文预算兜底 |
| P9 | Kernel 与语义 Judge 边界 | MVP 只用确定性 Kernel |
| P10 | Workflow 创建触发 guidance | 先给最小指引，完整触发规则后补 |
| P11 | 生命周期终止 guidance（何时 complete / cancel / deactivate） | 状态机已定，行为指引后补 |
| P12 | Runtime Goal / 后台继续授权完整模型 | 与 Graph 主链正交 |
| P13 | v0.1 历史文档与 v0.2 Target 文档共存策略 | 治理事项 |
| P14 | Provider resolver 独立接线 | 已判定与 Workflow 解耦 |
| P15 | `complete` 对 Pending Node 的额外收紧 | 目标态要求当前有效 DAG 无 Pending |
| P16 | TUI 展示 Workflow 状态 | 用户不直接操作 Workflow，展示不阻塞主链 |

### 11.3 后续讨论顺序

建议顺序为 P1–P7（Node Role 与 Tool Policy 是一个整体，需一次对齐），再到 P12（Runtime
Goal），最后 P13、P14。

## 12. 当前确认的不变量与目标护栏

1. Runtime 只能通过 Prompt 调动 LLM；Provider 只接收通用 messages / tool schema / model
   options，完全不知道 Graph。
2. Workflow 是 Session 级独立聚合；Run、RunStep、ModelInvocation 和 Runtime Goal 不绑定
   Workflow。
3. 用户不直接操作 Workflow；所有语义操作只能由 LLM 经八个 `workflow_*` Tool 完成。
4. 一个 Session 可保存多个 Workflow，同一时刻最多一个 Active；create / activate 不自动替换
   当前 Active。
5. WorkflowStatus 是 Active / Inactive / Completed / Cancelled / Failed 五个并列状态；
   终态不可逆。Active 使用 Executing / Replanning 两种模式，Replanning 不是 Node 或并列
   WorkflowStatus。
6. `/clear` 只移除 Session 内的 Workflow 引用与 active 指针，不删除实体，不新增
   `workflow_clear`；失去引用的 Workflow 返回 `WorkflowNotVisible`。
7. `workflow_create` 一次提交完整 DAG；Graph 有且只有一个普通 root 和一个显式 CompleteNode。
8. Graph 只允许 DAG；禁止自环、回边和 Failure Routing；全部 Node 从 root 可达，所有非
   CompleteNode 均存在到 CompleteNode 的路径。
9. NodeStatus 是 Pending / Active / Completed / Failed / Stopped；只有 LLM 可显式 fail
   Active Node，执行失败事实不自动映射为 Node Failed。
10. 任一多前驱 Node 使用隐式 AND-join；全部**有效**直接前驱 Completed 且均选择该后继后，
    目标 Node 只激活一次；Failed / Stopped 前驱被忽略（既不消耗也不阻塞）。
11. CompleteNode 不负责用户确认；确认由通用 ConfirmNode 在 Graph 任意合法位置表达。
12. Active / Completed / Failed / Stopped Node 及冻结历史不可被 Replan 修改；Pending Node
    与未发生 Edge 可调整，但修改后必须保持全部 DAG 不变量。
13. ReplanBoundary 以 provenance 承接触发失败、冻结事实与 Stopped Node，不是 Node 或执行
    Edge；continuation 用 entry 声明新入口，并必须通过普通 rejoin Edge 汇入 Replan 前已存在
    的 Pending 非 CompleteNode。
14. CompleteNode 在 Workflow 创建时确定，生命周期内身份稳定；Replan 不得创建、替换或修改
    它，continuation 不得直接连接它。没有合法 rejoin target 时返回 `WorkflowCannotContinue`。
15. 任一 Active Node 经 LLM 显式 fail 后，整个 Workflow 立即进入 Active(Replanning)，其他
    并行 Active Node 原子转为 Stopped；跨零到多个 Node 的 Runtime 执行不因此被机械停止。
16. Stopped 不恢复、不自动 Completed / Failed，也不触发旧出口。旧执行晚到结果只形成
    facts，不自动推进旧 Graph、改变 Failed / Stopped Node 或改写新 Graph。
17. `workflow_replan` 只以合并后的新 Plan Graph 合法且可推进为提交门禁：不依赖 Failed /
    Stopped Node，至少一个可立即激活的入口，且每个新入口都可沿有效路径到达原 CompleteNode。
18. Replan 不要求逐项决定 Stopped Node 的承接 / 放弃，也不等待旧执行 settled。
19. `workflow_update`、`workflow_update_node`、`workflow_replan` 职责分离；Tool Call 只有
    校验并提交后才产生状态变化。
20. 并发一致性不在调用协议暴露通用 CAS，但内部提交、冲突检测与恢复遵循 §17.2 分层规范；本项不构成对内部 revision 的否定。
21. Replanning 的稳定行为规则常驻 system prompt；当前 ActiveMode 属于易变状态，由状态变化
    驱动的 Reminder 注入（复用既有管线），状态未变不重复注入；两者都不携带 Graph 详情。
22. Node Role 是六元封闭集合，不复用 `agents.roles` 配置身份。
23. Node 持久化 `conclusion` 与 `evidence_refs`；Kernel 只校验引用结构形态，不校验被引用
    实体是否存在，因此不存在 `EvidenceNotFound`。
24. Tool result、Sub-agent 输出与后台任务结果由既有落盘机制保存，Workflow 只存引用，不复制
    事实正文。
25. Session 只保存 Workflow 索引与 active 指针，Workflow 实体独立存储；`/clear` 只清索引，
    不删实体。
26. `deactivate` 保留 `pending_mode`：从 `Active(Replanning)` 挂起后再次 activate 必须回到
    Replanning，不得直接回到 Executing。
27. **MVP 不启用 Node Role 对普通 Tool 的任何裁剪**：不发布 Role Profile、不计算能力并集、
    不投影 Tool Schema、不装配 Replanning Profile；普通 Tool 可见性完全由现有 Run 级 Tool
    Profile、Policy、Hook 与用户审批决定。
28. Workflow 不创建、调度、暂停或终止 Run，不负责计时、后台唤醒、通知路由或跨 Node 执行
    收敛。
29. Runtime finalized facts、Workflow 节点结论和 Runtime Goal 生命周期事实是不同事实，不能
    自动混同。
30. ReasoningLevel / Provider resolver 与 Workflow 解耦，resolver 不感知 Graph。
31. MVP 的 `complete` 要求 CompleteNode 已 Completed 且当前有效 DAG 不存在 Active Node；
    允许 Pending 残留但必须如实查询显示。
32. 八个 Workflow Tool 不受 Node Role 裁剪，但仍经过 Runtime Catalog、Policy、Hook、全局
    开关、用户审批和执行期复验；MVP 总开关默认关闭。

### 12.1 目标护栏（非当前可执行不变量）

- `complete` 进一步要求当前有效 DAG 不存在 Pending Node（§11 P15）；
- Node Role 能力映射与 Replanning Profile（§11 P1–P7）；
- Workflow 创建 / 终止的完整 LLM guidance（§11 P10–P11）；
- Runtime Goal 与后台继续授权模型（§11 P12）。

## 13. 非目标

- 通用工作流编排平台（可编程 DSL、可视化编辑器）；
- 用 Graph 替代 Runtime 的 Run 生命周期管理；
- Workflow 直接驱动 Provider、LLM 或 Tool 执行；
- 用户直接编辑 Graph 或通过 TUI / slash 操作 Workflow 状态；
- 多 Workflow 并行 Active；
- Provider 感知 Graph 结构或节点语义。

## 15. Workflow 底层化（#2160 定稿）

> 2026-11-01 经 B1–B5 五批逐项拍板。核心：「Workflow 是开启后的唯一执行组织形态」，
> main run 只做编排，一切写操作经 subagent，过程全量落盘、上下文按节点隔离。
> 本节是 D1–D6 的汇总与唯一登记处；各既有章节的对应修订见 §1.1、§2.1–2.3、§4.4、
> §5.5、§6.3、§11.1。

### 15.1 决策总表

| # | 决策 | 内容 |
|---|---|---|
| D1 | 全程激活 | 无 Inactive 候选 → Runtime 默认建 `plan→done` 最小图；有候选 → Selecting（§2.2） |
| D2 | 简单出口 | 最小图未分裂且显式 `completion_scope=workflow`、无运行中 Agent 时，plan complete 原子收口整个 Workflow；缺省只完成节点（§2.2、§5.5） |
| D3 | main run 永久禁写 | 固定 Profile 白名单，无退出通道（§11.1、§15.3） |
| D4 | agent 结论管道 | 节点 = 单次 agent 派发；草稿自动写入，Completed 由 main 显式提交（§6.3、§15.4） |
| D5 | 两级上下文 | summaries 区 + 当前节点段；区段感知 compact（§4.4） |
| D6 | sub run 落盘与展示 | canonical 全量落盘、挂父 session 子空间、TUI 下钻（§15.5） |

### 15.2 D1 全程激活细则

- 挂点：session 开始 / resume / clear 后判定；非对话 Run（sub run、后台 wakeup、RSI 等）
  不触发；
- 无候选时 Runtime 直接建最小图（§1.1 写入口一），root 为 Planner 角色 WorkNode；
- Selecting 为 Session 级状态硬约束（§2.2），与 Replanning 同构，非提示约束；
- `workflow.enabled=false` 时行为与底层化之前完全一致。

### 15.3 D3 main run 禁写

- 白名单：读 / WebSearch / WebFetch / Task / workflow_* / Agent / AskUserQuestion
  （Ask 是交互不是写）/ Memory 只读 / ToolSearch；复用 `ToolProfile::derive_restricted` 实现；
  Memory 写入工具要求 `MemoryWrite`，固定 Profile 不含该位，因此 main 不能修改持久记忆；
- 设计判断（已拍板）：「需要写时已经是一个复杂工作，值得完整 workflow 做」，不做按
  任务规模的轻量写豁免——裁量规则会让 LLM 每次判断「这算轻量吗」，行为不可预测；
- 交互边界：sub 维持禁 `AskUserQuestion`；澄清 = main 派发前问清 + sub 返回澄清需求时
  main 代问**重派**（无 resume，接受重派成本）；policy 审批透传与 main 等待期交互服务
  循环搁置（§15.8）。

### 15.4 D4 结论管道与 Q7 workflow adaptor

- **Q7 归属注入不改 Agent 工具**：Agent 工具参数 schema 与调用语义零改动。main run 在
  workflow 模式下，Agent 派发路径经 **workflow adaptor**：唯一 Active WorkNode 自动归属；多个
  Active WorkNode 由 main 先 `workflow_update_node(action=serve)` 明确选择，adaptor 不再猜测；
  归属在派发开始时捕获为不可变 `(workflow_id, node_id, attempt)`，注入 sub 元数据并在终态
  沿用，**禁止**终态重新查询当前服务节点。开关关闭时 adaptor 不装配；
- **原子占位与 stale 防护**：派发开始原子占用捕获的 attempt；同一 attempt 重复派发被拒。
  终态只回写捕获归属；节点已关闭、已 redispatch 或 attempt 已变化时返回 orphan/abandoned
  诊断，保留 sub canonical 但不改 workflow 状态；
- **结论草稿与证据**：agent 完成时 Runtime 经写入口二把结论原文写入捕获节点的草稿位，并
  自动附加指向 sub 终态 canonical 的 `EvidenceRef`；main complete 时继承这些 refs。Failed /
  Cancelled 也记录状态但不自动 fail 节点；
- **提交权在 main**：main 显式 `workflow_update_node(complete)` 时采纳或改写草稿为最终
  conclusion；压缩责任在 main 提交时，runtime 搬运路径不做压缩、不做硬截断；
- **重派 = attempt**：显式 `redispatch` 推进 attempt 并清除旧草稿，旧 attempt 过程留 sub
  存档；不触发 Replanning（replan 只管「图错了」，不管「同一节点再试一次」）；
- 与 D6 共用 sub 收尸挂点：flush 落盘 + 固定归属回写 + 回 tool result，一次实现。

### 15.5 D6 sub run 落盘与展示

- sub run 装配 canonical writer，复用 main 的 append 契约（revision、receipts、终态
  flush）；独立 session id，元数据带 `parent_run_id` 与 `workflow_id / node_id`（adaptor
  注入）；
- 存档挂父 session 子空间（如 `<project>/<parent_session>/subruns/<sub_id>`），**不进
  session 列表枚举**；父 session 统一清理时级联 GC；
- sub 不是用户可 resume 的会话，续派（如未来支持）是 runtime 内部按 id 加载；
- TUI 按 Agent 调用下钻只读查看 sub 完整消息流；main 界面保持只有编排与结论。
  `SubRunIdentity` 携带 sub 独立 session id，经 SDK `SubRunIdentityView` 贯通到 TUI；
  `Ctrl+O` 加载最近一次 Agent 调用的 sub canonical 消息流，`↑/↓` 滚动、`Enter/Esc` 关闭；
  只读，不进入 resume 列表，也不改变 workflow 状态。

### 15.6 跨 workflow 记忆与失真框架

前提（已拍板）：**失真必然，设计目标是丢得可控、可回溯**。摘要只当索引、不当事实源；
省 token 大头是过程隔离，不是结论压缩。

- **终态可检索**：Completed / Cancelled 实体放开只读检索（§2.3）；`/clear` 无特殊处理；
- **回查三档粒度**：L0 = `workflow_query`（结论 + 证据引用，百字级）；L1 = 按单条
  `EvidenceRef.locator` 取原文——定位为 `session_id / run_id / step_id / message_index`
  四元组（canonical 的提交单元是 RunStep，**不存在** message id），经
  `workflow_fetch_trace` 从 canonical 存档读取，单条 KB 级；L2 = 节点完整 runsteps /
  sub run 存档（诊断与深查，依赖 D6），入口为 `workflow_locate_trace` 的 spans；
- **回查实现为两跳**：`workflow_locate_trace` 只给位置（节点段、step 区间、locator），
  `workflow_fetch_trace` 只给原文；**不导出明文副本**，读取走跨 dataset 只读引用
  （`AtomicDatasetPort::read_consistent` + 由 run/step id 推导成员名），因此不需要额外的
  导出文件，也不存在明文双份与隐私面（§15.9）；
- **行为约束**：默认信摘要，信息不足或冲突时回查；回查是只读、不需要 replan；回查后
  发现需返工才走图变更。判据：缺某个具体事实 → 回查；缺一整块需重新调查 → 重派 Agent
  到同节点（新 attempt）；活该拆 / 该换 / 该重排 → replan；
- **经验沉淀**：workflow 历史不进 memory（150/200 容量不背此负载）；可复用经验由
  reflect 按既有门禁提炼，禁止任务流水账进 corpus；
- **边界**：canonical 被统一清理后原文永久消失，回查返回 `SourceCleaned`，属可接受失真；
- **不做**：三字段免压缩结构化摘要（提取即失真，伪保真）、近期完成摘要主动注入。

### 15.7 实施分期与验收

P0–P5 对应子 issue #2161–#2166。依赖：全部依赖 P0（设计文档）；P3 另依赖 P2（共用收
尸挂点）；P4、P5 依赖 P3。验收口径统一为「单测 + 真模型 L4/L5」：

- P4 是 D3 生死验收：禁写形态下复杂编码任务端到端完成；
- P5 指标：压缩后重问率、重复读取率、摘要回查率、前缀缓存命中率；开/关 workflow 的
  token 与延迟基线对比。指标口径与成功判定见 §17.5，不得只报平均值。

**P3 一并交付（同一批文件，避免二次迁移）**：

- `shared/ids.rs` 新增 `NodeId`（`wnd_`），Workflow 域内裸 `String` id 全量换 shared
  typed id（`wnd_` / `wfl_` / `ses_` / `run_` / `stp_`；sub run 复用 `RunId`）；
- `EvidenceRef.fact_id` 直接换 `locator`（四元组），旧存档以 `legacy_fact_id` 兼容读取并
  标记「不可回查」；
- 工具改名 `workflow_node_update` → `workflow_update_node`（无 alias），新增
  `workflow_locate_trace` / `workflow_fetch_trace`，工具总数六个 → 八个；
- trace 索引写入链（run 启动、step 提交、sub 派发、节点完成）与索引重建、`Dangling`
  标注；
- 同步产物：工具 schema / wire schema 重生成、i18n、TUI 显示表与 `specs/3.3-tui-cli.md`。

**P5 收口内容**：D5 两级上下文与区段 compact（含 summary 指针与缓存重建点），
`workflow_fetch_trace` 的跨 dataset 只读读取链路，Q14 四项指标与开关基线对比。

**分支策略**：全部改动在集成分支 `feat/2160-workflow-foundations`，整体验证通过后合
main；合入前 main 的 workflow 现状与 `workflow.enabled` 默认行为不变。

**回退策略**：开关只影响新 session / resume 后建图行为；存量实体与存档不动；关闭后
adaptor 不装配、main 恢复完整工具集。

### 15.8 搁置项（不在任何分期，勿视为遗漏）

- policy 审批透传展开（sub 写操作审批的呈现与路由）；
- main 等待 Agent 期间的交互服务循环（审批与 sub Ask 的共同前置）；
- sub 开放 `AskUserQuestion`；sub resume 续派；
- 近期完成 workflow 摘要主动注入（先观察终态检索是否够用）；
- **把目标 dataset 片段导入当前 dataset**：路线 2（作为带 provenance 的 foreign 成员导入）
  与路线 3（以某节点为起点 fork 新 Session）暂不实施。路线 1（跨 dataset 只读引用）是本
  节唯一在册方案，导入类能力须重新过一遍成员 schema、投影排除规则与清理归属。

### 15.9 节点工作索引（执行轨迹）

前提与 §15.6 一致：**失真必然，但过程必留、索引可导航**。

**四条不变量**

1. **过程必留**：节点 → main runsteps、节点 → sub run 全量消息一律 canonical 落盘；压缩只
   影响窗口投影，不删除事实；GC 只按统一清理规则执行。
2. **索引是派生数据**：索引可随时从 canonical 重建，丢索引不丢事实；索引**NEVER** 进入
   prompt 常驻内容，只在 Tool 调用时返回。
3. **摘要必带指针**：窗口中的节点 summary 必须携带 `(workflow_id, node_id, attempt)`
   （§4.4）；不带指针的文本不能当索引。
4. **缺失显式**：指向已清理内容 **MUST** 返回 typed `SourceCleaned`，**NEVER** 返回空。

**两张链**

```text
正向（node → 过程）
workflow_id → node_id → attempt → { main StepSpan[], sub_run_ids[], artifact_paths[], state }

反向（信号 → 工作；不暴露为 Tool）
user RunStep → node_ids[]          （Runtime 写入，供 Reminder / TUI / 诊断）
EvidenceLocator → 原文              （workflow_fetch_trace）
```

**落点与形态**

```text
~/.aemeath/state/workflows/trace/{workflow_id}.jsonl
├─ SegmentOpened  { workflow_id, node_id, attempt, run_id, at }
├─ InputBound     { workflow_id, node_id, attempt, step: StepSpan }
├─ SubRunBound    { workflow_id, node_id, attempt, sub_run_id, parent_run_id }
├─ AttemptClosed  { workflow_id, node_id, attempt, state, spans[], sub_run_ids[], artifacts[], conclusion_ref }
└─ Dangling       { ... }                   统一清理后标注，行不删除
```

- append-only，单行 < 4KB，`O_APPEND` 写入 + 跨进程 `flock`；
- 每条记录带 `project_ref`（project_dir 或 project identity），否则跨项目回查定位不到
  dataset；
- 写入 **fail-open**：索引写失败只记 warn，**NEVER** 阻断 Run；这一点与 entity 快照的
  fail-closed 相反——快照是真相源，索引不是。

检索模式、游标与错误分类的唯一规范见 §17.4。

**职责归属（唯一写入口）**

| 职责 | 归属 |
|---|---|
| 记录类型与 schema | Workflow · domain（`domain/trace.rs`） |
| 写入入口 | Workflow · application（backend 单方法，内部幂等：同 attempt 重复事件覆盖而非追加） |
| 存储 / 并发 / 损坏 | Workflow · adapters（`adapters/trace_store.rs`） |
| 触发时机 | Runtime 生命周期事件（run 启动、step 提交、sub 派发、节点完成）→ 调 backend 端口 |
| 重建 | Workflow · adapters，读 canonical 经注入的 `SessionTraceSource` port |
| GC / dangling | composition 编排调用 Workflow admin 方法 |

Runtime **NEVER** 直接写 jsonl 或拼路径。

**原文读取（路线 1）**

- `workflow_fetch_trace` 接受逻辑 locator（typed id），adapter 推导成员名
  `step-{run_id}-{step_id}.json` 后对目标 dataset 执行 `read_consistent` 并解码；
- 不复制、不导出、不修改目标 dataset；读取失败分三档：`LocatorNotFound` /
  `SourceCleaned` / `TraceUnavailable`；
- 成员替换时 `read_consistent` 会回退到保留的上一代 generation，轻微改动不会立刻让原文
  不可读；`/clear`（commit clearing history）保留已持久化 step 成员，故「清历史」不等于
  「删证据」。

**重建验收**

- 删除 `trace/` 后从 canonical 重放，`AttemptClosed` 逐字段相等（含 spans 顺序）；
- 同 workflow 两个 sub 并发完成，无丢行、无交错；
- 缺归属三元组的历史 step 归入 `unattributed` 桶：可见但不伪造归属。

## 17. V2 规范定义（唯一真相源）

> 本章是 #2160 V2 的规范性定义。其他章节涉及相同主题时只引用本章，不重复规则；
> 若旧章节文字与本章冲突，以本章为准。

### 17.1 写入口与执行轨迹的边界

| 行为 | 唯一归属 | 性质 |
|---|---|---|
| 创建默认 `plan→done` 最小图 | Runtime（D1） | 固定写入口 |
| 写 agent 结论草稿 | Runtime（D4） | 固定写入口 |
| 节点完成 / 失败 / Replan / 生命周期终态 | LLM 经 `workflow_*` Tool | 业务写入口 |
| 执行轨迹事件（SegmentOpened / InputBound / SubRunBound / AttemptClosed / Dangling） | Workflow backend → trace store | 派生索引，不是业务状态写入 |

Runtime 不因写 trace 而获得 Workflow 业务写权限；trace 是过程索引，可从 canonical 与实体快照重建（§15.9）。

### 17.2 持久化保证分层

| 层 | 保证 | 失败语义 |
|---|---|---|
| 单个实体快照文件 | temp + rename 原子替换 | fail-closed：继承快照是真相源，写失败返回 typed error 并回滚内存 |
| 实体 + Session 索引的一次提交 | 单调 `revision`；只接受 `previous + 1`；保留 `entities/{id}.prev.json`；跨进程 workflow 文件锁 | 旧候选/重复 revision → `PersistenceError::Conflict`；索引失败回滚实体；进程在两次 rename 间退出时按索引 revision 回退上一代 |
| 跨图 supersede 两次写入 | 先原子写 `transactions/{old}__{new}.json` intent（version 2：transaction_id、session、旧/新候选快照），再写旧图与新图并更新索引；双图锁内校验旧图预期前序 revision、`superseded_by`、新图不存在与事务身份；两个文件落盘后删除 intent | 锁外前置检查不构成授权：并发不同后继只有一个成功，失败方在写 intent 前返回 Conflict 且无残留；相同事务可幂等重放，同版本内容/归属不同或更高版本归属不明返回 Conflict；intent 写入后任一写失败返回 `PersistenceFailed` 且保留 intent；恢复只按已核验实体更新索引，旧 intent 落后多代也绝不回退索引 revision/状态 |
| trace journal | append-only、单行 <4KB、跨进程 `flock`、可重建 | fail-open：只记 warn，不阻断 Run；索引损坏可 rebuild |

跨进程并发写**明确不支持**，以文件锁与 revision 冲突表达；普通多图写不提供分布式事务，但显式 `supersede` 由 intent 日志提供**业务级可恢复提交**：读者在 intent 完成前看不到两图同时切换，崩溃后恢复把同一 intent 幂等完成，而不是依赖两次独立保存的恰好成功。

**启动加载与索引保护（F3）**：首次创建（索引不存在）与已有数据加载区分；已有索引/实体加载失败时 `try_with_persistence` 向装配层传播错误，lenient 构造记录 `load_failed` 并禁止任何覆盖写回/项目登记。`project_dir` 更新在索引锁内只改该字段，保留最新 workflow 集合与 revision，已有不同 project_dir 返回 Conflict，不改变旧会话可见范围。

**内存发布边界（F2）**：backend 在独立候选聚合上准备 old/new，持久化成功前不修改 Store；无 intent 失败时内存保持原图，不发布候选新图；有 intent 失败时标记 `recovery_pending`，阻塞所有冲突写入直到 `recover_supersessions` 重载内存并解除；恢复后 revision 可继续推进。trace `SegmentOpened` 只在持久化提交成功后发布一次，失败候选不产生可检索孤立轨迹。

### 17.3 节点完成规则表

| 操作 | successors | resolved_revision | 在途 Agent | 结论 | 结果 |
|---|---|---|---|---|---|
| `complete`，`completion_scope=node`，普通节点 | 必填 ≥1 | 忽略 | 本节点任一 Running attempt（当前或旧）→ 拒绝；独立兄弟节点/无关后台 Agent 不阻塞 | 必须非空或存在已写草稿可采纳 | 完成当前节点，按出口集合激活/跳过 |
| `complete`，`completion_scope=node`，CompleteNode | 禁止 | 忽略 | 本节点 Running attempt → 拒绝；无关 Agent 不阻塞 | 必须非空或存在已写草稿 | 仅完成 CompleteNode，不自动收口 Workflow |
| `complete`，`completion_scope=workflow` | 禁止 | 必填且等于当前目标 revision | 本节点 Running attempt 或任一 Session 非终态 Agent → 拒绝 | 必须非空或存在已写草稿 | D2 最小 plan→done 图原子完成整个 Workflow；非最小图拒绝 |
| `serve` | 禁止 | 忽略 | 不检查 | 必须为空 | 选择当前服务节点，不改节点状态 |
| `fail` | 禁止 | 忽略 | 不检查 | 必须非空 | 节点 Failed，其他 Active 转 Stopped，Workflow 进入 Replanning |
| `redispatch` | 禁止 | 忽略 | 不检查 | 必须为空 | Running 拒绝；允许中断恢复（无草稿）或已返回后的显式重做；旧 attempt Abandoned，新 attempt +1 |

拒绝时不得改变节点、图或持久化快照。普通节点、CompleteNode、workflow 级完成的拒绝类型分别由生产校验给出（`CompletionConditionsUnsatisfied` / `InvalidSuccessor` 等），调用方不得依赖未列出的顺序。

其它约束：普通节点与 CompleteNode 的差异、`create` 的 `next_node_id`、skipped 边与 AND-join 语义见 §3、§5.5；本章只固定“哪个动作允许哪些参数”的唯一判定。

### 17.4 执行轨迹检索语义

| 模式 | 输入 | 返回 |
|---|---|---|
| 关键词（优先级最高） | 非空 `keyword`（`workflow_id`/`node_id` 可为空，当前不按它们过滤） | 跨 Workflow 的命中元数据与分数，默认上限 10、范围 1–50 |
| 精确节点 | `workflow_id` + `node_id`（`attempt` 可选） | 该 attempt 的 spans / sub run / artifacts / 结论终稿 |
| 仅 overview | 仅 `workflow_id` | 先确认**项目级**只读可见性与执行历史（同项目其他 Session 的 W 对 trace 查询可见，写操作仍仅当前 Session）：创建 Workflow 会写根节点 `SegmentOpened`，因此正常创建后首次 overview 返回 1 条 Opened 属预期；可见且确实没有任何事件 → 成功空列表；未知/跨项目 → 统一资源不可用（不泄露存在性）；可见且已有执行历史但索引缺失 → `TraceUnavailable`。关键词、精确节点与 overview 使用同一项目范围矩阵。跨 Session 只读概览按 `project_dir + workflow_id` 定向读取目标实体：不加载同项目其他实体；目标实体损坏/缺失返回 `Unavailable`（保留本地诊断），无关索引或实体损坏不阻断健康目标；未知 ID 与其他项目统一 NotFound/不可用外部反馈，不泄露存在性；写操作仍只认当前 Session。正常条目为 `node_id/attempt/state/spans/sub_run_ids/artifact_paths/conclusion`，按 `node_id`、`attempt` 升序；`offset` 缺省 0，`limit` 缺省 20/上限 100，超出返回 `truncated` 与 `next_offset` |
| 输入不足 | 三者均为空 | 显式错误，不扫描全库 |

- `workflow_locate_trace` **NEVER** 返回过程正文；只返回定位元数据与结论终稿。
- `workflow_fetch_trace` 的单条/整页预算与游标：
  - `index` 取单个消息（单条上限 8KB）；`page` 是**消息下标**不是页码（单页上限 16KB，最多 20 条）；
  - `next_page` 是第一个未消费消息下标，保留兼容；
  - `cursor` 与 `index`/`page` 互斥，绑定 locator、模式、消息下标、消息内 UTF-8 字节偏移与存档总数；超长单条被 8KB 裁剪或整页被 16KB/20 条裁剪时返回 `next_cursor`，按游标拼接可得到完整原文；存档总数变化、locator 不匹配或非法版本一律拒绝；
  - 单条 8KB、整页 16KB、20 条消息是三个独立限制；单条裁剪不再宣称可仅靠旧 `page/index` 取回尾部。
- 错误分层：输入/游标非法 → `LocatorMalformed`（工具 error_kind=InvalidInput）；locator 不存在或消息下标越界 → `LocatorNotFound`；原文已清理 → `SourceCleaned`；存储/索引不可用 → `TraceUnavailable`（后三类工具 error_kind=ResourceUnavailable）。**NEVER** 返回空成功冒充成功。

**原定位预算迁移表（RRR8）**

| 原约束（历史兼容） | 对象 | 现行行为 | 唯一决策状态 | 验证用例 |
|---|---|---|---|---|
| 单次 8 节点 | locate 列表分页 | 无 8 节点硬上限；overview 按 `offset/limit` 分页（默认 20、最大 100） | **已替代**：由 overview 分页契约替代，8/9 节点均可返回 | `overview_lists_nine_nodes_without_legacy_cap`、`workflow_locate_trace_overview_lists_node_attempts` |
| 20 span | locate 单节点 span 列表 | 精确模式返回该 attempt 全部 spans，不单独截断；20 仅指 fetch 单页消息条数 | **已取消**：20 span 上限不再适用，20/21 span 均返回 | `locate_span_list_is_not_capped_at_20` |
| 返回可直接 fetch 的 locator | locate 输出 `locators` | locate 返回 spans（session/run/step）与结论，不产出 evidence locator 列表 | **未实现（登记差距）**：保留 spans 能力，后续单独接口与兼容测试 | 无生产入口；不得声称已交付 |
| 截断与续查 | fetch 预算 | 单条 8KB 用 `next_cursor` 续读消息内字节；整页 16KB/20 条用 `next_cursor`/`next_page` 续读消息下标 | **已实现**：长消息按游标拼接完整原文，UTF-8 边界安全 | `workflow_fetch_trace_long_message_round_trips_with_cursor`、`workflow_fetch_trace_cursor_respects_utf8_boundaries`、`workflow_fetch_trace_single_message_boundary` |
| 单页 20 条消息 | fetch page | 运行时单页最多 20 条，工具再按 16KB 预算截断并从第一条未消费消息续读 | **已实现**：20/21 消息首报 20 条并给 `next_cursor/next_page` | `workflow_fetch_trace_page_cursor_and_mutual_exclusion` |

### 17.5 指标定义与判定（V2 口径）

**对照条件**：同一模型、同一题集，分别开启与关闭 `workflow.enabled`；每个任务组独立记录模型、缓存状态、是否 compact。复杂编码质量沿用既有验收样例集。重复采样至少 3 次，报告中位与均值并列出失败样本；不放宽失败样本。

| 指标 | 分子 / 分母（单位） | 窗口与数据源 | 不可测条件 |
|---|---|---|---|
| 压缩后重问率 | 命中相似请求数 / 合格候选数（比例） | 仅 compact 后最近 5 个实质 user turn（≥8 字符，剔除系统注入），与 compact 前任一 ≥8 字符 user 消息按 CJK/字符 bigram Jaccard ≥0.8 匹配；数据源 session messages | 无 compact、候选数为 0、无早期实质请求 → `null` |
| 重复读取率 | 分三值：全程重复率 = 所有非首次读取 / 全部读取；压缩后历史重读率 = tail 中命中 early 路径集合的读取 / tail 全部读取；每路径平均额外次数 = Σ(max(count-1,0)) / 去重路径数 | tail 读取路径按去重后的 `file_path/path/glob` 计数；路径、区间、内容变更均以 tool_use 参数为准；跨 Run 不合并（同一 Run 内计算） | 无 compact、tail 无读取、去重路径数为 0 → `null` |
| 摘要回查率 | tail 窗口 `workflow_*_trace` 调用数 / 同一窗口全部 `tool_use` 数（不是 `tool_result`；结果缺失不能超过 100%）；或发生回查的 compact 节点数 / compact 节点数（节点口径） | 两种单位不得混用；当前 `eval feedback` 可算调用口径，节点口径需 workflow trace 关联键 `(workflow_id,node_id,attempt)` | tail 无 tool_use、Trace 工具明确不可用或能力未知、节点未 compact → `null` 并给原因；只有能力已知可用且无命中才是 0%。能力证据来自每 RunStep outcome 的 `trace_tools_available` 最小标记（由 Runtime 从该 step 冻结的 `tool_schemas` 计算，缺席旧会话保持 unknown）；跨 Session 汇总只纳入可测会话，报告 `valid/excluded sessions` 与覆盖率 |
| 总 Token | Main Run + 该 Run 全部 sub run 的 input + output token 之和（token） | provider usage 审计按 run_id 前缀聚合；不遗漏 sub；分 early/tail 时段 | 无 usage 记录 → `null` |
| 缓存命中率 | `cache_read_tokens / input_tokens`，必须分“正常追加段”与“摘要前缀重建段” | usage 审计；重建点为 compact 后首个 step，其余为 append 段 | 无 cache 字段 → `null` |
| 延迟 | 每 step `duration_ms` 的均值与 p50/p95，分 early/tail（毫秒） | step 元数据 | 无 duration → `null` |

**全程 / Compact 专项边界**：无 Compact 会话不再被排除，仍产出 `has_compact=false` 的记录与按 Run 的全程读取指标；Compact 专属指标（重问率、摘要回查率、tail 窗口读取）为 `null` 并标 `no compact`。Run 归属无法恢复（steps 缺失/消息数不一致）的会话不进入全程有效分母，汇总报告 `full_read_sessions_valid/excluded` 与 `full_*` 合计；`full_duplicate_read_rate = full_extra_reads / full_reads_total`，`full_extra_reads_per_path = full_extra_reads / full_first_reads`。旧 Session 级近似字段仅作诊断，不混入全程主指标。

**样本完整性与窗口归属（F5–F7）**：回查能力按 compact 后 step 归属：仅统计 `trace_tools_available=true` 或实际发生 trace 调用的 tail step 的 tool_use；全不可用→`null unavailable`，全未知→`null unknown`，混合只纳入可用 step 并另报排除覆盖，可用但零调用为 `null` 零分母。loader 输出 expected/loaded、missing_step_blobs、malformed_references、missing_outcomes、compact_cursor_loaded；任一缺口使 provenance 不完整、排除出 `full_*` 有效分母，缺 Compact 游标对应 step 时 Compact 专项指标为 `null compact cursor step missing`。无 Compact 会话不进入压缩后错误率/中断/Token 汇总（`has_compact=false` 且字段为 `null/0`），但仍可进入全程读取成本。

**聚合方式**：session 内先按上式求比例；跨 session 用**有效集合**的加权总比（仅 `requery_rate.is_some()` / `summary_trace_rate.is_some()` 的会话纳入分子分母，排除数与原因单列），不能只对每 session 比例求平均，也不能让 `null` 会话的候选数进入分母。失败样本单列，不混入成功均值。缺失值用 `null`，不以 0 代替。

**成功判定**（同一题集、同一模型、≥3 次采样）：
- 复杂编码质量不得低于既有验收样例；任何任务级质量回退先判失败，不被总体均值掩盖；
- 总 token、重复读取率、延迟不高于关闭 workflow 的基线；单次采样允许 ±5% 波动，超出必须给出失败样本与原因；
- 摘要回查率用于判断摘要是否不足，不以“越低越好”单独判定；缓存命中率按 append/重建分别判定，不能用混合值抵消重建回退；
- 若出现“单任务退化但总体改善”，结论必须同时列出退化任务与总体值，禁止只报总体均值。

**复算样例**：
- 读取：A/B/C 分别读 6/3/1 次 → 总读取 10，去重路径 3，额外读取 7，全程重复率 7/10 = 0.70，每路径平均额外次数 7/3 ≈ 2.33；若早期已读 A，则 tail 历史重读 = 6/10 = 0.60。
- 零分母：无条件候选或 tail 无读取时输出 `null`，不得输出 0.0 冒充“无问题”。
- 单任务退化但总体改善：任务 1 质量下降 1 题、任务 2 提升 3 题 → 总体可提升，但任务 1 仍计入失败样本并在验收报告列为未通过项。

### 17.6 规范归属表与引用规则

| 主题 | 唯一规范位置 | 其他章节职责 |
|---|---|---|
| Runtime 状态写入与轨迹事件 | §17.1 | §1 解释职责边界，§15.4 说明草稿管道 |
| 提交、冲突与恢复 | §17.2 | §2.4 说明落盘布局，§9 说明动机，§12 只引用 |
| 节点完成及例外 | §17.3 | §3 保留图不变量，§5.5 保留输入输出形状 |
| 轨迹模式、预算、错误 | §17.4 | §5.8/§5.9 保留输入输出与判据，§15.9 说明索引背景 |
| Replan 与跨图接续 | §3.6 | §5.1 保留 create 输入形状，§17.3 只列完成矩阵 |
| 上下文成本和统计判定 | §17.5 | §4.4 解释机制，§15.7 只列分期引用 |

同一规则只在本章或对应单一章节规范定义；其他章节引用编号，不再复述参数表、状态表或阈值。
新增规则必须先判断归属章节，避免再次形成多份口径。

## 16. 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-12-14 | E5 定向查询与证据收口：project+workflow_id 定向读取、目标损坏 Unavailable/无关损坏隔离、跨 Session 写仍拒绝；补第五轮 F1–F8 分层证据（F8） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E4 样本归属与完整性：Trace 能力按 tail step 归属；loader 记录缺失 step/blob/outcome/Compact 游标完整性并排除残样；无 Compact 会话不进入压缩后错误率/中断/Token 汇总（F5、F6、F7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E3 初始化与索引安全：严格加载失败向装配层传播；load_failed 禁止覆盖写回；project_dir 在索引锁内合并更新并保留并发新增图，冲突不覆盖（F3） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E2 候选状态与发布边界：独立候选聚合、持久化成功后统一发布内存、无 intent 不发布候选、有 intent 阻塞写入直到恢复、trace 在成功边界发布一次（F2） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | E1 事务身份与锁内校验：intent v2 记录 transaction_id，双图锁内重验前序版本/归属/新图不存在；并发不同 successor 仅一胜者且失败方无 intent；旧 intent 重放只使用已核验当前实体更新索引，禁止回退 revision/状态（F1、F4） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2245](https://github.com/rushsinging/aemeath/issues/2245) |
| 2026-12-14 | D5 证据收口：定位预算迁移表逐行唯一决策状态与 8/9 节点、20/21 span、20/21 消息、长消息续读用例；报告补第四轮 RRR1–RRR8 分层证据（RRR8） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D4b replan 诊断：无合法候选才是 `WorkflowCannotContinue`；有合法候选但输入非法/来源非法/目标错误返回 `InvalidReplanInput` 并列候选与“不要 supersede”建议（RRR7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D4a 全程成本口径：无 Compact 会话纳入全程统计、Compact 专项字段标 no compact、Run 归属缺失排除并报告 valid/excluded 与 full 合计（RRR6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D3 轨迹可见性：只读轨迹关系统一为项目级可见性（写仍 Session 级）；创建即写根 SegmentOpened 的真实路径与缺失索引区分，补跨 Session/跨项目/重载/真实空图贯通测试（RRR4、RRR5） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D2 评测样本偏差：加权汇总只纳入有效会话；RunStep outcome 记录最小 `trace_tools_available` 能力标记并由真实 loader/CLI 贯通，报告有效/排除会话覆盖（RRR2、RRR3） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | D1 跨图提交恢复：supersede 引入持久化 intent 日志，写失败/崩溃/二次恢复均收敛到旧图 Cancelled + 新图 Active，补故障注入与恢复后写入测试（RRR1） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2243](https://github.com/rushsinging/aemeath/issues/2243) |
| 2026-12-14 | C5 文档证据：§5.9 只保留形状与引用，新增原定位预算迁移表（8 节点/20 span/locator 逐项去向），补 21 span 临界测试与报告分层证据（RR8、RR9） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C4 跨图准入：supersede 前实时校验旧图不存在合法 rejoin target，有则返回 `SupersedeBlockedByRejoin` 并保持旧图不变（RR7） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C3 概览可见性：仅 workflow_id 概览区分真实空图、未知/跨项目、已有执行历史但索引缺失与元数据不可用（RR6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C2 评测统计：回查率改用 tool_use 分母、重问率加权总比、全程读取按 Run 归属、无观测条件输出 null 原因（RR2–RR5） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | C1 节点并发：节点完成按本节点 Running attempt 隔离，仅 workflow 级完成检查全部在途 Agent；补并行节点生产守卫测试 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2242](https://github.com/rushsinging/aemeath/issues/2242) |
| 2026-12-14 | B4 评测：补齐六项指标的数据源、窗口、分母、不可测条件、对照与 ±5% 判定，新增 A/B/C 复算样例与零分母/退化样例（R3、R4、R10） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B3 身份和恢复：补 §3.6 跨图接续/原图终态互斥状态表，§5.1 补 supersedes 输入，新增 §5.10 逐工具身份推断契约（R5、R6） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B2 轨迹与节点：实现仅 workflow_id 概览、统一续读游标与 R7 完成矩阵回归；§17.3/§17.4 与工具描述同步 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | B1 规范归位：删除 §5/§12 否定内部 revision 的过时断言，§9 收敛为动机引用，新增 §17.6 规范归属表（R1、R9） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2233](https://github.com/rushsinging/aemeath/issues/2233) |
| 2026-12-14 | S7 真相源收敛：新增 §17 唯一规范定义（写入口/trace 边界、持久化分层、节点完成规则表、轨迹检索、指标判定）；§1.1、§2.2、§2.4、§5.5、§5.9、§9、§15.7、§15.9 改为引用；修正并发口径为 S2 revision + prev + 跨进程锁；修正轨迹 `page` 为消息下标与 `next_page` 语义；指标补齐对照条件、统计口径与成功判定 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2222](https://github.com/rushsinging/aemeath/issues/2222) |
| 2026-11-04 | 节点工作索引定稿：新增 §15.9（过程必留 / 索引派生 / 摘要带指针 / 缺失显式，正向与反向链，trace 落点与重建，职责归属，路线 1 跨 dataset 只读引用）；§5.9 新增 `workflow_locate_trace` / `workflow_fetch_trace`；`workflow_node_update` → `workflow_update_node`（无 alias）；工具六个 → 八个；`EvidenceRef.fact_id` → `EvidenceLocator` 四元组；§2.4 落盘根改 `~/.aemeath/state/workflows/`；§4.4 增补 summary 指针与缓存重建点；§15.6/§15.7 同步回查两跳与 P3/P5 拆分 | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2161](https://github.com/rushsinging/aemeath/issues/2161) |
| 2026-11-02 | #2160 底层化定稿落地：§1.1 Runtime 写入口、§2.1 默认建图、§2.2 Selecting 与 D2 原子收口、§2.3 终态检索放开、§4.4 两级上下文、§6.3 D4 草稿管道、§11.1 D3 固定 Profile、新增 §15（D1–D6、跨 workflow 失真框架、分期与搁置项） | [#2160](https://github.com/rushsinging/aemeath/issues/2160) / [#2161](https://github.com/rushsinging/aemeath/issues/2161) |
| 2026-10-29 | 按已落地实现（#2082–#2089）重写本文：补充 §2.4 落盘与统一清理、§3.2 Kernel reason 全表、§3.4 有效前驱 AND-join 语义、§5.5 校验顺序、§10.1 实现位置表、§12 不变量扩充至 32 条 | [#2091](https://github.com/rushsinging/aemeath/issues/2091) |
| 2026-10-26 | 设计真相源收敛：六 Tool 协议、五状态生命周期与 ActiveMode、Node 五状态含 Stopped、Replanning continuation、MVP 范围与 POST-MVP 移出清单、A–G 45 场景验收链、不变量与目标护栏 | [#555](https://github.com/rushsinging/aemeath/issues/555) / [#2090](https://github.com/rushsinging/aemeath/issues/2090) |
