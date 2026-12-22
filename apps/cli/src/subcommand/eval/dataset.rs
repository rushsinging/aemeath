//! session dataset 读取：把 content-addressed 存储还原成压缩输入快照。
//!
//! 结构（与 runtime 落盘一致）：
//!   `<session>.dataset/primary/manifest.json`   完整清单或指定 session.wal 已提交前缀的日志头
//!   `<session>.dataset/members/<内容摘要>`       实际 JSON blob
//!
//! 本模块只读，不修改任何文件。

use std::path::{Path, PathBuf};

use serde_json::Value;

#[derive(Debug, Default)]
pub(crate) struct SessionSnapshot {
    pub(crate) session_id: String,
    pub(crate) model: Option<String>,
    pub(crate) previous_summary: Option<String>,
    pub(crate) committed_step_count: usize,
    pub(crate) messages: Vec<Value>,
    /// 压缩后第一个可见 Step（`(run_id, step_id)`）；`None` 表示未压缩。
    pub(crate) compact_start: Option<(String, String)>,
    /// 已压缩历史被摘要覆盖的消息数。
    pub(crate) compacted_message_count: usize,
    /// 已压缩历史被摘要覆盖的消息数（由 steps 顺序推算，见 `compacted_message_count`）。
    pub(crate) steps: Vec<SessionStepMeta>,
    /// F6：真实 loader 的逐引用完整性诊断；手工构造测试为 None。
    pub(crate) completeness: Option<LoadCompleteness>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LoadCompleteness {
    pub(crate) expected_steps: usize,
    pub(crate) loaded_steps: usize,
    pub(crate) missing_step_blobs: usize,
    pub(crate) malformed_references: usize,
    pub(crate) missing_outcomes: usize,
    /// 已加载 Step 内消息容器或元数据类型非法（如 messages 非数组、token 为字符串）。
    pub(crate) malformed_step_contents: usize,
    pub(crate) compact_cursor_loaded: bool,
}

impl LoadCompleteness {
    pub(crate) fn complete(&self) -> bool {
        self.expected_steps == self.loaded_steps
            && self.missing_step_blobs == 0
            && self.malformed_references == 0
            && self.missing_outcomes == 0
            && self.malformed_step_contents == 0
            && self.compact_cursor_loaded
    }
}

/// 单个 committed step 的元数据（不复制消息，只保留定位与终态）。
#[derive(Debug, Default, Clone)]
pub(crate) struct SessionStepMeta {
    pub(crate) run_id: String,
    pub(crate) step_id: String,
    pub(crate) finalize_cause: Option<String>,
    pub(crate) message_count: usize,
    /// usage 缺失时必须保持 None，不得以 0 补齐。
    pub(crate) api_input_tokens: Option<u64>,
    /// Step 耗时缺失时保持 None。
    pub(crate) duration_ms: Option<u64>,
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("读取失败 {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("解析失败 {}: {error}", path.display()))
}

/// 已提交成员索引：成员逻辑名 → `members/` 下不可变内容摘要文件名。
/// 由 storage 在数据集锁内验证 WAL 与清单，不含旧代或未提交正文。
fn member_index(dataset: &Path) -> Result<std::collections::BTreeMap<String, String>, String> {
    composition::session_dataset::committed_session_members(dataset)
}

/// 成员摘要文件名只允许单段普通文件名（不可信清单不得逃逸 `members/`）。
fn is_safe_member_file_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    )
}

/// `members/` 下的普通文件路径；拒绝目录级/成员级 symlink 与路径逃逸。
fn safe_member_path(dataset: &Path, digest: &str) -> Result<PathBuf, String> {
    if !is_safe_member_file_name(digest) {
        return Err(format!("成员摘要文件名不安全: {digest}"));
    }
    let members_dir = dataset.join("members");
    let dir_metadata = std::fs::symlink_metadata(&members_dir)
        .map_err(|error| format!("读取失败 {}: {error}", members_dir.display()))?;
    if dir_metadata.file_type().is_symlink() || !dir_metadata.is_dir() {
        return Err(format!("成员目录不是普通目录 {}", members_dir.display()));
    }
    let path = members_dir.join(digest);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|error| format!("读取失败 {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("成员文件不是普通文件 {}", path.display()));
    }
    Ok(path)
}

fn optional_u64_field(container: &Value, field: &str) -> Result<Option<u64>, ()> {
    match container.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or(()),
    }
}

fn optional_string_field(container: &Value, field: &str) -> Result<Option<String>, ()> {
    match container.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_str().map(|text| Some(text.to_string())).ok_or(()),
    }
}

fn optional_message_array(container: &Value, field: &str) -> Result<Option<Vec<Value>>, ()> {
    match container.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(messages)) => Ok(Some(messages.clone())),
        Some(_) => Err(()),
    }
}

fn load_blob(
    dataset: &Path,
    index: &std::collections::BTreeMap<String, String>,
    name: &str,
) -> Result<Option<Value>, String> {
    let Some(digest) = index.get(name) else {
        return Ok(None);
    };
    let path = safe_member_path(dataset, digest)?;
    read_json(&path).map(Some)
}

/// 与 runtime 的 step 成员命名保持一致（hex 编码）。
pub(crate) fn step_member_name(run_id: &str, step_id: &str) -> String {
    format!("step-{}-{}.json", hex(run_id), hex(step_id))
}

fn hex(value: &str) -> String {
    value.bytes().map(|byte| format!("{byte:02x}")).collect()
}

/// 读取 session：按 committed steps 顺序还原消息序列。
pub(crate) fn load_session(dataset: &Path) -> Result<SessionSnapshot, String> {
    let index = member_index(dataset)?;
    load_session_with_members(dataset, &index)
}

/// 以显式已提交成员索引还原消息序列（解析逻辑入口；索引必须来自
/// `member_index`，测试不得借此绕过生产清单校验）。
pub(crate) fn load_session_with_members(
    dataset: &Path,
    index: &std::collections::BTreeMap<String, String>,
) -> Result<SessionSnapshot, String> {
    let state = load_blob(dataset, index, "session-state.json")?
        .ok_or_else(|| "dataset 缺少 session-state.json".to_string())?;
    let metadata = load_blob(dataset, index, "metadata.json")?.unwrap_or(Value::Null);

    let committed = state
        .get("committed_steps")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut messages = Vec::new();
    let mut steps = Vec::new();
    let mut expected_steps = 0usize;
    let mut loaded_steps = 0usize;
    let mut missing_step_blobs = 0usize;
    let mut malformed_references = 0usize;
    let mut missing_outcomes = 0usize;
    let mut malformed_step_contents = 0usize;
    let mut referenced_steps = std::collections::BTreeSet::new();
    let mut loaded_step_keys = std::collections::BTreeSet::new();
    for reference in &committed {
        expected_steps += 1;
        let (Some(run_id), Some(step_id)) = (
            reference.get("run_id").and_then(Value::as_str),
            reference.get("step_id").and_then(Value::as_str),
        ) else {
            malformed_references += 1;
            continue;
        };
        if run_id.trim().is_empty()
            || step_id.trim().is_empty()
            || !referenced_steps.insert((run_id, step_id))
        {
            malformed_references += 1;
            continue;
        }
        let name = step_member_name(run_id, step_id);
        let Some(blob) = load_blob(dataset, index, &name)? else {
            missing_step_blobs += 1;
            continue;
        };
        let Some(step_value) = blob.get("step").filter(|step| step.is_object()) else {
            missing_outcomes += 1;
            continue;
        };
        if blob["cursor"]["run_id"].as_str() != Some(run_id)
            || blob["cursor"]["step_id"].as_str() != Some(step_id)
            || step_value["step_id"].as_str() != Some(step_id)
        {
            malformed_references += 1;
            continue;
        }
        // outcome 缺失、null 或非对象都属于异常 outcome，不能当作空 Step 计入 loaded。
        let Some(outcome) = step_value
            .get("outcome")
            .filter(|outcome| outcome.is_object())
        else {
            missing_outcomes += 1;
            continue;
        };
        // 用户输入存放在 accepted_input（outcome.messages 只有模型输出与工具结果），
        // 还原压缩前历史时必须把它排在该 step 的最前面。
        let accepted_messages = match step_value.get("accepted_input") {
            None | Some(Value::Null) => Some(Vec::new()),
            Some(input) if input.is_object() => match optional_message_array(input, "messages") {
                Ok(Some(messages)) => Some(messages),
                _ => None,
            },
            Some(_) => None,
        };
        let outcome_messages = match optional_message_array(outcome, "messages") {
            Ok(Some(messages)) => Some(messages),
            _ => None,
        };
        let finalize_cause = optional_string_field(outcome, "finalize_cause");
        let api_input_tokens = optional_u64_field(outcome, "api_input_tokens");
        let duration_ms = optional_u64_field(outcome, "duration_ms");
        let (
            Some(accepted_messages),
            Some(outcome_messages),
            Ok(finalize_cause),
            Ok(api_input_tokens),
            Ok(duration_ms),
        ) = (
            accepted_messages,
            outcome_messages,
            finalize_cause,
            api_input_tokens,
            duration_ms,
        )
        else {
            malformed_step_contents += 1;
            continue;
        };
        let mut step_messages = accepted_messages;
        step_messages.extend(outcome_messages);
        loaded_steps += 1;
        loaded_step_keys.insert((run_id.to_string(), step_id.to_string()));
        messages.extend(step_messages.iter().cloned());
        steps.push(SessionStepMeta {
            run_id: run_id.to_string(),
            step_id: step_id.to_string(),
            finalize_cause,
            message_count: step_messages.len(),
            api_input_tokens,
            duration_ms,
        });
    }

    let session_id = metadata
        .get("id")
        .and_then(Value::as_str)
        .or_else(|| state.get("id").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| {
            dataset
                .file_stem()
                .map(|stem| stem.to_string_lossy().to_string())
                .unwrap_or_default()
        });
    let model = metadata
        .get("metadata")
        .and_then(|value| value.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let previous_summary = state
        .get("compact")
        .and_then(|value| value.get("summary"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let compact_start = state
        .get("compact")
        .and_then(|value| value.get("start_at"))
        .and_then(|cursor| {
            Some((
                cursor.get("run_id")?.as_str()?.to_string(),
                cursor.get("step_id")?.as_str()?.to_string(),
            ))
        });

    let compact_cursor_loaded = compact_start
        .as_ref()
        .is_none_or(|cursor| loaded_step_keys.contains(cursor));
    Ok(SessionSnapshot {
        session_id,
        model,
        previous_summary,
        compacted_message_count: compact_start
            .as_ref()
            .map(|start| compacted_message_count(&steps, start))
            .unwrap_or_default(),
        committed_step_count: committed.len(),
        messages,
        compact_start,
        steps,
        completeness: Some(LoadCompleteness {
            expected_steps,
            loaded_steps,
            missing_step_blobs,
            malformed_references,
            missing_outcomes,
            malformed_step_contents,
            compact_cursor_loaded,
        }),
    })
}

/// 压缩点之前的消息数：`start_at` 之前的 committed steps 即被摘要覆盖的历史。
fn compacted_message_count(steps: &[SessionStepMeta], start: &(String, String)) -> usize {
    steps
        .iter()
        .take_while(|step| &(step.run_id.clone(), step.step_id.clone()) != start)
        .map(|step| step.message_count)
        .sum()
}

/// 枚举所有项目下的会话目录。由加载器报告清单缺失，保留扫描限额和失败计数。
pub(crate) fn iter_datasets(root: &Path) -> Vec<PathBuf> {
    let Ok(outer) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut datasets = Vec::new();
    for entry in outer.flatten() {
        let Ok(inner) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for candidate in inner.flatten() {
            let path = candidate.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("dataset") {
                continue;
            }
            if candidate.file_type().is_ok_and(|kind| kind.is_dir()) {
                datasets.push(path);
            }
        }
    }
    datasets.sort();
    datasets
}

/// 与 runtime 估算口径对齐：CJK 字符 ×0.6，其余 ×0.3（向上取整）。
pub(crate) fn estimate_tokens(text: &str) -> u64 {
    let mut cjk = 0u64;
    let mut other = 0u64;
    for char in text.chars() {
        let code = char as u32;
        if matches!(code, 0x3000..=0x303F | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF)
        {
            cjk += 1;
        } else {
            other += 1;
        }
    }
    (cjk as f64 * 0.6 + other as f64 * 0.3).ceil() as u64
}

/// 把一条消息的 content blocks 摊平成文本。
pub(crate) fn message_text(message: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(blocks) = message.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") | Some("thinking") => {
                    if let Some(text) = block
                        .get("text")
                        .or_else(|| block.get("thinking"))
                        .and_then(Value::as_str)
                    {
                        parts.push(text.to_string());
                    }
                }
                Some("tool_use") => {
                    if let Some(input) = block.get("input") {
                        parts.push(input.to_string());
                    }
                    if let Some(name) = block.get("name").and_then(Value::as_str) {
                        parts.push(name.to_string());
                    }
                }
                Some("tool_result") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    parts.join("\n")
}

#[cfg(test)]
#[path = "dataset_tests.rs"]
mod dataset_tests;
