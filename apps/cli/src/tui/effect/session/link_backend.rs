//! 只在向终端写入实际变动的字符时附加 OSC 8。Ratatui 缓冲区始终保留原始字素。
use std::io::{self, Write};

use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellWidth};
use ratatui::layout::{Position, Size};
use ratatui::Terminal;

use super::file_links::FileLinks;
use crate::tui::effect::constants::OSC8_CLOSE;
use crate::tui::model::workspace_provider::WorkspaceProvider;
use crate::tui::render::output_area::ScreenLink;
use crate::tui::view_model::link::{parse_link, LinkTarget};

pub(crate) trait FrameBackend: Backend + Sized {
    fn stage_links(
        _terminal: &mut Terminal<Self>,
        _links: &[ScreenLink],
        _workspace: &WorkspaceProvider,
    ) {
    }
}

#[cfg(test)]
impl FrameBackend for ratatui::backend::TestBackend {}

pub(crate) struct LinkBackend<W> {
    writer: W,
    enabled: bool,
    files: Option<FileLinks>,
    frame: FrameLinks,
}

impl<W: Write> LinkBackend<W> {
    pub(crate) fn new(writer: W, enabled: bool) -> Self {
        Self {
            writer,
            enabled,
            files: None,
            frame: FrameLinks::default(),
        }
    }

    pub(super) fn enable_local_files(&mut self) {
        self.files = Some(FileLinks::default());
    }

    pub(crate) fn start_file_checks(&mut self) {
        if let Some(files) = &mut self.files {
            files.start(std::time::Instant::now());
        }
    }

    pub(crate) async fn receive_file_checks(&mut self) {
        match &mut self.files {
            Some(files) if files.pending() => files.receive().await,
            _ => std::future::pending().await,
        }
    }

    pub(crate) fn writer_mut(&mut self) -> &mut W {
        &mut self.writer
    }

    pub(crate) fn reset_link(&mut self) {
        if self.enabled {
            let _ = self.writer.write_all(OSC8_CLOSE);
        }
    }
}

impl<W: Write> FrameBackend for LinkBackend<W> {
    fn stage_links(
        terminal: &mut Terminal<Self>,
        links: &[ScreenLink],
        workspace: &WorkspaceProvider,
    ) {
        if !terminal.backend().enabled {
            return;
        }
        // 暂时移出后端状态，借用 Ratatui 刚完成的缓冲区时不复制整屏。
        let mut frame = std::mem::take(&mut terminal.backend_mut().frame);
        let mut files = terminal.backend_mut().files.take();
        frame.prepare(
            terminal.current_buffer_mut(),
            links,
            workspace,
            files.as_mut(),
        );
        terminal.backend_mut().frame = frame;
        terminal.backend_mut().files = files;
    }
}

fn native_web_target(raw: &str) -> bool {
    matches!(parse_link(raw), Some(LinkTarget::Web(_)))
        && raw.match_indices('%').all(|(index, _)| {
            raw.get(index + 1..index + 3)
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .and_then(|digits| u8::from_str_radix(digits, 16).ok())
                .is_some_and(|byte| !byte.is_ascii_control())
        })
}

#[derive(Default)]
struct FrameLinks {
    visible: Vec<ScreenLink>,
    presented: Vec<ScreenLink>,
    current: Vec<ScreenLink>,
    repaint: Vec<(u16, u16, Cell)>,
}

impl FrameLinks {
    fn prepare(
        &mut self,
        buf: &Buffer,
        visible: &[ScreenLink],
        workspace: &WorkspaceProvider,
        mut files: Option<&mut FileLinks>,
    ) {
        self.repaint.clear();
        let mut refresh = self.visible != visible;
        if let Some(cache) = files.as_mut() {
            if refresh || !cache.matches(workspace) {
                cache.sync(workspace, visible, std::time::Instant::now());
                refresh = true;
            }
            refresh |= std::mem::take(&mut cache.changed);
        }
        if refresh {
            // 缓存原始映射以便未解析、缺失、禁用的链接也能命中稳定帧。
            visible.clone_into(&mut self.visible);
            self.current.clear();
            self.current.extend(visible.iter().filter_map(|link| {
                let url = if native_web_target(&link.url) {
                    link.url.clone()
                } else {
                    files.as_ref()?.target(&link.url)?
                };
                Some(ScreenLink {
                    row: link.row,
                    columns: link.columns.clone(),
                    url,
                })
            }));
        }
        if self.current == self.presented {
            return;
        }
        // 同文改址或撤销时 Ratatui 没有字符 diff。仅补画链接归属改变的首格，
        // 从行首按当前字素宽度前进，避免把旧链接所在的宽字续格写成空格。
        let mut rows: Vec<_> = self
            .presented
            .iter()
            .chain(&self.current)
            .map(|link| link.row)
            .collect();
        rows.sort_unstable();
        rows.dedup();
        for row in rows {
            let mut col = buf.area.left();
            while let Some(cell) = buf.cell((col, row)) {
                if ScreenLink::target_at(&self.presented, row, col)
                    != ScreenLink::target_at(&self.current, row, col)
                {
                    self.repaint.push((col, row, cell.clone()));
                }
                col = col.saturating_add(cell.cell_width().max(1));
            }
        }
    }
}

fn draw_runs<'a>(
    writer: &mut impl Write,
    links: &[ScreenLink],
    content: impl Iterator<Item = (u16, u16, &'a Cell)>,
) -> io::Result<()> {
    let mut inner = CrosstermBackend::new(writer);
    if links.is_empty() {
        return inner.draw(content);
    }
    let mut cells = content.peekable();
    while let Some(&(col, row, _)) = cells.peek() {
        let target = ScreenLink::target_at(links, row, col);
        let mut next = col;
        let run = std::iter::from_fn(|| {
            let &(x, y, cell) = cells.peek()?;
            if (target.is_some() && (x != next || y != row))
                || ScreenLink::target_at(links, y, x) != target
            {
                return None;
            }
            next = x.saturating_add(cell.cell_width().max(1));
            cells.next()
        });
        if let Some(url) = target {
            let result = write!(inner, "\x1b]8;;{url}\x1b\\").and_then(|()| inner.draw(run));
            let close = inner.write_all(OSC8_CLOSE);
            result.and(close)?;
        } else {
            inner.draw(run)?;
        }
    }
    Ok(())
}

impl<W: Write> Backend for LinkBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let frame = &self.frame;
        if frame.repaint.is_empty() {
            return draw_runs(&mut self.writer, &frame.current, content);
        }
        // 两路均按行列有序。优先使用真实 diff，重叠的字符只打印一次。
        let mut extra = frame
            .repaint
            .iter()
            .map(|(x, y, cell)| (*x, *y, cell))
            .peekable();
        let mut changes = content.peekable();
        let merged = std::iter::from_fn(|| match (changes.peek(), extra.peek()) {
            (Some(&(x, y, _)), Some(&(col, row, _))) if (row, col) < (y, x) => extra.next(),
            (Some(&(x, y, _)), Some(&(col, row, _))) if (row, col) == (y, x) => {
                extra.next();
                changes.next()
            }
            (Some(_), _) => changes.next(),
            (None, _) => extra.next(),
        });
        draw_runs(&mut self.writer, &frame.current, merged)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()?;
        if self.frame.presented != self.frame.current {
            self.frame.presented.clone_from(&self.frame.current);
        }
        self.frame.repaint.clear();
        Ok(())
    }

    fn append_lines(&mut self, count: u16) -> io::Result<()> {
        CrosstermBackend::new(&mut self.writer).append_lines(count)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        CrosstermBackend::new(&mut self.writer).hide_cursor()
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        CrosstermBackend::new(&mut self.writer).show_cursor()
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        CrosstermBackend::new(&mut self.writer).get_cursor_position()
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        CrosstermBackend::new(&mut self.writer).set_cursor_position(position)
    }
    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }
    fn clear_region(&mut self, region: ClearType) -> io::Result<()> {
        CrosstermBackend::new(&mut self.writer).clear_region(region)?;
        self.frame = FrameLinks::default();
        Ok(())
    }
    fn size(&self) -> io::Result<Size> {
        crossterm::terminal::size().map(Size::from)
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        CrosstermBackend::new(&mut self.writer).window_size()
    }
}

#[cfg(test)]
#[path = "link_backend_tests.rs"]
mod tests;
