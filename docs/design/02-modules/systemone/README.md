# SystemOne（支撑域）

> 层级：02-modules / systemone（模块战术设计）
> 状态：Target｜Milestone：v0.2.0

## 模块定位

SystemOne 拥有 System One 决策评分的唯一端口语言：三题型（Noul/Choice/Score）+ 校准级别。消费方（memory 重排、Skill 匹配、policy 预筛）只经 `ScoringPort` 获取校准概率分布，NEVER 感知引擎型号与传输细节。生产路径为本机 **scoring daemon**（多会话共享一份 GGUF）；服务为可选增强：不可用、超时、开关关闭时消费点静默回退原路径，NEVER 阻断主循环。

## 文档

| 文档 | 内容 |
|---|---|
| [01-systemone-scoring.md](01-systemone-scoring.md) | 三题型领域模型、ScoringPort / CalibrationPort、场景接入、校准子系统、吸收项映射、审计与 Rust 化演进、验收口径 |
| [02-kev-deployment.md](02-kev-deployment.md) | 模型产物与 scoring 目录、校准与观测回路（含 legacy HTTP 部署历史参考） |
| [03-event-stream.md](03-event-stream.md) | 可复盘评分事件流：按日 append-only 全量现场；对照 Memory 事件流；无报告面 |
| [04-scoring-daemon.md](04-scoring-daemon.md) | 本机 scoring daemon（#1935）：UDS、惰性拉起、退役进程内 embedded、协议与交付拆分 |

## 任务追踪中的职责

[自动任务追踪](../task/03-automatic-tracking.md)可单独启用候选评分场景。Runtime 提供有来源的候选目标、归属和状态，SystemOne 通过 `ScoringPort` 返回分布。无可靠候选时保留不确定结果。只启用此场景也应能装配评分端口。关闭 Task 不影响其他评分场景。独立轻量 LLM 可在完全没有 SystemOne 的环境下承担提取和判断。

## 相关文档

- 实测与选型依据：`../../../../eval/system-one/REPORT.md`
- Memory 事件流对照：[../memory/06-event-stream.md](../memory/06-event-stream.md)
- 工程守则：[../../03-engineering/README.md](../../03-engineering/README.md)
- Issue：[#1935](https://github.com/rushsinging/aemeath/issues/1935)

## 修改历史

| 日期 | 变更 |
|---|---|
| 2026-10-12 | 补 04-scoring-daemon；生产路径改为本机 daemon，退役进程内 embedded（#1935） |
| 2026-10-10 | 文档表补 02/03；增加可复盘评分事件流与 Memory 对照链接 |
| 2026-10-03 | 初稿：三题型端口、kev 单引擎接入、校准子系统最小版、Rust 化三步演进 |
