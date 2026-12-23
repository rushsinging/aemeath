//! 模型解析与查找逻辑

use crate::config::models::error::ModelResolveError;
use crate::config::models::types::*;

impl ModelsConfig {
    pub fn resolve_model_selection(
        &self,
        selection: &str,
    ) -> Result<ResolvedModel, ModelResolveError> {
        self.resolve_selection_with(selection, find_model_in_provider)
    }

    /// 持久化的是完整模型 ID。显示名相同或近似的条目不能接替已删除的模型。
    pub(crate) fn resolve_session_key(
        &self,
        selection: &str,
    ) -> Result<ResolvedModel, ModelResolveError> {
        self.resolve_selection_with(selection, |source, id| {
            source.models.iter().find(|model| model.id == id)
        })
    }

    fn resolve_selection_with(
        &self,
        selection: &str,
        lookup: impl for<'a> FnOnce(&'a ProviderModelsConfig, &str) -> Option<&'a ModelEntryConfig>,
    ) -> Result<ResolvedModel, ModelResolveError> {
        let (source_query, model_query) =
            selection
                .split_once('/')
                .ok_or_else(|| ModelResolveError::InvalidFormat {
                    selection: selection.to_string(),
                })?;
        if source_query.is_empty() || model_query.is_empty() {
            return Err(ModelResolveError::InvalidFormat {
                selection: selection.to_string(),
            });
        }

        let available_sources = self.available_source_keys();
        let (source_key, source_config) =
            self.provider_entry(source_query)
                .ok_or_else(|| ModelResolveError::UnknownSource {
                    source: source_query.to_string(),
                    available_sources: available_sources.clone(),
                })?;

        let model = lookup(source_config, model_query).cloned().ok_or_else(|| {
            ModelResolveError::UnknownModel {
                source: source_key.clone(),
                query: model_query.to_string(),
                available_models: available_model_labels(source_config),
            }
        })?;

        let driver = source_config.driver.clone();

        Ok(ResolvedModel {
            source_key: source_key.clone(),
            source_config: source_config.clone(),
            model,
            driver,
        })
    }

    pub fn resolve_default_model(&self) -> Result<ResolvedModel, ModelResolveError> {
        if !self.default.is_empty() {
            return self.resolve_model_selection(&self.default);
        }

        let mut candidates = self
            .providers
            .iter()
            .filter_map(|(source_key, source_config)| {
                source_config
                    .models
                    .first()
                    .map(|model| (source_key, source_config, model))
            });
        let first = candidates.next();
        if let Some((source_key, source_config, model)) = first {
            if candidates.next().is_none() && source_config.models.len() == 1 {
                let driver = source_config.driver.clone();
                return Ok(ResolvedModel {
                    source_key: source_key.clone(),
                    source_config: source_config.clone(),
                    model: model.clone(),
                    driver,
                });
            }
        }

        Err(ModelResolveError::MissingSelection {
            available_sources: self.available_source_keys(),
        })
    }

    pub fn available_source_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.providers.keys().cloned().collect();
        keys.sort();
        keys
    }

    /// List all available models as (source_key, model_entry) pairs.
    pub fn list_models(&self) -> Vec<(String, ModelEntryConfig)> {
        let mut result = Vec::new();
        for (source_key, source_config) in &self.providers {
            for model in &source_config.models {
                result.push((source_key.clone(), model.clone()));
            }
        }
        result.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.id.cmp(&b.1.id)));
        result
    }

    /// Find a model by "<source>/<model>" selection string. Matches in order:
    ///  1. exact `id`
    ///  2. exact `name`
    ///  3. normalized `name` (case-insensitive, decorative chars stripped —
    ///     e.g. `DeepSeek-V4-Pro` matches `DeepSeek-V4-Pro ⚡`)
    ///  4. normalized `id`
    ///
    /// Exact `id` wins over another entry's display `name`: dialog keys and
    /// persisted selections carry IDs, while manually typed display names remain
    /// supported as the next fallback when no ID matches.
    ///
    /// Normalization keeps only alphanumerics, `-`, `_`, `.` and lowercases,
    /// so trailing ⚡/emoji decoration in display names doesn't require the
    /// user to type the exact symbol when setting `"default"`.
    pub fn find_model(
        &self,
        query: &str,
    ) -> Option<(String, ProviderModelsConfig, ModelEntryConfig)> {
        let (source_query, model_query) = query.split_once('/')?;
        let (source_key, source_config) = self.provider_entry(source_query)?;
        let source_key = source_key.clone();
        let source_config = source_config.clone();
        find_model_in_provider(&source_config, model_query)
            .cloned()
            .map(|model| (source_key, source_config, model))
    }

    /// Look up a source entry by exact provider key.
    pub fn provider(&self, name: &str) -> Option<&ProviderModelsConfig> {
        self.provider_entry(name).map(|(_, v)| v)
    }

    /// 内部方法：大小写敏感查找 provider 条目。
    fn provider_entry(&self, name: &str) -> Option<(&String, &ProviderModelsConfig)> {
        self.providers.get_key_value(name)
    }

    /// 统一的模型选择入口：CLI `--model` 参数优先，否则使用配置默认值。
    ///
    /// 等价于旧 `select_model_for_run()`，现在由 `Config` 的调用方直接使用：
    /// ```ignore
    /// let model = config.models.select_for_run(args.model.as_deref())?;
    /// ```
    pub fn select_for_run(
        &self,
        requested: Option<&str>,
    ) -> Result<ResolvedModel, ModelResolveError> {
        if let Some(selection) = requested.filter(|s| !s.trim().is_empty()) {
            self.resolve_model_selection(selection)
        } else {
            self.resolve_default_model()
        }
    }
}

// === 共享辅助函数 ===

/// 在指定 provider 中按 ID/名称查找模型（含模糊匹配）。
/// 精确 ID 优先于精确显示名：选择框提交稳定 ID，若某个 ID 恰好也是另一
/// 模型的显示名，解析结果必须指向该 ID，不能被先声明的显示名抢占。
fn find_model_in_provider<'a>(
    source_config: &'a ProviderModelsConfig,
    model_query: &str,
) -> Option<&'a ModelEntryConfig> {
    source_config
        .models
        .iter()
        .find(|m| m.id == model_query)
        .or_else(|| source_config.models.iter().find(|m| m.name == model_query))
        .or_else(|| {
            let norm = normalize_model_key(model_query);
            source_config
                .models
                .iter()
                .find(|m| normalize_model_key(&m.name) == norm)
                .or_else(|| {
                    source_config
                        .models
                        .iter()
                        .find(|m| normalize_model_key(&m.id) == norm)
                })
        })
}

/// 生成可用模型标签列表（用于错误提示）
fn available_model_labels(source_config: &ProviderModelsConfig) -> Vec<String> {
    source_config
        .models
        .iter()
        .map(|m| m.display_label())
        .collect()
}

/// Normalize a model key for fuzzy matching — keep alphanumerics and
/// `-_.`, drop spaces / emoji / decoration, lowercase. Lets
/// `"DeepSeek-V4-Pro"` match `"DeepSeek-V4-Pro ⚡"`.
pub(crate) fn normalize_model_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}
