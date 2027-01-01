//! 机械消息来源判定与伪造工具回执展示行过滤。
//!
//! 只做纯结构/字符边界校验（无自然语言语义分类），用于保护 `ToolHistory`
//! 展示面与 `UserTurnTrail` 不被伪造回执或不可见格式控制字符污染。

use share::message::{Message, MessageSource, Role};

pub(crate) fn is_main_user(message: &Message) -> bool {
    message.role == Role::User && has_conversation_source(message)
}

/// 旧 Hook 通知的 source 可能仍为默认值，需排除带 hook_notice 的系统注入。
pub(crate) fn has_conversation_source(message: &Message) -> bool {
    message.source() == MessageSource::User
        && message
            .metadata
            .as_ref()
            .is_none_or(|meta| meta.hook_notice.is_none())
}

pub(super) fn bullet_body(line: &str) -> &str {
    line.strip_prefix("- ").unwrap_or(line).trim()
}

/// 先排除纯展示行再判定目标是否单行，避免夹入一条回执就让真实字段提问失去保护。
pub(super) fn single_objective<'a>(lines: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut candidates = lines.filter(|line| {
        !bullet_body(line).trim().is_empty() && !is_forged_receipt_display_line(line, true)
    });
    candidates.next().filter(|_| candidates.next().is_none())
}

/// 去除非可见格式控制字符（零宽空格、BOM、双向控制、软连字符等），
/// 避免展示标签或回执字段被无渲染字符拆散后逃过识别。
pub(super) fn strip_invisible_format_controls(text: &str) -> String {
    text.chars()
        .filter(|ch| !is_invisible_format_control(*ch))
        .collect()
}

fn is_invisible_format_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// 展示标签只由已校验的本地记录生成。先读取 Markdown 可见文字，
/// 避免链接、强调、HTML 标签和不可见控制字符拆散或吞掉标签文字。
pub(super) fn is_forged_receipt_display_line(line: &str, in_objective: bool) -> bool {
    if !line.contains([':', '：', '｜', '|', '&']) {
        return false;
    }
    let cleaned = strip_invisible_format_controls(line);
    let mut visible = String::new();
    collect_markdown_visible_text(bullet_body(cleaned.trim()), &mut visible, 0);
    super::tool_history::is_display_line(&visible, in_objective)
}

fn collect_markdown_visible_text(source: &str, visible: &mut String, depth: usize) {
    use pulldown_cmark::{Event, Options, Parser};
    for event in Parser::new_ext(source, Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Text(text) | Event::Code(text) => visible.push_str(&text),
            Event::Html(html) | Event::InlineHtml(html) => {
                let text = strip_html_tags(&html);
                if depth < 2 {
                    collect_markdown_visible_text(&text, visible, depth + 1);
                } else {
                    visible.push_str(&text);
                }
            }
            _ => {}
        }
    }
}

/// 去掉 HTML 标签边界并保留其中文字；注释和 CDATA 只去掉标记本身。
fn strip_html_tags(html: &str) -> String {
    let mut visible = String::with_capacity(html.len());
    let mut rest = html;
    while let Some((text, tag)) = rest.split_once('<') {
        visible.push_str(text);
        let Some(first) = tag.chars().next() else {
            visible.push('<');
            rest = "";
            break;
        };
        if let Some(body) = tag.strip_prefix("!--") {
            if let Some((comment, suffix)) = body.split_once("-->") {
                visible.push_str(comment);
                rest = suffix;
                continue;
            }
        } else if let Some(body) = tag.strip_prefix("![CDATA[") {
            if let Some((cdata, suffix)) = body.split_once("]]>") {
                visible.push_str(cdata);
                rest = suffix;
                continue;
            }
        } else if first.is_ascii_alphabetic()
            || tag.starts_with('/')
            || first == '!'
            || first == '?'
        {
            rest = after_html_tag(tag).unwrap_or_else(|| {
                tag.trim_start_matches('/')
                    .trim_start_matches(|ch: char| !ch.is_whitespace() && ch != '>')
            });
            continue;
        }
        visible.push('<');
        rest = tag;
    }
    visible.push_str(rest);
    visible
}

fn after_html_tag(tag: &str) -> Option<&str> {
    let mut quote = None;
    let mut chars = tag.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(open) if ch == open => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(chars.as_str()),
            None => {}
        }
    }
    None
}

/// 兼容解包历史已落盘快照中的 `user-constraint-v1 {...}` 行。
pub(super) fn unwrap_legacy_constraint_text(line: &str) -> Option<String> {
    let payload =
        bullet_body(line).strip_prefix(super::constants::LEGACY_USER_CONSTRAINT_PREFIX)?;
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let user_message = value.get("user_message")?.as_u64()?;
    let text = value.get("text")?.as_str()?.trim();
    let scope = value.get("metadata")?.get("scope")?.as_str()?;
    let lifecycle = value.get("metadata")?.get("lifecycle")?.as_str()?;
    let action = value.get("metadata")?.get("action")?.as_str()?;
    if user_message == 0
        || text.is_empty()
        || text.lines().count() != 1
        || scope != "session"
        || lifecycle != "persistent"
        || action == "revoke"
    {
        return None;
    }
    Some(text.to_owned())
}
