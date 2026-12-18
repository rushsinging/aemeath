mod ask_user_key;
mod constants;
mod enter;
mod key;
mod key_nav;
mod key_scroll;
mod notice;
mod paste;
mod spawn_context;
mod ui_event;

pub(crate) use key::CTRL_C_TIMEOUT_SECS;

use super::event::UiEvent;
use crate::tui::adapter::agent_event::map_runtime_event;
use crate::tui::adapter::tui_runtime_event::{TuiInteractionBody, TuiRuntimeEvent};
use crate::tui::effect::effect::{Effect, SpawnAgentChatEffect};
use crate::tui::effect::session::processing::SpawnContextRefs;
use crate::tui::model::conversation::block::AskUserSlot;
use crate::tui::model::conversation::intent::*;
use crate::tui::model::runtime::status_notice::StatusNotice;
use crate::tui::render::output::rendered::RenderedLineAnchor;
use crate::tui::render::output_area::SCROLLBAR_RESERVE_COLS;
use crate::tui::update::intent::AgentIntent;
use crate::tui::update::msg::TuiMsg;
use crate::tui::update::root_reducer::reduce_agent_event;
use tokio::sync::mpsc;

fn markdown_spacing_overrides_to_sdk(
    overrides: crate::tui::render::output::spacing::MarkdownSpacingOverrides,
) -> sdk::MarkdownSpacingOverridesView {
    fn element(
        value: Option<crate::tui::render::output::spacing::ElementSpacing>,
    ) -> Option<sdk::ElementSpacingView> {
        value.map(|spacing| sdk::ElementSpacingView {
            before: spacing.before,
            after: spacing.after,
        })
    }

    sdk::MarkdownSpacingOverridesView {
        paragraph: element(overrides.paragraph),
        heading: element(overrides.heading),
        list: element(overrides.list),
        code_block: element(overrides.code_block),
        table: element(overrides.table),
        blockquote: element(overrides.blockquote),
    }
}

/// 内容单行化：换行折叠为空格，按字符数截断到 `max_chars`（超出追加 …）。
fn single_line_truncated(text: &str, max_chars: usize) -> String {
    let flattened = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= max_chars {
        return flattened;
    }
    let truncated: String = flattened.chars().take(max_chars).collect();
    format!("{truncated}…")
}

fn reflection_status_label(
    status: &crate::tui::adapter::tui_runtime_event::TuiReflectionStatus,
    error_category: &Option<crate::tui::adapter::tui_runtime_event::TuiReflectionErrorCategory>,
) -> String {
    use crate::tui::adapter::tui_runtime_event::TuiReflectionStatus;
    match status {
        TuiReflectionStatus::Succeeded => "✓ Succeeded".to_string(),
        TuiReflectionStatus::Running => "… Running".to_string(),
        TuiReflectionStatus::Failed => match error_category {
            Some(category) => format!("✗ Failed ({category:?})"),
            None => "✗ Failed".to_string(),
        },
    }
}

fn reflection_duration_label(duration_ms: u64) -> String {
    if duration_ms >= 1000 {
        format!("{:.1}s", duration_ms as f64 / 1000.0)
    } else {
        format!("{duration_ms}ms")
    }
}

fn format_reflection_history(
    records: &[crate::tui::adapter::tui_runtime_event::TuiReflectionRecord],
) -> String {
    use crate::tui::adapter::tui_runtime_event::{TuiMemoryCategory, TuiMemoryLayer};
    fn layer_label(layer: &TuiMemoryLayer) -> &'static str {
        match layer {
            TuiMemoryLayer::Global => "global",
            TuiMemoryLayer::Project => "project",
        }
    }
    fn category_label(category: &TuiMemoryCategory) -> &'static str {
        match category {
            TuiMemoryCategory::Fact => "fact",
            TuiMemoryCategory::Decision => "decision",
            TuiMemoryCategory::Preference => "preference",
            TuiMemoryCategory::Pattern => "pattern",
            TuiMemoryCategory::Pitfall => "pitfall",
        }
    }

    let mut lines = vec![format!("Reflection history ({}):", records.len())];
    for record in records {
        lines.push(String::new());
        let local_time = chrono::DateTime::from_timestamp(record.timestamp as i64, 0)
            .map(|utc| {
                utc.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_else(|| format!("timestamp={}", record.timestamp));
        let mut header = format!(
            "  {local_time}  {:?}  {} · {:?} · {}",
            record.trigger,
            reflection_status_label(&record.status, &record.error_category),
            record.apply_status,
            reflection_duration_label(record.duration_ms),
        );
        if let Some((input_tokens, output_tokens)) = record.token_usage {
            header.push_str(&format!(" · {input_tokens}→{output_tokens} tok"));
        }
        if record.outdated > 0 {
            header.push_str(&format!(" · {} outdated", record.outdated));
        }
        lines.push(header);

        if record.deviations > 0 {
            lines.push(format!("  Deviations ({}):", record.deviations));
            for text in &record.deviation_texts {
                lines.push(format!("    · {}", single_line_truncated(text, 100)));
            }
        }
        if record.suggestions > 0 {
            lines.push(format!("  Suggestions ({}):", record.suggestions));
            for suggestion in &record.suggested_memories {
                lines.push(format!(
                    "    + [{}/{}] {}",
                    layer_label(&suggestion.layer),
                    category_label(&suggestion.category),
                    single_line_truncated(&suggestion.content, 100),
                ));
            }
        }
    }
    lines.join("\n")
}

/// Return type for update: effects plus optional spawn continuation.
pub struct UpdateResult {
    pub effects: Vec<Effect>,
    pub spawn_effect: Option<SpawnAgentChatEffect>,
}

impl UpdateResult {
    pub fn none() -> Self {
        Self {
            effects: Vec::new(),
            spawn_effect: None,
        }
    }

    pub fn one(effect: Effect) -> Self {
        Self {
            effects: vec![effect],
            spawn_effect: None,
        }
    }

    fn append(&mut self, mut other: Self) {
        self.effects.append(&mut other.effects);
        debug_assert!(
            other.spawn_effect.is_none(),
            "runtime events must not emit spawn effects"
        );
    }

    fn dedupe_render_requests(&mut self) {
        let mut saw_render_request = false;
        self.effects.retain(|effect| {
            if !matches!(effect, Effect::RequestRender) {
                return true;
            }
            if saw_render_request {
                false
            } else {
                saw_render_request = true;
                true
            }
        });
    }
}

impl App {
    /// TEA-style update: pure state transition based on a message.
    /// Returns commands for the runtime to execute.
    pub(crate) fn update(
        &mut self,
        msg: TuiMsg,
        ui_tx: &mpsc::Sender<UiEvent>,
        spawn_refs: &SpawnContextRefs,
    ) -> UpdateResult {
        match msg {
            TuiMsg::Ui(ev) => self.update_ui(ev, ui_tx, spawn_refs),
            TuiMsg::RuntimeBatch(events) => {
                let mut batch_result = UpdateResult::none();
                for event in events {
                    batch_result.append(self.update_runtime_event(event));
                }
                batch_result.dedupe_render_requests();
                batch_result
            }
            TuiMsg::Key(key) => self.update_key(key, spawn_refs),
            TuiMsg::Mouse(mouse) => {
                let history_window_before = (
                    self.view_state.output.render_line_limit(),
                    self.view_state.output.history_window_tail_offset,
                );
                let effects = self.handle_mouse_event(mouse, self.layout.output_area_rect);
                // 懒加载：预算增长或 3000 行窗口向更早历史滑动时都必须重建文档。
                let history_window_after = (
                    self.view_state.output.render_line_limit(),
                    self.view_state.output.history_window_tail_offset,
                );
                if history_window_after != history_window_before {
                    self.mark_output_dirty();
                    crate::tui::log_debug!(
                        "tui.output.scroll_dirty source=mouse_event reason=history_window_changed before_limit={} after_limit={} before_tail_offset={} after_tail_offset={} dirty_output=true",
                        history_window_before.0,
                        history_window_after.0,
                        history_window_before.1,
                        history_window_after.1
                    );
                }
                UpdateResult {
                    effects,
                    spawn_effect: None,
                }
            }
            TuiMsg::Paste(text) => self.route_paste(text),
            TuiMsg::Resize { width, height } => {
                self.handle_resize(width, height);
                UpdateResult::none()
            }
            TuiMsg::MermaidFinished(diagram) => {
                self.output_document_renderer.finish_mermaid(diagram);
                self.mark_output_dirty();
                UpdateResult::one(Effect::RequestRender)
            }
            TuiMsg::SpinnerTick => {
                // 动画帧真相归 view_state；spinner 是否可见由 Model 决定，
                // 镜像写回统一在每帧渲染前的 refresh_live_status_from_model。
                let before_frame = self.view_state.animation.spinner_frame;
                let before_version = self.view_state.animation.version;
                self.view_state.animation.spinner_frame =
                    self.view_state.animation.spinner_frame.wrapping_add(1);
                self.view_state.animation.version =
                    self.view_state.animation.version.wrapping_add(1);
                self.view_state.spinner.advance();
                self.view_state.run_activity.advance_frame();
                // 本地二进制被重建/重装时在状态栏标记 restart to update（内部节流，失败静默）。
                self.poll_local_bin_update();
                // 临时 status notice 过期检查：到期回退到 graph_phase 派生态。
                if self
                    .model
                    .conversation
                    .expire_transient_notice(std::time::Instant::now())
                {
                    self.mark_output_dirty();
                }
                let scrollbar_hidden = self
                    .view_state
                    .output
                    .expire_scrollbar(std::time::Instant::now());
                let request_render = scrollbar_hidden || self.view_state.run_activity.is_active();
                crate::tui::log_trace!(
                    "tui.spinner.tick before_frame={} after_frame={} before_version={} after_version={} anim_frame={} active={} verb={} dirty_output={}",
                    before_frame,
                    self.view_state.animation.spinner_frame,
                    before_version,
                    self.view_state.animation.version,
                    self.view_state.spinner.frame,
                    self.view_state.run_activity.is_active(),
                    self.view_state.spinner.verb,
                    self.view_state.dirty.output
                );
                if request_render {
                    UpdateResult::one(Effect::RequestRender)
                } else {
                    UpdateResult::none()
                }
            }
        }
    }

    fn update_runtime_event(&mut self, event: TuiRuntimeEvent) -> UpdateResult {
        let diagnostic_kind = match &event {
            TuiRuntimeEvent::AssistantTextDelta { .. } => Some("AssistantTextDelta"),
            TuiRuntimeEvent::BlockComplete { .. } => Some("BlockComplete"),
            TuiRuntimeEvent::UserMessagesAdopted { .. } => Some("UserMessagesAdopted"),
            TuiRuntimeEvent::HookNotice(_) => Some("HookNotice"),
            TuiRuntimeEvent::Done { .. } => Some("Done"),
            _ => None,
        };
        if let Some(kind) = diagnostic_kind {
            crate::tui::log_trace!(
                "event_delivery boundary=tui_channel_to_reducer kind={} outcome=received timeline_items={} queued={} revision={}",
                kind,
                self.model.conversation.timeline.items().len(),
                self.model.conversation.queued_submissions.len(),
                self.model.conversation.revision()
            );
        }
        // UserMessagesAdopted 需要在 mapper/reducer 之外执行清占位 + 用户回显，
        // 因为这些副作用依赖 App 级方法且不产生 Intent。
        // extra_effects：mapper/reducer 之外由本层直接产出的副作用（如回合完成通知）。
        let mut extra_effects: Vec<Effect> = Vec::new();
        match &event {
            TuiRuntimeEvent::SkillsUpdated {
                revision,
                skills,
                slash_routes,
            } => {
                self.set_tui_skill_snapshot(revision.clone(), skills.clone(), slash_routes.clone());
            }
            TuiRuntimeEvent::UserMessagesAdopted { items, queued } => {
                crate::tui::log_debug!(
                    "skill_request boundary=tui_adopted_event items={} queued={} skill_items={} user_items={}",
                    items.len(),
                    queued.len(),
                    items
                        .iter()
                        .filter(|item| matches!(item.source, crate::tui::adapter::runtime_view::TuiMessageSource::SkillRequest))
                        .count(),
                    items
                        .iter()
                        .filter(|item| matches!(item.source, crate::tui::adapter::runtime_view::TuiMessageSource::User))
                        .count()
                );
                for item in items {
                    if let Some(id) = item.input_id.as_ref() {
                        self.clear_queued_submission_echo_by_id(id);
                    }
                    match item.source {
                        crate::tui::adapter::runtime_view::TuiMessageSource::User => {
                            self.append_user_echo(item.text_content());
                        }
                        crate::tui::adapter::runtime_view::TuiMessageSource::SkillRequest => {
                            if let Some(payload) = item.skill_request.as_ref() {
                                crate::tui::log_debug!(
                                    "skill_request boundary=tui_adopted_item source=skill input_id={:?} content_blocks={} content_text_len={} metadata_present=true skill={} arguments_len={} raw_input_len={} raw_input_preview={:?}",
                                    item.input_id,
                                    item.content.len(),
                                    item.text_content().len(),
                                    payload.skill,
                                    payload.arguments.len(),
                                    payload.raw_input.len(),
                                    payload.raw_input.chars().take(120).collect::<String>()
                                );
                                self.append_user_echo(payload.raw_input.clone());
                            } else {
                                crate::tui::log_debug!(
                                    "skill_request boundary=tui_adopted_item source=skill input_id={:?} content_blocks={} content_text_len={} metadata_present=false action=skip_echo",
                                    item.input_id,
                                    item.content.len(),
                                    item.text_content().len()
                                );
                            }
                        }
                        crate::tui::adapter::runtime_view::TuiMessageSource::Hook => {
                            if let Some(notice) = item.hook_notice.as_ref() {
                                let mapping = crate::tui::adapter::agent_event::AgentEventMapping {
                                    conversation: vec![
                                        crate::tui::model::conversation::intent::ConversationIntent::AppendHookNotice(
                                            crate::tui::model::conversation::intent::AppendHookNotice {
                                                title: notice.title(),
                                                text: notice.display_text(),
                                                kind: notice.kind.clone(),
                                            },
                                        ),
                                    ],
                                    ..Default::default()
                                };
                                let reduced = crate::tui::update::root_reducer::reduce_agent_event(
                                    &mut self.model,
                                    mapping,
                                );
                                crate::tui::update::dirty::merge_dirty(
                                    &mut self.view_state.dirty,
                                    reduced.dirty,
                                );
                            }
                        }
                        crate::tui::adapter::runtime_view::TuiMessageSource::SystemGenerated => {}
                    }
                }
                // 用户消息已经成为已提交的会话尾部内容。即使 resume 后用户先向上
                // 浏览过历史，也必须把视图恢复到最新窗口，否则新消息只进入 model，
                // 仍会被旧的 history_window_tail_offset 裁掉。
                self.view_state.output.scroll_to_bottom();
                self.mark_output_dirty();
            }
            TuiRuntimeEvent::TurnStarted { .. } => {
                self.mark_output_dirty();
            }
            TuiRuntimeEvent::ApiError { .. } => {
                // 展示只走 map_runtime_event → AppendError；此处不再侧写 notice（#1919）。
                self.mark_output_dirty();
            }
            TuiRuntimeEvent::ReflectionHistory { records } => {
                if records.is_empty() {
                    self.append_system_notice("No reflection history.");
                } else {
                    self.append_system_notice(format_reflection_history(records));
                }
            }
            TuiRuntimeEvent::ModelSwitched {
                display_name,
                context_window,
                reasoning_active,
                reasoning_level,
                reasoning_effort_map,
            } => {
                // #2032：切换后模型全档映射表先行更新（对话框映射标注）。
                self.apply_agent_intent(AgentIntent::RuntimePresentation(
                    crate::tui::model::runtime_presentation::RuntimePresentationIntent::ReasoningCapability {
                        effort_map: reasoning_effort_map.clone(),
                    },
                ));
                if *context_window > 0 {
                    self.apply_agent_intent(AgentIntent::RuntimePresentation(
                        crate::tui::model::runtime_presentation::RuntimePresentationIntent::ContextSize(
                            *context_window as u64,
                        ),
                    ));
                }
                self.session.clear_bound_model();
                self.session.current_model_display = display_name.clone();
                self.apply_agent_intent(AgentIntent::RuntimePresentation(
                    crate::tui::model::runtime_presentation::RuntimePresentationIntent::ProviderModel {
                        provider: self
                            .model
                            .runtime_presentation
                            .provider()
                            .map(ToOwned::to_owned),
                        model_id: Some(display_name.clone()),
                    },
                ));
                // #1616：level 存在时一并更新深度；旧事件缺 level 时仅按 enabled
                // 维持原深度（保持 Off 联动语义）。
                if let Some(level) = reasoning_level {
                    let enabled = reasoning_active.unwrap_or_else(|| {
                        !matches!(
                            level,
                            crate::tui::view_model::status::ReasoningLevelView::Off
                        )
                    });
                    self.apply_agent_intent(AgentIntent::RuntimePresentation(
                        crate::tui::model::runtime_presentation::RuntimePresentationIntent::Thinking {
                            enabled,
                            level: *level,
                        },
                    ));
                } else if let Some(enabled) = reasoning_active {
                    let level = if *enabled {
                        self.model.runtime_presentation.reasoning_level()
                    } else {
                        crate::tui::view_model::status::ReasoningLevelView::Off
                    };
                    self.apply_agent_intent(AgentIntent::RuntimePresentation(
                        crate::tui::model::runtime_presentation::RuntimePresentationIntent::Thinking {
                            enabled: *enabled,
                            level,
                        },
                    ));
                }
                self.append_system_notice(format!("[switched to {display_name}]"));
            }
            TuiRuntimeEvent::ThinkingChanged {
                enabled,
                requested: _,
                effective,
            } => {
                // #2032：状态栏显示 clamp 后映射档位（effective）。
                self.apply_agent_intent(AgentIntent::RuntimePresentation(
                    crate::tui::model::runtime_presentation::RuntimePresentationIntent::Thinking {
                        enabled: *enabled,
                        level: *effective,
                    },
                ));
            }
            TuiRuntimeEvent::ContextEstimated {
                estimated_tokens,
                context_size,
                usage_percentage,
                message_count,
                ..
            } => {
                self.append_system_notice(format!(
                    "Context window: ~{estimated_tokens} / {context_size} tokens ({usage_percentage:.0}%)"
                ));
                self.append_system_notice(format!("Messages: {message_count}"));
                if *usage_percentage > 80.0 {
                    self.append_system_notice("[auto-compaction will trigger at 80%]");
                }
            }
            TuiRuntimeEvent::CompactOperationCompleted { .. } => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::ClearCompactRuntime(ClearCompactRuntime),
                ));
            }
            TuiRuntimeEvent::CompactOperationRolledBack { .. } => {
                self.apply_agent_intent(AgentIntent::Conversation(
                    ConversationIntent::ClearCompactRuntime(ClearCompactRuntime),
                ));
            }
            TuiRuntimeEvent::SessionReset => {
                return UpdateResult::one(Effect::ResetRuntimeState);
            }
            TuiRuntimeEvent::ConfigChanged { view, .. } => {
                self.apply_config_view(view);
            }
            TuiRuntimeEvent::ConfigReloaded { scopes, view, .. } => {
                self.apply_config_view(view);
                if scopes.contains(
                    &crate::tui::adapter::tui_runtime_event::TuiConfigApplicationScope::Run,
                ) {
                    // 只失效缓存：模型清单走「显示时刷新」（打开 /model 或进入补全时
                    // 请求 ListModels），NEVER 由配置事件主动推送。
                    self.session.remember_bound_model_from_cache();
                    self.session.invalidate_cached_models();
                }
            }
            TuiRuntimeEvent::SessionResumed {
                workspace,
                steps,
                display_history,
                session_id,
                created_at,
                compacted,
            } => {
                let workspace_update =
                    self.apply_agent_intent(AgentIntent::Workspace(workspace.into()));
                crate::tui::log_debug!(
                    "resume_lifecycle boundary=tui_runtime stage=session_resumed_received session_id={} steps={} messages={}",
                    session_id,
                    steps.len(),
                    steps.iter().map(|step| step.messages.len()).sum::<usize>()
                );
                if let Some(locks) = &mut self.session_locks {
                    locks.finish(session_id, true);
                }
                self.resume_session_messages(
                    session_id,
                    steps.clone(),
                    display_history.clone(),
                    created_at.to_string(),
                    *compacted,
                );
                crate::tui::log_debug!(
                    "resume_lifecycle boundary=tui_runtime stage=session_resumed_applied session_id={} timeline_items={} chats={} revision={}",
                    session_id,
                    self.model.conversation.timeline.items().len(),
                    self.model.conversation.chats.len(),
                    self.model.conversation.revision()
                );
                return UpdateResult {
                    effects: workspace_update.effects,
                    spawn_effect: None,
                };
            }
            TuiRuntimeEvent::SessionResumeFailed { kind, id, message } => {
                if let Some(locks) = &mut self.session_locks {
                    locks.finish(id, false);
                }
                // 展示只走 map_runtime_event → AppendError（含前缀）；此处仅保留诊断日志（#1919）。
                log::warn!(
                    target: crate::LOG_TARGET,
                    "session resume failed: id={} kind={:?} msg={}",
                    id, kind, message
                );
            }
            // 进行中的请求冲突由 show_interaction 处理，保留当前问卷和输入。
            TuiRuntimeEvent::InteractionRequested(req)
                if self.model.conversation.active_interaction().is_none() =>
            {
                if let TuiInteractionBody::UserQuestions(questions) = &req.body {
                    if self
                        .model
                        .conversation
                        .ask_user_request_completed(&req.request_id)
                    {
                        return UpdateResult::none();
                    }
                    let slots: Vec<AskUserSlot> = questions
                        .iter()
                        .enumerate()
                        .map(|(i, q)| {
                            let llm_count = q.options.len();
                            let mut options: Vec<sdk::OptionItem> = q
                                .options
                                .iter()
                                .map(|o| sdk::OptionItem {
                                    title: o.title.clone(),
                                    description: o.description.clone(),
                                })
                                .collect();
                            // 开放题直接编辑，仅允许补充回答的选择题需要额外入口。
                            if q.allow_free_input && llm_count > 0 {
                                options.push(sdk::OptionItem::title_only(
                                    "Type something… (自由输入)".to_string(),
                                ));
                            }
                            AskUserSlot {
                                id: req
                                    .tool_call_id
                                    .clone()
                                    .unwrap_or_else(|| format!("{}-{i}", req.request_id.as_str())),
                                question_seq: i,
                                question: q.prompt.clone(),
                                options,
                                llm_option_count: llm_count,
                                multi_select: q.allow_multi,
                                default: q.default.clone(),
                                answer: None,
                            }
                        })
                        .collect();
                    self.show_ask_user_batch(req.request_id.clone(), slots);
                    if !questions.is_empty() {
                        extra_effects.push(Effect::SendTerminalNotification {
                            title: "aemeath".into(),
                            body: "等待你的回答".into(),
                        });
                    }
                }
                self.mark_output_dirty();
            }
            // RunStep Started 不再用于取消 identity（取消统一经无 identity 的
            // `CancelCurrentRun`，Runtime 控制面裁决当前执行单元）；该事件仅经
            // 下游 adapter/activity 链路驱动展示。
            // #740：ModelList / SessionList 是 /model 对话框与 /resume 补全的
            // 唯一数据源，在此显式消费写入 SessionState 缓存，NEVER 静默丢弃。
            TuiRuntimeEvent::ModelList { models } => {
                let models: Vec<sdk::ModelSummary> = models
                    .iter()
                    .map(|model| sdk::ModelSummary {
                        provider: model.provider.clone(),
                        id: model.id.clone(),
                        name: model.name.clone(),
                        context_window: model.context_window,
                        max_tokens: model.max_tokens,
                    })
                    .collect();
                if let Some(display) = self.session.sync_current_model_display_from_list(&models) {
                    self.apply_agent_intent(AgentIntent::RuntimePresentation(
                        crate::tui::model::runtime_presentation::RuntimePresentationIntent::ProviderModel {
                            provider: self
                                .model
                                .runtime_presentation
                                .provider()
                                .map(ToOwned::to_owned)
                                .or_else(|| {
                                    self.session
                                        .bound_model
                                        .as_ref()
                                        .map(|(provider, _)| provider.clone())
                                }),
                            model_id: Some(display),
                        },
                    ));
                }
                self.session.cache_models(models);
                if std::mem::take(&mut self.session.model_selection_pending) {
                    self.present_model_selection_dialog();
                }
            }
            TuiRuntimeEvent::SessionList { sessions } => {
                self.session.cache_sessions(
                    sessions
                        .iter()
                        .map(|session| (session.id.clone(), session.summary.clone()))
                        .collect(),
                );
            }
            TuiRuntimeEvent::Done { duration_ms, .. } => {
                // Done 只收敛 App 级 processing；活动展示由 typed Run status 收敛。
                self.chat.stop_processing();
                self.mark_output_dirty();
                // 回合完成 → OSC 777 桌面通知（副作用经 Effect 由 executor 执行），
                // 携带 session 上下文：项目名、分支、当前 prompt。
                let notification =
                    crate::tui::effect::terminal_notification::turn_complete_notification(
                        &crate::tui::effect::terminal_notification::TurnCompleteNotificationContext {
                            prompt: crate::tui::effect::terminal_notification::latest_user_prompt(
                                self.model.conversation.timeline.items(),
                            )
                            .as_deref(),
                            path_base: self.model.workspace_provider.path_base(),
                            branch: self.model.workspace_provider.branch(),
                            duration_ms: *duration_ms,
                        },
                    );
                extra_effects.push(Effect::SendTerminalNotification {
                    title: notification.0,
                    body: notification.1,
                });
            }
            TuiRuntimeEvent::Cancelled { .. } => {
                // Cancelled 是用户主动取消，不是回合完成，NEVER 发送通知。
                self.chat.stop_processing();
                self.mark_output_dirty();
            }
            _ => {}
        }
        let mapping = map_runtime_event(&event);
        if let Some(kind) = diagnostic_kind {
            crate::tui::log_trace!(
              "event_delivery boundary=tui_mapper kind={} outcome=mapped conversation_intents={} diagnostic_intents={} session_intents={}",
              kind,
              mapping.conversation.len(),
              mapping.diagnostic.len(),
              mapping.session.len()
          );
        }
        let model_result = reduce_agent_event(&mut self.model, mapping);
        self.refresh_live_status_from_model();
        if let Some(kind) = diagnostic_kind {
            crate::tui::log_trace!(
                "event_delivery boundary=tui_reducer kind={} outcome=reduced timeline_items={} queued={} revision={} dirty_output={} effects={}",
                kind,
                self.model.conversation.timeline.items().len(),
                self.model.conversation.queued_submissions.len(),
                self.model.conversation.revision(),
                model_result.dirty.output,
                model_result.effects.len()
            );
        }
        crate::tui::update::dirty::merge_dirty(&mut self.view_state.dirty, model_result.dirty);
        let mut effects = model_result.effects;
        effects.extend(extra_effects);
        UpdateResult {
            effects,
            spawn_effect: None,
        }
    }

    pub(crate) fn output_document_width(&self) -> u16 {
        // 宽度真相源：本帧 output 区域（`App::draw` 在拿到 frame 后立即同步到 rect，
        // 再触发 document 重建）。不要改成读 draw 之前的事件/轮询状态——那条路径会漏报。
        self.layout
            .output_area_rect
            .width
            .saturating_sub(SCROLLBAR_RESERVE_COLS)
            .max(1)
    }

    pub(crate) fn refresh_output_document_from_model(&mut self) -> Option<Effect> {
        let before_lines = self.output_area.document().total_lines();
        let revision = self.model.conversation.revision();
        let current_workspace_root: Option<String> = self
            .model
            .workspace_provider
            .workspace_root()
            .map(ToOwned::to_owned);
        let width = self.output_document_width();
        let cache = &mut self.output_view;
        let workspace_root = current_workspace_root.as_deref().map(std::path::Path::new);
        let requested_window = crate::tui::view_model::OutputRenderWindow {
            line_limit: self.view_state.output.render_line_limit(),
            tail_offset: self.view_state.output.history_window_tail_offset,
        };
        let requested_window = if requested_window.line_limit >= usize::MAX / 2 {
            crate::tui::view_model::OutputRenderWindow::all()
        } else {
            requested_window
        };
        let materialized = cache.retained.materialize_window(
            &self.model.conversation,
            &self.model.display_history,
            workspace_root,
            requested_window,
        );
        let indexed_items = materialized.indexed_items;
        if let Some(request) = materialized.missing_history_request {
            let request_key = (
                request.session_id.clone(),
                request.generation_revision,
                request.member_names.clone(),
            );
            if cache.loading_history_window.as_ref() != Some(&request_key) {
                cache.loading_history_window = Some(request_key);
                return Some(Effect::LoadDisplayHistoryWindow { request });
            }
        } else {
            cache.loading_history_window = None;
        }
        let sync_stats = materialized.stats;
        #[cfg(test)]
        crate::tui::render::performance::record_retained_view_sync(
            sync_stats.touched_roots,
            sync_stats.created_roots,
            sync_stats.reused_roots,
            sync_stats.rebuilt_roots,
        );
        let need_rebuild = sync_stats.did_rebuild || sync_stats.touched_roots > 0;
        if need_rebuild {
            self.assemble_count = self.assemble_count.saturating_add(1);
        }
        let view_model = &materialized.view_model;
        let root_count = view_model.roots.len();
        // 文档构建（含各 block 的字符串处理）放在 draw 之外，draw 循环的 catch_unwind
        let rebuilt_anchor: Option<(RenderedLineAnchor, usize)> =
            if !self.view_state.output.auto_scroll {
                let old_total_lines = self.output_area.document().total_lines();
                let old_max_start =
                    old_total_lines.saturating_sub(self.view_state.output.last_visible_height);
                let old_visible_start = old_max_start
                    .saturating_sub(self.view_state.output.scroll_offset)
                    .min(old_max_start);
                let old_visible_end = old_visible_start
                    .saturating_add(self.view_state.output.last_visible_height)
                    .min(old_total_lines);
                self.output_area
                    .document()
                    .stable_line_anchor_in_range(old_visible_start..old_visible_end)
            } else {
                None
            };
        crate::tui::log_debug!(
            "tui.output.window_rebuild stage=request revision={} width={} term_width={} indexed_items={} roots={} before_document_lines={} requested_line_limit={} requested_tail_offset={} scroll_offset={} auto_scroll={} visible_height={} source_total_lines={} need_view_model_rebuild={}",
            revision,
            width,
            self.output_area.term_width,
            indexed_items,
            root_count,            before_lines,
            requested_window.line_limit,
            requested_window.tail_offset,
            self.view_state.output.scroll_offset,
            self.view_state.output.auto_scroll,
            self.view_state.output.last_visible_height,
            self.view_state.output.source_total_lines,
            need_rebuild
        );
        let render_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.output_document_renderer.render_model_window(
                view_model,
                width,
                self.output_area.term_width,
                self.view_state.animation.spinner_frame,
                self.model.ui_preferences.markdown_spacing(),
                requested_window,
            )
        }));
        let document = match render_result {
            Ok(result) => {
                let source_total_lines = result.source_total_lines;
                let result_document_lines = result.document.total_lines();
                self.view_state
                    .output
                    .observe_source_document(source_total_lines);
                if let Some((anchor, screen_row)) = rebuilt_anchor.as_ref() {
                    if let Some(anchor_line) = result.document.line_index_for_anchor(anchor) {
                        self.view_state.output.pin_rebuilt_document_to_anchor(
                            result_document_lines,
                            anchor_line.saturating_sub(*screen_row),
                        );
                    } else {
                        crate::tui::log_debug!(
                            "tui.output.window_anchor matched=false result_document_lines={} scroll_offset={} tail_offset={}",
                            result_document_lines,
                            self.view_state.output.scroll_offset,
                            self.view_state.output.history_window_tail_offset
                        );
                    }
                }
                let window_changed = self.view_state.output.render_line_limit()
                    != requested_window.line_limit
                    || self.view_state.output.history_window_tail_offset
                        != requested_window.tail_offset;
                if window_changed {
                    self.mark_output_dirty();
                }
                crate::tui::log_debug!(
                    "tui.output.window_rebuild stage=result requested_line_limit={} requested_tail_offset={} source_total_lines={} result_document_lines={} after_line_limit={} after_tail_offset={} window_changed={} dirty_output={} scroll_offset={} auto_scroll={}",
                    requested_window.line_limit,
                    requested_window.tail_offset,
                    source_total_lines,
                    result_document_lines,
                    self.view_state.output.render_line_limit(),
                    self.view_state.output.history_window_tail_offset,
                    window_changed,
                    self.view_state.dirty.output,
                    self.view_state.output.scroll_offset,
                    self.view_state.output.auto_scroll
                );
                result.document
            }
            Err(_) => {
                crate::tui::log_warn!(
                    "tui.output.refresh_document panicked; keeping previous document"
                );
                self.apply_agent_intent(crate::tui::update::intent::AgentIntent::Conversation(
                    ConversationIntent::SetStatusNotice(SetStatusNotice(StatusNotice::warning(
                        "渲染失败，已记录 panic.log",
                    ))),
                ));
                return None;
            }
        };
        crate::tui::log_trace!(
            "tui.output.history_metrics source_lines={} render_limit={} tail_offset={} before_lines={} scroll_offset={} auto_scroll={} visible_height={} pending_load_older={}",
            self.view_state.output.source_total_lines,
            self.view_state.output.render_line_limit(),
            self.view_state.output.history_window_tail_offset,
            before_lines,
            self.view_state.output.scroll_offset,
            self.view_state.output.auto_scroll,
            self.view_state.output.last_visible_height,
            self.view_state.output.pending_load_older
        );
        let after_lines = document.total_lines();
        crate::tui::log_trace!(
            "tui.output.refresh_document revision={} width={} term_width={} spinner_frame={} roots={} timeline_items={} chats={} before_lines={} after_lines={} rebuilt={}",
            revision,
            width,
            self.output_area.term_width,            self.view_state.animation.spinner_frame,
            root_count,
            self.model.conversation.timeline.items().len(),
            self.model.conversation.chats.len(),
            before_lines,
            after_lines,
            need_rebuild
        );
        self.view_state.output.remap_selection_lines(|line| {
            let old = self.output_area.document();
            if line >= old.total_lines() {
                // 状态栏虚拟行位于文档末尾之后。
                return Some(document.total_lines() + (line - old.total_lines()));
            }
            document.line_index_for_anchor(&old.line_anchor_at(line)?)
        });
        self.output_area.replace_window(document, view_model);
        None
    }

    pub(crate) fn flush_dirty_view_models(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.view_state.dirty.output {
            if let Some(effect) = self.refresh_output_document_from_model() {
                effects.push(effect);
            }
            self.view_state.dirty.clear_output();
        }
        if self.view_state.dirty.status {
            self.view_state.dirty.clear_status();
        }
        effects
    }
    pub(crate) fn apply_agent_intent(
        &mut self,
        intent: crate::tui::update::intent::AgentIntent,
    ) -> crate::tui::update::root_reducer::TuiUpdateResult {
        let result = crate::tui::update::root_reducer::reduce_intent(&mut self.model, intent);
        crate::tui::update::dirty::merge_dirty(&mut self.view_state.dirty, result.dirty.clone());
        result
    }

    pub(crate) fn mark_output_dirty(&mut self) {
        self.view_state.dirty.mark_output();
    }

    fn apply_config_view(&mut self, view: &crate::tui::adapter::tui_runtime_event::TuiConfigView) {
        self.config_view.model_name = view.model_name.clone();
        self.config_view.provider = view.provider.clone();
        self.config_view.has_api_key = view.has_api_key;
        self.config_view.permission_mode = view.permission_mode.clone();
        self.config_view.markdown = view.markdown;
        self.config_view.verbose = view.verbose;
        self.config_view.context_size = view.context_size;
        self.config_view.logging_level = view.logging_level.clone();
        self.config_view.markdown_spacing = match view.markdown_spacing.mode() {
            crate::tui::render::output::spacing::MarkdownSpacingMode::Normal => {
                sdk::MarkdownSpacingModeView::Normal
            }
            crate::tui::render::output::spacing::MarkdownSpacingMode::Compact => {
                sdk::MarkdownSpacingModeView::Compact
            }
        };
        self.config_view.markdown_spacing_overrides =
            markdown_spacing_overrides_to_sdk(view.markdown_spacing.overrides());
    }

    pub(crate) fn status_view_model(&self) -> crate::tui::view_model::StatusViewModel {
        crate::tui::view_assembler::status::StatusViewAssembler::assemble_status_view(
            &self.model.conversation,
            &self.model.runtime_presentation,
            &self.model.workspace_provider,
            Some(&self.model.session),
            &self.model.diagnostic,
            &self.config_view.permission_mode,
            self.local_bin_restart_required,
        )
    }

    pub(crate) fn dialog_view_model(&self) -> Option<crate::tui::view_model::DialogViewModel> {
        crate::tui::view_assembler::dialog::DialogViewAssembler::assemble_from_diagnostic(
            &self.model.diagnostic,
        )
    }

    /// 据 typed Main Run snapshot、task lines、queued submissions 与纯动画态
    /// 派生实时状态行 ViewModel。
    pub(crate) fn live_status_view_model(&self) -> crate::tui::view_model::LiveStatusViewModel {
        let queued_texts = self.queued_input_texts_by_arrival_order();
        crate::tui::view_assembler::live_status::LiveStatusAssembler::assemble(
            &self.model.conversation,
            &self.view_state.run_activity,
            &self.view_state.spinner,
            &queued_texts,
        )
    }

    /// 排队中的消息与控制命令，按入队序号合并成提交顺序（#1816）。
    ///
    /// 两类占位分列存储（消息进输出时间线、命令不进），但对用户是同一条队列；
    /// 入队序号同源（UUIDv7），因此字符串序即提交序。
    fn queued_input_texts_by_arrival_order(&self) -> Vec<String> {
        let mut queued: Vec<(&str, &str)> = self
            .model
            .conversation
            .queued_submissions
            .iter()
            .map(|submission| (submission.input_id.as_str(), submission.text.as_str()))
            .chain(
                self.model
                    .conversation
                    .queued_commands
                    .iter()
                    .map(|command| (command.input_id.as_str(), command.text.as_str())),
            )
            .collect();
        queued.sort_unstable_by(|left, right| left.0.cmp(right.0));
        queued
            .into_iter()
            .map(|(_, text)| text.to_string())
            .collect()
    }

    /// 渲染前维护 live-status 相关 view_state：
    /// - active 且 verb 为空时选择动词；
    /// - active 时同步 phase，phase 变化只重置 phase 计时；
    /// - inactive 时清空动画状态，保证下次激活重新计时。
    ///
    /// OutputArea render 直接消费 `live_status_view_model()`，不再写 widget mirror。
    ///
    /// verb/active 检测属 effectful 边界（rng/激活检测），故放在此渲染前的副作用处，
    /// 而非纯 reducer。
    pub(crate) fn refresh_live_status_from_model(&mut self) {
        let activity_summary =
            crate::tui::view_assembler::activity_summary::ActivitySummaryAssembler::assemble(
                self.model.conversation.activity_observations(),
            );
        if let Some(summary) = activity_summary.as_ref() {
            let state = &self.view_state.run_activity;
            let root_changed = state.root_timing_identity()
                != Some((
                    summary.root_activity_id.as_str(),
                    summary.root_timing_revision,
                ));
            let primary = summary.primary.as_ref();
            let primary_changed = state.phase_timing_identity()
                != primary.map(|primary| (primary.activity_id.as_str(), primary.timing_revision));
            if root_changed || primary_changed {
                crate::tui::log_debug!(
                    "[ACTIVITY_TIMING] summary_selected run_id={} root_activity_id={} root_revision={} total_elapsed_ms={} primary_activity_id={} phase_revision={} phase_elapsed_ms={} root_changed={} phase_changed={}",
                    summary.run_id.as_str(),
                    summary.root_activity_id,
                    summary.root_timing_revision,
                    summary.total_elapsed_ms,
                    primary.map_or("-", |primary| primary.activity_id.as_str()),
                    primary.map_or(0, |primary| primary.timing_revision),
                    primary.map_or(0, |primary| primary.elapsed_ms),
                    root_changed,
                    primary_changed,
                );
            }
        }
        self.view_state
            .run_activity
            .sync_activity_summary(activity_summary.as_ref(), std::time::Instant::now());
        if self.view_state.run_activity.verb.is_empty() && activity_summary.is_some() {
            self.view_state.spinner.pick_verb();
            self.view_state.run_activity.verb = self.view_state.spinner.verb.clone();
        }
        self.view_state.run_activity.frame = self.view_state.spinner.frame;
    }
    /// 根据当前 document 与 layout/live-status 投影同步 OutputViewState 滚动真相。
    /// 每帧渲染前调用；OutputArea render 直接消费 view_state.output，不再写 widget 镜像。
    pub(crate) fn refresh_output_scroll_from_view_state(&mut self) {
        let visible_height = self
            .output_area
            .visible_height(self.layout.output_area_rect, &self.live_status_view_model());
        self.view_state
            .output
            .sync_document_metrics(self.output_area.document().total_lines(), visible_height);
        // #70 phase 2：output selection/scroll render 直接消费 view_state.output，无 widget 镜像写回。
        // #70 phase 2：status 选区 render 直接消费 view_state.status_sel，无 widget 镜像写回。
        // #70 phase 2：input 选区 render 直接消费 view_state.input_sel，无 widget 镜像写回。
    }
}

/// Type alias so update.rs can use `App` without circular path
use super::App;
