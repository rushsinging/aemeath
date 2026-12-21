# SystemOne · 决策评分服务

> 层级：02-modules / systemone（模块战术设计）
> 状态：Target（目标设计）｜Milestone：v0.2.0
> 本文定义 SystemOne BC 的领域模型、端口、引擎接入、校准子系统与各消费场景的接入设计。选型与实测依据见 `eval/system-one/REPORT.md`（System One 决策模型同场对比效果报告）。

## 1. 背景与定位

System One 决策模型是一类**非生成式**评分服务：对「状态 × 候选集」一次前向（或少量前向）直接输出校准概率分布，延迟远低于生成式 LLM。Scoring BC 把它作为 aemeath 内部决策点（记忆重排、Skill 匹配、权限预筛等）的可选增强能力接入：

- **可选增强，NEVER 阻断主循环**：System One 未安装、加载失败、推理超时、开关关闭时，消费点回退到原有词法/启发式路径；初始化失败必须明确报错并禁用 System One，NEVER 静默切换到另一评分后端。
- **生产路径为本机 scoring daemon**：kev 0.8B 的 Q8_0 GGUF + 外置 PointerHead 由**单一** `aemeath systemone serve` 常驻加载；各会话经 HTTP 调用（#2096：UDS 已退役，HTTP 替代；`scoring.http_listen` / `http_endpoint`），多进程共享一份权重（见 [04-scoring-daemon.md](04-scoring-daemon.md)）。进程内 embedded **已退役**，不再是生产或测试默认路径。
- **外部 HTTP（Jev）不是生产 fallback**：`jev_http` 仅保留为测试 / 离线对分；daemon 不可用时 fail-open，NEVER 回退 HTTP。
- **模型按需手动安装**：启动会话 `aemeath` NEVER 主动下载模型；缺失时提示执行 `aemeath systemone download`。模型安装、校验和缓存由独立命令负责；daemon 启动失败同样引导 download，NEVER 自动下载。
- **协议无锁定**：`ScoringPort` 不暴露引擎或传输细节（无 URL / sock 路径概念泄漏到消费点）；客户端 daemon adapter 与 HTTP adapter（测试）都只是换一个 `ScoringPort` 实现。

## 2. 领域模型

### 2.1 三题型（Published Language）

```rust
/// 评分问题：三题型，语义与 Jev /v1/systemone 线格式一一对应。
enum ScoringQuestion {
    /// 是非判定：命题为真的概率。
    Noul {
        instructions: String,
        /// 可选 true/false 语义描述（完整句子，NEVER 用短标签——
        /// 实测证据：短标签会使评分头输出退化）。
        criteria: Option<NoulCriteria>,
    },
    /// 选项抉择：候选 key → 完整描述句。
    Choice {
        instructions: String,
        criteria: Vec<(String, String)>,   // 2..=255 项，有序
    },
    /// 有序分档：等级描述升序排列。
    Score {
        instructions: String,
        levels: Vec<String>,               // ≥2 级，有序
    },
}

enum ScoringAnswer {
    Noul { p_true: f64 },
    Choice { choice: String, probabilities: Vec<(String, f64)>, confidence: f64 },
    Score  { score: f64, probabilities: Vec<f64>, confidence: f64 },
}
```

- `ScoringState`：prose 文本（或结构化渲染为 prose）；**NEVER 传 JSON 原文**（评分头按散文训练）。
- 一次请求可携带多题（`Vec<ScoringQuestion>`），利用引擎的 state 前缀缓存摊销延迟。
- rank 场景（记忆重排、Skill 匹配）**统一以 Choice 降级实现**：候选作 criteria，取 probabilities 排序——实测验证该路径质量无损；原生 rank 端点不作为依赖。

### 2.2 校准级别

```rust
enum CalibrationLevel {
    Raw,          // 引擎原始输出
    Temperature,  // 出厂/在线拟合的全局温度缩放
    Head,         // 闭式头（后置，见 §7 吸收项）
}
```

每个 `ScoringAnswer` 携带实际使用的 `CalibrationLevel` 与引擎 revision，供审计与降级判定。

## 3. 端口与分层

```
domain/
  published_language.rs   — ScoringQuestion / ScoringAnswer / ScoringState / CalibrationLevel
  pointer_head.rs         — hidden states → q/k 投影 → 校准 logits（纯领域数学）
ports.rs                  — ScoringPort / CalibrationPort / ModelAssetPort
adapters/
  local_client.rs         — 会话侧 ScoringPort：local daemon HTTP 客户端（生产路径，#2096）
  bailian_client.rs       — 会话侧 ScoringPort：bailian 云端 HTTPS 客户端（#2095）
  daemon_http_serve.rs    — daemon HTTP accept loop：POST /systemone + GET /healthz
  daemon_serve.rs         — `aemeath systemone serve`：单实例锁 + listener + 串行 worker
  llama_worker.rs         — llama.cpp context 的单线程生命周期与逐 token hidden 读取（仅 serve 路径）
  model_assets.rs         — manifest、下载、sha256 校验、原子安装与本地解析
  jev_http.rs             — Jev HTTP adapter（仅测试 / 离线对分 / 回归基准）
  null.rs                 — NullScoringAdapter（开关关闭或初始化失败时的零成本实现）
  calibration_store.rs    — observe 落盘与校准 artifact 读写
  # embedded.rs           — 已退役（#1935）；NEVER 再作为生产或默认测试装配
```

```rust
trait ScoringPort {
    /// 批量评分；服务不可用返回 ScoringUnavailable（消费点据此回退）。
    async fn answer(&self, state: &ScoringState, questions: &[ScoringQuestion])
        -> Result<Vec<ScoringAnswer>, ScoringUnavailable>;
}

trait CalibrationPort {
    /// 落盘一条「评分 + 后续观测标签」，供离线/在线校准拟合。
    async fn observe(&self, record: CalibrationObservation);
    /// 当前生效的校准 artifact（温度向量等）；无则 Raw。
    fn current(&self) -> CalibrationLevel;
}
```

- `ScoringPort` 抽象**不暴露传输或引擎细节**（无 URL / header / sock 路径概念泄漏到消费点）：daemon 客户端、测试用 HTTP、mock 都只是换一个 adapter。
- 消费方（memory / skills / policy）只依赖 `ScoringPort`，NEVER 直接感知引擎型号或 daemon 生命周期。

## 4. 引擎接入与模型生命周期

### 4.1 生产路径：本机 scoring daemon

> 详细契约见 [04-scoring-daemon.md](04-scoring-daemon.md)（#1935）。此处只保留与引擎/模型相关的摘要。

- **进程模型**：`aemeath systemone serve` 常驻加载 1 份权重；会话进程经 HTTP 调用 `LocalSystemOneClient`（实现 `ScoringPort`）。
- **首批平台**：macOS arm64；其他平台未实现时明确报告不可用并禁用 System One，NEVER 自动回退 HTTP，NEVER 回退进程内 embedded。
- **模型形态**：Qwen3.5-0.8B + kev LoRA 合并后的 **Q8_0 GGUF（约 775–812MB）**，加外置 PointerHead 权重。Q4_K_M 在 79-case 对分仅 94.9% argmax 一致，NEVER 用于生产评分。
- **推理机制**（daemon 进程内）：对 kev 编码协议产生的逐题 causal row 做 llama.cpp embedding 前向，读取逐 token normed hidden states；在 `<|fim_suffix|>` 的 decide 位置与每个 `<|box_end|>` option 位置取 hidden，执行 `q(h_decide)`、`k(h_option)`、点积、温度缩放与 softmax。
- **Rust 接入**：优先使用 `llama-cpp-2` safe binding；若 safe 层未暴露逐 token hidden，仅对 `llama_get_embeddings_ith` 等必要 API 使用 `llama-cpp-sys-2` 薄封装，unsafe MUST 局限在 serve 侧 adapter 内。
- **生命周期**：llama model/context 与 PointerHead 固定驻留 daemon 内专用 worker thread（单 worker 串行）；会话侧异步 `ScoringPort` 只做 HTTP RPC，NEVER 在会话进程持有 C/C++ context。
- **退役进程内 embedded**：会话 composition **NEVER** 再装配进程内引擎；测试用 mock 或真 daemon。原 embedded 路径仅作为代码迁移源，合并进 serve 后删除生产出口。
- **已知上游缺陷规避**：llama.cpp（ggml-metal-device.m，residency sets 释放断言）在 device 释放期可能 SIGABRT；engine init 期设置 `GGML_METAL_NO_RESIDENCY=1` 关闭该特性（用户显式配置时不覆盖），上游修复后移除。

### 4.2 模型安装与缓存

启动**会话** `aemeath` 时 **NEVER 主动下载模型**，也 **NEVER** 在会话进程内加载 GGUF。仅当总闸与任一评分场景开关开启时：

- sock 可达且 daemon 健康：经客户端评分。
- sock 不可达：惰性尝试 spawn `aemeath systemone serve`（单实例锁）；仍失败 → `ScoringUnavailable`，**首次**提示用户，之后静默降级。
- 模型缺失（serve 启动失败或客户端收到 unavailable）：显示引导「执行 `aemeath systemone download` 安装」，主循环继续无评分原路径。
- 校验或加载失败（daemon 侧）：明确报告、评分不可用，NEVER 下载，NEVER 回退 HTTP / 进程内 embedded。
- 所有评分场景开关关闭或 `scoring.enabled=false`：不检查、不 spawn、不下载、不加载模型（零成本）。

手动安装命令：

```text
aemeath systemone download
```

命令从固定 manifest 下载 Q8_0 GGUF、PointerHead 与 tokenizer 资产到同目录临时文件，逐项校验长度、SHA-256、revision、hidden size（1024）、pointer dimension（256）、temperature 和支持平台，全部成功后原子 rename 到：

```text
~/.agents/models/systemone/<revision>/
  manifest.json
  model.gguf
  pointer_head.safetensors
  tokenizer/
```

有效缓存命中时命令幂等返回，不重复下载；失败时 NEVER 留下可被运行时识别为有效安装的半成品目录，也 NEVER 覆盖已有有效版本。发行 manifest 未落地（仓库无经确认的 URL / SHA-256 元数据）时命令 typed 失败并以非零退出码告知，NEVER 内置占位 URL 假数据。

### 4.2.1 数值回归门禁（批次 2 落地）

- fixture 真相源：`eval/system-one/fixtures/parity_q8/`（79 case：row token ids + torch fp32 golden hidden + Python PointerHead softmax 概率 + head 权重裸二进制），由 `harness/export_parity_fixture.py` 零网络导出，随 git 提交。
- 纯数学门禁（任何环境可跑）：`systemone` crate `tests/fixture_parity.rs`——Rust PointerHead 对拍 fixture golden 概率，79/79 argmax 恒等、max|Δp| ≤1e-4。
- 真机门禁（`--ignored` 显式运行、模型缺失时 skip 且 NEVER 自动下载）：`adapters/embedded_parity_tests.rs`——fixture token ids → llama.cpp Q8_0 前向 → Rust PointerHead → argmax 对拍 golden，实测 79/79 命中、max|Δp|=0.0136（位于 crate 内是因需 `pub(crate)` worker 接口）。

### 4.3 HTTP adapter 退役边界

`jev_http` 从生产 composition 路径退出，不再有用户后端切换，也**不作为** daemon 失败后的 fallback。它 MAY 保留在测试和 eval 构建中，用于：

- MLX golden 数值对分；
- Jev 线格式兼容性测试；
- 与 daemon 路径的离线回归基准（显式启用 `http-adapter` feature）。

生产配置中的 `AEMEATH_SCORING_URL`、`AEMEATH_SCORING_MODEL`、`AEMEATH_SCORING_TIMEOUT_MS` 随 HTTP 退役进入兼容清理；具体移除节奏遵循配置弃用门禁，NEVER 留下看似生效但实际无消费点的死配置。daemon 使用独立的 `scoring.socket_path` / timeout 配置，**NEVER** 复用上述已退役键名充当生产开关。

### 4.3.1 bailian 云端驱动（backend 分流，#2095）

退役边界针对的是旧 **Jev 线格式** HTTP adapter；现行 `scoring.backend` 驱动分流与此无关：

- `scoring.backend = "local"`（默认）：现状 UDS daemon 路径（§4.1），消费 `scoring.socket_path` / `connect_timeout_secs`。
- `scoring.backend = "bailian"`：百炼决策模型（TypeSafe System One 协议）HTTPS 直连，`BailianSystemOneClient` 实现 `ScoringPort`：
  - 端点 = `scoring.bailian.full_url`（优先）或 `scoring.bailian.base_url + "/systemone"`；Bearer 鉴权凭证为 `scoring.bailian.api_key`，与 `models.providers` **独立，NEVER 混用**；
  - `domain/systemone_http_wire.rs` 按请求顺序生成和还原 q0..qN，返回 `Raw` 评分。普通评分对缺失候选或档位补 0。Task 通过 `ScoringState::require_complete_distribution` 要求在校准前验证完整分布，缺项、额外选项、概率和错误或决策与分布矛盾时拒绝响应。此设置仅在本地生效，线上 state 仍为纯文本。
  - 装配（`assemble_bailian_ports`）**NEVER** 读发行 manifest、**NEVER** 拉起 systemone daemon；审计 `engine_revision` 取 `bailian/{model}`（单一真相源）；
  - 配置缺失/非法（缺 api_key 或端点）fail-open：不装配端口 + 单条中文提醒（`BailianConfigInvalid`），主聊天 NEVER 阻断；传输/协议错误映射 `ScoringUnavailable`，消费点按 §4.4 统一降级；
  - 复用 `scoring.infer_timeout_secs` 作单请求超时；四场景开关（rerank/recall/skill_match/policy_triage）语义与 local 后端完全一致。

### 4.4 错误语义

- 初始化失败（模型缺失、下载未执行、校验失败、平台不支持、GGUF/PointerHead 不兼容、llama.cpp 初始化失败）：记录 error 或用户可见提醒，**禁用整个 System One**，不装配评分端口；主 agent 继续运行。
- 单次推理失败（上下文超限、worker 故障、非有限 logits、超时）：返回 `ScoringUnavailable`；消费点按原有词法/启发式路径降级，不阻断主循环。
- 下载命令失败：命令以非零状态退出并说明原因；不改变当前运行中的评分状态。

## 5. 消费场景接入

按 ROI 顺序，接入一个、开一个、验一个。每个场景独立开关（默认关闭），开关全关时行为与现状完全一致（回归测试证明）。

### 5.1 场景 A：记忆检索重排（storage memory）

- 现状：词法召回 + 规则排序。
- 接入：词法召回 top-N（N ≤ 16）→ Choice 题型重排（候选=记忆条目原文）→ 按 probabilities 重排。
- 开关：`AEMEATH_SCORING_MEMORY_RERANK`。

### 5.2 场景 B：Skill 匹配（skills / SkillTool）

- 现状：名称/描述词法匹配。
- 接入：候选 skill（metadata 描述）→ Choice 题型；仅低置信词法结果时触发（省延迟）。
- 开关：`AEMEATH_SCORING_SKILL_MATCH`。

### 5.3 场景 C：权限预筛（policy）

- 现状：规则引擎判定。
- 接入：工具调用描述 → Noul（是否破坏性/需确认）+ Score（风险三档）→ 输出为**预筛建议**；强制规则优先级高于评分建议（评分只能加严、NEVER 放宽规则判定）。
- 开关：`AEMEATH_SCORING_POLICY_TRIAGE`。

## 6. 校准子系统（v0.2.0 最小版）

- **observe 回路**：消费点在获得真实结果后（如重排后被点击/采用、预筛后人工确认结果）落盘 `CalibrationObservation { question, probabilities, label, engine_revision, ts }` 到 `~/.agents/scoring/observations.jsonl`。
- **温度缩放**：攒够阈值（≥100 条/题型）后离线拟合全局温度，artifact 落 `~/.agents/scoring/calibration.json`；加载后 `CalibrationLevel::Temperature`。
- 置信度使用克制原则（吸收 rsi-jev）：校准只做重缩放，**NEVER 改变选项胜负排序**（argmax 不变）。
- 闭式头 / 在线自举（anyjev L2/observe 自举 30/60/120）为后置演进，port 语义已预留。

## 7. 吸收项映射（非引擎依赖）

| 来源 | 吸收点 | 落点 |
|---|---|---|
| anyjev | 分级校准语义、observe 自举回路 | §2.2、§6 |
| rsi-jev | OOF 温度头实现、置信度克制、自训练管线（中长期，训练与 kev 同架构专属权重） | §6；自训练见 §8 |
| kev | 出厂温度校准、permute 顺序扰动自检 | 验收门禁（§9） |
| semif | 引擎 revision + prompt hash 随评分落审计 | §8 审计 |
| jevos | 零依赖单二进制形态 | Rust 化终态目标（§8） |
| CLM | 状态/动作嵌入解耦缓存 | 高频重排需求出现时再评估 |

## 8. 审计与 Rust 化演进

- **审计 / 事件流**：每次评分决策由客户端 `AuditedScoringAdapter` 写入日切事件流（#1909 / [03-event-stream.md](03-event-stream.md)），携带引擎 revision、prompt sha256、probabilities、校准级别、延迟与关联字段；daemon 只写引擎诊断，不替代业务事件。
- **Rust 化路线**：
  1. ~~外部 HTTP 服务~~：阶段一/二评测与接入基线，生产路径退役，仅留测试 / 离线对分用途。
  2. ~~进程内 llama.cpp embedded~~：曾为 #1833 生产终态；因多会话各自加载 GGUF 的内存/启动成本，由 #1935 **退役**为非生产路径（代码迁入 serve 后删除会话侧装配）。
  3. **本机 scoring daemon（当前生产路线，#1935）**：同一套 `llama-cpp-2` + Q8_0 GGUF + Rust PointerHead，运行在 `aemeath systemone serve`；会话只做 UDS 客户端。79-case 数值对分门禁保留。**Rust 化边界 = 推理内核外全链**（编码 / PointerHead / 校准 / 事件均为纯 Rust）。
  4. **未来备选（NEVER 作为当前计划）**：`rlx-qwen35`（白盒 Rust，数值与 llama.cpp 决策位等价；GPL-3.0 与 GPU 路径问题解决后可评估）；`mistral.rs`（待稳定 hidden-state API）；`candle`（已放弃推进，仅当 Qwen3.5 gated-DeltaNet 上游支持成熟且有真实诉求时作备选）。三者均为替代**推理后端**候选，接入时 MUST 先过 79-case 数值门禁，且仍应落在 daemon 进程内而非每会话一份。
- **自训练路线（中长期）**：用开源三段式管线（SFT 软标签 → listwise PL/NDCG RL → OOF 校准）在 aemeath 真实 agent 决策轨迹上训练与 kev 同架构（Qwen3.5 小底座 + LoRA + pointer head）的专属权重；训练在 Python/GPU 侧，产出无缝接入 daemon 侧引擎。

## 9. 验收口径

- 场景接入门禁固定三项：**冷路径延迟**（无 state 缓存）、**中文 case 子集**、**order-flip 率**（候选正反序两遍）。
- 数值门禁：Q8_0 GGUF + PointerHead 对 MLX golden 全量 79-case argmax 一致率 ≥99%，各场景指标劣化 ≤1 个百分点；逐 case 比对表入 `eval/system-one/results/`（真机对分以 daemon 在线为前提，模型缺失 skip，NEVER 自动下载）。
- macOS arm64 首批门禁：单 daemon 常驻增量内存 ≤1.5GB；多会话不再叠加 GGUF；记录会话冷启动（daemon 已就绪）、p50/p95 推理延迟；四平台 CI 必须仍能编译**不含**引擎运行能力的会话目标。
- 模型生命周期门禁：会话 CLI 启动不产生网络下载、不加载 GGUF；`aemeath systemone download` 可幂等安装、校验失败 fail-closed、半成品不可见；模型缺失时提示准确且主循环继续。
- HTTP 退役门禁：生产 composition 不构造 `JevHttpScoringAdapter`；daemon 不可用 **NEVER** 回退 HTTP；测试 / eval 对分仍能显式使用 HTTP adapter。
- Daemon 门禁（#1935）：见 [04-scoring-daemon.md](04-scoring-daemon.md) §11（共享一份权重、惰性拉起、首次提示后 fail-open、`enabled=false` 零成本、协议版本不匹配 → Unavailable）。
- 每场景接入后在真实会话数据上复验；跨层链路（config → client → daemon → port → 消费点）每层有单元测试或场景测试，NEVER 只测首尾。
- 开关全关回归：不检查模型、不 spawn daemon、不显示下载提醒、会话进程不加载 llama.cpp，行为与资源占用同无 System One。
