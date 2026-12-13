# Workflow P2/P3/P4 真模型验收证据

- 日期：2026-12-13
- 模型：`DeepSeek/deepseek-flash`
- 运行方式：`AEMEATH_WORKFLOW_ENABLED=1 aemeath -q --yolo`
- 工作区：`/tmp/aemeath-p4-workspace`

## 1. P2（#2163）sub run 落盘与枚举隔离

- 父 Session：`01a26dbf-e20c-7a11-be23-683756248f17`
- Sub Session：`ses_09Gbl5zD5Wa`
- Sub dataset：
  `~/.aemeath/state/session/669830f9eede53dc/subruns/01a26dbf-e20c-7a11-be23-683756248f17/ses_09Gbl5zD5Wa.dataset/`
- 普通 session 枚举（`aemeath sessions --json`）只返回父 session，未返回 sub session。
- sub 消息流包含 `Write`/`Bash` 工具调用，说明 canonical 落盘包含完整过程。

### TUI 下钻实现（2026-12-13 补齐）

- sub session id 已从 runtime 贯通到 `SubRunIdentityView` / `TuiSubRunIdentity` / `ToolCall`。
- SDK 新增只读 `AgentClient::load_subrun_history`，runtime 通过
  `SessionManagementPort::load_subrun_for_project` 读取 canonical subrun。
- TUI 新增 `Ctrl+O`：打开最近一次 Agent 调用对应的 sub run 只读消息列表；
  `↑/↓` 滚动，`Enter/Esc` 关闭。
- L4 场景测试：
  `apps/cli/src/tui/app/scenario_tests/agent_activity.rs::child_progress_attaches_to_parent_agent_block_without_leaking_into_main_timeline`
  断言 `Ctrl+O` 产生 `LoadSubRunHistory { sub_run_id }`，加载后打开只读 dialog。
- 仍需一次人工 TUI L5 目视验收（真实终端中按 Ctrl+O 查看完整消息流）。

验证命令：

```bash
cd /tmp/aemeath-p4-workspace
/tmp/aemeath-2160/bin/aemeath sessions --json | jq '.[].id'
find ~/.aemeath/state/session/669830f9eede53dc/subruns -maxdepth 3 -type f | head
```

## 2. P3（#2164）agent 结论、草稿与归属

Workflow：`wfl_09Gbjcjjy2k`（completed）

实现节点 `wnd_09GbkV7uZJA`：

- `attempt=1`
- `draft` 保存 coder-ds 的完整结论（含文件内容与测试输出）
- `evidence_refs` 数量 = 1
- final `conclusion` 由 main 显式提交，采纳/改写子代理草稿

实体证据：

```bash
jq '.node_entries[] | {node_id,status,attempt,has_draft:(.draft!=null),evidence:(.evidence_refs|length)}' \
  ~/.aemeath/state/workflows/entities/wfl_09Gbjcjjy2k.json
```

## 3. P4（#2165）main 禁写固定 Profile

### Main 工具调用统计

```json
{"workflow_update_node":4,"Read":4,"workflow_query":3,"ToolSearch":4,"Bash":2,"workflow_update":1,"Glob":1,"Agent":1}
```

- main 成功路径只有 `Read` / `Glob` / `Agent` / `workflow_*`。
- `Bash` 调用被固定 Profile 拒绝：`Tool is not present in the catalog`，未执行。
- 无 `Write` / `Edit` 调用。

### Sub 工具调用统计

```json
{"Bash":3,"Write":2}
```

全部写入与测试执行由 `coder-ds` sub run 完成。

### 交付物独立复核

```text
calc.py       226 bytes   add(a,b) / sub(a,b)
test_calc.py 1011 bytes   8 个 unittest 用例
```

独立执行：

```bash
cd /tmp/aemeath-p4-workspace
python3 -m unittest -v
# Ran 8 tests in 0.000s
# OK
```

## 4. 本轮发现并修复的生命周期缺陷

非最小图中，done 节点（CompleteNode）按设计禁止 successors，但旧校验对 node-scope complete 一律要求非空 successors，导致：

- done 节点无法完成；
- `workflow_update(complete)` 因 done 无 conclusion 被拒；
- Workflow 无法收口。

修复：

- CompleteNode 完成允许空 successors，同时禁止提交 successors；
- 非 CompleteNode 的 node-scope complete 仍必须提交完整出口集合；
- 工具描述同步说明 CompleteNode 例外。

验证：workflow 单测 145 passed，真模型任务最终 `workflow_update: completed`。
