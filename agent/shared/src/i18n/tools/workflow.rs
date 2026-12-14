//! 六个 Workflow Tool 的 description（设计文档 §5）。

/// `workflow_create` description。
pub fn workflow_create(lang: &str) -> &'static str {
    match lang {
        "zh" => "一次创建 Workflow Graph：提交完整 DAG（名称、目标、root 节点、节点集合、边集合）。成功后 Workflow 变为 Active，root 成为唯一初始 Active 节点。当前会话已有 Active Workflow 时会被拒绝，需先 deactivate；若 replan 返回无合法汇入点，可传 supersedes_workflow_id 原子取代旧图并继承其当前目标（旧图必须有失败节点且不存在合法 rejoin target；仍可图内 replan 时拒绝取代）。",
        _ => "Create a Workflow Graph in one call: submit the complete DAG (name, objective, root node, nodes, edges). On success the workflow becomes Active and the root node becomes the only initial Active node. Rejected when this session already has an Active workflow; deactivate it first. When replan reports no legal rejoin target, pass supersedes_workflow_id to atomically replace the old workflow and inherit its current objective (the old graph must contain a failed node and have no legal rejoin target; reject when replan is still possible).",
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
        "zh" => "读取单个 Workflow 详情：Graph 结构、节点状态与结论、证据引用、当前目标 revision 与修订历史、resolution/superseded_by，以及当前状态的 allowed_actions 提示。complete 前必须从 objective_revision 原样复制 resolved_revision。只读。",
        _ => "Read one Workflow in detail: graph, node statuses and conclusions, evidence references, the current objective revision and history, resolution/superseded_by, and allowed_actions. Before complete, copy objective_revision exactly into resolved_revision. Read-only.",
    }
}

/// `workflow_update` description。
pub fn workflow_update(lang: &str) -> &'static str {
    match lang {
        "zh" => "用单一 action 管理 Workflow 生命周期：activate、deactivate、complete、cancel、fail、revise。complete 必须携带 resolved_revision，且只能等于 workflow_query.objective_revision；旧 revision 收口会被拒绝。revise 追加可审计目标修订，必须携带新 objective 与理由；运行时会自动绑定当前用户答复 evidence，原始目标不覆盖。目标被新任务取代时用 cancel（可填 superseded_by），不得用 complete 掩盖偏离。",
        _ => "Manage the Workflow lifecycle with activate, deactivate, complete, cancel, fail or revise. complete must carry resolved_revision exactly equal to workflow_query.objective_revision; a stale revision is rejected. revise appends an auditable objective revision and requires the new objective and a reason; the runtime binds the current user answer as evidence, and the original objective is not overwritten. When a new task replaces the goal, use cancel (optionally superseded_by) instead of disguising the drift as complete.",
    }
}

/// `workflow_update_node` description。
pub fn workflow_update_node(lang: &str) -> &'static str {
    match lang {
        "zh" => "更新 Active 节点。complete 同时提交 conclusion/evidence 与本次执行的全部出口 successors：target.action=select 选择已有直接后继；target.action=create 创建 work/confirm 并用 next_node_id 指向既有后续节点。真实 id 由系统生成；多个 successor 表示并行；同批 create 不能互引；未列出的旧出边本次 skipped。node-scope complete 至少一个 successor；唯一例外是 CompleteNode 完成时禁止提交 successors，之后用 workflow_update(complete) 收口。plan 禁派业务 Agent；多 Active work 先 serve；Confirm 等待用户；草稿未提交先 complete，重做用 redispatch。supersedes 只引用已完成节点。completion_scope=workflow 还必须携带从 workflow_query.objective_revision 原样复制的 resolved_revision。",
        _ => "Update an Active node. complete submits conclusion/evidence together with the complete exit set in successors: target.action=select follows an existing direct successor; target.action=create creates a work/confirm node and connects it with next_node_id to an existing node. The system generates real ids; multiple successors are parallel; nodes created in one batch cannot reference each other; unlisted old outgoing edges are skipped. Node-scope complete needs at least one successor; the sole exception is CompleteNode completion, which forbids successors and is followed by workflow_update(complete). Plans never dispatch business Agents; serve selects among multiple Active work; Confirm waits for the user; submit a pending draft before completing and use redispatch to retry. supersedes references completed nodes only. completion_scope=workflow also requires resolved_revision copied exactly from workflow_query.objective_revision.",
    }
}

/// `workflow_replan` description。
pub fn workflow_replan(lang: &str) -> &'static str {
    match lang {
        "zh" => "仅可在 Active(Replanning) 中调用：提交 continuation subgraph。给出 boundary（触发节点、被停止节点、冻结事实）、可选的新节点与边、至少一个 entry 节点，以及至少一条 rejoin 边（target 必须是既有 Pending 非 Complete 节点）。新 Plan Graph 合法且可立即推进时，Workflow 返回 Executing。返回 WorkflowCannotContinue（无合法汇入点）时，若目标仍需继续，改用 workflow_create(supersedes_workflow_id=旧图)；明确放弃才 workflow_update(fail)。",
        _ => "Only inside Active(Replanning): submit a continuation subgraph. Provide the boundary (trigger node, stopped nodes, frozen facts), optional new nodes and edges, at least one entry node, and at least one rejoin edge whose target is an existing Pending non-Complete node. The workflow returns to Executing when the new Plan Graph is valid and immediately advanceable. If it returns WorkflowCannotContinue (no legal rejoin target) and the goal still matters, continue in a linked graph via workflow_create(supersedes_workflow_id=<old>); use workflow_update(fail) only when abandoning it.",
    }
}

/// `workflow_locate_trace` description。
pub fn workflow_locate_trace(lang: &str) -> &'static str {
    match lang {
        "zh" => "定位执行轨迹，三种模式：①按 workflow_id + node_id（可选 attempt）取单节点某次 attempt 的元数据；②仅给 workflow_id 返回该图节点段概览（可按 offset/limit 分页，稳定排序）；③给 keyword 时跨 workflow 检索结论与产物路径（优先级最高）。只返回元数据与结论终稿，不返回过程正文；取原文请用 workflow_fetch_trace。只读。",
        _ => "Locate an execution trace in three modes: (1) workflow_id + node_id (optional attempt) for one node attempt; (2) workflow_id only returns a paginated, stably sorted node-attempt overview; (3) keyword runs a cross-workflow search over conclusions and artifact paths and takes priority. Returns metadata and final conclusions only, never process message bodies; use workflow_fetch_trace for the original text. Read-only.",
    }
}

/// `workflow_fetch_trace` description。
pub fn workflow_fetch_trace(lang: &str) -> &'static str {
    match lang {
        "zh" => "按定位器取回执行轨迹里的原文消息：传 index 取单条（上限 8KB），传 page 从指定消息下标开始读取（单页上限 16KB；page 是消息下标，不是页码），或传 cursor 续读超长单条/整页（cursor 与 index/page 互斥）。原文来自 canonical 会话存档，只读、不导出明文；超出预算时 truncated=true，并返回 next_cursor（优先）与兼容的 next_page，绝不静默截断。只读。",
        _ => "Fetch original messages behind an execution trace: pass index for one message (8KB cap), page to start at that message index (16KB per page; page is a message index, not a page number), or cursor to continue a long message/page (cursor is mutually exclusive with index/page). Text comes straight from the canonical archive, read-only and never exported as plaintext; when over budget truncated=true and next_cursor (preferred) plus legacy next_page are returned — never silently cut. Read-only.",
    }
}
