//! 把已接受/已冻结的会话消息与工具收据投影为任务追踪可消费的**脱敏事实**。
//!
//! 设计边界：
//! - `accepted` 只读取真实用户文字；`finalized` 只读取公开 assistant 定稿文字与结构化工具终态。
//! - 子运行输入整体丢弃；隐藏推理（Thinking）、系统/提醒消息、工具输入参数与工具输出文本一律忽略。
//! - 工具终态只使用可信 receipt 与工具名白名单；未知工具名、含 secret 的工具名与 receipt 自由文本摘要
//!   都不会进入摘要文本。
//! - `sanitized` 负责常见的凭据/URL 秘钥/长 token/跨行私钥脱敏、二进制剔除与字节上限截断。
//!   任何输出都不得直接信任为“完整无泄露”，它只是保守的摘要投影层。

use super::{Fact, SUMMARY_BYTES};
use crate::ports::{ContextRequestData, RunStepReceiptData};
use context::ToolOutcomeKindData;
use regex::{Captures, Regex};
use share::message::{ContentBlock, Message, MessageSource, Role};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use task::tracking::{Source, SourceKind};

fn redaction_marker() -> &'static str {
    "[redacted]"
}

/// 将 accepted 输入投影为用户请求事实。
///
/// 只处理真实的用户文本：忽略角色不符、系统生成/Hook/Skill 请求消息、提醒块、图片、
/// 隐藏推理、工具调用参数与工具结果文本。事件名由 `run + step + message/block 下标`
/// 组成，重复投影同一份输入会得到稳定且唯一的事件身份。
pub(super) fn accepted(
    request: &ContextRequestData,
    messages: &[share::message::Message],
) -> Vec<super::Fact> {
    accepted_inner(
        request.sub_agent.is_some(),
        request.run_id.as_str(),
        request.step_id.as_str(),
        messages,
    )
}

/// 将 finalized 输出投影为公开 assistant 文本与结构化工具终态事实。
///
/// 工具名只从消息中的 `ToolUse` 读取（不读取 input），并与内置安全工具名白名单比对；
/// 未知/可疑名称退化为不含名称的 `ModelReport`。只有成功的真实编辑工具（`Edit`/`Write`）
/// 才产生 `EditSucceeded`；`agent == true` 的终态收据产生 `AgentExited`。
pub(super) fn finalized(
    request: &ContextRequestData,
    messages: &[share::message::Message],
    receipts: &[crate::ports::RunStepReceiptData],
) -> Vec<super::Fact> {
    finalized_inner(
        request.sub_agent.is_some(),
        request.run_id.as_str(),
        request.step_id.as_str(),
        messages,
        receipts,
    )
}

/// 保守清洗任意摘要文本。
///
/// 去掉系统提醒/历史提醒 envelope、控制字符与二进制内容，脱敏常见凭据、URL 秘钥、长 token、
/// JWT、跨行私钥与 data URI，最后压缩空白并截断到 [`SUMMARY_BYTES`] 字节以内。
/// 仅含脱敏标记或二进制的输入返回空字符串。
pub(super) fn sanitized(text: &str) -> String {
    sanitize_candidate(text, &mut ReminderFilter::default()).unwrap_or_default()
}

fn accepted_inner(sub_agent: bool, run: &str, step: &str, messages: &[Message]) -> Vec<Fact> {
    if sub_agent {
        return Vec::new();
    }
    let mut facts = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        if !is_public_message(message, Role::User) {
            continue;
        }
        for (block_index, summary) in public_summaries(message) {
            facts.push(Fact {
                source: Source {
                    event: format!("run:{run}:step:{step}:user:{message_index}:{block_index}"),
                    kind: SourceKind::UserRequest,
                    summary,
                },
                run: run.to_string(),
                execution: None,
                urgent: true,
            });
        }
    }
    facts
}

fn finalized_inner(
    sub_agent: bool,
    run: &str,
    step: &str,
    messages: &[Message],
    receipts: &[RunStepReceiptData],
) -> Vec<Fact> {
    if sub_agent {
        return Vec::new();
    }
    let mut facts = Vec::new();
    for (message_index, message) in messages.iter().enumerate() {
        if !is_public_message(message, Role::Assistant) {
            continue;
        }
        for (block_index, summary) in public_summaries(message) {
            facts.push(Fact {
                source: Source {
                    event: format!("run:{run}:step:{step}:assistant:{message_index}:{block_index}"),
                    kind: SourceKind::ModelReport,
                    summary,
                },
                run: run.to_string(),
                execution: None,
                urgent: false,
            });
        }
    }
    let tool_names = collect_tool_names(messages);
    for receipt in receipts {
        // Task 回执已由工具与任务域处理。重新分析这些回执会让一次维护
        // 生成新的自动提案，甚至把查询本身当成进度。
        if tool_names
            .get(receipt.call_id.as_str())
            .copied()
            .and_then(safe_tool_name)
            .is_some_and(|name| name.starts_with("Task"))
        {
            continue;
        }
        facts.push(receipt_fact(run, step, receipt, &tool_names));
    }
    facts
}

/// 一条消息是否是可公开投影的真实消息（非系统生成、非 Hook、非 Skill 请求）。
fn is_public_message(message: &Message, role: Role) -> bool {
    message.role == role
        && message.source() == MessageSource::User
        && message.metadata.as_ref().is_none_or(|metadata| {
            metadata.hook_notice.is_none() && metadata.skill_request.is_none()
        })
}

/// Reminder tags can span text blocks. Keep the scanner for one message only,
/// while preserving the original block coordinates for every visible fact.
fn public_summaries(message: &Message) -> impl Iterator<Item = (usize, String)> + '_ {
    let mut reminders = ReminderFilter::default();
    message
        .content
        .iter()
        .enumerate()
        .filter_map(move |(index, block)| {
            let ContentBlock::Text { text } = block else {
                return None;
            };
            let summary = sanitize_candidate(text, &mut reminders)?;
            if message.role == Role::Assistant && summary == "(continued)" {
                return None;
            }
            Some((index, summary))
        })
}

/// 只提取 `ToolUse` 的调用 ID 与工具名，绝不读取原始参数 `input`。
fn collect_tool_names(messages: &[Message]) -> BTreeMap<&str, &str> {
    let mut names = BTreeMap::new();
    for message in messages {
        for block in &message.content {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                names.entry(id.as_str()).or_insert(name.as_str());
            }
        }
    }
    names
}

fn receipt_fact(
    run: &str,
    step: &str,
    receipt: &RunStepReceiptData,
    tool_names: &BTreeMap<&str, &str>,
) -> Fact {
    let call_id = receipt.call_id.as_str();
    let identity = if call_id.is_empty() {
        format!("idx-{}", receipt.index)
    } else {
        call_id.to_string()
    };
    let safe_name = tool_names.get(call_id).copied().and_then(safe_tool_name);
    let outcome = outcome_label(receipt.outcome);
    let edit_succeeded = matches!(safe_name, Some("Edit" | "Write"))
        && receipt.outcome == ToolOutcomeKindData::Success;

    let (kind, summary, urgent) = if receipt.agent {
        (
            SourceKind::AgentExited,
            format!("agent task exited: {outcome}"),
            true,
        )
    } else if edit_succeeded {
        let name = safe_name.unwrap_or("edit");
        (
            SourceKind::EditSucceeded,
            format!("tool {name} succeeded (file edited)"),
            true,
        )
    } else {
        let summary = match safe_name {
            Some(name) => format!("tool {name}: {outcome}"),
            None => format!("tool call: {outcome}"),
        };
        (SourceKind::ModelReport, summary, false)
    };

    Fact {
        source: Source {
            event: format!("run:{run}:step:{step}:receipt:{identity}"),
            kind,
            summary,
        },
        run: run.to_string(),
        execution: if call_id.is_empty() {
            None
        } else {
            Some(call_id.to_string())
        },
        urgent,
    }
}

/// 仅白名单内置工具名可用于摘要，避免未知工具名夹带 secret 或提示注入文本。
fn safe_tool_name(name: &str) -> Option<&'static str> {
    const SAFE_TOOL_NAMES: &[&str] = &[
        "Agent",
        "AskUserQuestion",
        "BackgroundProcessList",
        "BackgroundProcessLogs",
        "BackgroundProcessStatus",
        "BackgroundProcessStop",
        "BackgroundProcessWatch",
        "Bash",
        "Edit",
        "EnterWorktree",
        "ExitWorktree",
        "Glob",
        "Grep",
        "MemoryAdd",
        "MemoryDelete",
        "MemoryList",
        "MemorySearch",
        "MemoryUpdate",
        "Read",
        "Skill",
        "TaskBlockBy",
        "TaskCreate",
        "TaskGet",
        "TaskListComplete",
        "TaskListCreate",
        "TaskListGet",
        "TaskLists",
        "TaskStop",
        "TaskUpdate",
        "ToolSearch",
        "WebFetch",
        "WebSearch",
        "Write",
    ];
    SAFE_TOOL_NAMES
        .iter()
        .copied()
        .find(|candidate| *candidate == name)
}

fn outcome_label(outcome: ToolOutcomeKindData) -> &'static str {
    match outcome {
        ToolOutcomeKindData::Success => "success",
        ToolOutcomeKindData::Failure => "failure",
        ToolOutcomeKindData::Denied => "denied",
        ToolOutcomeKindData::Cancelled => "cancelled",
        ToolOutcomeKindData::TimedOut => "timed out",
        ToolOutcomeKindData::CancellationUnconfirmed => "cancellation unconfirmed",
        ToolOutcomeKindData::Suspended => "suspended",
    }
}

fn sanitize_candidate(text: &str, reminders: &mut ReminderFilter) -> Option<String> {
    const SCAN_BYTES: usize = SUMMARY_BYTES * 16;
    let prefix = prefix_on_boundary(text, SCAN_BYTES);
    let without_reminders = reminders.visible(text, prefix.len());
    if looks_binary(prefix) || without_reminders.trim().is_empty() {
        return None;
    }
    let marker = redaction_marker();
    let patterns = patterns();
    let redacted = patterns
        .private_key
        .replace_all(&without_reminders, marker)
        .into_owned();
    let redacted = patterns
        .data_uri
        .replace_all(&redacted, marker)
        .into_owned();
    let redacted = redact_urls(&redacted);
    let redacted = redact_auth_headers(&redacted);
    let redacted = redact_assignments(&redacted);
    let redacted = redact_natural_secrets(&redacted);
    let redacted = redact_special_tokens(&redacted);
    let compact = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() || !has_meaningful_content(&compact) {
        return None;
    }
    Some(truncate_summary(&compact, SUMMARY_BYTES))
}

fn prefix_on_boundary(text: &str, max_bytes: usize) -> &str {
    text.get(..text.floor_char_boundary(max_bytes))
        .unwrap_or_default()
}

/// 二进制/控制字符比例过高的文本不进入摘要。
fn looks_binary(text: &str) -> bool {
    if text.contains('\0') {
        return true;
    }
    let mut controls = 0usize;
    let mut total = 0usize;
    for ch in text.chars() {
        total += 1;
        if ch.is_control() && !matches!(ch, '\n' | '\r' | '\t') {
            controls += 1;
        }
    }
    controls > 0 && (controls >= 8 || controls * 10 > total)
}

#[derive(Default)]
struct ReminderFilter {
    depth: usize,
    partial: String,
    opening: bool,
}

impl ReminderFilter {
    fn visible(&mut self, text: &str, limit: usize) -> String {
        const OPEN: &str = "<system-reminder";
        const CLOSE: &str = "</system-reminder>";
        let mut out = String::with_capacity(limit);
        // Scan tags even past the summary cutoff. A hidden tail can enclose
        // the next block, and a closing tag can restore public text there.
        for (offset, ch) in text.char_indices() {
            let ch = match ch {
                '\r' => '\n',
                '\n' | '\t' => ch,
                control if control.is_control() => continue,
                other => other,
            };
            if self.opening {
                self.opening = ch != '>';
                continue;
            }
            if self.partial.eq_ignore_ascii_case(OPEN) && (ch.is_whitespace() || ch == '>') {
                self.partial.clear();
                self.depth += 1;
                self.opening = ch != '>';
                continue;
            }
            let visible = self.depth == 0 && offset < limit;
            if ch == '<' {
                if visible {
                    out.push_str(&self.partial);
                }
                self.partial.clear();
                self.partial.push(ch);
            } else if self.partial.is_empty() {
                if visible {
                    out.push(ch);
                }
            } else {
                self.partial.push(ch);
                let tag = if self.partial.starts_with("</") {
                    CLOSE
                } else {
                    OPEN
                };
                if !tag
                    .get(..self.partial.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&self.partial))
                {
                    if visible {
                        out.push_str(&self.partial);
                    }
                    self.partial.clear();
                } else if tag == CLOSE && tag.len() == self.partial.len() {
                    self.partial.clear();
                    self.depth = self.depth.saturating_sub(1);
                }
            }
        }
        out
    }
}

struct Patterns {
    private_key: Regex,
    data_uri: Regex,
    url: Regex,
    auth_header: Regex,
    bearer: Regex,
    basic: Regex,
    natural_secret: Regex,
    cjk_secret: Regex,
    assignment: Regex,
    assignment_value: Regex,
    jwt: Regex,
    known_token: Regex,
    long_token: Regex,
    base64_blob: Regex,
}

fn patterns() -> &'static Patterns {
    const SECRET_VALUE: &str =
        r#"(?:"(?:\\.|[^"\\])*(?:"|$)|'(?:\\.|[^'\\])*(?:'|$)|[^\s,;&}\r\n]+)"#;
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| Patterns {
        private_key: Regex::new(
            r"(?s)-----BEGIN[^\r\n]{0,64}PRIVATE KEY[^\r\n]{0,40}-----.*?(?:-----END[^\r\n]{0,64}PRIVATE KEY[^\r\n]{0,40}-----|$)",
        )
        .expect("private key regex must compile"),
        data_uri: Regex::new(r"(?i)data:[^\s,;]{0,80};base64,[A-Za-z0-9+/=_-]+")
            .expect("data uri regex must compile"),
        url: Regex::new(r#"[A-Za-z][A-Za-z0-9+.\-]*://[^\s<>"'`]+"#)
            .expect("url regex must compile"),
        auth_header: Regex::new(r"(?i)\b((?:proxy-)?authorization|(?:set-)?cookie)\s*[:=]\s*[^\r\n]+")
            .expect("authorization header regex must compile"),
        bearer: Regex::new(r"(?i)\b(bearer)\s+[A-Za-z0-9._~+/=\-]+")
            .expect("bearer regex must compile"),
        basic: Regex::new(r"(?i)\b(basic)\s+([A-Za-z0-9+/=]{8,})")
            .expect("basic regex must compile"),
        natural_secret: Regex::new(&format!(
            r"(?i)\b(password|passwd|passcode|secret|token|api[ _-]?key|access[ _-]?key|private[ _-]?key|credential|credentials)\s*(?:(?:is|are|was|were)\s*[:=]?\s+|[:=]\s*){SECRET_VALUE}",
        ))
        .expect("natural secret regex must compile"),
        cjk_secret: Regex::new(&format!(r"(密码|口令|密钥|令牌)\s*(?:是|为|[:：=])\s*{SECRET_VALUE}"))
            .expect("cjk secret regex must compile"),
        assignment: Regex::new(r#"(?i)\b([a-z][a-z0-9_.\-]{0,63})\b["']?\s*[:=]\s*"#)
            .expect("credential assignment regex must compile"),
        assignment_value: Regex::new(&format!(r"\A{SECRET_VALUE}"))
            .expect("credential value regex must compile"),
        jwt: Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}(?:\.[A-Za-z0-9_-]{8,})?")
            .expect("jwt regex must compile"),
        known_token: Regex::new(
            r"\b(?:sk-[A-Za-z0-9_-]{16,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}|AIza[0-9A-Za-z_-]{20,}|glpat-[A-Za-z0-9_-]{16,})\b",
        )
        .expect("known token regex must compile"),
        long_token: Regex::new(r"\b[A-Za-z0-9_\-]{32,}\b").expect("long token regex must compile"),
        base64_blob: Regex::new(r"[A-Za-z0-9+/]{40,}={0,2}").expect("base64 regex must compile"),
    })
}

fn redact_urls(text: &str) -> String {
    patterns()
        .url
        .replace_all(text, |caps: &Captures| redact_single_url(&caps[0]))
        .into_owned()
}

fn redact_single_url(raw: &str) -> String {
    let marker = redaction_marker();
    let Some((scheme, after_scheme)) = raw.split_once("://") else {
        return raw.to_string();
    };
    let tail_start = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let Some((authority, tail)) = after_scheme.split_at_checked(tail_start) else {
        return marker.into();
    };
    let authority_out = match authority.rsplit_once('@') {
        Some((_userinfo, host)) => format!("{marker}@{host}"),
        None => authority.to_string(),
    };
    let (path, suffix) = tail
        .find(['?', '#'])
        .and_then(|index| tail.split_at_checked(index))
        .unwrap_or((tail, ""));
    let path_out = path
        .split('/')
        .map(|segment| {
            if looks_like_secret_segment(segment) {
                marker.to_string()
            } else {
                segment.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    let suffix_out = redact_url_suffix(suffix);
    format!("{scheme}://{authority_out}{path_out}{suffix_out}")
}

fn redact_url_suffix(suffix: &str) -> String {
    if suffix.is_empty() {
        return String::new();
    }
    if let Some(fragment) = suffix.strip_prefix('#') {
        return format!("#{}", redact_query_like(fragment));
    }
    if let Some(query_and_fragment) = suffix.strip_prefix('?') {
        let (query, fragment) = match query_and_fragment.split_once('#') {
            Some((query, fragment)) => (query, Some(fragment)),
            None => (query_and_fragment, None),
        };
        let query_out = redact_query_like(query);
        return match fragment {
            Some(fragment) => format!("?{query_out}#{}", redact_query_like(fragment)),
            None => format!("?{query_out}"),
        };
    }
    suffix.to_string()
}

fn redact_query_like(raw: &str) -> String {
    let marker = redaction_marker();
    raw.split('&')
        .map(|part| {
            let Some((key, value)) = part.split_once('=') else {
                if looks_like_secret_segment(part) {
                    return marker.to_string();
                }
                return part.to_string();
            };
            let sensitive_key = is_sensitive_key(key) || key.trim().eq_ignore_ascii_case("code");
            if sensitive_key || looks_like_secret_segment(value) {
                format!("{key}={marker}")
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn looks_like_secret_segment(segment: &str) -> bool {
    let len = segment.len();
    if len < 16 {
        return false;
    }
    let has_alpha = segment.chars().any(|c| c.is_ascii_alphabetic());
    let has_digit = segment.chars().any(|c| c.is_ascii_digit());
    let token_chars = segment
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~'));
    token_chars && (len >= 24 || (len >= 16 && has_alpha && has_digit))
}

fn is_sensitive_key(raw: &str) -> bool {
    let normalized = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase()
        .replace(['-', '.', ' '], "_");
    matches!(
        normalized.as_str(),
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "session_token"
            | "auth_token"
            | "api_key"
            | "apikey"
            | "key"
            | "secret"
            | "client_secret"
            | "secret_key"
            | "access_key"
            | "private_key"
            | "password"
            | "passwd"
            | "pwd"
            | "pass"
            | "passphrase"
            | "auth"
            | "authorization"
            | "proxy_authorization"
            | "signature"
            | "sig"
            | "credential"
            | "credentials"
            | "cookie"
            | "set_cookie"
            | "session"
            | "sessionid"
            | "session_id"
            | "jwt"
            | "bearer"
            | "auth_code"
            | "oauth_code"
            | "verification_code"
            | "x_amz_signature"
            | "x_amz_credential"
            | "x_amz_security_token"
            | "aws_access_key_id"
            | "aws_secret_access_key"
            | "aws_session_token"
    ) || normalized.ends_with("_token")
        || normalized.ends_with("_secret")
        || normalized.ends_with("_password")
        || normalized.ends_with("_passwd")
        || normalized.ends_with("_api_key")
        || normalized.ends_with("_access_key")
        || normalized.ends_with("_private_key")
        || normalized.ends_with("_signature")
        || normalized.ends_with("_credential")
        || normalized.ends_with("_credentials")
        || normalized.ends_with("_session_id")
}

fn redact_auth_headers(text: &str) -> String {
    let marker = redaction_marker();
    let patterns = patterns();
    let text = patterns
        .auth_header
        .replace_all(text, |caps: &Captures| format!("{}: {marker}", &caps[1]))
        .into_owned();
    let text = patterns
        .bearer
        .replace_all(&text, |caps: &Captures| format!("{} {marker}", &caps[1]))
        .into_owned();
    patterns
        .basic
        .replace_all(&text, |caps: &Captures| {
            let token = &caps[2];
            let has_upper = token.chars().any(|c| c.is_ascii_uppercase());
            let has_lower = token.chars().any(|c| c.is_ascii_lowercase());
            if token.len() >= 16
                || (has_upper && has_lower)
                || token
                    .chars()
                    .any(|c| c.is_ascii_digit() || matches!(c, '+' | '/' | '='))
            {
                format!("{} {marker}", &caps[1])
            } else {
                caps[0].to_string()
            }
        })
        .into_owned()
}

fn redact_natural_secrets(text: &str) -> String {
    let marker = redaction_marker();
    let patterns = patterns();
    let text = patterns
        .natural_secret
        .replace_all(text, |caps: &Captures| format!("{} {marker}", &caps[1]))
        .into_owned();
    patterns
        .cjk_secret
        .replace_all(&text, |caps: &Captures| format!("{} {marker}", &caps[1]))
        .into_owned()
}

fn redact_assignments(text: &str) -> String {
    // A log label or JSON container must never consume a nested credential key.
    // Match the value only after classifying the key, and never scan it twice.
    let patterns = patterns();
    let mut output = String::with_capacity(text.len());
    let mut copied = 0;
    for key in patterns.assignment.captures_iter(text) {
        let prefix = key.get(0).expect("assignment prefix");
        if prefix.start() < copied || !is_sensitive_key(&key[1]) {
            continue;
        }
        let Some(tail) = text.get(prefix.end()..) else {
            return redaction_marker().into();
        };
        let length = if tail.starts_with(['{', '[']) {
            container_length(tail)
        } else if let Some(value) = patterns.assignment_value.find(tail) {
            value.end()
        } else {
            continue;
        };
        let Some(public) = text.get(copied..prefix.end()) else {
            return redaction_marker().into();
        };
        output.push_str(public);
        output.push_str(redaction_marker());
        copied = prefix.end() + length;
    }
    output.push_str(text.get(copied..).unwrap_or_default());
    output
}

/// Consume an entire structured secret. A truncated or mismatched container
/// has no safe public suffix. Brackets inside quoted strings are data.
fn container_length(text: &str) -> usize {
    let mut ends = Vec::new();
    let mut quote = None;
    let mut escaped = false;
    for (offset, ch) in text.char_indices() {
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' => ends.push('}'),
            '[' => ends.push(']'),
            '}' | ']' => {
                if ends.pop() != Some(ch) {
                    return text.len();
                }
                if ends.is_empty() {
                    return offset + 1;
                }
            }
            _ => {}
        }
    }
    text.len()
}

fn redact_special_tokens(text: &str) -> String {
    let marker = redaction_marker();
    let patterns = patterns();
    let text = patterns.jwt.replace_all(text, marker).into_owned();
    let text = patterns.known_token.replace_all(&text, marker).into_owned();
    let text = patterns.long_token.replace_all(&text, marker).into_owned();
    patterns.base64_blob.replace_all(&text, marker).into_owned()
}

fn has_meaningful_content(summary: &str) -> bool {
    summary
        .split(redaction_marker())
        .any(|part| part.chars().any(char::is_alphanumeric))
}

fn truncate_summary(text: &str, limit: usize) -> String {
    const ELLIPSIS: &str = "...";
    if text.len() <= limit {
        return text.to_string();
    }
    let mut clipped = prefix_on_boundary(text, limit.saturating_sub(ELLIPSIS.len()))
        .trim_end()
        .to_string();
    clipped.push_str(ELLIPSIS);
    clipped
}

#[cfg(test)]
mod tests;
