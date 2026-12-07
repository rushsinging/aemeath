//! 六个 Workflow Tool 的 description（设计文档 §5）。

/// `workflow_create` description。
pub fn workflow_create(lang: &str) -> &'static str {
    match lang {
        "zh" => "一次创建 Workflow Graph：提交完整 DAG（名称、目标、root 节点、节点集合、边集合）。成功后 Workflow 变为 Active，root 成为唯一初始 Active 节点。当前会话已有 Active Workflow 时会被拒绝，需先 deactivate。",
        _ => "Create a Workflow Graph in one call: submit the complete DAG (name, objective, root node, nodes, edges). On success the workflow becomes Active and the root node becomes the only initial Active node. Rejected when this session already has an Active workflow; deactivate it first.",
    }
}

/// `workflow_list` description。
pub fn workflow_list(lang: &str) -> &'static str {
    match lang {
        "zh" => "列出当前会话可见的 Workflow 摘要，可按状态过滤并分页（limit 默认 20、上限 100）。",
        _ => "List Workflow summaries visible to this session, optionally filtered by status and paginated (limit default 20, max 100).",
    }
}

/// `workflow_query` description。
pub fn workflow_query(lang: &str) -> &'static str {
    match lang {
        "zh" => "读取单个 Workflow 详情：Graph 结构、节点状态与结论、证据引用、可选的执行事实摘要，以及当前状态的 allowed_actions 提示。只读。",
        _ => "Read one Workflow in detail: Graph structure, node statuses and conclusions, evidence references, optional execution fact summaries, and the allowed_actions hint for the current state. Read-only.",
    }
}

/// `workflow_update` description。
pub fn workflow_update(lang: &str) -> &'static str {
    match lang {
        "zh" => "用单一 action 管理 Workflow 生命周期：activate（Inactive → Active，按 pending_mode 恢复模式）、deactivate（Active → Inactive，保留 pending_mode；用户被打断时用它挂起）、complete（仅 Active/Executing；需交付摘要且 CompleteNode 已完成）、cancel（需理由）、fail（仅 Active/Replanning；需失败原因）。",
        _ => "Manage the Workflow lifecycle with one action: activate (Inactive -> Active, restoring the pending mode), deactivate (Active -> Inactive, keeping the pending mode; use it to suspend when the user is interrupted), complete (Active/Executing only; requires a delivery summary and a completed CompleteNode), cancel (requires a reason), or fail (Active/Replanning only; requires a failure reason).",
    }
}

/// `workflow_update_node` description。
pub fn workflow_update_node(lang: &str) -> &'static str {
    match lang {
        "zh" => "更新 Active 节点。plan 只负责规划，禁止派发业务 Agent：complete 默认只完成节点，可在 successors 中选择既有直接后继，或省略 node_id 并提供 kind=work、role、description 来创建新后继；协议层自动生成 wnd_ id，完成时原子建点建边并形成节点 summary。多个 Active work 时先用 serve 明确当前服务节点再派发；Confirm 等待用户时不派业务 Agent。已有未提交 Agent 草稿时禁止再次派发；确需重做同一工作用 redispatch（attempt+1、清除旧草稿），新工作必须创建新节点。supersedes 只引用同图已完成旧节点，用于标记错误结论被取代。只有整个用户目标已交付、无待确认或运行中 Agent 时才传 completion_scope=workflow 原子收口未拆分最小图。fail 进入 Replanning。",
        _ => "Update an Active node. A plan node only plans and cannot dispatch business Agents. complete finishes only the node by default: successors can select existing direct targets, or omit node_id and provide kind=work, role and description to create a successor with an auto-generated wnd_ id; creation, edges and the node summary commit atomically. With multiple Active work nodes, use serve to select the service node before dispatch; a Confirm waiting for the user never dispatches business Agents. A pending Agent draft blocks another dispatch; use redispatch to retry the same work (attempt+1, clears old draft), and create a new node for new work. supersedes may reference only completed nodes in the same graph and marks an earlier conclusion as replaced. Use completion_scope=workflow only when the whole user goal is delivered with no pending confirmation or running Agent. fail enters Replanning.",
    }
}

/// `workflow_replan` description。
pub fn workflow_replan(lang: &str) -> &'static str {
    match lang {
        "zh" => "仅可在 Active(Replanning) 中调用：提交 continuation subgraph。给出 boundary（触发节点、被停止节点、冻结事实）、可选的新节点与边、至少一个 entry 节点，以及至少一条 rejoin 边（target 必须是既有 Pending 非 Complete 节点）。新 Plan Graph 合法且可立即推进时，Workflow 返回 Executing。",
        _ => "Only inside Active(Replanning): submit a continuation subgraph. Provide the boundary (trigger node, stopped nodes, frozen facts), optional new nodes and edges, at least one entry node, and at least one rejoin edge whose target is an existing Pending non-Complete node. The workflow returns to Executing when the new Plan Graph is valid and immediately advanceable.",
    }
}

/// `workflow_locate_trace` description。
pub fn workflow_locate_trace(lang: &str) -> &'static str {
    match lang {
        "zh" => "定位执行轨迹，两种模式：①按 workflow_id + node_id（可选 attempt）取单节点某次 attempt 的轨迹——起止时间、归属 RunStep 区间（session/run/step）、派生 sub run、产物路径与结论引用；②只给 keyword 时跨 workflow 检索（在结论与产物路径上匹配，返回命中列表）。只返回元数据，不返回正文；取原文请用 workflow_fetch_trace。只读。",
        _ => "Locate an execution trace in two modes: (1) by workflow_id + node_id (optional attempt) for one node attempt — time range, RunStep spans (session/run/step), derived sub runs, artifact paths and the conclusion reference; (2) with keyword only, search across workflows on conclusions and artifact paths and return the hit list. Returns metadata only, never message bodies; use workflow_fetch_trace to read the original text. Read-only.",
    }
}

/// `workflow_fetch_trace` description。
pub fn workflow_fetch_trace(lang: &str) -> &'static str {
    match lang {
        "zh" => "按定位器取回执行轨迹里的原文消息：传 index 取单条（上限 8KB），传 page 分页取该 step（每页上限 16KB）。原文来自 canonical 会话存档，只读、不导出明文；超出预算时 truncated=true 并给出 next_page，绝不静默截断。只读。",
        _ => "Fetch the original messages behind an execution trace: pass index for a single message (8KB cap) or page for a paged step view (16KB per page). Text comes straight from the canonical session archive, read-only and never exported as plaintext; when the budget is exceeded truncated=true and next_page is returned — never silently cut. Read-only.",
    }
}
