use super::*;
use crate::domain::{MemoryId, MemorySource};

fn engine() -> ReflectionEngine {
    ReflectionEngine
}

/// 以空引用表解析模型输出，取解析后的领域输出（引用表行为见专门测试）。
fn parse(raw: &str) -> ReflectionResult<ReflectionOutput> {
    engine()
        .parse_output(raw, &ReflectionReferenceTable::default())
        .map(|resolved| resolved.output)
}

#[test]
fn reflection_record_summary_is_safe_and_deterministic() {
    let record = ReflectionRecord {
        id: "reflection-1".into(),
        timestamp: 42,
        trigger: ReflectionTrigger::PreCompact,
        status: ReflectionStatus::Succeeded,
        output: Some(ReflectionOutput {
            deviations: vec!["secret deviation".into()],
            suggested_memories: vec![MemorySuggestion {
                layer: MemoryLayer::Project,
                category: MemoryCategory::Decision,
                content: "secret memory".into(),
                tags: vec![],
                reason: "secret reason".into(),
                supersedes: vec![],
                synthesizes: Vec::new(),
                ttl_secs: None,
            }],
            outdated_memories: vec!["secret-id".into()],
        }),
        apply_result: None,
        error_category: None,
        token_usage: Some(ReflectionTokenUsage {
            input_tokens: 10,
            output_tokens: 5,
        }),
        duration_ms: 12,
        coverage_end: None,
        coverage_position: None,
        stale_swept: None,
        error_detail: None,
    };

    assert_eq!(
        record.safe_summary(),
        ReflectionSafeSummary {
            id: "reflection-1".into(),
            timestamp: 42,
            trigger: ReflectionTrigger::PreCompact,
            status: ReflectionStatus::Succeeded,
            deviations: 1,
            suggestions: 1,
            outdated: 1,
            apply_status: ReflectionApplyStatus::NotApplied,
            error_category: None,
            token_usage: Some(ReflectionTokenUsage {
                input_tokens: 10,
                output_tokens: 5,
            }),
            duration_ms: 12,
            coverage_end: None,
            coverage_position: None,
            deviation_texts: None,
            suggested_memories: None,
        }
    );
    let json = serde_json::to_string(&record.safe_summary()).unwrap();
    assert!(!json.contains("secret"));
}

/// 可选内容投影：`safe_summary()` 默认不携带内容（Safe 边界保留）；
/// `safe_summary_with_content()` 显式携带偏差文本与建议内容（仅本地
/// /reflect 查询使用）。两条路径的计数与状态字段必须一致。
#[test]
fn safe_summary_with_content_carries_texts_and_suggestions() {
    let record = ReflectionRecord {
        id: "reflection-c".into(),
        timestamp: 43,
        trigger: ReflectionTrigger::Manual,
        status: ReflectionStatus::Succeeded,
        output: Some(ReflectionOutput {
            deviations: vec!["deviation one".into(), "deviation two".into()],
            suggested_memories: vec![MemorySuggestion {
                layer: MemoryLayer::Project,
                category: MemoryCategory::Decision,
                content: "memory content".into(),
                tags: vec!["tag-a".into()],
                reason: "why".into(),
                supersedes: vec![],
                synthesizes: Vec::new(),
                ttl_secs: None,
            }],
            outdated_memories: vec![],
        }),
        apply_result: None,
        error_category: None,
        token_usage: None,
        duration_ms: 7,
        coverage_end: None,
        coverage_position: None,
        stale_swept: None,
        error_detail: None,
    };

    let plain = record.safe_summary();
    assert_eq!(plain.deviations, 2);
    assert_eq!(plain.suggestions, 1);
    assert!(
        plain.deviation_texts.is_none(),
        "默认摘要不得携带偏差文本（Safe 边界）"
    );
    assert!(
        plain.suggested_memories.is_none(),
        "默认摘要不得携带建议内容（Safe 边界）"
    );
    let json = serde_json::to_string(&plain).unwrap();
    assert!(!json.contains("deviation one"));
    assert!(!json.contains("memory content"));

    let with_content = record.safe_summary_with_content();
    assert_eq!(with_content.deviations, 2);
    assert_eq!(with_content.suggestions, 1);
    assert_eq!(
        with_content.deviation_texts.as_deref(),
        Some(&["deviation one".to_string(), "deviation two".to_string()][..])
    );
    let suggestions = with_content
        .suggested_memories
        .as_ref()
        .expect("内容投影必须携带建议");
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].content, "memory content");
    assert_eq!(suggestions[0].category, MemoryCategory::Decision);
    assert_eq!(suggestions[0].layer, MemoryLayer::Project);
    assert_eq!(suggestions[0].reason, "why");
}

/// 无 output 的记录（Failed/Running）：内容投影同样不携带内容字段。
#[test]
fn safe_summary_with_content_without_output_stays_empty() {
    let record = ReflectionRecord::failed(
        "reflection-f",
        44,
        ReflectionTrigger::Interval,
        ReflectionErrorCategory::LlmCall,
        3,
    );
    let with_content = record.safe_summary_with_content();
    assert!(with_content.deviation_texts.is_none());
    assert!(with_content.suggested_memories.is_none());
}

#[test]
fn failed_reflection_record_has_typed_error_and_no_output() {
    let record = ReflectionRecord::failed(
        "reflection-2",
        43,
        ReflectionTrigger::Interval,
        ReflectionErrorCategory::LlmCall,
        9,
    );
    assert_eq!(record.status, ReflectionStatus::Failed);
    assert!(record.output.is_none());
    assert_eq!(
        record.safe_summary().error_category,
        Some(ReflectionErrorCategory::LlmCall)
    );
}

#[test]
fn null_collections_deserialize_as_empty() {
    let output =
        parse(r#"{"deviations":null,"suggested_memories":null,"outdated_memories":null}"#).unwrap();
    assert_eq!(output, ReflectionOutput::default());

    let output =
        parse(r#"{"suggested_memories":[{"category":"fact","content":"x","tags":null}]}"#).unwrap();
    assert!(output.suggested_memories[0].tags.is_empty());
}

#[test]
fn extracts_fenced_and_prose_json() {
    let fenced = parse("answer:\n```json\n{\"deviations\":[\"fenced\"]}\n```").unwrap();
    let prose = parse("answer: {\"deviations\":[\"prose\"]} done").unwrap();
    assert_eq!(fenced.deviations, ["fenced"]);
    assert_eq!(prose.deviations, ["prose"]);
}

#[test]
fn distinguishes_empty_unparseable_and_malformed_json() {
    assert!(matches!(parse("  "), Err(ReflectionError::Unparseable)));
    assert!(matches!(
        parse("no json here"),
        Err(ReflectionError::Unparseable)
    ));
    assert!(matches!(
        parse("{\"deviations\": [}"),
        Err(ReflectionError::Parse)
    ));
}

#[test]
fn rejects_empty_suggestion_content() {
    let result = parse(r#"{"suggested_memories":[{"category":"decision","content":"  "}]}"#);
    assert!(matches!(result, Err(ReflectionError::InvalidSuggestion(_))));
}

#[test]
fn prompt_is_bilingual_without_user_alert() {
    let capacity = ReflectionCapacityBudget {
        active_count: 12,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh = engine().build_prompt("MEM", "SUMMARY", "zh", capacity, None);
    let en = engine().build_prompt("MEM", "SUMMARY", "en", capacity, None);
    assert!(zh.contains("只输出 JSON") && zh.contains("# 最近对话摘要"));
    assert!(en.contains("Output JSON only") && en.contains("# Recent conversation summary"));
    assert!(zh.contains("MEM") && en.contains("SUMMARY"));
    // user_alert 已随死代码清理移除：prompt 不再要求 LLM 产出该字段。
    assert!(!zh.contains("user_alert"));
    assert!(!en.contains("user_alert"));
}

#[test]
fn prompt_includes_capacity_budget_and_convergence_rules() {
    let over = ReflectionCapacityBudget {
        active_count: 180,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh = engine().build_prompt("MEM", "SUMMARY", "zh", over, None);
    let en = engine().build_prompt("MEM", "SUMMARY", "en", over, None);
    assert!(zh.contains("active=180"));
    assert!(zh.contains("target=150"));
    assert!(zh.contains("hard_cap=200"));
    assert!(zh.contains("floor(hard_cap×0.75)"));
    assert!(zh.contains("active MUST ≤ target"));
    assert!(zh.contains("不会机械裁剪"));
    assert!(zh.contains("禁止建议 ephemeral fact"));
    assert!(zh.contains("active ≤ target 时不要为凑数而强制淘汰"));
    assert!(en.contains("active=180"));
    assert!(en.contains("target=150"));
    assert!(en.contains("hard_cap=200"));
    assert!(en.contains("floor(hard_cap×0.75)"));
    assert!(en.contains("never mechanically trims"));
    assert!(en.contains("Never suggest ephemeral facts"));
    assert!(en.contains("When active ≤ target, do not force eviction"));
}

#[test]
fn formats_memory_summary_with_ordinal_references() {
    let mut entry = MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Decision,
        "keep Reflection in Memory",
        MemorySource::Llm,
    )
    .unwrap();
    entry.tags = vec!["ddd".into(), "reflection".into()];
    let entry_id = entry.id;
    let (text, references) = engine().format_memory_summary(&[entry]);
    assert_eq!(
        text,
        "- [M1] [Decision][ddd,reflection] keep Reflection in Memory"
    );
    assert_eq!(references.len(), 1);
    assert_eq!(references.resolve("M1"), Some(entry_id));
}

fn fact_entry(content: &str) -> MemoryEntry {
    MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        content,
        MemorySource::Llm,
    )
    .unwrap()
}

#[test]
fn reference_table_resolves_ordinal_forms_and_direct_uuids() {
    let first = fact_entry("first");
    let second = fact_entry("second");
    let table = ReflectionReferenceTable::from_entries(&[first.clone(), second.clone()]);

    // 序号的各种书写形式（模型可能带方括号/前缀/大小写/空白）。
    for token in ["M1", "m1", "[M1]", "[m1]", "#1", "1", " M1 "] {
        assert_eq!(table.resolve(token), Some(first.id), "token={token:?}");
    }
    assert_eq!(table.resolve("M2"), Some(second.id));
    // 兼容：模型直填真实 UUID。
    assert_eq!(table.resolve(&second.id.to_string()), Some(second.id));
    // 越界序号与编造标识不可解析。
    assert_eq!(table.resolve("M99"), None);
    assert_eq!(table.resolve("some-tag-slug"), None);
    assert_eq!(table.resolve("[Decision][some-tag]"), None);
    // 空表（严格模式）只接受 UUID。
    let empty = ReflectionReferenceTable::default();
    assert!(empty.is_empty());
    assert_eq!(empty.resolve("M1"), None);
    assert_eq!(empty.resolve(&first.id.to_string()), Some(first.id));
}

#[test]
fn parse_output_resolves_references_and_reports_unresolved() {
    let first = fact_entry("first");
    let second = fact_entry("second");
    let table = ReflectionReferenceTable::from_entries(&[first.clone(), second.clone()]);

    let resolved = engine()
        .parse_output(
            r#"{
                "suggested_memories": [{
                    "category": "decision",
                    "content": "new conclusion",
                    "supersedes": ["M2"],
                    "synthesizes": ["1", "M99"]
                }],
                "outdated_memories": ["M1", "[Decision][some-tag]"]
            }"#,
            &table,
        )
        .unwrap();

    let suggestion = &resolved.output.suggested_memories[0];
    assert_eq!(suggestion.supersedes, vec![second.id]);
    assert_eq!(suggestion.synthesizes, vec![first.id]);
    assert_eq!(
        resolved.output.outdated_memories,
        vec![first.id.to_string()]
    );
    // 无法解析的引用被跳过并记录，NEVER 失败整批。
    assert_eq!(resolved.unresolved.len(), 2);
    assert_eq!(
        resolved.unresolved[0],
        UnresolvedReflectionReference {
            field: ReflectionReferenceField::Synthesizes,
            token: "M99".to_string(),
        }
    );
    assert_eq!(
        resolved.unresolved[1],
        UnresolvedReflectionReference {
            field: ReflectionReferenceField::Outdated,
            token: "[Decision][some-tag]".to_string(),
        }
    );
}

#[test]
fn message_summary_keeps_recent_messages_and_truncates_by_char() {
    let messages = vec![
        ReflectionMessage::new("user", "old"),
        ReflectionMessage::new("assistant", "最新回复"),
    ];
    let full = engine().recent_messages_summary(&messages, usize::MAX);
    assert_eq!(full, "[User]: old\n[Assistant]: 最新回复");

    let truncated = engine().recent_messages_summary(&messages, 8);
    assert_eq!(truncated.chars().count(), 8);
    assert!(truncated.starts_with("[Assistant]".chars().take(8).collect::<String>().as_str()));
    assert_eq!(engine().recent_messages_summary(&messages, 0), "");
}

// ── 反思游标（coverage_end）─────────────────────────────────────

/// 游标字段的序列化兼容：旧记录（无 coverage_end）反序列化为 None；
/// 新记录往返保持；safe summary 携带游标（元数据非内容，Safe 边界允许）。
#[test]
fn coverage_end_is_optional_and_round_trips() {
    let mut record = ReflectionRecord::running("r-1", 10, ReflectionTrigger::Interval);
    assert_eq!(record.coverage_end, None);

    // 旧数据（JSON 无 coverage_end）必须可反序列化。
    let legacy = serde_json::json!({
        "id": "r-0",
        "timestamp": 1,
        "trigger": "interval",
        "status": "succeeded",
        "apply_result": null,
        "duration_ms": 0
    });
    let restored: ReflectionRecord = serde_json::from_value(legacy).expect("旧记录必须可反序列化");
    assert_eq!(restored.coverage_end, None);

    record.coverage_end = Some(42);
    let json = serde_json::to_string(&record).unwrap();
    let round_trip: ReflectionRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip.coverage_end, Some(42));
    assert_eq!(record.safe_summary().coverage_end, Some(42));
}

/// 缺少 coverage_position / coverage_end 的旧记录仍可读；
/// 新记录 JSON 往返保持坐标；safe projection 作为元数据保留坐标。
#[test]
fn coverage_position_is_optional_and_round_trips() {
    let mut record = ReflectionRecord::running("r-pos", 10, ReflectionTrigger::Interval);
    assert_eq!(record.coverage_position, None);
    assert_eq!(record.coverage_end, None);

    // 旧数据（JSON 既无 coverage_position 也无 coverage_end）必须可反序列化。
    let legacy = serde_json::json!({
        "id": "r-0",
        "timestamp": 1,
        "trigger": "interval",
        "status": "succeeded",
        "apply_result": null,
        "duration_ms": 0
    });
    let restored: ReflectionRecord = serde_json::from_value(legacy).expect("旧记录必须可反序列化");
    assert_eq!(restored.coverage_position, None);
    assert_eq!(restored.coverage_end, None);

    let position = share::message::MessagePosition {
        session_id: "session-1".into(),
        run_id: "run-1".into(),
        step_id: "step-1".into(),
        index: 3,
    };
    record.coverage_position = Some(position.clone());
    record.coverage_end = Some(42);

    let json = serde_json::to_string(&record).unwrap();
    let round_trip: ReflectionRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(round_trip.coverage_position, Some(position.clone()));
    assert_eq!(round_trip.coverage_end, Some(42));
    assert_eq!(record.safe_summary().coverage_position, Some(position));
}

#[test]
fn prompt_orders_noise_and_off_project_cleanup() {
    let capacity = ReflectionCapacityBudget {
        active_count: 180,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh = engine().build_prompt("MEM", "SUMMARY", "zh", capacity, None);
    let en = engine().build_prompt("MEM", "SUMMARY", "en", capacity, None);
    assert!(zh.contains("噪音"), "zh 必须明确要求清除噪音");
    assert!(
        zh.contains("与本项目无关"),
        "zh 必须明确要求清除非本项目内容"
    );
    assert!(en.contains("noise entries"), "en 必须明确要求清除噪音");
    assert!(
        en.contains("unrelated to this project"),
        "en 必须明确要求清除非本项目内容"
    );
}

#[test]
fn noise_prompt_is_summary_free_single_field_and_grounds_explicit() {
    let capacity = ReflectionCapacityBudget {
        active_count: 112,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh = engine().build_noise_prompt("MEM", "zh", capacity, None);
    let en = engine().build_noise_prompt("MEM", "en", capacity, None);
    assert!(zh.contains("去噪引擎"));
    assert!(zh.contains("噪音"));
    assert!(zh.contains("与本项目无关"));
    assert!(zh.contains("只做清除、NEVER 新增"));
    assert!(zh.contains("outdated_memories"));
    assert!(!zh.contains("最近对话摘要"), "去噪步 MUST NOT 带对话摘要");
    assert!(!zh.contains("{recent_summary}"), "占位符 MUST NOT 泄漏");
    assert!(
        !zh.contains("suggested_memories"),
        "去噪步 MUST NOT 请求建议"
    );
    assert!(en.contains("noise-removal engine"));
    assert!(en.contains("only removes and NEVER adds"));
    assert!(!en.contains("Recent conversation summary"));
    assert!(!en.contains("suggested_memories"));
}

#[test]
fn prompt_requires_existing_corpus_review_when_no_new_dialog_and_under_target() {
    let capacity = ReflectionCapacityBudget {
        active_count: 3,
        target_active_entries: 150,
        max_entries: 200,
    };
    let corpus_status = ReflectionCorpusStatus {
        archive_count: 0,
        category_counts: vec![(MemoryCategory::Fact, 3)],
        duplicate_pairs: vec![],
    };
    let zh = engine().build_prompt("", "", "zh", capacity, Some(&corpus_status));
    let en = engine().build_prompt("", "", "en", capacity, Some(&corpus_status));
    // 无新对话且 active ≤ target 时，仍明确要求审查存量：合并互补、提纯事实。
    assert!(zh.contains("摘要为空"), "zh 需覆盖空对话场景：{zh}");
    assert!(
        zh.contains("通读「当前项目记忆」"),
        "zh 需要求通读存量：{zh}"
    );
    assert!(zh.contains("合并互补"), "zh 需要求合并互补信息：{zh}");
    assert!(zh.contains("有价值"), "zh 需要求保留有价值事实：{zh}");
    assert!(
        zh.contains("高相似对只是线索"),
        "zh 需声明高相似对只是线索：{zh}"
    );
    assert!(zh.contains("允许空输出"), "zh 需允许无变更时空输出：{zh}");
    assert!(zh.contains("机械淘汰"), "zh 需禁止机械淘汰：{zh}");
    assert!(
        en.contains("summary is empty"),
        "en must cover empty dialog: {en}"
    );
    assert!(
        en.contains("read the whole Current project memory list"),
        "en must require reviewing the corpus: {en}"
    );
    assert!(
        en.contains("merge complementary"),
        "en must ask for merges: {en}"
    );
    assert!(en.contains("valuable"), "en must keep valuable facts: {en}");
    assert!(
        en.contains("only a clue, not a precondition"),
        "en must treat similarity as a clue: {en}"
    );
    assert!(
        en.contains("empty output"),
        "en must allow empty output: {en}"
    );
    assert!(
        en.contains("mechanically"),
        "en must forbid mechanical eviction: {en}"
    );
}

/// 空语料兜底（真模型实证：空 corpus 时 deepseek 输出自然语言解释而非
/// JSON，初始与 repair 请求双双失败）：去噪与归纳 prompt 都 MUST 显式
/// 要求「列表为空/无条目需要处理时仍只输出 JSON 对象（数组为空）」。
#[test]
fn prompts_forbid_prose_when_corpus_is_empty() {
    let engine = ReflectionEngine;
    let capacity = ReflectionCapacityBudget {
        active_count: 0,
        target_active_entries: 150,
        max_entries: 200,
    };

    let zh_noise = engine.build_noise_prompt("", "zh", capacity, None);
    assert!(
        zh_noise.contains("列表为空") && zh_noise.contains("空数组"),
        "zh 去噪 prompt MUST 含空语料兜底指令: {zh_noise}"
    );
    let en_noise = engine.build_noise_prompt("", "en", capacity, None);
    assert!(
        en_noise.contains("the list is empty") && en_noise.contains("empty array"),
        "en 去噪 prompt MUST 含空语料兜底指令: {en_noise}"
    );

    let zh_synthesis = engine.build_prompt("", "", "zh", capacity, None);
    assert!(
        zh_synthesis.contains("列表为空") && zh_synthesis.contains("空数组"),
        "zh 归纳 prompt MUST 含空语料兜底指令"
    );
    let en_synthesis = engine.build_prompt("", "", "en", capacity, None);
    assert!(
        en_synthesis.contains("the list is empty") && en_synthesis.contains("empty array"),
        "en 归纳 prompt MUST 含空语料兜底指令"
    );
}

/// #2007 收敛强化：去噪与归纳 prompt MUST 含「新旧结论取代」显式裁决规则
/// ——同主题存在更新结论时旧版 MUST 出局，NEVER 新旧口径同时有效。
#[test]
fn prompts_require_new_conclusion_supersession() {
    let engine = ReflectionEngine;
    let capacity = ReflectionCapacityBudget {
        active_count: 3,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh_noise = engine.build_noise_prompt("", "zh", capacity, None);
    assert!(
        zh_noise.contains("新旧两个口径同时保持有效") && zh_noise.contains("旧版本即视为被推翻"),
        "zh 去噪 prompt MUST 含新旧取代判据: {zh_noise}"
    );
    let en_noise = engine.build_noise_prompt("", "en", capacity, None);
    assert!(
        en_noise.contains("a newer conclusion on") && en_noise.contains("both stay valid"),
        "en 去噪 prompt MUST 含新旧取代判据: {en_noise}"
    );
    let zh_synthesis = engine.build_prompt("", "", "zh", capacity, None);
    assert!(
        zh_synthesis.contains("supersedes 中引用旧条目"),
        "zh 归纳 prompt MUST 要求新建议 supersedes 同主题旧结论"
    );
    let en_synthesis = engine.build_prompt("", "", "en", capacity, None);
    assert!(
        en_synthesis.contains("supersedes must cite the superseded entry"),
        "en 归纳 prompt MUST 要求新建议 supersedes 同主题旧结论"
    );
}

/// #2007 收敛强化：归纳 prompt MUST 含超长提纯指令（[Overlong] 条目压缩取代）。
#[test]
fn prompts_require_overlong_refinement() {
    let engine = ReflectionEngine;
    let capacity = ReflectionCapacityBudget {
        active_count: 3,
        target_active_entries: 150,
        max_entries: 200,
    };
    let zh = engine.build_prompt("", "", "zh", capacity, None);
    assert!(
        zh.contains("[Overlong]") && zh.contains("压缩版新建议"),
        "zh 归纳 prompt MUST 含超长提纯指令: {zh}"
    );
    let en = engine.build_prompt("", "", "en", capacity, None);
    assert!(
        en.contains("[Overlong]") && en.contains("condensed replacement"),
        "en 归纳 prompt MUST 含超长提纯指令: {en}"
    );
}
