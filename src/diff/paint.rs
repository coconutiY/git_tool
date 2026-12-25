use super::highlight::Highlight;
use super::layout::{Cell, Mode};
use super::model::{Document, File};
use super::{Screen, Selection};
use crate::git::{BlockAction, Comparison, WorkKind};
use crate::theme::Palette;
use crate::tr;
use eframe::egui::{self, Align2, Color32, FontId, Painter, Pos2, Rect, Sense, Vec2, pos2, vec2};
use egui::text::{CCursor, LayoutJob, TextFormat};
use similar::DiffTag;
use std::ops::Range;
use std::sync::Arc;

const BAR: f32 = 10.0;

pub(super) fn font() -> FontId { FontId::monospace(14.0) }

fn tint(tag: DiffTag, pal: &Palette) -> Color32 {
    match tag {
        DiffTag::Insert => pal.diff_add,
        DiffTag::Delete => pal.diff_del,
        DiffTag::Replace => pal.diff_hunk,
        DiffTag::Equal => pal.canvas_bg,
    }
}

struct Pane {
    lane: usize,
    body: Rect,
    code: Rect,
    row_h: f32,
    char_w: f32,
}

impl Pane {
    fn new(lane: usize, rect: Rect, row_h: f32, char_w: f32, digits: usize) -> Self {
        let body = Rect::from_min_max(rect.min, rect.max - vec2(BAR, BAR));
        let gutter = ((digits as f32 + 2.0) * char_w + 10.0).min(body.width() * 0.45);
        let code = Rect::from_min_max(body.min + vec2(gutter, 0.0), body.max);
        Self { lane, body, code, row_h, char_w }
    }
    fn page(&self) -> f32 { self.body.height() / self.row_h }
}

struct RowText<'a> {
    text: &'a str,
    start: usize,
    galley: Arc<egui::Galley>,
    origin: Pos2,
}

impl<'a> RowText<'a> {
    fn layout(painter: &Painter, pane: &Pane, file: &'a File, line: usize, syntax: &Highlight, pal: &Palette, offset: Vec2) -> Self {
        let columns = (offset.x / pane.char_w) as usize..((offset.x + pane.code.width()) / pane.char_w) as usize + 8;
        let (window, column) = file.window(line, columns);
        let text = &file.line(line)[window.clone()];
        let mut job = LayoutJob::default();
        let mut at = 0;
        let mut append = |end: usize, color| {
            let end = end.min(text.len());
            if end > at {
                job.append(&text[at..end], 0.0, TextFormat { font_id: font(), color, ..Default::default() });
                at = end;
            }
        };
        if let Some(tokens) = syntax.get(line) {
            for (range, token) in tokens {
                append(range.start, pal.text);
                append(range.end, token.color(pal));
            }
        }
        append(text.len(), pal.text);
        let galley = painter.layout_job(job);
        let x = pane.code.left() + 5.0 - offset.x + column as f32 * pane.char_w;
        let y = offset.y + (pane.row_h - galley.size().y) * 0.5;
        Self { text, start: file.start(line) + window.start, galley, origin: pos2(x, y) }
    }

    fn byte_at(&self, x: f32) -> usize {
        let cursor = self.galley.cursor_from_pos(vec2(x - self.origin.x, self.galley.size().y * 0.5));
        self.start + self.text.char_indices().nth(cursor.index.0).map_or(self.text.len(), |(i, _)| i)
    }

    fn x(&self, byte: usize) -> f32 {
        let index = byte.saturating_sub(self.start).min(self.text.len());
        let cursor = CCursor::new(self.text[..index].chars().count());
        self.origin.x + self.galley.pos_from_cursor(cursor).left()
    }

    fn mark(&self, painter: &Painter, row: Rect, bytes: Range<usize>, color: Color32) {
        let end = self.start + self.text.len();
        if bytes.is_empty() || bytes.end <= self.start || bytes.start > end { return; }
        let left = self.x(bytes.start);
        let right = self.x(bytes.end) + if bytes.end > end { 6.0 } else { 0.0 };
        painter.rect_filled(Rect::from_min_max(pos2(left, row.top()), pos2(right, row.bottom())), 0.0, color);
    }
}

impl Screen {
    pub(super) fn paint(
        &mut self,
        ui: &mut egui::Ui,
        doc: &Document,
        syntax: &[Highlight; 2],
        pal: &Palette,
        pair: &Comparison,
        allow_hunks: bool,
    ) -> bool {
        let available = ui.available_size();
        if available.x < 70.0 || available.y < 40.0 { return false; }
        let (rect, _) = ui.allocate_exact_size(available, Sense::hover());
        let (row_h, char_w) = ui.fonts_mut(|f| ((f.row_height(&font()) + 4.0).ceil(), f.glyph_width(&font(), '0')));
        let digits = doc.files[0].len().max(doc.files[1].len()).to_string().len().max(2);
        let unified = self.layout.mode == Mode::Unified;
        let center = rect.center().x;
        let gap = if self.layout.mode == Mode::Natural { 28.0 } else { 4.0 };
        let middle = Rect::from_min_max(pos2(center - gap * 0.5, rect.top()), pos2(center + gap * 0.5, rect.bottom() - BAR));
        let mut panes = Vec::with_capacity(2);
        if unified {
            panes.push(Pane::new(1, rect, row_h, char_w, digits));
        } else {
            panes.push(Pane::new(0, Rect::from_min_max(rect.min, pos2(middle.left(), rect.bottom())), row_h, char_w, digits));
            panes.push(Pane::new(1, Rect::from_min_max(pos2(middle.right(), rect.top()), rect.max), row_h, char_w, digits));
        }
        let mut expand = false;
        for pane in &panes {
            let side = pane.lane;
            let columns = if unified { doc.files[0].columns.max(doc.files[1].columns) } else { doc.files[side].columns };
            self.width[side] = self.width[side].max(columns as f32 * char_w + 20.0);
            expand |= self.interact(ui, pane, doc, syntax, pal, pair, allow_hunks);
        }
        for pane in &panes {
            self.draw_rows(ui.painter(), pane, doc, syntax, pal);
            self.scrollbars(ui, pane, doc, pal);
        }
        if !unified { self.connect(ui.painter(), middle, row_h, doc, pal); }
        expand
    }

    fn scroll_to(&mut self, pane: &Pane, y: f32) {
        let side = pane.lane;
        let page = pane.page();
        let limit = |s: usize| (self.layout.heights[s] as f32 - page).max(0.0);
        let y = y.clamp(0.0, limit(side));
        if y == self.y[side] { return; }
        self.y[side] = y;
        let anchor = page * 0.35;
        self.y[1-side] = (self.layout.map(side, y + anchor) - anchor).clamp(0.0, limit(1-side));
    }

    fn interact(
        &mut self,
        ui: &mut egui::Ui,
        pane: &Pane,
        doc: &Document,
        syntax: &[Highlight; 2],
        pal: &Palette,
        pair: &Comparison,
        allow_hunks: bool,
    ) -> bool {
        let lane = pane.lane;
        let resp = ui.interact(pane.body, ui.id().with(("diff-body", lane)), Sense::click_and_drag());
        let page = pane.page();
        let mut y = self.y[lane];
        if resp.hovered() {
            let delta = ui.input(|i| i.smooth_scroll_delta());
            self.x[lane] -= delta.x;
            y -= delta.y / pane.row_h;
        }
        if resp.has_focus() {
            ui.input(|i| {
                if i.key_pressed(egui::Key::PageUp) { y -= page; }
                if i.key_pressed(egui::Key::PageDown) { y += page; }
                if i.key_pressed(egui::Key::Home) { y = 0.0; }
                if i.key_pressed(egui::Key::End) { y = self.layout.heights[lane] as f32; }
                if i.key_pressed(egui::Key::ArrowDown) { y += 1.0; }
                if i.key_pressed(egui::Key::ArrowUp) { y -= 1.0; }
                if i.modifiers.command && i.key_pressed(egui::Key::A) {
                    let side = if self.layout.mode == Mode::Unified { self.selection.as_ref().map_or(1, |s| s.side) } else { lane };
                    self.selection = Some(Selection { side, anchor: 0, head: doc.files[side].text.len() });
                }
            });
            if ui.input(|i| i.events.contains(&egui::Event::Copy) || (i.modifiers.command && i.key_pressed(egui::Key::C)))
                && let Some(selection) = &self.selection
                && !selection.range().is_empty()
            {
                ui.ctx().copy_text(selection.text(doc).to_string());
            }
        }
        let pointer = resp.interact_pointer_pos();
        if allow_hunks {
            // 右键菜单针对按下位置所在的差异块；菜单打开期间保留该目标
            if resp.secondary_clicked() && let Some(pos) = pointer {
                let row = ((pos.y - pane.body.top()) / pane.row_h + self.y[lane]).floor().max(0.0) as usize;
                let index = self.layout.block_at(lane, row);
                self.menu_target = doc.changes.iter().position(|&block| block == index);
            }
            resp.context_menu(|ui| {
                if let Some(change) = self.menu_target.filter(|&c| c < doc.changes.len()) {
                    let index = doc.changes[change];
                    let tag = doc.blocks[index].tag;
                    let (sign, color) = if self.layout.mode == Mode::Unified && tag == DiffTag::Replace {
                        // 单栏模式区分旧侧（删除）和新侧（插入）的显示位置，标签统一为变化
                        ("~", tint(DiffTag::Replace, pal))
                    } else {
                        match tag {
                            DiffTag::Insert => ("+", tint(tag, pal)),
                            DiffTag::Delete => ("−", tint(tag, pal)),
                            _ => ("~", tint(tag, pal)),
                        }
                    };
                    ui.label(egui::RichText::new(format!("{sign} {}", tr!(DiffCount, change + 1, doc.changes.len()))).monospace().color(color));
                    ui.separator();
                    match pair.work {
                        Some(WorkKind::Unstaged) => {
                            if ui.button(tr!(HunkStageAt, change + 1)).clicked() {
                                self.requested = Some((BlockAction::Stage, Some(change)));
                                ui.close();
                            }
                            if ui.button(crate::ui::danger_text(tr!(HunkDiscardAt, change + 1), pal)).clicked() {
                                self.requested = Some((BlockAction::Discard, Some(change)));
                                ui.close();
                            }
                        }
                        Some(WorkKind::Staged) => {
                            if ui.button(tr!(HunkUnstageAt, change + 1)).clicked() {
                                self.requested = Some((BlockAction::Unstage, Some(change)));
                                ui.close();
                            }
                        }
                        None => {}
                    }
                }
            });
        }
        if let Some(pos) = pointer && resp.dragged() {
            let delta = pos - pane.body.clamp(pos);
            if delta != Vec2::ZERO {
                y += (delta.y / pane.row_h).clamp(-3.0, 3.0);
                self.x[lane] += delta.x.clamp(-20.0, 20.0);
                ui.ctx().request_repaint();
            }
        }
        self.scroll_to(pane, y);
        self.x[lane] = self.x[lane].clamp(0.0, (self.width[lane] - pane.code.width()).max(0.0));
        if resp.hovered() { ui.ctx().set_cursor_icon(egui::CursorIcon::Text); }
        let Some(pos) = pointer else { return false };
        let pressed = resp.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed());
        if !pressed && !resp.dragged() && !resp.clicked() && !resp.drag_stopped() { return false; }
        let hit = |pos: Pos2, fixed: Option<usize>| {
            let row = ((pos.y - pane.body.top()) / pane.row_h + self.y[lane]).floor().max(0.0) as usize;
            let index = self.layout.block_at(lane, row);
            let Some(block) = doc.blocks.get(index) else {
                let side = fixed.unwrap_or(lane);
                return Some((side, doc.files[side].text.len()));
            };
            let side = fixed.unwrap_or_else(|| self.layout.side_at(lane, index, row));
            let file = &doc.files[side];
            match self.layout.cell(block, index, side, row) {
                Cell::Line(line) => {
                    let text = RowText::layout(ui.painter(), pane, file, line, &syntax[side], pal, vec2(self.x[lane], 0.0));
                    Some((side, text.byte_at(pos.x)))
                }
                Cell::Gap(at) => fixed.map(|_| (side, file.start(at))),
                Cell::Fold(_) => None,
            }
        };
        if pressed || resp.drag_started() || resp.clicked() {
            resp.request_focus();
            let start = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
            self.selection = hit(start, None).map(|(side, byte)| Selection { side, anchor: byte, head: byte });
            if self.selection.is_none() && resp.clicked() {
                let row = ((pos.y - pane.body.top()) / pane.row_h + self.y[lane]) as usize;
                let index = self.layout.block_at(lane, row);
                return doc.blocks.get(index).is_some_and(|block| matches!(self.layout.cell(block, index, lane, row), Cell::Fold(_)));
            }
        }
        if (resp.dragged() || resp.drag_stopped()) && let Some(selection) = &mut self.selection
            && let Some((_, end)) = hit(pos, Some(selection.side))
        { selection.head = end; }
        false
    }

    fn draw_rows(&mut self, painter: &Painter, pane: &Pane, doc: &Document, syntax: &[Highlight; 2], pal: &Palette) {
        let lane = pane.lane;
        let painter = painter.with_clip_rect(pane.body);
        let code = painter.with_clip_rect(pane.code);
        let gutter = Rect::from_min_max(pane.body.min, pane.code.left_bottom());
        painter.rect_filled(pane.body, 0.0, pal.canvas_bg);
        painter.rect_filled(gutter, 0.0, pal.panel_bg);
        let y = self.y[lane];
        let last = ((y + pane.page()).ceil() as usize).min(self.layout.heights[lane]);
        for row in y.floor() as usize..last {
            let index = self.layout.block_at(lane, row);
            let block = &doc.blocks[index];
            let side = self.layout.side_at(lane, index, row);
            let file = &doc.files[side];
            let top = pane.body.top() + (row as f32 - y) * pane.row_h;
            let rect = Rect::from_min_size(pos2(pane.body.left(), top), vec2(pane.body.width(), pane.row_h));
            let line = match self.layout.cell(block, index, side, row) {
                Cell::Gap(_) => {
                    painter.rect_filled(rect, 0.0, pal.panel_bg.gamma_multiply(0.6));
                    continue;
                }
                Cell::Fold(count) => {
                    painter.rect_filled(rect, 0.0, pal.row_hover);
                    painter.text(rect.center(), Align2::CENTER_CENTER, tr!(DiffExpand, count), FontId::proportional(12.0), pal.accent_blue);
                    continue;
                }
                Cell::Line(line) => line,
            };
            let mut tag = block.tag;
            if self.layout.mode == Mode::Unified && tag == DiffTag::Replace {
                tag = if side == 0 { DiffTag::Delete } else { DiffTag::Insert };
            }
            let color = tint(tag, pal);
            if tag != DiffTag::Equal {
                painter.rect_filled(rect, 0.0, color.gamma_multiply(0.15));
                let active = doc.changes.get(self.current) == Some(&index);
                let stripe = Rect::from_min_size(rect.min, vec2(if active { 3.0 } else { 1.0 }, pane.row_h));
                painter.rect_filled(stripe, 0.0, color);
                let sign = match tag { DiffTag::Insert => "+", DiffTag::Delete => "−", _ => "~" };
                painter.text(pos2(gutter.right() - 7.0, rect.center().y), Align2::CENTER_CENTER, sign, font(), color);
            }
            painter.text(pos2(gutter.right() - 17.0, rect.center().y), Align2::RIGHT_CENTER, line + 1, FontId::monospace(12.0), pal.muted);
            let text = RowText::layout(&code, pane, file, line, &syntax[side], pal, vec2(self.x[lane], top));
            self.width[lane] = self.width[lane].max(text.origin.x - pane.code.left() + self.x[lane] + text.galley.size().x + 12.0);
            if let Some(ranges) = file.inline.get(&line) {
                for bytes in ranges {
                    let start = file.start(line);
                    text.mark(&code, rect, start + bytes.start..start + bytes.end, color.gamma_multiply(0.32));
                }
            }
            if let Some(s) = &self.selection && s.side == side {
                text.mark(&code, rect, s.range(), pal.row_selected);
            }
            code.galley(text.origin, text.galley, pal.text);
        }
    }

    fn scrollbars(&mut self, ui: &mut egui::Ui, pane: &Pane, doc: &Document, pal: &Palette) {
        let lane = pane.lane;
        let vert = Rect::from_min_size(pane.body.right_top(), vec2(BAR, pane.body.height()));
        let horiz = Rect::from_min_size(pane.code.left_bottom(), vec2(pane.code.width(), BAR));
        let height = self.layout.heights[lane] as f32;
        if let Some(pos) = scrollbar(ui, vert, lane, true, height, pane.page(), self.y[lane], pal) {
            self.scroll_to(pane, pos);
        }
        if let Some(pos) = scrollbar(ui, horiz, lane, false, self.width[lane], pane.code.width(), self.x[lane], pal) {
            self.x[lane] = pos;
        }
        if height > 0.0 {
            let mut previous = -1.0;
            for &index in &doc.changes {
                let row = self.layout.target(index)[lane];
                let y = vert.top() + row / height * (vert.height() - 2.0);
                if y < previous + 1.0 { continue; }
                let color = tint(doc.blocks[index].tag, pal);
                ui.painter().rect_filled(Rect::from_min_size(pos2(vert.left(), y), vec2(BAR, 2.0)), 0.0, color);
                previous = y;
            }
        }
    }

    fn connect(&self, painter: &Painter, rect: Rect, row_h: f32, doc: &Document, pal: &Palette) {
        let painter = painter.with_clip_rect(rect);
        painter.rect_filled(rect, 0.0, pal.panel_bg);
        if self.layout.mode != Mode::Natural { return; }
        let first = self.layout.block_at(0, self.y[0] as usize).min(self.layout.block_at(1, self.y[1] as usize)).saturating_sub(1);
        for index in first..doc.blocks.len() {
            let block = &doc.blocks[index];
            let span = &self.layout.spans[index];
            let limits = [0, 1].map(|side| {
                let rows = &span.rows[side];
                let top = rect.top() + (rows.start as f32 - self.y[side]) * row_h;
                [top, top + (rows.len() as f32 * row_h).max(1.0)]
            });
            let [left, right] = limits;
            if left[0].min(right[0]) > rect.bottom() { break; }
            if block.tag == DiffTag::Equal || left[1].max(right[1]) < rect.top() { continue; }
            let color = tint(block.tag, pal);
            let mut mesh = egui::Mesh::default();
            let mut edges = [Vec::new(), Vec::new()];
            // 两条三次贝塞尔边界围成的带状区域不一定凸，逐段拼成三角形。
            for step in 0..=16u32 {
                let t = step as f32 / 16.0;
                let smooth = t * t * (3.0 - 2.0 * t);
                for edge in 0..2 {
                    let point = pos2(rect.left() + t * rect.width(), left[edge] + (right[edge] - left[edge]) * smooth);
                    edges[edge].push(point);
                    mesh.colored_vertex(point, color.gamma_multiply(0.23));
                }
                if step > 0 {
                    let i = 2 * step;
                    mesh.add_triangle(i - 2, i - 1, i);
                    mesh.add_triangle(i, i - 1, i + 1);
                }
            }
            painter.add(egui::Shape::mesh(mesh));
            for points in edges { painter.add(egui::Shape::line(points, (1.0, color.gamma_multiply(0.65)))); }
        }
    }
}

fn scrollbar(ui: &mut egui::Ui, track: Rect, lane: usize, vertical: bool, total: f32, page: f32, offset: f32, pal: &Palette) -> Option<f32> {
    let length = if vertical { track.height() } else { track.width() };
    let limit = total - page;
    if limit <= 0.0 || length < 20.0 { return None; }
    let thumb = (length * page / total).max(16.0);
    let travel = length - thumb;
    let pos = travel * offset / limit;
    let rect = if vertical {
        Rect::from_min_size(track.min + vec2(1.0, pos), vec2(BAR - 2.0, thumb))
    } else {
        Rect::from_min_size(track.min + vec2(pos, 1.0), vec2(thumb, BAR - 2.0))
    };
    let resp = ui.interact(track, ui.id().with(("diff-scroll", lane, vertical)), Sense::click_and_drag());
    let alpha = if resp.hovered() || resp.dragged() { 0.9 } else { 0.45 };
    ui.painter().rect_filled(rect, 3.0, pal.muted.gamma_multiply(alpha));
    let point = resp.interact_pointer_pos()?;
    let value = if resp.dragged() {
        let delta = resp.drag_delta();
        offset + (if vertical { delta.y } else { delta.x }) * limit / travel
    } else if resp.clicked() && !rect.contains(point) {
        let delta = point - track.min;
        ((if vertical { delta.y } else { delta.x }) - thumb * 0.5) * limit / travel
    } else { return None };
    ui.ctx().request_repaint();
    Some(value.clamp(0.0, limit))
}
