use super::model::{Block, Document};
use similar::DiffTag;
use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Aligned,
    Natural,
    Unified,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Cell {
    Line(usize),
    Gap(usize),
    Fold(usize),
}

const CONTEXT: usize = 3;

pub struct Span {
    pub rows: [Range<usize>; 2],
    folded: bool,
}

#[derive(Default)]
pub struct Layout {
    pub mode: Mode,
    pub spans: Vec<Span>,
    pub heights: [usize; 2],
}

impl Layout {
    pub fn build(doc: &Document, mode: Mode, fold: bool) -> Self {
        let mut heights = [0, 0];
        let mut spans = Vec::with_capacity(doc.blocks.len());
        for block in &doc.blocks {
            let [left, right] = block.lines.each_ref().map(|lines| lines.len());
            let equal = block.tag == DiffTag::Equal;
            let folded = fold && equal && right > 2 * CONTEXT + 1 && !doc.changes.is_empty();
            let [l, r] = heights;
            let rows = if folded {
                [l..l + CONTEXT * 2 + 1, r..r + CONTEXT * 2 + 1]
            } else if mode == Mode::Unified && !equal {
                [l..l + left, l + left..l + left + right]
            } else if mode == Mode::Natural {
                [l..l + left, r..r + right]
            } else {
                let both = left.max(right);
                [l..l + both, r..r + both]
            };
            heights = if mode == Mode::Unified { [rows[1].end; 2] } else { rows.each_ref().map(|r| r.end) };
            spans.push(Span { rows, folded });
        }
        Self { mode, spans, heights }
    }

    pub fn block_at(&self, side: usize, row: usize) -> usize {
        let lane = if self.mode == Mode::Unified { 1 } else { side };
        self.spans.partition_point(|span| span.rows[lane].end <= row)
    }

    pub fn side_at(&self, lane: usize, index: usize, row: usize) -> usize {
        if self.mode == Mode::Unified && row < self.spans[index].rows[1].start { 0 } else { lane }
    }

    pub fn cell(&self, block: &Block, index: usize, side: usize, row: usize) -> Cell {
        let span = &self.spans[index];
        let lines = &block.lines[side];
        let start = span.rows[side].start;
        if row < start { return Cell::Gap(lines.start); }
        let mut offset = row - start;
        if span.folded {
            if offset == CONTEXT { return Cell::Fold(lines.len() - 2 * CONTEXT); }
            if offset > CONTEXT { offset += lines.len() - (2 * CONTEXT + 1); }
        }
        if offset >= lines.len() { Cell::Gap(lines.end) } else { Cell::Line(lines.start + offset) }
    }

    pub fn target(&self, index: usize) -> [f32; 2] {
        let rows = &self.spans[index].rows;
        if self.mode == Mode::Unified { [rows[0].start as f32; 2] } else { rows.each_ref().map(|r| r.start as f32) }
    }

    // 只映射主动滚动的一侧；空区间始终映射到另一个版本的插入点。
    pub fn map(&self, from: usize, row: f32) -> f32 {
        if self.mode != Mode::Natural { return row; }
        let index = self.block_at(from, row as usize);
        let Some(span) = self.spans.get(index) else { return self.heights[1 - from] as f32 };
        let src = &span.rows[from];
        let dst = &span.rows[1 - from];
        let ratio = (row - src.start as f32) / src.len().max(1) as f32;
        dst.start as f32 + ratio * dst.len() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::model::sample;

    #[test]
    fn padding_is_not_a_source_line() {
        let doc = sample("a\nb\n", "a\nx\ny\nb\n", false);
        let layout = Layout::build(&doc, Mode::Aligned, false);
        assert_eq!(layout.heights, [4, 4]);
        assert_eq!(layout.cell(&doc.blocks[1], 1, 0, 2), Cell::Gap(1));
        assert_eq!(layout.cell(&doc.blocks[2], 2, 0, 3), Cell::Line(1));
        assert_eq!(layout.cell(&doc.blocks[2], 2, 1, 3), Cell::Line(3));
        let natural = Layout::build(&doc, Mode::Natural, false);
        assert_eq!(natural.map(1, 2.5), 1.0);
        assert_eq!(natural.map(0, 1.5), 3.5);
    }

    #[test]
    fn natural_mapping_resize_and_deletion() {
        let doc = sample("a\nb\nc\nd\ne\nend\nmore\n", "1\n2\n3\n4\n5\n6\n7\nend\n", false);
        let layout = Layout::build(&doc, Mode::Natural, false);
        assert_eq!(layout.map(0, 2.5), 3.5);
        assert_eq!(layout.map(1, 3.5), 2.5);
        assert_eq!(layout.map(0, 5.5), 7.5);
        assert_eq!(layout.map(0, 6.5), 8.0);
        let single = Layout::build(&doc, Mode::Unified, false);
        assert_eq!(single.heights, [14, 14]);
        assert_eq!(single.side_at(1, 0, 4), 0);
        assert_eq!(single.side_at(1, 0, 5), 1);
        assert_eq!(single.cell(&doc.blocks[0], 0, 1, 5), Cell::Line(0));
    }

    #[test]
    fn folding_preserves_real_line_numbers() {
        let doc = sample(&"x\n".repeat(40), &format!("{}y\n", "x\n".repeat(40)), false);
        let layout = Layout::build(&doc, Mode::Aligned, true);
        assert_eq!(layout.cell(&doc.blocks[0], 0, 1, 3), Cell::Fold(34));
        assert_eq!(layout.cell(&doc.blocks[0], 0, 1, 6), Cell::Line(39));
        assert_eq!(layout.target(doc.changes[0]), [7.0, 7.0]);
    }
}
