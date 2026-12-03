//! HarnessRsi 任务：RsiTask 实现，封装改进循环（registry + LLM 端口注入）。

use crate::application::ComponentRegistry;
use crate::domain::errors::HarnessError;
use crate::domain::improvement::{run_improvement_cycle, RsiLlmPort};
use crate::domain::lesson::LessonStore;
use crate::domain::task::{CycleOutcome, RsiTask};
use crate::domain::virtual_registry::VirtualComponentRegistry;
use async_trait::async_trait;
use share::config::RsiConfig;
use std::sync::Arc;
use tokio::sync::Mutex;

/// HarnessRsi 改进任务（daemon 周期内执行）。
///
/// registry 与 LLM 端口经装配注入（composition 组合根）；本类型只做
/// 「持配置 + 委托改进循环」——领域逻辑全部在 improvement 模块。
pub struct HarnessRsiCycleTask {
    registry: Arc<Mutex<Box<dyn ComponentRegistry + Send>>>,
    llm: Arc<dyn RsiLlmPort>,
    lesson_store: Arc<LessonStore>,
    config: RsiConfig,
    /// 证据流端口（#2049 流模型：plan → block_evidence → advance）。
    stream_port: Box<dyn crate::domain::stream_port::EvidenceStreamPort>,
    /// 预演模式（#2050）：完整周期但零持久副作用。
    dry_run: bool,
    /// 过程事件记录器（#2070：周期全链路事实落盘，评测输入）。
    recorder: Option<std::sync::Arc<crate::domain::events::RsiEventRecorder>>,
    /// 组件版本快照库（#2074：采纳前备份，回滚依据）。
    version_store: Option<std::sync::Arc<crate::domain::versioning::ComponentVersionStore>>,
    /// 跨周期信号累计文件（#2092 强度门禁的持久状态）。
    history_path: std::path::PathBuf,
    /// 待审候选库：全局维护变更先入候选，不直接落盘。
    candidate_store: Option<std::sync::Arc<crate::domain::candidate::RsiCandidateStore>>,
    /// 写入变更观察库：后续周期验收，失败自动回滚。
    observation_store:
        Option<std::sync::Arc<crate::domain::change_observation::ChangeObservationStore>>,
}

impl HarnessRsiCycleTask {
    pub fn new(
        registry: Arc<Mutex<Box<dyn ComponentRegistry + Send>>>,
        llm: Arc<dyn RsiLlmPort>,
        lesson_store: Arc<LessonStore>,
        config: RsiConfig,
    ) -> Self {
        Self {
            registry,
            llm,
            lesson_store,
            config,
            stream_port: Box::new(crate::domain::stream_port::FakeEvidenceStream::default()),
            dry_run: false,
            recorder: None,
            version_store: None,
            history_path: std::path::PathBuf::new(),
            candidate_store: None,
            observation_store: None,
        }
    }

    /// 注入跨周期信号累计文件路径（#2092）。
    pub fn with_history_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.history_path = path.into();
        self
    }

    /// 注入待审候选库：全局维护变更进入 review 闭环。
    pub fn with_candidate_store(
        mut self,
        store: std::sync::Arc<crate::domain::candidate::RsiCandidateStore>,
    ) -> Self {
        self.candidate_store = Some(store);
        self
    }

    /// 注入写入变更观察库。
    pub fn with_observation_store(
        mut self,
        store: std::sync::Arc<crate::domain::change_observation::ChangeObservationStore>,
    ) -> Self {
        self.observation_store = Some(store);
        self
    }

    /// 注入组件版本快照库（#2074）。
    pub fn with_version_store(
        mut self,
        store: std::sync::Arc<crate::domain::versioning::ComponentVersionStore>,
    ) -> Self {
        self.version_store = Some(store);
        self
    }

    /// 注入过程事件记录器（#2070）。
    pub fn with_event_recorder(
        mut self,
        recorder: std::sync::Arc<crate::domain::events::RsiEventRecorder>,
    ) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// 预演模式（#2050）：组件/lesson/checkpoint 全不写。
    pub fn with_dry_run(mut self) -> Self {
        self.dry_run = true;
        self
    }

    /// 注入证据流端口（#2049 流模型）。
    pub fn with_evidence_stream(
        mut self,
        stream_port: Box<dyn crate::domain::stream_port::EvidenceStreamPort>,
    ) -> Self {
        self.stream_port = stream_port;
        self
    }
}

#[async_trait]
impl RsiTask for HarnessRsiCycleTask {
    async fn run_cycle(&mut self) -> Result<CycleOutcome, HarnessError> {
        let actual_registry: &mut dyn ComponentRegistry = &mut **self.registry.lock().await;
        // dry-run 使用内存 overlay：块间能看见虚拟叠加终态，Compose 也基于
        // 同一虚拟终态仲裁；底层真实 registry NEVER 被写入。
        let mut virtual_registry = self
            .dry_run
            .then(|| VirtualComponentRegistry::new(actual_registry));
        let registry: &mut dyn ComponentRegistry =
            if let Some(virtual_overlay) = virtual_registry.as_mut() {
                virtual_overlay
            } else {
                actual_registry
            };
        // 数据源块驱动（#2049）：每块独立「证据 → 提案 → 采纳 → lesson」，
        // 块成功（周期 Ok——作废也是明确处理结论）才推进游标。
        let params = crate::domain::stream::StreamPlanParams {
            initial_window_days: self.config.evidence_initial_window_days,
            max_runs_per_cycle: self.config.evidence_max_runs_per_cycle.max(1),
            block_run_limit: self.config.evidence_block_runs.max(1),
            component_tree_fingerprint: String::new(),
        };
        let blocks = self.stream_port.plan(&params);
        let cycle_started = std::time::Instant::now();
        let cycle_id = format!(
            "cycle-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_millis())
                .unwrap_or(0)
        );
        if let Some(recorder) = &self.recorder {
            recorder.record(&crate::domain::events::RsiCycleEvent::CycleStart {
                cycle_id: cycle_id.clone(),
                trigger: "manual".to_string(),
                model: String::new(),
                dry_run: self.dry_run,
                blocks: blocks.len(),
            });
        }
        let cursor_start = self.stream_port.cursor_summary();
        let mut summary_parts = Vec::new();
        let mut preview_lines = Vec::new();
        let mut report_lines = Vec::new();
        let mut all_adoptions: Vec<crate::domain::task::AdoptionRecord> = Vec::new();

        // #2080 验证阶段：周期开头用本周期证据判定上轮改进是否生效。
        // 证据一次性收集（块循环复用，避免二次扫描）。
        let block_evidences: Vec<crate::domain::evidence::EvidenceBundle> = blocks
            .iter()
            .map(|block| self.stream_port.block_evidence(block))
            .collect();
        let task_traces = blocks
            .iter()
            .flat_map(|block| self.stream_port.task_traces(block))
            .collect::<Vec<_>>();
        let current_signals: Vec<String> = block_evidences
            .iter()
            .flat_map(|evidence| {
                evidence
                    .signals
                    .iter()
                    .map(|signal| signal.signal_id.clone())
            })
            .collect();
        let mut current_evidence = crate::domain::evidence::EvidenceBundle::default();
        for evidence in &block_evidences {
            current_evidence
                .signals
                .extend(evidence.signals.iter().cloned());
            current_evidence.sessions_covered += evidence.sessions_covered;
        }

        // 自动观察：下一周期先验收上轮写入；失败自动回滚，再进入新变更。
        let mut observation_summaries = Vec::new();
        if !self.dry_run {
            if let (Some(observation_store), Some(version_store)) = (
                self.observation_store.as_deref(),
                self.version_store.as_deref(),
            ) {
                let mut merged = crate::domain::evidence::EvidenceBundle::default();
                for evidence in &block_evidences {
                    merged.signals.extend(evidence.signals.iter().cloned());
                    merged.sessions_covered += evidence.sessions_covered;
                }
                merged
                    .signals
                    .extend(crate::domain::task_trace::skill_effect_signals(
                        &task_traces,
                    ));
                observation_summaries =
                    crate::domain::change_observation::evaluate_and_rollback_with_llm(
                        observation_store,
                        registry,
                        version_store,
                        &merged,
                        self.llm.as_ref(),
                        Some(self.lesson_store.as_ref()),
                    )
                    .await;
            }
        }
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let verification_outcomes = if self.dry_run {
            // dry-run 零副作用：只预演判定，NEVER 改写经验库
            self.lesson_store
                .load_all()
                .unwrap_or_default()
                .iter()
                .filter_map(|lesson| {
                    crate::domain::lesson::judge_verification_with_evidence(
                        lesson,
                        &current_evidence,
                    )
                })
                .collect::<Vec<_>>()
        } else {
            self.lesson_store
                .verify_pending_with_evidence(&current_evidence, now_secs)
                .unwrap_or_default()
        };
        // #2092 lesson review：过期清理（长期未被引用的 Active lesson 退役）
        if !self.dry_run {
            let current_cycle_index = now_secs;
            let review = crate::domain::strength::review_lessons(
                &self.lesson_store.load_all().unwrap_or_default(),
                current_cycle_index,
                crate::constants::LESSON_STALE_AFTER_SECS,
                &current_signals,
            );
            for outcome in &review {
                if let Some(recorder) = &self.recorder {
                    recorder.record(&crate::domain::events::RsiCycleEvent::LessonReviewed {
                        lesson_id: outcome.lesson_id.clone(),
                        action: "retire_stale".to_string(),
                        rationale: outcome.rationale.clone(),
                    });
                }
                if let Err(error) = self.lesson_store.retire(&outcome.lesson_id) {
                    log::warn!(target: crate::LOG_TARGET, "过期 lesson 退役失败：{error}");
                }
                report_lines.push(format!(
                    "  [review] {} → 过期退役（{}）",
                    outcome.lesson_id, outcome.rationale
                ));
            }
        }
        for outcome in &verification_outcomes {
            if let Some(recorder) = &self.recorder {
                recorder.record(&crate::domain::events::RsiCycleEvent::LessonVerified {
                    lesson_id: outcome.lesson_id.clone(),
                    component: outcome.component_kind.clone(),
                    target_signal: outcome.target_signal.clone(),
                    status: format!("{:?}", outcome.status).to_lowercase(),
                });
            }
        }

        // #2078 修订：诊断优先模式——每块 1 次诊断 + 跨块汇总，不落盘。
        if self.config.execution_mode == share::config::RsiExecutionMode::DiagnoseOnly {
            let lessons = self.lesson_store.load_active().unwrap_or_default();
            let mut diagnosis_report = Vec::new();
            let mut merged_evidence = crate::domain::evidence::EvidenceBundle::default();
            for evidence in &block_evidences {
                merged_evidence
                    .signals
                    .extend(evidence.signals.iter().cloned());
                merged_evidence.sessions_covered += evidence.sessions_covered;
            }
            // #2092：跨周期信号累计（持久化到 harness/signal-history.json）
            let mut history = load_signal_history(&self.history_path);
            let summary = crate::domain::improvement::run_diagnosis_cycle(
                registry,
                self.llm.as_ref(),
                &self.config,
                merged_evidence,
                &lessons,
                self.recorder.as_deref(),
                &mut diagnosis_report,
                &mut history,
                &cycle_id,
            )
            .await?;
            // dry-run：只预演累计（内存中判定），NEVER 写 signal-history
            if !self.dry_run {
                save_signal_history(&self.history_path, &history);
            }
            let prefix = if self.dry_run { "（dry-run）" } else { "" };
            let mut summary_text = format!(
                "{prefix}诊断完成：{} 条任务（不改动组件）",
                summary.issues.len()
            );
            if !diagnosis_report.is_empty() {
                summary_text.push_str("\n（诊断报告）\n");
                summary_text.push_str(&diagnosis_report.join("\n"));
            }
            return Ok(crate::domain::task::CycleOutcome {
                summary: summary_text,
                adopted: Vec::new(),
            });
        }

        // #2156：TwoPhase——宿主路由候选 → 诊断选择固定组件 → 执行只写正文。
        if self.config.execution_mode == share::config::RsiExecutionMode::TwoPhase {
            let active_lessons_before_cycle = match self.lesson_store.load_active() {
                Ok(lessons) => lessons,
                Err(error) => {
                    log::warn!(target: crate::LOG_TARGET, "TwoPhase Active lesson 读取失败（按空经验继续）：{error}");
                    Vec::new()
                }
            };
            let mut merged_evidence = crate::domain::evidence::EvidenceBundle::default();
            for evidence in &block_evidences {
                merged_evidence
                    .signals
                    .extend(evidence.signals.iter().cloned());
                merged_evidence.sessions_covered += evidence.sessions_covered;
            }
            let sessions_runs: Vec<String> = blocks
                .iter()
                .flat_map(|block| &block.runs)
                .map(|run| format!("{}#{}", run.session_key, run.run_id))
                .collect();
            if let Some(recorder) = &self.recorder {
                recorder.record(&crate::domain::events::RsiCycleEvent::BlockEvidence {
                    block_index: 0,
                    sessions_runs,
                    signals: merged_evidence
                        .signals
                        .iter()
                        .map(|signal| signal.signal_id.clone())
                        .collect(),
                });
            }
            if self.dry_run {
                report_lines.push(format!(
                    "—— checkpoint：起始 {}（dry-run NEVER 推进）",
                    cursor_start.as_deref().unwrap_or("无游标（首次周期）")
                ));
                report_lines.push(format!(
                    "—— 数据源分块：{} 块（TwoPhase 汇总路由）",
                    blocks.len()
                ));
            }
            let mut history = load_signal_history(&self.history_path);
            let mut observation_evidence = merged_evidence.clone();
            // 任务轨迹优先；common_action 仅在没有合格任务轨迹时作为 fallback。
            // common_action 仍从普通组件路由中剔除，避免工具纪律误写。
            observation_evidence
                .signals
                .extend(crate::domain::task_trace::skill_effect_signals(
                    &task_traces,
                ));
            let candidates =
                crate::domain::skill_synthesis::select_skill_candidates(&task_traces, 3);
            let mut generated_skill = None;
            for candidate in candidates.iter() {
                generated_skill =
                    crate::domain::skill_synthesis::synthesize_skill_from_trace_with_options(
                        registry,
                        self.llm.as_ref(),
                        candidate.trace,
                        &mut preview_lines,
                        crate::domain::skill_synthesis::SkillSynthesisOptions {
                            dry_run: self.dry_run,
                            recorder: self.recorder.as_deref(),
                            version_store: self.version_store.as_deref(),
                            cycle_id: &cycle_id,
                            allow_create: candidate.allow_create,
                        },
                    )
                    .await?;
                if generated_skill.is_some() {
                    break;
                }
            }
            if generated_skill.is_none() && candidates.is_empty() {
                generated_skill = crate::domain::improvement::generate_skill_from_common_actions(
                    registry,
                    self.llm.as_ref(),
                    &merged_evidence,
                    self.dry_run,
                    &mut preview_lines,
                    self.recorder.as_deref(),
                    self.version_store.as_deref(),
                    &cycle_id,
                )
                .await?
            };
            let cycle_evidence = crate::domain::evidence::EvidenceBundle {
                signals: merged_evidence
                    .signals
                    .into_iter()
                    .filter(|signal| {
                        !matches!(
                            signal.kind,
                            crate::domain::evidence::SignalKind::CommonAction
                                | crate::domain::evidence::SignalKind::SkillUsage
                        )
                    })
                    .collect(),
                sessions_covered: merged_evidence.sessions_covered,
            };
            let run = crate::domain::improvement::run_two_phase_cycle_with_candidates(
                registry,
                self.llm.as_ref(),
                &self.lesson_store,
                &self.config,
                cycle_evidence,
                self.stream_port.as_ref(),
                self.dry_run,
                &mut preview_lines,
                self.recorder.as_deref(),
                self.version_store.as_deref(),
                &mut history,
                &cycle_id,
                self.candidate_store.as_deref().filter(|_| !self.dry_run),
            )
            .await?;
            if !self.dry_run {
                save_signal_history(&self.history_path, &history);
            }
            let mut outcome = run.outcome;
            if let Some(generated) = generated_skill {
                let label = generated.id.to_string();
                outcome.adopted.push(generated);
                outcome.summary = format!("{} | 新建 skill：{label}", outcome.summary);
            }
            if !self.dry_run {
                if let (Some(observation_store), Some(version_store)) = (
                    self.observation_store.as_deref(),
                    self.version_store.as_deref(),
                ) {
                    record_change_observations(
                        observation_store,
                        registry,
                        version_store,
                        &outcome.adopted,
                        &cycle_id,
                        &observation_evidence,
                    );
                }
            }
            if !outcome.adopted.is_empty() {
                if let Ok(Some(compose_outcome)) = crate::domain::improvement::run_compose_phase(
                    registry,
                    self.llm.as_ref(),
                    &self.lesson_store,
                    &outcome.adopted,
                    &active_lessons_before_cycle,
                    self.stream_port.as_ref(),
                    self.dry_run,
                    &mut preview_lines,
                    self.recorder.as_deref(),
                    self.version_store.as_deref(),
                )
                .await
                {
                    if !self.dry_run {
                        if let (Some(observation_store), Some(version_store)) = (
                            self.observation_store.as_deref(),
                            self.version_store.as_deref(),
                        ) {
                            record_change_observations(
                                observation_store,
                                registry,
                                version_store,
                                &compose_outcome.adopted,
                                &cycle_id,
                                &observation_evidence,
                            );
                        }
                    }
                    outcome.adopted.extend(compose_outcome.adopted);
                    outcome.summary = format!("{} | {}", outcome.summary, compose_outcome.summary);
                }
            }
            let maintenance = maintain_final_components(
                registry,
                self.llm.as_ref(),
                self.dry_run,
                &mut preview_lines,
                self.recorder.as_deref(),
                self.version_store.as_deref(),
                self.candidate_store.as_deref().filter(|_| !self.dry_run),
            )
            .await;
            if !maintenance.is_empty() {
                outcome.summary = format!("{} | {}", outcome.summary, maintenance.join(" | "));
            }
            if !observation_summaries.is_empty() {
                outcome.summary = format!(
                    "{} | {}",
                    outcome.summary,
                    observation_summaries.join(" | ")
                );
            }
            if self.dry_run {
                report_lines.push(format!("    TwoPhase：{}", outcome.summary));
                outcome.summary.push_str("\n（dry-run 报告）\n");
                outcome.summary.push_str(&report_lines.join("\n"));
                if !preview_lines.is_empty() {
                    outcome
                        .summary
                        .push_str("\n—— 组件落盘结果（预演，零写入）：\n");
                    outcome.summary.push_str(&preview_lines.join("\n"));
                }
            }
            if !self.dry_run {
                let fingerprint = crate::domain::stream_port::component_tree_fingerprint(registry);
                for block in &blocks {
                    self.stream_port.advance(block, fingerprint.clone());
                }
            }
            if let Some(recorder) = &self.recorder {
                recorder.record(&crate::domain::events::RsiCycleEvent::CycleEnd {
                    summary: outcome.summary.chars().take(200).collect(),
                    duration_ms: cycle_started.elapsed().as_millis() as u64,
                });
            }
            return Ok(outcome);
        }
        if self.dry_run {
            report_lines.push(format!(
                "—— checkpoint：起始 {}（dry-run NEVER 推进）",
                cursor_start.as_deref().unwrap_or("无游标（首次周期）")
            ));
            report_lines.push(format!("—— 数据源分块：{} 块", blocks.len()));
        }
        // Compose 必须对照采纳前的历史经验：Block 采纳会退役旧 lesson 并追加
        // 本周期自身 lesson，采纳后再读取会同时丢历史并制造 proposal-self 候选。
        let active_lessons_before_cycle = match self.lesson_store.load_active() {
            Ok(lessons) => lessons,
            Err(error) => {
                log::warn!(target: crate::LOG_TARGET, "Compose 历史 Active lesson 读取失败（按空经验继续）：{error}");
                Vec::new()
            }
        };
        for (block_index, block) in blocks.iter().enumerate() {
            let evidence = block_evidences[block_index].clone();
            if let Some(recorder) = &self.recorder {
                recorder.record(&crate::domain::events::RsiCycleEvent::BlockEvidence {
                    block_index,
                    sessions_runs: block
                        .runs
                        .iter()
                        .map(|run| format!("{}#{}", run.session_key, run.run_id))
                        .collect(),
                    signals: evidence
                        .signals
                        .iter()
                        .map(|signal| signal.signal_id.clone())
                        .collect(),
                });
            }
            if self.dry_run {
                let sessions: Vec<String> = block
                    .runs
                    .iter()
                    .map(|run| format!("{}#{}", short_key(&run.session_key), run.run_id))
                    .collect();
                report_lines.push(format!(
                    "  块 {}/{}：{}",
                    block_index + 1,
                    blocks.len(),
                    sessions.join("，")
                ));
                let signals: Vec<String> = evidence
                    .signals
                    .iter()
                    .map(|signal| {
                        crate::domain::redaction::redact_sensitive_text(&signal.signal_id)
                    })
                    .collect();
                report_lines.push(format!(
                    "    证据：{}",
                    if signals.is_empty() {
                        "（无信号）".to_string()
                    } else {
                        signals.join(" | ")
                    }
                ));
            }
            let outcome = run_improvement_cycle(
                registry,
                self.llm.as_ref(),
                &self.lesson_store,
                &self.config,
                evidence,
                self.dry_run,
                &mut preview_lines,
                self.recorder.as_deref(),
                self.version_store.as_deref(),
                self.candidate_store.as_deref().filter(|_| !self.dry_run),
            )
            .await?;
            if self.dry_run {
                report_lines.push(format!("    提案结果：{}", outcome.summary));
            }
            summary_parts.push(outcome.summary);
            all_adoptions.extend(outcome.adopted);
            if !self.dry_run {
                let fingerprint = crate::domain::stream_port::component_tree_fingerprint(registry);
                self.stream_port.advance(block, fingerprint);
            }
        }
        // #2065 A：周期 Compose 汇总块——纵观全部采纳仲裁矛盾/合并/精炼
        let mut compose_applied = false;
        if !all_adoptions.is_empty() {
            if let Ok(Some(compose_outcome)) = crate::domain::improvement::run_compose_phase(
                registry,
                self.llm.as_ref(),
                &self.lesson_store,
                &all_adoptions,
                &active_lessons_before_cycle,
                self.stream_port.as_ref(),
                self.dry_run,
                &mut preview_lines,
                self.recorder.as_deref(),
                self.version_store.as_deref(),
            )
            .await
            {
                if self.dry_run {
                    report_lines.push(format!("    {}", compose_outcome.summary));
                }
                if !self.dry_run && !compose_outcome.adopted.is_empty() {
                    compose_applied = true;
                    if let (Some(observation_store), Some(version_store)) = (
                        self.observation_store.as_deref(),
                        self.version_store.as_deref(),
                    ) {
                        let mut merged = crate::domain::evidence::EvidenceBundle::default();
                        for evidence in &block_evidences {
                            merged.signals.extend(evidence.signals.iter().cloned());
                            merged.sessions_covered += evidence.sessions_covered;
                        }
                        record_change_observations(
                            observation_store,
                            registry,
                            version_store,
                            &compose_outcome.adopted,
                            &cycle_id,
                            &merged,
                        );
                    }
                }
                summary_parts.push(compose_outcome.summary);
            }
        }
        if !self.dry_run && !compose_applied {
            if let (Some(observation_store), Some(version_store)) = (
                self.observation_store.as_deref(),
                self.version_store.as_deref(),
            ) {
                let mut merged = crate::domain::evidence::EvidenceBundle::default();
                for evidence in &block_evidences {
                    merged.signals.extend(evidence.signals.iter().cloned());
                    merged.sessions_covered += evidence.sessions_covered;
                }
                record_change_observations(
                    observation_store,
                    registry,
                    version_store,
                    &all_adoptions,
                    &cycle_id,
                    &merged,
                );
            }
        }
        // 组件维护：确定性审计触发后，即使本周期无采纳也清理已有膨胀。
        summary_parts.extend(
            maintain_final_components(
                registry,
                self.llm.as_ref(),
                self.dry_run,
                &mut preview_lines,
                self.recorder.as_deref(),
                self.version_store.as_deref(),
                self.candidate_store.as_deref().filter(|_| !self.dry_run),
            )
            .await,
        );
        summary_parts.extend(observation_summaries.clone());
        if summary_parts.is_empty() {
            return Ok(crate::domain::task::CycleOutcome {
                summary: "无待处理证据块".to_string(),
                adopted: Vec::new(),
            });
        }
        let mut summary = summary_parts.join(" | ");
        // #2080：验证结论在正式与 dry-run 均展示（验证是周期产物之一）
        if !verification_outcomes.is_empty() {
            summary.push_str("\n（验证结论）\n");
            for outcome in &verification_outcomes {
                summary.push_str(&format!(
                    "  {} ← {}：{:?}{}\n",
                    outcome.component_kind,
                    outcome.target_signal,
                    outcome.status,
                    if self.dry_run {
                        "（预演，未落盘）"
                    } else {
                        ""
                    }
                ));
            }
        }
        if self.dry_run {
            summary.push_str("\n（dry-run 报告）\n");
            summary.push_str(&report_lines.join("\n"));
            if !preview_lines.is_empty() {
                summary.push_str("\n—— 组件落盘结果（预演，零写入）：\n");
                summary.push_str(&preview_lines.join("\n"));
            }
        }
        if let Some(recorder) = &self.recorder {
            recorder.record(&crate::domain::events::RsiCycleEvent::CycleEnd {
                summary: summary.chars().take(200).collect(),
                duration_ms: cycle_started.elapsed().as_millis() as u64,
            });
        }
        Ok(crate::domain::task::CycleOutcome {
            summary,
            adopted: all_adoptions,
        })
    }
}

/// session key 短形态（截 UUID 前段，报告可读）。
fn short_key(session_key: &str) -> String {
    session_key
        .strip_suffix(".dataset")
        .unwrap_or(session_key)
        .split('-')
        .next()
        .unwrap_or(session_key)
        .to_string()
}

/// 读取跨周期信号累计（缺失/损坏 → 空历史，fail-open）。
fn load_signal_history(path: &std::path::Path) -> crate::domain::strength::SignalHistory {
    if path.as_os_str().is_empty() {
        return crate::domain::strength::SignalHistory::default();
    }
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => crate::domain::strength::SignalHistory::default(),
    }
}

/// 写回跨周期信号累计（原子写；失败只 warn——门禁降级不影响改进）。
fn save_signal_history(path: &std::path::Path, history: &crate::domain::strength::SignalHistory) {
    if path.as_os_str().is_empty() {
        return;
    }
    let Ok(text) = serde_json::to_string(history) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let temp = path.with_extension("tmp");
    if std::fs::write(&temp, text).is_ok() {
        if let Err(error) = std::fs::rename(&temp, path) {
            log::warn!(target: crate::LOG_TARGET, "信号累计写回失败：{error}");
        }
    }
}
// #2188（main）：组件维护审计与维护 Compose；sealed 已随实现权治理移除。

fn record_change_observations(
    store: &crate::domain::change_observation::ChangeObservationStore,
    registry: &dyn crate::application::ComponentRegistry,
    version_store: &crate::domain::versioning::ComponentVersionStore,
    adopted: &[crate::domain::task::AdoptionRecord],
    _cycle_id: &str,
    evidence: &crate::domain::evidence::EvidenceBundle,
) {
    for adoption in adopted {
        let Ok(current) = registry.read(&adoption.id) else {
            continue;
        };
        let Ok(snapshot) = version_store.load(&adoption.id, None) else {
            continue;
        };
        let before_hash = match &snapshot.payload {
            crate::domain::versioning::SnapshotContent::Existing { raw } => {
                crate::domain::change_observation::body_hash(raw)
            }
            crate::domain::versioning::SnapshotContent::Tombstone => {
                crate::domain::change_observation::body_hash("")
            }
        };
        let target_signal_ids: Vec<String> =
            if adoption.id.kind == crate::domain::component::ComponentKind::Skill {
                // 新 skill 观察真实加载，而不是要求 common_action 消失。
                // 后续新 run 出现 skill_usage 才标记已采用；效果另行验证。
                vec![format!("skill_usage:{}", adoption.id.name.as_str())]
            } else {
                adoption
                    .evidence
                    .iter()
                    .map(|binding| binding.signal_id.clone())
                    .collect()
            };
        let mut baseline_run_ids = Vec::new();
        for signal in &evidence.signals {
            for source in &signal.sources {
                if !baseline_run_ids.contains(&source.run_id) {
                    baseline_run_ids.push(source.run_id.clone());
                }
            }
        }
        if target_signal_ids.is_empty() {
            continue;
        }
        if let Err(error) =
            store.supersede_component(&adoption.id.to_string(), "被后续 RSI 写入覆盖")
        {
            log::warn!(target: crate::LOG_TARGET, "旧 observation 标记 superseded 失败：{}", error.message());
        }
        let observation = crate::domain::change_observation::ChangeObservation::new_applied(
            adoption.id.to_string(),
            snapshot.cycle_id.clone(),
            before_hash,
            crate::domain::change_observation::body_hash(&current.body),
            target_signal_ids,
            evidence
                .signals
                .iter()
                .map(|signal| signal.signal_id.clone())
                .collect(),
            baseline_run_ids,
        );
        if let Err(error) = store.append(&observation) {
            log::warn!(target: crate::LOG_TARGET, "写入变更观察失败：{}", error.message());
        }
    }
}

/// 对最终组件做确定性审计并执行维护 Compose；返回摘要（无命中为空）。
async fn maintain_final_components(
    registry: &mut dyn crate::application::ComponentRegistry,
    llm: &dyn crate::domain::improvement::RsiLlmPort,
    dry_run: bool,
    preview_lines: &mut Vec<String>,
    recorder: Option<&crate::domain::events::RsiEventRecorder>,
    version_store: Option<&crate::domain::versioning::ComponentVersionStore>,
    candidate_store: Option<&crate::domain::candidate::RsiCandidateStore>,
) -> Vec<String> {
    let mut findings = Vec::new();
    for id in registry.list() {
        if !crate::domain::component_audit::is_user_level_component(&id) {
            continue;
        }
        let Ok(content) = registry.read(&id) else {
            continue;
        };
        if let Some(finding) = crate::domain::component_audit::audit_component(&id, &content) {
            if let Some(recorder) = recorder {
                recorder.record(&crate::domain::events::RsiCycleEvent::ComponentAudit {
                    component: id.to_string(),
                    triggers: finding
                        .triggers
                        .iter()
                        .map(|trigger| match trigger {
                            crate::domain::component_audit::AuditTrigger::RuleCount => "rule_count",
                            crate::domain::component_audit::AuditTrigger::OversizedRule => {
                                "oversized_rule"
                            }
                            crate::domain::component_audit::AuditTrigger::BodyBudget => {
                                "body_budget"
                            }
                            crate::domain::component_audit::AuditTrigger::DuplicateRule => {
                                "duplicate_rule"
                            }
                        })
                        .map(str::to_string)
                        .collect(),
                    rule_count: finding.rule_count,
                    body_tokens: finding.body_tokens,
                    oversized_rules: finding.oversized_rules.len(),
                    duplicate_rules: finding.duplicate_rules,
                });
            }
            findings.push(finding);
        }
    }
    if findings.is_empty() {
        return Vec::new();
    }
    crate::domain::maintenance::run_maintenance_compose_phase(
        registry,
        llm,
        &findings,
        dry_run,
        preview_lines,
        recorder,
        version_store,
        candidate_store,
    )
    .await
    .unwrap_or_else(|error| {
        log::warn!(target: crate::LOG_TARGET, "维护 Compose 失败（跳过）：{error}");
        vec!["维护 Compose：执行失败（跳过）".to_string()]
    })
}

// #2146 密封解锁：实现权归属声明（Sealed 于定义 crate 内授予）。
// impl （密封已移除） for HarnessRsiCycleTask {}
