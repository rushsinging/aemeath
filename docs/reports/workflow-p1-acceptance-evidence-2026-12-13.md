# Workflow P1（#2162）真模型 L4/L5 验收证据

- 日期：2026-12-13
- 二进制：`/tmp/aemeath-2160/bin/aemeath`（工作区未提交改动编译）
- Session：`01a26dae-39fa-72e4-a9c7-0de409ddd67b`
- Workflow：`wfl_09GaMBLq7TG`
- 模型：`DeepSeek/deepseek-flash`
- 运行方式：`AEMEATH_WORKFLOW_ENABLED=1 aemeath -q --yolo`

## 1. 场景

用户提示词：

> 请回答 1+1 等于几，并按当前 workflow 规则完成收口。

运行日志：`/tmp/aemeath-p1c.log`

## 2. 工具链证据

```text
[tool:workflow_query]
workflow_query: wfl_09GaMBLq7TG [active(executing)]
objective_revision: 0
  wnd_09GaMBLq7TE active planner — 拆解任务并给出计划
  wnd_09GaMBLq7TF pending — 收口整个 Workflow

[tool:workflow_update_node]
workflow_update_node: wnd_09GaMBLq7TE is completed
selected: none
created: none
skipped: none
active: none

[tool:workflow_query]
workflow_query: wfl_09GaMBLq7TG [completed]
objective_revision: 0
resolution: revision 0 — ... 最小图（planner→done）的唯一目标已交付 ...
  wnd_09GaMBLq7TE completed planner — 拆解任务并给出计划
  wnd_09GaMBLq7TF completed — 收口整个 Workflow
```

## 3. 持久化实体

`~/.aemeath/state/workflows/entities/wfl_09GaMBLq7TG.json`：

```json
{
  "status": "completed",
  "active_mode": null,
  "resolution": {"revision": 0, "summary": "..."},
  "node_entries": [
    {"node_id": "wnd_09GaMBLq7TE", "status": "completed"},
    {"node_id": "wnd_09GaMBLq7TF", "status": "completed"}
  ]
}
```

验证命令：

```bash
jq '{workflow_id,status,active_mode,resolution,nodes:[.node_entries[]|{node_id,status}]}' \
  ~/.aemeath/state/workflows/entities/wfl_09GaMBLq7TG.json
```

## 4. 验收结论

- 无 Inactive 候选时 Runtime 自动创建 `plan→done` 最小图：通过。
- 一次 `workflow_update_node` 变更即完成 planner + done + Workflow：通过。
- `resolution` 绑定 `revision 0`：通过。
- 非对话 Run 不建图：由 `workflow_autostart` 单测覆盖。
- `workflow.enabled=false` 兼容：由现有开关测试覆盖。

## 5. 本轮发现并修复的缺陷

1. Executing 提醒没有明确 D2 一次收口路径，模型容易先做 node-scope complete。
   - 修复：提醒明确“最小 plan→done 且目标已完成时，直接 `completion_scope=workflow` 一次收口”。
2. 后端未强制 node-scope complete 必须提供完整 successors，空 successors 会留下 done 永久 Active。
   - 修复：`node_update` 在推进前拒绝空 successors，错误文本直接引导最小图使用 `completion_scope=workflow`。
