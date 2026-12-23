use crate::tui::effect::effect::Effect;
use crate::tui::render::dialog::Dialog;

impl super::super::App {
    /// 打开 /model 选择对话框：总是先丢弃缓存并请求 `ListModels`，
    /// 由新鲜列表回填后自动打开（显示时刷新，NEVER 用旧缓存直接渲染）。
    pub(super) fn open_model_selection_dialog(&mut self) -> Effect {
        self.session.invalidate_cached_models();
        self.present_model_selection_dialog();
        Effect::SendChatInputEvent {
            event: sdk::ChatInputEvent::ListModels,
        }
    }

    /// 用当前缓存呈现 /model 对话框（纯呈现，不发请求）：
    /// - 缓存未回填（`None`）→ 挂起等待 `ModelList` 事件回填后自动打开；
    /// - 已回填且为空 → 提示真实配置路径；
    /// - 已回填非空 → 打开选择对话框。
    pub(crate) fn present_model_selection_dialog(&mut self) {
        let current = self.session.current_model_display.clone();
        let bound_model = self.session.bound_model.clone();
        let cached = self.session.cached_models.clone().unwrap_or_default();
        let (options, keys) = build_model_dialog_options(&cached, &current, bound_model.as_ref());
        if options.is_empty() {
            if self.session.cached_models.is_none() {
                self.session.model_selection_pending = true;
                self.append_system_notice("Loading model list…");
            } else {
                self.append_system_notice(
                    "No models configured. Add models to ~/.agents/aemeath.json or .agents/aemeath.json",
                );
            }
            return;
        }
        self.layout
            .open_model_dialog(Dialog::select("Select Model", options), keys);
    }
}

/// 由缓存的模型列表构建对话框选项与对应的选择 key（纯函数）。
///
/// 选择 key 始终提交稳定的 `provider/id`；选项文案仍展示显示名。同一来源下
/// 显示名重复时，追加 `(id: ...)` 区分；当前模型标志最多只落在一条选项上。
fn build_model_dialog_options(
    models: &[sdk::ModelSummary],
    current: &str,
    bound_model: Option<&(String, String)>,
) -> (Vec<String>, Vec<String>) {
    let current_index = current_model_index(models, current, bound_model);
    let mut options = Vec::with_capacity(models.len());
    let mut keys = Vec::with_capacity(models.len());
    for (index, model) in models.iter().enumerate() {
        let display_name = model_display_name(model);
        let duplicate_display_name = models
            .iter()
            .filter(|other| {
                other.provider.as_str() == model.provider.as_str()
                    && model_display_name(other) == display_name
            })
            .count()
            > 1;
        let label = if duplicate_display_name {
            format!("{}/{} (id: {})", model.provider, display_name, model.id)
        } else {
            format!("{}/{}", model.provider, display_name)
        };
        let marker = if current_index == Some(index) {
            " ←"
        } else {
            ""
        };
        options.push(format!(
            "{} ctx:{}k max:{}k{}",
            label,
            model.context_window / 1000,
            model.max_tokens / 1000,
            marker,
        ));
        keys.push(format!("{}/{}", model.provider, model.id));
    }
    (options, keys)
}

fn model_display_name(model: &sdk::ModelSummary) -> &str {
    if model.name.is_empty() {
        &model.id
    } else {
        &model.name
    }
}

/// 定位当前模型：已绑定稳定身份时只认 `(provider, id)`；否则先按精确 ID
/// 再按精确显示名匹配（`position` 保证同名时也最多标记一项）。
fn current_model_index(
    models: &[sdk::ModelSummary],
    current: &str,
    bound_model: Option<&(String, String)>,
) -> Option<usize> {
    if let Some((provider, id)) = bound_model {
        return models.iter().position(|model| {
            model.provider.as_str() == provider.as_str() && model.id.as_str() == id.as_str()
        });
    }
    let (provider, rest) = current.split_once('/')?;
    if provider.is_empty() || rest.is_empty() {
        return None;
    }
    models
        .iter()
        .position(|model| model.provider.as_str() == provider && model.id.as_str() == rest)
        .or_else(|| {
            models.iter().position(|model| {
                model.provider.as_str() == provider && model_display_name(model) == rest
            })
        })
}

#[cfg(test)]
#[path = "dialog_tests.rs"]
mod tests;
