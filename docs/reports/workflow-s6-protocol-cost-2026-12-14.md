# Workflow V2 S6（#2226）协议简化与成本证据

- 日期：2026-12-14
- 范围：`tools` Workflow 输入协议、身份推断、schema 必填面
- 验收命令：
  - `cargo test -p tools -p workflow -p runtime`
  - `cargo clippy --all-targets -- -D warnings`
  - `cargo run -p xtask -- guard --fast`
  - `cargo run -p xtask -- sdk-wire-schema check`

## 简化项与唯一性依据

| 简化 | 原模型填写 | 现由系统推断 | 唯一性依据 |
|---|---|---|---|
| `workflow_id` 可省略 | 从 query 抄 wfl_ id | 当前 Session 唯一 Active Workflow | 会话准入保证同时至多一个 Active |
| `node_id` 可省略 | 从 query 抄 wnd_ id | 当前唯一 Active work 服务节点 | 多 Active work 时 `serving_node_id` 返回 None，要求先 `serve` |
| `conclusion` 可省略 | serve/redispatch 也必须写空串 | 默认空字符串 | 领域侧仍校验：complete/fail 必须非空，serve/redispatch 必须为空 |
| node schema required 收缩 | workflow_id/node_id/action/conclusion | 只强制 `action` | 其余字段语义由动作与领域校验决定 |

保留校验不放松：
- `completion_scope=workflow` 仍必须显式 `resolved_revision`。
- 节点/Workflow 身份仍由后端按 `(workflow,node,attempt)` 校验。
- 互斥组合仍由 backend typed error 拒绝，不因 schema 放宽而放行。

## 实现

- `WorkflowToolBackend` 增加 `active_workflow_id` / `serving_node_id` 只读推断。
- adapter 在输入为空时解析身份；解析失败返回明确 typed 文本，不猜测多 Active 场景。
- `WorkflowQueryInput` / `WorkflowUpdateInput` / `WorkflowNodeUpdateInput` / `WorkflowReplanInput` 的 `workflow_id` 改为 serde default。
- `WorkflowNodeUpdateInput.node_id`、`conclusion` 改为 serde default；手写 schema 只 required `["action"]`。
- 字段说明同步为“省略时由系统解析”。

## 回归覆盖

- `workflow_update_node_resolves_identity_and_empty_conclusion`：省略身份与 conclusion 时命令自动填充。
- `node_update_schema_only_requires_action`：node schema 只强制 action，其他字段仍可见。
- `workflow_identity_is_optional_in_generated_schemas`：query/update/replan schema 不再 require workflow_id。
- 既有 complete/serve/redispatch/fail 合法与非法组合测试保持通过。

## 结果

- tools 489、workflow 163、runtime 1254、context 564、composition 2 passed。
- clippy、49 条架构守卫、wire schema 全绿。

## 剩余验收
- R3/R4/R10 的 V2 指标口径与复算样例已落设计 §17.5 与 `eval/compact/README.md`；历史 P5 数字仍按原口径引用，不冒充新实验结果。

- 三类真实任务（简单问答 / 单文件小改 / 复杂编码）的同模型同题集 before/after 基线尚未执行；本轮仅完成协议必填面收缩与身份推断，未声称真实 token/延迟下降。
- 复杂编码质量沿用既有验收样例，未新增真实模型对照。
