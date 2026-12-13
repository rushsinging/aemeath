//! Runtime 侧 reminder source 实现（07-reminder-pipeline.md）：
//! 数据获取在 Runtime（task access、Run 启动冻结事实），
//! 渲染委托 Context 的 `render_invocation_reminder_body`（文案单一真相），
//! 快照载体为 `InvocationReminderData` 的 serde JSON（fingerprint 稳定）。

use std::sync::Arc;

use crate::application::background_process::supervisor::BackgroundProcessSupervisor;
use context::{
    CompactBehavior, InjectBehavior, ReminderDedup, ReminderKind, ReminderPlacement,
    ReminderPolicy, ReminderPriority,
};

/// 任务进度 source：从 `TaskAccess` 读当前 batch 快照。
pub(crate) struct TaskProgressReminderSource {
    task: Arc<dyn task::TaskAccess>,
    max_lines: usize,
}

impl TaskProgressReminderSource {
    pub(crate) fn new(task: Arc<dyn task::TaskAccess>, max_lines: usize) -> Self {
        Self { task, max_lines }
    }
}

impl TaskProgressReminderSource {
    /// #2146 数据化：构建提醒事实（原 build 逻辑）。无任务时 None。
    pub(crate) fn fact(&self) -> Option<context::ReminderFactData> {
        super::task_snapshot::build_task_reminder_intent(self.task.as_ref(), self.max_lines).map(
            |data| context::ReminderFactData {
                kind: context::ReminderKind::task_progress(),
                policy: context::ReminderPolicy {
                    refresh: context::RefreshTrigger::OnStepInterval(
                        crate::application::constants::TASK_PROGRESS_REFRESH_INTERVAL_STEPS,
                    ),
                    placement: context::ReminderPlacement::TailUserMessage,
                    inject: context::InjectBehavior {
                        dedup: context::ReminderDedup::SkipIfUnchanged,
                        priority: context::ReminderPriority::task_state(),
                    },
                    compact: context::CompactBehavior::Rebuild,
                },
                enqueue: context::ReminderEnqueue::Snapshot,
                lifetime: context::ReminderFactLifetime::Snapshot,
                rollback_keys: Vec::new(),
                data: serde_json::to_string(&data).expect("reminder 快照序列化不可失败"),
            },
        )
    }
}

/// Run 启动冻结事实 source（guidance 变化 / 模型不匹配 / memory 更新）：
/// Run 启动生成一次，build 恒返回同一数据。
pub(crate) struct RunStartFactReminderSource {
    kind: ReminderKind,
    data: context::InvocationReminderData,
    policy: ReminderPolicy,
}

impl RunStartFactReminderSource {
    /// guidance 来源变更：paths 为变更文件（guidance / instruction 前缀），
    /// reload_policy 决定渲染分支——Remind（specs/3.9 §155 规定形态）带
    /// 路径与 Read 引导；Inject / Confirm 尚未实现，按 Remind 兜底并 warn。
    pub(crate) fn guidance_sources_changed(
        paths: Vec<String>,
        reload_policy: share::config::domain::config::GuidanceReloadPolicy,
    ) -> Self {
        if !matches!(
            reload_policy,
            share::config::domain::config::GuidanceReloadPolicy::Remind
        ) {
            log::warn!(
                target: crate::LOG_TARGET,
                "guidance_reload_policy 未实现（policy={reload_policy:?}），按 Remind 兜底渲染",
            );
        }
        Self {
            kind: ReminderKind::new("guidance_sources_changed"),
            data: context::InvocationReminderData::guidance_sources_changed(paths),
            policy: ReminderPolicy {
                refresh: context::RefreshTrigger::OnRunStart,
                placement: ReminderPlacement::SystemTail,
                inject: InjectBehavior {
                    dedup: ReminderDedup::SkipIfUnchanged,
                    priority: ReminderPriority::environment(),
                },
                compact: CompactBehavior::Reinstate,
            },
        }
    }

    /// aemeath.json 配置变更（含 agents 名册，#2046）：会话冻结快照不变，
    /// 本 Remind 是会话内模型感知配置变更的唯一通道。
    pub(crate) fn config_sources_changed(changed_keys: Vec<String>) -> Self {
        Self {
            kind: ReminderKind::new("config_sources_changed"),
            data: context::InvocationReminderData::config_sources_changed(changed_keys),
            policy: ReminderPolicy {
                refresh: context::RefreshTrigger::OnRunStart,
                placement: ReminderPlacement::SystemTail,
                inject: InjectBehavior {
                    dedup: ReminderDedup::SkipIfUnchanged,
                    priority: ReminderPriority::environment(),
                },
                compact: CompactBehavior::Reinstate,
            },
        }
    }

    pub(crate) fn model_guidance_mismatch(
        session_model_id: impl Into<String>,
        run_model_id: impl Into<String>,
    ) -> Self {
        Self {
            kind: ReminderKind::new("model_guidance_mismatch"),
            data: context::InvocationReminderData::model_guidance_mismatch(
                session_model_id,
                run_model_id,
            ),
            policy: ReminderPolicy {
                refresh: context::RefreshTrigger::OnRunStart,
                placement: ReminderPlacement::SystemTail,
                inject: InjectBehavior {
                    dedup: ReminderDedup::SkipIfUnchanged,
                    priority: ReminderPriority::environment(),
                },
                compact: CompactBehavior::Reinstate,
            },
        }
    }

    /// memory 更新事实：Run 启动一次性注入后丢弃（reflection notice 在
    /// Run 边界被 take，非 Run 内事件流；OnEvent(memory) 留待 reflection
    /// 运行态演进时接入）。
    pub(crate) fn memory_updated(changed: usize) -> Self {
        Self {
            kind: ReminderKind::memory_updated(),
            data: context::InvocationReminderData::memory_updated(changed),
            policy: ReminderPolicy {
                refresh: context::RefreshTrigger::OnRunStart,
                placement: ReminderPlacement::TailUserMessage,
                inject: InjectBehavior {
                    dedup: ReminderDedup::SkipIfUnchanged,
                    priority: ReminderPriority::event(),
                },
                compact: CompactBehavior::Drop,
            },
        }
    }
}

impl RunStartFactReminderSource {
    /// #2146 数据化：构建提醒事实（OnRunStart 快照）。
    pub(crate) fn fact(&self) -> context::ReminderFactData {
        context::ReminderFactData {
            kind: self.kind.clone(),
            policy: self.policy.clone(),
            enqueue: context::ReminderEnqueue::Snapshot,
            lifetime: context::ReminderFactLifetime::RunScoped,
            rollback_keys: Vec::new(),
            data: serde_json::to_string(&self.data).expect("reminder 快照序列化不可失败"),
        }
    }
}

/// 后台进程完成通知 source（#252 PR2）：`OnEvent("background_process")` 触发。
///
/// `build` 是 **peek 语义**（只读监督器内未通知终态条目，不标记）——
/// 每次完成事件由管线 `handle_event` 调一次 build 入事件队列；
/// `SkipIfUnchanged` 兜底同批重复。事实的最终标记推迟到
/// `confirm_injected`（快照被组装进 window 后由管线调用）：未确认前
/// 事实保留在监督器，Run 收口后由下一个 Run / wakeup 补注入
/// （#252：take 即标记曾把完成事实静默丢失）。数据获取在 Runtime
/// （监督器），渲染委托 Context。
pub(crate) struct BackgroundProcessReminderSource {
    supervisor: Arc<BackgroundProcessSupervisor>,
}

impl BackgroundProcessReminderSource {
    pub(crate) fn new(supervisor: Arc<BackgroundProcessSupervisor>) -> Self {
        Self { supervisor }
    }
}

impl BackgroundProcessReminderSource {
    /// 该事实的静态策略（kind + refresh + placement + inject + compact）。
    pub(crate) fn policy() -> context::ReminderPolicy {
        context::ReminderPolicy {
            refresh: context::RefreshTrigger::OnEvent(
                context::ReminderEventSource::background_process(),
            ),
            placement: context::ReminderPlacement::TailUserMessage,
            inject: context::InjectBehavior {
                dedup: context::ReminderDedup::SkipIfUnchanged,
                priority: context::ReminderPriority::event(),
            },
            compact: context::CompactBehavior::Rebuild,
        }
    }

    /// #2146 数据化：peek 未通知终态事实构建一条事件 fact；构建成功即标记
    /// 已通知（事实入队后由队列滞留/重注入保障送达——#252 语义等价）。
    pub(crate) fn fact(&self) -> Option<context::ReminderFactData> {
        let items = self.supervisor.peek_unnotified_terminal_items();
        if items.is_empty() {
            return None;
        }
        self.supervisor.mark_notified(
            &items
                .iter()
                .map(|item| item.task_id.clone())
                .collect::<Vec<_>>(),
        );
        let rollback_keys: Vec<String> = items.iter().map(|item| item.task_id.clone()).collect();
        let data = context::InvocationReminderData::background_process_completed(items);
        Some(context::ReminderFactData {
            kind: context::ReminderKind::background_process(),
            policy: Self::policy(),
            enqueue: context::ReminderEnqueue::Event,
            lifetime: context::ReminderFactLifetime::OneShot,
            rollback_keys,
            data: serde_json::to_string(&data).expect("reminder 快照序列化不可失败"),
        })
    }
}

/// 召回内容预览：上限内全文注入；仅存量超长条目（写入端长度不变式上线前
/// 遗留）触发兜底截断——在窗口内最后一个句边界截断（找不到则硬截），并追加
/// 截断标记（标记计入总长，预览 NEVER 超上限、NEVER 无声腰斩）。
fn recall_content_preview(content: &str) -> String {
    const TRUNCATION_MARKER: &str = "…（截断）";
    let max_tokens = crate::application::constants::MEMORY_RECALL_PREVIEW_TOKENS;
    if share::token_budget::estimate_tokens(content) <= max_tokens {
        return content.to_string();
    }
    let hard_truncated =
        share::token_budget::truncate_to_token_budget(content, max_tokens, TRUNCATION_MARKER);
    let Some(window) = hard_truncated.strip_suffix(TRUNCATION_MARKER) else {
        return hard_truncated;
    };
    let window_chars: Vec<char> = window.chars().collect();
    let sentence_end = window_chars
        .iter()
        .rposition(|ch| matches!(ch, '。' | '；' | '！' | '？' | '\n' | '.' | ';' | '!' | '?'));
    let mut preview: String = match sentence_end {
        Some(index) => window_chars[..=index].iter().collect(),
        None => window.to_string(),
    };
    preview.push_str(TRUNCATION_MARKER);
    preview
}

/// per-message 记忆主动召回 source（#1834）：`refresh` 预物化（async）+
/// `build` 读缓存（sync）。
///
/// `ReminderSource::build` 签名同步，而召回需要 async 评分——故职责分离：
/// turn 边界（accept_step_input 发现新用户消息）先 `refresh` 物化快照，
/// pipeline 的同步 build 只读已物化结果。任何失败（评分不可用/词法零命中/
/// 低于阈值）都清空缓存 = 本 turn 静默缺席，NEVER 阻断 turn。
pub(crate) struct MemoryRecallReminderSource {
    memory: Arc<dyn memory::api::MemoryPort>,
    scorer: Arc<dyn systemone::ScoringPort>,
    cache: std::sync::Mutex<Option<String>>,
    now: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl MemoryRecallReminderSource {
    pub(crate) fn new(
        memory: Arc<dyn memory::api::MemoryPort>,
        scorer: Arc<dyn systemone::ScoringPort>,
    ) -> Self {
        Self::with_clock(memory, scorer, Arc::new(system_now_seconds))
    }

    pub(crate) fn with_clock(
        memory: Arc<dyn memory::api::MemoryPort>,
        scorer: Arc<dyn systemone::ScoringPort>,
        now: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            memory,
            scorer,
            cache: std::sync::Mutex::new(None),
            now,
        }
    }

    /// 用户消息到达时预物化召回快照；不达标则清空（本 turn 不注入）。
    pub(crate) async fn refresh(&self, message_text: &str) {
        let next = self.recall(message_text).await;
        *self.cache.lock().expect("recall cache lock poisoned") = next;
    }

    async fn recall(&self, message_text: &str) -> Option<String> {
        let now = (self.now)();
        let recalled = memory::api::search::recall_relevant(
            self.memory.as_ref(),
            self.scorer.as_ref(),
            message_text,
            now,
            crate::application::constants::MEMORY_RECALL_RECALL_LIMIT,
            // 预算减条需要候选冗余：多召回一倍供截断时递补。
            crate::application::constants::MEMORY_RECALL_TOP_K * 2,
        )
        .await
        .ok()?;
        // 相关性阈值门：top1 概率不足则本 turn 不注入（防噪音稀释上下文）。
        if recalled.first()?.probability < crate::application::constants::MEMORY_RECALL_THRESHOLD {
            return None;
        }
        // token 预算：逐条累加，超预算依次减条——宁可不注入不超预算。
        let mut entries = Vec::new();
        let mut confirmed_ids = Vec::new();
        let mut used_tokens = 0usize;
        for item in recalled {
            let preview = recall_content_preview(&item.entry.content);
            let line_tokens = share::token_budget::estimate_tokens(&preview)
                + share::token_budget::estimate_tokens(&item.entry.id.to_string())
                + 4;
            if used_tokens + line_tokens
                > crate::application::constants::MEMORY_RECALL_BUDGET_TOKENS
            {
                break;
            }
            used_tokens += line_tokens;
            confirmed_ids.push(item.entry.id);
            entries.push(context::MemoryRecallEntryData {
                id: item.entry.id.to_string(),
                content_preview: preview,
            });
        }
        if entries.is_empty() {
            return None;
        }
        let snapshot =
            serde_json::to_string(&context::InvocationReminderData::MemoryRecall { entries })
                .ok()?;
        // 只有通过相关性门控和预算并完成物化的命中才续期，候选池不续期。
        if let Err(error) = self.memory.confirm_hits(&confirmed_ids, now).await {
            log::warn!(target: crate::LOG_TARGET, "memory_confirm_hits_failed source=recall error={error}");
        }
        Some(snapshot)
    }
}

impl MemoryRecallReminderSource {
    /// #2146 数据化：从 refresh 缓存构建事实（OnUserMessage 快照）。
    pub(crate) fn fact(&self) -> Option<context::ReminderFactData> {
        self.cache
            .lock()
            .expect("recall cache lock poisoned")
            .clone()
            .map(|data| context::ReminderFactData {
                kind: context::ReminderKind::memory_recall(),
                policy: context::ReminderPolicy {
                    refresh: context::RefreshTrigger::OnUserMessage,
                    placement: context::ReminderPlacement::TailUserMessage,
                    inject: context::InjectBehavior {
                        dedup: context::ReminderDedup::SkipIfUnchanged,
                        priority: context::ReminderPriority::memory_recall(),
                    },
                    compact: context::CompactBehavior::Rebuild,
                },
                enqueue: context::ReminderEnqueue::Snapshot,
                lifetime: context::ReminderFactLifetime::Snapshot,
                rollback_keys: Vec::new(),
                data,
            })
    }
}

fn system_now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 测试辅助：按 kind 内置模板渲染事实载荷（与管线同一渲染函数）。
#[cfg(test)]
pub(crate) fn render_fact_body(fact: &context::ReminderFactData, language: &str) -> String {
    match serde_json::from_str::<context::InvocationReminderData>(&fact.data) {
        Ok(data) => context::render_invocation_reminder_body(&data, language),
        Err(error) => panic!("事实载荷反序列化失败: {error}"),
    }
}

/// Workflow 状态提示 source（#2088）。
///
/// 只声明 `workflow_id` 与当前 ActiveMode，不携带 Graph 内容；状态未变
/// 由 `SkipIfUnchanged` 去重，不重复注入。Inactive / 终态返回 `None`
/// 不入队。
pub(crate) struct WorkflowStateReminderSource {
    probe: Arc<dyn workflow::WorkflowStateProbe>,
}

impl WorkflowStateReminderSource {
    pub(crate) fn new(probe: Arc<dyn workflow::WorkflowStateProbe>) -> Self {
        Self { probe }
    }

    /// #2146 数据化：构建 workflow 状态事实（Snapshot，跨 step 覆盖）；
    /// 无 Active Workflow 返回 `None`（调用方需 `remove_reminder_fact`）。
    pub(crate) fn fact(&self) -> Option<context::ReminderFactData> {
        let hint = self.probe.active_state()?;
        Some(context::ReminderFactData {
            kind: context::ReminderKind::workflow_state(),
            policy: Self::policy(),
            enqueue: context::ReminderEnqueue::Snapshot,
            lifetime: context::ReminderFactLifetime::Snapshot,
            rollback_keys: Vec::new(),
            data: serde_json::to_string(&context::InvocationReminderData::WorkflowState {
                workflow_id: hint.workflow_id,
                mode: match hint.active_mode {
                    workflow::ActiveMode::Executing => context::WorkflowStateModeData::Executing,
                    workflow::ActiveMode::Replanning => context::WorkflowStateModeData::Replanning,
                },
            })
            .expect("reminder 快照序列化不可失败"),
        })
    }

    /// 该事实的策略（每 step 检查一次，未变化由 `SkipIfUnchanged` 去重）。
    pub(crate) fn policy() -> context::ReminderPolicy {
        context::ReminderPolicy {
            refresh: context::RefreshTrigger::OnStepInterval(1),
            placement: context::ReminderPlacement::TailUserMessage,
            inject: context::InjectBehavior {
                dedup: context::ReminderDedup::SkipIfUnchanged,
                priority: context::ReminderPriority::workflow_state(),
            },
            compact: context::CompactBehavior::Rebuild,
        }
    }
}

/// StuckGuard 重复行为提醒事实（#2146 数据化接口）。
///
/// 触发时机在 Run 中段（检测到重复调用/停滞），因此用 `OneShot` 直接入队：
/// `OnEvent(stuck_guard)` + `TailUserMessage`，下一条用户消息尾部即可见。
/// `AllowAll` 模式下工具熔断不拦截执行，这条提醒是模型获知「自己在重复」的唯一通道。
pub(crate) fn stuck_guard_fact(reason: String) -> context::ReminderFactData {
    let data = context::InvocationReminderData::stuck_guard(reason);
    context::ReminderFactData {
        kind: context::ReminderKind::stuck_guard(),
        policy: context::ReminderPolicy {
            refresh: context::RefreshTrigger::OnEvent(context::ReminderEventSource::stuck_guard()),
            placement: context::ReminderPlacement::TailUserMessage,
            inject: InjectBehavior {
                dedup: ReminderDedup::SkipIfUnchanged,
                priority: ReminderPriority::event(),
            },
            compact: CompactBehavior::Drop,
        },
        enqueue: context::ReminderEnqueue::Event,
        lifetime: context::ReminderFactLifetime::OneShot,
        // OneShot 必须携带回滚键（事实自洽校验）；本事实无外部数据源标记，
        // 用固定键占位即可——Run 收口回滚只会打到后台完成通知的 supervisor。
        rollback_keys: vec!["stuck_guard".to_string()],
        data: serde_json::to_string(&data).expect("reminder 快照序列化不可失败"),
    }
}

#[cfg(test)]
#[path = "reminder_sources_tests.rs"]
mod tests;
