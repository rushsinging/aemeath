//! 六个 Workflow Tool 的 adapter（#2084）。
//!
//! 职责边界：解析协议输入、映射为 `workflow` 领域命令、转发
//! [`WorkflowToolBackend`]、把领域结果 / 业务错误映射回协议载荷。
//! 工具自身不做业务校验——生命周期状态机、Kernel 不变量与 Replan 校验
//! 都在 backend 实现侧（#2085–#2087）。

mod mapping;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::constants::{
    WORKFLOW_CREATE_SUCCESSOR_EXAMPLE as CREATE_EXAMPLE,
    WORKFLOW_SELECT_SUCCESSOR_EXAMPLE as SELECT_EXAMPLE,
};

use crate::domain::types::workflow::{
    WorkflowCreateInput, WorkflowCreateResult, WorkflowFetchTraceInput, WorkflowFetchTraceResult,
    WorkflowListInput, WorkflowListResult, WorkflowLocateTraceInput, WorkflowLocateTraceResult,
    WorkflowNodeKindInput, WorkflowNodeUpdateInput, WorkflowNodeUpdateResult, WorkflowQueryInput,
    WorkflowQueryResult, WorkflowReplanInput, WorkflowReplanResult, WorkflowSuccessorTargetInput,
    WorkflowTraceMessageResult, WorkflowTraceOverviewEntryResult, WorkflowTraceSearchHitResult,
    WorkflowTraceStepSpan, WorkflowUpdateInput, WorkflowUpdateResult,
};
use crate::domain::types::ToolSchema;
use crate::domain::{ToolExecutionContext, TypedTool, TypedToolResult};
use workflow::{
    CreateWorkflowSpec, ListWorkflowsQuery, QueryWorkflowQuery, ReplanWorkflowCommand,
    UpdateNodeCommand, UpdateWorkflowCommand, WorkflowToolBackend, WorkflowToolError,
};

/// 解析失败时的统一报错（协议层错误，不是业务错误）。
fn business_error<T: serde::Serialize + Send + 'static>(
    error: &WorkflowToolError,
) -> TypedToolResult<T> {
    TypedToolResult::error(mapping::error_text(error))
}

/// 省略 workflow_id 时由系统解析当前唯一 Active Workflow。
fn resolve_workflow_id(
    backend: &Arc<dyn WorkflowToolBackend>,
    raw: &str,
) -> Result<String, String> {
    if !raw.trim().is_empty() {
        return Ok(raw.to_owned());
    }
    backend
        .active_workflow_id()
        .ok_or_else(|| "workflow_id 省略时要求当前 Session 恰有一个 Active Workflow".to_owned())
}

/// 省略 node_id 时由系统解析当前唯一服务节点。
fn resolve_node_id(
    backend: &Arc<dyn WorkflowToolBackend>,
    workflow_id: &str,
    raw: &str,
) -> Result<String, String> {
    if !raw.trim().is_empty() {
        return Ok(raw.to_owned());
    }
    backend.serving_node_id(workflow_id).ok_or_else(|| {
        format!("node_id 省略时要求 workflow {workflow_id} 恰有一个 Active work 节点；多 Active 时先 serve")
    })
}

/// `workflow_create`
pub struct WorkflowCreateTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowCreateTool {
    type Output = WorkflowCreateResult;

    fn name(&self) -> &str {
        "workflow_create"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_create("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_create(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowCreateInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowCreateResult::data_schema()
    }
    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowCreateInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!("workflow_create: invalid input: {error}"));
            }
        };
        let node_count = parsed.nodes.len();
        if parsed.root_index >= node_count {
            return TypedToolResult::error("workflow_create: root_index 超出 nodes 下标范围");
        }
        let (definitions, node_ids) = mapping::nodes_from_input(&parsed.nodes);
        let complete_node_id = parsed
            .nodes
            .iter()
            .find(|node| node.kind == WorkflowNodeKindInput::Complete)
            .and_then(|node| node_ids.get(node.index))
            .cloned()
            .expect("complete node present in a validated graph");
        let root_node_id = node_ids[parsed.root_index].clone();
        let mut edges = Vec::with_capacity(parsed.edges.len());
        for edge in &parsed.edges {
            match mapping::edge_from_indexes(edge, &node_ids) {
                Some(edge) => edges.push(edge),
                None => return TypedToolResult::error("workflow_create: edge 下标超出 nodes 范围"),
            }
        }
        let spec = CreateWorkflowSpec {
            name: parsed.name,
            objective: parsed.objective,
            root_node_id: root_node_id.clone(),
            nodes: definitions,
            edges,
        };
        match self
            .backend
            .create_superseding(spec, parsed.supersedes_workflow_id)
            .await
        {
            Ok(summary) => {
                let workflow_id = summary.workflow_id.clone();
                let text = format!("workflow_create: {workflow_id} created (active/executing)");
                TypedToolResult::success(
                    text,
                    mapping::create_result(
                        summary,
                        node_ids,
                        root_node_id,
                        complete_node_id,
                        node_count,
                    ),
                )
            }
            Err(error) => business_error(&error),
        }
    }
}

/// `workflow_list`
pub struct WorkflowListTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowListTool {
    type Output = WorkflowListResult;

    fn name(&self) -> &str {
        "workflow_list"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_list("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_list(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowListInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowListResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowListInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!("workflow_list: invalid input: {error}"));
            }
        };
        let limit = parsed.limit.unwrap_or(20).min(100);
        let offset = parsed.offset.unwrap_or(0);
        let status = parsed.status.map(|status| match status {
            crate::domain::types::workflow::WorkflowStatusInput::Active => {
                workflow::WorkflowStatus::Active
            }
            crate::domain::types::workflow::WorkflowStatusInput::Inactive => {
                workflow::WorkflowStatus::Inactive
            }
            crate::domain::types::workflow::WorkflowStatusInput::Completed => {
                workflow::WorkflowStatus::Completed
            }
            crate::domain::types::workflow::WorkflowStatusInput::Cancelled => {
                workflow::WorkflowStatus::Cancelled
            }
            crate::domain::types::workflow::WorkflowStatusInput::Failed => {
                workflow::WorkflowStatus::Failed
            }
        });
        let query = ListWorkflowsQuery {
            status,
            limit,
            offset,
        };
        match self.backend.list(query).await {
            Ok(data) => {
                let text = format!(
                    "workflow_list: {} of {} workflows",
                    data.workflows.len(),
                    data.total
                );
                TypedToolResult::success(text, mapping::list_result(data))
            }
            Err(error) => business_error(&error),
        }
    }
}

/// `workflow_query`
pub struct WorkflowQueryTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowQueryTool {
    type Output = WorkflowQueryResult;

    fn name(&self) -> &str {
        "workflow_query"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_query("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_query(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowQueryInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowQueryResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowQueryInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!("workflow_query: invalid input: {error}"));
            }
        };
        let workflow_id = match resolve_workflow_id(&self.backend, &parsed.workflow_id) {
            Ok(id) => id,
            Err(error) => return TypedToolResult::error(format!("workflow_query: {error}")),
        };
        let query = QueryWorkflowQuery {
            workflow_id,
            include_facts: parsed.include_facts.unwrap_or(false),
        };
        match self.backend.query(query).await {
            Ok(data) => {
                // 新协议口径：LLM 不填 node id，节点 id 由系统生成——回显
                // MUST 带真实节点 id，否则后续 node_update / replan 无法引用。
                let mut text = format!(
                    "workflow_query: {} [{}]\nobjective_revision: {}\nobjective: {}",
                    data.workflow_id,
                    mode_label_for(data.status, data.active_mode),
                    data.objective_revision,
                    data.objective
                );
                for revision in &data.objective_revisions {
                    text.push_str(&format!(
                        "\nobjective_revision {}: {} (reason: {})",
                        revision.revision, revision.text, revision.reason
                    ));
                }
                if let Some(resolution) = &data.resolution {
                    text.push_str(&format!(
                        "\nresolution: revision {} — {}",
                        resolution.revision, resolution.summary
                    ));
                }
                if let Some(replacement) = &data.superseded_by {
                    text.push_str(&format!("\nsuperseded_by: {replacement}"));
                }
                for node in &data.nodes {
                    let role = node
                        .role
                        .map(|r| format!("{r:?}").to_lowercase())
                        .unwrap_or_default();
                    let role_part = if role.is_empty() {
                        String::new()
                    } else {
                        format!(" {role}")
                    };
                    text.push_str(&format!(
                        "\n  {} {}{} — {}",
                        node.node_id,
                        mapping::node_status_label(node.status),
                        role_part,
                        node.description
                    ));
                }
                TypedToolResult::success(text, mapping::query_result(data))
            }
            Err(error) => business_error(&error),
        }
    }
}

/// `workflow_update`
pub struct WorkflowUpdateTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowUpdateTool {
    type Output = WorkflowUpdateResult;

    fn name(&self) -> &str {
        "workflow_update"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_update("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_update(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowUpdateInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowUpdateResult::data_schema()
    }
    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn call(
        &self,
        input: Value,
        ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowUpdateInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!("workflow_update: invalid input: {error}"));
            }
        };
        let action = match parsed.action {
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Activate => {
                workflow::LifecycleAction::Activate
            }
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Deactivate => {
                workflow::LifecycleAction::Deactivate
            }
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Complete => {
                workflow::LifecycleAction::Complete
            }
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Cancel => {
                workflow::LifecycleAction::Cancel
            }
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Fail => {
                workflow::LifecycleAction::Fail
            }
            crate::domain::types::workflow::WorkflowLifecycleActionInput::Revise => {
                workflow::LifecycleAction::Revise
            }
        };
        let mut evidence_refs = mapping::evidence_refs_from_input(&parsed.evidence_refs);
        if action == workflow::LifecycleAction::Revise
            && !evidence_refs
                .iter()
                .any(|item| item.kind == workflow::EvidenceKind::UserMessage)
        {
            let locator = ctx
                .parent_session_id()
                .zip(ctx.run_step_id().map(str::to_owned))
                .map(|(session_id, step_id)| workflow::EvidenceLocator {
                    session_id: share::ids::SessionId::new(&session_id),
                    run_id: share::ids::RunId::new(ctx.scope().run_id()),
                    step_id: share::ids::RunStepId::new(&step_id),
                    message_index: 0,
                });
            let Some(locator) = locator else {
                return TypedToolResult::error(
                    "workflow_update: revise requires user-answer evidence, but this call has no session/run-step locator; do not fabricate one",
                );
            };
            evidence_refs.push(workflow::EvidenceRef {
                locator,
                kind: workflow::EvidenceKind::UserMessage,
            });
        }
        let workflow_id = match resolve_workflow_id(&self.backend, &parsed.workflow_id) {
            Ok(id) => id,
            Err(error) => return TypedToolResult::error(format!("workflow_update: {error}")),
        };
        let command = UpdateWorkflowCommand {
            workflow_id,
            action,
            summary: parsed.summary,
            evidence_refs,
            objective: parsed.objective,
            resolved_revision: parsed.resolved_revision,
            superseded_by: parsed.superseded_by,
        };
        match self.backend.update(command).await {
            Ok(data) => {
                let text = format!(
                    "workflow_update: {} is {}\nobjective_revision: {}",
                    data.workflow_id,
                    status_text(data.status),
                    data.objective_revision
                );
                TypedToolResult::success(text, mapping::update_result(data))
            }
            Err(error) => business_error(&error),
        }
    }
}

/// `workflow_locate_trace`（#2160 §15.9）：定位节点某次 attempt 的执行轨迹。
///
/// 只返回索引元数据；索引缺失返回 `TraceUnavailable`，**NEVER** 用空结果冒充成功。
pub struct WorkflowLocateTraceTool {
    pub trace: Arc<dyn workflow::WorkflowTracePort>,
    /// RR6：项目内可见性与执行历史判定；None 仅用于旧单测兼容。
    pub backend: Option<Arc<dyn WorkflowToolBackend>>,
}

/// 索引缺失 / 读取失败的统一报错。
fn trace_unavailable<T: serde::Serialize + Send + 'static>(detail: &str) -> TypedToolResult<T> {
    TypedToolResult::error_with_kind(
        format!(
            "workflow_locate_trace: trace unavailable ({detail}); the index can be rebuilt, and the canonical session archive remains the source of truth"
        ),
        crate::domain::ToolErrorKind::ResourceUnavailable,
    )
}

fn attempt_state_label(state: workflow::AttemptState) -> &'static str {
    match state {
        workflow::AttemptState::Opened => "opened",
        workflow::AttemptState::Completed => "completed",
        workflow::AttemptState::Failed => "failed",
        workflow::AttemptState::Abandoned => "abandoned",
    }
}

fn locate_result(trace: workflow::NodeAttemptTrace) -> WorkflowLocateTraceResult {
    WorkflowLocateTraceResult {
        mode: "locate".to_owned(),
        hits: Vec::new(),
        workflow_id: trace.workflow_id,
        node_id: trace.node_id.to_string(),
        attempt: trace.attempt,
        state: attempt_state_label(trace.state).to_owned(),
        spans: trace
            .spans
            .into_iter()
            .map(|span| WorkflowTraceStepSpan {
                session_id: span.session_id,
                run_id: span.run_id,
                step_id: span.step_id,
                message_count: span.message_count,
            })
            .collect(),
        sub_run_ids: trace.sub_run_ids,
        artifact_paths: trace.artifact_paths,
        conclusion: trace.conclusion,
        opened_at: trace.opened_at,
        closed_at: trace.closed_at,
        ..Default::default()
    }
}

#[async_trait]
impl TypedTool for WorkflowLocateTraceTool {
    type Output = WorkflowLocateTraceResult;

    fn name(&self) -> &str {
        "workflow_locate_trace"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_locate_trace("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_locate_trace(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowLocateTraceInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowLocateTraceResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowLocateTraceInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!(
                    "workflow_locate_trace: invalid input: {error}"
                ));
            }
        };
        // #2160 D5：关键词检索分支（跨 workflow，workflow_id / node_id 可留空）。
        if let Some(keyword) = parsed
            .keyword
            .as_deref()
            .map(str::trim)
            .filter(|keyword| !keyword.is_empty())
        {
            let limit = parsed.limit.unwrap_or(10).clamp(1, 50) as usize;
            let hits = match self.trace.search(workflow::TraceSearchQuery {
                keyword: keyword.to_owned(),
                limit,
            }) {
                Ok(hits) => hits,
                Err(error) => return trace_unavailable(&error.to_string()),
            };
            if hits.is_empty() {
                return trace_unavailable(&format!("no trace matched keyword '{keyword}'"));
            }
            let mut text = format!(
                "workflow_locate_trace: search '{keyword}' — {} hit(s)",
                hits.len()
            );
            for hit in &hits {
                text.push_str(&format!(
                    "\n  {}/{}#{}{}",
                    hit.workflow_id,
                    hit.node_id,
                    hit.attempt,
                    hit.conclusion
                        .as_deref()
                        .map(|conclusion| format!(" — {conclusion}"))
                        .unwrap_or_default()
                ));
            }
            return TypedToolResult::success(
                text,
                WorkflowLocateTraceResult {
                    mode: "search".to_owned(),
                    hits: hits
                        .into_iter()
                        .map(|hit| WorkflowTraceSearchHitResult {
                            workflow_id: hit.workflow_id,
                            node_id: hit.node_id.to_string(),
                            attempt: hit.attempt,
                            conclusion: hit.conclusion,
                            spans: hit.spans as u32,
                            score: hit.score,
                        })
                        .collect(),
                    ..Default::default()
                },
            );
        }
        let node_id_raw = parsed.node_id.as_deref().unwrap_or("").trim().to_owned();
        let workflow_id_raw = parsed
            .workflow_id
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_owned();
        if !workflow_id_raw.is_empty() && node_id_raw.is_empty() {
            let expects_trace = if let Some(backend) = &self.backend {
                match backend.trace_overview_access(&workflow_id_raw) {
                    workflow::ports::TraceOverviewAccess::NotFound => {
                        return TypedToolResult::error_with_kind(
                            "workflow_locate_trace: workflow not found or not visible",
                            crate::domain::ToolErrorKind::ResourceUnavailable,
                        );
                    }
                    workflow::ports::TraceOverviewAccess::Unavailable => {
                        return trace_unavailable("workflow metadata unavailable");
                    }
                    workflow::ports::TraceOverviewAccess::Visible { expects_trace } => {
                        expects_trace
                    }
                }
            } else {
                false
            };
            let traces = match self.trace.overview(&workflow_id_raw) {
                Ok(traces) => traces,
                Err(error) => return trace_unavailable(&error.to_string()),
            };
            if traces.is_empty() && expects_trace {
                return trace_unavailable(
                    "visible workflow has execution history but trace index is missing",
                );
            }
            let total = traces.len() as u32;
            let offset = parsed.offset.unwrap_or(0) as usize;
            if offset > traces.len() {
                return TypedToolResult::error(format!(
                    "workflow_locate_trace: overview offset {offset} out of range (total {total})"
                ));
            }
            let limit = parsed.limit.unwrap_or(20).clamp(1, 100) as usize;
            let entries: Vec<WorkflowTraceOverviewEntryResult> = traces
                .into_iter()
                .skip(offset)
                .take(limit)
                .map(|trace| WorkflowTraceOverviewEntryResult {
                    node_id: trace.node_id.to_string(),
                    attempt: trace.attempt,
                    state: attempt_state_label(trace.state).to_owned(),
                    spans: trace.spans.len() as u32,
                    sub_run_ids: trace.sub_run_ids.len() as u32,
                    artifact_paths: trace.artifact_paths.len() as u32,
                    conclusion: trace.conclusion,
                    opened_at: trace.opened_at,
                    closed_at: trace.closed_at,
                })
                .collect();
            let truncated = offset + entries.len() < total as usize;
            let next_offset = truncated.then_some((offset + entries.len()) as u32);
            let mut text = format!(
                "workflow_locate_trace: overview {} — {} of {} node attempt(s)",
                workflow_id_raw,
                entries.len(),
                total
            );
            for entry in &entries {
                text.push_str(&format!(
                    "\n  {}#{} [{}] spans={} sub_runs={} artifacts={}{}",
                    entry.node_id,
                    entry.attempt,
                    entry.state,
                    entry.spans,
                    entry.sub_run_ids,
                    entry.artifact_paths,
                    entry
                        .conclusion
                        .as_deref()
                        .map(|conclusion| format!(" — {conclusion}"))
                        .unwrap_or_default()
                ));
            }
            if truncated {
                text.push_str(&format!(
                    "\n  truncated: true; next_offset={}",
                    next_offset.unwrap_or(0)
                ));
            }
            return TypedToolResult::success(
                text,
                WorkflowLocateTraceResult {
                    mode: "overview".to_owned(),
                    workflow_id: workflow_id_raw,
                    entries,
                    total,
                    truncated,
                    next_offset,
                    ..Default::default()
                },
            );
        }
        if node_id_raw.is_empty() {
            return TypedToolResult::error(
                "workflow_locate_trace: workflow_id, node_id, or keyword is required",
            );
        }
        if workflow_id_raw.is_empty() {
            return TypedToolResult::error(
                "workflow_locate_trace: workflow_id is required when node_id is given",
            );
        }
        let node_id = workflow::NodeId::new(&node_id_raw);
        let trace = match parsed.attempt {
            Some(attempt) => match self.trace.attempts(&workflow_id_raw, &node_id) {
                Ok(attempts) => attempts.into_iter().find(|item| item.attempt == attempt),
                Err(error) => return trace_unavailable(&error.to_string()),
            },
            None => match self.trace.latest(&workflow_id_raw, &node_id) {
                Ok(latest) => latest,
                Err(error) => return trace_unavailable(&error.to_string()),
            },
        };
        let Some(trace) = trace else {
            return trace_unavailable(&format!(
                "no attempt recorded for {node_id_raw} in {workflow_id_raw}"
            ));
        };
        let mut text = format!(
            "workflow_locate_trace: {} {} attempt {} [{}]",
            trace.workflow_id,
            trace.node_id,
            trace.attempt,
            attempt_state_label(trace.state)
        );
        text.push_str(&format!(
            "\n  spans={} sub_runs={} artifacts={}",
            trace.spans.len(),
            trace.sub_run_ids.len(),
            trace.artifact_paths.len()
        ));
        for span in &trace.spans {
            text.push_str(&format!(
                "\n  {}/{}/{}",
                span.session_id, span.run_id, span.step_id
            ));
        }
        if let Some(conclusion) = &trace.conclusion {
            text.push_str(&format!("\n  conclusion: {conclusion}"));
        }
        TypedToolResult::success(text, locate_result(trace))
    }
}

use crate::constants::{
    TRACE_CURSOR_PREFIX, TRACE_CURSOR_VERSION, TRACE_PAGE_LIMIT, TRACE_SINGLE_MESSAGE_LIMIT,
};

/// 统一续读游标（R8）：绑定证据身份、消息位置、消息内字节偏移与存档总数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TraceCursorMode {
    Single,
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TraceCursorPayload {
    version: u8,
    locator: workflow::EvidenceLocator,
    mode: TraceCursorMode,
    message_index: u32,
    byte_offset: u32,
    total: u32,
}

fn encode_trace_cursor(payload: &TraceCursorPayload) -> String {
    let bytes = serde_json::to_vec(payload).expect("cursor serde");
    format!("{TRACE_CURSOR_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn decode_trace_cursor(raw: &str) -> Result<TraceCursorPayload, String> {
    let encoded = raw
        .strip_prefix(TRACE_CURSOR_PREFIX)
        .ok_or_else(|| "unsupported cursor version".to_owned())?;
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| "cursor is not valid base64url".to_owned())?;
    let payload: TraceCursorPayload =
        serde_json::from_slice(&bytes).map_err(|_| "cursor payload is malformed".to_owned())?;
    if payload.version != TRACE_CURSOR_VERSION {
        return Err(format!("unsupported cursor version {}", payload.version));
    }
    Ok(payload)
}

/// `workflow_fetch_trace`（#2160 §15.9）：取回轨迹里的原文消息。
///
/// 原文来自 canonical 会话存档（只读引用，不导出明文）；超预算 MUST 显式
/// 标记 `truncated` 并给出 `next_page`，**NEVER** 静默截断。
pub struct WorkflowFetchTraceTool {
    pub content: Arc<dyn workflow::WorkflowTraceContentPort>,
}

fn fetch_trace_error<T: serde::Serialize + Send + 'static>(
    error: &workflow::TraceContentError,
) -> TypedToolResult<T> {
    let kind = match error {
        workflow::TraceContentError::LocatorMalformed(_) => {
            crate::domain::ToolErrorKind::InvalidInput
        }
        workflow::TraceContentError::LocatorNotFound(_) => {
            crate::domain::ToolErrorKind::ResourceUnavailable
        }
        workflow::TraceContentError::Cleaned(_) => {
            crate::domain::ToolErrorKind::ResourceUnavailable
        }
        workflow::TraceContentError::Unavailable(_) => {
            crate::domain::ToolErrorKind::ResourceUnavailable
        }
    };
    TypedToolResult::error_with_kind(format!("workflow_fetch_trace: {error}"), kind)
}

#[async_trait]
impl TypedTool for WorkflowFetchTraceTool {
    type Output = WorkflowFetchTraceResult;

    fn name(&self) -> &str {
        "workflow_fetch_trace"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_fetch_trace("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_fetch_trace(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowFetchTraceInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowFetchTraceResult::data_schema()
    }
    fn is_read_only(&self) -> bool {
        true
    }
    fn is_concurrency_safe(&self) -> bool {
        true
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowFetchTraceInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!(
                    "workflow_fetch_trace: invalid input: {error}"
                ));
            }
        };
        let locator = workflow::EvidenceLocator {
            session_id: share::ids::SessionId::new(&parsed.locator.session_id),
            run_id: share::ids::RunId::new(&parsed.locator.run_id),
            step_id: share::ids::RunStepId::new(&parsed.locator.step_id),
            message_index: parsed.locator.message_index,
        };
        if parsed.index.is_some() && parsed.page.is_some() {
            return TypedToolResult::error(
                "workflow_fetch_trace: index and page are mutually exclusive",
            );
        }
        if parsed.cursor.is_some() && (parsed.index.is_some() || parsed.page.is_some()) {
            return TypedToolResult::error(
                "workflow_fetch_trace: cursor is mutually exclusive with index/page",
            );
        }
        let cursor_payload = match parsed.cursor.as_deref() {
            Some(raw) => {
                let payload = match decode_trace_cursor(raw) {
                    Ok(payload) => payload,
                    Err(error) => {
                        return TypedToolResult::error(format!(
                            "workflow_fetch_trace: invalid cursor: {error}"
                        ));
                    }
                };
                if payload.locator != locator {
                    return TypedToolResult::error(
                        "workflow_fetch_trace: cursor does not match the supplied locator",
                    );
                }
                Some(payload)
            }
            None => None,
        };
        let mode = match cursor_payload.as_ref() {
            Some(payload) => payload.mode,
            None if parsed.index.is_some() => TraceCursorMode::Single,
            None => TraceCursorMode::Page,
        };
        let query = match cursor_payload.as_ref() {
            Some(payload) => workflow::TraceContentQuery {
                locator: locator.clone(),
                index: (mode == TraceCursorMode::Single).then_some(payload.message_index),
                page: (mode == TraceCursorMode::Page).then_some(payload.message_index),
                message_offset: Some(payload.byte_offset),
            },
            None => workflow::TraceContentQuery {
                locator: locator.clone(),
                index: parsed.index,
                page: parsed.page,
                message_offset: None,
            },
        };
        let page = match self.content.fetch(query).await {
            Ok(page) => page,
            Err(error) => return fetch_trace_error(&error),
        };
        if let Some(payload) = cursor_payload.as_ref() {
            if page.total != payload.total {
                return TypedToolResult::error(format!(
                    "workflow_fetch_trace: cursor archive changed (expected total {}, got {})",
                    payload.total, page.total
                ));
            }
        }
        // 预算判定：单条 8KB、单页 16KB；超限时优先给出统一续读游标。
        let mut truncated = page.truncated;
        let mut next_page = page.next_page;
        let mut next_cursor = None;
        let mut kept = Vec::new();
        let mut used = 0usize;
        let mut first = true;
        for mut message in page.messages {
            let base_offset = if first {
                cursor_payload
                    .as_ref()
                    .map(|payload| payload.byte_offset)
                    .unwrap_or(0)
            } else {
                0
            };
            first = false;
            let mut single_cut = None;
            if message.text.len() > TRACE_SINGLE_MESSAGE_LIMIT {
                truncated = true;
                let mut boundary = TRACE_SINGLE_MESSAGE_LIMIT;
                while !message.text.is_char_boundary(boundary) {
                    boundary -= 1;
                }
                message.text.truncate(boundary);
                single_cut = Some(base_offset + boundary as u32);
            }
            let cost = message.text.len();
            if used + cost > TRACE_PAGE_LIMIT {
                truncated = true;
                // 从**未消费**的这条消息下标续读，而不是跳到固定 20 条的下一页。
                next_page = Some(message.index);
                next_cursor = Some(encode_trace_cursor(&TraceCursorPayload {
                    version: TRACE_CURSOR_VERSION,
                    locator: locator.clone(),
                    mode,
                    message_index: message.index,
                    byte_offset: base_offset,
                    total: page.total,
                }));
                break;
            }
            used += cost;
            if let Some(offset) = single_cut {
                // 单条剩余字节由游标在同一消息内继续；旧 next_page 无法表达消息内偏移。
                next_page = None;
                next_cursor = Some(encode_trace_cursor(&TraceCursorPayload {
                    version: TRACE_CURSOR_VERSION,
                    locator: locator.clone(),
                    mode,
                    message_index: message.index,
                    byte_offset: offset,
                    total: page.total,
                }));
                kept.push(message);
                break;
            }
            kept.push(message);
        }
        if next_cursor.is_none() {
            if let Some(start) = next_page {
                next_cursor = Some(encode_trace_cursor(&TraceCursorPayload {
                    version: TRACE_CURSOR_VERSION,
                    locator: locator.clone(),
                    mode: TraceCursorMode::Page,
                    message_index: start,
                    byte_offset: 0,
                    total: page.total,
                }));
            }
        }
        let mut text = format!(
            "workflow_fetch_trace: {}/{}/{} — {} of {} message(s)",
            page_result_session(&parsed),
            parsed.locator.run_id,
            parsed.locator.step_id,
            kept.len(),
            page.total
        );
        for message in &kept {
            // Tool 文本是 LLM 唯一稳定的正文通道；typed data 不能替代它。
            text.push_str(&format!(
                "\n  [{}] {}\n{}",
                message.index, message.role, message.text
            ));
        }
        if let Some(cursor) = &next_cursor {
            text.push_str(&format!("\n  next_cursor: {cursor}"));
        }
        if truncated {
            text.push('\n');
            text.push_str(&format!(
                "  truncated: true (single message cap {}B, page cap {}B; continue with next_cursor)",
                TRACE_SINGLE_MESSAGE_LIMIT, TRACE_PAGE_LIMIT
            ));
        }
        TypedToolResult::success(
            text,
            WorkflowFetchTraceResult {
                session_id: locator.session_id.to_string(),
                run_id: locator.run_id.to_string(),
                step_id: locator.step_id.to_string(),
                messages: kept
                    .into_iter()
                    .map(|message| WorkflowTraceMessageResult {
                        index: message.index,
                        role: message.role,
                        text: message.text,
                    })
                    .collect(),
                total: page.total,
                truncated,
                next_page,
                next_cursor,
            },
        )
    }
}

fn page_result_session(parsed: &WorkflowFetchTraceInput) -> String {
    parsed.locator.session_id.clone()
}

fn status_text(status: workflow::WorkflowStatus) -> &'static str {
    mapping::status_label(status)
}

/// query 回显首行的 `status(mode)` 标签。
fn mode_label_for(status: workflow::WorkflowStatus, mode: Option<workflow::ActiveMode>) -> String {
    let base = mapping::status_label(status).to_owned();
    match mode {
        Some(mode) => format!("{base}({})", mapping::mode_label(mode)),
        None => base,
    }
}

/// `workflow_update_node` 的手写 JSON Schema。
///
/// successor 的 `select` / `create` 是判别联合（`action` const），不能让
/// build.rs 把 data enum 展平成字符串枚举，因此这里显式书写。
fn evidence_refs_schema() -> Value {
    json!({
        "type": "array",
        "description": "支撑 conclusion 的 evidence 引用。",
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["locator", "kind"],
            "properties": {
                "locator": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["session_id", "run_id", "step_id", "message_index"],
                    "properties": {
                        "session_id": { "type": "string", "description": "ses_ typed id。" },
                        "run_id": { "type": "string", "description": "run_ typed id。" },
                        "step_id": { "type": "string", "description": "stp_ typed id。" },
                        "message_index": { "type": "integer", "minimum": 0, "description": "该 RunStep 成员内的消息序号（0 基）。" }
                    }
                },
                "kind": {
                    "type": "string",
                    "enum": ["tool_result", "sub_agent_output", "background_task", "user_message"],
                    "description": "证据来源类型。"
                }
            }
        }
    })
}

/// `successors` 数组：判别联合 + 字段语义。
fn successor_array_schema() -> Value {
    json!({
        "type": "array",
        "description": "complete 且非 CompleteNode 时至少一个。多个 successor 表示并行激活；同一批 create 之间不得互相引用 next_node_id；本次未列出的旧出口边将被标记 skipped。select 直接引用既有直接后继；create 由系统生成新节点真实 wnd_ id，并在同一原子提交中接到既有 next_node_id。",
        "items": successor_item_schema()
    })
}

fn successor_item_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["target", "reason"],
        "properties": {
            "target": {
                "description": "出口目标：select 选择既有直接后继，create 创建新节点后接到既有节点。",
                "oneOf": [select_target_schema(), create_target_schema()]
            },
            "reason": {
                "type": "string",
                "description": "为何进入该后继；必填非空，并说明它如何推进用户目标。"
            }
        }
    })
}

fn select_target_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action", "node_id"],
        "properties": {
            "action": { "const": "select", "description": "选择既有直接后继。" },
            "node_id": {
                "type": "string",
                "description": "当前节点已有的直接后继 wnd_ id；从 workflow_query 的 successors 原样复制，不得是本批 create 生成的新节点。"
            }
        }
    })
}

fn create_target_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action", "node", "next_node_id"],
        "properties": {
            "action": { "const": "create", "description": "创建新节点并由系统生成真实 wnd_ id。" },
            "next_node_id": {
                "type": "string",
                "description": "新节点之后的既有直接后继 wnd_ id；必须在本次调用前已存在、不在本批 create 中，且最终能到达 done。"
            },
            "node": new_successor_node_schema()
        }
    })
}

fn new_successor_node_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["node_kind", "description", "completion_criteria"],
        "properties": {
            "node_kind": {
                "type": "string",
                "enum": ["work", "confirm"],
                "description": "create 只允许 work / confirm；complete（done）唯一且不可创建。"
            },
            "role": {
                "type": "string",
                "enum": ["planner", "explorer", "architect", "implementer", "verifier", "reviewer"],
                "description": "node_kind=work 时必填（六选一）；node_kind=confirm 时禁止传。"
            },
            "description": {
                "type": "string",
                "description": "节点要做什么 / 确认什么；必填非空。"
            },
            "completion_criteria": {
                "type": "string",
                "description": "完成判定标准；必填非空。"
            }
        },
        "allOf": [
            {
                "if": {
                    "properties": { "node_kind": { "const": "work" } },
                    "required": ["node_kind"]
                },
                "then": { "required": ["role"] }
            },
            {
                "if": {
                    "properties": { "node_kind": { "const": "confirm" } },
                    "required": ["node_kind"]
                },
                "then": { "not": { "required": ["role"] } }
            }
        ]
    })
}

fn node_update_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "goal": {
                "type": "string",
                "description": "本次调用意图，仅用于 TUI 卡片标题展示，不参与校验。"
            },
            "workflow_id": {
                "type": "string",
                "description": "可选；省略时由系统解析当前唯一 Active Workflow。"
            },
            "node_id": {
                "type": "string",
                "description": "可选；省略时由系统解析当前唯一服务节点；多 Active work 时先 serve。"
            },
            "action": {
                "type": "string",
                "enum": ["complete", "serve", "redispatch", "fail"],
                "description": "节点动作。complete 完成节点并提交出口决定；serve 在多 Active work 中指定当前服务节点；redispatch 重试同一工作（attempt+1）；fail 进入 Replanning。"
            },
            "completion_scope": {
                "type": "string",
                "enum": ["node", "workflow"],
                "description": "仅 complete 有效。缺省 node 只完成该节点；workflow 仅在用户目标整体交付且图未被拆分时原子收口。"
            },
            "conclusion": {
                "type": "string",
                "description": "本次推进的结论或失败原因；必须能独立支撑后续决策。"
            },
            "evidence_refs": evidence_refs_schema(),
            "resolved_revision": {
                "type": "integer",
                "minimum": 0,
                "description": "仅 completion_scope=workflow 必填：本次收口对应的当前目标 revision；从 workflow_query.objective_revision 原样复制。缺少或过期将被拒绝。"
            },
            "supersedes": {
                "type": "array",
                "items": { "type": "string" },
                "description": "本次产出取代的同图已完成旧节点 wnd_ id；只引用已完成节点，空或省略表示不取代。"
            },
            "successors": successor_array_schema()
        }
    })
}

/// 入口校验：typed id 形状与 successor 形状。
///
/// 图可达性（next_node_id 必须既有、未列旧边跳过等）仍由领域 backend 裁决；
/// 这里只保证畸形输入不会以“修正后的假 id”进入领域。
fn validate_node_update_input(parsed: &WorkflowNodeUpdateInput) -> Result<(), String> {
    let successors = parsed.successors.as_deref().unwrap_or_default();
    let malformed = std::iter::once(&parsed.node_id)
        .chain(
            successors
                .iter()
                .flat_map(|successor| match &successor.target {
                    WorkflowSuccessorTargetInput::Select { node_id } => vec![node_id],
                    WorkflowSuccessorTargetInput::Create { next_node_id, .. } => vec![next_node_id],
                }),
        )
        .chain(parsed.supersedes.as_deref().unwrap_or_default().iter())
        .filter(|raw| raw.starts_with("wnd_"))
        .find(|raw| workflow::NodeId::parse(raw).is_err());
    if let Some(raw) = malformed {
        return Err(format!(
            "malformed node id `{raw}`; do not repair or remap it manually—call workflow_query, copy the exact wnd_ id verbatim. For example: {SELECT_EXAMPLE}"
        ));
    }
    for successor in successors {
        if successor.reason.trim().is_empty() {
            return Err(format!(
                "successor reason must be non-empty; explain why this successor advances the goal. For example: {SELECT_EXAMPLE}"
            ));
        }
        match &successor.target {
            WorkflowSuccessorTargetInput::Select { node_id } => {
                if node_id.trim().is_empty() {
                    return Err(format!(
                        "select successor requires a non-empty node_id copied from workflow_query. For example: {SELECT_EXAMPLE}"
                    ));
                }
            }
            WorkflowSuccessorTargetInput::Create { node, next_node_id } => {
                if next_node_id.trim().is_empty() {
                    return Err(format!(
                        "create successor requires a non-empty next_node_id of an existing node. For example: {CREATE_EXAMPLE}"
                    ));
                }
                if node.description.trim().is_empty() {
                    return Err(format!(
                        "create successor requires a non-empty node.description. For example: {CREATE_EXAMPLE}"
                    ));
                }
                if node.completion_criteria.trim().is_empty() {
                    return Err(format!(
                        "create successor requires a non-empty node.completion_criteria. For example: {CREATE_EXAMPLE}"
                    ));
                }
                match node.node_kind {
                    WorkflowNodeKindInput::Work => {
                        if node.role.is_none() {
                            return Err(format!(
                                "node_kind=work requires role (planner/explorer/architect/implementer/verifier/reviewer). For example: {CREATE_EXAMPLE}"
                            ));
                        }
                    }
                    WorkflowNodeKindInput::Confirm => {
                        if node.role.is_some() {
                            return Err(format!(
                                "node_kind=confirm forbids role; move the business work into a separate work node. For example: {CREATE_EXAMPLE}"
                            ));
                        }
                    }
                    WorkflowNodeKindInput::Complete => {
                        return Err(format!(
                            "create only allows node_kind=work or confirm; done is unique and cannot be created. For example: {CREATE_EXAMPLE}"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// 成功文本里的 `selected` / `created` 行（创建项含真实 id → next）。
fn planned_successor_lines(
    successors: &[workflow::SuccessorDecision],
) -> (Vec<String>, Vec<String>) {
    let mut selected = Vec::new();
    let mut created = Vec::new();
    for successor in successors {
        match successor {
            workflow::SuccessorDecision::Select { node_id, .. } => {
                selected.push(node_id.to_string());
            }
            workflow::SuccessorDecision::Create {
                node, next_node_id, ..
            } => created.push(format!("{}→{}", node.node_id, next_node_id)),
        }
    }
    (selected, created)
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// `workflow_update_node`
pub struct WorkflowNodeUpdateTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowNodeUpdateTool {
    type Output = WorkflowNodeUpdateResult;

    fn name(&self) -> &str {
        "workflow_update_node"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_update_node("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_update_node(lang))
    }
    fn input_schema(&self) -> Value {
        node_update_input_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowNodeUpdateResult::data_schema()
    }
    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowNodeUpdateInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!(
                    "workflow_update_node: invalid input: {error}"
                ));
            }
        };
        if let Err(error) = validate_node_update_input(&parsed) {
            return TypedToolResult::error(format!("workflow_update_node: {error}"));
        }
        let action = match parsed.action {
            crate::domain::types::workflow::WorkflowNodeActionInput::Complete => {
                match parsed.completion_scope {
                    Some(
                        crate::domain::types::workflow::WorkflowCompletionScopeInput::Workflow,
                    ) => workflow::NodeAction::CompleteWorkflow,
                    None
                    | Some(crate::domain::types::workflow::WorkflowCompletionScopeInput::Node) => {
                        workflow::NodeAction::Complete
                    }
                }
            }
            crate::domain::types::workflow::WorkflowNodeActionInput::Serve => {
                workflow::NodeAction::Serve
            }
            crate::domain::types::workflow::WorkflowNodeActionInput::Redispatch => {
                workflow::NodeAction::Redispatch
            }
            crate::domain::types::workflow::WorkflowNodeActionInput::Fail => {
                workflow::NodeAction::Fail
            }
        };
        let successors = mapping::successors_from_input(&parsed.successors);
        let (selected, created) = planned_successor_lines(&successors);
        let created_targets: Vec<String> = successors
            .iter()
            .filter_map(|decision| match decision {
                workflow::SuccessorDecision::Create { node, .. } => Some(node.node_id.to_string()),
                workflow::SuccessorDecision::Select { .. } => None,
            })
            .collect();
        let workflow_id = match resolve_workflow_id(&self.backend, &parsed.workflow_id) {
            Ok(id) => id,
            Err(error) => return TypedToolResult::error(format!("workflow_update_node: {error}")),
        };
        let node_id = match resolve_node_id(&self.backend, &workflow_id, &parsed.node_id) {
            Ok(id) => id,
            Err(error) => return TypedToolResult::error(format!("workflow_update_node: {error}")),
        };
        let command = UpdateNodeCommand {
            workflow_id,
            node_id: workflow::NodeId::new(&node_id),
            action,
            conclusion: parsed.conclusion,
            evidence_refs: mapping::evidence_refs_from_input(&parsed.evidence_refs),
            successors,
            resolved_revision: parsed.resolved_revision,
            supersedes: parsed
                .supersedes
                .unwrap_or_default()
                .iter()
                .map(workflow::NodeId::new)
                .collect(),
        };
        match self.backend.node_update(command).await {
            Ok(data) => {
                let mut text = format!(
                    "workflow_update_node: {} is {}\nselected: {}\ncreated: {}",
                    data.node_id,
                    mapping::node_status_label(data.node_status),
                    join_or_none(&selected),
                    join_or_none(&created)
                );
                let mut chosen: Vec<String> = selected.clone();
                chosen.extend(created_targets);
                chosen.extend(data.activated_node_ids.iter().map(ToString::to_string));
                let mut skipped = Vec::new();
                let mut active_work = Vec::new();
                if let Ok(detail) = self
                    .backend
                    .query(workflow::QueryWorkflowQuery {
                        workflow_id: data.workflow_id.clone(),
                        include_facts: false,
                    })
                    .await
                {
                    skipped.extend(detail.nodes.iter().filter_map(|node| {
                        (node.status == workflow::NodeStatus::Skipped)
                            .then_some(node.node_id.to_string())
                    }));
                    // 当前节点 exits 中未被选中 / 创建 / 激活的目标即被跳过的分支。
                    skipped.extend(
                        detail
                            .nodes
                            .iter()
                            .filter(|node| node.node_id == data.node_id)
                            .flat_map(|node| node.successors.iter())
                            .map(|decision| decision.target_node_id().to_string())
                            .filter(|target| !chosen.contains(target)),
                    );
                    active_work = detail
                        .nodes
                        .iter()
                        .filter(|node| {
                            node.kind == workflow::NodeKind::Work
                                && node.status == workflow::NodeStatus::Active
                        })
                        .map(|node| node.node_id.to_string())
                        .collect();
                }
                skipped.sort();
                skipped.dedup();
                text.push_str(&format!(
                    "\nskipped: {}\nactive: {}\n{}",
                    join_or_none(&skipped),
                    join_or_none(&active_work),
                    if active_work.len() > 1 {
                        "多个 Active work：先 action=serve 选择节点，再派发 Agent"
                    } else {
                        "新建节点与激活节点使用以上真实 id；无 work 时不得派发 Agent"
                    }
                ));
                TypedToolResult::success(text, mapping::node_update_result(data))
            }
            Err(error) => business_error(&error),
        }
    }
}

/// `workflow_replan`
pub struct WorkflowReplanTool {
    pub backend: Arc<dyn WorkflowToolBackend>,
}

#[async_trait]
impl TypedTool for WorkflowReplanTool {
    type Output = WorkflowReplanResult;

    fn name(&self) -> &str {
        "workflow_replan"
    }
    fn description(&self) -> &str {
        share::i18n::tools::workflow::workflow_replan("en")
    }
    fn description_for(&self, lang: &str) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(share::i18n::tools::workflow::workflow_replan(lang))
    }
    fn input_schema(&self) -> Value {
        WorkflowReplanInput::data_schema()
    }
    fn data_schema(&self) -> Value {
        WorkflowReplanResult::data_schema()
    }
    fn is_concurrency_safe(&self) -> bool {
        false
    }

    async fn call(
        &self,
        input: Value,
        _ctx: &ToolExecutionContext,
    ) -> TypedToolResult<Self::Output> {
        let parsed: WorkflowReplanInput = match serde_json::from_value(input) {
            Ok(value) => value,
            Err(error) => {
                return TypedToolResult::error(format!("workflow_replan: invalid input: {error}"));
            }
        };
        let parsed_new_nodes = parsed.new_nodes.unwrap_or_default();
        let (new_definitions, new_node_ids) = mapping::nodes_from_input(&parsed_new_nodes);
        let entry_node_ids = parsed
            .entry_indexes
            .iter()
            .filter_map(|index| new_node_ids.get(*index).cloned())
            .collect::<Vec<_>>();
        let workflow_id = match resolve_workflow_id(&self.backend, &parsed.workflow_id) {
            Ok(id) => id,
            Err(error) => return TypedToolResult::error(format!("workflow_replan: {error}")),
        };
        let command = ReplanWorkflowCommand {
            workflow_id,
            boundary: mapping::boundary_from_input(&parsed.boundary),
            new_nodes: new_definitions,
            new_edges: mapping::edges_from_indexes(&parsed.new_edges, &new_node_ids),
            entry_node_ids,
            rejoin_edges: mapping::rejoin_edges_from_input(&parsed.rejoin_edges, &new_node_ids),
            pending_rewrites: mapping::pending_rewrites_from_input(&parsed.pending_rewrites),
        };
        match self.backend.replan(command).await {
            Ok(data) => {
                let text = format!(
                    "workflow_replan: {} resumed ({} entry activated)",
                    data.workflow_id,
                    data.activated_node_ids.len()
                );
                TypedToolResult::success(text, mapping::replan_result(data))
            }
            Err(error) => business_error(&error),
        }
    }
}
