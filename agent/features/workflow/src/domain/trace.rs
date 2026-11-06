//! 节点工作索引（执行轨迹）领域类型（#2160 §15.9）。
//!
//! 索引是**派生数据**：以 append-only journal 记录事件，读取时重放成快照。
//! 丢索引不丢事实（canonical 存档是真相源），索引缺失可由 `rebuild` 重建。
//!
//! 不变量：
//! - 索引写入 fail-open（调用方 warn，不阻断 Run）；
//! - 索引**NEVER** 进入 prompt 常驻内容，只在 Tool 调用时返回；
//! - 指向已清理内容 MUST 显式返回「已清理」，不返回空。

use serde::{Deserialize, Serialize};

use super::NodeId;

/// 一次 RunStep 的定位（canonical 存档单元）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StepSpan {
    pub session_id: String,
    pub run_id: String,
    pub step_id: String,
    /// 该 Step 成员内的消息条数（回查时用于分页提示；未知为 None）。
    pub message_count: Option<u32>,
}

/// attempt 生命周期状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    /// 已开段，尚未收口（重派会覆盖草稿，旧 attempt 过程留档）。
    #[default]
    Opened,
    Completed,
    Failed,
    /// 被重派取代（同节点新 attempt）。
    Abandoned,
}

/// 单个节点 attempt 的轨迹快照（由事件重放得到）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeAttemptTrace {
    pub workflow_id: String,
    pub node_id: NodeId,
    pub attempt: u32,
    pub state: AttemptState,
    pub spans: Vec<StepSpan>,
    pub sub_run_ids: Vec<String>,
    pub artifact_paths: Vec<String>,
    /// 结论正文（main 提交的终稿；草稿阶段可为空）。
    pub conclusion: Option<String>,
    pub opened_at: String,
    pub closed_at: Option<String>,
    /// canonical 存档所属 project 目录段（回查定位所需）。
    pub project_dir: Option<String>,
}

impl Default for NodeAttemptTrace {
    fn default() -> Self {
        Self {
            workflow_id: String::new(),
            node_id: NodeId::new(""),
            attempt: 0,
            state: AttemptState::default(),
            spans: Vec::new(),
            sub_run_ids: Vec::new(),
            artifact_paths: Vec::new(),
            conclusion: None,
            opened_at: String::new(),
            closed_at: None,
            project_dir: None,
        }
    }
}

/// journal 事件（append-only；读取时按序重放）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TraceEvent {
    /// 节点 attempt 开段（run 启动 / 节点激活）。
    SegmentOpened {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        /// main 侧写入时可能尚无 run 上下文（由 runtime 后续补充 SpanAdded）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_dir: Option<String>,
    },
    /// 新增一个已提交 Step（main 侧）。
    SpanAdded {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        span: StepSpan,
    },
    /// sub run 归属绑定（D6 落盘完成后写入）。
    SubRunBound {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        sub_run_id: String,
    },
    /// 节点 attempt 收口（成功 / 失败）。
    AttemptClosed {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        state: AttemptState,
        at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conclusion: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        artifact_paths: Vec<String>,
    },
    /// 重派取代旧 attempt。
    AttemptAbandoned {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        at: String,
    },
    /// 统一清理后标注（行不删除）。
    Dangling {
        workflow_id: String,
        node_id: NodeId,
        attempt: u32,
        at: String,
    },
}

impl TraceEvent {
    pub fn workflow_id(&self) -> &str {
        match self {
            Self::SegmentOpened { workflow_id, .. }
            | Self::SpanAdded { workflow_id, .. }
            | Self::SubRunBound { workflow_id, .. }
            | Self::AttemptClosed { workflow_id, .. }
            | Self::AttemptAbandoned { workflow_id, .. }
            | Self::Dangling { workflow_id, .. } => workflow_id,
        }
    }

    pub fn node_id(&self) -> &NodeId {
        match self {
            Self::SegmentOpened { node_id, .. }
            | Self::SpanAdded { node_id, .. }
            | Self::SubRunBound { node_id, .. }
            | Self::AttemptClosed { node_id, .. }
            | Self::AttemptAbandoned { node_id, .. }
            | Self::Dangling { node_id, .. } => node_id,
        }
    }

    pub fn attempt(&self) -> u32 {
        match self {
            Self::SegmentOpened { attempt, .. }
            | Self::SpanAdded { attempt, .. }
            | Self::SubRunBound { attempt, .. }
            | Self::AttemptClosed { attempt, .. }
            | Self::AttemptAbandoned { attempt, .. }
            | Self::Dangling { attempt, .. } => *attempt,
        }
    }
}

/// 重放事件流为 attempt 快照（按 workflow / node / attempt 分组）。
pub fn replay(events: impl IntoIterator<Item = TraceEvent>) -> Vec<NodeAttemptTrace> {
    let mut traces: Vec<NodeAttemptTrace> = Vec::new();
    let key = |trace: &NodeAttemptTrace| {
        (
            trace.workflow_id.clone(),
            trace.node_id.clone(),
            trace.attempt,
        )
    };
    for event in events {
        match event {
            TraceEvent::SegmentOpened {
                workflow_id,
                node_id,
                attempt,
                run_id: _,
                at,
                project_dir,
            } => {
                let candidate = NodeAttemptTrace {
                    workflow_id,
                    node_id,
                    attempt,
                    state: AttemptState::Opened,
                    opened_at: at,
                    project_dir,
                    ..Default::default()
                };
                if !traces.iter().any(|trace| key(trace) == key(&candidate)) {
                    traces.push(candidate);
                }
            }
            TraceEvent::SpanAdded {
                workflow_id,
                node_id,
                attempt,
                span,
            } => {
                if let Some(trace) = traces.iter_mut().find(|trace| {
                    trace.workflow_id == workflow_id
                        && trace.node_id == node_id
                        && trace.attempt == attempt
                }) {
                    trace.spans.push(span);
                }
            }
            TraceEvent::SubRunBound {
                workflow_id,
                node_id,
                attempt,
                sub_run_id,
            } => {
                if let Some(trace) = traces.iter_mut().find(|trace| {
                    trace.workflow_id == workflow_id
                        && trace.node_id == node_id
                        && trace.attempt == attempt
                }) {
                    if !trace.sub_run_ids.contains(&sub_run_id) {
                        trace.sub_run_ids.push(sub_run_id);
                    }
                }
            }
            TraceEvent::AttemptClosed {
                workflow_id,
                node_id,
                attempt,
                state,
                at,
                conclusion,
                artifact_paths,
            } => {
                if let Some(trace) = traces.iter_mut().find(|trace| {
                    trace.workflow_id == workflow_id
                        && trace.node_id == node_id
                        && trace.attempt == attempt
                }) {
                    trace.state = state;
                    trace.closed_at = Some(at);
                    trace.conclusion = conclusion;
                    trace.artifact_paths = artifact_paths;
                }
            }
            TraceEvent::AttemptAbandoned {
                workflow_id,
                node_id,
                attempt,
                at,
            } => {
                if let Some(trace) = traces.iter_mut().find(|trace| {
                    trace.workflow_id == workflow_id
                        && trace.node_id == node_id
                        && trace.attempt == attempt
                }) {
                    trace.state = AttemptState::Abandoned;
                    trace.closed_at = Some(at);
                }
            }
            TraceEvent::Dangling {
                workflow_id,
                node_id,
                attempt,
                at: _,
            } => {
                // 标注不改变 attempt 状态；读取侧据此返回「原文已清理」。
                let _ = (&workflow_id, &node_id, attempt);
            }
        }
    }
    traces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(step: &str) -> StepSpan {
        StepSpan {
            session_id: "ses_t".to_owned(),
            run_id: "run_t".to_owned(),
            step_id: step.to_owned(),
            message_count: Some(3),
        }
    }

    #[test]
    fn replay_builds_attempt_snapshot() {
        let node = NodeId::new("n1");
        let events = vec![
            TraceEvent::SegmentOpened {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                run_id: Some("run_1".to_owned()),
                at: "t0".to_owned(),
                project_dir: Some("proj".to_owned()),
            },
            TraceEvent::SpanAdded {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                span: span("stp_a"),
            },
            TraceEvent::SubRunBound {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                sub_run_id: "run_sub".to_owned(),
            },
            TraceEvent::AttemptClosed {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                state: AttemptState::Completed,
                at: "t1".to_owned(),
                conclusion: Some("done".to_owned()),
                artifact_paths: vec!["src/lib.rs".to_owned()],
            },
        ];
        let traces = replay(events);
        assert_eq!(traces.len(), 1);
        let trace = &traces[0];
        assert_eq!(trace.state, AttemptState::Completed);
        assert_eq!(trace.spans.len(), 1);
        assert_eq!(trace.sub_run_ids, vec!["run_sub".to_owned()]);
        assert_eq!(trace.conclusion.as_deref(), Some("done"));
        assert_eq!(trace.project_dir.as_deref(), Some("proj"));
        assert_eq!(trace.closed_at.as_deref(), Some("t1"));
    }

    #[test]
    fn replay_keeps_abandoned_attempts() {
        let node = NodeId::new("n1");
        let events = vec![
            TraceEvent::SegmentOpened {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                run_id: Some("run_1".to_owned()),
                at: "t0".to_owned(),
                project_dir: None,
            },
            TraceEvent::AttemptAbandoned {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 1,
                at: "t1".to_owned(),
            },
            TraceEvent::SegmentOpened {
                workflow_id: "wfl_1".to_owned(),
                node_id: node.clone(),
                attempt: 2,
                run_id: Some("run_2".to_owned()),
                at: "t2".to_owned(),
                project_dir: None,
            },
        ];
        let traces = replay(events);
        assert_eq!(traces.len(), 2);
        assert_eq!(traces[0].state, AttemptState::Abandoned);
        assert_eq!(traces[1].attempt, 2);
    }

    #[test]
    fn event_accessors_are_consistent() {
        let event = TraceEvent::SpanAdded {
            workflow_id: "wfl_1".to_owned(),
            node_id: NodeId::new("n1"),
            attempt: 3,
            span: span("stp_a"),
        };
        assert_eq!(event.workflow_id(), "wfl_1");
        assert_eq!(event.attempt(), 3);
    }
}
