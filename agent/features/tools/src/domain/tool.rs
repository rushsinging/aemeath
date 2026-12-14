use super::ToolExecutionContext;
use crate::domain::{
    types::tool_search::ToolInfo, CommittedTaskChange, ImageData, ToolResult, ToolSuspension,
};
use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;

/// 工具列表查询能力（contract 层定义，由 `ToolRegistry` 实现）。
///
/// 用于 `ToolSearch` 从注册表动态获取已注册工具的完整信息，
/// 避免 contract 层依赖 core 层的 `ToolRegistry` 具体类型。
pub trait ToolListProvider: Send + Sync {
    /// 所有已注册工具的 name 列表。
    fn tool_names(&self) -> Vec<String>;
    /// 按 name 获取工具 description。
    fn tool_description(&self, name: &str) -> Option<String>;
    /// 按 name 获取工具完整信息（含 description、input_schema、is_read_only）。
    fn tool_info(&self, name: &str) -> Option<ToolInfo>;
}

/// Type-erased tool trait（registry 存储这个）。
///
/// 工具源应实现 [`TypedTool`]，用 [`TypedToolAdapter`] 包装后注册。
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;

    /// 按 lang 返回本地化 description（注入 LLM 的 tool schema 用）。
    /// 默认委托 [`description`](Self::description)（默认语言英文），
    /// 需要双语的工具覆盖此方法。
    fn description_for(&self, lang: &str) -> Cow<'_, str> {
        let _ = lang;
        Cow::Borrowed(self.description())
    }

    fn input_schema(&self) -> Value;

    /// 输出数据的 JSON Schema（用于 TUI 结构化显示）。
    /// 默认返回 `Value::Null`。
    fn data_schema(&self) -> Value {
        Value::Null
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    /// 输出直绑声明（#1890）：自声明子进程 stdout/stderr 可直接重定向到
    /// per-task 任务日志文件（descriptor opt-in；未声明工具行为不变）。
    fn background_log_direct(&self) -> bool {
        false
    }

    /// 解析本次调用的 effective `timeout`（秒）。
    ///
    /// 三层优先级：显式 `requested` → 后台档背景预算 → 工具自定义默认值。
    /// 差异化工具覆写本方法并传入自己的默认/上限常量；默认实现即
    /// 「通用工具吃 `DEFAULT_TOOL_TIMEOUT_SECS` / `DEFAULT_TOOL_MAX_TIMEOUT_SECS`」。
    fn get_timeout_secs(&self, requested: Option<u64>, backgrounding_enabled: bool) -> u64 {
        crate::domain::timeout_policy::get_timeout_secs(
            requested,
            crate::domain::constants::DEFAULT_TOOL_TIMEOUT_SECS,
            crate::domain::constants::DEFAULT_TOOL_MAX_TIMEOUT_SECS,
            backgrounding_enabled,
        )
    }

    /// 是否在 input schema 暴露可配置 `timeout`（MCP 动态工具为 false）。
    fn supports_configurable_timeout(&self) -> bool {
        true
    }

    fn cancellation(&self) -> crate::domain::published_language::CancellationDeclaration {
        crate::domain::published_language::CancellationDeclaration::NonCooperative
    }

    fn is_input_safe(&self, _input: &Value) -> bool {
        false
    }

    /// Parse a validated input into a typed suspension without invoking the
    /// legacy asynchronous call path. Most tools complete normally.
    fn suspension(&self, _input: &Value) -> Option<Result<ToolSuspension, String>> {
        None
    }

    /// 一句话调用意图（#1964）：非空 `goal` 优先，否则按工具载荷语义合成。
    /// 供转后台 `invocation_goal` / Watch header 消费。
    fn goal_text(&self, input: &Value) -> String {
        crate::domain::goal_text::resolve(self.name(), input)
    }

    /// Execute the tool（type-erased）。工具源应实现 [`TypedTool`]。
    async fn call(&self, input: Value, ctx: &ToolExecutionContext) -> ToolResult;
}

// ── TypedTool ────────────────────────────────────────────────────

/// Typed tool result（工具源返回这个）。
pub struct TypedToolResult<T: Serialize + Send + 'static> {
    /// 给 LLM 的文本（经 `to_llm_view` text-first 投影）。
    pub text: String,
    /// 结构化数据（adapter 自动序列化为 JSON，给 TUI）。
    pub data: Option<T>,
    pub is_error: bool,
    pub error_kind: Option<crate::domain::ToolErrorKind>,
    pub images: Vec<ImageData>,
    pub task_change: Option<CommittedTaskChange>,
}

impl<T: Serialize + Send + 'static> TypedToolResult<T> {
    pub fn success(text: impl Into<String>, data: T) -> Self {
        Self {
            text: text.into(),
            data: Some(data),
            is_error: false,
            error_kind: None,
            images: vec![],
            task_change: None,
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::error_with_kind(text, crate::domain::ToolErrorKind::InvalidInput)
    }

    pub fn error_with_kind(
        text: impl Into<String>,
        error_kind: crate::domain::ToolErrorKind,
    ) -> Self {
        Self {
            text: text.into(),
            data: None,
            is_error: true,
            error_kind: Some(error_kind),
            images: vec![],
            task_change: None,
        }
    }

    #[must_use]
    pub fn with_task_change(mut self, task_change: Option<CommittedTaskChange>) -> Self {
        self.task_change = task_change;
        self
    }

    /// 添加图片。
    pub fn with_image(mut self, base64: String, media_type: String) -> Self {
        self.images.push(ImageData { base64, media_type });
        self
    }
}
/// Typed tool trait（工具源实现这个）。
#[async_trait]
pub trait TypedTool: Send + Sync {
    type Output: Serialize + Send + 'static;

    fn name(&self) -> &str;
    fn description(&self) -> &str;

    /// 按 lang 返回本地化 description（注入 LLM 的 tool schema 用）。
    ///
    /// 默认委托 [`description`](TypedTool::description)（默认语言英文），保证未覆盖的工具
    /// ——包括无法按 lang 切换的 MCP 动态工具——自动优雅降级。需要双语的工具覆盖此方法，
    /// 从 `share::i18n::tools::xxx(lang)` 取文案。
    fn description_for(&self, lang: &str) -> Cow<'_, str> {
        let _ = lang;
        Cow::Borrowed(self.description())
    }

    fn input_schema(&self) -> Value;

    /// 输出数据的 JSON Schema（用于 TUI 结构化显示）。
    /// 默认返回 `Value::Null`，工具可以覆盖以提供 schema。
    fn data_schema(&self) -> Value {
        Value::Null
    }

    fn is_read_only(&self) -> bool {
        false
    }

    fn is_concurrency_safe(&self) -> bool {
        false
    }

    /// 输出直绑声明（#1890）：自声明子进程 stdout/stderr 可直接重定向到
    /// per-task 任务日志文件（descriptor opt-in；未声明工具行为不变）。
    fn background_log_direct(&self) -> bool {
        false
    }

    /// 解析本次调用的 effective `timeout`（秒），语义同
    /// [`Tool::get_timeout_secs`](crate::domain::Tool::get_timeout_secs)。
    fn get_timeout_secs(&self, requested: Option<u64>, backgrounding_enabled: bool) -> u64 {
        crate::domain::timeout_policy::get_timeout_secs(
            requested,
            crate::domain::constants::DEFAULT_TOOL_TIMEOUT_SECS,
            crate::domain::constants::DEFAULT_TOOL_MAX_TIMEOUT_SECS,
            backgrounding_enabled,
        )
    }

    /// 是否在 input schema 暴露可配置 `timeout`（MCP 为 false）。
    fn supports_configurable_timeout(&self) -> bool {
        true
    }

    fn cancellation(&self) -> crate::domain::published_language::CancellationDeclaration {
        crate::domain::published_language::CancellationDeclaration::NonCooperative
    }

    fn is_input_safe(&self, _input: &Value) -> bool {
        false
    }

    /// Parse a validated input into a typed suspension. Returning `Some` makes
    /// the execution adapter skip [`TypedTool::call`].
    fn suspension(&self, _input: &Value) -> Option<Result<ToolSuspension, String>> {
        None
    }

    /// 一句话调用意图（#1964）。默认与 [`Tool::goal_text`] 同规则。
    fn goal_text(&self, input: &Value) -> String {
        crate::domain::goal_text::resolve(self.name(), input)
    }

    async fn call(&self, input: Value, ctx: &ToolExecutionContext)
        -> TypedToolResult<Self::Output>;
}

// ── TypedToolAdapter ─────────────────────────────────────────────

/// Adapter：[`TypedTool`] → [`Tool`]。
pub struct TypedToolAdapter<T: TypedTool>(pub T);

impl<T: TypedTool> TypedToolAdapter<T> {
    pub fn new(tool: T) -> Self {
        Self(tool)
    }
}

#[async_trait]
impl<T: TypedTool> Tool for TypedToolAdapter<T> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn description(&self) -> &str {
        self.0.description()
    }

    fn description_for(&self, lang: &str) -> Cow<'_, str> {
        self.0.description_for(lang)
    }

    fn input_schema(&self) -> Value {
        // `timeout` 字段注入挪到 catalog 发布（需要会话级后台化开关）。
        self.0.input_schema()
    }

    fn data_schema(&self) -> Value {
        self.0.data_schema()
    }

    fn is_read_only(&self) -> bool {
        self.0.is_read_only()
    }

    fn is_concurrency_safe(&self) -> bool {
        self.0.is_concurrency_safe()
    }

    fn background_log_direct(&self) -> bool {
        self.0.background_log_direct()
    }

    fn get_timeout_secs(&self, requested: Option<u64>, backgrounding_enabled: bool) -> u64 {
        self.0.get_timeout_secs(requested, backgrounding_enabled)
    }

    fn supports_configurable_timeout(&self) -> bool {
        self.0.supports_configurable_timeout()
    }

    fn cancellation(&self) -> crate::domain::published_language::CancellationDeclaration {
        self.0.cancellation()
    }

    fn is_input_safe(&self, input: &Value) -> bool {
        self.0.is_input_safe(input)
    }

    fn suspension(&self, input: &Value) -> Option<Result<ToolSuspension, String>> {
        self.0.suspension(input)
    }

    fn goal_text(&self, input: &Value) -> String {
        self.0.goal_text(input)
    }

    async fn call(&self, input: Value, ctx: &ToolExecutionContext) -> ToolResult {
        let result = self.0.call(input, ctx).await;
        let data = match &result.data {
            Some(data) => serde_json::to_value(data)
                .expect("TypedToolAdapter: data serialization should not fail"),
            None => Value::Null,
        };
        ToolResult {
            text: result.text,
            data,
            is_error: result.is_error,
            error_kind: result.error_kind,
            images: result.images,
            task_change: result.task_change,
        }
    }
}

// Tool 的唯一实现是 TypedToolAdapter（泛型包装，
// 工具源实现 TypedTool 经 adapter 注册，实现权仍在 crate 内）。
