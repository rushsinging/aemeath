# Task 领域模型

> 层级：02-modules / task（模块战术设计）
> v0.2.0 目标设计。分析输入与投递时序见[自动任务追踪](03-automatic-tracking.md)。

## 1. TaskStoreState、Goal 与 Task

`TaskStoreState` 是 Session 内的聚合根，维护批次、目标、任务、依赖、标识分配和提交修订。一个活动 Batch 可以跨轮容纳多个目标。同一个目标下可有多个并行任务。焦点是理解“继续”的线索，不能因切换焦点而取消其他目标。

| 对象 | 权威字段与行为 |
|---|---|
| Goal | `GoalId`、所属 Batch、目标原文引用、当前描述、验收条件、目标修订、状态。修订要求不换 ID，独立目标分配新 ID。仅用户请求或明确纠正能改变目标范围。 |
| Task | `TaskId`、唯一 `GoalId`、工作内容、状态和依据。Task 与 Goal 必须同批，任务重归属时校验依赖与历史证据。 |
| 证据 | 可核对的来源类别、会话内事件 ID、适用对象及目标修订、最小结果摘要。旧引用失效时保留历史状态与来源缺失说明，不能作为新完成依据。 |
| 纠正记录 | 用户直接修改的字段、版本与来源。自动提案不能覆盖受保护字段。用户再次明确更改或解除保护后才可自动调整。 |

Goal 可处于进行中、暂停、已完成或已取消。暂停冻结该目标的自动推进，其他目标继续追踪。恢复时只核对仍相关的事实。仅当当前要求有充分依据、必需任务均完成或用户直接确认目标完成时才记为完成。取消不计作完成。目标要求变化或新反例推翻已有结论时只重开受影响部分。用户锁定的完成状态遇到反例，面板提示冲突，等待纠正。

新增对象在同一提案内使用局部引用，校验通过后统一分配 ID。改名不换 ID，不能仅凭标题合并。合并要求相同目标、同一工作和可核对来源，去重依赖、拒绝成环，并保留旧 ID 到保留项的映射。存在用户纠正冲突时拒绝合并。取消后保留记录，统计分母剔除已取消、已合并和已删除项，分子只计已完成项。无有效任务时显示状态，不显示百分比。

### 1.1 字段

| 字段 | 类型 | 说明 |
|---|---|---|
| `id` | `TaskId` | Task-owned newtype；wire 为十进制数字字符串，完整约束见 §6 |
| `goal_id` | `GoalId` | 唯一所属目标，必须与任务同批次 |
| `evidence` | 证据引用集合 | 关联当前要求与历史判断，支持追溯和重开 |
| `corrections` | 用户纠正记录 | 明确受保护字段与版本，自动分析不可清除 |
| `subject` | `String` | 任务标题（简短一行） |
| `description` | `String` | 任务描述（多行） |
| `status` | `TaskStatus` | 状态机当前状态 |
| `active_form` | `Option<String>` | 进行时描述（spinner 显示用） |
| `blocked_by` | `Vec<TaskId>` | 依赖的 Task ID 列表 |
| `blocks` | `Vec<TaskId>` | 被此 Task 阻塞的 Task ID 列表（仅 live 反向投影） |
| `priority` | `TaskPriority` | 优先级（Low / Normal / High / Urgent） |
| `created_at` | `u64` | 创建时间戳（ms since epoch） |
| `updated_at` | `u64` | 最后更新时间戳 |
| `started_at` | `Option<u64>` | 首次开始执行时间；首次进入 InProgress 时设置，Pending 直接完成时与 completed_at 同时设置 |
| `completed_at` | `Option<u64>` | 完成时间；进入 Completed 时设置 |
| `session_id` | `Option<String>` | 所属 Session |
| `tags` | `Vec<String>` | 分类标签 |
| `batch` | `BatchId` | 所属 Batch ID |

> 执行者与派发关系由 Runtime 管理。Task 只保存结果来源引用，快照不保存 Agent 身份或执行权限。

### 1.2 不变量

| # | 不变量 | 守护方式 |
|---|---|---|
| INV-1 | `id` 创建后不可变 | 聚合方法不接受 id 修改参数 |
| INV-2 | `status` 只能沿合法迁移路径变化 | 状态迁移经聚合方法 `transition_to()` 守护 |
| INV-3 | `blocked_by` 不成环 | 添加依赖前 DFS 环检测 |
| INV-4 | `blocks` = 全局 `blocked_by` 的反向投影 | 由聚合在 add / remove dependency 时同步维护，禁止独立写入 |
| INV-5 | `Deleted` 状态的 Task 不参与依赖图且不被任何活 Task 引用 | 删除用例在同一 state mutation 内移除该 Task 的全部入边 / 出边，再标记 Deleted；查询与 lifecycle 同时跳过 Deleted |
| INV-6 | 每个 live Task 的 `batch` 必须引用已存在 Batch；没有 active Batch 时不可创建 Task | `TaskAccess::create_task` 返回 `NoActiveBatch`；restore 校验所有 batch 引用 |
| INV-7 | 最多一个 Batch 为 Active，`current_batch` 必须精确指向它；没有 Active 时为 `None` | create / pause / resume / archive-by-id 在同一次 state mutation 中校验并更新 |
| INV-8 | Archived 是 Batch 终态；Paused 只能由 Active 进入，且只能在无其他 Active 时 resume | `pause_batch` / `resume_batch` / `archive_batch` 的 typed transition 守护 |
| INV-9 | 被未完成前置任务阻塞的 Task 不可进入 InProgress | `TaskAccess::transition(id, InProgress)` 在持有同一 store 写锁的一次 mutation 内读取依赖状态并迁移；失败返回 `TaskBlocked`，state 与事件均不变 |
| INV-10 | 依赖边两端必须属于同一 Batch | `add_dependency` 在环检测和写边前比较两端 `BatchId`；跨 Batch 请求返回 `CrossBatchDependency`，state 与事件均不变 |

### 1.3 聚合方法

Task 聚合只通过方法修改状态，外部不可直接写字段：

| 方法 | 语义 | 不变量 |
|---|---|---|
| `transition_to(new_status)` | 按 §2 校验状态、依据和用户保护，拒绝直接进入 Deleted | INV-2，删除只能经内部删除用例进入 |
| `set_priority(p)` | 更新优先级 | — |
| `add_tag(t)` / `remove_tag(t)` | 标签管理 | — |
| `mark_deleted()` | 在图边已清理后标记 Deleted | INV-2 / INV-5；只由 `TaskAccess::delete` 的 store-backed 用例调用 |

> **Decision**：依赖图操作跨越多个 Task，归 `TaskStoreState` 的领域服务方法所有；它在一次 mutation 中完成环检测及 `blocked_by` / `blocks` 双向更新。单个 Task 聚合方法 **NEVER** 接收 store 引用，也不独自维护跨聚合不变量。`transition_to()` 只守护单 Task 状态迁移矩阵；公开 `TaskAccess::transition_with_progress(id, InProgress)` 还必须由 store-backed 命令在同一写锁 / mutation 内检查实时依赖状态并调用它，不能以先调用 `is_blocked` 再 transition 的 TOCTOU 流程代替。

## 2. TaskStatus 状态机

### 2.1 状态定义

`Pending` 待处理，`InProgress` 进行中，`Blocked` 有明确阻塞，`Paused` 主动暂停，`Completed` 满足当前验收条件，`Cancelled` 撤销，`Deleted` 仅供内部软删除。未满足的依赖由依赖边计算，`Blocked` 还可说明外部条件，例如缺少测试环境。

### 2.2 迁移矩阵

| 来源 | 可到达 | 必需依据 |
|---|---|---|
| Pending | InProgress、Blocked、Paused、Cancelled、Completed | 首次实际执行、明确阻塞或用户指令。直接完成需完整交付证据 |
| InProgress | Pending、Blocked、Paused、Cancelled、Completed | 回退原因、阻塞事实、用户指令或交付证据 |
| Blocked | Pending、InProgress、Paused、Cancelled | 阻塞解除后才可继续，暂停与撤销独立处理 |
| Paused | Pending、InProgress、Blocked、Cancelled | 明确恢复或撤销，再核对依赖和当前阻塞 |
| Completed | Pending、InProgress | 限有归属的新反例、要求变更或用户纠正，记录重开原因 |
| Cancelled | Pending | 限用户明确恢复 |
| Deleted | 无 | 不可逆 |

### 2.3 语义说明

- 进入进行中须在同一写入临界区检查依赖，失败返回 `TaskBlocked`，不改状态和时间戳。约束仅用于记录进度，不阻止工具执行。首次开始时写 `started_at`，再次进入保留原值。
- 完成须匹配当前目标修订和交付条件。测试进程退出成功只能直接证明该项验证通过。目标涉及其他平台时，缺少对应回执仍留待验证。直接完成在缺少开始时间时使用完成时间。重开清除当前 `completed_at`，保留原证据和首次开始时间。
- 取消保留可查记录。取消前置项时显式调整依赖或保留阻塞，禁止自动认定条件满足。`Deleted` 只能经内部删除命令进入，同次修改解除全部依赖，内存标记不进入快照。

### 2.4 领域事件

状态迁移产生领域事件，供 TUI 投影和日志消费：

| 事件 | 触发 |
|---|---|
| `GoalCreated` / `GoalRevised` / `GoalStatusChanged` | 创建目标、改变验收条件或切换状态 |
| `TaskCreated` | 在指定目标下创建工作项 |
| `TaskCorrected` / `TaskReassigned` / `TaskMerged` | 用户更正、任务重归属或有依据的合并 |
| `TaskStatusChanged { from, to }` | 状态迁移 |
| `TaskDependencyAdded { task_id, blocked_by_id }` | 添加依赖 |
| `TaskDependencyRemoved { task_id, blocked_by_id }` | 移除依赖 |
| `TaskDeleted { task_id }` | 清理依赖边并在 live state 标记 Deleted；仅领域事件，不承诺 durable audit |

> **Decision**：这些事件不是只能在 Task 内部观察的说明性对象。每个成功 mutation command 在持有同一 store lock 时完成状态修改并按确定顺序生成对应 `TaskEvent`，再经公开 `TaskCommandResult<T> { value, events }` 与更新后的 read model 一并返回；失败返回 error 且没有事件。Runtime 必须消费该原子结果，经 event projection ACL 把 `TaskEvent` 映射为 SDK `ChatEvent`，再由 TUI 投影；Task 事件是 TUI Task 状态的唯一事实来源，TUI **NEVER** 自行推导。查询不产生事件并继续返回纯值。内部 event bus 只有出现多个独立进程内消费者时才另行评估。

## 3. 依赖图不变量

### 3.1 DAG 约束

`blocked_by` 定义了一个有向无环图（DAG）：

- 边 `A → B`（A.blocked_by 包含 B）表示"A 被 B 阻塞"，即 B 完成前 A 不能开始。
- 添加边前必须确认两个端点存在且均为 live Task，并检测是否会产生环。
- 依赖边两端必须属于同一 Batch；跨 Batch 请求返回 typed error，且聚合与事件保持不变。
- 自环（A.blocked_by 包含 A）等价于环，直接拒绝。
- 重复添加已有边、移除不存在的边均是幂等成功：不修改 Task、不更新时间戳、不重复产生事件。

### 3.2 环检测算法

使用 DFS 检测：从被依赖项出发，沿 `blocked_by` 链向下遍历，若回到起点则存在环。

```
fn would_create_cycle(task_id, blocked_by_id) -> bool:
  if task_id == blocked_by_id: return true   // 自环
  visited = {}
  stack = [blocked_by_id]
  while stack not empty:
    current = stack.pop()
    if current == task_id: return true       // 回到起点 → 环
    if current in visited: continue
    visited.add(current)
    if let Some(t) = store.get(current):
      for dep in t.blocked_by:
        stack.push(dep)
  return false
```

### 3.3 is_blocked 判定

依赖阻塞只检查 `blocked_by` 中是否有未完成的有效前置项。`Blocked` 状态还可由明确的外部阻塞事实产生。依赖查询只接受 `TaskId`，并在同一权威状态内检查，不能复用调用方缓存的实体。

```
fn is_blocked(task_id) -> bool:
  task = store.get(task_id) or return false
  for id in task.blocked_by:
    if let Some(t) = store.get(id):
      if t.status != Completed && t.status != Deleted:
        return true
  return false
```

### 3.4 反向投影 blocks

`blocks` 是 `blocked_by` 的反向投影：

- 当 `A.add_dependency(B)` 时：`A.blocked_by` 加入 `B`，`B.blocks` 加入 `A`。
- 当 `A.remove_dependency(B)` 时：`A.blocked_by` 移除 `B`，`B.blocks` 移除 `A`。
- `blocks` **NEVER** 被独立写入或修改。

> **Decision**：`blocks` 的存在是为了支持反向查询（"哪些任务依赖我"），避免每次查询都扫描全量。维护成本是 add / remove 时多一次跨聚合写入。

## 4. Batch 实体与生命周期服务

### 4.1 定位

Batch 是 Task-owned 有标识实体，存放在唯一 `TaskStoreState` 权威状态槽中：它有稳定 `BatchId`、状态与持久化生命周期，但 **不是独立聚合根**，`TaskStoreState` 也只是跨 Task / Batch 一致性用例的单一状态持有者。围绕 Batch 的归档 / 中断 / stale 检测函数才是纯领域服务。二者共同承担：

1. 在同一 Batch 中按 Goal 组织跨轮任务。话题切换、单个目标完成、暂停和 Run 终止都不能直接归档整个批次。批次归档前核对所有目标的终态或用户明确的归档意图。
2. 管理 Batch 的生命周期状态（Active / Paused / Archived）。
3. 提供 lifecycle 检测函数（纯函数，无 I/O）。

### 4.2 BatchStatus

```text
BatchStatus = Active | Paused | Archived
```

| 状态 | 语义 |
|---|---|
| **Active** | 当前正在工作的批次 |
| **Paused** | 被用户中断，可恢复 |
| **Archived** | 已完成或废弃，归档 |

### 4.3 Batch 迁移矩阵

| From → To | Active | Paused | Archived |
|---|---|---|---|
| **Active** | — | `pause_batch(id)` | `archive_batch(id)` |
| **Paused** | `resume_batch(id)`；要求当前无其他 Active | — | `archive_batch(id)` |
| **Archived** | ❌ | ❌ | 幂等返回当前实体 |

`pause_batch` 在同一次 mutation 中把目标改为 Paused 并清空 `current_batch`；`resume_batch` 在确认没有其他 Active 后把目标改为 Active 并设置 `current_batch=Some(id)`；`archive_batch` 接受 Active / Paused 的明确 `BatchId`，必要时清空 `current_batch`。因此 Paused 是公开命令可达且可恢复的真实状态，**NEVER** 只是 serde 枚举中的死分支。

### 4.4 Batch 字段

| 字段 | 类型 | 说明 |
|---|---|---|
| `id` | `BatchId` | Task-owned 批次标识 |
| `summary` | `Option<String>` | 用户请求摘要；新建命令要求非空并写 `Some`，`None` 只用于兼容旧 snapshot |
| `status` | `BatchStatus` | 生命周期状态 |
| `created_at` | `u64` | 创建时间戳 |
| `last_active_turn` | `u64` | 最后活跃 turn |
| `silence_turns` | `u64` | 静默 turn 计数 |

Batch 新建时只接收非空摘要。面板按 `BatchId` 查询 `TaskBatchSnapshot`，展示稳定排序的目标、任务和批次内统计。默认显示活动批次，历史查询可指定已暂停或归档的批次。不得用全局计数替代批次结果，也不得为隐藏旧项删除历史。

### 4.5 Lifecycle 检测函数

三个纯函数，输入 Task 与 Batch 快照，输出检测结果：

| 函数 | 场景 | 输出 |
|---|---|---|
| `detect_batch_all_completed` | 上一批次全部完成 → 应归档 | `Option<BatchId>` |
| `detect_interrupted_batch` | 新话题打断旧批次 → 旧批次有未完成任务 | `Option<InterruptedBatchInfo>` |
| `detect_stale_batches` | 批次静默过久 → 陈旧 | `Vec<StaleBatchInfo>` |

> **Decision**：检测函数是纯函数，不产生副作用。集合型输入的遍历顺序不是领域语义：返回的 Batch 与 Task ID 必须按强类型 ID 升序稳定排列；存在多个 interrupted 候选时选择最小 `BatchId`。调用方根据检测结果，以明确 `BatchId` 调用 `archive_batch`（`pause_batch` / `resume_batch` 为 Task-internal 能力，见端口文档 §1.1）。状态变化与 `current_batch` 更新仍由 TaskAccess 实现原子守护。

## 5. TaskSnapshot

### 5.1 版本与结构

增强追踪采用 V3 快照。任务的 `phase` 保存完整阶段，`status` 保留兼容视图。`tracking` 保存目标集合、任务归属、修订、证据、用户纠正保护、合并映射和焦点。每个目标关联一个现存批次。`last_goal` 记录已分配的最大目标 ID，初值为零。Session 同代保存[输入消费位置与通知确认范围](03-automatic-tracking.md#42-会话检查点与恢复)，这些位置单独推进时不改变 Task 修订。

`tracking.applied` 为每份已采用的提案保存来源、局部编号到实际目标和任务 ID 的绑定，以及按操作记录的生效结果。恢复时按实际实体检查字段保护、解锁、完成和完成失效。例如，同一次用户纠正可以完成甲、修订乙。即使两者引用同一条消息，乙的修订也不会使甲的完成证明失效。等值修改不产生状态变化记录。V3 拒绝未知字段、缺失的必填绑定和悬空引用。

读取 V1 / V2 时按批次 ID 升序为每个有存量任务的批次分配兼容目标，沿用原批次摘要或显示历史分组名。保留任务 ID、状态、依赖和有效序号。批次内正序号重复时，按任务 ID 升序保留首个拥有者，再为重复、缺失或为零的序号分配空位。旧完成项保留历史来源，不补造证据。兼容加载不产生事件或提醒。传统任务操作仍可写 V2，首次生效的追踪变更才写 V3。关闭追踪时保留历史快照。未知版本拒绝恢复。

以下为 V2 兼容格式。V1 是没有版本字段的旧对象。

```text
{ "schema_version": 2, "revision": "…", "tasks": […],
  "next_task_id": "…", "next_batch_id": "…",
  "current_batch": "…" | null, "batches": […] }
```

| 字段 | 类型 | 说明 |
|---|---|---|
| `schema_version` | `u32` | V2 固定为 `2`；future version fail-closed |
| `revision` | `TaskRevision` | snapshot 对应完整 state 的权威提交版本；V1 缺失时升级为 `0` |
| `tasks` | `Vec<PersistedTask>` | 所有非 Deleted Task 的持久化 DTO；只含权威字段，**NEVER** 含派生 `blocks` |
| `next_task_id` | `TaskId` | 下一个待分配 Task ID；V1 的 `next_id` 由 Task-owned codec 升级 |
| `next_batch_id` | `BatchId` | 下一个待分配 Batch ID；V1 缺失时由最大已存 BatchId + 1 派生 |
| `current_batch` | `Option<BatchId>` | 唯一 Active Batch；没有 Active 时为 `None`，**NEVER** 使用 0 哨兵值 |
| `batches` | `Vec<PersistedBatch>` | 所有 Batch 权威字段；运行时 `Batch` 不直接 serde |

V2 的 Task/Batch/counter/revision ID 均使用非零（revision 可为零）十进制字符串。V1 reader 接受历史 Task `id: String` 与 Batch/counter 数字组合；V2 envelope 内出现数字 ID 或同一 V2 文档混用数字/字符串时必须拒绝。对象未知字段忽略以允许 additive compatibility，但缺失 V2 必填字段、非法枚举或无法表示的值必须返回 typed decode error。

### 5.2 快照边界

- 快照收集时**过滤 Deleted 状态**的 Task（不落盘已删除任务）；`TaskAccess::delete` 已先原子移除其全部依赖边，因此任何合法 live state 收集出的快照 **MUST** 不含 dangling reference，并能被同版本 validator 接受。
- `PersistedTask` / `PersistedBatch` **MUST** 显式列出权威字段；`TaskSnapshot` **NEVER** 直接 serde 运行时 `Task` / `Batch`。`blocked_by` 是唯一持久化依赖事实，validator 只从已验证的 `blocked_by` 构造全部反向 `blocks`；旧 wire 若携 `blocks` 作为未知字段会被忽略。
- codec 与 aggregate validation 分阶段执行：codec 只负责 JSON/version/wire vocabulary/ID 表示升级；validator 负责 ID 唯一、非零、引用、DAG、Batch/current_batch、next ID、状态/时间戳与 revision 不变量。两阶段都不接触 live store。
- `#888` 提供 Task-private 的候选 state 构造与原子 install seam：完整验证成功后才在一把同步锁内一次替换 `TaskStoreState`（其中包含 revision），失败时 live state/revision 完全不变。该 seam 不构成公开 persistence port。
- `#890` 才发布 `TaskPersist`、opaque prepare/commit token 并由 Context Management 在 exclusive session-switch lease 内协调；Session 落盘和 absent/captured-empty ACL 也不由 `#888` 接线。

### 5.3 跨 BC 快照组装

Session 落盘时，Context Management 经 `TaskPersist::collect_snapshot()` 获取 `TaskSnapshot`，将其嵌入 Session 持久化 DTO。恢复时先取得 exclusive session-switch lease，再依序准备 Project → Config → Memory → Task：Project 验证 identity，Config 构造目标 snapshot，Memory 以 candidate config eager-open，最后 `TaskPersist::prepare_restore(snapshot)` 取得不修改 live state 的 token。四个 participant 全部 prepare 成功后，才在**同一 lease**内进入无失败 commit；任一 prepare 失败时四者 live state 全旧。Runtime 只获得同一实例的 `TaskAccess`，模型工具不持有任务端口。

这是 Context Map §8 定义的 ACL 位置之一：跨 BC 快照组装经端口，不共享内部结构。

## 6. 标识策略

### 6.1 会话内标识

`GoalId`、`TaskId` 与 `BatchId` 分别由聚合在当前 Session 内单调分配。新格式使用非零十进制字符串。批次暂停、归档、合并与任务删除均不得导致 ID 复用，失败命令不消耗计数器。跨 Session 的视图与命令必须同时验证 Session 绑定。

Task codec 按 §5 区分历史格式与 V3。`next_task_id` 与 `next_batch_id` 必须大于对应的最大存量 ID，包含合并保留的任务别名。`last_goal` 不得小于最大目标 ID。分配新 ID 时检查溢出。`TaskRevision(0)` 是合法的空状态修订。

## 7. 相关文档

- Task 端口与 Published Language：[02-ports-and-published-language.md](02-ports-and-published-language.md)
- 模块入口：[README.md](README.md)
- 统一语言：[../../01-system/02-ubiquitous-language.md](../../01-system/02-ubiquitous-language.md) §6
- Context Map：[../../01-system/03-context-map.md](../../01-system/03-context-map.md) §6 / §7 / §8 / §10
- Current → Target 迁移责任：[../../03-engineering/03-migration-governance.md](../../03-engineering/03-migration-governance.md)

## 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-07-12 | 初稿：Task 聚合根、状态机迁移矩阵、依赖图不变量、Batch 与 lifecycle、TaskSnapshot | #791 |
| 2026-07-14 | TaskSnapshot 恢复改为 prepare / commit token，由 Context Management 与 Project 联合协调 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-14 | 固定 v0.1.0 的单 Session 单调数字 ID，移除未排期的 UUIDv7 Current → Future 混写 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-14 | 分离 Task-owned wire codec 与 typed prepare，并持久化 next_task_id / next_batch_id 防止恢复后 ID 复用 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-14 | 固化 typed/fallible create 与 Batch pause/resume/archive-by-id 迁移，使 Paused 可达并移除未持久化 description 参数 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-26 | 固化 Batch-scoped 查询、历史发现与局部统计语义；Archived 历史保留且不得混入 current Batch 摘要 | [#1415](https://github.com/rushsinging/aemeath/issues/1415) |
| 2026-07-16 | 校验 #885 领域内核实现：强类型 ID、私有实体、typed create、严格局部状态机、事件、聚合骨架与 typed lifecycle 对齐；DAG、端口、snapshot/restore、ACL 与 legacy 退役仍按 #886–#891 承接 | [#885](https://github.com/rushsinging/aemeath/issues/885) |
| 2026-07-16 | 从 Task 实体移除 `owner`：Agent 分配属于 Runtime-owned 执行绑定，legacy Tool/Storage 字段由 #889/#891 迁移退役 | [#885](https://github.com/rushsinging/aemeath/issues/885) |
| 2026-07-16 | 增加 Task-owned `started_at` / `completed_at` 执行时间事实，锁定首次开始、重入保留与 Pending 直接完成语义；snapshot/codec 由 #888/#890 承接 | [#885](https://github.com/rushsinging/aemeath/issues/885) |
| 2026-07-17 | #888 锁定 V1 reader / V2 canonical envelope、revision wire、unknown-field 策略、纯 typed validation 与内部 validate-then-swap seam；正式 TaskPersist/恢复协调仍归 #890 | [#888](https://github.com/rushsinging/aemeath/issues/888) |
