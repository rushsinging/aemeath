use super::*;
use crate::noop::NoOpMemory;
use crate::{domain::*, ports::*};
use async_trait::async_trait;
use std::sync::Mutex;

#[derive(Default)]
struct RecordingHistory {
    records: Mutex<Vec<ReflectionRecord>>,
}

#[async_trait]
impl ReflectionHistoryQuery for RecordingHistory {
    async fn list(&self, limit: usize) -> Result<Vec<ReflectionSafeSummary>, MemoryError> {
        Ok(self
            .records
            .lock()
            .unwrap()
            .iter()
            .rev()
            .take(limit)
            .map(ReflectionRecord::safe_summary)
            .collect())
    }
}

#[async_trait]
impl ReflectionHistoryStore for RecordingHistory {
    async fn append(&self, record: &ReflectionRecord) -> Result<(), MemoryError> {
        self.records.lock().unwrap().push(record.clone());
        Ok(())
    }

    async fn upsert(&self, record: &ReflectionRecord) -> Result<(), MemoryError> {
        let mut records = self.records.lock().unwrap();
        if let Some(existing) = records.iter_mut().find(|item| item.id == record.id) {
            *existing = record.clone();
        } else {
            records.push(record.clone());
        }
        Ok(())
    }
}

fn identity() -> ReflectionExecutionIdentity {
    ReflectionExecutionIdentity {
        id: "reflection-id".to_string(),
        timestamp: 42,
        trigger: ReflectionTrigger::PreCompact,
        coverage_end: None,
        coverage_position: None,
    }
}

#[tokio::test]
async fn build_prompt_reads_memory_and_owned_message_snapshot() {
    let prompt = ReflectionWorkflow::build_prompt(
        &[share::message::Message::user("remember the boundary")],
        "en",
        &NoOpMemory,
        100,
        150,
        200,
        0,
    )
    .await;

    assert!(prompt.text.contains("remember the boundary"));
    assert!(prompt.text.contains("Current project memory"));
}

/// M12：反思 prompt 不得包含失效条目。依据是 051 §8.2 的可见性矩阵与污染循环
/// 论证——基于已失效事实产出的新建议会把失效内容复制进记忆。
#[tokio::test]
/// #2007：反思输入全可见——失效条目（outdated / 被取代）进入「失效驻留」
/// 标注段供 LLM 裁决（确认淘汰或保留），TTL 过期条目留在正常段（D1：依然
/// 注入，只催促处理）。失效段 NEVER 作为新建议的证据来源，抑制 M12 曾论证
/// 的污染循环。
async fn build_prompt_shows_lapsed_entries_in_adjudication_section() {
    let memory = crate::adapters::InMemoryMemory::new(crate::adapters::MemoryPolicy::default())
        .expect("policy must be valid");
    let now = 1_000u64;

    let mut stale = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "the staging host is alpha",
        MemorySource::User,
    )
    .unwrap();
    stale.superseded_by = Some(MemoryId::now_v7());
    memory.write(stale).await.unwrap();

    let mut outdated = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "the billing provider was stripe",
        MemorySource::User,
    )
    .unwrap();
    outdated.outdated = true;
    outdated.pinned = true;
    memory.write(outdated).await.unwrap();

    let mut expiring = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "the incident runbook lives on paper",
        MemorySource::User,
    )
    .unwrap();
    expiring.ttl = Some(std::time::Duration::from_secs(10));
    memory.write(expiring).await.unwrap();

    let live = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "the deploy target is the staging cluster",
        MemorySource::User,
    )
    .unwrap();
    memory.write(live).await.unwrap();

    let prompt = ReflectionWorkflow::build_prompt(
        &[share::message::Message::user("keep the deployment notes")],
        "en",
        &memory,
        now + 20,
        150,
        200,
        0,
    )
    .await;

    assert!(
        prompt.text.contains("deploy target"),
        "live memory must reach the reflection: {}",
        prompt.text
    );
    assert!(
        prompt.text.contains("Lapsed entries"),
        "失效条目 MUST 进入失效驻留标注段: {}",
        prompt.text
    );
    for lapsed in ["staging host", "billing provider"] {
        assert!(
            prompt.text.contains(lapsed),
            "#2007: 失效条目 `{lapsed}` 必须对反思可见（失效驻留段）:\n{}",
            prompt.text
        );
    }
    assert!(
        prompt.text.contains("incident runbook"),
        "#2007 D1: TTL 过期条目 MUST 留在正常段（依然注入，只催促处理）:\n{}",
        prompt.text
    );
    assert!(
        prompt.text.contains("NEVER use this section as evidence"),
        "失效段 MUST 声明不作为新建议证据来源:\n{}",
        prompt.text
    );
}

#[test]
fn parse_repair_reports_schema_position_without_leaking_response_values() {
    let raw = r#"{"outdated_memories":["private-secret-prefix", {"id":"private-secret-value"}]}"#;
    let diagnostic =
        ReflectionWorkflow::parse_for_repair(raw, &ReflectionReferenceTable::default())
            .unwrap_err();
    assert!(diagnostic.contains("reflection response JSON is invalid"));
    assert!(diagnostic.contains("category=Data"), "{diagnostic}");
    assert!(diagnostic.contains("line=1"), "{diagnostic}");
    assert!(diagnostic.contains("column="), "{diagnostic}");
    assert!(!diagnostic.contains("private-secret"));
    assert!(matches!(
        ReflectionEngine.parse_output(raw, &ReflectionReferenceTable::default()),
        Err(ReflectionError::Parse)
    ));
}

#[test]
fn parse_repair_reports_syntax_and_eof_without_changing_domain_error() {
    for (raw, category) in [
        (r#"{"outdated_memories":[}"#, "Syntax"),
        (r#"{"outdated_memories":["#, "Eof"),
    ] {
        let diagnostic =
            ReflectionWorkflow::parse_for_repair(raw, &ReflectionReferenceTable::default())
                .unwrap_err();
        assert!(
            diagnostic.contains(&format!("category={category}")),
            "{diagnostic}"
        );
        assert!(diagnostic.contains("line=1"), "{diagnostic}");
    }
}

#[tokio::test]
async fn completion_parses_applies_and_persists_memory_owned_record() {
    let history = RecordingHistory::default();
    ReflectionWorkflow::append_running(&history, &identity())
        .await
        .unwrap();

    let result = ReflectionWorkflow::complete(
        &history,
        &NoOpMemory,
        &identity(),
        r#"{"deviations":["drift"],"suggested_memories":[]}"#,
        &ReflectionReferenceTable::default(),
        "en",
        true,
        ReflectionTokenUsage {
            input_tokens: 11,
            output_tokens: 22,
        },
        7,
        None,
    )
    .await
    .unwrap();

    assert_eq!(result.output.deviations, ["drift"]);
    assert_eq!(result.record_id, "reflection-id");
    assert!(result.apply_result.is_some());
    let summaries = history.list(1).await.unwrap();
    assert_eq!(summaries[0].id, "reflection-id");
    assert_eq!(summaries[0].token_usage.unwrap().input_tokens, 11);
    assert_eq!(summaries[0].apply_status, ReflectionApplyStatus::Applied);
}

#[tokio::test]
async fn malformed_response_persists_safe_parse_failure_without_raw_text() {
    let history = RecordingHistory::default();
    let secret = "SECRET-raw-provider-response";
    let error = ReflectionWorkflow::complete(
        &history,
        &NoOpMemory,
        &identity(),
        secret,
        &ReflectionReferenceTable::default(),
        "en",
        false,
        ReflectionTokenUsage::default(),
        9,
        None,
    )
    .await
    .unwrap_err();

    assert_eq!(error, ReflectionWorkflowError::Unparseable);
    assert!(!error.to_string().contains(secret));
    let summaries = history.list(1).await.unwrap();
    assert_eq!(
        summaries[0].error_category,
        Some(ReflectionErrorCategory::Parse)
    );
    assert_eq!(summaries[0].duration_ms, 9);
}

fn coverage_position() -> share::message::MessagePosition {
    share::message::MessagePosition {
        session_id: "session-1".into(),
        run_id: "run-1".into(),
        step_id: "step-1".into(),
        index: 3,
    }
}

/// 成功记录写入持久化坐标；失败路径（解析失败 / 运行期失败）
/// 不推进坐标——即使 identity 携带了坐标也不落盘。
#[tokio::test]
async fn coverage_position_persists_only_for_successful_records() {
    let history = RecordingHistory::default();
    let mut succeeded = identity();
    succeeded.coverage_position = Some(coverage_position());
    succeeded.coverage_end = Some(4);
    ReflectionWorkflow::complete(
        &history,
        &NoOpMemory,
        &succeeded,
        r#"{"deviations":[],"suggested_memories":[]}"#,
        &ReflectionReferenceTable::default(),
        "en",
        false,
        ReflectionTokenUsage::default(),
        1,
        None,
    )
    .await
    .unwrap();
    let summaries = history.list(1).await.unwrap();
    assert_eq!(summaries[0].status, ReflectionStatus::Succeeded);
    assert_eq!(summaries[0].coverage_position, Some(coverage_position()));
    assert_eq!(summaries[0].coverage_end, Some(4));

    // 解析失败：坐标不推进。
    let failed_history = RecordingHistory::default();
    let mut failing = identity();
    failing.coverage_position = Some(coverage_position());
    failing.coverage_end = Some(4);
    let error = ReflectionWorkflow::complete(
        &failed_history,
        &NoOpMemory,
        &failing,
        "SECRET-raw-provider-response",
        &ReflectionReferenceTable::default(),
        "en",
        false,
        ReflectionTokenUsage::default(),
        2,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(error, ReflectionWorkflowError::Unparseable);
    let summaries = failed_history.list(10).await.unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].status, ReflectionStatus::Failed);
    assert_eq!(summaries[0].coverage_position, None);
    assert_eq!(summaries[0].coverage_end, None);

    // 运行期失败（未触达解析）：同样不推进。
    let runtime_history = RecordingHistory::default();
    let mut timed_out = identity();
    timed_out.coverage_position = Some(coverage_position());
    timed_out.coverage_end = Some(4);
    ReflectionWorkflow::record_failure(
        &runtime_history,
        &timed_out,
        ReflectionErrorCategory::TimedOut,
        3,
        None,
    )
    .await
    .unwrap();
    let summaries = runtime_history.list(10).await.unwrap();
    assert_eq!(summaries[0].status, ReflectionStatus::Failed);
    assert_eq!(summaries[0].coverage_position, None);
    assert_eq!(summaries[0].coverage_end, None);
}

#[tokio::test]
async fn malformed_synthesis_keeps_prior_committed_noise_in_failure_history() {
    let history = RecordingHistory::default();
    let prior_apply = ReflectionApplyResult {
        attempted: 2,
        completed: 2,
        outdated_marked: 2,
        ..Default::default()
    };
    let error = ReflectionWorkflow::complete_with_prior_apply(
        &history,
        &NoOpMemory,
        &identity(),
        "invalid synthesis",
        &ReflectionReferenceTable::default(),
        "en",
        true,
        ReflectionTokenUsage {
            input_tokens: 10,
            output_tokens: 20,
        },
        9,
        None,
        &prior_apply,
        0,
    )
    .await
    .unwrap_err();
    assert_eq!(error, ReflectionWorkflowError::Unparseable);
    let records = history.records.lock().unwrap();
    let record = records.last().unwrap();
    assert_eq!(record.status, ReflectionStatus::Failed);
    assert_eq!(record.apply_result.as_ref(), Some(&prior_apply));
    assert_eq!(record.token_usage.unwrap().input_tokens, 10);
}

#[tokio::test]
async fn runtime_failure_is_materialized_by_memory_history_workflow() {
    let history = RecordingHistory::default();
    ReflectionWorkflow::record_failure(
        &history,
        &identity(),
        ReflectionErrorCategory::TimedOut,
        12,
        Some("provider 流在终止帧前结束".to_string()),
    )
    .await
    .unwrap();

    let summaries = history.list(1).await.unwrap();
    assert_eq!(
        summaries[0].error_category,
        Some(ReflectionErrorCategory::TimedOut)
    );
    assert_eq!(summaries[0].duration_ms, 12);
    assert_eq!(
        summaries[0].error_category,
        Some(ReflectionErrorCategory::TimedOut)
    );
    // 明细只落盘不入 safe summary（避免诊断文本外泄到面向用户的摘要投影）。
    let stored = history.records.lock().unwrap();
    assert_eq!(
        stored[0].error_detail.as_deref(),
        Some("provider 流在终止帧前结束"),
        "失败明细 MUST 随记录落盘，否则只剩 error_category 无法定位"
    );
}

/// 消息摘要字符预算（#1827）：超预算时最早消息被截出 prompt（取最近部分），
/// NEVER 无界进入 prompt——PreCompact 被丢弃段与 Manual 回退全量的防爆闸。
#[tokio::test]
async fn build_prompt_truncates_messages_beyond_budget() {
    let memory = crate::noop::NoOpMemory;

    let mut messages = Vec::new();
    for index in 0..6000 {
        messages.push(share::message::Message::user(format!(
            "marker-{index:04}-padding-padding-padding"
        )));
    }

    let prompt = ReflectionWorkflow::build_prompt(&messages, "en", &memory, 1, 150, 200, 0).await;
    assert!(
        !prompt.text.contains("marker-0000"),
        "超预算时最早消息必须被截出 prompt"
    );
    assert!(prompt.text.contains("marker-5999"), "最近消息必须保留");
}

/// 引用契约端到端：反思输入以行序号引用已有记忆（模型 NEVER 看到 UUID），
/// 解析链路把序号映射回真实 id；编造引用被跳过，NEVER 阻断整批。
#[tokio::test]
async fn complete_resolves_ordinal_references_end_to_end() {
    let history = RecordingHistory::default();
    let memory = crate::adapters::InMemoryMemory::new(crate::adapters::MemoryPolicy::default())
        .expect("policy must be valid");

    let first = MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "old deploy target",
        MemorySource::User,
    )
    .unwrap();
    let second = MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "legacy service port",
        MemorySource::User,
    )
    .unwrap();
    memory.write(first.clone()).await.unwrap();
    memory.write(second.clone()).await.unwrap();

    let prompt = ReflectionWorkflow::build_prompt(&[], "en", &memory, 100, 150, 200, 0).await;
    assert!(prompt.text.contains("[M1]"), "反思输入 MUST 携带行序号");
    assert!(
        !prompt.text.contains(&first.id.to_string()),
        "UUID NEVER 进入反思 prompt"
    );

    let result = ReflectionWorkflow::complete(
        &history,
        &memory,
        &identity(),
        r#"{
            "suggested_memories": [{
                "category": "decision",
                "content": "the deploy target moved to the new cluster",
                "supersedes": ["M2"]
            }],
            "outdated_memories": ["M1", "some-tag-slug"]
        }"#,
        &prompt.references,
        "en",
        true,
        ReflectionTokenUsage::default(),
        5,
        None,
    )
    .await
    .unwrap();

    assert_eq!(result.error_category, None, "编造引用 NEVER 让整批失败");
    assert_eq!(
        result.output.outdated_memories,
        vec![first.id.to_string()],
        "序号 M1 必须映射到第一条记忆，编造引用被跳过"
    );
    let applied = result.apply_result.expect("apply outcome must be recorded");
    assert_eq!(applied.suggestions_added, 1);
    assert_eq!(applied.outdated_marked, 1);
    assert_eq!(applied.superseded, 1);

    // 取代链落在正确条目（M2 → second），而非被序号错位或编造引用波及。
    let entries = memory.list(Some(MemoryLayer::Project)).await;
    let superseded_entry = entries
        .iter()
        .find(|entry| entry.id == second.id)
        .expect("second entry remains");
    assert!(superseded_entry.superseded_by.is_some());
    assert!(
        entries.iter().all(|entry| entry.id != first.id),
        "outdated_memories 归档后 MUST 离开 active list"
    );
    let stats = memory.stats().await;
    assert!(stats.project_archive_count >= 1);
}

/// 悬挂 running 收口：进程退出留下的超龄 Running 记录被收口为
/// Failed(Interrupted)；未超龄的（并发中的运行）与终态记录保持不动。
#[tokio::test]
async fn reap_stale_running_closes_only_age_exceeded_running_records() {
    let history = RecordingHistory::default();
    for (id, timestamp) in [("stale-running", 100u64), ("fresh-running", 1_500u64)] {
        ReflectionWorkflow::append_running(
            &history,
            &ReflectionExecutionIdentity {
                id: id.to_string(),
                timestamp,
                trigger: ReflectionTrigger::Interval,
                coverage_end: None,
                coverage_position: None,
            },
        )
        .await
        .unwrap();
    }
    history
        .upsert(&ReflectionRecord::failed(
            "old-failure".to_string(),
            100,
            ReflectionTrigger::Manual,
            ReflectionErrorCategory::TimedOut,
            5,
        ))
        .await
        .unwrap();

    let reaped = ReflectionWorkflow::reap_stale_running(&history, 1_600, 600)
        .await
        .unwrap();

    assert_eq!(reaped, 1);
    let summaries = history.list(10).await.unwrap();
    let stale = summaries
        .iter()
        .find(|record| record.id == "stale-running")
        .expect("stale record survives as a terminal fact");
    assert_eq!(stale.status, ReflectionStatus::Failed);
    assert_eq!(
        stale.error_category,
        Some(ReflectionErrorCategory::Interrupted)
    );
    let fresh = summaries
        .iter()
        .find(|record| record.id == "fresh-running")
        .expect("fresh record remains");
    assert_eq!(fresh.status, ReflectionStatus::Running);
    let failure = summaries
        .iter()
        .find(|record| record.id == "old-failure")
        .expect("terminal record remains");
    assert_eq!(
        failure.error_category,
        Some(ReflectionErrorCategory::TimedOut)
    );
}

#[tokio::test]
async fn event_reflection_ops_complete_emits_trigger_apply_cost() {
    use crate::domain::event::{EventChange, MemoryEventOp};
    use crate::ports::RecordingEventAppend;
    use std::sync::Arc;

    struct PortWithEvents {
        inner: crate::adapters::InMemoryMemory,
        events: Arc<dyn crate::ports::MemoryEventAppendPort>,
        recorder: Arc<RecordingEventAppend>,
    }

    #[async_trait]
    impl MemoryPort for PortWithEvents {
        async fn retrieve_for_inject(&self, query: &MemoryQuery) -> MemorySearchResult {
            self.inner.retrieve_for_inject(query).await
        }
        async fn search(&self, query: &MemorySearchQuery) -> MemorySearchResult {
            self.inner.search(query).await
        }
        async fn write(&self, entry: MemoryEntry) -> Result<WriteResult, MemoryError> {
            self.inner.write(entry).await
        }
        async fn update(&self, id: &MemoryId, content: &str) -> Result<bool, MemoryError> {
            self.inner.update(id, content).await
        }
        async fn delete(&self, id: &MemoryId) -> Result<bool, MemoryError> {
            self.inner.delete(id).await
        }
        async fn pin(&self, id: &MemoryId, pinned: bool) -> Result<bool, MemoryError> {
            self.inner.pin(id, pinned).await
        }
        async fn mark_outdated(&self, id: &MemoryId) -> Result<bool, MemoryError> {
            self.inner.mark_outdated(id).await
        }
        async fn apply_reflection(
            &self,
            output: &ReflectionOutput,
        ) -> Result<ReflectionApplyResult, MemoryError> {
            self.inner.apply_reflection(output).await
        }
        async fn archive(&self, ids: &[MemoryId]) -> Result<bool, MemoryError> {
            self.inner.archive(ids).await
        }
        async fn restore(&self, id: &MemoryId) -> Result<RestoreResult, MemoryError> {
            self.inner.restore(id).await
        }
        async fn compact(&self) -> Result<CompactResult, MemoryError> {
            self.inner.compact().await
        }
        async fn list(&self, layer: Option<MemoryLayer>) -> Vec<MemoryEntry> {
            self.inner.list(layer).await
        }
        async fn stats(&self) -> MemoryStats {
            self.inner.stats().await
        }
        fn event_append_port(&self) -> Option<Arc<dyn crate::ports::MemoryEventAppendPort>> {
            Some(Arc::clone(&self.events))
        }
    }

    let history = RecordingHistory::default();
    let inner = crate::adapters::InMemoryMemory::new(crate::adapters::MemoryPolicy::default())
        .expect("policy");
    let first = MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "old deploy target",
        MemorySource::User,
    )
    .unwrap();
    let second = MemoryEntry::new(
        MemoryId::now_v7(),
        1,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "legacy service port",
        MemorySource::User,
    )
    .unwrap();
    inner.write(first.clone()).await.unwrap();
    inner.write(second.clone()).await.unwrap();

    let recorder = Arc::new(RecordingEventAppend::default());
    let memory = PortWithEvents {
        inner,
        events: recorder.clone(),
        recorder: Arc::clone(&recorder),
    };

    let prompt = ReflectionWorkflow::build_prompt(&[], "en", &memory, 100, 150, 200, 0).await;
    let token_usage = ReflectionTokenUsage {
        input_tokens: 11,
        output_tokens: 7,
    };
    let mut exec_identity = identity();
    exec_identity.coverage_end = Some(42);
    let prior_apply = ReflectionApplyResult {
        attempted: 2,
        completed: 2,
        outdated_marked: 2,
        ..Default::default()
    };

    let result = ReflectionWorkflow::complete_with_prior_apply(
        &history,
        &memory,
        &exec_identity,
        r#"{
            "suggested_memories": [{
                "category": "decision",
                "content": "the deploy target moved to the new cluster",
                "supersedes": ["M2"]
            }],
            "outdated_memories": ["M1"]
        }"#,
        &prompt.references,
        "en",
        true,
        token_usage,
        88,
        None,
        &prior_apply,
        0,
    )
    .await
    .unwrap();
    assert_eq!(result.error_category, None);
    let total_apply = result.apply_result.as_ref().unwrap();
    assert_eq!(total_apply.outdated_marked, 3);
    assert_eq!(
        history
            .records
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .apply_result
            .as_ref(),
        Some(total_apply),
    );

    let events = memory.recorder.events();
    let reflection_ops: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.op,
                MemoryEventOp::ReflectionTriggered
                    | MemoryEventOp::ReflectionApplied
                    | MemoryEventOp::ReflectionCost
            )
        })
        .collect();
    assert_eq!(
        reflection_ops.iter().map(|e| e.op).collect::<Vec<_>>(),
        vec![
            MemoryEventOp::ReflectionTriggered,
            MemoryEventOp::ReflectionApplied,
            MemoryEventOp::ReflectionCost,
        ]
    );

    let triggered = reflection_ops[0];
    assert_eq!(triggered.context.coverage_range.as_deref(), Some("0..42"));
    assert!(triggered
        .context
        .trigger_summary
        .as_deref()
        .is_some_and(|summary| summary.contains("PreCompact")
            || summary.contains("Interval")
            || summary.contains("Manual")));

    let applied = reflection_ops[1];
    match &applied.change {
        EventChange::Reflection { summary, .. } => {
            assert!(summary.contains("suggestions_added=1"));
            assert!(summary.contains("outdated_marked=3"));
        }
        other => panic!("expected Reflection change, got {other:?}"),
    }

    let cost = reflection_ops[2];
    match &cost.change {
        EventChange::Reflection { summary, .. } => {
            assert!(summary.contains("duration_ms=88"));
            assert!(summary.contains("input_tokens=11"));
            assert!(summary.contains("output_tokens=7"));
            assert!(summary.contains("Succeeded") || summary.contains("status="));
        }
        other => panic!("expected Reflection change, got {other:?}"),
    }
}

/// #1987：build_prompt 注入 corpus 现状段——分类分布、archive 计数与高相似对
/// 行号引用（InMemoryMemory 全链路）。
#[tokio::test]
async fn build_prompt_embeds_corpus_status_from_memory_state() {
    // threshold=1.0：模拟历史积量（写入时未触发合并去重）的 corpus，两条高相似
    // 条目同时留在 active，reflect 现状段应检出并要求合并。
    let memory = crate::adapters::InMemoryMemory::new(crate::adapters::MemoryPolicy {
        similarity_threshold: 1.0,
        ..crate::adapters::MemoryPolicy::default()
    })
    .expect("policy must be valid");
    let now = 1_000u64;
    for content in [
        "git push long commands run in background, inspect nohup log file incrementally",
        "git push long commands run in background, inspect nohup log file",
    ] {
        memory
            .write(
                MemoryEntry::new(
                    MemoryId::now_v7(),
                    now,
                    MemoryLayer::Project,
                    MemoryCategory::Fact,
                    content,
                    MemorySource::User,
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }

    let prompt = ReflectionWorkflow::build_prompt(
        &[share::message::Message::user("reflect")],
        "en",
        &memory,
        now,
        150,
        200,
        0,
    )
    .await;

    assert!(prompt.text.contains("# Corpus status"));
    assert!(prompt.text.contains("archive=0"));
    assert!(prompt.text.contains("fact=2"));
    assert!(prompt.text.contains("M1 × M2"));
    assert!(prompt.text.contains("must produce a synthesizes"));
}

/// #2007 D1：TTL 过期条目留在 live 段并带 `[TTL expired]` 行内标注催促
/// 反思裁决；条目级 `Some(0)`（永不过期）与全局禁用（default=0）不标注。
#[tokio::test]
async fn build_prompt_marks_ttl_expired_live_entries() {
    let memory = crate::adapters::InMemoryMemory::new(crate::adapters::MemoryPolicy::default())
        .expect("policy must be valid");
    let now = 1_000u64;

    let mut quiet = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Fact,
        "quietly stale fact",
        MemorySource::User,
    )
    .unwrap();
    quiet.last_confirmed_at = 100; // 900s 静默 > default 1_000s? 用 default=500 判过期
    memory.write(quiet.clone()).await.unwrap();

    let mut eternal = MemoryEntry::new(
        MemoryId::now_v7(),
        now,
        MemoryLayer::Project,
        MemoryCategory::Decision,
        "permanent decision",
        MemorySource::User,
    )
    .unwrap();
    eternal.last_confirmed_at = 100;
    eternal.ttl = Some(std::time::Duration::from_secs(0)); // 永不过期
    memory.write(eternal).await.unwrap();

    let prompt = ReflectionWorkflow::build_prompt(
        &[share::message::Message::user("review ttl")],
        "en",
        &memory,
        now,
        150,
        200,
        500,
    )
    .await;
    assert!(
        prompt.text.contains("[TTL expired]"),
        "静默过期条目 MUST 带催促标注: {}",
        prompt.text
    );
    assert!(
        prompt.text.contains("quietly stale fact"),
        "TTL 过期条目仍在 live 段（依然注入）"
    );
    assert!(
        !prompt
            .text
            .contains("[TTL expired] [Decision][permanent decision"),
        "ttl=Some(0) 永不过期 MUST NOT 标注: {}",
        prompt.text
    );

    // 全局禁用（default=0）：无标注。
    let disabled = ReflectionWorkflow::build_prompt(
        &[share::message::Message::user("review ttl")],
        "en",
        &memory,
        now,
        150,
        200,
        0,
    )
    .await;
    assert!(
        !disabled.text.contains("[TTL expired]"),
        "全局禁用 TTL 时 MUST NOT 标注"
    );
}
