//! 仅接收 Merman 真彩色输出使用的 SGR 子集，控制序列不进入终端或宽度计算。
use super::MermaidFailure;
use crate::tui::render::theme;
use merman::ascii::{
    AsciiColorMode, AsciiColorTheme, AsciiRenderOptions, AsciiRgb, AsciiTerminalPalette,
};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

pub(super) fn options() -> AsciiRenderOptions {
    let Color::Rgb(r, g, b) = theme::TEXT else {
        return AsciiRenderOptions::unicode();
    };
    let text = AsciiRgb::new(r, g, b);
    // 未指定样式的图元继承正文颜色，显式 fill/stroke/color 由 Merman 按元素覆盖。
    let palette = AsciiTerminalPalette::new(text, text);
    AsciiRenderOptions::unicode()
        .with_color_mode(AsciiColorMode::TrueColor)
        .with_color_theme(AsciiColorTheme::from_terminal_palette(palette))
}

fn apply_sgr(style: &mut Style, params: &str) -> Option<()> {
    let mut fields = params.split(';');
    while let Some(field) = fields.next() {
        match field {
            "0" => *style = Style::default(),
            "39" => style.fg = None,
            "49" => style.bg = None,
            "38" | "48" => {
                if fields.next()? != "2" {
                    return None;
                }
                let mut channel = || fields.next()?.parse::<u8>().ok();
                let color = Color::Rgb(channel()?, channel()?, channel()?);
                if field == "38" {
                    style.fg = (color != theme::TEXT).then_some(color);
                } else {
                    style.bg = Some(color);
                }
            }
            _ => return None,
        }
    }
    Some(())
}

pub(super) fn decode(mut line: &str) -> Result<Line<'static>, MermaidFailure> {
    let mut spans = Vec::new();
    let mut style = Style::default();
    let invalid = MermaidFailure::Unavailable;
    while !line.is_empty() {
        if let Some(rest) = line.strip_prefix("\x1b[") {
            let (params, tail) = rest.split_once('m').ok_or(invalid)?;
            apply_sgr(&mut style, params).ok_or(invalid)?;
            line = tail;
        } else {
            let n = line.find(char::is_control).unwrap_or(line.len());
            if n == 0 {
                return Err(invalid);
            }
            let (text, tail) = line.split_at_checked(n).ok_or(invalid)?;
            spans.push(Span::styled(text.to_owned(), style));
            line = tail;
        }
    }
    // Merman 0.12 绘制标签时会清除其下的 fill。仅延续两侧同色内边距之间的背景，
    // 不跨越边框，也不在两个同色节点之间填色。
    let mut start = 0;
    while start < spans.len() {
        if spans[start].style.bg.is_some() {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < spans.len() && spans[end].style.bg.is_none() {
            end += 1;
        }
        if start > 0 && end < spans.len() {
            let left = &spans[start - 1];
            let right = &spans[end];
            let bg = left.style.bg;
            if bg == right.style.bg && left.content.ends_with(' ') && right.content.starts_with(' ')
            {
                for span in spans.get_mut(start..end).ok_or(invalid)? {
                    span.style.bg = bg;
                }
            }
        }
        start = end;
    }
    Ok(Line::from(spans))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mermaid_same_fill_does_not_color_the_gap_or_edge() {
        let line = decode("\x1b[48;2;1;2;3m A │\x1b[0m ─► \x1b[48;2;1;2;3m│ B ").unwrap();
        assert_eq!(line.spans[1].style.bg, None);
    }

    #[test]
    fn mermaid_rejects_non_color_controls() {
        for input in [
            "\x1b[2J",
            "\x1b]8;;url\x07",
            "\x1b[38;2;256;1;2m",
            "x\ry",
            "\x1b[38;2;1m",
        ] {
            assert!(decode(input).is_err());
        }
    }
    #[test]
    fn mermaid_colors_do_not_affect_width_or_leak_after_reset() {
        let line = decode("\x1b[38;2;1;2;3;48;2;4;5;6m中\x1b[49mx\x1b[0my").unwrap();
        assert_eq!(line.width(), 4);
        assert_eq!(
            line.spans[1].style,
            Style::default().fg(Color::Rgb(1, 2, 3))
        );
        assert_eq!(line.spans[2].style, Style::default());
    }
}
