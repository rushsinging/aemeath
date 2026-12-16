use crate::args::Args;
use std::io::IsTerminal;

mod constants;
pub(crate) mod no_tui;

/// 从 CLI args 创建 AgentClient（原 runtime_adapter::agent_client_from_args）。
pub(crate) async fn build_client_from_cli_args(
    args: composition::runtime::AgentArgs,
) -> Result<std::sync::Arc<dyn sdk::AgentClient>, sdk::SdkError> {
    composition::app::build_agent_client(args).await
}

fn initial_tui_resume_backing(
    bootstrap: &composition::app::AgentClientBootstrap,
) -> Option<sdk::LocalSessionResumeBacking> {
    bootstrap.startup_resume.clone()
}

fn should_emit_cli_frontend_started_log() -> bool {
    true
}

fn should_emit_quiet_cli_diagnostic_log(quiet: bool) -> bool {
    quiet
}

/// no-TUI（quiet）模式启动提醒：每条 notice 渲染为一行 stderr 文本
/// （不污染 stdout 对话流）。
fn render_startup_notices_for_no_tui(notices: &[composition::systemone::StartupNotice]) -> String {
    notices
        .iter()
        .map(|notice| notice.message.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// TUI 模式启动提醒：每条 notice 经 append_system_notice 进入对话流，恰好
/// 渲染一次；bootstrap 之外的路径不追加。
fn apply_startup_notices_to_tui(
    app: &mut crate::tui::App,
    notices: &[composition::systemone::StartupNotice],
) {
    for notice in notices {
        app.append_system_notice(notice.message.clone());
    }
}

async fn run_frontend_with_audit_drain<F, Fut, DrainFuture, Error>(
    client: std::sync::Arc<dyn sdk::AgentClient>,
    drain: Option<DrainFuture>,
    frontend: F,
) -> Result<(), Error>
where
    F: FnOnce(std::sync::Arc<dyn sdk::AgentClient>) -> Fut,
    Fut: std::future::Future<Output = Result<(), Error>>,
    DrainFuture: std::future::Future<Output = ()>,
{
    let result = frontend(client).await;
    if let Some(drain) = drain {
        drain.await;
    }
    result
}

/// 主聊天逻辑 — 瘦身入口（CLI 通过 composition 装配 runtime）。
pub(crate) async fn run_chat(args: Args) {
    let startup_connect = args.startup_connect;
    let no_osc8 = args.no_osc8;
    let quiet = args.quiet;
    let interactive = !quiet && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    match composition::app::prepare_first_chat(interactive).await {
        Ok(Some(first_chat)) => {
            match crate::subcommand::connect_command::run_connect_command_with_origin(
                first_chat.forms.clone(),
                sdk::ConfigFormOrigin::FirstChatBootstrap,
            )
            .await
            {
                Ok(sdk::ConfigFormTerminal::Completed { .. }) => {}
                Ok(sdk::ConfigFormTerminal::Cancelled) => {
                    if let Err(error) = first_chat.rollback().await {
                        eprintln!("Error: {error}");
                    }
                    return;
                }
                Err(error) => {
                    if let Err(rollback_error) = first_chat.rollback().await {
                        eprintln!("Error: {rollback_error}");
                    }
                    eprintln!("Error: {error}");
                    return;
                }
            }
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("Error: {error}");
            return;
        }
    }
    let args_for_bootstrap = args.clone();
    let mut bootstrap =
        match composition::app::build_agent_bootstrap(args_for_bootstrap.into()).await {
            Ok(bootstrap) => bootstrap,
            // `aemeath connect` 的目的就是配置模型：装配失败（如未指定模型）
            // 时先在 TUI 外跑一次全屏向导（stdin/stdout 仍是终端），保存后
            // 重新装配进入主 TUI，而不是直接退出。
            Err(error) if startup_connect && interactive => {
                let fallback = composition::app::build_connect_bootstrap()
                    .await
                    .unwrap_or_else(|bootstrap_error| {
                        crate::fatal_error::report_fatal(bootstrap_error)
                    });
                match crate::subcommand::connect_command::run_connect_command_with_origin(
                    fallback.forms,
                    sdk::ConfigFormOrigin::ExplicitCommand,
                )
                .await
                {
                    Ok(sdk::ConfigFormTerminal::Completed { .. }) => {}
                    _ => crate::fatal_error::report_fatal(error),
                }
                composition::app::build_agent_bootstrap(args.into())
                    .await
                    .unwrap_or_else(|retry_error| crate::fatal_error::report_fatal(retry_error))
            }
            Err(error) => crate::fatal_error::report_fatal(error),
        };
    let session_id = bootstrap.session_id.clone();
    let frontend_context = composition::delivery_logging::create_session_scope(
        composition::delivery_logging::capture(),
        &session_id,
    );
    composition::delivery_logging::instrument(frontend_context, async move {
        // #636 D3: session lock —— 防止两个 aemeath 实例同时操作同一 session。
        let _session_lock = match crate::session_lock::try_acquire_or_prompt(&session_id, quiet) {
            Ok(lock) => lock,
            Err(crate::session_lock::AcquireError::Denied) => {
                std::process::exit(4);
            }
            Err(error) =>crate::fatal_error::report_fatal(format!("session lock acquire failed: {error}")),
        };
        if should_emit_cli_frontend_started_log() {
            crate::tui::log_info!("chat frontend started: quiet={quiet} session={session_id}");
        }

        if quiet {
            if should_emit_quiet_cli_diagnostic_log(quiet) {
                crate::tui::log_info!("quiet chat started: session={session_id}");
            }
            let startup_notice_text = render_startup_notices_for_no_tui(&bootstrap.startup_notices);
            if !startup_notice_text.is_empty() {
                eprintln!("{startup_notice_text}");
            }
            let client = bootstrap.client.clone();
            let command_router = bootstrap.command_router.clone();
            let quiet_session_id = session_id.clone();
            let audit_drain = bootstrap
                .session_audit
                .take()
                .map(|session_audit| async move { session_audit.shutdown().await });
            run_frontend_with_audit_drain(
                client,
                audit_drain,
                move |client| async move {
                    crate::chat::no_tui::run_no_tui_chat(
                        client,
                        quiet_session_id,
                        command_router,
                    )
                    .await
                },
            )            .await
            .unwrap_or_else(|error|crate::fatal_error::report_fatal(error));
            return;
        }

        let startup_resume = initial_tui_resume_backing(&bootstrap);
        let mut app =
            crate::tui::App::from_workspace(bootstrap.session_id, bootstrap.workspace, bootstrap.model_display);
        app.agent_client = Some(bootstrap.client.clone());
        app.display_history_query = Some(bootstrap.display_history_query.clone());
        app.user_agent = bootstrap.user_agent;        app.config_view = bootstrap.config_view.clone();
        app.connect_forms = Some(bootstrap.forms.clone());
        app.startup_connect = startup_connect;
        app.apply_agent_intent(
            crate::tui::update::intent::AgentIntent::UiPreferences(
                crate::tui::model::ui_preferences::UiPreferencesIntent::MarkdownSpacingChanged(
                    crate::tui::render::output::spacing::MarkdownSpacingPolicy::from(
                        &bootstrap.config_view,
                    ),
                ),
            ),
        );
        app.session.memory_config = bootstrap.memory_config;
        app.set_skill_snapshot(bootstrap.skill_snapshot);
        app.set_commands(bootstrap.command_catalog, bootstrap.command_router);
        apply_startup_notices_to_tui(&mut app, &bootstrap.startup_notices);
        // 在 run() 之前设置启动上下文（替代 18 参数注入）
        app.apply_agent_intent(
            crate::tui::update::intent::AgentIntent::RuntimePresentation(
                crate::tui::model::runtime_presentation::RuntimePresentationIntent::ContextSize(
                    bootstrap.context_size as u64,
                ),
            ),
        );
        app.apply_agent_intent(
            crate::tui::update::intent::AgentIntent::RuntimePresentation(
                crate::tui::model::runtime_presentation::RuntimePresentationIntent::Thinking {
                    enabled: bootstrap.thinking,
                    level: crate::tui::adapter::event_mapping::reasoning_level_view(
                        bootstrap.reasoning_level,
                    ),
                },
            ),
        );
        // #2032：模型全档映射表（/think 对话框逐档映射标注，runtime 权威计算）。
        app.apply_agent_intent(
            crate::tui::update::intent::AgentIntent::RuntimePresentation(
                crate::tui::model::runtime_presentation::RuntimePresentationIntent::ReasoningCapability {
                    effort_map: bootstrap
                        .reasoning_effort_map
                        .iter()
                        .map(|mapping| {
                            (
                                crate::tui::adapter::event_mapping::reasoning_level_view(
                                    mapping.requested,
                                ),
                                crate::tui::adapter::event_mapping::reasoning_level_view(
                                    mapping.effective,
                                ),
                            )
                        })
                        .collect(),
                },
            ),
        );
        if let Some(resume) = startup_resume {
            crate::tui::log_debug!(
                "resume_lifecycle boundary=cli_to_tui stage=startup_view_received session_id={} steps={} messages={}",
                resume.session_id,
                resume.steps.len(),
                resume
                    .steps
                    .iter()
                    .map(|step| step.messages().count())
                    .sum::<usize>()
            );
            app.restore_startup_backing(resume);
        } else {
            crate::tui::log_debug!(
                "resume_lifecycle boundary=cli_to_tui stage=startup_view_absent session_id={}",
                app.session.session_id()
            );
        }
        let client = bootstrap.client.clone();
        let audit_drain = bootstrap
            .session_audit
            .take()
            .map(|session_audit| async move { session_audit.shutdown().await });
        run_frontend_with_audit_drain(
            client,
            audit_drain,
            move |client| async move { app.run(client, no_osc8).await },
        )        .await
        .unwrap_or_else(|error| {
            crate::tui::log_error!("TUI error: {error}");
           crate::fatal_error::report_fatal(error)
        });
        println!("aemeath --resume {}", session_id);
    })
    .await;
}

#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
