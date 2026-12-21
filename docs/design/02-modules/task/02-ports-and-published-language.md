# Task 端口与 Published Language

> 层级：02-modules / task（模块战术设计）
> v0.2.0 目标设计。模型和调度的输入输出见[自动任务追踪](03-automatic-tracking.md)，本章规定提交、查询和保存的边界。

## 1. TaskAccess 与 TaskPersist

同一个 TaskStore 分别向 Runtime 提供 `TaskAccess`，向 Context Management 的 Session 协调器提供 `TaskPersist`。Runtime 无权恢复快照，模型、工具和 UI 无权直接修改聚合。

### 1.1 端口定义

| 操作 | 输入 | 返回及边界 |
|---|---|---|
| 读取跟踪状态 | Session 绑定与可选 Goal / Batch 标识 | 同一修订的目标、任务、证据引用及批次统计，禁止分次读取后拼装 |
| 准备自动变更 | 基线修订、幂等键、来源与一批变更 | 逐项校验后返回不可伪造的一次性候选或拒绝原因，尚不改变可见状态 |
| 准备用户纠正 | 明确的目标或任务 ID、预期修订、修改字段 | 同一校验链，用户来源只能由可信 SDK 命令标记，分析器不能声明该权限 |
| 确认候选 | 已持久化候选对应的提交凭据 | 在同一提交保护范围内发布一次新状态、完整视图和有序变化，幂等空操作无事件 |

以下列出能力边界。分析与纠正共享一次提交协议，调用方不能循环调用单项写命令。`clear` 属于 Session 清空，不能从模型提案触发。

| 范围 | 契约 |
|---|---|
| 公开查询 | 按修订读取完整视图、按 ID 查询目标或工作项、按批次读取历史。序号仅供展示，不能充当跨目标身份。 |
| 公开准备与确认 | 准备阶段返回私有候选、预期修订及变化。Session 协调器通过 `TaskPersist` 收集候选快照。持久化成功后确认，失败即丢弃候选。 |
| 候选内部命令 | 创建批次与目标，创建、修订、重归属、合并或撤销工作项，处理依赖、标签和状态。单项命令产生的事件在整批发布前不可见。 |
| 依赖与生命周期 | 在同一候选内校验整组依赖的环和阻塞条件，维护反向边。批次暂停、恢复与归档按 ID 执行，不由当前焦点隐式决定。 |

以下为内部创建参数和持久化端口的示意，目标 ID 由同批候选解析后绑定，错误类型只列代表项。

```rust
pub struct TaskCreateSpec {
    subject: String,
    description: String,
    active_form: Option<String>,
    priority: TaskPriority,
}

pub struct BatchCreateSpec {
    summary: String,
}

impl TaskCreateSpec {
    pub fn try_new(
        subject: String,
        description: String,
        active_form: Option<String>,
        priority: TaskPriority,
    ) -> Result<Self, TaskCommandError>;
}

impl BatchCreateSpec {
    pub fn try_new(summary: String) -> Result<Self, TaskCommandError>;
}

pub trait TaskPersist: Send + Sync {
    fn collect_snapshot(&self) -> TaskSnapshot;
    /// 完整校验快照并构造不透明令牌；NEVER 修改 live state
    fn prepare_restore(
        &self,
        snapshot: &TaskSnapshot,
    ) -> Result<PreparedTaskRestore, TaskRestoreError>;
    /// 在 session-switch gate 内消费已验证令牌；MUST 无失败、无取消点
    fn commit_restore(&self, prepared: PreparedTaskRestore);
}

pub enum TaskCommandError {
    InvalidTaskSubject,
    InvalidBatchSummary,
    TaskIdExhausted,
    BatchIdExhausted,
    RevisionExhausted,
    IllegalTransition { from: TaskStatus, to: TaskStatus },
    DeletedOnlyViaDelete,
    IllegalBatchTransition { id: BatchId, from: BatchStatus, to: BatchStatus },
    TaskNotFound { id: TaskId },
    BatchNotFound { id: BatchId },
    NoActiveBatch,
    DependencyCycle { task_id: TaskId, blocked_by_id: TaskId },
    CrossBatchDependency { task_id: TaskId, blocked_by_id: TaskId },
    TaskBlocked { id: TaskId, blocked_by: Vec<TaskId> },
    ActiveBatchConflict { active: BatchId, requested: BatchId },
    BatchNotActive { id: BatchId, status: BatchStatus },
}

pub struct TaskCommandResult<T> {
    pub value: T,
    pub events: Vec<TaskEvent>, // 与本次成功 mutation 原子产生、顺序稳定
    revision: Option<TaskRevision>, // 私有；只经 revision() 读取
}

impl<T> TaskCommandResult<T> {
    pub fn revision(&self) -> Option<TaskRevision>;
}
```

`TaskRevision` 是 Task backing 的单调提交版本，空 store 从 `0` 开始。每次实际改变 `TaskStoreState` 的成功命令只递增一次，即使命令原子修改多个 Task、Batch 或依赖边；此时 `TaskCommandResult::revision()` 返回提交后的权威 `Some(TaskRevision)`。失败命令、只读查询和幂等 no-op 均不递增；聚合内尚未提交的本地结果与 store 幂等 no-op 的 `revision()` 均返回 `None`。`revision` 字段及其写入能力保持 Task-private，外部调用方只能通过 accessor 读取，不能伪造提交信息。真实提交的 revision 与命令的 `value` / `events` 在同一 state transaction 中产生，调用方 **NEVER** 通过命令后另查 revision 拼接提交结果。revision 溢出返回结构化 `RevisionExhausted`，state、events 与 revision 全部不变。`#887` 不引入 expected-revision/CAS 参数；若未来出现多 writer 乐观并发需求，必须另行设计冲突协议。

所有 mutation command 都返回 `TaskCommandResult<T>`；Runtime 必须先消费 `events` 并经 ACL 投影，再使用 `value` 更新本地 read model。失败没有事件。依赖改写命令（`replace_dependencies` 及 Task-internal 的单边 `add_dependency` / `remove_dependency`）即使调用方先做环探测，也 **MUST** 在同一 store write mutation 内重新检查环；`transition_with_progress(id, InProgress)` 同理必须锁内检查 blocked——探测查询只是规划提示，不能充当写入 precondition。

`TaskCreateSpec` 和 `BatchCreateSpec` 限于领域内部。创建工作项前必须解析所属目标和有效批次，验证非空标题、摘要和来源。仅在候选内分配 ID。非法输入或 ID 溢出返回结构化错误，整批不发布。用户更正标题和描述时应用同样的校验，等值修改无事件。

`Task.batch` 是非可选引用，因此 `create_task` **MUST** 把新 Task 绑定到 `current_batch` 指向的唯一 `Active` Batch；合法空 snapshot 的 `current_batch=None` 时返回 `NoActiveBatch`，**NEVER** 隐式创建不可见 Batch、写入 `BatchId(0)` 或返回缺少 batch 的 Task。调用方必须先显式 `create_batch`。`create_batch` 要求当前没有 Active Batch，否则返回 `ActiveBatchConflict { active, requested }`；新建命令只接收并持久化 `summary`，**NEVER** 发布 Batch 不拥有的 `description` 参数。

批次内部命令明确指定 `BatchId`。暂停清空当前活动指针，恢复前检查无其他活动批次，归档同时清理匹配的活动指针。重复归档是幂等操作。无效引用或非法迁移拒绝整个候选。单个目标的暂停、重开或完成不替代批次生命周期命令。

`TaskProgressSnapshot` 与同次提交的完整视图、变更明细和修订一致。SDK 根据完整视图呈现目标和任务，Context 只消费尚未确认的净变化。窗口折叠不影响计数、证据和通知。`TaskBatchStats` 与 `TaskBatchSnapshot` 提供按批次查询和历史发现，不能用全局统计替代。

### 1.2 恢复协议类型（#888 / #890，非 #887 范围）

`#887` 只建立 `TaskAccess`、revision 与单一事务 backing。`#888` 定义 Task-owned V1/V2 wire codec、`TaskSnapshot`、纯 typed validator 与 Task-private 的 validate-then-swap install seam；它不发布跨 BC persistence capability。`#890` 才发布 `TaskPersist`、opaque prepare/commit token，并完成 Context/Composition 接线。

因此下列 `PreparedTaskRestore` / `TaskPersist::prepare_restore` / `commit_restore` 是 **#890 Target**，不是 #888 的公共 API。#888 的候选 `TaskStoreState` 只能在 Task crate 内构造和安装，外部不能绕过 validator：

```rust
#[must_use]
pub struct PreparedTaskRestore { /* private: 完整 TaskStoreState */ }

pub enum TaskRestoreError {
    DuplicateTaskId { id: TaskId },
    DuplicateBatchId { id: BatchId },
    DanglingDependency { task_id: TaskId, dependency_id: TaskId },
    DependencyCycle,
    PersistedDeletedTask { id: TaskId },
    InvalidBatchReference { task_id: TaskId, batch_id: BatchId },
    InvalidCurrentBatch { batch_id: BatchId },
    InvalidNextTaskId,
    InvalidNextBatchId,
}

pub enum TaskSnapshotDecodeError {
    InvalidTaskIdFormat,
    InvalidBatchIdFormat,
    MixedIdFormat,
    InvalidLegacyCounter,
    MalformedSnapshot,
}

impl TaskSnapshot {
    /// Task-owned wire ACL：raw JSON → typed snapshot；Context 不解析内部 ID。
    pub fn decode_wire(raw: &serde_json::value::RawValue)
        -> Result<Self, TaskSnapshotDecodeError>;
    pub fn empty() -> Self;
}
```

`PreparedTaskRestore` 的类型名因 `TaskPersist` 跨 crate 消费而公开，但字段与构造器 **MUST** 保持 Task-private；它 **NEVER** 实现 `Clone`、`Serialize` 或 `Deserialize`，只允许 `commit_restore` 按值消费一次，因此不是持久化 Published Language。`TaskRestoreError` 是 prepare 阶段的结构化协议错误，**NEVER** 以字符串替代错误类别。

### 1.3 端口设计原则

| 原则 | 说明 |
|---|---|
| **返回值用 PL 类型** | 所有返回值是 `Task`、`TaskSnapshot` 等 Published Language 类型，不泄漏内部结构 |
| **不暴露 store** | 调用方拿不到 `&TaskStore` 或 `&HashMap` |
| **只发布意图命令** | `TaskAccess` 只接受 transition / priority / dependency / tag / delete 等目的性命令，**NEVER** 向调用方交出 `&mut Task` 或公开字段写权限 |
| **能力分离** | `TaskAccess` 只含日常命令 / 查询；`TaskPersist` 独占 snapshot 与 restore，二者来自同一 backing instance |
| **快照经窄端口** | `collect_snapshot` / `prepare_restore` / `commit_restore` 是跨 BC 快照组装与原子恢复的唯一入口 |
| **准备不变更 live state** | `PreparedTaskRestore` 是 Task-owned、不可伪造、一次性消费的 opaque token；prepare 失败时旧 Task 集合保持原样 |
| **提交无失败** | Context Management 持有排他 session-switch gate 后调用同步 `commit_restore`；token 已验证，commit 无 I/O、无 await、无错误返回 |

### 1.4 消费方

| 消费方 | 使用方式 |
|---|---|
| **Agent Runtime** | 只获得 `TaskAccess`，提交自动变更或用户纠正。依赖校验失败只影响提案，不参与 Agent 执行准入。 |
| **Context Management** | 只获得 `TaskPersist`：Session 落盘时 collect；恢复时先取得 exclusive session-switch lease，再在同一 lease 内与 Project 一起 prepare / commit |
| **TUI** | 经 SDK 事件投影 Task 状态，**NEVER** 直接调用 Task OHS |

## 2. Task Published Language

### 2.1 PL 类型清单

Context Map §7 和 §10 决策：Task 类型是 Task BC 的 Published Language（非 Shared Kernel），由 Task BC 独占不变量，其他 BC 引用其发布类型。

| PL 类型 | 说明 | 消费方 |
|---|---|---|
| `Task` | 运行期命令 / 查询 read model；含派生 `blocks`，**NEVER** 用作 Session 持久化 DTO | Runtime |
| `Goal` / `TaskView` | 当前要求、目标归属、状态、来源和纠正记录的只读视图 | Runtime 经 SDK 转交 TUI |
| `GoalId` / `TaskId` / `BatchId` | 单 Session 内的稳定强类型标识，按十进制字符串编码 | Runtime、Context Management、SDK |
| `TaskStatus` / `TaskPriority` | 状态依照[领域模型](01-domain-model.md) §2，优先级仅用于排列 | Runtime、SDK |
| `TaskCommandResult<T>` / `TaskEvent` | 同次提交的结果及有序事件 | Runtime |
| `TaskCommandError` | 结构化拒绝原因，包括失效基线、非法引用、证据不足和纠正冲突 | Runtime |
| `Batch` / `BatchStatus` | 批次及其生命周期 | Runtime |
| `TaskProgressSnapshot` | 同一修订的目标、任务、分组统计与变化 | Runtime |
| `TaskBatchStats` / `TaskBatchSnapshot` | 按批次查询的统计、元数据与有序任务 | Runtime |
| `TaskLifecycleSnapshot` | 带显式 stale threshold 的 Batch lifecycle 纯值输入 | Runtime |
| `TaskSnapshot` | 可持久化快照 | Context Management |
| `PersistedTask` | `TaskSnapshot` 内部持久化 DTO；不含派生 `blocks` | Context Management（只随 snapshot） |
| `TaskStoreStats` | 统计信息；Task-internal（未发布到 `TaskAccess`），crate 外 batch 统一经 `TaskBatchStats` / `TaskBatchSnapshot` | Task（内部） |

### 2.2 PL 所有权与发布边界

| 边界 | 角色 | 说明 |
|---|---|---|
| **Task capability root 的受控 façade** | 所有权属 | 类型定义的权威来源；不规定独立物理目录 |
| **`packages/sdk`** | 契约 crate | SDK 中引用 Task PL 类型，供 TUI / Server 消费 |

`build.rs` 与 SDK **MUST** 从 Task BC 的同一类型定义生成或引用 JSON Schema；**NEVER** 在 `shared`、SDK 与 Task 三处复制 schema 或领域类型。若编译期工具需要独立依赖边界，Task 必须发布受控 re-export 或生成产物，而不是转移所有权。具体是与 `task.rs` 共置还是按证据展开 `model.rs`，只由 [代码组织规范](../../01-system/06-code-organization.md) 的判据决定。

### 2.3 序列化约定

- 需要进入 SDK event 的 read model 可实现 serde；Session 持久化只编码 `TaskSnapshot` 内的专用 wire DTO，**NEVER** 直接编码运行时 `Task` / `Batch`。运行时 opaque token 不实现 serde。
- V2 枚举使用稳定 `snake_case`；Task/Batch/counter/revision ID 写为十进制字符串。对象未知字段忽略以支持 additive compatibility，V2 必填字段、非法 enum 与 future schema version fail-closed。
- V1 reader 接受无 Task schema version 的历史结构：Task ID 字符串、Batch/counter 数字、`current_batch=0` 哨兵、缺失 `next_batch_id` 与新增字段。V2 envelope **MUST** 拒绝数字 ID 或 mixed representation；Context 的 Session reader 只委托 Task codec，不解析 Task / Batch ID。
- 增强追踪首次真实变更写入 V3，兼容规则见[领域模型](01-domain-model.md) §5。任务、目标、批次、依赖和标签按稳定顺序编码，同一逻辑状态产生相同字节。

## 3. TaskStore 与 Session 持久化边界

### 3.1 分层关系

```
TaskAccess + TaskPersist            ← 同一 Task-owned backing 的两个窄 OHS
  └── TaskStore (in-memory backing)  ← 同时实现两者，只持有单一 TaskStoreState

Context Session Repository ──消费 TaskSnapshot──▶ Storage 原子写机制
```

### 3.2 TaskStore 定位

TaskStore 是 Task BC 的内存 backing：

- **持有单一状态**。`TaskStoreState` 统一维护批次、目标、任务、修订、证据引用与各自的 ID 计数器。发布时在同一同步锁内替换完整状态。
- **区分访问与恢复**。Composition 仅向主 Runtime 提供 `TaskAccess`，仅向 Context 的 Session 协调器提供 `TaskPersist`。
- **不执行文件 I/O**：TaskStore 只发布 / 恢复 snapshot；Context Management 的 Session repository 才把 snapshot 内嵌 Session 并调用 Storage 原子写机制。
- **数据所有权不变**：Task 数据本体与 schema 归 Task BC，Storage 只保存 Session repository 提交的 bytes，**NEVER** 形成第二条 Task 文件路径。

分析调用不持有聚合锁。提交时 Session 协调器在同一写入序列中复核会话绑定与预期修订，收集候选快照及待送变化，写入成功才安装候选。`TaskPersist` 的快照收集、恢复和其他写入共用写入互斥锁，避免旧快照覆盖新状态。`TaskAccess` 查询只使用状态锁，保存期间仍能读取上一次完整提交。状态锁不跨越网络或文件 I/O。恢复由排他切换保护，切换前得到的异步响应失去写入资格。

### 3.3 Production wiring

`task::wire_task()` 只供 Composition 装配。同一实例的 `access()` 提供给主 Runtime，`persist()` 提供给 Context 的 Session 协调器。子运行只上报执行事实，不启动另一套跟踪器。`TaskWiring` 不进入业务类型。

### 3.4 持久化模型

Task 的持久化不独立落盘，而是通过 Session 快照内嵌：

1. Context Management 触发 Session 落盘。
2. 经 `TaskPersist::collect_snapshot()` 获取 `TaskSnapshot`。
3. `TaskSnapshot` 嵌入 Session 持久化 DTO。
4. Storage 将 Session DTO 原子写入 `~/.agents/sessions/`。
5. 恢复时反向：读取 Session DTO → 兼容 ACL 将 absent legacy 升级为规范空快照、保留 captured empty 原值 → 在同一 exclusive lease 内依序 prepare Project → Config → Memory → Task；四者全部成功后才进入无失败 commit。

> **Decision**：Task **NEVER** 独立驱动持久化。所有落盘经 Session 快照路径，确保 Task 与 Session 状态一致。

## 4. 与 Context Management 的集成

### 4.1 快照组装

Session 落盘时的快照组装是 Context Map §8 定义的关键 ACL 位置之一：

```
Context Management                Task BC
     │                               │
     │  collect_snapshot()           │
     │ ────────────────────────────▶ │
     │                               │ 返回 TaskSnapshot
     │ ◀──────────────────────────── │
     │                               │
     │  嵌入 Session DTO             │
     │  写入磁盘                     │
```

### 4.2 快照恢复

```
Context Management                Task BC
     │                               │
     │  读取 Session DTO              │
     │  提取 TaskSnapshot             │
     │                               │
     │  prepare_restore(snapshot)    │
     │ ────────────────────────────▶ │
     │                               │ 完整校验；live state 不变
     │ ◀──────────────────────────── │
     │  Prepared token / Err         │
     │                               │
     │  commit_restore(token)        │
     │ ────────────────────────────▶ │
     │                               │ gate 内无失败全量替换
```

### 4.3 边界约束

- Context Management **NEVER** 直接操作 Task 内部状态。
- 快照组装经 `TaskPersist`，Runtime 只持 `TaskAccess`。Session 协调器可以收集已准备的候选快照用于原子写入，普通查询在发布前仍读取上一份已提交状态。
- Task codec 负责解码和旧格式转换。`prepare_restore` 在独立值上校验批次、目标、工作项、计数器、合并映射和依赖关系，检查状态与时间、证据归属和纠正记录。拒绝重复 ID、持久化的软删除标记、未知版本和非法引用。任何失败都不替换当前状态。
- 工具查询和更新回执中的 `blocked_by`、SDK 与压缩摘要中的 `blocked_by_sequences` 只列当前仍阻塞执行的前置任务，编号取自同一列表。已完成的前置任务保留依赖关系，重新打开后可再次阻塞后续任务。目标退出进度统计后，其未完成的前置任务仍按任务本身的状态判定。
- `blocked_by` 是持久化依赖事实，`blocks` 只是反向投影。prepare **MUST** 忽略 wire 中可能存在的旧 `blocks` 值，并从已验证的 `blocked_by` 在 candidate state 内完整重建，**NEVER** 把损坏的反向投影提交到 live state；新 snapshot writer **MUST** 通过 `PersistedTask` 省略该字段，**NEVER** 直接 serde 运行时 `Task`。
- `commit_restore` 是全量替换，不做增量合并；captured empty **MUST** 清空旧任务。兼容 reader 遇到 absent legacy **MUST** 调用 Task-owned `TaskSnapshot::empty()` 构造 `tasks=[] / next_task_id=TaskId(1) / next_batch_id=BatchId(1) / current_batch=None / batches=[]`，记录 `LegacyTaskSnapshotAbsent` 诊断，再走同一 prepare / commit；它 **NEVER** 保留当前 Session 的旧 Task，也 **NEVER** 把兼容来源写入 live Task state。legacy snapshot 缺 `next_batch_id` 时，codec 以最大 BatchId + 1 派生并检查溢出。
- 新 writer **MUST** 始终写出 `Some(TaskSnapshot)`，即使没有任务也写 captured empty；`None` 只允许出现在 legacy wire DTO reader。
- `collect_snapshot` **MUST** 满足 round-trip：任一合法 live Task state 产生的快照可被同版本 `prepare_restore` 接受。`delete` 在过滤 tombstone 前必须从所有活 Task 移除双向依赖边，**NEVER** 生成 dangling reference。
- Project → Config → Memory → Task 四个 participant 的 prepare / commit **MUST** 只由 Context Management 的联合恢复协调器在同一个已持有的 exclusive session-switch lease 内调用；prepare token 生成与 commit 之间 **NEVER** 释放 lease。

## 5. 与 Agent Runtime 的集成

### 5.1 Runtime 消费模式

Runtime 只在启用时调度[后台分析](03-automatic-tracking.md)。分析端口输入为带来源的有限增量，输出为变化提案、明确无变化或分类错误。分析器只读，不能持有 TaskAccess。新话题不隐式归档，查询不创建目标。

| 入口 | 行为 |
|---|---|
| 异步提案返回 | 复核 Session、配置代次和基线修订，向 Task 提交整批候选 |
| 用户更正 | 单独校验用户来源和版本，及时提交，旧自动结果失效 |
| 持久化成功 | 按同一修订发布 SDK 完整视图和提醒增量，监听器不二次查询拼装 |
| 恢复或切换 | 重绑视图，只还原未确认通知，不推断旧任务发生变化 |
| 服务暂停 | 单独报告原因，不增加任务修订，不阻塞主运行 |

### 5.2 边界约束

- Runtime **NEVER** 守护 Task 状态机不变量——不变量由 Task BC 独占。
- Runtime **NEVER** 直接读写 Task 字段，也拿不到 `&mut Task`；只调用 `TaskAccess` 的目的性命令。
- Runtime 通过领域事件投影 Task 状态到 TUI，TUI 不自行推导。

## 6. 相关文档

- Task 领域模型：[01-domain-model.md](01-domain-model.md)
- 模块入口：[README.md](README.md)
- Context Map：[../../01-system/03-context-map.md](../../01-system/03-context-map.md) §4 / §6 / §7 / §8 / §10
- Runtime 端口与装配：[../runtime/06-ports-and-adapters.md](../runtime/06-ports-and-adapters.md)
- Context Management Session：[../context-management/01-session.md](../context-management/01-session.md)

## 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-07-12 | 初稿：Task 访问契约、PL 清单与发布位置、Storage 集成、跨 BC 快照组装 | #791 |
| 2026-07-14 | 拆分 TaskAccess / TaskPersist；快照恢复改为无副作用 prepare + gate 内无失败 commit，并明确 absent legacy / captured empty | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-14 | 新建命令改为 typed/fallible spec，补齐 Batch pause/resume/archive-by-id 并移除 current-only complete shortcut | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-26 | 增加 Batch-scoped 查询投影、历史发现与结构化 reminder 边界，禁止消费方用全局统计代替 Batch 统计 | [#1415](https://github.com/rushsinging/aemeath/issues/1415) |
| 2026-09-27 | port 卫生收窄：TaskAccess 发布面按实际消费收敛为 19 方法，12 个零外部消费能力降为 TaskStore `pub(crate)` 固有方法（Task-internal，契约测试锁定行为） | port 卫生复审 |
