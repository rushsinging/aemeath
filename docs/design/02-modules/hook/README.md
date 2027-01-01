# Hook（通用域）

> 层级：02-modules / hook（模块战术设计）
> 状态：Target（目标设计）｜Milestone：v0.1.0｜对应 Issue：#790（S2）
> Hook 拥有用户配置驱动的脚本匹配、执行与输出协议；Runtime 拥有触发时机和控制流解释。

## 1. 模块定位

Hook 为生命周期提供可插拔的扩展点。Policy 负责权限判断，Runtime 负责 Run 状态迁移。

```text
业务 BC / Runtime 到达 HookPoint
  → HookPort.dispatch(HookInvocation)
  → HookOutcome
  → 调用方解释 directive 并推进自己的聚合
```

本期采用一个类型化 HookPort。Boundary / Tool / Notification 是 HookPoint 元数据，不拆成多个端口；未来只有出现不同沙箱、一致性、并发或安全策略时才重新评估。`CancellationSignal` 是 Hook-owned 最小协作取消 PL（`is_cancelled` + `cancelled`），**NEVER** 在 HookPort 公开签名中暴露 Tokio `CancellationToken`；Runtime 仅在调用边界适配自己的 cancellation scope。

## 2. 单一端口与类型化输入

```rust
trait HookPort: Send + Sync {
    async fn dispatch(
        &self,
        invocation: HookInvocation,
        cancellation: &dyn CancellationSignal,
    ) -> HookOutcome;

    async fn dispatch_at(
        &self,
        invocation: HookInvocation,
        context: HookDispatchContext,
        cancellation: &dyn CancellationSignal,
    ) -> HookOutcome;
}

struct HookDispatchContext {
    cwd: PathBuf,
    subscription_execution_observer: Option<Arc<dyn HookSubscriptionExecutionObserver>>,
}

enum HookInvocation {
    PreToolUse(PreToolUseInput),
    PostToolUse(PostToolUseInput),
    PostToolUseFailure(PostToolUseFailureInput),
    UserPromptSubmit(UserPromptInput),
    Stop(StopInput),
    StopFailure(StopFailureInput),
    SessionStart(SessionInput),  // SessionInput { session_id }
    SessionEnd(SessionInput),
    PreCompact(PreCompactInput),
    PostCompact(PostCompactInput),
    PostToolBatch(PostToolBatchInput),
    SubRunStart(SubRunInput),
    SubRunStop(SubRunStopInput),
    TaskCreated(TaskInput),
    TaskCompleted(TaskInput),
    PermissionRequest(PermissionInput),
    PermissionDenied(PermissionInput),
    Notification(NotificationInput),
    InstructionsLoaded(InstructionsInput),
    ConfigChange(ConfigChangeInput),
    Elicitation(ElicitationInput),
    ElicitationResult(ElicitationResultInput),
    UserPromptExpansion(UserPromptExpansionInput),
    CwdChanged(CwdChangedInput),
    FileChanged(FileChangedInput),
    TeammateIdle(TeammateIdleInput),
}
```

使用 enum 绑定 HookPoint 与 payload，禁止 `point + 无约束 JSON` 形成非法组合。对外统一语言使用 `SubRun`；adapter 可兼容 Claude Code 的 `SubagentStart/Stop` 名称。`SubRunStop` 使用独立 `SubRunStopInput`，在启动参数之外携带 `result`、`run_steps` 与 `is_error`。

`dispatch_at` 是生产入口：Runtime 每次调用提供当前 workspace cwd，并可附带 typed subscription execution observer；Hook adapter 独占按 invocation 环境构造。`dispatch` 的默认上下文入口只服务不依赖 workspace 的 fake/contract，生产 Dispatcher **MUST** 覆写 `dispatch_at`，不得缓存旧 cwd。

## 3. HookPoint 元数据

```rust
struct HookPointMetadata {
    class: HookClass,
    can_block: bool,
    can_modify_input: bool,
    can_add_context: bool,
    failure_policy_configurable: bool,
}

enum HookClass {
    Boundary,
    Tool,
    Notification,
}
```

元数据由系统拥有，用户配置不直接声明 class。

| 类别 | 典型 HookPoint | 能力 |
|---|---|---|
| 前置闸口 | PreToolUse、UserPromptSubmit、PreCompact、PermissionRequest、Elicitation、UserPromptExpansion | 可 Block；按 point 元数据决定是否可改 input |
| Stop 闸口 | Stop | 只允许 Continue / Block；阻止 Finishing → Completed |
| 后置增强 | PostToolUse、PostToolUseFailure、PostCompact、PostToolBatch、ElicitationResult | 追加 context / 通知，不撤销已发生行为 |
| 生命周期 | SessionStart/End、SubRunStart/Stop、TaskCreated/Completed | 追加 context、清理或通知；生命周期归调用方 |
| 观察 | StopFailure、PermissionDenied、ConfigChange、CwdChanged、FileChanged、TeammateIdle | 只记录或通知 |

### HookPoint 能力矩阵

| HookPoint | Block | UpdatedInput | AdditionalContext |
|---|---:|---:|---:|
| PreToolUse | ✅ | ✅ Tool input | ✅ |
| UserPromptSubmit | ✅ | ✅ Prompt | ✅ |
| PreCompact | ✅ | ❌ | ✅ |
| PermissionRequest | ✅ | ✅ approval request | ✅ |
| Elicitation | ✅ | ✅ elicitation request | ✅ |
| UserPromptExpansion | ✅ | ✅ expanded prompt | ✅ |
| Stop | ✅ | ❌ | ❌ |
| SessionStart / SubRunStart | ❌ | ❌ | ✅ |
| PostToolUse / PostToolUseFailure / PostCompact / PostToolBatch / ElicitationResult | ❌ | ❌ | ✅ |
| SessionEnd / SubRunStop / TaskCreated / TaskCompleted / Notification / InstructionsLoaded | ❌ | ❌ | 由 point metadata 固定声明 |
| StopFailure / PermissionDenied / ConfigChange / CwdChanged / FileChanged / TeammateIdle | ❌ | ❌ | ❌ |

### 3.1 Published Language 与生产可达性

26 个 HookPoint 都是稳定 typed PL，且 Config 兼容层可解析同名事件；这只表示配置与协议可以稳定表达，**不等于生产触发、directive 消费或用户展示已经接线**。当前能力状态如下：

| HookPoint | Config / PL | 生产 emit | directive / context / input 消费 | message 消费 | 当前状态 |
|---|---:|---:|---|---|---|
| PreToolUse | ✅ | ✅ | Block、UpdatedInput、Context；updated input 重新经过 schema/Policy | 仅 Activity 生命周期 | 已接线 |
| Stop | ✅ | ✅，仅主运行 | Continue/Block、feedback、冻结的 Stop policy | Stop notice + feedback | 已接线 |
| SubRunStart / SubRunStop | ✅ | ✅，主运行以主会话 ID 发送 | 非阻塞 point，无控制流 directive | SystemMessage → Sub progress | 已接线 |
| PostToolUse / PostToolUseFailure / PostToolBatch | ✅ | ✅ | 当前 fire-and-forget，不消费 context | 仅 Activity 生命周期 | 部分接线 |
| TaskCreated / TaskCompleted / PermissionDenied / InstructionsLoaded | ✅ | ✅ | 当前 fire-and-forget | 仅 Activity 生命周期 | 部分接线 |
| StopFailure | ✅ | ✅，由 Stop 重试耗尽在 Hook BC 内 best-effort 触发 | 观察事件，不改变既定 Stop Block | 仅 Activity 生命周期 | 已接线观察 |
| PreCompact | ✅ | ✅，自动与手动压缩执行前触发 | Block 短路本次压缩（HookBlocked）；AdditionalContext 暂未消费 | 仅 Activity 生命周期 | 已接线（Block） |
| UserPromptSubmit / PostCompact / SessionEnd / Notification | ✅ | ❌ | ❌ | ❌ | Future，当前配置不会触发 |
| SessionStart | ✅ | ✅，startup（新会话与 `--resume`）与运行期 `/resume` 成功后各 emit 一次 | 生命周期点，directive 不消费（Block 无效） | ❌ | 已接线 emit；SessionEnd 仍为 Future |
| PermissionRequest | ✅ | ❌ | ❌ | ❌ | Future；授权决策流未产生该事件时不得伪造 |
| Elicitation / ElicitationResult / UserPromptExpansion / ConfigChange / CwdChanged / FileChanged / TeammateIdle | ✅ | ❌ | ❌ | ❌ | Future，等待对应生产触发能力 |

`failure_policy` 也是 Hook-owned PL 与 Dispatcher 行为，但当前兼容 `HookEntry` 仅发布 matcher/command/timeout，用户配置尚不能设置该字段；§4 的 failure policy 规则描述领域与 Dispatcher 契约，不构成当前 Config surface 支持声明。Future 接线时 **MUST** 在触发层、Runtime 消费层、SDK/TUI 消费层逐层补测试，**NEVER** 以 PL 变体或 Config 可解析冒充生产可达。

Hook adapter 必须依据该矩阵校验 HookDirective：

- can_block=false 收到 Block → 协议错误，进入 ExecutionFailed；
- can_modify_input=false 收到 UpdatedInput → 协议错误；
- can_add_context=false 收到 Context → 协议错误；
- Stop 收到任何 ContinueWith* → 协议错误；
- updated input 返回调用方后必须重新执行 schema/Policy 校验。

## 4. 用户配置

```rust
struct HookSubscription {
    point: HookPoint,
    matcher: HookMatcher,
    command: HookCommand,
    timeout: Duration,
    failure_policy: Option<HookFailurePolicy>,
    order: i32,
    enabled: bool,
}

enum HookFailurePolicy {
    Continue,
    Block,
}
```

- `HookSubscription` 是 Hook BC 的稳定领域语言；当前 Config adapter 从 `HookEntry` 映射 point、matcher、command、timeout 与声明顺序，`enabled` 固定为 true；
- 配置按 `order` 与声明顺序稳定执行；
- `failure_policy` 的领域/Dispatcher 契约已实现，但当前用户 `HookEntry` 尚未发布该字段；
- 只有 metadata 允许时才能配置 failure_policy=Block；
- 普通 Hook 未配置时默认 Continue；
- Stop Hook 执行失败的系统语义固定为 Block；用户不能改成 Continue；
- 后置、观察及已结束生命周期事件不允许配置 Block；
- 非法组合在 Config 校验阶段拒绝，而非运行时静默忽略。

### 4.1 跨层合并语义

hook 事件列表按配置层合并（默认值 → 全局 `~/.agents/aemeath.json` → 项目 `.agents/aemeath.json` → 环境/CLI）：

- **默认叠加**：同名事件把下层 entries 放前、上层 entries 追加在后。项目层不再整体吞掉全局 hook（例如全局 `Stop` 上的终端会话映射与项目 `Stop` 门禁可同时生效）。
- **显式覆盖**：上层在 `hooks.replace_events` 列出的事件改为整体替换下层列表；未列出的事件仍叠加。
- `replace_events` 多层声明取并集；`env_passthrough` 保持「非空覆盖、空继承」，`max_attempts` / `max_stop_hook_blocks` 保持「上层优先、未设置继承」。
- 事件名使用 PascalCase（`Stop`、`PreToolUse`、`SessionStart` …），与 `HookEvent` 的 serde 表示一致。

```json
{
  "hooks": {
    "replace_events": ["Stop"],
    "Stop": [
      { "matcher": "", "command": "./.agents/hooks/check-agent-stop.sh", "timeout": 300 }
    ]
  }
}
```

## 5. 执行协议与 Outcome

```rust
struct HookOutcome {
    executions: Vec<HookExecution>,
    directive: HookDirective,
    messages: Vec<HookDisplayMessage>,
    block_detail: Option<HookBlockDetail>,
}

enum HookExecutionStatus {
    Success,
    Blocked,
    Cancelled,
    ExecutionFailed { error: String },
}

enum HookReason {
    ExitCode { code: i32, stderr: String },
    JsonBlock { reason: String },
    JsonContinueFalse { stop_reason: Option<String> },
    StopHookExecutionFailed { error: String },
    PolicyBlock { error: String },
}

enum HookDisplayMessageKind {
    AdditionalContext,
    SystemMessage,
}

struct HookDisplayMessage {
    point: HookPoint,
    source: String,
    execution_ordinal: u32,
    attempt: u8,
    kind: HookDisplayMessageKind,
    text: String,
}

struct HookBlockDetail {
    command: String,
    execution_ordinal: u32,
    execution: HookExecution,
}

enum HookDirective {
    Continue,
    Block { reason: HookReason },
    ContinueWithContext { context: String },
    ContinueWithUpdatedInput { input: JsonValue },
    ContinueWithContextAndInput { context: String, input: JsonValue },
}

struct HookExecution {
    status: HookExecutionStatus,
    attempts: u8,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration: Duration,
}
```

`HookOutcome.directive` 是调用方控制流真相；`messages` 按每条 subscription 的成功 execution 保留 `additionalContext` / `systemMessage` 的来源、序号和 attempt；`block_detail` 只在最终 Block 时标识实际阻断 command 与 execution。Runtime 必须通过 typed ACL 搬运这些字段，具体触发点是否消费 directive/message 以 §3.1 的生产状态矩阵为准。

协议：

| 结果 | 语义 |
|---|---|
| exit 0 + 合法 JSON/空输出 | 成功，解析 directive |
| JSON `decision: block` / `continue: false` | 主动 Block（exit 0 时仍可通过 JSON 声明） |
| 任意非零退出码（exit 1/2/...） | 主动 Block |
| spawn / wait / IO / timeout | ExecutionFailed |
| exit 0 + 非法 JSON | ExecutionFailed |
| non-Unix 平台能力缺失 | `ProcessFailureKind::Unsupported → ExecutionFault::Unsupported → HookExecutionStatus::ExecutionFailed`，单次终止且不重试 |

`classify_directive(point, exit_code, stdout, stderr)` 返回 typed `Result<HookDirective, ClassifyError>`；`ClassifyError` 区分 `InvalidJson`、`MissingExitCode` 与携带 `ProtocolViolation` 的能力矩阵违规。业务 Block 通过 `HookReason` 表达，协议/执行失败通过 `HookExecutionStatus::ExecutionFailed` 表达，二者 **NEVER** 压成同一字符串分支。

> **设计决策**：任意非零退出码 = Block，而非要求用户用 exit 2 表示 block。原因：
> 1. **Unix 惯例**：非零退出码 = 失败/阻止，用户写 hook 脚本时自然用 `exit 1` 表示拒绝
> 2. **不增加认知负担**：要求用户记住"exit 2 才是 block"不合理——大多数 hook 脚本用 `exit 1`
> 3. **exit 0 + JSON `decision: block`** 是结构化声明 block 的方式（需要传递 reason 时使用）
>
> 主动 Block 是业务结果，不执行重试；ExecutionFailed 才进入重试。

## 6. 单 Hook 执行重试

```text
hooks.max_attempts = 3
hooks.max_stop_hook_blocks = 15
```

主运行从已提交的 `ConfigSnapshot` 冻结 `HookExecutionPolicy` 和 `StopHookPolicy`。运行期间不重新读取 live Config，两个限制也不进入用户 `HookSubscription`。子运行无用户订阅，无法触发 Stop 阻断或重试。

- 最大尝试次数为 3（含第一次）；
- 重试执行故障，不重试业务 Block；
- timeout 重试前必须终止并回收旧子进程，禁止孤儿命令继续产生副作用；
- 每次尝试的明细进入 HookExecution 或结构化诊断；
- max_attempts 的静态默认值由 ConfigSnapshot 提供，Hook BC 应用。

重试耗尽：

| HookPoint | failure_policy | 最终 directive |
|---|---|---|
| 普通 Hook | 未配置 | Continue，并保留 ExecutionFailed 明细 |
| 普通 Hook | Block | Block（配置生效） |
| Stop | — | Block(StopHookExecutionFailed) |

`StopFailure` 是独立观察 HookPoint：Stop subscription 在 3 次执行重试耗尽后，Hook BC 先合成 `Block(StopHookExecutionFailed)` 返回 Runtime，再尽力派发一次 StopFailure 通知。Runtime **MUST** 在收到 Block 后推进自己的状态迁移（Finishing → PreparingContext）；StopFailure 是 best-effort 观察，Runtime **NEVER** 因 StopFailure 结果改变已决定的 Block 语义。StopFailure 的结果不递归触发新的 StopFailure。

## 7. 与 Run Loop Engine 的边界

Stop Hook 是 Hook 与 Run 状态机的关键协作点，完整语义见 [01-run-loop-integration.md](01-run-loop-integration.md)。

简化规则：

- Hook BC 执行 Stop subscription、内部重试并返回 directive；
- Runtime 在 Finishing 触发 Stop；
- Continue → Completed；
- Block → feedback 注入同一 Run，回到 PreparingContext；
- Runtime 维护每个 Run 的 stop_block_count；
- 超过当前 Run 冻结的 Stop block 上限 → `RunFailed { error }`，错误文本保留实际阻断次数。

## 8. 安全与资源

- Hook command 是用户配置 shell，必须明确 workspace_root 和环境变量白名单；
- stdin 使用结构化 JSON；**stdin 为空时使用 `/dev/null`，不创建空管道**（脚本内后台 job 继承管道读端会阻塞其自身读 stdin 的路径）；
- stdout/stderr 分别有内存字节上限；达到上限后继续 drain 管道以避免反压死锁，超限部分不进入模型窗口；Storage spill 由独立后续能力承接；
- timeout/cancel/IO 故障使用同一完整 deadline 与回收路径；
- Unix 下每次执行创建独立 session（直接 child 的 `PID = PGID = SID`，无父控制终端），回收协议固定为进程组 `TERM → grace → KILL`，返回前必须 `wait` 直接子进程；`wait` 返回后必须探测进程组残留并回收——脚本内 `&` 后台 job 若未退出会持续持有 stdout/stderr 管道写端（阻塞 drain EOF、推迟完成）并最终成为孤儿，正常返回路径**NEVER** 跳过进程组残留回收；
- Windows/non-Unix 当前**不支持 Hook command execution**：ProcessDriver 必须在启动命令前返回 typed `Unsupported`，Dispatcher 将其发布为单次 `ExecutionFailed` 且不重试；**NEVER** 用仅杀直接 child 的降级执行伪造受管回收；
- Windows CI 只证明 non-Unix unsupported 分支持续可编译且 typed 契约可执行，**NEVER** 将该结果描述为 Windows Hook command support；
- Hook 输出的 updated input 必须由调用方重新执行 schema/Policy 校验；
- Hook BC 不决定 updated input 是否进入 Tool 或 Context Window。

## 9. 不变量

- **MUST** 一个 HookPort、一套匹配/执行/协议语义。
- **MUST** 区分主动 Block 与 ExecutionFailed。
- **MUST** Stop 执行失败重试耗尽后返回 Block。
- **MUST** 普通 Hook 失败默认 Continue。
- **MUST** Runtime 拥有触发时机和状态迁移。
- **MUST NOT** Hook 创建第二个 Run 状态机。

## 10. 多 Subscription 聚合规则

同一 HookPoint 可能有多个 subscription。聚合规则：

| 维度 | 规则 |
|---|---|
| **执行顺序** | 按 `order` + 声明顺序串行执行；前一个的 `UpdatedInput` 作为下一个的输入 |
| **Block 短路** | 任一 subscription 返回 Block → 立即停止后续 subscription，整体 directive = Block |
| **Context 合并** | 多个 `ContinueWithContext` 的 context 字符串按顺序拼接 |
| **UpdatedInput 串联** | subscription B 的 input = subscription A 的 UpdatedInput；无 UpdatedInput 时保持原值 |
| **失败组合** | 普通 subscription ExecutionFailed 不阻塞后续（默认 Continue）；Stop subscription ExecutionFailed → Block |

## 11. 环境变量与安全

- **env_clear**：Hook 子进程 **MUST** 清空父进程环境，只接收 Hook adapter 构造的环境；
- **基础白名单**：只从父进程复制 `PATH` / `HOME` / `SHELL` / `LANG` / `LC_ALL` / `TERM`，缺失项不注入；
- **按次变量**：`AEMEATH_PROJECT_DIR` / `CLAUDE_PROJECT_DIR`、`AEMEATH_HOOK_EVENT`、`AEMEATH_SESSION_ID`（dispatch context 携带时的当前 Main Session id）与已发布 payload 兼容变量 **MUST** 根据当前 invocation 重新生成；
- **可配置透传**：`hooks.env_passthrough`（glob 模式列表，默认空）命中 `*` 通配模式的父环境变量透传给 hook 子进程（如 `CMUX_*`）；`AEMEATH_*` 前缀变量与基础白名单项 **NEVER** 经透传进入（按次注入恒为权威值）；配置合并为 overlay 非空整体覆盖、空则继承低层；
- **NEVER 泄漏密钥**：aemeath 自身 **NEVER** 主动向 Hook 子进程 env 注入 API key、token、secret；透传白名单由用户显式配置，hook 命令亦为用户配置，二者信任级一致；
- **stdin**：结构化 JSON（含 HookPoint、input payload、session metadata），**NEVER** 包含 ConfigSnapshot 原文。payload 为 tagged enum 形态（如 `{"SessionStart":{…}}`），并在顶层双写扁平字段 `hook_event_name`（事件名，恒有）与 `session_id`（dispatch context 携带时有）——扁平解析器（cmux / Claude Code 生态）与 tagged 脚本同时可读，双写收敛在 Hook adapter 序列化单点。
- **MUST NOT** 让用户配置非法 HookPoint 能力组合。
- **MUST NOT** timeout 后遗留未回收子进程。

## 12. Target 物理目录

Hook 采用 Hexagonal + Clean 组织（`domain + ports + adapters`）。单一 Hook dispatch 能力的稳定 Published Language、能力矩阵和 directive 分类语义收在 `domain/`；`HookPort` 位于 `ports.rs`，只依赖 domain；进程执行（spawn/wait/timeout/kill）与兼容旧协议的 wire 映射是技术 detail，终止在 `adapters/`：

```text
src/
├── lib.rs                 # 窄 façade：稳定 PL + HookPort
├── domain.rs              # 领域 Published Language 与纯策略入口
├── domain/
│   ├── invocation.rs       #   HookInvocation 枚举 + 各 point typed payload
│   ├── outcome.rs          #   HookOutcome / HookDirective / HookExecution
│   ├── metadata.rs         #   HookPointMetadata / HookClass / 能力矩阵
│   ├── protocol.rs         #   exit/stdout → directive 的纯分类规则
│   └── subscription.rs     #   HookSubscription / matcher / failure policy
├── ports.rs               # HookPort、HookDispatchContext、observer 与 CancellationSignal
├── adapters.rs            # 技术实现入口
└── adapters/
    ├── config.rs           # HooksConfig/ConfigSnapshot → HookSubscription/Dispatcher
    ├── dispatcher.rs       # 匹配、重试、聚合与 StopFailure 编排
    ├── dispatcher/
    │   ├── executor.rs     # 单次执行端口、ProcessDriver adapter 与 typed fault
    │   └── helpers.rs      # 聚合与执行记录辅助
    ├── environment.rs      # 固定基础环境白名单捕获
    └── process.rs          # env_clear、受管进程组、有界并发 IO、TERM/KILL/wait
```

`domain/` 承载 Hook 对外稳定语言、能力矩阵和无 I/O 的协议分类规则；这些类型被 `HookPort` 签名直接使用，因而 **NEVER** 放入 adapters 形成 `ports → adapters` 反向依赖。`adapters/` 承载子进程 spawn、timeout/cancel、kill+wait、固定环境白名单、按 invocation 兼容变量、输出截断和外部 wire 映射；技术类型与具体 runner **NEVER** 成为最终 façade 的稳定 Published Language。单文件即可讲清时 **MUST** 保持为 `.rs` 文件而非空壳目录。

## 13. 相关文档

- Run Loop 集成：[01-run-loop-integration.md](01-run-loop-integration.md)
- Runtime 状态机：[../runtime/03-loop-and-state-machine.md](../runtime/03-loop-and-state-machine.md)
- Policy：[../policy/README.md](../policy/README.md)
- BC 责任章程：[../../01-system/01-product-and-domain.md](../../01-system/01-product-and-domain.md)
- Migration：[../../03-engineering/03-migration-governance.md](../../03-engineering/03-migration-governance.md)

## 修改历史

| 日期 | 变更 | 关联 |
|---|---|---|
| 2026-12-14 | 主运行独占用户 Hook，子运行无执行能力。主运行发送子运行开始与结束通知。 | 终端会话恢复 |
| 2026-08-08 | 对齐当前实现：补全 `dispatch_at`/observer/Outcome Published Language，区分 26-point PL 与 production reachability，明确 frozen policies、non-Unix Unsupported 及 Future Config/触发边界；Sub Run Stop 改由 Boundary metadata 决定 | Hook 实现与 Design 对齐 |
| 2026-08-09 | SessionStart 生产接线（startup 新会话/`--resume` 与运行期 `/resume` 成功后 emit）；`SessionInput` 增加 `session_id`；dispatch context 携带 session id 并注入 `AEMEATH_SESSION_ID` 环境变量，外部集成（终端会话恢复）据此捕获会话 | cmux 会话恢复适配 |
| 2026-08-09 | 新增 `hooks.env_passthrough` 可配置透传白名单（glob 模式，默认空保持基础白名单模型）：命中模式的父环境变量透传给 hook 子进程；`AEMEATH_*` 前缀永不透传（按次权威注入）；§11 环境变量与安全条款同步改写 | 终端集成上下文透传 |
| 2026-09-25 | stdin payload 顶层双写 `hook_event_name` / `session_id`（tagged 结构不变）：cmux 等 Claude 生态扁平解析器免适配提取会话标识 | cmux 上游注册适配 |
| 2026-12-14 | hook 事件列表跨层合并改为默认叠加（全局在前、项目在后），新增 `hooks.replace_events` 显式覆盖逃生门：修复项目配置整体替换全局同名事件导致全局 Stop hook（终端会话映射）在项目内静默失效 | cmux 恢复会话失效 |
| 2026-07-12 | 初稿：单 HookPort、类型化协议、失败策略与 3 次执行重试 | #790 |
| 2026-07-16 | 冻结 Hook Target 物理目录：扁平核心 + `protocol/`（类型化协议）与 `executor/`（进程执行）技术目录；明确不建 `capabilities/`（单一 dispatch 能力无独立业务切片） | [#972](https://github.com/rushsinging/aemeath/issues/972) / [#991](https://github.com/rushsinging/aemeath/issues/991) |
| 2026-07-18 | 修正 Target 层级方向：HookPort 使用的稳定 PL 归 `domain`，进程与兼容 wire detail 归 `adapters`，避免 `ports → adapters` 反向依赖 | [#987](https://github.com/rushsinging/aemeath/issues/987) |
| 2026-07-18 | 落地 Unix 受管 ProcessDriver：独立进程组、完整 deadline、有界并发 IO 与 `TERM → KILL → wait` 回收；retry 仍由后续 Dispatcher 能力承接 | Hook 受管进程交付 |
