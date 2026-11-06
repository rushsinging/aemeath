//! D1 默认最小图（#2160）：`plan → done`。
//!
//! `workflow.enabled=true` 时，Session 开始 / resume / clear 后若没有任何候选
//! Workflow，Runtime 经既定 `create` 写入口建这张最小图——它仍走 Kernel 校验，
//! 不是特殊旁路。plan 节点完成后由 D2 简单出口一次收口整个 Workflow。
//!
//! 节点 id 由调用方生成（typed id 由 Runtime 的 id 生成器负责），本模块只负责
//! 结构与语义：root 是 Planner 角色的 Work 节点，唯一后继是 Complete 节点。

use super::tool_data::CreateWorkflowSpec;
use super::{EdgeDefinition, NodeDefinition, NodeId, NodeKind, Role};

/// 构造最小图提案。
pub fn minimal_plan_spec(
    name: impl Into<String>,
    objective: impl Into<String>,
    plan_node_id: NodeId,
    complete_node_id: NodeId,
) -> CreateWorkflowSpec {
    CreateWorkflowSpec {
        name: name.into(),
        objective: objective.into(),
        root_node_id: plan_node_id.clone(),
        nodes: vec![
            NodeDefinition {
                node_id: plan_node_id.clone(),
                kind: NodeKind::Work,
                role: Some(Role::Planner),
                description: "拆解任务并给出计划".to_owned(),
                completion_criteria: None,
            },
            NodeDefinition {
                node_id: complete_node_id.clone(),
                kind: NodeKind::Complete,
                role: None,
                description: "收口整个 Workflow".to_owned(),
                completion_criteria: None,
            },
        ],
        edges: vec![EdgeDefinition {
            from_node_id: plan_node_id,
            to_node_id: complete_node_id,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Kernel, NodeId, WorkflowDefinition};

    fn nid(name: &str) -> NodeId {
        // 与聚合入口的输入归一使用同一函数，保证 fixture 与调用方一致。
        NodeId::new(name)
    }

    #[test]
    fn minimal_plan_spec_passes_kernel() {
        let spec = minimal_plan_spec("plan", "ship it", nid("plan"), nid("done"));
        let definition = WorkflowDefinition {
            name: spec.name.clone(),
            objective: spec.objective.clone(),
            root_node_id: spec.root_node_id.clone(),
            nodes: spec.nodes.clone(),
            edges: spec.edges.clone(),
        };
        Kernel::validate(&definition).expect("minimal graph must satisfy kernel invariants");
        assert_eq!(spec.root_node_id, nid("plan"));
        assert_eq!(spec.nodes[0].role, Some(Role::Planner));
        assert_eq!(spec.nodes[1].kind, NodeKind::Complete);
        assert_eq!(spec.edges.len(), 1);
    }
}
