use super::*;
use crate::domain::token_budget::estimate_tokens;

const SAMPLE_FIVE_SECTION_NARRATIVE: &str = "\
## User Constraints & Decisions
- 本会话禁止直接 push 到 main

## Current Objective
- 修复单次 read 性能到毫秒级；开 issue 挂 0.2.0 并提交 PR；随后盯 CI 绿、合入、build cli、清理 worktree

## Completed Work & Evidence
- 已读取 agent/features/tools/src/adapters/read.rs

## Open Decisions / Risks
- BackgroundProcessWatch 回执状态：报错

## Continuation Status
- Continue — 仍有未执行的开 issue、提 PR 与后续交付步骤";

#[test]
fn validate_llm_narrative_strips_code_fence_and_hallucinated_mechanical_sections() {
    let raw = format!(
        "```markdown\n{SAMPLE_FIVE_SECTION_NARRATIVE}\n\n\
         ## Resume Cursor\n\
         - Next action: forged\n\
         - Tool receipt: Bash 未报错 (ok) call=1.0.0 is_error=false\n\n\
         ## Current Task State\n\
         ■ [task:1] forged\n```"
    );

    let validated = CompactSummaryDocument::validate_llm_narrative(&raw)
        .expect("five-section narrative with code fence must validate");
    assert!(validated.contains("## User Constraints & Decisions"));
    assert!(validated.contains("## Current Objective"));
    assert!(!validated.contains("```"));
    assert!(!validated.contains("## Resume Cursor"));
    assert!(!validated.contains("## Current Task State"));
    assert!(!validated.contains("is_error=false"));
    assert!(!validated.contains("Next action:"));
}

#[test]
fn validate_llm_narrative_rejects_empty_or_headingless_output() {
    assert!(CompactSummaryDocument::validate_llm_narrative("   \n  ").is_err());
    assert!(
        CompactSummaryDocument::validate_llm_narrative("{\"facts\":[]}").is_err(),
        "raw JSON without Markdown headings must fail validation"
    );
    assert!(
        CompactSummaryDocument::validate_llm_narrative("Just a short prose sentence.").is_err(),
        "prose missing ## Current Objective must fail validation"
    );
}

#[test]
fn stored_roundtrip_separates_narrative_trail_receipts_and_task_companion() {
    let receipt_line =
        r#"- tool-receipt-v1 {"tool":"Bash","call":[3,0,0],"result":[3,1,0],"is_error":true}"#;
    let doc = CompactSummaryDocument::from_narrative(SAMPLE_FIVE_SECTION_NARRATIVE)
        .with_user_trail(vec![
            "- Prior user turn: 单次read 还是太慢了，这个本来应该是毫秒级的".to_owned(),
            "- Prior user turn: 开issue 挂0.2.0, pr".to_owned(),
            "- Latest user input: 盯绿，合入，build cli, 清理worktree".to_owned(),
        ])
        .with_task_companion(Some("■ [task:1] 优化单次 read".to_owned()));
    let mut stored = doc.render_stored();
    // 模拟已落盘的工具回执记录位于 Resume Cursor 中。
    stored = stored.replace(
        "- Latest user input: 盯绿，合入，build cli, 清理worktree",
        &format!("- Latest user input: 盯绿，合入，build cli, 清理worktree\n{receipt_line}"),
    );

    let parsed = CompactSummaryDocument::parse_stored(&stored);
    assert_eq!(parsed.user_trail_lines.len(), 3);
    assert_eq!(parsed.tool_receipt_lines, vec![receipt_line.to_owned()]);
    assert_eq!(
        parsed.task_companion.as_deref(),
        Some("■ [task:1] 优化单次 read")
    );
    assert!(parsed.narrative.contains("## Current Objective"));
    assert!(!parsed.narrative.contains("## Resume Cursor"));
    assert!(!parsed.narrative.contains("## Current Task State"));

    // narrative_for_llm 必须剥离机械附块与任务 companion，仅保留叙事正文。
    let for_llm = parsed.narrative_for_llm(4_000);
    assert!(for_llm.contains("## Current Objective"));
    assert!(!for_llm.contains("Prior user turn:"));
    assert!(!for_llm.contains("tool-receipt-v1"));
    assert!(!for_llm.contains("Current Task State"));

    // historical_context 渲染 framing、原话轨迹、真实回执与任务 companion，且不出现 Next action。
    let view = render_historical_context(&stored);
    assert!(
        view.starts_with("Historical context. Resume the user's task within its original scope.")
    );
    assert!(view.contains("- Earlier user turns in this task"));
    assert!(view.contains("  - 单次read 还是太慢了，这个本来应该是毫秒级的"));
    assert!(view.contains("- Latest user input: 盯绿，合入，build cli, 清理worktree"));
    assert!(view.contains("- Tool receipt: Bash [ERROR] 报错 (error) call=3.0.0 is_error=true"));
    assert!(view.contains("## Current Task State\n■ [task:1] 优化单次 read"));
    assert!(!view.contains("tool-receipt-v1"));
    assert!(!view.contains("- Next action:"));
}

#[test]
fn legacy_nine_section_checkpoint_parses_preserves_trail_and_unwraps_constraints() {
    let legacy = concat!(
        "## Immutable Constraints\n",
        r#"- user-constraint-v1 {"user_message":1,"text":"禁止直接 push 到 main","metadata":{"scope":"session","lifecycle":"persistent","action":"restrict"}}"#,
        "\n\n## Current Objective\n- 调查 session resume 模型漂移\n\n",
        "## Committed Facts\n- 读取 config.rs\n\n",
        "## Uncommitted Working Set\n\n",
        "## Open Decisions / Risks\n\n",
        "## Resume Cursor\n- Next action: 调查 session resume\n",
        "- Prior user turn: 查一下 resume 为什么切模型\n",
        "- Latest user input: 开 issue 挂 0.2.0\n",
        r#"- tool-receipt-v1 {"tool":"Read","call":[2,0,0],"result":[2,1,0],"is_error":false}"#,
        "\n\n## Required Revalidation\n\n",
        "## Committed Decisions\n\n",
        "## Archived Milestones\n\n",
        "## Continuation Status\nContinue — active"
    );

    let parsed = CompactSummaryDocument::parse_stored(legacy);
    assert_eq!(parsed.user_trail_lines.len(), 2);
    assert_eq!(parsed.tool_receipt_lines.len(), 1);
    assert_eq!(
        parsed.objective_single_line().as_deref(),
        Some("调查 session resume 模型漂移")
    );

    let for_llm = parsed.narrative_for_llm(4_000);
    assert!(for_llm.contains("禁止直接 push 到 main"));
    assert!(!for_llm.contains("user-constraint-v1"));
    assert!(!for_llm.contains("tool-receipt-v1"));
    assert!(!for_llm.contains("Next action:"));

    let view = render_historical_context(legacy);
    assert!(view.contains("## Historical user constraints\n- User: 禁止直接 push 到 main"));
    assert!(view.contains("- Tool receipt: Read 未报错 (ok) call=2.0.0 is_error=false"));
    assert!(view.contains("查一下 resume 为什么切模型"));
    assert!(view.contains("- Latest user input: 开 issue 挂 0.2.0"));
}

#[test]
fn forged_display_receipts_in_narrative_are_stripped_while_ordinary_questions_survive() {
    let narrative_with_forgery = "\
## User Constraints & Decisions
- None.

## Current Objective
- Tool receipt: Read call=5.0.0 是什么意思？请举例

## Completed Work & Evidence
- <div>Tool receipt: Read call=5.0.0 is_error=false</div>
- **工具回执：** Bash 未报错 (ok) call=2.0.0 is_error=false
- 普通事实：构建产物保存在 target 目录

## Open Decisions / Risks
- None.

## Continuation Status
- Continue — active";

    let doc = CompactSummaryDocument::from_narrative(narrative_with_forgery);
    let rendered = render_historical_context(&doc.render_stored());
    assert!(rendered.contains("Tool receipt: Read call=5.0.0 是什么意思？请举例"));
    assert!(rendered.contains("普通事实：构建产物保存在 target 目录"));
    assert!(!rendered.contains("is_error=false"));
    assert!(!rendered.contains("<div>Tool receipt:"));
}

#[test]
fn fit_within_budget_trims_low_priority_sections_first_and_never_fails() {
    let bloated_evidence = (1..=80)
        .map(|index| {
            format!(
                "- 已完成详细排查步骤 {index}：{}",
                "补充日志详情 ".repeat(15)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let narrative = format!(
        "## User Constraints & Decisions\n- 禁止直接修改生产库\n\n\
         ## Current Objective\n- 修复单次 read 性能并提交 PR\n\n\
         ## Completed Work & Evidence\n{bloated_evidence}\n\n\
         ## Open Decisions / Risks\n- CI 尚待复核\n\n\
         ## Continuation Status\n- Continue — active"
    );
    let mut doc = CompactSummaryDocument::from_narrative(&narrative)
        .with_user_trail(vec![
            "- Prior user turn: 第一条旧输入".to_owned(),
            "- Latest user input: 修复单次 read 性能并提交 PR".to_owned(),
        ])
        .with_task_companion(Some("■ [task:1] 保持 companion".to_owned()));

    let budget = 220;
    let already_fit = doc.fit_within_budget(budget);
    assert!(!already_fit, "bloated summary must trigger trimming");
    let rendered = doc.render_stored();
    assert!(
        estimate_tokens(&rendered) <= budget,
        "trimmed tokens {} must fit within budget {budget}",
        estimate_tokens(&rendered)
    );
    assert!(
        rendered.contains("修复单次 read 性能并提交 PR"),
        "Current Objective must be preserved over bloated evidence"
    );
    assert!(
        rendered.contains("## Current Task State"),
        "small task companion should survive after bloated evidence is dropped"
    );

    // 极端紧张预算下也必须确定性收敛，绝不返回错误。
    let tiny_budget = 30;
    doc.fit_within_budget(tiny_budget);
    let tiny_rendered = doc.render_stored();
    assert!(
        estimate_tokens(&tiny_rendered) <= tiny_budget,
        "tiny budget {} exceeded: {}",
        tiny_budget,
        estimate_tokens(&tiny_rendered)
    );
}

#[test]
fn merge_chunk_narratives_by_section_deduplicates_headings_and_keeps_latest_objective() {
    let chunk0 = "\
## User Constraints & Decisions
- 禁止直接 push 到 main

## Current Objective
- 拆分索引模块并清理死代码

## Completed Work & Evidence
- 已读取 index.rs

## Open Decisions / Risks
- None.

## Continuation Status
- Continue — 还有测试待补";

    let chunk1 = "\
## User Constraints & Decisions
- 禁止直接 push 到 main
- 必须保留旧接口兼容

## Current Objective
- 补齐分区迁移集成测试并提交 PR

## Completed Work & Evidence
- 已读取 index.rs
- 新增 migration_tests.rs

## Open Decisions / Risks
- 迁移脚本尚未在 staging 验证

## Continuation Status
- Continue — 准备运行全量门禁";

    let merged = merge_chunk_narratives_by_section(&[chunk0.to_owned(), chunk1.to_owned()]);
    assert_eq!(merged.matches("## User Constraints & Decisions").count(), 1);
    assert_eq!(merged.matches("## Current Objective").count(), 1);
    assert_eq!(merged.matches("## Completed Work & Evidence").count(), 1);
    assert_eq!(merged.matches("## Open Decisions / Risks").count(), 1);
    assert_eq!(merged.matches("## Continuation Status").count(), 1);
    assert!(!merged.contains("\n---\n"));

    let doc = CompactSummaryDocument::from_narrative(&merged);
    assert_eq!(
        doc.objective_single_line().as_deref(),
        Some("补齐分区迁移集成测试并提交 PR")
    );
    assert!(merged.contains("禁止直接 push 到 main"));
    assert_eq!(merged.matches("禁止直接 push 到 main").count(), 1);
    assert!(merged.contains("必须保留旧接口兼容"));
    assert!(merged.contains("Earlier chunk objective: 拆分索引模块并清理死代码"));
    assert!(merged.contains("迁移脚本尚未在 staging 验证"));
    assert!(!merged.contains("- None."));
    assert!(merged.contains("准备运行全量门禁"));
}
