# Workflow P0（#2161）设计文档验收证据

- 日期：2026-12-13
- 基线：`feat/2160-workflow-foundations` @ `86af9c23e`
- 设计真相源：`docs/design/02-modules/workflow/01-workflow-design.md`
- 索引：`docs/design/02-modules/workflow/README.md`

## 1. 验收要求 → 文档锚点

| #2161 要求 | 落地章节 | 证据 |
|---|---|---|
| Runtime ↔ Workflow 职责线 | §1.1 Runtime / §1.2 LLM / §1.3 Workflow | `rg -n '^### 1\\.[123] ' docs/design/02-modules/workflow/01-workflow-design.md` |
| Runtime 默认建 `plan→done` 最小图 | §2.1 创建 | 同上，`### 2.1` |
| Selecting 状态约束与工具硬拒绝 | §2.2 WorkflowStatus 与 ActiveMode | `### 2.2`（含 `SessionWorkflowMode`、放行列表、持久化说明） |
| 终态实体放开检索 | §2.3 Session reset、§5.2/§5.3 | `### 2.3`、`### 5.2`、`### 5.3` |
| D2 最小图原子收口 | §2.2 简单出口 | `简单出口（D2` 段落 |
| D3 main 固定 Profile 白名单 | §11.1、§15.3 | `### 11.1`、`### 15.3` |
| D4 草稿管道与 attempt | §6.3、§15.4 | `### 6.3`、`### 15.4` |
| D5 两级上下文与区段感知 compact | §4.4、§15.5 | `### 4.4`、`### 15.5` |
| D6 sub run 落盘与 TUI 下钻边界 | §15.6 | `### 15.6` |
| Q7 workflow adaptor（Agent schema 零改动） | §15.4 | Q7 段落 |
| 跨 workflow 检索与回查不需 replan | §5.9、§15.7 | `### 5.9`、`### 15.7` |
| 回退策略与搁置项 | §15.8/§15.9 与文末分期表 | `rg -n '搁置|回退|分期' ...` |
| README 索引同步 | `docs/design/02-modules/workflow/README.md` | 文首“唯一设计真相源”与文档列表 |

## 2. 复核命令

```bash
cd /Users/guoyuqi/.agents/worktrees/aemeath/feat-2160-workflow-foundations
rg -n '^#{2,4} ' docs/design/02-modules/workflow/01-workflow-design.md
rg -n 'SessionWorkflowMode|Selecting|简单出口（D2|D3|D4|D5|D6|Q7|回查|replan' \
  docs/design/02-modules/workflow/01-workflow-design.md
sed -n '1,80p' docs/design/02-modules/workflow/README.md
git log -1 --oneline
```

## 3. 结果

- 要求项全部能在设计真相源中定位到独立章节，不再存在旧版“六 Tool / 五状态 / Node Role 暂缓”与 #2160 D1–D6 并存的冲突口径。
- README 已将 `01-workflow-design.md` 标为 Workflow 模块唯一设计真相源。
- `git diff --check` 通过；该报告随代码分支提交，可在 PR #2219 中复核。

## 4. 剩余动作

- P0 属文档轴，代码验收完成后由主 Issue #2160 统一关闭；本报告作为关闭前的文档证据。
