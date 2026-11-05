# 上下文地图（Context Map）

> 层级：01-system（系统级总体设计）
> 状态：Target（目标设计）｜Milestone：v0.1.0｜对应 Issue：[#972](https://github.com/rushsinging/aemeath/issues/972)
> 本文定义 15 个 Bounded Context 之间的集成关系、方向、端口与防腐边界。以核心域 **Agent Runtime** 为中心组织（hub-and-spoke）。**只描述目标态集成关系，不记录当前代码位置。**
> **Workflow Graph 目标设计**：Workflow 是独立 Bounded Context，拥有 Session 级 Graph Definition / Node / Edge / State（一个 Session 0..n Workflow，同一时刻至多一个 Active），经八个始终出现在 LLM Tool Schema 的 Graph tool（`workflow_create` / `workflow_list` / `workflow_query` / `workflow_update` / `workflow_update_node` / `workflow_replan` / `workflow_locate_trace` / `workflow_fetch_trace`）与 Runtime 协作；Runtime 每轮按 Session 最新状态组织上下文，向 Provider 只传通用 messages / tool schema / model options（具体读取 / 注入协议待决，见 workflow/01-workflow-design.md），Runtime 不解释节点语义、不计算下一节点、不推进 Graph，也不存在 Workflow 反向约束 Run 的专用查询端口。旧 Reasoning Graph（Reasoning Node、五节点固定 effort、ReasoningPort、GraphPhaseChanged）已退役；ReasoningLevel 只从配置 / 用户命令静态冻结。**Provider option resolver 领域迁移已完成但仍未接生产链路**，上述集成关系是 Target 设计，Runtime/Context/TUI 尚未端到端消费 Provider resolver；是否接线由 v0.2.0 [#1142](https://github.com/rushsinging/aemeath/issues/1142) 决策。

## 1. 集成模式图例

| 缩写 | 全称 | 含义 |
|---|---|---|
| **C/S** | Customer/Supplier | 上下游依赖；下游（客户）能对上游（供应商）提需求、有话语权 |
| **CF** | Conformist | 下游只能顺从上游模型，无话语权 |
| **OHS** | Open Host Service | 上游提供稳定对外服务（端口 / API） |
| **PL** | Published Language | 公共契约语言（DTO / trait） |
| **ACL** | Anticorruption Layer | 防腐层：翻译上游模型，防污染自身领域 |
| **Pub/Sub** | Publish/Subscribe | 单向事件流；发布者不知谁消费、消费者不影响发布者 |
| **SK** | Shared Kernel | 少量共享内核类型 |

## 2. 上下文地图总览

```
                    ┌────────── 入站适配器（交付层，非 BC） ──────────┐
                    │   CLI      TUI(+ACL)      REPL      Server(Future) │
                    └───────────────────┬───────────────────────────────┘
                                        │  AgentClient（入站端口 = OHS + PL，所有权属核心域）
                                        ▼
   ┌──────────────────────────  核心域  ──────────────────────────┐
   │   Agent Runtime（唯一 Agent 执行生命周期状态机 Run；派生 / 执行 SubAgent） │
   └───────┬───────────────────────────────────────────────────────┘
           │ 支撑能力契约（C/S，Runtime 是 Customer）
   ┌───────┼────────┬────────┬────────┬───────┬───────┬────────┐
   ▼       ▼        ▼        ▼        ▼       ▼       ▼        ▼
 Context Workflow Provider  Tool    Policy  Memory  Task      Hook
 Mgmt   (Graph)   (ACL)   &Skill&Cmd
   │                                                      │
   ▼ 持久化（C/S）                                         ▼ Pub/Sub
   Storage  ◀── Memory / Audit 也经此落盘                   Audit（Usage facts）
             Task 只由 Context Session 内嵌 snapshot 持久化

 Context Mgmt ── WorkspaceRead / WorkspacePersist ──▶ Project
 Tool ────────── WorkspaceRead / WorkspaceControl ──▶ Project
   ▲
   │ CF + PL（ConfigSnapshot）
 Config ───────────────────────────────▶ 所有 BC（全局上游）
                                          Logging（全局横切）
```

## 3. 入站边：交付层 → 核心

| 消费方 | 供应方 | 模式 | 端口 / 契约 |
|---|---|---|---|
| CLI / TUI / REPL | Agent Runtime | C/S + **PL** + **ACL**(TUI) | 入站端口 `AgentClient`；TUI 用 `AgentEventMapper` 把领域事件转 Model |

> `AgentClient` trait + `ChatEvent / Command / Snapshot / Error` = **入站 Published Language**，**所有权属 Agent Runtime 核心域**（作为该关系的 **Supplier**，发布稳定语言；CLI / TUI / REPL 作为 **Customer** 消费）；独立成 SDK 契约 crate 仅为依赖倒置（clients 依赖契约而非核心实现）。
>
> **v0.1.0 CLI / TUI / REPL 是 `AgentClient` 的 Customer**；Server 作为潜在 Customer 属于 **Future**（见 [§9 未来演进的地图预留](#9-未来演进的地图预留)），v0.1.0 **NEVER** 冻结其 WSS 或其他传输协议的正式边——具体传输协议、握手与序列化留给 Server 化时的独立设计。

## 4. Runtime 依赖的支撑能力契约

下表描述 Runtime 作为消费者所依赖的契约，**NEVER** 暗示所有 trait 都归 Runtime 所有：供应 BC 对 Runtime 开放的 façade / OHS 归供应方所有；只有隔离 Runtime 策略与易变 detail 的出站 port 才归 Runtime 所有。

| 供应方 | 模式 | 契约与所有权 | 说明 |
|---|---|---|---|
| Context Management | C/S | Context-owned `ContextPort` + `SessionManagementPort` OHS | Runtime 请求“构建本轮 Context Window”；Composition 把同一 Session 管理实例注入 runtime 的 SessionSwitchCoordinator（resume 协调，#2025）与 Runtime（SDK / idle Session 命令）。Session list、resume、export、import、metadata update 与 delete 仅接受当前 `ProjectIdentity`（Git 以 common-dir、非 Git 以 canonical root 匹配）；resume 成功后 Runtime 将唯一活动 Session ID 切换为恢复目标，Context / Tool / Hook / Tool Result 统一消费该 ID；TUI 只消费 SDK 事件 |
| Workflow | C/S（Runtime 是 Customer，Workflow 是 Supplier） | Workflow-owned Graph tools façade：八个始终出现在 LLM Tool Schema 的 `workflow_create` / `workflow_list` / `workflow_query` / `workflow_update` / `workflow_update_node` / `workflow_replan` / `workflow_locate_trace` / `workflow_fetch_trace` | 六个 Graph tool 经 Runtime 通用 ToolOrchestration 路由，业务校验与状态迁移归 Workflow Kernel（MVP 无 revision/CAS）；Runtime 每轮按 Session 最新状态组织上下文，**NEVER** 每次 Model Invocation 向 Workflow 发专用查询、**NEVER** 解释节点语义、计算下一节点或推进 Graph；Workflow **NEVER** 调用 LLM、执行 Tool、创建 Run 或驱动 Run 生命周期，也**不是**反向约束 Run 上下文的查询端口；用户不直接操作 Workflow，语义操作只由 LLM 经 Tool 完成 |
| Provider | C/S + **ACL**(在 Provider 内) | Runtime-owned outbound `LlmInvokePort` | Provider adapter 吸收各家 LLM 差异，实现 Runtime 定义的统一调用语言与有序流。**v0.1.0 scope（#921 收缩）**：option resolver 领域迁移完成但未接生产链路——Runtime 尚未在 `build_window` 前调用 resolver；是否接线由 v0.2.0 #1142 决策 |
| Tool & Skill & Command | C/S | Tool-owned `ToolCatalogPort` + `ToolExecutionPort` OHS；Skill / Command 各自发布窄 façade | Tool 目录与函数调用分离；Tools 同时发布仅含元数据的 `SkillCatalogPort` 与调用时按 identity 加载单个正文的 `SkillLoadPort`。唯一稳定 `Skill` Tool 只经 ToolExecution 执行；Context 仅消费 Skill metadata directory，Runtime 只编排 `SkillRequest` 与 ToolExecution、不读取 Skill 文件。Skill slash route 与客户端补全由同一个版本化全量快照原子派生；普通 Command 只按 SnapshotQuery / ApplicationControl 确定性路由并保持稳定。#1294 后 Composition 一次构造 filesystem backing 并分发窄端口；MCP Ready 生命周期、动态同步与 revision 由 #1327 承接 |
| Policy | C/S | Policy-owned `PolicyPort` OHS | v0.1.0 只装配 `AllowAllPolicy`（安全审批、Deny / RequireApproval 为 **Future**，接口预留但不在 v0.1.0 验收范围）；控制流仍归 Runtime |
| Memory | C/S | Memory-owned `MemoryPort` OHS | 检索注入 + 反思写入（Reflection 产出 Memory Suggestion） |
| Task Management | C/S | Task-owned `TaskAccess` / `TaskPersist` OHS | Runtime / Tool 只持 Access；Context Management 只持 Persist；同一 backing 守护状态机与依赖图不变量 |
| Hook | C/S | Hook-owned `HookPort` OHS | Composition 从 committed ConfigSnapshot 唯一构造 Hook dispatcher；每个 Run 再从自己的 frozen `RunConfigSnapshot` 构造 run-scoped Dispatcher。Main 使用 Full capability；Sub 使用 Runtime-owned `BoundaryHookPort`，按 Hook-owned `HookPointMetadata.class` 只转发 Boundary point（含 Stop 与 SubRun 生命周期），过滤 Tool/Notification point |
| Application Version Control | C/S | Runtime-owned outbound `ApplicationVersionPort` | 该 seam 隔离 Runtime 的 Application Control policy 与版本模块的 source/cache/installer detail；CLI/TUI 不直接持有更新模块内部端口 |
| Audit | **Pub/Sub**（Runtime 是 Supplier） | Runtime-owned outbound `UsageSink`（MVP） | Runtime 非阻塞提交 Usage metadata；Audit adapter 独立持久化和查询，不影响 Runtime。**v0.1.0 范围：仅 Usage metadata 持久化与查询**；Cost / Pricing 聚合属 **Future** |

> 本表只登记消费方 outbound SPI 的**关系与所有权**，**NEVER** 充当其战术签名真相源：`LlmInvokePort`（以及 `ApplicationVersionPort`、`UsageSink` 等同类 Runtime-owned outbound port）的唯一签名以 [Runtime 端口与适配器](../02-modules/runtime/06-ports-and-adapters.md) 为真相源；供应方模块设计（如 [Provider 模块设计](../02-modules/provider/README.md)）只描述其 adapter 如何实现该消费方签名与内部 ACL，**NEVER** 被视为签名真相源、**NEVER** 另行复制或改写该签名。

> **SubAgent 不在此表**：SubAgent 的派生与执行是 Agent Runtime 的核心能力（子 Run 也是 Runtime 的执行实例），不是一条对外端口。

Interaction 同样不是第 16 个 BC：Runtime-owned `InteractionPort` 隔离 TUI / Server / parent-mediated request-reply detail。AskUser Tool 只返回 Tool-owned typed suspension，由 Runtime ACL 映射为 `InteractionRequest`、保存 continuation 并独占 `AwaitingUser` / resume 状态转换；Tool BC **NEVER** 再发布同义 `UserInteraction` port。

**Runtime IoC 终态**：Runtime 定义唯一 `RuntimeContextFactory` 及其消费的窄 factory/port contracts，Composition 注入实现；该 factory 的产物严格是 `RuntimeContext`。所有 Run 来源只提交 `RunCreationRequest`，由 Runtime-owned `RunFactory` 调用 factory，并按 `RunSpec` 的 `InteractionBindingMode`（Client / ParentMediated / Unavailable）、`HookBindingMode`（Full / BoundaryOnly）与静态 ReasoningLevel（只从配置 / 用户命令冻结，Provider clamp 独立，与 Workflow Graph 解耦）及父 capability ceiling 生成 `RunInstance`。ParentMediated 使用 child-scoped adapter 隔离 request ownership，NEVER 复用父 `InteractionPort` Arc；Sub 的 BoundaryOnly Hook capability 按 Hook metadata 转发 Stop 与生命周期 boundary，过滤 Tool/Notification point。Main/Sub 不是生产类型，Loop Engine 直接编排 `Run + RuntimeContext + RunExecutionState`。

`WorkspaceMode` 是 `RunSpec` 的装配策略，不形成 Runtime → Project 出站边。Composition 在 active-main-session-slot scope 中保留 Project wiring：Main agent 启动时只选择一次 production wiring，同一 Session 的全部 Main Run 复用；运行期 resume 在排他 gate 内替换完整 state。Sub 由 composition-provided AgentDispatch 对父 scope 执行 isolated derivation；Runtime **NEVER** 持有 Project 端口或 wiring。

Activity 不构成独立 BC，也不成为 Runtime 之外的对等领域实体。Runtime 作为 Activity 事实的 Supplier，通过 SDK Published Language 发布 `ActivityChanged` 增量和 `ActivitySnapshot` 快照；TUI 是 Customer，经 ACL 转为 TUI-owned Activity 事实镜像，再由 root reducer 维护。Activity 只描述执行观测，不拥有 Run 控制权、Session 持久化权、Audit Usage 所有权或用户交互 reply 权限。TUI 的 Activity Summary 是展示层派生视图，**NEVER** 作为新的 Runtime 状态源回流。
### 4.1 支撑 BC 之间的直接能力边

| 消费方 | 供应方 | 模式 | 端口 / 契约 | 说明 |
|---|---|---|---|---|
| Tool & Skill & Command | Project / Workspace | C/S + OHS | Project-owned `WorkspaceRead` / `WorkspaceControl` | Tool 按需直接消费窄能力；只读文件 Tool **MUST** 只获得 Read，Control **MUST** 只注入 Bash、EnterWorktree、ExitWorktree |
| Context Management | Project / Workspace | C/S + OHS | Project-owned `WorkspaceRead` / `WorkspacePersist` | Read 提供路径、分支等 Context Window 数据；Persist 专用于 Session 快照组装与恢复 |
| Memory | Project / Workspace | CF + PL | Project-owned `ProjectIdentity` | Composition 以 identity 选择项目级 Memory，并把同一 MemoryPort Arc 注入 Context / Runtime / MemoryTool；Memory **NEVER** 依赖 WorkspaceRead 或自行读取 cwd |

`WorkspaceRead` / `WorkspaceControl` / `WorkspacePersist` 是 Project 发布的稳定能力。Composition **MUST** 从同一个 composition-internal workspace scope 向 Context Management 与 Tool backing implementation 分发所需窄 view，保证 active Main session slot 跨多个 Run 复用同一实例、每个 Sub 使用各自隔离实例；该 scope 与 wiring **NEVER** 进入 Runtime、Tool 或 Context 类型。

## 5. 全局上游：Config → 所有 BC

| 供应方 | 消费方 | 模式 | 契约 |
|---|---|---|---|
| Config | 全部 BC | **CF + PL** | 各 BC 顺从消费只读 `ConfigSnapshot`（Published Language），**NEVER** 反向依赖，**NEVER** 绕过快照读裸配置。Composition 独占 `config-overrides` 的 Storage adapter 构造，并向 Config wiring 注入 Config-owned `NativeConfigStore`；其他 BC 不获得该 store 或 Storage Port。 |

Config 自己持有唯一 active `{ProjectConfigLocation, ConfigSnapshot}`。启动 / resume 的协调 ACL 把 Project-owned `ProjectIdentity` 映射成 Config-owned `ProjectConfigLocation` 后调用 Config participant；Config **NEVER** import Project PL，因此 `Config → Project` 的全局上游方向不会形成物理循环。每个 Main Run 在 shared session lease 下捕获一次 active snapshot；Provider / Tool / Hook / Policy / Reflection factory **NEVER** 回读进程级 current 配置。同步 `ConfigReader` 只是 Config-internal committed-state view，只能被 coordinator / gate-aware façade 持有；AgentClient application implementation 只消费 async `ConfigQuery` / `ConfigWriter`，非 Run query / subscribe 先取得 shared session-switch permit。TUI / CLI 只经 Runtime-owned AgentClient command 与 SDK event 投影配置，**NEVER** 直连 Config OHS、subscription 或 watch receiver。

## 6. 持久化：数据 BC → Storage

| 消费方（数据 BC） | 供应方（机制） | 模式 | 说明 |
|---|---|---|---|
| Context Management / Memory / Audit | Storage | C/S | Storage 通过相互独立的 `AtomicBlobPort` / `AtomicDatasetPort` OHS 与各自文件系统 adapter 提供原子写 / 损坏隔离**机制**，并通过 `SafeStorageRoot` / `SafePathSegment` 发布不含领域语义的 capability-root 路径安全 primitive，不拥有数据本体。Composition 为 Session 创建一个 `AtomicBlobPort` backing，并把其包装为同一 `SessionManagementPort` Arc 注入 Runtime 的 SessionSwitchCoordinator 与 Runtime；Context adapter 的 Session list 只调用 `list_primary(Session)`，不枚举物理目录或协议副文件。多 member dataset 以 durable Prepared journal 为逻辑提交点，提交后只 roll-forward；无法归入完整 generation 的事务证据返回 typed `CorruptTransaction`，不得伪装为空数据。**Session 落盘时内嵌 Task / Project 快照**（Context Management 经 `TaskPersist` / Project-owned `WorkspacePersist` 收集）；TaskStore 是纯内存聚合，**NEVER** 另建 Task → Storage 路径。恢复时 Runtime 的 SessionSwitchCoordinator 先取得同一排他 gate，再在 gate 内依次 prepare Project → Config → Memory → Task，执行无失败 commit 并发布 Session / active resources 后才释放（#2025 迁入 runtime）。Project 也不单独持久化同一份 Workspace Snapshot。Memory 独立持久化 project memory；Memory active+archive 与 legacy key migration 对 `AtomicDatasetPort` 的集成 deferred 至 [#896](https://github.com/rushsinging/aemeath/issues/896)。Audit 自有 `UsageAppendStorePort` 与 File adapter，后者仅调用 Storage path-safety primitive，不消费 Storage OHS 模拟 append。Tool Result 由 Runtime-owned materialization/`ToolResultBlobPort` 决定阈值与 reference，其 adapter 只把逻辑标识翻译为 Storage `AtomicBlobPort` key/bytes。 |

## 7. Shared Kernel（谨慎，尽量小）

| 共享内核 | 参与 BC | 风险控制 |
|---|---|---|
| `Message`（对话消息类型） | Agent Runtime / Context Management / Provider | 最小化，只放稳定核心类型 |
| `ReasoningLevel`（七档 canonical：`Off / Minimal / Low / Medium / High / Xhigh / Max`；`None` 为 Off 输入别名与 OpenAI wire alias，内部 canonical **NEVER** 为 `None`） | Agent Runtime / Context Management / Provider | 只共享稳定有序枚举；ReasoningLevel 只从配置 / 用户命令静态冻结，与 Workflow Graph 解耦；model capability clamp 与 wire 映射仍归各 BC 所有。Config `reasoning_graph` 含 user max 已退役（#921） |
| `Task` 类型 | 实为 **Task BC 的 Published Language**（非 SK），其他 BC 引用其发布类型 | 不变量由 Task BC 独占 |

领域标识 **NEVER** 使用“全域 ID”共享内核：每个 ID 仍由领域所有者定义语义；当同一 identity 必须跨 BC、进程内 SDK event 与持久化事实稳定关联时，所有者 **MUST** 通过 `packages/sdk` 发布唯一 UUIDv7 newtype，其他 BC 直接复用而不得重定义。`SessionId`（Context-owned）、`RunId` / `RunStepId` / `ModelInvocationId`（Runtime-owned）采用该发布机制；ToolCallId 同理。TaskId / BatchId 使用 Task-owned 单 Session 数字格式，WorkspaceId 使用 Project-owned deterministic opaque 格式。跨 BC **NEVER** 退化为无所有权的通用 `Id`。

## 8. 关键 ACL 位置（防腐重点）

1. **Provider 内部**：各家 LLM API → 统一领域调用与 `Message`（最重的 ACL）。
2. **TUI ACL**：SDK `ChatEvent::WorkingDirectoryChanged { workspace: WorkspaceContextView, .. }` 先转换为 TUI-owned `WorkspaceSnapshot`，再由 `AgentEventMapper` 生成 Intent；Model **NEVER** 持有 SDK / Project 类型。branch / worktree kind 经异步 Effect 回填。
3. **Session 快照组装与恢复**：Context Management 落盘时经 `TaskPersist` / `WorkspacePersist` 收快照；恢复时先取得排他 gate，再在同一 gate 内联合 prepare + 无失败 commit + 发布 Session / Project identity，最后释放——经窄端口，不共享内部结构。

## 9. 未来演进的地图预留

| 演进 | 版本 | 地图影响 |
|---|---|---|
| **Server 化** | v0.1.0 之后 | Server 作为入站适配器接 `AgentClient`；**核心域对传输层透明**（进程内直调 / WS 远程二选一，核心不改）。 |
| **单 main + 多 sub** | v0.2.0 | 由 Agent Runtime 的 SubAgent 能力承担（多个子 Run），**不属编排**，不新增 BC。无多-agent 图编排的长期计划。 |

## 10. 四条 Context Map 决策

1. **Audit = Pub/Sub 单向 Usage 事实**：Runtime 只做非阻塞 try_record，不等待 Audit IO；Audit MVP 只记录 Usage metadata，不影响 Runtime。Cost/Pricing 保留为 Future。
2. **Interaction 不成 BC**：ask_user / 权限审批 / pause-resume 是 Runtime 的用例族，经唯一 Runtime-owned `InteractionPort` + Policy-owned `PolicyPort` 协作，由不同触发源（tool suspension / policy / user）复用。
3. **Task 类型 = Task BC 的 Published Language**（非 Shared Kernel）：由 Task BC 独占不变量，其他 BC 引用其发布类型。
4. **Runtime 无 Project 端口**：`WorkspaceMode` 只驱动 Composition 的 scope 策略；Main 复用 active-main-session-slot 的同一 Project wiring，Sub 才从父 scope 派生 isolated run scope。Tool 与 Context Management 直接消费对应 wiring 发布的窄 view，**NEVER** 再叠加 Runtime 或 Tool Workspace façade。

## 11. 相关文档

- 产品与子域：[01-product-and-domain.md](01-product-and-domain.md)
- 统一语言：[02-ubiquitous-language.md](02-ubiquitous-language.md)
- 系统架构与六边形：[04-system-architecture.md](04-system-architecture.md)
- 依赖规则：[05-dependency-rules.md](05-dependency-rules.md)
- 代码组织规范：[06-code-organization.md](06-code-organization.md)
- Project Workspace 端口：[../02-modules/project/02-ports-and-adapters.md](../02-modules/project/02-ports-and-adapters.md)
- 迁移治理：[../03-engineering/03-migration-governance.md](../03-engineering/03-migration-governance.md)
- 目录总览：[../README.md](../README.md)

## 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-07-11 | 初稿：集成模式、入站 / 出站边、Shared Kernel、ACL、Future 预留 | #760 |
| 2026-07-11 | 清理 crate 路径引用改为纯目标态、文档引用链接化、新增修改历史 | #760 |
| 2026-07-11 | 术语改名：Agent Execution→Agent Runtime、AgentRun→Run、缩写 AE→Runtime | #760 |
| 2026-07-11 | Workflow 降为支撑域：移出核心框、并入 §4 出站端口表（Workflow Graph tools / `WorkflowRuntimeViewQuery`，后者已于 2026-10-07 移除）、删原“核心内部”节、Future 去多-agent 编排 | #760 |
| 2026-07-28 | #1438 将 Skill 边改为 metadata Catalog + call-time Load，唯一 Skill Tool 经 ToolExecution 执行；SkillRequest、route 与客户端补全使用同一版本化快照，Runtime 不读取 Skill 文件 | [#1438](https://github.com/rushsinging/aemeath/issues/1438) |
| 2026-07-12 | Tool BC 出站契约拆为 Catalog/Execution 双端口；Skill 与 Command 使用独立端口，MCP 定位为 Tool adapter | #787 |
| 2026-07-12 | 将 Run 限定为唯一 Agent 执行生命周期状态机，与各 BC 局部聚合状态机区分 | #743 / #787 |
| 2026-07-12 | 补齐 Audit/Tool Result → Storage 机制边，并明确 Project Snapshot 由 Session 组装而非重复落盘 | #793 |
| 2026-07-12 | 补充 Runtime Application Control → Application Version Control 出站边界 | #793 |
| 2026-07-12 | Policy 收缩为 AllowAll-only 实现；Hook 单端口；Audit MVP 收缩为非阻塞 UsageSink，并明确 Audit→Storage AppendLog 语义 | #790 |
| 2026-07-14 | 移除不可闭合的 Runtime → Project 端口，改由 Composition internal Run scope 保留隔离 wiring，并补齐 Tool / Context Management 直连 Project 与 TUI ACL 投影边 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-15 | 修复评审 #11-#13：入站 C/S 表改为 CLI/TUI 是 Customer、Runtime 是 Supplier；Server 移出 v0.1.0 present 表、只保留于 §9 Future；新增 §4 表后说明，消费方 outbound SPI（如 `LlmInvokePort`）签名真相源统一指向 Runtime 端口与适配器，供应方模块设计不再称签名真相 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-16 | §3 入站 C/S 表补齐 REPL 为 `AgentClient` 的 v0.1.0 Customer（与 CLI / TUI 并列，Server 仍只在 §9 Future），统一 Agent Runtime 是 AgentClient Supplier 的措辞 | [#972](https://github.com/rushsinging/aemeath/issues/972) |
| 2026-07-17 | #927 明确跨 BC identity 发布机制：语义所有权不变，`SessionId` / `RunId` / `RunStepId` / `ModelInvocationId` 经 SDK 发布唯一 UUIDv7 newtype，Audit 与 Context/Runtime 复用而不重复定义 | [#927](https://github.com/rushsinging/aemeath/issues/927) |
| 2026-07-17 | 持久化边对齐 AtomicDataset 现状：独立 OHS/adapter、Prepared commit point、roll-forward 与 typed corruption；Memory 集成 deferred 至 #896 | [#983](https://github.com/rushsinging/aemeath/issues/983) |
| 2026-07-17 | #921 收缩范围：Provider resolver 领域迁移完成但未接生产链路；Config `reasoning_graph` 与五节点固定 effort 轨退役；旧 Main ReasoningPort 轨由 Graph 重设计取代；Runtime/Context/TUI 尚未端到端消费 Provider resolver；Workflow Graph 目标接线见 01-workflow-design.md | [#921](https://github.com/rushsinging/aemeath/issues/921) |
| 2026-07-22 | #1393 Shared Kernel `ReasoningLevel` 扩展为七档 canonical（`Off / Minimal / Low / Medium / High / Xhigh / Max`）；`None` 明确为 Off 输入别名与 OpenAI wire alias，内部 canonical 保持 `Off` | [#1393](https://github.com/rushsinging/aemeath/issues/1393) |
| 2026-10-07 | Workflow 集成口径同步 workflow/01-workflow-design.md：五个 workflow Tool、Session 0..n Workflow、Runtime 按 Session 最新状态组织上下文；删除 `WorkflowRuntimeViewQuery` 与每次 Model Invocation 查询 / tool policy 转换的既定描述，改为普通 Tool 按 Active Node Role 复用 Tools BC capability Profile 收缩、Workflow Tool 始终可见；Workflow 不作为反向约束 Run 的查询端口 | workflow/01-workflow-design.md |
