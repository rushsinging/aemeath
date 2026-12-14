# Workflow V2 S7（#2222）设计真相源收敛证据

- 日期：2026-12-14
- 范围：`docs/design/02-modules/workflow/`
- 后续复审：**#2233 Request Changes** — 初版报告存在过早结论，已按 B1–B5 修订；下表为最终证据。

## 复审更正状态

**更正说明**：初版把“六处分歧已消除”“overview 已实现”写为完成，但复审发现 §5/§12 仍有反向并发断言、§17.4 的 overview 无生产分支、§17.5 指标定义不完整。以下为 2026-12-14 B1–B5 整改后的真实状态；未执行项明确标为待验证。

| 原分歧 | 原位置 | 唯一规范位置 | 实现/文档依据 | 检查结果 | 状态与剩余差距 |
|---|---|---|---|---|---|
| R1 并发口径冲突 | §5 L594–596、§12 L1235 | §17.2；§9 动机引用；§5 调用契约 | B1 提交 `176829f3e` | `rg '不做 revision|不实现 CAS|并发写协调'` 无现行命中；守卫通过 | 已修复并静态验证 |
| R2 overview 无生产分支 | §17.4 L1522–1528 | §17.4 模式表 | B2 提交 `f09495f4a`：`WorkflowTracePort::overview`、`workflow_tool.rs` overview 分支、`WorkflowTraceOverviewEntryResult` | tools/workflow 单测覆盖仅 ID、分页、空图、项目隔离、稳定排序；L2 通过 | 已修复并 L2 通过；L4/L5 真实终端验收未执行 |
| R3 六项指标定义不全 | §15.7、§17.5 | §17.5 V2 口径表 | B4 提交 `7651ad806`；`eval/compact/README.md` 同步 | A/B/C 与零分母复算单测通过；历史 P5 仅引用 | 定义已修并 L2 通过；Main+全部 Sub token/延迟/缓存全链路采集未实测 |
| R4 重复读取率口径混用 | P5 报告、§17.5 | §17.5 三分口径；`eval/compact/README.md` | B4 提交 `7651ad806`；`feedback.rs` 新增 `tail_reads_total/unique/extra_reads_total` | `feedback_tests` 覆盖 6/3/1 → 7/10、7/3；P5 历史数字保留 | 已修复并 L2 通过；旧报告不重贴为新实验 |
| R5 跨图接续与 fail 冲突 | §3.6、§5.1 | §3.6 跨图状态表 | B3 提交 `37f4b9878` | `supersede_tests` 覆盖终态/重复取代拒绝；现有 replan 测试通过 | 已裁决（先 fail 后不能再 supersede）并 L2 通过 |
| R6 身份推断未逐工具列明 | §5.3–§5.6 | §5.10 身份契约表 | B3 提交 `37f4b9878` | tools 测试覆盖无 Active、唯一 Active、无服务节点、显式历史 ID | 已修复并 L2 通过 |
| R7 完成矩阵未跨层对齐 | §5.5、§17.3 | §17.3 动作矩阵 | B2 提交 `f09495f4a`；backend 增加结论/在途校验 | `completion_matrix_enforces...` 覆盖 complete/CompleteNode/workflow/serve/fail/redispatch | 已修复并 L2 通过；在途 Agent 用例复用既有 running_agent 测试 |
| R8 长消息尾部不可达/错误分层 | §5.9、§17.4 | §17.4 游标与错误表 | B2 提交 `f09495f4a`：`cursor`/`next_cursor`、runtime `message_offset`、`LocatorMalformed` | tools/runtime 覆盖 8191/8192/8193、中文跨界、16KiB、20 条、互斥、locator/总数校验 | 已修复并 L2 通过；L4/L5 真实终端续读验收未执行 |
| R9 规范重复分叉 | §1–§15、§17 | §17.6 规范归属表 | B1 提交 `176829f3e` | 规范归属表与历史登记存在；旧段落改为引用 | 已修复并静态验证 |
| R10 判定算法不唯一 | §15.7、§17.5 | §17.5 聚合/成功判定/样例 | B4 提交 `7651ad806` | 零分母 `null`、失败样本单列、±5% 与单任务退化样例写入；测试覆盖零分母 | 判定已修并 L2 通过；真实三类任务 before/after 基线未执行 |
| R11 入站锚点失效 | `docs/design/02-modules/tools/03-role-policy.md` L130 | 同文件指向 §3.5 / §11.1 | B5 本提交 | `rg -n '01-workflow-design.md#' docs` 仅 2 条且标题存在 | 已修复并人工核对 |
| R12 报告过早宣布通过 | 本文件初版 | 本节证据表 | B5 本提交 | 每行含原位置、唯一规范、实现依据、检查结果、剩余差距 | 已更正；未验证项已标待验证 |

## 指标复算样例（R4/R10）

- A/B/C 分别读 6/3/1 次：tail 总读取 10，去重路径 3，额外读取 `(6-1)+(3-1)+(1-1)=7`，全程重复读取率 `7/10=0.70`，每路径平均额外次数 `7/3≈2.33`；若 early 已读 A，则压缩后历史重读为 `6/10=0.60`。
- 零分母：无合格候选、tail 无读取或 tail 无工具调用 → 指标为 `null`，不得写 `0.0`。
- 单任务退化但总体改善：总体均值允许改善，但退化任务进入失败样本并在报告列为未通过项。

## 初版记录（已由上述更正覆盖）

- 初版声称：§9/§15.4、§2.4/§15.9、§1.1/§15.9、§5.5/D2、§5.9/实现、§15.7 六处分歧“全部消除”。
- 复审结论：#2233 证明 R1（§5/§12 旧断言）与 R2（overview 无生产分支）不成立，指标定义也未达到可复算要求；初版仅保留作历史，不再作为验收通过依据。
- 链接检查：`cargo run -p xtask -- guard --fast`、Markdown 相对链接与 `rg` 入站锚点检查结果在 B5 提交中复验。

## 第三轮 #2242 整改证据（C1–C5）

> 上表为 B1–B5 交付记录；本表为 #2242 复审后的最终分层证据。每项区分“已实现 / 已有测试 / 已执行 L2 / 跨层契约 / 未验证”。

| 编号 | 交付提交 | 实现与契约 | 已执行 L2 | 未验证 / 剩余 |
|---|---|---|---|---|
| RR1 | `d5b461eb5` | `backend.rs` 普通节点完成只检查本节点 Running attempt，Workflow 级才查全局 guard；§17.3 同步 | `node_completion_isolated_from_sibling_running_agent`、`running_attempt_ids_include_older_attempts` 通过 | 生产装配真实 A→D 事件顺序的 L4 未执行 |
| RR2 | `b812c95b0` | `feedback.rs` 回查率分母改 `summary_trace_tool_uses`；零调用/能力未知给 null 原因 | `summary_trace_rate_uses_call_denominator`、`summary_trace_zero_hit_requires_observable_capability` 通过 | 真实会话 CLI 对照未执行 |
| RR3 | `b812c95b0` | `requery_rate_weighted` 用总命中/总候选；保留 `requery_rate_mean` 辅助 | `requery_summary_is_weighted_and_order_independent` 通过 | 真实数据权重核验未执行 |
| RR4 | `b812c95b0` | 按 step.run_id 归属计算 `full_*`、`tail_within_run_repeated`；跨 Run 首读不计重复 | `full_read_metrics_are_run_scoped` 通过 | 多次 compact/路径别名/写后重读场景未实测 |
| RR5 | `b812c95b0` | `requery_unmeasurable_reason`、`summary_trace_unmeasurable_reason`、`trace_tools_available`；不可测不输出 0% | `requery_is_null_without_comparison_objects`、能力可用/不可用/未知用例通过 | 真实历史会话能力来源仍依赖可用元数据 |
| RR6 | `b7eb5a0e5` | `TraceOverviewAccess` 可见性判定；真实空图成功、未知/跨项目统一资源不可用、可见且有执行历史但索引缺失报 `TraceUnavailable` | workflow_locate_trace overview 可见性/缺失用例、`trace_overview_access_uses_execution_history` 通过 | 跨项目真实 L4 未执行 |
| RR7 | `30049141d` | `legal_rejoin_targets()` 实时校验；存在合法汇入点返回 `SupersedeBlockedByRejoin` 且旧图不变；图内 replan 仍成功 | `supersede_requires_no_legal_rejoin_target` 及既有 supersede/replan 用例通过 | 真实咨询链/历史链 L4 未执行 |
| RR8 | C5 本提交 | §5.9 只保留输入形状，§17.4 为唯一规范；新增原 8 节点/20 span/locator/续查迁移表，明确 locator 列表未实现 | `locate_span_list_is_not_capped_at_20`、既有 overview/cursor 用例通过 | 原“locate 直接返回 locator 列表”登记为差距，未宣称实现 |
| RR9 | C5 本提交 | 本报告分层记录实现、测试、L2、契约与未验证项；B 表仅作历史 | 文档/链接/守卫检查通过 | L4 真实会话与 L5 终端验收归 #2160 / 后续验证，不记为通过 |

**关闭边界**：本轮仅完成 C1–C5 代码与文档整改；L4/L5、真实三类任务 before/after 基线、真实生产装配事件顺序仍保持待验证，不因本报告出现“通过”而关闭 #2242/#2160。

## 第四轮 #2243 整改证据（D1–D5）

| 编号 | 交付提交 | 实现 / 契约 | 已执行 L2 | 未验证 / 剩余风险 |
|---|---|---|---|---|
| RRR1 | `c8f112e` | 跨图 supersede 持久化 intent 日志，旧/新快照与索引可幂等恢复；失败返回 PersistenceFailed 且重启恢复双图 | `supersede_failure_recovers_both_graphs_idempotently` 覆盖旧图写失败、新图写失败、新图索引失败、二次恢复中断、恢复后写入 | 真实进程强杀 L4 未执行 |
| RRR2 | `82f99173e` | 加权重问只纳入 `requery_rate.is_some()` 有效会话，原始诊断保留 | `weighted_requery_excludes_unmeasurable_sessions` 通过 | 无 |
| RRR3 | `82f99173e` | RunStep outcome 记录 `trace_tools_available`（Runtime 从冻结 tool_schemas 计算，不计入内容指纹）；真实 loader/CLI 读取并报告有效/排除覆盖 | `loader_capability_marker_flows_to_feedback_report`、`capability_coverage_is_reported_for_weighted_summary`、CLI 1589 passed | 真实生产数据采集覆盖仍需后续运行观察 |
| RRR4 | `8422cae57` | Session 索引记录 project_dir；只读轨迹概览按项目范围查找同项目其他 Session，写操作仍限当前 Session | `overview_project_visibility_and_created_graph_production_chain` 覆盖同项目异 Session、异项目、未知 ID、精确节点负例 | 权限拒绝真实 L4 未执行 |
| RRR5 | `8422cae57` | create 写根 SegmentOpened → overview 返回 1 条 Opened；无事件可见图为空；重载与索引缺失/元数据不可用分层 | 同一生产链测试覆盖 create/overview/begin_dispatch/重载/移走索引/无事件空图 | 真实终端 L5 未执行 |
| RRR6 | `532fbde80` | 无 Compact 会话保留并计算全程读取；Compact 专项字段标 `no compact`；Run 归属缺失不进入 `full_*` 有效分母并报告 valid/excluded | `uncompressed_session_keeps_full_cost_metrics_only`、`full_cost_combines_uncompressed_and_compact_runs` 通过（1/3、3/6、4/9、1/2、0/2） | 多次 Compact 历史语义仍受单 compact marker 数据模型限制，需真实数据另行核验 |
| RRR7 | `95227f9a9` | replan 有合法候选时输入错误返回 `InvalidReplanInput` + 候选 + 禁止 supersede 建议；无候选才 `WorkflowCannotContinue`；与 C4 共用 `legal_rejoin_targets()` | `rrr7_replan_input_errors_are_specific_and_do_not_advance`、d4–d7 更新用例、`supersede_requires_no_legal_rejoin_target` 通过 | L4/L5 模型实际错误文本验收未执行 |
| RRR8 | D5 本提交 | §5.9 仅保留输入形状，§17.4 唯一规范；预算迁移表每行唯一状态；补 9 节点、21 span、21 消息、长消息续读边界用例 | `overview_lists_nine_nodes_without_legacy_cap`、`locate_span_list_is_not_capped_at_20`、page cursor 用例通过 | 原 locator 列表未实现保持登记差距 |

**第四轮关闭边界**：D1–D5 代码、测试与文档已交付；真实进程中断、真实 CLI 数据覆盖、L4/L5 终端证据仍列为待验证，不将静态/L2 结果扩大为整项通过。

## 第五轮 #2245 整改证据（E1–E5）

| 编号 | 交付提交 | 实现 / 契约 | 已执行 L2 | 未验证 / 剩余 |
|---|---|---|---|---|
| F1 | `1c123a8d1` | 双图锁内重验前序 revision/归属/新图不存在；intent v2 带 transaction_id；并发不同 successor 仅一胜者、失败方无 intent | `concurrent_supersede_has_single_winner_and_no_loser_intent` | 真实双进程竞争 L4 未执行 |
| F4 | `1c123a8d1` | 恢复只按已核验当前实体更新索引；索引永不倒退/状态不复活；旧 intent 落后多代安全清理 | `stale_intent_replay_never_downgrades_index_or_resurrects_status` | 提交完成 intent 删除失败后重启对账 L4 未执行 |
| F2 | `bb700caca` | 独立候选聚合；持久化成功后才发布内存；无 intent 不发布候选；有 intent 标记 recovery_pending 阻塞写入直到恢复；trace 仅成功边界一次 | `supersede_precheck_conflict_does_not_publish_in_memory`、`supersede_intent_failure_blocks_writes_until_in_process_recovery` | 真实进程中断与重启 L4 未执行 |
| F3 | `091e31efa` | 严格加载失败向装配层传播；lenient load_failed 禁止覆盖写回/项目登记；project_dir 在索引锁内合并，保留并发新增图，冲突不覆盖 | `startup_load_failure_never_overwrites_existing_index`、`project_dir_update_merges_latest_index_and_rejects_conflict` | 真实 CLI 装配隔离副本 L4 未执行 |
| F5 | `902edb910` | Trace 能力按 compact 后 step 归属；全不可用/全未知/混合/零调用分别给 null 原因；实际 trace 调用作为 step 证据；locate/fetch 子集统一 | `trace_capability_is_scoped_to_compact_tail_steps`、`trace_tool_subsets_count_locate_and_fetch_consistently` | 真实 canonical corpus 覆盖分布未核验 |
| F6 | `902edb910` | loader 输出 expected/loaded、missing_step_blobs、malformed_references、missing_outcomes、compact_cursor_loaded；残样排除 full 分母；零消息合法 step 不误判 | `missing_step_blob_excludes_sample_until_restored`、`loader_completeness_covers_malformed_missing_outcome_and_zero_messages` | 真实数据缺口分布未执行 |
| F7 | `902edb910` | 无 Compact 会话不进入压缩后错误率/中断/Token 汇总；has_compact/null/0 可区分；全程成本仍包含 B | `compact_tail_aggregates_exclude_uncompressed_sessions`、`uncompressed_session_keeps_full_cost_metrics_only` | 真实 CLI 展示 L4/L5 未执行 |
| F8 | E5 本提交 | 项目+ID 定向读取目标实体，不加载同项目其他实体；目标损坏 Unavailable、无关索引损坏隔离、未知/异项目一致、跨 Session 写拒绝 | `project_workflow_lookup_is_targeted_and_preserves_error_semantics` | 双 Session 真实 TUI L4/L5 未执行 |

**第五轮关闭边界**：E1–E5 已完成代码、L2 测试与文档；真实双进程竞争、真实进程中断冷启动、真实 CLI JSON/展示、L4/L5 终端证据仍为待验证项，未将其计为通过。多次 Compact 历史语义与 locate 直接返回 locator 列表仍是已登记差距。
